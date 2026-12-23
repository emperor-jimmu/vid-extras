// Reddit discoverer — searches Reddit link posts through a real browser context
// driven by the Playwright CLI. Reddit blocks plain HTTP clients with an
// anti-bot challenge, so the search JSON is fetched from inside Playwright
// using a persistent browser profile (`.cache/reddit_browser`).

use crate::error::DiscoveryError;
use crate::models::{ContentCategory, SourceType, VideoSource};
use log::{debug, info};
use serde::Deserialize;
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use super::orchestrator::{CandidateSource, DiscoveryQuery};
use super::title_matching;

const SESSION_NAME: &str = "extras-reddit";
const BROWSER_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Deserialize)]
struct RedditPost {
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    selftext: String,
    #[serde(default)]
    permalink: String,
    #[serde(default)]
    is_video: bool,
    #[serde(default)]
    domain: String,
}

#[derive(Debug, Deserialize)]
struct RedditBrowserResult {
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    posts: Vec<RedditPost>,
}

/// Discovers video links posted on Reddit.
pub struct RedditDiscoverer {
    lock: Arc<tokio::sync::Mutex<()>>,
    profile_dir: PathBuf,
}

impl Default for RedditDiscoverer {
    fn default() -> Self {
        Self::new()
    }
}

impl RedditDiscoverer {
    pub fn new() -> Self {
        Self {
            lock: Arc::new(tokio::sync::Mutex::new(())),
            profile_dir: PathBuf::from(".cache").join("reddit_browser"),
        }
    }

    fn search_query(title: &str, year: u16) -> String {
        if year == 0 {
            title.to_string()
        } else {
            format!("{} {}", title, year)
        }
    }

