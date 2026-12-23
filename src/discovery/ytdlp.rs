//! One adapter for yt-dlp platform searches.
//!
//! Callers pass a platform, query and limit; this module owns the yt-dlp flags,
//! subprocess execution, retry, cookie passing and JSON-lines parsing.

use crate::error::DiscoveryError;
use log::{debug, error};
use std::future::Future;
use std::process::Output;

use super::retry::retry_with_backoff;

pub(crate) const DEFAULT_SEARCH_LIMIT: u8 = 5;
const SEARCH_RETRIES: u8 = 3;
const SEARCH_RETRY_DELAY_MS: u64 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Platform {
    YouTube,
    Bilibili,
}

impl Platform {
    fn target_prefix(self) -> &'static str {
        match self {
            Platform::YouTube => "ytsearch",
            Platform::Bilibili => "bilisearch",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Resolution {
    pub width: u32,
    pub height: u32,
}

/// A raw video record from a platform search, before a Source turns it into a Candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SearchHit {
    pub url: String,
    pub title: String,
    pub duration_secs: Option<u32>,
    pub resolution: Option<Resolution>,
}

#[derive(Debug, Clone)]
pub(crate) struct SearchOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Clone)]
pub(crate) struct YtDlpSearch {
    cookies_from_browser: Option<String>,
}

impl YtDlpSearch {
    pub fn new(cookies_from_browser: Option<String>) -> Self {
        Self {
            cookies_from_browser,
        }
    }

    #[cfg(test)]
    pub(crate) fn cookies(&self) -> Option<&str> {
        self.cookies_from_browser.as_deref()
    }

    pub async fn search(
        &self,
        platform: Platform,
        query: &str,
        limit: u8,
    ) -> Result<Vec<SearchHit>, DiscoveryError> {
        self.search_with(
            platform,
            query,
            limit,
            SEARCH_RETRIES,
            SEARCH_RETRY_DELAY_MS,
            run_ytdlp,
        )
        .await
    }

    async fn search_with<F, Fut>(
        &self,
        platform: Platform,
        query: &str,
        limit: u8,
        retries: u8,
        retry_delay_ms: u64,
        mut runner: F,
    ) -> Result<Vec<SearchHit>, DiscoveryError>
    where
        F: FnMut(Vec<String>) -> Fut,
        Fut: Future<Output = Result<SearchOutput, DiscoveryError>>,
    {
        let args = self.build_args(platform, query, limit);
        let output = retry_with_backoff(retries, retry_delay_ms, move || {
            let fut = runner(args.clone());
            async move {
                let output = fut.await?;
                if output.success {
                    Ok(output)
                } else {
                    let stderr = output.stderr.trim().to_string();
                    error!("yt-dlp search failed: {}", stderr);
                    Err(DiscoveryError::YtDlpError(format!(
                        "yt-dlp search failed: {}",
                        stderr
                    )))
                }
            }
        })
        .await?;

        Ok(parse_hits(&output.stdout))
    }

    fn build_args(&self, platform: Platform, query: &str, limit: u8) -> Vec<String> {
        let mut args = vec![
            "--dump-json".to_string(),
            "--no-playlist".to_string(),
            "--skip-download".to_string(),
            "--remote-components".to_string(),
            "ejs:github".to_string(),
            // yt-dlp enables only deno by default; enable node as a fallback runtime.
            "--js-runtimes".to_string(),
            "node".to_string(),
            format!("{}{}:{}", platform.target_prefix(), limit, query),
        ];
        if let Some(browser) = &self.cookies_from_browser {
            args.push("--cookies-from-browser".to_string());
            args.push(browser.clone());
        }
        args
    }
}

