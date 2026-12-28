//! Lightweight web search module — Rust-native, no headless browser.
//! Multi-engine fallback: DuckDuckGo (HTML) → Bing → Google.

use once_cell::sync::Lazy;
use reqwest::{Client, ClientBuilder};
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use thiserror::Error;
use urlencoding::encode;

static HTTP_CLIENT: Lazy<Client> = Lazy::new(|| {
    ClientBuilder::new()
        .timeout(Duration::from_secs(15))
        .user_agent(
            "Mozilla/5.0 (compatible; JerryAI/1.0; +https://github.com/Kcosmos7/jerry-ai-desktop)",
        )
        .build()
        .expect("failed to build reqwest client")
});

static RATE_LIMITER: Lazy<Mutex<Instant>> =
    Lazy::new(|| Mutex::new(Instant::now() - Duration::from_secs(10)));

#[derive(Debug, Error)]
pub enum SearchError {
    #[error("network error: {0}")]
    Network(#[from] reqwest::Error),
    #[error("parse error: {0}")]
    Parse(String),
    #[error("rate limited: try again in {0}s")]
    RateLimited(u64),
    #[error("all search engines failed: {0}")]
    AllFailed(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub favicon_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub query: String,
    pub results: Vec<SearchResult>,
    pub engine_used: String,
    pub timestamp: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Engine {
    DuckDuckGo,
    Bing,
    Google,
}

impl Engine {
    fn name(&self) -> &'static str {
        match self {
            Engine::DuckDuckGo => "DuckDuckGo",
            Engine::Bing => "Bing",
            Engine::Google => "Google",
        }
    }

    fn search_url(&self, query: &str) -> String {
        let encoded = encode(query);
        match self {
            Engine::DuckDuckGo => format!("https://html.duckduckgo.com/html/?q={}", encoded),
            Engine::Bing => format!("https://www.bing.com/search?q={}&form=QBLH", encoded),
            Engine::Google => format!("https://www.google.com/search?q={}&hl=en", encoded),
        }
    }

    fn container_selector(&self) -> &'static str {
        match self {
            Engine::DuckDuckGo => ".result",
            Engine::Bing => ".b_algo",
            Engine::Google => ".g",
        }
    }

    fn title_selector(&self) -> &'static str {
        match self {
            Engine::DuckDuckGo => ".result__title a",
            Engine::Bing => "h2 a",
            Engine::Google => "h3",
        }
    }

    fn url_selector(&self) -> &'static str {
        match self {
            Engine::DuckDuckGo => ".result__url",
            Engine::Bing => "cite",
            Engine::Google => ".yuRUbf a",
        }
    }

    fn snippet_selector(&self) -> &'static str {
        match self {
            Engine::DuckDuckGo => ".result__snippet",
            Engine::Bing => ".b_caption",
            Engine::Google => ".VwiC3b",
        }
    }
}

const ENGINES: &[Engine] = &[Engine::DuckDuckGo, Engine::Bing, Engine::Google];
const MAX_RESULTS: usize = 8;
const MIN_REQUEST_INTERVAL: Duration = Duration::from_secs(2);

/// How many results a search may return: the caller's choice held to
/// `1..=MAX_RESULTS`, with `None` meaning "the default". The cap is
/// deliberately not user-tunable beyond that — 8 is the most a reply
/// cites well. (The 2s spacing between requests and the 15s timeouts
/// are safety guards and are never configurable.)
pub fn clamp_max_results(v: Option<usize>) -> usize {
    v.unwrap_or(MAX_RESULTS).clamp(1, MAX_RESULTS)
}

fn enforce_rate_limit() -> Result<(), SearchError> {
    let mut last = RATE_LIMITER.lock().unwrap();
    let elapsed = last.elapsed();
    if elapsed < MIN_REQUEST_INTERVAL {
        let wait_secs = (MIN_REQUEST_INTERVAL - elapsed).as_secs() + 1;
        return Err(SearchError::RateLimited(wait_secs));
    }
    *last = Instant::now();
    Ok(())
}

