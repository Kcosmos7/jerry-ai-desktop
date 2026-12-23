# AGENTS.md — Jerry AI Desktop

**State**: the project is no longer greenfield. A working Tauri v2 app lives in `src-tauri/` (Rust) and `web/` (static frontend). Trust the code and executable config over these notes; when you verify a command works, record it here (and fix stale entries). Only verified commands belong in this file — do not add speculative ones.

## What Jerry is
A local AI chat client for non-computer-savvy users. Runs entirely on-device: no cloud APIs, no accounts, no telemetry. Tauri v2 desktop app (Rust backend); inference runs through local model CLI processes spawned from the Rust side — their stdout is streamed into the UI. Do **not** pivot to LM Studio/Ollama REST APIs unless explicitly asked.

## Hard decisions (do not relitigate without asking)
- Backend strategy: spawn per-model CLIs and stream output. Implemented (Dec 2026): `src-tauri/src/inference.rs` starts `llama-server` on a free loopback port — context sized dynamically per launch (`plan_context`: user's slider target vs. what free RAM carries after the model file and a 4 GiB OS headroom; Auto KV ladder f16 → q8_0 → q4_0 picks the finest quality the budget fits; `--cache-type-k`/`--cache-type-v` always passed with the resolved quality), gates on `/health`, and streams `/v1/chat/completions` SSE through a Tauri `Channel` into the chat bubble (`chat_reply`; `chat_reply_quiet` is the no-channel fallback). The engine always runs with `--metrics`, and a second Channel (`watch_stats`, one 500 ms poller) carries `/slots` + `/metrics` numbers to the stats sidebar. Restart on send is keyed to model / slider target / cache-choice changes — day-to-day RAM fluctuation does not restart it (the plan is recomputed at every launch instead). Per-model sampling: lfm3-vl 0.1/50/1.0/0.0/1.1 (Liquid's model card), gemma 0.6/64/0.9/0.05/1.1 (from its model card), lunaris 0.8/0.95/1.1, ministral 0.7/0.9. Prompt format = each GGUF's embedded chat template (leading assistant intro dropped). Verified by `cargo test live_chat -- --ignored` (real engine + model, real streamed reply). Do not relitigate without asking.
- Model catalog is closed and hardcoded to exactly 4 models — there is no "add a model" settings UI:
  - LFM3-VL-2B Q4_K_M (reasoning; required first-run) — `lmstudio-community/LFM3-VL-2B-GGUF`, 1,099,627,104 B, sampling 0.1/50/1.0/0.0/1.1. Arch `lfm3` needs llama.cpp ≥ b11960 (our downloader always fetches the newest release — b13525 as of Dec 19 2026). KV cache ≈ 12,288 B/token at f16 (6 full-attention layers × 4 KV heads × head_dim 128 × K+V × 2 bytes).
  - Gemma 12B QAT Q4 (general)
  - Lunaris 8B (uncensored / creative storytelling)
  - Ministral 3 3B (reasoning; demoted to 4th when LFM3-VL took the required slot)
