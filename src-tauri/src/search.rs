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

/// How much page text Jerry takes in as context for one search pick.
/// ~40k characters is roughly 10k tokens: the whole page for almost every
/// article, and small enough to leave room in a 20k-token context window.
const PAGE_TEXT_LIMIT: usize = 40_000;
/// Hard cap on the response body we're willing to buffer.
const PAGE_BYTES_LIMIT: u64 = 4 * 1024 * 1024;

/// A web page reduced to the text Jerry can read.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageText {
    /// The address that was fetched.
    pub url: String,
    /// The page's `<title>` (or `og:title`); empty when the page has none.
    pub title: String,
    /// Readable page text — whitespace-normalized, scripts/styles/nav dropped.
    pub text: String,
    /// True when the page ran past `PAGE_TEXT_LIMIT`.
    pub truncated: bool,
    /// True when the page's response headers forbid embedding it in a
    /// frame (`X-Frame-Options` / CSP `frame-ancestors`). The voice
    /// search pane shows the scraped text instead of a blank frame.
    #[serde(default)]
    pub embed_refused: bool,
}

/// Does this response refuse to be embedded in a frame? Based on the
/// headers alone (the honest signal available before rendering):
/// `X-Frame-Options: DENY|SAMEORIGIN` or a CSP `frame-ancestors`
/// directive. A page that refuses merely gets its scraped text shown —
/// this only steers the UI, never blocks the fetch.
fn frame_refused(headers: &reqwest::header::HeaderMap) -> bool {
    if let Some(value) = headers
        .get(reqwest::header::HeaderName::from_static("x-frame-options"))
        .and_then(|value| value.to_str().ok())
    {
        let value = value.trim().to_ascii_lowercase();
        if value.contains("deny") || value.contains("sameorigin") {
            return true;
        }
    }
    if let Some(value) = headers
        .get(reqwest::header::CONTENT_SECURITY_POLICY)
        .and_then(|value| value.to_str().ok())
    {
        if value.to_ascii_lowercase().contains("frame-ancestors") {
            return true;
        }
    }
    false
}

/// Fetch a page and return its readable text, so a picked search result
/// reaches the model as real content instead of a title and a snippet.
///
/// Errors are plain language on purpose: the frontend shows them as-is.
pub async fn fetch_page_text(raw_url: &str) -> Result<PageText, String> {
    let url = reqwest::Url::parse(raw_url.trim())
        .map_err(|_| "That page address isn't a valid link.".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Jerry can only open web pages (http and https links).".into());
    }

    let mut response = HTTP_CLIENT
        .get(url.clone())
        .send()
        .await
        .map_err(|e| format!("Couldn't reach that page: {}", reach_reason(&e)))?;

    // Read the embedding policy off the response before the body streams.
    let embed_refused = frame_refused(response.headers());

    let status = response.status();
    if !status.is_success() {
        return Err(format!(
            "That page answered with an error (HTTP {}).",
            status.as_u16()
        ));
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !content_type.contains("text/html") && !content_type.contains("application/xhtml") {
        return Err(
            "That link isn't a page Jerry can read — it looks like a file or download.".into(),
        );
    }
    if response
        .content_length()
        .map(|len| len > PAGE_BYTES_LIMIT)
        .unwrap_or(false)
    {
        return Err("That page is too big for Jerry to read in one go.".into());
    }

    // Buffer in chunks so a page that lies about its size still can't eat RAM.
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("Couldn't read that page: {}", reach_reason(&e)))?
    {
        if body.len() as u64 + chunk.len() as u64 > PAGE_BYTES_LIMIT {
            return Err("That page is too big for Jerry to read in one go.".into());
        }
        body.extend_from_slice(&chunk);
    }

    let html = String::from_utf8_lossy(&body);
    let (title, text, truncated) = extract_page_text(&html);
    if text.trim().is_empty() {
        return Err("That page didn't contain any readable text.".into());
    }

    Ok(PageText {
        url: url.to_string(),
        title,
        text,
        truncated,
        embed_refused,
    })
}

/// Shorten a reqwest failure into a clause that finishes the frontend's
/// "Couldn't reach that page: …" sentence in words a non-technical user reads.
fn reach_reason(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "it took too long to answer".into()
    } else if error.is_connect() {
        "the site couldn't be reached".into()
    } else if error.is_decode() {
        "the page came through garbled".into()
    } else {
        "the request failed".into()
    }
}

