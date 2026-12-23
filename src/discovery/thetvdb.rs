// TheTVDB extras discoverer — uses the extended endpoints' `trailers[]` list.
// Works for movies and series (including season-scoped queries).

use crate::error::DiscoveryError;
use crate::models::{ContentCategory, SourceType, VideoSource};
use log::debug;
use serde::Deserialize;

use super::fuzzy_matching::FuzzyMatcher;
use super::orchestrator::{CandidateSource, DiscoveryQuery, LibraryKind};
use super::title_matching;
use super::tvdb::TvdbClient;

#[derive(Debug, Deserialize)]
struct SearchEnvelope {
    #[serde(default)]
    data: Vec<SearchResult>,
}

#[derive(Debug, Deserialize)]
struct SearchResult {
    tvdb_id: String,
    name: String,
    #[serde(default)]
    year: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ExtendedEnvelope {
    data: ExtendedMedia,
}

#[derive(Debug, Deserialize, Default)]
struct ExtendedMedia {
    #[serde(default)]
    trailers: Vec<TvdbTrailer>,
    #[serde(default)]
    seasons: Vec<TvdbSeason>,
}

#[derive(Debug, Deserialize)]
struct TvdbTrailer {
    #[serde(default)]
    name: String,
    url: String,
    #[serde(default)]
    runtime: u32,
}

#[derive(Debug, Deserialize)]
struct TvdbSeason {
    id: u64,
    number: u32,
}

/// Discovers trailers published on TheTVDB for movies and series.
pub struct TvdbDiscoverer {
    client: TvdbClient,
}

impl TvdbDiscoverer {
    pub fn new(api_key: String) -> Self {
        Self {
            client: TvdbClient::new(api_key),
        }
    }

    async fn find_id(
        &self,
        kind: LibraryKind,
        title: &str,
        year: Option<u16>,
    ) -> Result<Option<u64>, DiscoveryError> {
        let media_type = match kind {
            LibraryKind::Movie => "movie",
            LibraryKind::Series => "series",
        };
        let url = format!(
            "https://api4.thetvdb.com/v4/search?q={}&type={}",
            urlencoding::encode(title),
            media_type
        );

        debug!("Searching TheTVDB for {} ({:?})", title, year);
        let response = self.client.authenticated_get(&url).await?;
        if !response.status().is_success() {
            return Err(DiscoveryError::TvdbApiError(format!(
                "TVDB search returned status {}",
                response.status()
            )));
        }

        let envelope: SearchEnvelope = response.json().await.map_err(|e| {
            DiscoveryError::TvdbApiError(format!("Failed to parse TVDB search response: {}", e))
        })?;

        Ok(select_match(&envelope.data, title, year))
    }

    async fn fetch_extended(&self, path: &str) -> Result<ExtendedMedia, DiscoveryError> {
        let url = format!("https://api4.thetvdb.com/v4{}", path);
        debug!("Fetching TVDB extended data from: {}", url);
        let response = self.client.authenticated_get(&url).await?;
        if !response.status().is_success() {
            return Err(DiscoveryError::TvdbApiError(format!(
                "TVDB extended request returned status {}",
                response.status()
            )));
        }
        let envelope: ExtendedEnvelope = response.json().await.map_err(|e| {
            DiscoveryError::TvdbApiError(format!("Failed to parse TVDB extended response: {}", e))
        })?;
        Ok(envelope.data)
    }

