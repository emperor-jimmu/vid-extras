// Trakt video discoverer — official trailers/clips linked from Trakt.
// Requires a free Trakt API app client ID (trakt-api-key header).

use crate::error::DiscoveryError;
use crate::models::{ContentCategory, SourceType, VideoSource};
use log::debug;
use serde::Deserialize;

use super::fuzzy_matching::FuzzyMatcher;
use super::orchestrator::{CandidateSource, DiscoveryQuery, LibraryKind};
use super::title_matching;

#[derive(Debug, Deserialize)]
struct TraktSearchItem {
    #[serde(default)]
    movie: Option<TraktMedia>,
    #[serde(default)]
    show: Option<TraktMedia>,
}

#[derive(Debug, Deserialize)]
struct TraktMedia {
    title: String,
    #[serde(default)]
    year: Option<u16>,
    ids: TraktIds,
}

#[derive(Debug, Deserialize)]
struct TraktIds {
    trakt: u64,
}

#[derive(Debug, Deserialize)]
struct TraktVideo {
    title: String,
    url: String,
    site: String,
    #[serde(rename = "type")]
    video_type: String,
}

/// Discovers videos listed on Trakt for movies and series.
pub struct TraktDiscoverer {
    client_id: String,
    client: reqwest::Client,
}

impl TraktDiscoverer {
    pub fn new(client_id: String) -> Self {
        Self {
            client_id,
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .expect("reqwest client builder should not fail with default TLS"),
        }
    }

    fn get(&self, url: &str) -> reqwest::RequestBuilder {
        self.client
            .get(url)
            .header("Content-Type", "application/json")
            .header(
                "User-Agent",
                format!("extras_fetcher/{}", env!("CARGO_PKG_VERSION")),
            )
            .header("trakt-api-key", &self.client_id)
            .header("trakt-api-version", "2")
    }

    async fn find_id(
        &self,
        kind: LibraryKind,
        title: &str,
        year: Option<u16>,
    ) -> Result<Option<u64>, DiscoveryError> {
        let media = match kind {
            LibraryKind::Movie => "movie",
            LibraryKind::Series => "show",
        };
        let url = format!(
            "https://api.trakt.tv/search/{}?query={}&limit=10",
            media,
            urlencoding::encode(title)
        );
        debug!("Searching Trakt for: {}", title);
        let response = self
            .get(&url)
            .send()
            .await
            .map_err(DiscoveryError::NetworkError)?;
        if !response.status().is_success() {
            return Err(DiscoveryError::ApiError(format!(
                "Trakt search returned status {}",
                response.status()
            )));
        }
        let items: Vec<TraktSearchItem> = response.json().await.map_err(|e| {
            DiscoveryError::ApiError(format!("Failed to parse Trakt search response: {}", e))
        })?;
        Ok(select_match(&items, title, year))
    }

    async fn fetch_videos(
        &self,
        kind: LibraryKind,
        trakt_id: u64,
    ) -> Result<Vec<VideoSource>, DiscoveryError> {
        let media = match kind {
            LibraryKind::Movie => "movies",
            LibraryKind::Series => "shows",
        };
        let url = format!("https://api.trakt.tv/{}/{}/videos", media, trakt_id);
        debug!("Fetching Trakt videos from: {}", url);
        let response = self
            .get(&url)
            .send()
            .await
            .map_err(DiscoveryError::NetworkError)?;
        if !response.status().is_success() {
            return Err(DiscoveryError::ApiError(format!(
                "Trakt videos request returned status {}",
                response.status()
            )));
        }
        let videos: Vec<TraktVideo> = response.json().await.map_err(|e| {
            DiscoveryError::ApiError(format!("Failed to parse Trakt videos response: {}", e))
        })?;
        Ok(videos.into_iter().filter_map(map_video).collect())
    }
}

impl CandidateSource for TraktDiscoverer {
    async fn discover(&self, query: &DiscoveryQuery) -> Result<Vec<VideoSource>, DiscoveryError> {
        if self.client_id.trim().is_empty() {
            return Err(DiscoveryError::ApiError(
                "Trakt client ID is not configured".to_string(),
            ));
        }
        if query.season.is_some() {
            return Ok(Vec::new());
        }
        let Some(trakt_id) = self.find_id(query.kind, &query.title, query.year).await? else {
            return Ok(Vec::new());
        };
        self.fetch_videos(query.kind, trakt_id).await
    }
}

fn select_match(items: &[TraktSearchItem], title: &str, year: Option<u16>) -> Option<u64> {
    let mut best: Option<((u8, u8), u64)> = None;
    for item in items {
        let Some(media) = item.movie.as_ref().or(item.show.as_ref()) else {
            continue;
        };
        let score = FuzzyMatcher::get_similarity_score(title, &media.title);
        if score < 70 {
            continue;
        }
        let year_match = u8::from(year.is_some() && media.year == year);
        let rank = (year_match, score);
        if best.is_none_or(|(current, _)| rank > current) {
            best = Some((rank, media.ids.trakt));
        }
    }
    best.map(|(_, id)| id)
}

fn map_video(video: TraktVideo) -> Option<VideoSource> {
    if !video.site.eq_ignore_ascii_case("youtube") || !video.url.starts_with("http") {
        return None;
    }
    let category = map_video_type(&video.video_type, &video.title);
    Some(VideoSource {
        url: video.url,
        source_type: SourceType::Trakt,
        category,
        title: video.title,
        season_number: None,
        duration_secs: None,
    })
}

fn map_video_type(video_type: &str, title: &str) -> ContentCategory {
    match video_type.to_lowercase().as_str() {
        "trailer" | "teaser" => ContentCategory::Trailer,
        "featurette" => ContentCategory::Featurette,
        "behind the scenes" => ContentCategory::BehindTheScenes,
        "deleted scene" => ContentCategory::DeletedScene,
        "interview" => ContentCategory::Interview,
        "clip" => {
            title_matching::infer_category_from_title(title).unwrap_or(ContentCategory::Featurette)
        }
        _ => title_matching::infer_category_from_title(title).unwrap_or(ContentCategory::Extras),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_title_and_year() {
        let items: Vec<TraktSearchItem> = serde_json::from_str(
            r#"[
                {"type":"movie","movie":{"title":"The Matrix Reloaded","year":2003,"ids":{"trakt":14}}},
                {"type":"movie","movie":{"title":"The Matrix","year":1999,"ids":{"trakt":13}}}
            ]"#,
        )
        .expect("parse");
        assert_eq!(select_match(&items, "The Matrix", Some(1999)), Some(13));
    }

    #[test]
    fn maps_youtube_video_with_type_category() {
        let video: TraktVideo = serde_json::from_str(
            r#"{"title":"Official Trailer","url":"https://www.youtube.com/watch?v=abc","site":"YouTube","type":"trailer","size":720,"official":true,"published_at":"2020-01-01T00:00:00.000Z","country":"us","language":"en"}"#,
        )
        .expect("parse");
        let source = map_video(video).expect("mapped");
        assert_eq!(source.source_type, SourceType::Trakt);
        assert_eq!(source.category, ContentCategory::Trailer);
    }

    #[test]
    fn skips_non_youtube_videos() {
        let video = TraktVideo {
            title: "Clip".to_string(),
            url: "https://example.com/v".to_string(),
            site: "Vimeo".to_string(),
            video_type: "clip".to_string(),
        };
        assert!(map_video(video).is_none());
    }
}