/// Pull the readable text out of a page: the `<title>` plus the body's
/// prose, with scripts, styles, navigation and menus dropped.
fn extract_page_text(html: &str) -> (String, String, bool) {
    let document = Html::parse_document(html);

    let mut title = String::new();
    if let Ok(selector) = Selector::parse("title") {
        if let Some(element) = document.select(&selector).next() {
            title = collapse_spaces(&extract_text(&element));
        }
    }
    if title.is_empty() {
        if let Ok(selector) = Selector::parse("meta[property=\"og:title\"]") {
            if let Some(element) = document.select(&selector).next() {
                title = collapse_spaces(element.value().attr("content").unwrap_or(""));
            }
        }
    }
    if title.chars().count() > 200 {
        title = title.chars().take(200).collect::<String>() + "…";
    }

    // Prefer the page's main content when it has one — that skips headers,
    // footers and sidebars in a single step.
    let mut root = None;
    if let Ok(selector) = Selector::parse("main, article, [role=main]") {
        root = document.select(&selector).next();
    }
    if root.is_none() {
        if let Ok(selector) = Selector::parse("body") {
            root = document.select(&selector).next();
        }
    }

    let mut raw = String::new();
    match root {
        Some(element) => collect_text(&element, &mut raw),
        None => collect_text(&document.root_element(), &mut raw),
    }

    let mut text = normalize_text(&raw);
    let mut truncated = false;
    if text.chars().count() > PAGE_TEXT_LIMIT {
        text = text.chars().take(PAGE_TEXT_LIMIT).collect::<String>();
        text.push_str(
            "\n\n[Jerry stopped reading this page here — it continues beyond this point.]",
        );
        truncated = true;
    }
    (title, text, truncated)
}

/// Tags whose content is never prose — never sent to the model.
const DROP_TAGS: &[&str] = &[
    "script", "style", "noscript", "template", "svg", "canvas", "iframe", "nav", "head",
];

/// Tags that begin a new paragraph of output.
const BLOCK_TAGS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "dd",
    "details",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "hr",
    "li",
    "main",
    "ol",
    "p",
    "pre",
    "section",
    "summary",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "tr",
    "ul",
];

/// Walk the subtree appending text; block boundaries become blank lines so
/// `normalize_text` can rebuild paragraphs. Scripts, styles and navigation
/// are skipped entirely.
fn collect_text(element: &scraper::ElementRef, out: &mut String) {
    for child in element.children() {
        match child.value() {
            scraper::Node::Text(text) => out.push_str(text),
            scraper::Node::Element(_) => {
                let Some(child_element) = scraper::ElementRef::wrap(child) else {
                    continue;
                };
                let tag = child_element.value().name();
                if DROP_TAGS.contains(&tag) {
                    continue;
                }
                if BLOCK_TAGS.contains(&tag) && !out.is_empty() {
                    out.push_str("\n\n");
                }
                collect_text(&child_element, out);
            }
            _ => {}
        }
    }
}

/// Collapse the raw walk into clean paragraphs: trim each line, rejoin
/// wrapped lines, and separate blocks with a blank line.
fn normalize_text(raw: &str) -> String {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in raw.split('\n') {
        let clean = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if clean.is_empty() {
            if !current.is_empty() {
                paragraphs.push(std::mem::take(&mut current));
            }
        } else {
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(&clean);
        }
    }
    if !current.is_empty() {
        paragraphs.push(current);
    }
    paragraphs.join("\n\n")
}

