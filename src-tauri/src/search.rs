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
        let title = container
            .select(&title_sel)
            .next()
            .map(|el| extract_text(&el))
            .unwrap_or_default();

        let url = container
            .select(&url_sel)
            .next()
            .map(|el| {
                if engine == Engine::Google || engine == Engine::Bing {
                    el.value().attr("href").unwrap_or("").to_string()
                } else {
                    extract_text(&el)
                }
            })
            .unwrap_or_default();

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

    #[tokio::test]
    #[ignore]
    async fn test_duckduckgo_search() {
        let res = search_engine(Engine::DuckDuckGo, "rust programming language").await;
        assert!(res.is_ok());
        let results = res.unwrap();
        assert!(!results.is_empty());
        assert!(!results[0].title.is_empty());
        assert!(results[0].url.starts_with("http"));
    }

    #[tokio::test]
    #[ignore]
    async fn test_bing_search() {
        let res = search_engine(Engine::Bing, "rust programming language").await;
        assert!(res.is_ok());
    }

    #[tokio::test]
    #[ignore]
    async fn test_google_search() {
        let res = search_engine(Engine::Google, "rust programming language").await;
        assert!(res.is_ok());
    }

    #[test]
    fn max_results_clamp_holds_the_cap_between_1_and_8() {
        assert_eq!(clamp_max_results(None), 8);
        assert_eq!(clamp_max_results(Some(0)), 1);
        assert_eq!(clamp_max_results(Some(50)), 8);
        assert_eq!(clamp_max_results(Some(5)), 5);
    }

    #[tokio::test]
    #[ignore]
    async fn test_full_search_fallback() {
        let res = search_web("rust programming language", None).await;
        assert!(res.is_ok());
        let resp = res.unwrap();
        assert!(!resp.results.is_empty());
        assert!(ENGINES.iter().any(|e| e.name() == resp.engine_used));
    }
}