- Model files live in Jerry's own storage — `~/.local/share/com.jerryai.jerry/models/`. Jerry validates the `GGUF` header, then **moves** every file the user points it at into that folder (copy fallback when a move isn't possible — different disk/permissions; recording the original path only as a last resort, with a plain-language notice) so nothing important is left in Downloads to delete by accident. LFM3-VL is required; Gemma, Lunaris and Ministral are added later from the model menu. Vision input (LFM3's `mmproj` projector) is **not** in scope — the catalog is text-only.
- Getting a model: the **in-app download is primary** — a confirmation popup shows the model's file size and the storage the user has free, then downloads into the models folder with plain-language progress and a cancel button (space is checked before starting). A smaller "or open in browser" link stays underneath as the fallback. Gemma's popup carries a second optional action for the 242 MB MTP speed-up file. The first-run wizard is a **single LFM3 step** (pick a file or download it); every other model is added from the model menu.
- `llama-server` itself is auto-downloaded from official llama.cpp GitHub releases (CPU builds, Metal on macOS) into the app data dir.
- Frontend: plain static `web/` (HTML + CSS + JS, no bundler), loaded via `frontendDist: "../web"` and `withGlobalTauri: true`.
- Encryption: at-rest conversations use the **Keystone v1** protocol (`src-tauri/src/crypto.rs`). Built from standard primitives (Argon2id, XChaCha20-Poly1305, HKDF-SHA256) with a five-role key architecture. The master key is derived from the user passcode with Argon2id (calibrated ~400 ms) and only ever lives in memory; nothing usable is written to disk.
- UX bar: usable by someone who has never opened a terminal. One-tap chat, plain-language errors, one separate "Advanced" settings panel for runtime tuning and no other settings surface. No developer jargon in the UI. Developer mode is hidden (Ctrl+Shift+Alt+D) and never advertised.
- Visual identity: **Soft Spectrum** — the full spec lives in `designsystem.md` (committed; it wins over older visual notes). Warm neutral surfaces, Manrope UI font + IBM Plex Mono for technical values (bundled `.woff2` in `web/fonts/`, zero runtime font requests), periwinkle accent, and one signature animation: the flowing spectrum around the composer and behind the unlock/welcome areas only — never behind messages, never on ordinary buttons. All colors/fonts/spacing/timings are CSS variables in `web/tokens.css`. **Decisions locked Dec 19 2026:** the earlier "grey grain behind the chat area" idea is *dropped* (superseded by the spectrum); the Advanced dashboard shows only *real* telemetry (a small additive Rust layer records per-request TTFT/duration/history — no fabricated graphs); topbar gear → General settings → "Advanced settings" row opens the old Advanced dialog; one commit per stage. The overhaul also absorbs the previously-planned Tasks 8/9: assistant replies become unbubbled paragraphs with copy/regenerate/actions (no avatar), and on-device Markdown rendering arrives with vendored `marked` + `highlight.js` in `web/vendor/` (pinned, escaped model output, no CDN).
- Runtime visibility: a right-hand metrics sidebar shows model name, avg t/s, loaded context, context used, and prompt-processing progress (llama-server `/slots` for state; `/metrics` for rates, which requires passing `--metrics`). Reasoning is shown in the chat as collapsible thinking blocks, not in the sidebar.
- Advanced settings live in a **separate** panel (not the sidebar): target-context slider and KV cache quant override (`--cache-type-k`/`--cache-type-v`; allowed f32/f16/bf16/f8_e4m3/q8_0/q4_0/q4_1/iq4_nl/q5_0/q5_1).
- Dynamic context: on first run the target-context slider initializes to **exactly 15% of free RAM converted to tokens**; when RAM can't carry the target, the effective context backs off on its own. Standing preferences: keep ≥ 20k tokens when possible, 80k when RAM allows. KV cache quant is Auto (f16 → q8_0 → q4_0) unless overridden in Advanced settings.

## Layout
- `src-tauri/src/lib.rs` — Tauri commands, app state, window setup.
- `src-tauri/src/store.rs` — config, KDF, encrypted conversation files, GGUF validation.
- `src-tauri/src/crypto.rs` — Keystone v1 implementation + tests.
- `src-tauri/src/llama.rs` — engine locate/download/extract + tests.
- `src-tauri/src/inference.rs` — llama-server spawn, health gate, SSE token streaming, engine stats polling (`/slots` + `/metrics`) + tests.
- `src-tauri/src/download.rs` — streaming model downloads (`.part` file → rename, cancel, GGUF magic check) + tests.
- `web/index.html`, `web/app.js`, `web/styles.css` — the whole UI. `app.js` includes a browser mock backend so the flow can be previewed without Tauri. Plus, for the Soft Spectrum overhaul: `web/tokens.css` (every color/font/spacing/timing constant — change design values here and nowhere else), `web/fonts.css` + `web/fonts/*.woff2` (Manrope, IBM Plex Mono — bundled, never fetched at runtime), `web/spectrum.js`/`web/spectrum.css` (the signature animation module; `app.js` stays the only file that calls `invoke`), `web/dashboard.js`/`web/dashboard.css` (Advanced dashboard workspace), `web/vendor/` (pinned `marked` + `highlight.js`).
- `LICENSE` (AGPL-3.0), `.github/workflows/release.yml` (tag → draft GitHub release), `AGENTS.md` (this file) + `backendplanandarchitecture.md` + `designsystem.md` (the Soft Spectrum visual spec) are the public docs; `endgoal.md` and `nextSteps.md` are private and gitignored.
- App data dir (Linux): `~/.local/share/com.jerryai.jerry/` — `config.json`, `conversations/*.jr`, `llama/`, `models/` (every adopted or downloaded `.gguf`).

## Quality bar (always applies)
- Every change ships polished, tested, and well thought out — no throwaway hack commits. New logic gets tests (Rust unit tests for backend logic; UI changes need documented manual verification steps).
- When a requirement is ambiguous or two approaches are defensible, ask the user first rather than guessing.
- On every build goal given, never assume, please ask questions via the question tool; it helps the overall quality of the end product.

## Verified commands
Rust is installed via rustup and is **not** on the default PATH; every shell needs the export below.

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cd src-tauri
cargo build          # builds the desktop binary at target/debug/jerry
./target/debug/jerry # runs the desktop app (needs a display)
cargo test           # 86 unit tests pass + 2 ignored live tests: crypto, store (incl. conversation deletion, config/model-path round trip incl. advanced settings, model adoption + free space + .part sweep, GGUF architecture reader incl. synthetic-header shapes), GGUF validation, llama asset matching, URL safety, download streaming (progress, cancel, truncation, non-model refusal), inference (args incl. metrics/KV flags, per-model sampling, SSE parsing, engine-refresh detection, failure messages, stats parsers + fetch, context sizing: bytes-per-token vs. measured engine, Auto KV ladder, RAM scenarios incl. plain-language refusal, first-run 15% target), lib (stop-flag reset so one Stop never cancels the next reply), byte formatting, palette (WCAG AA contrast guard)
cargo test live_download -- --ignored   # opt-in: really downloads llama-server from GitHub
cargo test live_chat -- --ignored       # opt-in: engine + ~470 MB test model into /tmp/opencode, real streamed reply
```

Preview the UI in a browser (uses the built-in mock backend, no Tauri needed):

```sh
python3 -m http.server 8123 -d web   # then open http://localhost:8123
```

Packaging — local Arch package build (requires docker):

```sh
# Build Tauri tar.gz bundle first
cd src-tauri && cargo tauri build --bundles tar.gz

# Build Arch package from bundle
cd ../packaging/arch
./build-package.sh ../../src-tauri/target/release/bundle/pacman/Jerry_0.1.0_x86_64.tar.gz 0.1.0
# Output: jerry-ai-desktop-bin-0.1.0-1-x86_64.pkg.tar.zst (+ .sig if GPG key in env)
```

GitHub Actions CI/CD (verified workflows):

```sh
# Run CI locally (requires act) or push to test
# Workflows: .github/workflows/ci.yml (push/PR), .github/workflows/release.yml (tag push/manual)

# Verify workflow syntax
python3 -c "import yaml; [yaml.safe_load(open(f)) for f in ['.github/workflows/ci.yml', '.github/workflows/release.yml']] && print('YAML OK')"

# Verify action pinning (no mutable tags)
grep -rn "uses:" .github/workflows/ | grep -vE "@[0-9a-f]{40}|# v" || echo "All actions pinned"
```

Verified manually: native app boots and its WebView calls the Rust backend; browser flow covers create passcode → single-step model wizard → finish → encrypted message send → model menu, plus the download popup (size + free space → confirm → progress → configured; cancel; Gemma's second MTP action; "I already have the file"). The native file picker itself must be exercised by hand (it is a native dialog, not scriptable).

## Release Infrastructure (GitHub Releases + Pacman Repository)

**Package name**: `jerry-ai-desktop-bin` (`jerry` and `jerry-git` taken on AUR; `jerry-ai*` free).

**Distribution**: GitHub Releases (primary) — not AUR. The AUR package is **not published**; users add the GitHub-hosted pacman repository directly.

### Release Pipeline (automated on tag push `v*`)

1. **CI validation** — re-runs full CI (tests, lint, builds)
2. **Tauri bundles** — `.deb`, `.AppImage`, `.dmg`, `.msi`, `.tar.gz` (all platforms)
3. **Arch package** — `.pkg.tar.zst` built in clean Docker chroot
4. **Validate & sign** — `pacman -Qip`, GPG sign if secrets present
5. **Repo database** — signed `jerry-ai.db.tar.zst` + `jerry-ai.files.tar.zst`
6. **version.json** — update check endpoint for in-app notifications
7. **Publish** — GitHub Release with all assets; `version.json` deployed to GitHub Pages

### Manual Release Dispatch

```sh
gh workflow run release.yml -f version=X.Y.Z
# Or: GitHub UI → Actions → Release → Run workflow
```

### User Installation (Arch Linux)

```sh
# Add repository to /etc/pacman.conf
[jerry-ai]
Server = https://github.com/Kcosmos7/jerry-ai-desktop/releases/download/vX.Y.Z/$repo

# Import signing key
wget https://github.com/Kcosmos7/jerry-ai-desktop/raw/main/jerry-ai-desktop.pub
sudo pacman-key --add jerry-ai-desktop.pub
sudo pacman-key --lsign-key <KEY_ID>

# Install
sudo pacman -Sy jerry-ai-desktop-bin
```

### Version Bump (required in both files)

```sh
# Edit both to same version (e.g., 1.2.3)
src-tauri/tauri.conf.json   # "version": "1.2.3"
src-tauri/Cargo.toml        # version = "1.2.3"

git add src-tauri/tauri.conf.json src-tauri/Cargo.toml
git commit -m "chore: release v1.2.3"
git tag -a v1.2.3 -m "Jerry v1.2.3"
git push origin main --follow-tags
```

### GPG Signing (configured via GitHub Secrets)

| Secret | Required | Purpose |
|--------|----------|---------|
| `GPG_PRIVATE_KEY` | For signed releases | ASCII-armored private key |
| `GPG_PASSPHRASE` | For signed releases | Key passphrase |

Without secrets: packages build unsigned with warnings; release still publishes.

### Rollback / Recovery

```sh
# Delete bad release
gh release delete v1.2.3
git push origin --delete v1.2.3
git tag -d v1.2.3

# Fix, re-tag, push
git tag -a v1.2.3 -m "Jerry v1.2.3"
git push origin main --follow-tags
```

See `RELEASE.md` for complete release lifecycle, `packaging/arch/README.md` for package details, `docs/repository-setup.md` for GitHub configuration.

## Manual UI checks (run after UI changes)
1. Fresh app data: passcode screen appears; short/mismatched passcodes show plain-language errors. The unlock screen matches designsystem §6 exactly: "Welcome back." heading, "Your conversations are waiting." subtext, "Enter your passcode" placeholder, a Show/Hide passcode control under the input, and an "Unlock Jerry" button; a wrong passcode shows "That passcode didn't work. Try again." (create mode keeps "Create your passcode" + "Continue" and has no peek control).
2. Create passcode → the wizard shows a **single LFM3-VL step** with no step counter and no "Skip for now"; "Finish setup" stays disabled until a model file is picked.
3. Finishing lands on the home screen with a "Welcome to Jerry" conversation; opening it shows the intro message. (The Gemma MTP second action lives in Gemma's model-menu popup — it must never reappear in the wizard.)
4. The Welcome conversation shows the intro message; sending a message updates the sidebar title.
5. Model menu opens above the chip, marks unconfigured models "Not set up yet — click to add it", and picking a file upgrades that entry.
6. Relaunch: unlock screen appears; wrong passcode is rejected; correct passcode restores conversations.
7. `~/.local/share/com.jerryai.jerry/conversations/*.jr` contains no readable message text (encrypted at rest).
8. Delete flow: create a chat, send a message, hover the row and click its delete icon → an inline "Delete this chat?" strip appears in the sidebar (no native dialog); Cancel dismisses it; Delete removes the chat with a toast. Deleting the currently open chat shows the empty state, and deleting every chat does not recreate "Welcome to Jerry".
9. Chat flow (needs a real .gguf picked in the wizard): send a message → a **Thinking…** bubble appears until the first token, then tokens stream in live, the reply persists after relaunch. First send downloads the engine (~22 MB) and may take a moment — plain-language status shows. Switching the model chip and sending again restarts the engine. With no model file picked, sending shows "That model isn't set up yet…".
10. Download popup: with a model not configured, the model menu entry (or the wizard's download link) opens "Ready to download?" showing the file size and your free storage. Download → progress with a Cancel button; cancelling mid-way leaves no file and no `.part` in `models/`; a finished download selects the model. "I already have the file — choose it…" opens the picker; Gemma's popup also offers the optional extra file; the fallback link opens the browser. A picked `.gguf` from Downloads ends up in `~/.local/share/com.jerryai.jerry/models/` with the Downloads copy gone; restarting clears any `.part` leftovers. Storage too small for the file shows the plain-language block before anything downloads (point `models/` at a tiny tmpfs to test).
11. Stats sidebar + Advanced panel: the right-hand panel names the selected model, shows dashes and "Starts when you send your first message." before the first reply, then live Speed (t/s), Room (loaded context), and In use ("n of m tokens" with a bar) while/after a reply; the strip reads "Reading your message… N%" during prompt processing and "Writing a reply…" while tokens stream. The topbar buttons hide/show the panel (choice survives a restart; under 720 px it overlays the chat). The gear opens the Advanced dialog — a separate panel, not the sidebar: picking Cache quality (Auto/f16/q8_0/q4_0) saves with a toast and applies on the next engine start; the conversation-length slider updates its token readout and persists; Esc and the backdrop close it and focus returns to the gear. First run: the slider lands on the 15%-of-free-RAM value (never below ~20k when RAM carries it, never above ~80k). When RAM forces the engine below the slider target, the sidebar adds "Room is smaller than your setting — memory was tight when the model started."; it disappears once the target fits again.
12. **Stage 5 (Soft Spectrum) — General settings:** the topbar has exactly three controls (metrics toggle, dashboard grid button, gear). The gear opens General settings with Appearance (Light/Dark/System — switching persists across a restart), Interface (the performance-sidebar default is honored on the next launch when you have never toggled the panel yourself), Privacy, About Jerry, and an "Advanced settings" row that opens the Advanced panel with General hidden behind it (Done returns to General; Esc unwinds in order). The sidebar bottom has theme + settings + dashboard buttons with the "Runs entirely on your machine" badge on its own line.
13. **Advanced settings (Screen G):** title "Fine-tune how Jerry uses your computer.", "Conversation capacity" first (slider + live token readout), "Memory quality" segmented control, footer "Reset to recommended" + "Done". Reset returns the target to the standing recommendation and KV quality to Auto, then refreshes the panel. The dialog must never stack on top of General settings (clicks must land).
14. **Advanced dashboard (Screen H):** the grid button (topbar or sidebar) opens a full workspace with Overview / Performance / Context / Runtime / Diagnostics. Every number must be real: dashes or "Not measured yet" before anything has run, never invented values. Performance gains a request-history bar graph once two or more replies have completed. Esc or the × closes it and focus returns to the button; reopening works; live stats keep updating while it is open; the memory-backoff warning appears only when RAM actually forced the engine below the slider target.
15. **Stop + Regenerate:** while a reply generates, the Send button swaps in place for a Stop button (no layout shift). Stop keeps whatever text already arrived as the reply and the *next* reply still works (the cancel flag resets — this was a real bug). Stop before the first token shows no error. The latest assistant reply has three actions (copy, regenerate, more); older replies and user messages have no Regenerate. Regenerate drops the old reply and streams a new one from the same history; Stop works during a regenerate too; Enter does not send while generating.

16. **Stage 6 — Responsive behavior + accessibility:** below 1024px both sidebars float over the chat and start collapsed; the close buttons (#sideClose, #statsClose) and scrim (#main::after) properly work; Tab cannot escape a collapsed panel (it leaves the accessibility tree); Tab is trapped inside every modal (passcode gate, wizard, download, General/Advanced panels, dashboard) and full-lap walks stay inside; Esc closes menus in order (message menu → model picker → delete confirm → dashboard → General → Advanced → download popup); Ctrl+, opens Settings; Ctrl+N creates a new chat.

17. **Stage 7f — Security hardening (CI/CD):** all workflows use least-privilege job-level permissions; all third-party actions pinned to immutable commit SHAs; GPG signing keys never echoed in logs (imported via `printf`); fork PRs cannot access signing secrets (conditional on `github.repository == 'Kcosmos7/jerry-ai-desktop'`); key management documented in `docs/key-management.md`.

18. **Stage 7a — JerryV2 voice asset compatibility:** The `JerryV2.safetensors` file at `assets/voice/JerryV2.safetensors` is **fully compatible** with Phonon 31M's voice conditioning format. It contains a `speaker_wavs` tensor of shape `[1, 512, 125]` (float32) with metadata `sig: ba7a5a45, epoch: 300`, matching Phonon 31M's `embeddings_ext: ["ba7a5a45@300"]` and `speaker_mimi.encoder_latent_dim: 512`. No conversion required — loads directly via `ptts::loader::load_voice_emb()`. File moved to `assets/voice/JerryV2.safetensors` (original preserved). License verification pending.

19. **Stage 7b — Phonon 31M runtime:** Native Rust via `ptts` crate (candle/xn backend). No Python service, no WASM, no FFI. Model: `gradium/phonon-31m-en` (Apache-2.0), q8 GGUF 64.5 MB. Dependencies: `ptts` crate (features: `audio`, `hf`), `candle`/`xn` tensor framework, `tokenizers`, `symphonia`, `rubato`, `kaudio`, `safetensors`, `hf-hub`. All dependencies MIT/Apache-2.0. Voice format: `speaker_wavs` latents `[1, 512, T]` projected via `speaker_proj` to `[1, T, 512]`. JerryV2 compatible as-is.

20. **Stage 7c — Google Search MCP:** Selected `pranavms13/web-search-mcp` (Python, FastMCP, Selenium + headless Chrome). Multi-engine fallback (Google → DuckDuckGo → Bing), CAPTCHA detection, engine status API, pluggable backends (Selenium/Obscura), MIT license. Bundled as standalone binary via pyinstaller in `src-tauri/bin/`. Rust MCP client over stdio (JSON-RPC 2.0). Tools: `search_web`, `get_webpage_content`, `get_search_engine_status`, `reset_search_engines`.

21. **Stage 7d — Ambient animation rendering:** Canvas 2D with curl noise flow field + particle system (not WebGL, not CSS-only). 80-150 particles, curl noise flow field (3D Perlin, z-time evolution), 8 states (idle/receiving/thinking/searching/generating/speaking/completed/error), audio-reactive via RMS. Canvas 2D chosen for: visual fidelity for fluid organic motion, audio reactivity via JS, simpler maintenance vs WebGL, better reduced-motion support. Target: <2% CPU idle, <10% active. Module: `web/ambient/` following `spectrum.js` pattern.

22. **Stage 7e — Architecture contracts:** Defined in `docs/architecture/ambient-contracts.md`. Covers: global AppState machine (8 states), AmbientController TS/Rust interfaces, VoiceController TS/Rust interfaces, SearchController TS/Rust interfaces, MCP client JSON-RPC 2.0 over stdio, AudioBuffer format, Settings schema (Ambient/Voice/Search/Welcome), Audio playback contract, Settings persistence/migration, Error handling, Testing contracts, Security boundaries. All interfaces versioned and documented.

## CI/CD Security Verification Commands

```sh
# Verify action pinning (no mutable tags in workflows)
grep -rn "uses:" .github/workflows/ | grep -vE "@[0-9a-f]{40}|# v" || echo "All actions pinned"

# Verify job-level permissions
grep -A2 "permissions:" .github/workflows/ci.yml .github/workflows/release.yml

# Verify fork PR protection
grep -rn "github.repository ==" .github/workflows/

# Verify GPG secret handling (no echo)
grep -rn "GPG_PRIVATE_KEY" .github/workflows/

# Run CI locally (requires act or push to test)
# cargo test (verified: 86 pass)

# Check workflow syntax
python3 -c "import yaml; [yaml.safe_load(open(f)) for f in ['.github/workflows/ci.yml', '.github/workflows/release.yml']] && print('YAML OK')"
```

## Release Infrastructure Verification

```sh
# Verify Arch package build locally (requires docker)
cd packaging/arch && ./build-package.sh <tarball> <version>

# Verify package signature
gpg --verify jerry-ai-desktop-bin-*.pkg.tar.zst.sig

# Verify repo database
gpg --verify jerry-ai.db.tar.zst.sig

# Check version.json endpoint
curl -s https://Kcosmos7.github.io/jerry-ai-desktop/version.json | jq .
```



## Stage 8 — Ambient Animation (manual native check)

18. **Stage 8 — Ambient animation:** The chat area (`#chatScroller`) shows a fluid, organic particle animation that reacts to real application events:
   - Idle: slow organic swirling (violet→blue)
   - Sending message: brief coral pulse (receiving)
   - Thinking: pronounced layered movement (blue→violet)
   - Searching: radial yellow/jade pulses
   - Generating: full spectrum cycle
   - Speaking: coral particles react to audio amplitude (RMS)
   - Completed: fade to idle
   - Error: subtle red flash
   - prefers-reduced-motion: static gradient fallback, no animation
   - Reduced motion respected, CPU <2% idle, <10% active

## Stage 9 — Button Micro-interactions (manual native check)

19. **Stage 9 — Button micro-interactions:** Every button and interactive control has consistent, polished hover/press/focus states driven by design tokens:
   - Hover: subtle lift (`--scale-hover: 1.02`) + elevated shadow (`--shadow-pop`) on small controls (icon buttons, chips); full-width dialog buttons (`.btn-primary`, `.btn-ghost`, `.gate-btn`) and menu rows use light/background + shadow only — a card-wide row that scales reads as the whole dialog pulsing
   - Press: compression (`--scale-press: 0.96`) with `--ease-spring`, which is deliberately **non-bouncy** (`cubic-bezier(.3,.9,.25,1)` — designsystem §15 "natural, not bouncy"); full-width buttons darken (`brightness(.84)`) and flatten (`--shadow-press`) instead of scaling
   - Focus: visible ring, no outline jump (transform: none on focus-visible)
   - All variants covered: `.btn-primary`, `.btn-ghost`, `.icon-btn`, `.icon-btn-sm`, `.act-btn`, `.conv-del`, `.confirm-btn`, `.seg button`, `#sendBtn`, `#stopBtn`, `#modelChip`, `#msgMenu button`, `#popover button`, `.dl-x`, `#dlActions button`, `.gate-btn`, `.update-banner-btn`, `.update-banner-dismiss`, `.dash-tab`, `.dash-graph-bar`, `.download-link`
   - Checkboxes: press spring + focus ring (`.gen-check input`)
   - Copy-success toast: checkmark draw animation + color flash (`--accent` → `--success`)
   - Voice buttons (future-proofing): `.voice-btn.recording` (pulse ring), `.voice-btn.playing` (rotate), `.voice-btn.paused` (hold), `.voice-btn.stopping` (spring back)
   - Reduced motion: all transitions → 0.01ms, transforms → none, animations → none
   - Tokens used everywhere: `--t-hover`, `--t-press`, `--t-menu`, `--ease`, `--ease-spring`, `--scale-hover`, `--scale-press`, `--shadow-pop`, `--shadow-press`


## Stage 10 — Web Search (manual native check)

20. **Stage 10 — Web search (complete):** Full search integration with frontend:
   - `search_web_cmd(query: String) -> SearchResponse` — no MCP server, no headless browser
   - Multi-engine fallback: DuckDuckGo (HTML, no JS) → Bing → Google
   - Rate limited: 2s minimum between requests, 15s timeout per engine
   - Returns structured `SearchResponse` with `query`, `results[]` (title, url, snippet, source), `engine_used`, `timestamp`
   - Tauri command registered in `invoke_handler`
   - Rust unit tests pass (`cargo test`: 89 pass, 6 ignored)
   - **Frontend complete:** Search button in composer, results panel with source badges, clickable URLs
   - **Citations:** Results injected as system message, inline `[¹]` citations in replies, source attribution line
   - **Settings:** Web Search toggle in General settings (Screen I)
   - **Ambient:** Dispatches `app:state` with `searching` → `completed` states
   - **Mock:** Browser preview works with mock SearchResponse
   - **Security:** All content treated as untrusted, escaped before render

## Stage 11 — Voice Synthesis (manual native check)

21. **Stage 11 — Phonon 31M Voice (complete):** Local TTS fully integrated:
   - Rust engine: `src-tauri/src/voice.rs` using `ptts` crate (candle/xn, Apache-2.0)
   - Model: `gradium/phonon-31m-en` q8 GGUF (~64.5 MB), downloaded on first use
   - VoiceId: BuiltIn (default-voice.safetensors) + JerryV2 (bundled 252 KB .safetensors)
   - Tauri commands: `get_voice_assets_status`, `synthesize_voice`, `download_voice_assets`, `cancel_voice_download`
   - **Frontend playback:** `AudioContext` + `AudioBufferSourceNode`, play/pause/stop/seek, progress, volume
   - **Message controls:** Speaker icon on assistant messages (hover-revealed), progress ring, stop button
   - **Auto-play:** Toggle in General settings, speaks on reply completion
   - **Voice settings:** Enable, Auto-play, Default voice (BuiltIn/JerryV2), Volume slider
   - **Ambient integration:** RMS envelope → `ambient:audio` events (~30fps), `speaking` state with coral particles, `app:state` transitions `speaking` → `completed` → `idle`
   - **Mock:** Browser preview works with silent audio buffer
   - **Tests:** 3 new Rust unit tests, Playwright 8/8 suites PASS

## Stage 12 — Unified State Machine (manual native check)

22. **Stage 12 — Unified experience & state sync (complete):** Single frontend state machine in `web/app.js`:
   - `AppState` enum (idle / receiving / searching / thinking / generating / speaking / completed / error) + `VALID_TRANSITIONS` guard; `setAppState()` is the only transition path (invalid transitions `console.warn` + no-op); dispatches `app:state` on **`window`** (bubbles:false — ambient + composer spectrum listen on `window`, not `document`); auto `completed → idle` after 2 s when voice is off; stats sidebar phase mapping (reading / writing / speaking)
   - Flow: send → `receiving → thinking → generating → completed → idle`; a search inserts `searching`; voice auto-play inserts `speaking` before `completed`
   - Stop keeps the arrived text (`completed → idle`, no error) and the stop flag resets so the next send works; a new send cancels pending search/synthesis/generation
   - Verified with Playwright event capture: send `["receiving","thinking","generating"]`, stop ends `[…,"completed","idle"]`, re-send after stop works, replies render, zero console errors; `cargo test` 89 pass; `node --check web/app.js`

## Stage 13 — Settings & User Controls (manual native check)

23. **Stage 13 — Settings & user controls (complete):** General settings gained real persistence and new sections:
   - **Settings layer:** Tauri commands `get_settings` / `save_settings` (payload nested as `{ settings: {...} }`; returns the sanitized/authoritative values) read/write 10 preference fields on `Config`, each `#[serde(default)]` so pre-Stage-13 config files parse unchanged. Sanitization corrects instead of rejecting: intensity ∈ subtle/normal/expressive, results 1–8, volume 0–1 (NaN→1.0), voice default ∈ builtin/jerryv2, sink id ≤256 chars. Browser preview falls back to mirrored `localStorage` keys; **theme stays in localStorage** (it applies before unlock).
   - **Ambient animation section:** enable/disable destroys/re-attaches the chat canvas live; Intensity seg Subtle/Normal/Expressive calls `setIntensity` live; read-only `prefers-reduced-motion` notice text.
   - **Web search:** "Results per search" seg (3/5/8) → `search_web_cmd(query, maxResults)` (Rust clamps 1..=8 and truncates; mock slices). Default stays **ON** — its shipped default since Stage 10; do not flip it. The 2 s rate limit is deliberately not user-configurable (safety guard).
   - **Voice:** playback-device `select` only appears when `AudioContext.setSinkId` exists and >1 audiooutput device is present; the persisted sink is applied to every newly created AudioContext.
   - **Reset settings to defaults:** two-step inline confirm (no native dialog — first click arms "Click again to reset", 4 s revert), resets preferences + theme to System, re-syncs the dialog, toast "Settings reset to defaults." Never touches passcode/models/Advanced panel values.
   - **Ambient animation bug fixed (it had never run in the app):** `initAmbient` guarded on the nonexistent `window.attachAmbient` (the module exports `window.JerryAmbient.attach`) and only ran `if (hasTauri)`; `ambient.js` also had `_resize()` before system init (TypeError), `_startLoop()` called but never defined, `style.height` written onto the `height` attribute (NaN → invisible buffer), particle pool never respawning (canvas went blank after ~2 s), and `dpr` applied twice. Now initializes in browser preview too and honors the ambient setting.
   - **Accessibility:** every settings toggle is `role="switch"` with `aria-checked` synced on change and on dialog open; volume/device rows label their controls via `aria-labelledby`.
   - Verified: `cargo test` 93 pass (4 new — pre-Stage-13 config migration, settings round trip, sanitization clamps, max-results clamp); Playwright 27/27 (sync → toggle → persistence across reload → two-step reset, ambient canvas on/off, zero console errors *and* warnings) + search-button-visible-by-default/slice check; full instrumented probe `ERRORS: none`; `node --check` on `app.js` and `ambient/ambient.js`.

## Stage 14 — Butler Welcome Experience (manual native check)

24. **Stage 14 — Butler welcome experience (complete):** A memorable first-launch tour with Reginald the butler (Phonon + JerryV2 voice):
   - **Rust config:** `welcome_tour_completed`, `welcome_tour_version`, `welcome_tour_enabled` fields on `Config` with `#[serde(default)]` migration; 3 new tests (96 total pass).
   - **Welcome overlay** (`#welcomeOverlay`): full-screen modal after setup, before chat; butler avatar with spectrum ring; 8-step script with personality variants (formal/warm/concise); progress indicator; Next/Skip buttons; focus trap; Escape to skip.
   - **Spotlight animation** (`#welcomeSpotlight`): CSS radial gradient with `--spot-x/--spot-y/--spot-r` custom properties; highlights sidebar → chat → stats → topbar → model chip → voice controls → closing; respects `prefers-reduced-motion` (instant snap).
   - **TTS integration:** Uses `synthesizeAndPlay` with JerryV2 voice for formal, builtin for warm/concise; ambient state syncs to `SPEAKING` via existing `setAppState`; graceful fallback if TTS fails (text-only, continue).
   - **Settings integration** (General → Welcome Experience): enable/disable toggle, personality segmented control (formal/warm/concise), "Replay welcome tour" button; all persist via `get_settings`/`save_settings` + localStorage mirror.
   - **Flow:** `finishSetup` (after `complete_setup`) → loads settings → runs tour if enabled & not completed → `enterApp`; tour marks `welcome_tour_completed=true`, `version=1` on finish/skip.
   - **Voice disabled:** tour runs text-only, no TTS, ambient stays idle.
   - **Reduced motion:** spotlight snaps without radius animation.
   - Verified: `cargo test` 96 pass (+3 welcome tests); `node --check` on `app.js`, `welcome.js`; welcome markup/styles in index.html/styles.css; personality variants implemented; spotlight targets correct UI regions; settings sync works.
