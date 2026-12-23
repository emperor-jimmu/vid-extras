// Special episode validation module
//
// Searches YouTube for candidate videos matching TVDB special episodes,
// scores them by title similarity and duration, and selects the best match.

use crate::discovery::fuzzy_matching::FuzzyMatcher;
use crate::discovery::special_searcher::SpecialSearcher;
use crate::discovery::tvdb::TvdbEpisodeExtended;
use crate::discovery::ytdlp::{DEFAULT_SEARCH_LIMIT, Platform, SearchHit, YtDlpSearch};
use log::{debug, info, warn};

/// Minimum duration in seconds for a movie-flagged special (10 minutes)
const MOVIE_MIN_DURATION_SECS: u32 = 600;

/// Minimum title similarity score (0-100) to consider a candidate
const MIN_TITLE_SIMILARITY: u8 = 60;

/// Result of selecting the best candidate for a special episode
#[derive(Debug, Clone)]
pub struct SelectedSpecial {
    /// The chosen video URL to download
    pub url: String,
    /// The video title from YouTube
    pub video_title: String,
    /// Duration in seconds
    pub duration: u32,
}

/// Searches YouTube for candidates and selects the best match per episode
pub struct SpecialValidator;

impl SpecialValidator {
    /// Search YouTube for candidates and select the best match for each episode.
    ///
    /// For each TVDB episode, this method:
    /// 1. Runs `yt-dlp --dump-json ytsearch5:{query}` to get metadata for 5 candidates
    /// 2. Tries each query variant (standard, fallback, movie, anime) until a match is found
    /// 3. Scores candidates by title similarity and duration requirements
    /// 4. Returns the single best URL per episode (or None if no match)
    pub(crate) async fn select_best_candidates(
        series_title: &str,
        episodes: &[TvdbEpisodeExtended],
        search: &YtDlpSearch,
    ) -> Vec<Option<SelectedSpecial>> {
        let mut results = Vec::with_capacity(episodes.len());

        for episode in episodes {
            let queries = SpecialSearcher::build_queries(series_title, episode);
            let mut best: Option<SelectedSpecial> = None;

            for query in &queries {
                let candidates = Self::fetch_candidates(query, search).await;
                if candidates.is_empty() {
                    debug!("No candidates for query: {}", query);
                    continue;
                }

                if let Some(selected) = Self::pick_best(&candidates, episode, series_title) {
                    let best_variant = episode
                        .name_variants()
                        .iter()
                        .map(|v| FuzzyMatcher::get_similarity_score(v, &selected.video_title))
                        .max()
                        .unwrap_or(0);
                    info!(
                        "S00E{:02} '{}': selected '{}' (similarity={}%, duration={}s)",
                        episode.number,
                        episode.name,
                        selected.video_title,
                        best_variant,
                        selected.duration,
                    );
                    best = Some(selected);
                    break; // First query that yields a valid match wins
                }
            }

            if best.is_none() {
                warn!(
                    "S00E{:02} '{}': no valid candidate found across {} queries",
                    episode.number,
                    episode.name,
                    queries.len()
                );
            }

            results.push(best);
        }

        results
    }

    /// Fetch search hits for a query; a search failure yields no candidates.
    async fn fetch_candidates(query: &str, search: &YtDlpSearch) -> Vec<SearchHit> {
        match search
            .search(Platform::YouTube, query, DEFAULT_SEARCH_LIMIT)
            .await
        {
            Ok(hits) => {
                debug!("Fetched {} candidates for query '{}'", hits.len(), query);
                hits
            }
            Err(e) => {
                debug!("yt-dlp search failed for '{}': {}", query, e);
                Vec::new()
            }
        }
    }