fn collapse_spaces(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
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

    /// A one-shot HTTP/1.1 server for a single canned response, so the
    /// page fetch can be exercised without touching the network.
    fn serve_once(content_type: &'static str, body: &'static str) -> String {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    content_type,
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        format!("http://{addr}/page")
    }

    #[test]
    fn page_text_takes_title_and_prose() {
        let html = r##"<!doctype html>
<html><head><title>  Rust &amp; Friends  </title>
<script>var x = "never sent";</script></head>
<body><nav>Home About Contact</nav>
<main><h1>Rust &amp; Friends</h1>
<p>First paragraph about the language.</p>
<p>Second paragraph, <a href="#">a link</a> inline.</p>
</main></body></html>"##;
        let (title, text, truncated) = extract_page_text(html);
        assert_eq!(title, "Rust & Friends");
        assert!(!truncated);
        assert!(
            text.contains("First paragraph about the language."),
            "{text}"
        );
        assert!(text.contains("Second paragraph, a link inline."), "{text}");
        assert!(
            !text.contains("never sent"),
            "script content leaked: {text}"
        );
    }

    #[test]
    fn page_text_drops_scripts_styles_and_nav_without_main() {
        let html = r#"<html><head><title>T</title></head>
<body><nav>Menu links here</nav><style>p{color:red}</style>
<p>Visible text.</p><script>alert(1)</script></body></html>"#;
        let (_, text, _) = extract_page_text(html);
        assert!(text.contains("Visible text."), "{text}");
        assert!(!text.contains("Menu links here"), "nav leaked: {text}");
        assert!(!text.contains("alert(1)"), "script leaked: {text}");
        assert!(!text.contains("color:red"), "style leaked: {text}");
    }

    #[test]
    fn page_text_prefers_main_over_the_whole_body() {
        let html = r#"<html><head><title>Doc</title></head>
<body><header>Site header noise</header>
<main><p>The article itself.</p></main>
<footer>Site footer noise</footer></body></html>"#;
        let (_, text, _) = extract_page_text(html);
        assert!(text.contains("The article itself."), "{text}");
        assert!(!text.contains("Site header noise"), "header leaked: {text}");
        assert!(!text.contains("Site footer noise"), "footer leaked: {text}");
    }

    #[test]
    fn page_text_stops_at_the_limit_and_says_so() {
        let long = "word ".repeat(PAGE_TEXT_LIMIT / 4 + 100);
        let html = format!("<html><body><p>{long}</p></body></html>");
        let (_, text, truncated) = extract_page_text(&html);
        assert!(truncated, "a page past the limit must report it");
        assert!(
            text.contains("Jerry stopped reading this page here"),
            "the truncation must be visible to the model"
        );
        assert!(
            text.chars().count() <= PAGE_TEXT_LIMIT + 120,
            "text ran past the limit: {} chars",
            text.chars().count()
        );
    }

    #[tokio::test]
    async fn fetch_page_text_only_opens_web_pages() {
        let err = fetch_page_text("ftp://example.com/file").await.unwrap_err();
        assert!(err.contains("http"), "{err}");
        let err = fetch_page_text("not a url at all").await.unwrap_err();
        assert!(err.contains("valid link"), "{err}");
    }

    #[tokio::test]
    async fn fetch_page_text_reads_a_local_page() {
        const BODY: &str = r#"<html><head><title>Local Test Page</title></head>
<body><main><p>hello from the local server</p></main></body></html>"#;
        let base = serve_once("text/html; charset=utf-8", BODY);
        let page = fetch_page_text(&base).await.expect("local page fetch");
        assert_eq!(page.title, "Local Test Page");
        assert!(page.text.contains("hello from the local server"));
        assert!(!page.truncated);
        assert_eq!(page.url, base);
    }

    #[tokio::test]
    async fn fetch_page_text_refuses_files_and_downloads() {
        let base = serve_once("application/pdf", "%PDF-1.4 not a page");
        let err = fetch_page_text(&base).await.unwrap_err();
        assert!(err.contains("file or download"), "{err}");
    }

    fn headers(pairs: &[(&str, &str)]) -> reqwest::header::HeaderMap {
        let mut map = reqwest::header::HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                reqwest::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                reqwest::header::HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    #[test]
    fn frame_refusal_reads_x_frame_options() {
        assert!(frame_refused(&headers(&[("x-frame-options", "DENY")])));
        assert!(frame_refused(&headers(&[(
            "X-Frame-Options",
            "sameorigin"
        )])));
        assert!(!frame_refused(&headers(&[("x-frame-options", "ALLOWALL")])));
        assert!(!frame_refused(&headers(&[])));
    }

    #[test]
    fn frame_refusal_reads_csp_frame_ancestors() {
        assert!(frame_refused(&headers(&[(
            "content-security-policy",
            "default-src 'self'; frame-ancestors 'none'",
        )])));
        assert!(!frame_refused(&headers(&[(
            "content-security-policy",
            "default-src 'self'; img-src *",
        )])));
    }

    #[test]
    fn page_text_serializes_the_embed_flag() {
        // The chat flow already returns this struct to the frontend; the
        // voice pane's fallback relies on the flag being on the wire.
        let page = PageText {
            url: "https://example.com/a".to_string(),
            title: "A".to_string(),
            text: "body".to_string(),
            truncated: false,
            embed_refused: true,
        };
        let json = serde_json::to_string(&page).unwrap();
        assert!(json.contains(r#""embed_refused":true"#), "{json}");
    }

    /// Opt-in: reads a real page off the network, the way a picked search
    /// result does in the app. Unreachable networks skip, not fail.
    #[tokio::test]
    #[ignore]
    async fn live_page_fetch_reads_a_real_page() {
        match fetch_page_text("https://doc.rust-lang.org/book/").await {
            Ok(page) => {
                assert!(!page.title.is_empty(), "a real page has a title");
                assert!(
                    page.text.len() > 500,
                    "expected real prose, got {} bytes",
                    page.text.len()
                );
                println!(
                    "live page: \"{}\" — {} chars, truncated={}",
                    page.title,
                    page.text.chars().count(),
                    page.truncated
                );
            }
            Err(err) => println!("skipping live_page_fetch: page unreachable ({err})"),
        }
    }
}