    fn browser_script(queries: &[String]) -> String {
        let queries_json = serde_json::to_string(queries).unwrap_or_else(|_| "[]".to_string());
        format!(
            r#"async (page) => {{
  const queries = {queries_json};
  const posts = [];
  for (const q of queries) {{
    const url = "https://www.reddit.com/search.json?q=" + encodeURIComponent(q) + "&limit=25&sort=relevance&raw_json=1";
    const resp = await page.request.get(url);
    if (resp.status() !== 200) {{
      return {{ error: "Reddit search returned HTTP " + resp.status(), posts: [] }};
    }}
    const text = await resp.text();
    let data;
    try {{
      data = JSON.parse(text);
    }} catch (e) {{
      return {{ error: "Reddit returned a non-JSON response (challenge page)", posts: [] }};
    }}
    const children = (data && data.data && data.data.children) || [];
    for (const child of children) {{
      const d = (child && child.data) || {{}};
      posts.push({{
        title: d.title || "",
        url: d.url_overridden_by_dest || d.url || "",
        selftext: d.selftext || "",
        permalink: d.permalink || "",
        is_video: !!d.is_video,
        domain: d.domain || ""
      }});
    }}
  }}
  return {{ error: null, posts }};
}}"#
        )
    }

    async fn run_cli(args: &[String]) -> Result<String, DiscoveryError> {
        let mut cmd = if cfg!(windows) {
            let mut c = tokio::process::Command::new("cmd");
            c.arg("/C").arg("npx");
            c
        } else {
            tokio::process::Command::new("npx")
        };
        cmd.args(["--yes", "playwright", "cli"])
            .args(args)
            .stdin(Stdio::null());

        let output = tokio::time::timeout(BROWSER_TIMEOUT, cmd.output())
            .await
            .map_err(|_| DiscoveryError::ApiError("Playwright command timed out".to_string()))?
            .map_err(|e| {
                DiscoveryError::ApiError(format!(
                    "Failed to run Playwright via npx (is Node.js installed?): {}",
                    e
                ))
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let detail = if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                stderr.trim()
            };
            return Err(DiscoveryError::ApiError(format!(
                "Playwright command failed: {}",
                detail
            )));
        }

        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    async fn browser_search(
        &self,
        query: &DiscoveryQuery,
    ) -> Result<Vec<VideoSource>, DiscoveryError> {
        let queries = vec![Self::search_query(&query.title, query.year.unwrap_or(0))];
        let script = Self::browser_script(&queries);
        let script_path =
            std::env::temp_dir().join(format!("extras_reddit_{}.js", std::process::id()));
        tokio::fs::write(&script_path, script).await.map_err(|e| {
            DiscoveryError::ApiError(format!("Failed to write Reddit browser script: {}", e))
        })?;

        tokio::fs::create_dir_all(&self.profile_dir)
            .await
            .map_err(|e| {
                DiscoveryError::ApiError(format!("Failed to create profile dir: {}", e))
            })?;

        let profile = self.profile_dir.to_string_lossy().to_string();
        let session = format!("-s={}", SESSION_NAME);

        // Clear any stale session left by a previous crash.
        let _ = Self::run_cli(&[session.clone(), "close".to_string()]).await;

        let result = async {
            let open_args = vec![
                session.clone(),
                "open".to_string(),
                "--persistent".to_string(),
                "--profile".to_string(),
                profile,
            ];
            Self::run_cli(&open_args).await?;

            let script_arg = script_path.to_string_lossy().to_string();
            let run_args = vec![
                session.clone(),
                "run-code".to_string(),
                "--filename".to_string(),
                script_arg,
                "--json".to_string(),
            ];
            let output = Self::run_cli(&run_args).await?;

            let raw: serde_json::Value = serde_json::from_str(output.trim()).map_err(|e| {
                DiscoveryError::ApiError(format!(
                    "Failed to parse Playwright output: {} (output: {})",
                    e,
                    output.trim()
                ))
            })?;

            if let Some(err) = raw.get("error").and_then(|v| v.as_str())
                && raw.get("result").is_none()
            {
                return Err(DiscoveryError::ApiError(format!(
                    "Reddit browser search failed: {}",
                    err
                )));
            }

            let result_str = raw
                .get("result")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    DiscoveryError::ApiError(format!(
                        "Playwright returned no result (output: {})",
                        output.trim()
                    ))
                })?;

            let parsed: RedditBrowserResult =
                serde_json::from_str(result_str).map_err(|e| {
                    DiscoveryError::ApiError(format!(
                        "Failed to parse Reddit browser result: {}",
                        e
                    ))
                })?;

            if let Some(error) = parsed.error {
                return Err(DiscoveryError::ApiError(format!(
                    "Reddit search failed ({}). If Reddit shows a bot challenge, pre-authenticate the browser profile once with: npx playwright cli -s={} open --headed --persistent --profile {} https://www.reddit.com",
                    error, SESSION_NAME, self.profile_dir.display()
                )));
            }

            Ok(posts_to_sources(
                &parsed.posts,
                &query.title,
                query.year.unwrap_or(0),
            ))
        }
        .await;

        let _ = Self::run_cli(&[session, "close".to_string()]).await;
        let _ = tokio::fs::remove_file(&script_path).await;
        result
    }
}

impl CandidateSource for RedditDiscoverer {
    async fn discover(&self, query: &DiscoveryQuery) -> Result<Vec<VideoSource>, DiscoveryError> {
        if query.season.is_some() {
            return Ok(Vec::new());
        }
        let _guard = self.lock.lock().await;
        debug!("Reddit: searching for {} ({:?})", query.title, query.year);
        let sources = self.browser_search(query).await?;
        info!("Reddit: found {} extras for {}", sources.len(), query.title);
        Ok(sources)
    }
}

fn posts_to_sources(posts: &[RedditPost], movie_title: &str, year: u16) -> Vec<VideoSource> {
    let mut seen = HashSet::new();
    let mut sources = Vec::new();

    for post in posts {
        if !title_matching::contains_movie_title(&post.title, movie_title) {
            continue;
        }
        if title_matching::contains_excluded_keywords(&post.title) {
            continue;
        }
        if year > 0 && title_matching::mentions_different_year(&post.title, year) {
            continue;
        }
        let category = title_matching::infer_category_from_title(&post.title)
            .unwrap_or(ContentCategory::Extras);

        let mut urls = Vec::new();
        if post.is_video || post.domain.eq_ignore_ascii_case("v.redd.it") {
            if !post.permalink.is_empty() {
                urls.push(format!("https://www.reddit.com{}", post.permalink));
            }
        } else if is_video_url(&post.url) {
            urls.push(post.url.clone());
        }
        for link in extract_urls(&post.selftext) {
            if is_video_url(&link) {
                urls.push(link);
            }
        }

        for url in urls {
            if !seen.insert(url.clone()) {
                continue;
            }
            sources.push(VideoSource {
                url,
                source_type: SourceType::Reddit,
                category,
                title: post.title.clone(),
                season_number: None,
                duration_secs: None,
            });
        }
    }

    sources
}

