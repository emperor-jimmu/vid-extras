// YouTube content discoverer

use crate::error::DiscoveryError;
use crate::models::{ContentCategory, SourceType, VideoSource};
use log::{debug, error, info};

use super::orchestrator::{CandidateSource, DiscoveryQuery};
use super::title_matching;
use super::ytdlp::{DEFAULT_SEARCH_LIMIT, Platform, Resolution, YtDlpSearch};

/// YouTube content discoverer
#[derive(Clone)]
pub struct YoutubeDiscoverer {
    search: YtDlpSearch,
}

impl Default for YoutubeDiscoverer {
    fn default() -> Self {
        Self::new()
    }
}

impl YoutubeDiscoverer {
    /// Create a new YouTube discoverer without cookie authentication
    pub fn new() -> Self {
        Self {
            search: YtDlpSearch::new(None),
        }
    }

    /// Create a new YouTube discoverer with browser cookie authentication
    pub fn with_cookies(browser: String) -> Self {
        Self {
            search: YtDlpSearch::new(Some(browser)),
        }
    }

    /// Build search queries for different content types
    fn build_search_queries(title: &str, year: u16) -> Vec<(String, ContentCategory)> {
        vec![
            (
                format!("{} {} deleted scenes", title, year),
                ContentCategory::DeletedScene,
            ),
            (
                format!("{} {} behind the scenes", title, year),
                ContentCategory::BehindTheScenes,
            ),
            (
                format!("{} {} cast interview", title, year),
                ContentCategory::Interview,
            ),
        ]
    }

    /// Check if duration is within acceptable range (30s - 40min)
    fn is_duration_valid(duration_secs: u32) -> bool {
        (30..=2400).contains(&duration_secs) // 40 minutes = 2400 seconds
    }

    /// Check if video is a YouTube Short (duration < 60s and vertical aspect ratio)
    fn is_youtube_short(duration_secs: u32, resolution: Option<Resolution>) -> bool {
        // YouTube Shorts are typically < 60 seconds and have vertical aspect ratio (9:16 or similar)
        if duration_secs >= 60 {
            return false;
        }

        // Check for vertical aspect ratio (height > width); unknown resolution is not short
        resolution.is_some_and(|r| r.height > r.width)
    }

    /// Filter a video based on all criteria
    fn should_include_video(
        video_title: &str,
        movie_title: &str,
        duration_secs: u32,
        resolution: Option<Resolution>,
        expected_year: u16,
    ) -> bool {
        // Check if movie title is in video title (with normalization)
        if !title_matching::contains_movie_title(video_title, movie_title) {
            debug!(
                "Excluding '{}' - does not contain movie title '{}' (normalized)",
                video_title, movie_title
            );
            return false;
        }
        // Fallback: Check for sequel numbers even if no collection info available
        if title_matching::mentions_sequel_number(video_title, movie_title) {
            debug!(
                "Excluding '{}' - mentions sequel number (fallback detection)",
                video_title
            );
            return false;
        }

        // Check duration range
        if !Self::is_duration_valid(duration_secs) {
            debug!(
                "Excluding '{}' - duration {}s out of range (30s-2400s)",
                video_title, duration_secs
            );
            return false;
        }

        // Check for excluded keywords
        if title_matching::contains_excluded_keywords(video_title) {
            debug!("Excluding '{}' - contains excluded keyword", video_title);
            return false;
        }

        // Check if it mentions a different year (potential sequel)
        if title_matching::mentions_different_year(video_title, expected_year) {
            debug!(
                "Excluding '{}' - mentions different year (expected: {})",
                video_title, expected_year
            );
            return false;
        }

        // Check if it's a YouTube Short
        if Self::is_youtube_short(duration_secs, resolution) {
            debug!("Excluding '{}' - detected as YouTube Short", video_title);
            return false;
        }

        debug!("Including '{}' - passed all filters", video_title);
        true
    }

    /// Search YouTube for a specific query
    async fn search_youtube(
        &self,
        query: &str,
        movie_title: &str,
        category: ContentCategory,
        expected_year: u16,
    ) -> Result<Vec<VideoSource>, DiscoveryError> {
        debug!("Searching YouTube with query: {}", query);

        let hits = self
            .search
            .search(Platform::YouTube, query, DEFAULT_SEARCH_LIMIT)
            .await?;
        let mut sources = Vec::new();

        for hit in hits {
            let Some(duration) = hit.duration_secs else {
                debug!("Skipping '{}' - missing duration", hit.title);
                continue;
            };

            if Self::should_include_video(
                &hit.title,
                movie_title,
                duration,
                hit.resolution,
                expected_year,
            ) {
                // Infer category from the video's actual title rather than
                // blindly trusting the search query category.
                let resolved_category =
                    title_matching::infer_category_from_title(&hit.title).unwrap_or(category);

                sources.push(VideoSource {
                    url: hit.url,
                    source_type: SourceType::YouTube,
                    category: resolved_category,
                    title: hit.title,
                    season_number: None,
                    duration_secs: Some(duration),
                });
                debug!("Added YouTube video: {}", sources.last().unwrap().title);
            }
        }

        Ok(sources)
    }

    /// Discover YouTube content for a movie
    async fn discover_youtube(
        &self,
        title: &str,
        year: u16,
    ) -> Result<Vec<VideoSource>, DiscoveryError> {
        info!("Discovering YouTube content for: {} ({})", title, year);

        let queries = Self::build_search_queries(title, year);
        let mut all_sources = Vec::new();

        for (query, category) in queries {
            match self.search_youtube(&query, title, category, year).await {
                Ok(mut sources) => {
                    info!(
                        "Found {} YouTube videos for query: {}",
                        sources.len(),
                        query
                    );
                    all_sources.append(&mut sources);
                }
                Err(e) => {
                    error!("YouTube search failed for query '{}': {}", query, e);
                }
            }
        }

        info!(
            "Discovered {} YouTube sources for: {} ({})",
            all_sources.len(),
            title,
            year
        );
        Ok(all_sources)
    }
}

impl CandidateSource for YoutubeDiscoverer {
    async fn discover(&self, query: &DiscoveryQuery) -> Result<Vec<VideoSource>, DiscoveryError> {
        self.discover_youtube(&query.title, query.year.unwrap_or(0))
            .await
    }
}
