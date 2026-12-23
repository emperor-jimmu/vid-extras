// PeerTube discoverer — searches federated PeerTube instances via SepiaSearch.

use crate::error::DiscoveryError;
use crate::models::{ContentCategory, SourceType, VideoSource};
use log::{debug, info};
use serde::Deserialize;

use super::orchestrator::{CandidateSource, DiscoveryQuery};
use super::title_matching;

#[derive(Debug, Deserialize)]
struct SepiaResponse {
    #[serde(default)]
    data: Vec<SepiaVideo>,
}

#[derive(Debug, Deserialize)]
struct SepiaVideo {
    name: String,
    url: String,
    #[serde(default)]
    duration: Option<u32>,
}

/// Discovers videos from the SepiaSearch PeerTube index (no auth required).
#[derive(Clone)]
pub struct PeerTubeDiscoverer {
    client: reqwest::Client,
}

impl Default for PeerTubeDiscoverer {
    fn default() -> Self {
        Self::new()
    }
}

impl PeerTubeDiscoverer {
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
            "https://sepiasearch.org/api/v1/search/videos?search={}&count=10",
            urlencoding::encode(query)
        )
    }

    fn map_video(video: SepiaVideo, movie_title: &str, year: u16) -> Option<VideoSource> {
        let duration = video.duration?;
        if !(30..=2400).contains(&duration) {
            return None;
        }
        if !title_matching::contains_movie_title(&video.name, movie_title) {
            debug!(
                "PeerTube: excluding '{}' - does not contain movie title '{}'",
                video.name, movie_title
            );
            return None;
        }
        if title_matching::mentions_sequel_number(&video.name, movie_title) {
            return None;
        }
        if year > 0 && title_matching::mentions_different_year(&video.name, year) {
            return None;
        }
        if title_matching::contains_excluded_keywords(&video.name) {
            return None;
        }
        let category = title_matching::infer_category_from_title(&video.name)
            .unwrap_or(ContentCategory::Extras);
        Some(VideoSource {
            url: video.url,
            source_type: SourceType::PeerTube,
            category,
            title: video.name,
            season_number: None,
            duration_secs: Some(duration),
        })
    }

    async fn search(&self, title: &str, year: u16) -> Result<Vec<VideoSource>, DiscoveryError> {
        let query = if year == 0 {
            title.to_string()
        } else {
            format!("{} {}", title, year)
        };
        let url = Self::build_url(&query);
        debug!("PeerTube search URL: {}", url);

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
                "SepiaSearch returned {}",
                response.status()
            )));
        }

        let parsed: SepiaResponse = response.json().await.map_err(|e| {
            DiscoveryError::ApiError(format!("Failed to parse SepiaSearch response: {}", e))
        })?;

        let sources: Vec<VideoSource> = parsed
            .data
            .into_iter()
            .filter_map(|video| Self::map_video(video, title, year))
            .collect();
        info!("PeerTube: found {} extras for {}", sources.len(), title);
        Ok(sources)
    }
}

impl CandidateSource for PeerTubeDiscoverer {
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
        let url = PeerTubeDiscoverer::build_url("The Matrix 1999");
        assert!(url.starts_with("https://sepiasearch.org/api/v1/search/videos?search="));
        assert!(url.ends_with("&count=10"));
    }

    #[test]
    fn maps_matching_trailer() {
        let video = SepiaVideo {
            name: "The Matrix (1999) Official Trailer".to_string(),
            url: "https://video.example/videos/watch/abc".to_string(),
            duration: Some(140),
        };
        let source = PeerTubeDiscoverer::map_video(video, "The Matrix", 1999).expect("mapped");
        assert_eq!(source.source_type, SourceType::PeerTube);
        assert_eq!(source.category, ContentCategory::Trailer);
        assert_eq!(source.duration_secs, Some(140));
    }

    #[test]
    fn rejects_full_length_feature() {
        let video = SepiaVideo {
            name: "The Matrix (1999)".to_string(),
            url: "https://video.example/videos/watch/abc".to_string(),
            duration: Some(13180),
        };
        assert!(PeerTubeDiscoverer::map_video(video, "The Matrix", 1999).is_none());
    }

    #[test]
    fn parses_sepia_response() {
        let json = r#"{"total":1,"data":[{"name":"The Matrix Trailer","url":"https://v.example/watch/1","duration":97}]}"#;
        let parsed: SepiaResponse = serde_json::from_str(json).expect("parse");
        assert_eq!(parsed.data.len(), 1);
        assert_eq!(parsed.data[0].duration, Some(97));
    }
}
