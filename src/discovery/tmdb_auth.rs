//! Shared TMDB request authentication.
//!
//! TMDB accepts v3 API keys (32-char hex) as the `api_key` query parameter and
//! v4 read access tokens (JWTs) as a Bearer header. Users supply either, so
//! choose based on the token shape.

use reqwest::{Client, RequestBuilder};

/// Build a GET request authenticated with the configured TMDB credential.
pub(super) fn get(client: &Client, url: &str, api_key: &str) -> RequestBuilder {
    if is_bearer_token(api_key) {
        client.get(url).bearer_auth(api_key)
    } else {
        let mut parsed = reqwest::Url::parse(url).expect("TMDB endpoint URL should be valid");
        parsed.query_pairs_mut().append_pair("api_key", api_key);
        client.get(parsed)
    }
}

fn is_bearer_token(api_key: &str) -> bool {
    api_key.starts_with("eyJ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v3_key_uses_query_parameter() {
        assert!(!is_bearer_token("0123456789abcdef0123456789abcdef"));
    }

    #[test]
    fn jwt_token_uses_bearer_auth() {
        assert!(is_bearer_token("eyJhbGciOiJIUzI1NiJ9.payload.sig"));
    }

    #[test]
    fn get_appends_v3_key_to_existing_query() {
        let client = Client::new();
        let request = get(
            &client,
            "https://api.themoviedb.org/3/search/movie?query=Matrix",
            "abc123",
        )
        .build()
        .expect("build request");
        let url = request.url().to_string();
        assert!(url.contains("query=Matrix"));
        assert!(url.contains("api_key=abc123"));
        assert!(
            request
                .headers()
                .get(reqwest::header::AUTHORIZATION)
                .is_none()
        );
    }

    #[test]
    fn get_attaches_jwt_as_header() {
        let client = Client::new();
        let token = "eyJhbGciOiJIUzI1NiJ9.payload.sig";
        let request = get(&client, "https://api.themoviedb.org/3/search/movie", token)
            .build()
            .expect("build request");
        assert_eq!(
            request
                .headers()
                .get(reqwest::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok()),
            Some("Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig")
        );
    }
}
