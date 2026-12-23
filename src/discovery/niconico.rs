// Niconico discoverer — searches the public Snapshot Search API.

use crate::error::DiscoveryError;
use crate::models::{ContentCategory, SourceType, VideoSource};
use log::{debug, info};
use serde::Deserialize;

use super::orchestrator::{CandidateSource, DiscoveryQuery};
use super::title_matching;

#[derive(Debug, Deserialize)]
struct NiconicoResponse {
    #[serde(default)]
    data: Vec<NiconicoVideo>,
}

#[derive(Debug, Deserialize)]
struct NiconicoVideo {
    #[serde(rename = "contentId")]
    content_id: String,
    title: String,
    #[serde(rename = "lengthSeconds", default)]
    length_seconds: u32,
}

/// Discovers videos from Niconico via its public snapshot search index.
#[derive(Clone)]
pub struct NiconicoDiscoverer {
    client: reqwest::Client,
}

impl Default for NiconicoDiscoverer {
    fn default() -> Self {
        Self::new()
    }
}

impl NiconicoDiscoverer {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .expect("reqwest client builder should not fail with default TLS"),
        }
    }

    fn build_url(query: &str) -> String {
        format!(
            "https://snapshot.search.nicovideo.jp/api/v2/snapshot/video/contents/search?q={}&targets=title,description,tags&fields=contentId,title,lengthSeconds&_sort=-viewCounter&_limit=10&_context=extras_fetcher",
            urlencoding::encode(query)
        )
    }

    fn map_video(video: NiconicoVideo, movie_title: &str, year: u16) -> Option<VideoSource> {
        if !(30..=2400).contains(&video.length_seconds) {
            return None;
        }
        if !title_matching::contains_movie_title(&video.title, movie_title) {
            debug!(
                "Niconico: excluding '{}' - does not contain movie title '{}'",
                video.title, movie_title
            );
            return None;
        }
        if title_matching::mentions_sequel_number(&video.title, movie_title) {
            return None;
        }
        if year > 0 && title_matching::mentions_different_year(&video.title, year) {
            return None;
        }
        if title_matching::contains_excluded_keywords(&video.title) {
            return None;
        }
        let category = title_matching::infer_category_from_title(&video.title)
            .unwrap_or(ContentCategory::Extras);
        Some(VideoSource {
            url: format!("https://www.nicovideo.jp/watch/{}", video.content_id),
            source_type: SourceType::Niconico,
            category,
            title: video.title,
            season_number: None,
            duration_secs: Some(video.length_seconds),
        })
    }

    async fn search(&self, title: &str, year: u16) -> Result<Vec<VideoSource>, DiscoveryError> {
        let query = if year == 0 {
            title.to_string()
        } else {
            format!("{} {}", title, year)
        };
        let url = Self::build_url(&query);
        debug!("Niconico search URL: {}", url);

        let response = super::retry_with_backoff(3, 500, || async {
            self.client
                .get(&url)
                .header(
                    "User-Agent",
                    format!("extras_fetcher/{}", env!("CARGO_PKG_VERSION")),
                )
                .send()
                .await
                .map_err(DiscoveryError::NetworkError)
        })
        .await?;

        if !response.status().is_success() {
            return Err(DiscoveryError::ApiError(format!(
                "Niconico snapshot search returned {}",
                response.status()
            )));
        }

        let parsed: NiconicoResponse = response.json().await.map_err(|e| {
            DiscoveryError::ApiError(format!("Failed to parse Niconico response: {}", e))
        })?;

        let sources: Vec<VideoSource> = parsed
            .data
            .into_iter()
            .filter_map(|video| Self::map_video(video, title, year))
            .collect();
        info!("Niconico: found {} extras for {}", sources.len(), title);
        Ok(sources)
    }
}

impl CandidateSource for NiconicoDiscoverer {
    async fn discover(&self, query: &DiscoveryQuery) -> Result<Vec<VideoSource>, DiscoveryError> {
        if query.season.is_some() {
            return Ok(Vec::new());
        }
        self.search(&query.title, query.year.unwrap_or(0)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_search_url() {
        let url = NiconicoDiscoverer::build_url("The Matrix 1999");
        assert!(url.starts_with(
            "https://snapshot.search.nicovideo.jp/api/v2/snapshot/video/contents/search?q="
        ));
        assert!(url.contains("contentId,title,lengthSeconds"));
    }

    #[test]
    fn maps_matching_video() {
        let video = NiconicoVideo {
            content_id: "sm123".to_string(),
            title: "The Matrix Trailer".to_string(),
            length_seconds: 120,
        };
        let source = NiconicoDiscoverer::map_video(video, "The Matrix", 1999).expect("mapped");
        assert_eq!(source.url, "https://www.nicovideo.jp/watch/sm123");
        assert_eq!(source.source_type, SourceType::Niconico);
        assert_eq!(source.category, ContentCategory::Trailer);
    }

    #[test]
    fn rejects_out_of_range_duration() {
        let video = NiconicoVideo {
            content_id: "sm123".to_string(),
            title: "The Matrix".to_string(),
            length_seconds: 7000,
        };
        assert!(NiconicoDiscoverer::map_video(video, "The Matrix", 1999).is_none());
    }

    #[test]
    fn parses_snapshot_response() {
        let json = r#"{"data":[{"contentId":"sm1","title":"The Matrix Trailer","lengthSeconds":108}],"meta":{"status":200}}"#;
        let parsed: NiconicoResponse = serde_json::from_str(json).expect("parse");
        assert_eq!(parsed.data.len(), 1);
        assert_eq!(parsed.data[0].content_id, "sm1");
    }
}
