# Google Search MCP Server Selection

**Date:** 2026-12-21

---

## Executive Summary

**SELECTED: `pranavms13/web-search-mcp` (Python, FastMCP, Selenium + headless Chrome)**

**Rationale:** Most mature, actively maintained, supports multiple search engines with automatic fallback, pluggable browser backends (Selenium/Obscura), clean FastMCP implementation, MIT license, good documentation.

**Runner-up:** `TheSethRose/Fetch-Browser` (Node.js, similar capabilities but less maintained, Grade F on safety audit)

---

## Candidate Evaluation Matrix

| Criterion | `pranavms13/web-search-mcp` | `TheSethRose/Fetch-Browser` | `devstroop/websearch-mcp` | `kuraneko1/chrome-web-mcp` |
|-----------|------------------------------|----------------------------|---------------------------|----------------------------|
| **Language** | Python (FastMCP) | Node.js | Python | Node.js |
| **Transport** | stdio (MCP native) | stdio | stdio | stdio |
| **Browser** | Selenium + Chrome / Obscura | Playwright | Selenium | Chrome CDP |
| **Search Engines** | Google, DuckDuckGo, Bing (fallback) | Google | Google, Bing | Google, Bing |
| **Fallback** | ✅ Automatic engine fallback | ❌ Single engine | ❌ Single engine | ❌ Single engine |
| **Blocking Detection** | ✅ Google CAPTCHA detection | ❌ | ❌ | ❌ |
| **Engine Status API** | ✅ `get_search_engine_status` | ❌ | ❌ | ❌ |
| **Page Fetching** | ✅ `get_webpage_content` | ✅ `fetch_url` | ✅ | ✅ |
| **Rate Limit Handling** | ✅ Engine blocking tracking | ❌ | ❌ | ❌ |
| **Browser Backends** | Selenium (default) / Obscura | Playwright only | Selenium | Chrome CDP |
| **License** | MIT | MIT | MIT | MIT |
| **Last Updated** | Active (2024) | 2024-11-10 | 2024 | 2024 |
| **Safety Audit** | Clean | Grade F (1 low) | Unknown | Unknown |
| **Install** | `uvx git+https://github.com/pranavms13/web-search-mcp` | `npx -y fetch-browser` | `uvx git+https://github.com/devstroop/websearch-mcp` | Custom |

---

## Selected: `pranavms13/web-search-mcp`

### Repository
- **URL:** `https://github.com/pranavms13/web-search-mcp`
- **License:** MIT
- **Author:** Pranav M S
- **Runtime:** Python 3.10+, FastMCP, Selenium

### Key Features

1. **Multi-engine with fallback** — Google → DuckDuckGo → Bing automatic fallback
2. **Blocking detection** — Detects Google CAPTCHA/unusual traffic, switches engine
3. **Engine status API** — `get_search_engine_status()` returns backend + engine status
4. **Pluggable browser backends** — Selenium (default) or Obscura (lighter)
5. **Blocked engine tracking** — Per-session blocking list with reset capability
5. **Page content fetching** — `get_webpage_content(url, max_length)` for full page text
6. **Engine status/reset** — `get_search_engine_status()`, `reset_search_engines()`
6. **Clean MCP tools:**
   - `search_web(query, max_results=10, include_snippets=true)`
   - `get_search_engine_status()`
   - `reset_search_engines()`
   - `get_webpage_content(url, max_length=5000)`

### Installation

```bash
# Via uvx (recommended)
uvx git+https://github.com/pranavms13/web-search-mcp

# Or direct
git clone https://github.com/pranavms13/web-search-mcp
cd web-search-mcp
uv sync
```

### MCP Configuration

```json
{
  "mcpServers": {
    "web-search": {
      "command": "uvx",
      "args": ["git+https://github.com/pranavms13/web-search-mcp"],
      "env": {
        "BROWSER_BACKEND": "selenium",
        "OBSCURA_BIN": ""
      }
    }
  }
}
```

### Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `BROWSER_BACKEND` | `selenium` | `selenium` or `obscura` |
| `OBSCURA_BIN` | auto-detect | Path to Obscura binary |
| `CHROME_DRIVER_PATH` | auto | Custom ChromeDriver path |

---

## Integration Architecture for Jerry

### Rust MCP Client Layer

```rust
// src-tauri/src/mcp/
// ├── client.rs       // JSON-RPC 2.0 over stdio
// ├── search.rs       // search_web() wrapper
// └── error.rs        // McpError types

use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct SearchResult {
    title: String,
    url: String,
    domain: String,
    snippet: String,
    rank: u32,
    source_engine: String,
}

#[derive(Deserialize)]
struct EngineStatus {
    backend: String,
    google: String,      // "available" | "blocked"
    duckduckgo: String,
    bing: String,
}

#[derive(Deserialize)]
struct PageContent {
    url: String,
    title: String,
    content: String,
    length: usize,
}
```

### MCP Client Implementation

