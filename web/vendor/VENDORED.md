# Vendored third-party libraries

These files are vendored so the app never fetches anything at runtime (privacy / offline requirement).
Versions are pinned exactly — do not replace with "latest" URLs.

| File | Library | Version | Source URL | License |
|---|---|---|---|---|
| `marked.min.js` | marked | 15.0.12 | https://cdn.jsdelivr.net/npm/marked@15.0.12/marked.min.js | MIT |
| `highlight.min.js` | highlight.js (browser build) | 11.13.0 | https://cdn.jsdelivr.net/npm/@highlightjs/cdn-assets@11.13.0/highlight.min.js | BSD-3-Clause |
| `highlight-github.css` | highlight.js theme "GitHub" (light) | 11.13.0 | https://cdn.jsdelivr.net/npm/@highlightjs/cdn-assets@11.13.0/styles/github.css | BSD-3-Clause |
| `highlight-github-dark.css` | highlight.js theme "GitHub Dark" | 11.13.0 | https://cdn.jsdelivr.net/npm/@highlightjs/cdn-assets@11.13.0/styles/github-dark.css | BSD-3-Clause |

Notes:

- Both JS files are UMD builds: they work as plain `<script>` tags (globals `marked` and `hljs`).
- The CSS themes contain no external `url()` references (no font/image fetches).
- Any `http(s)://` strings inside these files are license headers or runtime error/warning
  messages — they are never requested over the network.
