// Bilibili content discoverer - searches Bilibili via yt-dlp for movie/series extras.
// Bilibili is a Chinese video platform that hosts movie extras, documentaries, and interviews.

use crate::error::DiscoveryError;
use crate::models::{ContentCategory, SourceType, VideoSource};
use log::{debug, info};

use super::orchestrator::{CandidateSource, DiscoveryQuery};
use super::title_matching;
use super::ytdlp::{DEFAULT_SEARCH_LIMIT, Platform, YtDlpSearch};

/// Bilibili content discoverer
/// Uses yt-dlp to search Bilibili (Chinese: 哔哩哔哩, aka "B站")
#[derive(Clone)]
pub struct BilibiliDiscoverer {
    search: YtDlpSearch,
}

impl BilibiliDiscoverer {
    pub fn new(cookies_from_browser: Option<String>) -> Self {
        Self {
            search: YtDlpSearch::new(cookies_from_browser),
        }
    }

    fn build_search_queries(title: &str, year: u16) -> Vec<(String, ContentCategory)> {
        vec![
            (
                format!("{} {} 删除片段", title, year),
                ContentCategory::DeletedScene,
            ),
            (
                format!("{} {} 幕后花絮", title, year),
                ContentCategory::BehindTheScenes,
            ),
            (
                format!("{} {} 预告片", title, year),
                ContentCategory::Trailer,
            ),
            (
                format!("{} {} 访谈", title, year),
                ContentCategory::Interview,
            ),
            (
                format!("{} {} 纪录片", title, year),
                ContentCategory::Featurette,
            ),
            (
                format!("{} {} 花絮", title, year),
                ContentCategory::BehindTheScenes,
            ),
        ]
    }
}

impl Default for BilibiliDiscoverer {
    fn default() -> Self {
        Self::new(None)
    }
}

#[allow(async_fn_in_trait)]
impl CandidateSource for BilibiliDiscoverer {
    async fn discover(&self, query: &DiscoveryQuery) -> Result<Vec<VideoSource>, DiscoveryError> {
        let title = &query.title;
        let year = query.year.unwrap_or(0);
        info!("Searching Bilibili for: {} ({})", title, year);

        let queries = Self::build_search_queries(title, year);
        let mut all_sources = Vec::new();

        for (query, _category) in &queries {
            match self
                .search
                .search(Platform::Bilibili, query, DEFAULT_SEARCH_LIMIT)
                .await
            {
                Ok(hits) => {
                    for hit in hits {
                        let Some(duration) = hit.duration_secs else {
                            continue;
                        };
                        // Duration filter: 30s–40min (exclude full films and shorts)
                        if !(30..=2400).contains(&duration) {
                            continue;
                        }

                        let category = title_matching::infer_category_from_title(&hit.title)
                            .unwrap_or(ContentCategory::Extras);

                        if hit.url.contains("bilibili.com") {
                            all_sources.push(VideoSource {
                                url: hit.url,
                                title: hit.title,
                                category,
                                source_type: SourceType::Bilibili,
                                season_number: None,
                                duration_secs: Some(duration),
                            });
                        }
                    }
                }
                Err(e) => {
                    debug!("Bilibili query '{}' failed: {}", query, e);
                }
            }
        }

        let mut seen = std::collections::HashSet::new();
        all_sources.retain(|s| seen.insert(s.url.clone()));

        info!("Found {} sources from Bilibili", all_sources.len());
        Ok(all_sources)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_search_queries() {
        let queries = BilibiliDiscoverer::build_search_queries("Inception", 2010);
        assert!(!queries.is_empty());
        assert!(
            queries
                .iter()
                .all(|(q, _)| q.contains("Inception") && q.contains("2010"))
        );
    }
}