async fn run_ytdlp(args: Vec<String>) -> Result<SearchOutput, DiscoveryError> {
    let output: Output = tokio::process::Command::new("yt-dlp")
        .args(&args)
        .output()
        .await
        .map_err(|e| {
            error!("Failed to execute yt-dlp: {}", e);
            DiscoveryError::YtDlpError(format!("Failed to execute yt-dlp: {}", e))
        })?;

    Ok(SearchOutput {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn parse_hits(stdout: &str) -> Vec<SearchHit> {
    let mut hits = Vec::new();

    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        let json = match serde_json::from_str::<serde_json::Value>(line) {
            Ok(json) => json,
            Err(e) => {
                debug!("Skipping malformed yt-dlp search row: {}", e);
                continue;
            }
        };

        let url = json["webpage_url"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| json["url"].as_str().filter(|s| !s.is_empty()))
            .unwrap_or("")
            .to_string();
        if url.is_empty() {
            continue;
        }

        let resolution = match (json["width"].as_u64(), json["height"].as_u64()) {
            (Some(width), Some(height)) => Some(Resolution {
                width: width as u32,
                height: height as u32,
            }),
            _ => None,
        };

        hits.push(SearchHit {
            url,
            title: json["title"].as_str().unwrap_or("Unknown").to_string(),
            duration_secs: json["duration"].as_u64().map(|d| d as u32),
            resolution,
        });
    }

    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn parse_hits_skips_malformed_and_missing_url() {
        let stdout = "not json\n{\"title\":\"No URL\"}\n";
        assert!(parse_hits(stdout).is_empty());
    }

    #[test]
    fn parse_hits_prefers_webpage_url_then_url() {
        let stdout = concat!(
            "{\"webpage_url\":\"https://yt/page\",\"url\":\"https://yt/direct\",\"title\":\"A\"}\n",
            "{\"url\":\"https://yt/only\",\"title\":\"B\"}\n"
        );
        let hits = parse_hits(stdout);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].url, "https://yt/page");
        assert_eq!(hits[1].url, "https://yt/only");
    }

    #[test]
    fn parse_hits_maps_optional_metadata() {
        let stdout = concat!(
            "{\"webpage_url\":\"https://yt/a\",\"title\":\"A\",\"duration\":120,\"width\":1920,\"height\":1080}\n",
            "{\"webpage_url\":\"https://yt/b\",\"title\":\"B\",\"width\":1920}\n"
        );
        let hits = parse_hits(stdout);
        assert_eq!(hits[0].duration_secs, Some(120));
        assert_eq!(
            hits[0].resolution,
            Some(Resolution {
                width: 1920,
                height: 1080
            })
        );
        assert_eq!(hits[1].duration_secs, None);
        assert_eq!(hits[1].resolution, None);
    }

    #[test]
    fn build_args_formats_search_target_and_cookies() {
        let search = YtDlpSearch::new(Some("chrome".to_string()));
        let args = search.build_args(Platform::Bilibili, "query text", 5);
        assert!(args.contains(&"bilisearch5:query text".to_string()));
        assert!(!args.iter().any(|a| a == "--flat-playlist"));
        let cookie_index = args
            .iter()
            .position(|a| a == "--cookies-from-browser")
            .expect("cookie flag present");
        assert_eq!(args[cookie_index + 1], "chrome");
    }

    #[allow(clippy::type_complexity)]
    fn runner_returning(
        outputs: Vec<SearchOutput>,
    ) -> (
        impl FnMut(Vec<String>) -> std::future::Ready<Result<SearchOutput, DiscoveryError>>,
        Arc<AtomicUsize>,
    ) {
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = attempts.clone();
        let outputs = Arc::new(outputs);
        let runner = move |_args: Vec<String>| {
            let index = counter.fetch_add(1, Ordering::SeqCst);
            let output = outputs
                .get(index)
                .or_else(|| outputs.last())
                .cloned()
                .unwrap_or(SearchOutput {
                    success: true,
                    stdout: String::new(),
                    stderr: String::new(),
                });
            std::future::ready(Ok(output))
        };
        (runner, attempts)
    }

    #[tokio::test]
    async fn search_with_retries_failed_exit_then_parses_hits() {
        let search = YtDlpSearch::new(None);
        let (runner, attempts) = runner_returning(vec![
            SearchOutput {
                success: false,
                stdout: String::new(),
                stderr: "temporary".to_string(),
            },
            SearchOutput {
                success: true,
                stdout: "{\"webpage_url\":\"https://yt/1\",\"title\":\"Hit\"}\n".to_string(),
                stderr: String::new(),
            },
        ]);

        let hits = search
            .search_with(Platform::YouTube, "q", 5, 3, 0, runner)
            .await
            .expect("second attempt succeeds");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://yt/1");
    }

    #[tokio::test]
    async fn search_with_exhausts_retries_on_failure() {
        let search = YtDlpSearch::new(None);
        let (runner, attempts) = runner_returning(vec![SearchOutput {
            success: false,
            stdout: String::new(),
            stderr: "permanent".to_string(),
        }]);

        let err = search
            .search_with(Platform::YouTube, "q", 5, 3, 0, runner)
            .await
            .expect_err("failure should surface");
        assert!(err.to_string().contains("permanent"));
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn search_with_does_not_retry_empty_success() {
        let search = YtDlpSearch::new(None);
        let (runner, attempts) = runner_returning(vec![SearchOutput {
            success: true,
            stdout: String::new(),
            stderr: String::new(),
        }]);

        let hits = search
            .search_with(Platform::YouTube, "q", 5, 3, 0, runner)
            .await
            .expect("empty result is ok");
        assert!(hits.is_empty());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }
}