    async fn discover_series(
        &self,
        query: &DiscoveryQuery,
    ) -> Result<Vec<VideoSource>, DiscoveryError> {
        let Some(series_id) = self
            .find_id(LibraryKind::Series, &query.title, query.year)
            .await?
        else {
            return Ok(Vec::new());
        };

        let extended = self
            .fetch_extended(&format!("/series/{}/extended", series_id))
            .await?;

        if let Some(season) = query.season {
            let Some(tvdb_season) = extended.seasons.iter().find(|s| s.number == season as u32)
            else {
                return Ok(Vec::new());
            };
            let season_extended = self
                .fetch_extended(&format!("/seasons/{}/extended", tvdb_season.id))
                .await?;
            return Ok(map_trailers(season_extended.trailers, Some(season)));
        }

        Ok(map_trailers(extended.trailers, None))
    }
}

impl CandidateSource for TvdbDiscoverer {
    async fn discover(&self, query: &DiscoveryQuery) -> Result<Vec<VideoSource>, DiscoveryError> {
        match query.kind {
            LibraryKind::Movie => {
                let Some(movie_id) = self
                    .find_id(LibraryKind::Movie, &query.title, query.year)
                    .await?
                else {
                    return Ok(Vec::new());
                };
                let extended = self
                    .fetch_extended(&format!("/movies/{}/extended", movie_id))
                    .await?;
                Ok(map_trailers(extended.trailers, None))
            }
            LibraryKind::Series => self.discover_series(query).await,
        }
    }
}

fn select_match(results: &[SearchResult], title: &str, year: Option<u16>) -> Option<u64> {
    let mut best: Option<((u8, u8), u64)> = None;
    for result in results {
        let score = FuzzyMatcher::get_similarity_score(title, &result.name);
        if score < 70 {
            continue;
        }
        let parsed_year = result.year.as_deref().and_then(|y| y.parse::<u16>().ok());
        let year_match = u8::from(year.is_some() && parsed_year == year);
        let id = result.tvdb_id.parse::<u64>().ok();
        let Some(id) = id else { continue };
        let rank = (year_match, score);
        if best.is_none_or(|(current, _)| rank > current) {
            best = Some((rank, id));
        }
    }
    best.map(|(_, id)| id)
}

fn map_trailers(trailers: Vec<TvdbTrailer>, season: Option<u8>) -> Vec<VideoSource> {
    trailers
        .into_iter()
        .filter(|t| t.url.starts_with("http"))
        .map(|t| {
            let title = if t.name.trim().is_empty() {
                "Trailer".to_string()
            } else {
                t.name
            };
            let category = title_matching::infer_category_from_title(&title)
                .unwrap_or(ContentCategory::Trailer);
            VideoSource {
                url: t.url,
                source_type: SourceType::TheTVDB,
                category,
                title,
                season_number: season,
                duration_secs: (t.runtime > 0).then_some(t.runtime),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(id: &str, name: &str, year: Option<&str>) -> SearchResult {
        SearchResult {
            tvdb_id: id.to_string(),
            name: name.to_string(),
            year: year.map(str::to_string),
        }
    }

    #[test]
    fn selects_matching_year_over_first_result() {
        let results = vec![
            result("553", "The Matrix Reloaded", Some("2003")),
            result("169", "The Matrix", Some("1999")),
        ];
        assert_eq!(select_match(&results, "The Matrix", Some(1999)), Some(169));
    }

    #[test]
    fn rejects_unrelated_titles() {
        let results = vec![result("1", "Completely Different Film", Some("1999"))];
        assert_eq!(select_match(&results, "The Matrix", Some(1999)), None);
    }

    #[test]
    fn maps_youtube_trailer() {
        let trailers = vec![TvdbTrailer {
            name: "Official Trailer".to_string(),
            url: "https://www.youtube.com/watch?v=abc".to_string(),
            runtime: 120,
        }];
        let sources = map_trailers(trailers, Some(2));
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].source_type, SourceType::TheTVDB);
        assert_eq!(sources[0].category, ContentCategory::Trailer);
        assert_eq!(sources[0].season_number, Some(2));
        assert_eq!(sources[0].duration_secs, Some(120));
    }

    #[test]
    fn skips_non_http_urls() {
        let trailers = vec![TvdbTrailer {
            name: "Broken".to_string(),
            url: "".to_string(),
            runtime: 0,
        }];
        assert!(map_trailers(trailers, None).is_empty());
    }

    #[test]
    fn parses_extended_envelope_with_trailers() {
        let json = r#"{"status":"success","data":{"trailers":[{"id":1,"name":"Trailer","url":"https://www.youtube.com/watch?v=x","language":"eng","runtime":0}]}}"#;
        let envelope: ExtendedEnvelope = serde_json::from_str(json).expect("parse extended");
        assert_eq!(envelope.data.trailers.len(), 1);
        assert_eq!(
            envelope.data.trailers[0].url,
            "https://www.youtube.com/watch?v=x"
        );
    }
}