fn extract_urls(text: &str) -> Vec<String> {
    static URL_RE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#"https?://[^\s\)\]"'<>]+"#).expect("valid regex"));
    URL_RE
        .find_iter(text)
        .map(|m| m.as_str().trim_end_matches(['.', ',', ';']).to_string())
        .collect()
}

fn is_video_url(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let host = host.strip_prefix("m.").unwrap_or(host);
    const HOSTS: [&str; 6] = [
        "youtube.com",
        "youtu.be",
        "vimeo.com",
        "dailymotion.com",
        "dai.ly",
        "nicovideo.jp",
    ];
    HOSTS
        .iter()
        .any(|domain| host == *domain || host.ends_with(&format!(".{}", domain)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(
        title: &str,
        url: &str,
        selftext: &str,
        permalink: &str,
        is_video: bool,
        domain: &str,
    ) -> RedditPost {
        RedditPost {
            title: title.to_string(),
            url: url.to_string(),
            selftext: selftext.to_string(),
            permalink: permalink.to_string(),
            is_video,
            domain: domain.to_string(),
        }
    }

    #[test]
    fn maps_direct_youtube_link_post() {
        let posts = vec![post(
            "The Matrix (1999) Official Trailer",
            "https://www.youtube.com/watch?v=abc",
            "",
            "/r/movies/comments/1/x/",
            false,
            "youtube.com",
        )];
        let sources = posts_to_sources(&posts, "The Matrix", 1999);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].source_type, SourceType::Reddit);
        assert_eq!(sources[0].category, ContentCategory::Trailer);
        assert_eq!(sources[0].url, "https://www.youtube.com/watch?v=abc");
    }

    #[test]
    fn maps_reddit_hosted_video_to_permalink() {
        let posts = vec![post(
            "The Matrix Behind the Scenes",
            "https://v.redd.it/xyz",
            "",
            "/r/movies/comments/2/y/",
            true,
            "v.redd.it",
        )];
        let sources = posts_to_sources(&posts, "The Matrix", 1999);
        assert_eq!(sources.len(), 1);
        assert_eq!(
            sources[0].url,
            "https://www.reddit.com/r/movies/comments/2/y/"
        );
        assert_eq!(sources[0].category, ContentCategory::BehindTheScenes);
    }

    #[test]
    fn extracts_links_from_selftext() {
        let posts = vec![post(
            "The Matrix Featurette",
            "https://www.reddit.com/r/movies/comments/3/z/",
            "Watch it here: https://vimeo.com/12345.",
            "/r/movies/comments/3/z/",
            false,
            "self.movies",
        )];
        let sources = posts_to_sources(&posts, "The Matrix", 1999);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].url, "https://vimeo.com/12345");
    }

    #[test]
    fn ignores_unrelated_posts_and_non_video_hosts() {
        let posts = vec![
            post(
                "Inception Trailer",
                "https://youtube.com/watch?v=x",
                "",
                "/p",
                false,
                "youtube.com",
            ),
            post(
                "The Matrix Article",
                "https://example.com/article",
                "",
                "/p2",
                false,
                "example.com",
            ),
        ];
        assert!(posts_to_sources(&posts, "The Matrix", 1999).is_empty());
    }

    #[test]
    fn video_host_allowlist_handles_subdomains() {
        assert!(is_video_url("https://m.youtube.com/watch?v=abc"));
        assert!(is_video_url("https://youtu.be/abc"));
        assert!(!is_video_url("https://notyoutube.com/watch?v=abc"));
        assert!(!is_video_url("https://www.reddit.com/r/movies"));
    }
}