```rust
// Transport: JSON-RPC 2.0 over stdio (stdio transport)
// Process: Spawn as child process, communicate via stdin/stdout

use tokio::process::Command;
use tokio::io::{AsyncBufReadExt, BufReader, AsyncWriteExt};

pub struct McpClient {
    child: tokio::process::Child,
    request_id: AtomicU64,
    pending: Mutex<HashMap<u64, oneshot::Sender<Value>>>,
}

impl McpClient {
    pub async fn spawn() -> Result<Self, McpError> { ... }
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, McpError> { ... }
    pub async fn search_web(&self, query: &str, max_results: u32) -> Result<Vec<SearchResult>> { ... }
    pub async fn get_page_content(&self, url: &str, max_length: usize) -> Result<PageContent> { ... }
    pub async fn get_engine_status(&self) -> Result<EngineStatus> { ... }
    pub async fn shutdown(&mut self) -> Result<()> { ... }
}
```

### Server Management

- **Lifecycle:** Spawn on first search request, keep alive, shutdown on app exit
- **Health check:** `get_search_engine_status()` on startup
- **Restart logic:** Auto-restart on crash (max 3 retries)
- **Timeout:** 15s per request, configurable
- **Cleanup:** `Drop` impl calls `searcher.close()` via MCP `close()` tool

---

## Deployment Strategy

### Option A: Bundle MCP Server Binary (Recommended)

1. **Package Python + deps** using `pyinstaller` or `pyoxidizer` into single binary
2. **Bundle with app** in `src-tauri/bin/web-search-mcp`
2. **Spawn from binary** — no Python runtime required on user machine

```bash
# Build standalone binary
pip install pyinstaller
pyinstaller --onefile --name web-search-mcp main.py
# Output: dist/web-search-mcp (Linux), dist/web-search-mcp.exe (Windows)
```

### Option B: Runtime Python (Fallback)

- Require `python3` + `uv` on system
- Use `uvx git+https://github.com/pranavms13/web-search-mcp`
- Document as optional dependency

---

## Security Considerations

| Risk | Mitigation |
|------|------------|
| **No API keys** | ✅ No credentials needed |
| **IP blocking** | Engine fallback + IP rotation (future) |
| **CAPTCHA** | Auto-detection + engine fallback |
| **Malicious snippets** | Treat as untrusted — escape before render |
| **SSRF** | Validate URLs, allow only http/https |
| **Process isolation** | Separate process, stdio only |
| **Resource limits** | Timeout 15s, max 100 results |

---

## Binding Decision

| Decision | Value |
|----------|-------|
| **MCP Server** | `pranavms13/web-search-mcp` |
| **Transport** | stdio (JSON-RPC 2.0) |
| **Transport Implementation** | Native Rust client (JSON-RPC 2.0 over stdio) |
| **Server Deployment** | Bundled binary (pyinstaller) in `src-tauri/bin/` |
| **Fallback Engines** | Google → DuckDuckGo → Bing |
| **CAPTCHA Handling** | Auto-detect + engine fallback |
| **Rate Limiting** | Per-engine blocking tracking |
| **Result Format** | Title, URL, domain, snippet, rank, source_engine |
| **Page Fetching** | `get_webpage_content` for citations |
| **Licensing** | MIT (compatible) |

---

## Open Questions / Risks

| Risk | Mitigation |
|------|------------|
| Google IP blocking | Multi-engine fallback; monitor `get_engine_status` |
| Selenium/ChromeDriver version drift | Bundle ChromeDriver; test on target platforms |
| Python binary size | ~50 MB with pyinstaller; acceptable |
| Selenium memory usage | ~200-400 MB; acceptable for desktop |
| Headless Chrome on Wayland | Test on target Linux distros; `--no-sandbox` flag |
| Rate limits | Engine fallback + `blocked_engines` tracking |
| Legal/ToS | Scraping Google may violate ToS; DuckDuckGo/Bing fallback |

---

## Next Steps

1. ✅ **MCP server selected** — Documented above
2. ⏳ **Create Rust MCP client** (`src-tauri/src/mcp/`)
3. ⏳ **Build bundled binary** (pyinstaller) for distribution
4. ⏳ **Integrate with Jerry's conversation flow**
5. ⏳ **Add search UI + citations**
5. ⏳ **Ambient animation integration** (`searching` state)

---

## Appendix: Alternative MCP Servers (Not Selected)

| Server | Reason Not Selected |
|--------|---------------------|
| `TheSethRose/Fetch-Browser` | Node.js (adds runtime), single engine, Grade F safety audit |
| `devstroop/websearch-mcp` | Less maintained, single engine, no fallback |
| `kuraneko1/chrome-web-mcp` | Node.js, Chrome CDP only, Linux/macOS complexity |
| `Maybeyes111/google-scrape-mcp` | Complex proxy/forensics, overkill |
| `engram-ae/noapi-google-search-mcp` | Less mature, single engine |

---

## Appendix: MCP Tool Contracts

```json
// search_web
{
  "name": "search_web",
  "arguments": {
    "query": "string",
    "max_results": 10,
    "include_snippets": true
  },
  "returns": [
    {
      "title": "string",
      "url": "string",
      "domain": "string",
      "snippet": "string",
      "rank": 1,
      "source_engine": "google"
    }
  ]
}

// get_search_engine_status
{
  "name": "get_search_engine_status",
  "arguments": {},
  "returns": {
    "backend": "selenium",
    "google": "available",
    "duckduckgo": "available",
    "bing": "available"
  }
}

// get_webpage_content
{
  "name": "get_webpage_content",
  "arguments": {
    "url": "https://example.com",
    "max_length": 5000
  },
  "returns": {
    "url": "https://example.com",
    "title": "Example Domain",
    "content": "Example Domain\n\nThis domain is...",
    "length": 1234
  }
}
```