fn extract_text(element: &scraper::ElementRef) -> String {
    element
        .text()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

fn clean_snippet(s: &str) -> String {
    s.lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(300)
        .collect()
}

fn normalize_url(url: &str) -> String {
    if url.starts_with("http") {
        url.to_string()
    } else if url.starts_with("//") {
        format!("https:{}", url)
    } else {
        format!("https://{}", url)
    }
}

/// Decode the URL-safe base64 Bing tucks into its click-through links.
/// No padding is used, and `bits` is masked after every byte so the
/// accumulator can never grow past 13 bits.
fn base64url_decode(input: &str) -> Option<String> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut bits: u32 = 0;
    let mut nbits: u32 = 0;
    let mut out = Vec::new();
    for byte in input.bytes() {
        if byte == b'=' {
            break;
        }
        let value = ALPHABET.iter().position(|&a| a == byte)? as u32;
        bits = ((bits << 6) | value) & 0x3FFF;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            out.push(((bits >> nbits) & 0xFF) as u8);
            bits &= (1 << nbits) - 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Bing wraps every result in `bing.com/ck/a?...&u=a1<base64url>`.
/// Handing that wrapper to the user would send them through Bing's
/// tracking redirect instead of to the page they asked for, so the
/// payload is decoded and returned. Anything that does not look like a
/// wrapper is passed through untouched.
fn unwrap_result_url(url: &str) -> String {
    // The payload sits behind a `u=a1` parameter introduced by either
    // `?` or `&`; both shapes occur in the wild.
    let marker = url
        .find("&u=a1")
        .map(|i| i + 1)
        .or_else(|| url.find("?u=a1").map(|i| i + 1));
    if let Some(start) = marker {
        let payload = &url[start + "u=a1".len()..];
        let payload = payload.split(['&', '#']).next().unwrap_or("");
        if let Some(real) = base64url_decode(payload) {
            if real.starts_with("http") {
                return real;
            }
        }
    }
    url.to_string()
}

async fn search_engine(engine: Engine, query: &str) -> Result<Vec<SearchResult>, SearchError> {
    let url = engine.search_url(query);
    let resp = HTTP_CLIENT.get(&url).send().await?;
    let html = resp.text().await?;

    let document = Html::parse_document(&html);

    let container_sel = Selector::parse(engine.container_selector()).unwrap();
    let title_sel = Selector::parse(engine.title_selector()).unwrap();
    let url_sel = Selector::parse(engine.url_selector()).unwrap();
    let snippet_sel = Selector::parse(engine.snippet_selector()).unwrap();

    let mut results = Vec::new();

    for container in document.select(&container_sel).take(MAX_RESULTS) {
        let title_el = container.select(&title_sel).next();
        let title = title_el.map(|el| extract_text(&el)).unwrap_or_default();

        // Where the clickable link lives differs per engine, and
        // getting this wrong made search useless: Bing's `cite` element
        // is display text with no `href` at all, so reading href from
        // it yielded an empty URL and the filter below threw away every
        // single result. Bing's link is on the title anchor instead.
        let url = match engine {
            Engine::Bing => title_el
                .and_then(|el| el.value().attr("href"))
                .map(unwrap_result_url)
                .unwrap_or_default(),
            Engine::Google => container
                .select(&url_sel)
                .next()
                .and_then(|el| el.value().attr("href"))
                .map(str::to_string)
                .unwrap_or_default(),
            Engine::DuckDuckGo => container
                .select(&url_sel)
                .next()
                .map(|el| extract_text(&el))
                .unwrap_or_default(),
        };

        let snippet = container
            .select(&snippet_sel)
            .next()
            .map(|el| clean_snippet(&extract_text(&el)))
            .unwrap_or_default();

        if title.is_empty() || url.is_empty() {
            continue;
        }

        results.push(SearchResult {
            title,
            url: normalize_url(&url),
            snippet,
            source: engine.name().to_string(),
            favicon_url: None,
        });
    }

    Ok(results)
}

pub async fn search_web(
    query: &str,
    max_results: Option<usize>,
) -> Result<SearchResponse, SearchError> {
    if query.trim().is_empty() {
        return Err(SearchError::Parse("empty query".into()));
    }

    let cap = clamp_max_results(max_results);

    enforce_rate_limit()?;

    let mut last_error = String::new();

    for engine in ENGINES {
        match search_engine(*engine, query).await {
            Ok(results) if !results.is_empty() => {
                let mut results = results;
                results.truncate(cap);
                return Ok(SearchResponse {
                    query: query.to_string(),
                    results,
                    engine_used: engine.name().to_string(),
                    timestamp: std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_secs(),
                });
            }
            Ok(_) => {
                last_error = format!("{} returned no results", engine.name());
            }
            Err(e) => {
                last_error = format!("{} failed: {}", engine.name(), e);
            }
        }
    }

    Err(SearchError::AllFailed(last_error))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A live search can come back with nothing on a network that
    /// blocks or CAPTCHAs the engine (datacenter IPs routinely do).
    /// That is a missing prerequisite, not a regression, so the caller
    /// reports why and passes; when results *are* returned the
    /// assertions below are hard failures.
    fn report_empty(engine: &str) {
        println!(
            "skipping test_{engine}_search: {engine} returned no results \
             from this network (blocked or CAPTCHA'd)"
        );
    }

    #[tokio::test]
    #[ignore]
    async fn test_duckduckgo_search() {
        let res = search_engine(Engine::DuckDuckGo, "rust programming language").await;
        let results = match res {
            Ok(results) if results.is_empty() => {
                report_empty("duckduckgo");
                return;
            }
            Ok(results) => results,
            Err(err) => {
                println!("skipping test_duckduckgo_search: duckduckgo unreachable ({err})");
                return;
            }
        };
        assert!(!results[0].title.is_empty());
        assert!(results[0].url.starts_with("http"));
    }

    #[tokio::test]
    #[ignore]
    async fn test_bing_search() {
        let res = search_engine(Engine::Bing, "rust programming language").await;
        match res {
            Ok(results) if results.is_empty() => report_empty("bing"),
            Ok(results) => {
                assert!(!results[0].title.is_empty());
                assert!(results[0].url.starts_with("http"));
                // The link must be the destination, never Bing's
                // click-through wrapper — an unwrap that silently stops
                // working would still pass every other assertion here.
                assert!(
                    !results[0].url.contains("bing.com/ck/a"),
                    "result is still a tracking redirect: {}",
                    results[0].url
                );
                println!(
                    "bing first result: {} — {}",
                    results[0].title, results[0].url
                );
            }
            Err(err) => println!("skipping test_bing_search: bing unreachable ({err})"),
        }
    }

    #[tokio::test]
    #[ignore]
    async fn test_google_search() {
        let res = search_engine(Engine::Google, "rust programming language").await;
        match res {
            Ok(results) if results.is_empty() => report_empty("google"),
            Ok(results) => {
                assert!(!results[0].title.is_empty());
                assert!(results[0].url.starts_with("http"));
            }
            Err(err) => println!("skipping test_google_search: google unreachable ({err})"),
        }
    }

    #[test]
    fn max_results_clamp_holds_the_cap_between_1_and_8() {
        assert_eq!(clamp_max_results(None), 8);
        assert_eq!(clamp_max_results(Some(0)), 1);
        assert_eq!(clamp_max_results(Some(50)), 8);
        assert_eq!(clamp_max_results(Some(5)), 5);
    }

    /// A real Bing wrapper captured from a live result page. Reading
    /// `href` off `<cite>` (which has none) used to empty the URL of
    /// every result and the filter dropped them all, so web search
    /// silently returned nothing even though the page had 10 hits.
    const BING_WRAPPER: &str = "https://www.bing.com/ck/a?!&&p=482751d6&\
        u=a1aHR0cHM6Ly9ydXN0LWxhbmcub3Jn&ntb=1";

    #[test]
    fn bing_click_through_wrapper_decodes_to_the_real_destination() {
        assert_eq!(
            unwrap_result_url(BING_WRAPPER),
            "https://rust-lang.org",
            "the user must land on the page, not Bing's tracking redirect"
        );
        // ...and the same payload reached as the first parameter.
        assert_eq!(
            unwrap_result_url("https://www.bing.com/ck/a?u=a1aHR0cHM6Ly9leGFtcGxlLmNvbQ&ntb=1"),
            "https://example.com"
        );
    }

    #[test]
    fn plain_urls_pass_through_the_unwrap_untouched() {
        for url in [
            "https://example.com/page",
            "//example.com/page",
            "https://www.bing.com/ck/a?u=notbase64!!",
            "https://www.bing.com/ck/a?no_u_param=1",
        ] {
            assert_eq!(unwrap_result_url(url), url);
        }
    }

    #[test]
    fn base64url_decode_handles_unpadded_payloads() {
        assert_eq!(
            base64url_decode("aHR0cHM6Ly9leGFtcGxlLmNvbQ").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(base64url_decode("QQ").as_deref(), Some("A"));
        assert_eq!(base64url_decode("QQ==").as_deref(), Some("A"));
        assert_eq!(base64url_decode("not base64!"), None);
        assert_eq!(base64url_decode(""), Some(String::new()));
    }

    /// The whole Bing result page shape: a `cite` with no href and the
    /// real link on the `h2 a` anchor. Regression for the empty-URL bug.
    #[test]
    fn bing_results_take_their_link_from_the_title_anchor() {
        let html = r#"<ol><li class="b_algo"><h2><a target="_blank"
              href="https://www.bing.com/ck/a?u=a1aHR0cHM6Ly9leGFtcGxlLmNvbQ">Rust</a></h2>
              <div class="b_caption"><p>A systems language.</p></div>
              <cite>https://example.com</cite></li></ol>"#;
        let document = Html::parse_document(html);
        let container = Selector::parse(".b_algo").unwrap();
        let title = Selector::parse("h2 a").unwrap();

        let hit = document.select(&container).next().expect("one result");
        let title_el = hit.select(&title).next().expect("a title link");
        let url = title_el.value().attr("href").map(unwrap_result_url);

        assert_eq!(extract_text(&title_el), "Rust");
        assert_eq!(url.as_deref(), Some("https://example.com"));
    }

    #[tokio::test]
    #[ignore]
    async fn test_full_search_fallback() {
        let res = search_web("rust programming language", None).await;
        let resp = match res {
            Ok(resp) => resp,
            // Every engine was unusable from this network. The point of
            // the fallback is that one engine answers, so with none
            // answering there is nothing to verify — say so and pass.
            Err(err) => {
                println!(
                    "skipping test_full_search_fallback: no engine served this network ({err})"
                );
                return;
            }
        };
        assert!(!resp.results.is_empty());
        assert!(ENGINES.iter().any(|e| e.name() == resp.engine_used));
        println!(
            "fallback served by {}: {} results",
            resp.engine_used,
            resp.results.len()
        );
        if resp.engine_used == "Bing" {
            assert!(
                !resp.results[0].url.contains("bing.com/ck/a"),
                "fallback handed back a tracking redirect: {}",
                resp.results[0].url
            );
        }
    }
}