    /// Score and pick the best candidate for a given episode.
    ///
    /// Strips the series title from candidate video titles before comparing
    /// to the episode name, and tries all name variants (including English
    /// translations) to find the best match.
    fn pick_best(
        candidates: &[SearchHit],
        episode: &TvdbEpisodeExtended,
        series_title: &str,
    ) -> Option<SelectedSpecial> {
        let mut best: Option<(u32, SelectedSpecial)> = None;
        let name_variants = episode.name_variants();
        let normalized_series = FuzzyMatcher::normalize(series_title);

        for candidate in candidates {
            let duration_secs = candidate.duration_secs.unwrap_or(0);

            // Hard reject: movies must be >= 10 minutes
            if episode.is_movie == Some(true) && duration_secs < MOVIE_MIN_DURATION_SECS {
                debug!(
                    "Rejecting '{}': movie duration {}s < {}s",
                    candidate.title, duration_secs, MOVIE_MIN_DURATION_SECS
                );
                continue;
            }

            // Strip series title from candidate title before comparing
            let normalized_candidate = FuzzyMatcher::normalize(&candidate.title);
            let stripped_candidate = normalized_candidate
                .replacen(&normalized_series, "", 1)
                .trim()
                .to_string();

            // Use the stripped title if it's non-empty, otherwise fall back to original
            let compare_title = if stripped_candidate.is_empty() {
                &candidate.title
            } else {
                &stripped_candidate
            };

            // Try all name variants and take the best similarity
            let similarity = name_variants
                .iter()
                .map(|variant| FuzzyMatcher::get_similarity_score(variant, compare_title))
                .max()
                .unwrap_or(0);

            // Hard reject: title must meet minimum similarity
            if similarity < MIN_TITLE_SIMILARITY {
                debug!(
                    "Rejecting '{}': best similarity {}% < {}% (stripped: '{}')",
                    candidate.title, similarity, MIN_TITLE_SIMILARITY, compare_title
                );
                continue;
            }

            // Composite score: similarity is primary, duration bonus for movies
            let mut score = similarity as u32 * 10;

            // Bonus for movies with longer duration (closer to expected runtime)
            if episode.is_movie == Some(true) && duration_secs >= MOVIE_MIN_DURATION_SECS {
                // Prefer longer videos for movies (up to 3 hours)
                let duration_bonus = (duration_secs / 60).min(30);
                score += duration_bonus;
            }

            let selected = SelectedSpecial {
                url: candidate.url.clone(),
                video_title: candidate.title.clone(),
                duration: duration_secs,
            };

            if let Some((current_best_score, _)) = &best {
                if score > *current_best_score {
                    best = Some((score, selected));
                }
            } else {
                best = Some((score, selected));
            }
        }

        best.map(|(_, selected)| selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn episode(number: u8, name: &str, is_movie: Option<bool>) -> TvdbEpisodeExtended {
        TvdbEpisodeExtended {
            id: number as u64,
            number,
            name: name.to_string(),
            name_eng: None,
            aired: None,
            overview: None,
            absolute_number: None,
            airs_before_season: None,
            airs_after_season: None,
            airs_before_episode: None,
            is_movie,
        }
    }

    fn candidate(title: &str, duration: f64, url: &str) -> SearchHit {
        SearchHit {
            url: url.to_string(),
            title: title.to_string(),
            duration_secs: Some(duration as u32),
            resolution: None,
        }
    }

    #[test]
    fn test_pick_best_selects_highest_similarity() {
        let ep = episode(3, "THE LEVELING OF SOLO LEVELING Part 1", None);
        let candidates = vec![
            candidate("Random Anime Clip", 300.0, "https://yt/a"),
            candidate(
                "Solo Leveling THE LEVELING OF SOLO LEVELING Part 1 A Hunter Rises",
                1200.0,
                "https://yt/b",
            ),
            candidate("Solo Leveling Trailer", 90.0, "https://yt/c"),
        ];

        let result = SpecialValidator::pick_best(&candidates, &ep, "Solo Leveling");
        assert!(result.is_some());
        assert_eq!(result.as_ref().expect("should match").url, "https://yt/b");
    }

    #[test]
    fn test_pick_best_rejects_short_movie() {
        let ep = episode(2, "ReAwakening", Some(true));
        let candidates = vec![
            candidate("ReAwakening Trailer", 120.0, "https://yt/a"),
            candidate("ReAwakening Clip", 300.0, "https://yt/b"),
        ];

        // Both are under 10 minutes, should reject all for a movie
        let result = SpecialValidator::pick_best(&candidates, &ep, "Solo Leveling");
        assert!(result.is_none());
    }

    #[test]
    fn test_pick_best_accepts_long_movie() {
        let ep = episode(2, "ReAwakening", Some(true));
        let candidates = vec![
            candidate("ReAwakening Trailer", 120.0, "https://yt/a"),
            candidate("Solo Leveling ReAwakening", 7500.0, "https://yt/b"),
        ];

        let result = SpecialValidator::pick_best(&candidates, &ep, "Solo Leveling");
        assert!(result.is_some());
        assert_eq!(result.as_ref().expect("should match").url, "https://yt/b");
    }

    #[test]
    fn test_pick_best_rejects_low_similarity() {
        let ep = episode(1, "How to Get Stronger", None);
        let candidates = vec![candidate(
            "Completely Unrelated Video About Cooking",
            600.0,
            "https://yt/a",
        )];

        let result = SpecialValidator::pick_best(&candidates, &ep, "Solo Leveling");
        assert!(result.is_none());
    }

    #[test]
    fn test_pick_best_non_movie_allows_short_duration() {
        let ep = episode(1, "How to Get Stronger", None);
        let candidates = vec![candidate(
            "How to Get Stronger Recap",
            300.0,
            "https://yt/a",
        )];

        let result = SpecialValidator::pick_best(&candidates, &ep, "Some Series");
        assert!(result.is_some());
    }

    #[test]
    fn test_pick_best_movie_boundary_600s() {
        let ep = episode(2, "ReAwakening", Some(true));

        // Exactly 600s should pass
        let pass = vec![candidate("ReAwakening", 600.0, "https://yt/a")];
        assert!(SpecialValidator::pick_best(&pass, &ep, "Test").is_some());

        // 599s should fail
        let fail = vec![candidate("ReAwakening", 599.0, "https://yt/b")];
        assert!(SpecialValidator::pick_best(&fail, &ep, "Test").is_none());
    }

    #[test]
    fn test_pick_best_empty_candidates() {
        let ep = episode(1, "Test", None);
        let result = SpecialValidator::pick_best(&[], &ep, "Test");
        assert!(result.is_none());
    }

    #[test]
    fn test_pick_best_prefers_longer_movie() {
        let ep = episode(2, "ReAwakening", Some(true));
        let candidates = vec![
            candidate("ReAwakening", 700.0, "https://yt/short"),
            candidate("ReAwakening", 7500.0, "https://yt/full"),
        ];

        let result = SpecialValidator::pick_best(&candidates, &ep, "Test");
        assert!(result.is_some());
        // Should prefer the longer one due to duration bonus
        assert_eq!(
            result.as_ref().expect("should match").url,
            "https://yt/full"
        );
    }

    #[test]
    fn test_pick_best_strips_series_title() {
        // Episode name is Japanese, but English translation is available
        let mut ep = episode(1, "強くなる方法", None);
        ep.name_eng = Some("How to Get Stronger".to_string());

        // Candidate title contains the series name + episode name in English
        let candidates = vec![candidate(
            "Solo Leveling How to Get Stronger Special",
            600.0,
            "https://yt/a",
        )];

        // After stripping "Solo Leveling", the candidate becomes "How to Get Stronger Special"
        // which should match the English variant "How to Get Stronger"
        let result = SpecialValidator::pick_best(&candidates, &ep, "Solo Leveling");
        assert!(result.is_some());
    }

    #[test]
    fn test_pick_best_uses_english_variant() {
        // Episode with Japanese name and English translation
        let mut ep = episode(2, "再覚醒", Some(true));
        ep.name_eng = Some("ReAwakening".to_string());

        let candidates = vec![candidate(
            "Solo Leveling ReAwakening",
            7500.0,
            "https://yt/a",
        )];

        let result = SpecialValidator::pick_best(&candidates, &ep, "Solo Leveling");
        assert!(result.is_some());
    }
}
