# Metadata & extras sources review (2026-12-23)

Live probes against current adapters plus a scan of additional sources. No code changed.

## Current integrations — live verification

| Source | Probe | Result |
|---|---|---|
| TMDB | `/search/movie`, `/movie/603/videos`, `/tv/1396/videos`, `/tv/1396/external_ids`, `/tv/1396/season/1/videos`, `/tv/1396/season/1/episode/1/videos` | **Broken as coded.** With a v3 key (32 hex, what the README/prompt tells users to enter), `Authorization: Bearer <key>` returns **401**; `?api_key=<key>` returns **200** (Matrix: 29 YouTube videos; TV 1396: 1 video; season & episode endpoints exist and return results). Call sites: `src/discovery/tmdb.rs:71,113`, `src/discovery/series_tmdb.rs:90,136`, `src/discovery/id_bridge.rs:144`. ID bridge silently falls back to TVDB search on the 401. |
| TheTVDB | `POST /v4/login`, `GET /v4/series/121361/episodes/default?season=0`, `GET /v4/series/121361/extended` | **Working.** Login 200, 55 Season 0 episodes, extended payload contains `trailers[]` (empty for sample). |
| KinoCheck | `GET /movies?tmdb_id=693134`, `tmdb_id=603`, missing id | **Working.** Dune 2 trailer returned; Matrix has `trailer: null`; unknown id returns HTTP 200 with `{"error":"Error","message":"movie not found"}`, which serde parses to an empty result. The 404 branch is effectively unused. |
| Archive.org | `advancedsearch.php` general, making-of, DVDXtras queries; yt-dlp extraction | **Working.** General 9 hits, making-of 21 hits, DVDXtras 0 for sample; yt-dlp extracted a sample item. |
| Dailymotion | legacy `api.dailymotion.com/videos` + pagination; yt-dlp extraction | **Working now.** Unauthenticated legacy endpoint 200 with `has_more`; yt-dlp extraction succeeded. Migration risk: API v2 reportedly requires a token. |
| YouTube | yt-dlp `ytsearch` and video extraction with the app's exact flags | **Broken on current machine.** No `deno` installed; yt-dlp ≥ recent versions enable only deno by default, so it fails with `Requested format is not available`. Adding `--js-runtimes node` (node 24 is installed) makes search and extraction succeed. Both `src/discovery/ytdlp.rs` and `src/downloader.rs` omit this flag. |
| Bilibili | yt-dlp `bilisearch` with and without Firefox cookies | **Working with cookies** (2 results); **fails 412 without cookies**. |
| Vimeo | `api.vimeo.com/videos?query=` | Endpoint requires auth (401 without token). No token configured, so not verified live. |

## Additional / underused source options

| Source | What it adds | Endpoint | Auth | yt-dlp | Recommendation |
|---|---|---|---|---|---|
| TMDB season/episode videos | Season trailers and per-episode clips/recaps/featurettes | `GET /3/tv/{id}/season/{n}/videos`, `GET /3/tv/{id}/season/{n}/episode/{e}/videos`, or `append_to_response=videos` on season/episode details | Existing TMDB key | n/a (yields YouTube URLs) | **Add** — fits `--season-extras` directly. [docs](https://developer.themoviedb.org/reference/tv-episode-videos) |
| TheTVDB extended trailers + remote-id search | `trailers[]` on series/movie/season/episode extended; `GET /v4/search/remoteid/{id}` | `/v4/.../extended`, `/v4/search/remoteid/{id}` | Existing TVDB key | n/a | **Add** — cheap fields on integration already owned. [swagger](https://thetvdb.github.io/v4-api/swagger.yml) |
| Trakt videos | Official trailers/teasers/clips (`url`, `site`, `type`, `official`) | `GET /movies/{id}/videos`, `/shows/{id}/videos` | Free app client ID (`trakt-api-key`, `trakt-api-version: 2`) | Yes (YouTube) | **Evaluate** — docs clean, but unauthenticated probe hit Cloudflare 403; needs a client ID to verify. [docs](https://developer.trakt.tv/docs/required-headers) |
| SepiaSearch (PeerTube) | Federated PeerTube search | `GET https://sepiasearch.org/api/v1/search/videos?search=…&count=…` | None | Yes (`PeerTube`) | **Optional** — live 200 keyless; mostly community uploads. |
| Niconico Snapshot Search | Japanese video search | `GET https://snapshot.search.nicovideo.jp/api/v2/snapshot/video/contents/search` (`_context`, `fields=...,lengthSeconds`) | None, requires descriptive `User-Agent` | Yes (`nicovideo:search`) | **Optional** — live 200; useful for anime/JP trailers. |
| Rutube / AcFun / Odysee | Regional or community video search | Rutube `/api/search/video/?query=`, AcFun `/rest/pc-direct/search/video?keyword=`, Odysee `claim_search` | None | Yes | **Low priority** — small official-extras inventory. |
| VK Video | `video.search` | `api.vk.com/method/video.search` | User token (hard to get) | Yes | **Skip** — auth friction. |
| Rumble | No public search API (403) | — | — | Yes | **Skip**. |
| Reddit | Search `.json` returned 403; official API needs OAuth | — | OAuth | Yes | **Skip** — links mostly point to YouTube. |
| Apple iTunes Search | Movie previews are gone: `media=movie` returned 0 results across US/GB/CA/AU/JP | `itunes.apple.com/search` | None | n/a | **Skip** — publisher docs stale. [docs](https://performance-partners.apple.com/search-api) |
| IMDb / JustWatch / Blu-ray.com | No public video API | — | — | — | **Skip**. |

## Fixes worth doing first

1. TMDB auth: send v3 keys via `api_key` query parameter (or accept both 32-hex v3 keys and long v4 bearer tokens) in the three modules above, or update docs to require a v4 read access token.
2. yt-dlp: pass `--js-runtimes node` alongside `--remote-components ejs:github` in search, download, and subtitle calls, or document/install deno as a requirement.
3. README drift: CLI docs say default sources are `tmdb,youtube`; `default_sources()` is `tmdb,archive,dailymotion,youtube`.
4. KinoCheck: unknown IDs return 200 error JSON, not 404; behavior is safe, comment/constant check could be cleaned up.

## Local-only notes (not repo changes)

- Working-tree `config.cfg` is invalid JSON (missing comma after `tvdb_api_key`), so the app exits with `Missing API key: TMDB_API_KEY` before discovery. Fine to fix by adding the comma.
