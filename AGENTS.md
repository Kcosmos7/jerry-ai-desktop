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
- `src-tauri/src/voice/` — the voice directory module: `mod.rs` (Phonon 31M TTS + native rodio playback, unchanged command paths), `state.rs` (pure four-state machine + inactivity timer), `capture.rs` (cpal 16 kHz mono mic capture, gate, resample fallback), `wake.rs` (livekit-wakeword v2 detector), `stt.rs` (TinyASR worker thread + asset download), `agent.rs` (the Voice Agent orchestrator: pure core + async runner + SEARCH: protocol). Design authority: `docs/architecture/voice-agent-plan.md`.
- `web/index.html`, `web/app.js`, `web/styles.css` — the whole UI. `app.js` includes a browser mock backend so the flow can be previewed without Tauri. Plus, for the Soft Spectrum overhaul: `web/tokens.css` (every color/font/spacing/timing constant — change design values here and nowhere else), `web/fonts.css` + `web/fonts/*.woff2` (Manrope, IBM Plex Mono — bundled, never fetched at runtime), `web/spectrum.js`/`web/spectrum.css` (the signature animation module; `app.js` stays the only file that calls `invoke`), `web/dashboard.js`/`web/dashboard.css` (Advanced dashboard workspace), `web/voice.js` (the Voice Agent stage renderer — same no-invoke contract), `web/vendor/` (pinned `marked` + `highlight.js`).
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
cargo tauri dev      # runs the desktop app (needs a display) — VERIFIED
cargo test           # 219 unit tests pass + 13 ignored live tests: crypto, store (incl. conversation deletion, config/model-path round trip incl. advanced settings + voice-agent fields, model adoption + free space + .part sweep, GGUF architecture reader incl. synthetic-header shapes, frontend settings-payload wire shape), GGUF validation, llama asset matching, URL safety, page fetch (title/prose extraction, main-content preference, script/style/nav dropped, 40k-char truncation marker, local-server fetch + non-HTML refusal, non-http scheme refusal), download streaming (progress, cancel, truncation, non-model refusal, non-GGUF body accepted when no GGUF is expected), voice (bundled JerryV2 found from the build dir, missing custom voice falls back to built-in), voice agent (state-machine loop + illegal edges, turn-end gate incl. stale-EOU cancel, sentence splitter incl. run-on cap, SEARCH: marker protocol incl. one-search-per-turn + colon boundary, event wire format, mic capture resampler/downmix/frame carry, wake frame carry + threshold, STT event conversion + gunzip CRC, voice-agent config migration), inference (args incl. metrics/KV flags, per-model sampling, SSE parsing, engine-refresh detection, failure messages, stats parsers + fetch, context sizing: bytes-per-token vs. measured engine, Auto KV ladder, RAM scenarios incl. plain-language refusal, first-run 15% target), lib (stop-flag reset so one Stop never cancels the next reply; pacman-install detection so AppImage/.deb users never see pacman advice; update check: live Pages response returned, Pages-down API fallback, both-down quiet no-update, older-published-version not an update), byte formatting, palette (WCAG AA contrast guard)
cargo test live_download -- --ignored   # opt-in: really downloads llama-server from GitHub
cargo test live_chat -- --ignored       # opt-in: engine + ~470 MB test model into /tmp/opencode, real streamed reply
cargo test live_voice -- --ignored      # opt-in: ~65 MB Phonon voice into /tmp/opencode, real synthesised audio
cargo test live_page_fetch -- --ignored # opt-in: reads a real page over the network (skips if unreachable)
cargo test live_stt -- --ignored        # opt-in: ~35 MB TinyASR pack into /tmp/opencode, real worker transcribes the fixture wav ("Hey LiveKit!", ~0.75 s incl. model load — verified)
cargo test live_wakeword -- --ignored   # opt-in: ~7 MB hey_livekit.onnx + fixture wavs, real inference (positive wakes at 0.777, negative stays silent — verified)
cargo test live_agent_pipeline -- --ignored # opt-in: the FULL runner on fake ports — fake mic (fixture wav) + real STT worker + scripted turn + recording TTS sink; asserts the whole event sequence end to end (~3 s with assets cached — verified)
```

`cargo tauri dev` is the **only** way to run a debug build: the Tauri CLI is also the dev server, holding `web/` on `127.0.0.1:1430`. Running `./target/debug/jerry` on its own leaves nothing listening, so the WebView renders "Could not connect to 127.0.0.1:1430" instead of the app (verified with a screenshot, not guessed). A release/bundled build embeds the frontend and does not need the CLI.

### Build size (verified Dec 2026)

Only `src-tauri/target/` ever grows — the real code is ~1 MB and `.git` is 4.6 MB, so a "45 GB project" figure is always a stale reading of build cache. `Cargo.toml` sets `[profile.dev] debug = "line-tables-only"`; cargo's default `debug = 2` (full DWARF) put `target/` at **19 GB** across this ~765-crate tree, and with line tables a clean rebuild lands at **5.7 GB** (`debug` 3.6 GB — 3.5 GB of it build-script output; `release` 1.7 GB and `doc` 435 MB are separate and untouched). Our own artifacts: `libjerry_lib.a` 1.2 GB → 570 MB, `.rlib` 211 MB → 49 MB, `.so` 365 MB → 89 MB, the binary 455 MB → 174 MB. Line tables survive (`readelf --debug-dump=decodedline target/debug/jerry` lists `src/lib.rs` entries), so `RUST_BACKTRACE` still gives file:line — only type info, macro expansion and inlined-frame detail are gone. Set `debug = 2` back for the duration of an lldb/gdb session.

**A full rebuild of all 765 crates takes ~54 s** (7m23s CPU), so `rm -rf src-tauri/target/debug` is cheap and safe, and it is the only way to clear the stale-hash-dir leak: cargo creates a fresh `build/<pkg>-<hash>/` whenever the profile or fingerprint changes and never deletes the old one (11 stale `jerry/` dirs had piled up 3.6 GB; once before that, 78 dirs held 25 GB). Run it when `target/` looks too big — nothing but time is lost.

Caveat: cargo's `debug` setting does not reach C code compiled by build scripts (the `cc` crate reads cargo's `DEBUG` env var instead), so ~16 MB of `.debug_info` in the binary comes from brotli/zstd/xz and is not governed by this profile.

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

1. **CI validation** — `release.yml` reuses `ci.yml` (needs `workflow_call` in `ci.yml`; without it the `uses:` reference is invalid and the workflow fails to parse). Live tests are **skipped** here — they run on pushes to `main` (with one retry) and on `workflow_dispatch`, so a tag cut from a green main never re-downloads a 470 MB model just to publish. The `tauri-build` job in `ci.yml` is also **skipped under `workflow_call`** (`if: github.event_name != 'workflow_call' && ...`) so a release never waits on a mac runner inside ci-validation; it still builds all platforms on push/PR.
2. **Tauri bundles** — `.deb`, `.AppImage`, pacman `.tar.gz`, `.msi`, `.exe` for Linux + Windows, built **only** (no `tagName`/`releaseName`/`releaseId` on `tauri-action`, so the build jobs don't race to create a release and don't need `contents: write`). **macOS is deliberately NOT in this matrix**: the `macos-latest` pool is capacity-constrained (a leg can be cancelled with zero steps after ~15 min), so the universal `.dmg` is built by a separate `tauri-bundle-macos` job with `continue-on-error: true` that nothing in the publish path `needs`. `attach-macos-dmg` runs after `publish-release` and uploads the DMG with `gh release upload` only when the mac build produced one — best effort, never gates publish.
3. **Arch package** — `.pkg.tar.zst` built in Docker (the runner ships Docker preinstalled; do **not** `apt install docker.io` — it breaks the bundled engine)
4. **Validate & sign** — `pacman -Qip` inside an `archlinux/archlinux` container; GPG sign detached **binary** sigs (`.sig`, never `--armor` — armored sigs are named `.asc` and pacman/workflow globs expect `.sig`)
5. **Repo database** — `packaging/arch/make-repo.sh` runs `repo-add`, signs with explicit `--pinentry-mode loopback --passphrase` (NOT `repo-add --sign`, which needs interactive pinentry), and replaces repo-add's **symlinks** with real `jerry-ai.db`/`jerry-ai.files` files — GitHub Pages cannot serve symlink targets
6. **version.json** — update check endpoint; job declares `outputs.version` (else `tag_name: v${{...}}` expands to a bare `v`) and emits **stable** Pages asset URLs
7. **Publish** — `actions/download-artifact ... merge-multiple: true` gathers every artifact (the old `find . -name` copy found nothing → empty releases), creates the GitHub Release, then deploys **`version.json` + `repo/`** to GitHub Pages with `keep_files: false` (no 1 GB Pages creep)

**Verified (Dec 2026, this machine is Arch / pacman 7.1):** `make-repo.sh` tested locally (unsigned + passphrase-signed: Good signatures in a clean keyring, 0 symlinks, 0 `.asc`); full pacman chain proven with `unshare --map-root-user pacman --config ... --root ...` — db fetch → package download → integrity check → install; workflow's python/assembly steps simulated; `bash -n` clean. Workflows pass **actionlint + shellcheck** (downloaded to `/tmp/opencode/actionlint`, `/tmp/opencode/shellcheck-v0.10.0/`). `cargo fmt --all -- --check` and `cargo clippy --all-targets -- -D warnings` both clean — both run in `ci-validation`.

**In-app update check:** `check_update` tries `version.json` on Pages first (no rate limits), falls back to the GitHub Releases API; `check_update_from` holds the URL logic so tests point both sources at a local one-shot HTTP server. Regression covered: a live Pages response is returned, not swallowed.

### Manual Release Dispatch

```sh
gh workflow run release.yml -f version=X.Y.Z
# Or: GitHub UI → Actions → Release → Run workflow
```

### User Installation (Arch Linux)

```sh
# Add repository to /etc/pacman.conf — stable URL, set once, never edited again
[jerry-ai]
Server = https://kcosmos7.github.io/jerry-ai-desktop/repo
SigLevel = Optional

# Install (every future release arrives via the usual -Syu)
sudo pacman -Syu jerry-ai-desktop-bin
```

No key import: releases through **v0.1.0 are unsigned** (no signing key exists yet), which is
exactly what `SigLevel = Optional` permits — pacman.conf(5): with `Optional`, "absence of a
signature is not an error" (verified against the live unsigned repo: `pacman -Sy` syncs it and
`pacman -Si jerry-ai-desktop-bin` resolves, exit 0). When a key is created, commit its public
half as `jerry-ai-desktop.pub`, switch that line to `SigLevel = Required`, and tell users to
import the key — the release notes for each version state which applies.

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
curl -s https://kcosmos7.github.io/jerry-ai-desktop/version.json | jq .

# Check the pacman repo database (what /etc/pacman.conf points at)
curl -sI https://kcosmos7.github.io/jerry-ai-desktop/repo/jerry-ai.db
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
   - **Results are sent to Jerry; only the small URL text opens the browser (Stage 18 behavior):** clicking a result row sends it to Jerry right away — the typed query and the result go out as one message after the page's full text is fetched as context (see Stage 18). The URL line under a result and any URL in a reply still call `open_external_link` → OS default browser. The old "inject results as a system message" citation path was removed in Stage 17 and stays gone — the page text is real fetched content, never a citation list.
   - **Settings:** Web Search toggle in General settings (Screen I)
   - **Ambient:** Dispatches `app:state` with `searching` → `completed` states
   - **Mock:** Browser preview works with mock SearchResponse
   - **Security:** All content treated as untrusted, escaped before render

## Stage 11 — Voice Synthesis (manual native check)

21. **Stage 11 — Phonon 31M Voice (complete; Dec 2026: playback moved native):** Local TTS fully integrated:
   - Rust engine: `src-tauri/src/voice.rs` using `ptts` crate (candle/xn, Apache-2.0)
   - Model: `gradium/phonon-31m-en` q8 GGUF (~64.5 MB), downloaded on first use
   - VoiceId: BuiltIn (default-voice.safetensors) + JerryV2 (bundled 252 KB .safetensors)
   - Tauri commands: `get_voice_assets_status`, `synthesize_voice`, `speak_voice`, `stop_voice`, `download_voice_assets`, `cancel_voice_download`
   - **Native playback (the path that actually ships sound):** WebKitGTK's `AudioContext` carried digital silence on real hardware (monitor capture: peak 0.0000 while a live 24 kHz stream sat connected), so playback moved into Rust. A dedicated thread (`jerry-voice-out`) owns the audio device via `rodio::DeviceSinkBuilder::open_default_sink()` (rodio 0.23 — `OutputStream`/`Sink` no longer exist; `Player::connect_new` per line), and `ptts`'s streaming API (`SynthApi::stream_with` → `SpeechStream` iterator of PCM chunks) queues `SamplesBuffer`s as they are generated — first audio starts before synthesis finishes. `speak_voice(text, voice, volume, on_event)` returns once queued; a `Channel<VoiceEvent>` reports `started` / `rms` (≈30/s, loudness for the ambient animation, kept flowing during playback from the audio at the playhead) / `finished{stopped, error}`. `finished` fires when the speaker actually falls silent, not when synthesis ends. System default output device (locked decision — the OS sound settings control routing; the Settings playback-device picker only affects the Web Audio fallback).
   - **Web Audio fallback (kept):** if `speak_voice` errors (no audio device, older backend) or a line reports `finished{error}`, `synthesizeAndPlay` automatically falls back to `synthesize_voice` + `AudioContext`. Browser preview always uses the fallback (its mock returns a deliberately silent buffer — see Stage 14 note 4).
   - **Frontend:** `speakNative()` in `app.js` wraps the native path; `stopVoice()` sends `stop_voice` and retires the session so late events can't resurrect a stopped state. Also fixed: `stopVoicePlayback` was called in two places but never defined (ReferenceError on Stop-during-speech).
   - **Message controls:** Speaker icon on assistant messages (hover-revealed), progress ring, stop button
   - **Auto-play:** Toggle in General settings, speaks on reply completion
   - **Voice settings:** Enable, Auto-play, Default voice (BuiltIn/JerryV2), Volume slider (passed to `speak_voice`)
   - **Ambient integration:** backend RMS → `ambient:audio` events, `speaking` state with coral particles, `app:state` transitions `speaking` → `completed` → `idle`
   - **Mock:** Browser preview works with silent audio buffer
   - **Tests:** `voice_events_serialize_to_the_wire_format` + `chunk_rms_measures_loudness` unit tests; opt-in `live_voice_plays_natively` (`cargo test live_voice_plays_natively -- --ignored`) runs the real worker on the real device and asserts finished-without-error plus real RMS — audible while it runs. `cargo test live_voice -- --ignored` still covers buffer synthesis (3.52 s @ 24 kHz, peak 0.396).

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

24. **Stage 14 — Butler welcome experience (complete):** A memorable first-launch tour with Jerry the butler (Phonon + JerryV2 voice):
   - **Rust config:** `welcome_tour_completed`, `welcome_tour_version`, `welcome_tour_enabled` fields on `Config` with `#[serde(default)]` migration; 3 new tests (96 total pass).
   - **Welcome overlay** (`#welcomeOverlay`): full-screen modal after setup, before chat; butler avatar with spectrum ring; 8-step script with personality variants (formal/warm/concise); progress indicator; Next/Skip buttons; focus trap; Escape to skip.
   - **Spotlight animation** (`#welcomeSpotlight`): a paper veil with an **elliptical hole masked out** (`mask-image: radial-gradient(ellipse …)`, driven by `@property --spot-rx/--spot-ry`), so the hole reveals the real interface instead of dimming it; aims at sidebar → chat → stats → topbar → Settings gear; a 96px floor keeps a small control from producing an invisible hole; respects `prefers-reduced-motion` (instant snap).
   - **TTS integration:** Uses `synthesizeAndPlay` with JerryV2 voice for formal, builtin for warm/concise; ambient state syncs to `SPEAKING` via existing `setAppState`; graceful fallback if TTS fails (text-only, continue).
   - **Settings integration** (General → Welcome Experience): enable/disable toggle, personality segmented control (formal/warm/concise), "Replay welcome tour" button; all persist via `get_settings`/`save_settings` + localStorage mirror.
   - **Flow:** `finishSetup` (after `complete_setup`) → loads settings → `enterApp()` → runs tour if enabled & not completed; tour marks `welcome_tour_completed=true`, `version=1` on finish/skip.
   - **Voice:** the tour **speaks unconditionally** — it calls `app.ensureVoiceAssets()` on its own and downloads the ~65 MB Phonon model on first run. The Voice setting governs chat auto-play only, never the tour.
   - **Reduced motion:** spotlight snaps without radius animation.
   - Verified: `cargo test` 108 pass; `node --check` on `app.js`, `welcome.js`; welcome markup/styles in index.html/styles.css; personality variants implemented; spotlight targets correct UI regions; settings sync works. See Stage 15 for the end-to-end verification of this flow.

## Stage 15 — First-run tour & voice fixes (manual native check)

25. **Stage 15 — The first run now actually completes.** A fresh launch used to freeze after setup: `finishSetup` did `await import("./welcome.js")` on a classic IIFE with no ES exports, so `startWelcomeTour` was `undefined`, the throw landed *after* `$("wizard").hidden = true`, and `enterApp()` never ran — body stayed `locked` + `inert`. Fixed, plus everything else that had never been exercised end-to-end:
   - **Tour call sites:** `welcome.js` is reached through a guarded `runWelcomeTour()` helper (never `import()`), used by both `finishSetup` and the Settings → Replay button. The tour runs **after** `enterApp()` (the app must be unlocked and out of `inert` to be spotlighted) and is wrapped in its own try/catch — a tour failure can never strand the user.
   - **Spotlight:** rewritten as a veil with an elliptical hole *masked* out (`--spot-rx`/`--spot-ry`), so the hole reveals the real UI. A circle sized to cover a full-width element covered the whole window; a centred card covered the hole it was meant to show. The card is **bottom-anchored**, `z-index: 100` (above the veil's 90), and the toast moves to the top during the tour so it can never land on the buttons.
   - **Script alignment:** `SPOTLIGHT_TARGETS` was off by two and pointed at `.voice-btn` / `#modelChip`, which do not exist as standalone elements. Remapped to sidebar → chat → stats → topbar → Settings gear for all three personalities.
   - **Skip/Escape:** `waitForNext()` never resolved on Skip, ✕ or Escape, so the tour hung. Rewritten around `advance()`/`requestSkip()`; `#welcomeSkipAlt` is un-hidden as a labelled escape hatch; `card` has `tabindex="-1"` so `card.focus()` works.
   - **Layout:** the tour opens `#sidebar` + `#stats` and adds `body.touring` (which also disables their transitions, so geometry is measured at rest), then restores the user's original arrangement in `finally`. The stored preference is never rewritten.
   - **Voice (three separate bugs, all fatal to sound):**
     1. `assets/voice/JerryV2.safetensors` was only looked up relative to the working directory and the executable — neither of which has it under `cargo tauri dev` or `./target/debug/jerry`. Now `bundled_jerryv2()` also tries `CARGO_MANIFEST_DIR`, so the copy always happens.
     2. The upstream model file was renamed (`phonon-31m-en-q8.gguf` → `model.q8.gguf`) and answered **404**, so voice could never download. The local filename is deliberately unchanged so anyone who already has the file keeps it.
     3. `save_response_to` applied the **GGUF magic check to every file**, so `config.json` — the second asset in the list — was rejected on every attempt. `FileCheck::Gguf` / `FileCheck::Any` now express what each download must look like.
     - Also: a missing JerryV2 file now falls back to the built-in voice (`voice_name_for`) instead of failing the line, download progress is cumulative across the four files (it used to restart at zero per file and never reach 100%), and a non-2xx answers in plain language instead of "try a different source" — a link the user cannot change.
   - **Automated:** `cargo test` 108 pass + 7 ignored; `cargo test live_voice -- --ignored` downloads the real model and synthesises **3.52 s of 24 kHz audio, peak 0.396**; headless CDP driver (`/tmp/opencode/jerrytour/drive.js`) runs the whole first-run flow at 1000×700, 1440×900 and 760×900 — 40/40 fresh, 31/31 skip, 29/29 Escape, **zero console errors**, and the state log shows `speaking → completed` ×8 (all eight lines spoken).
   - **WebKitGTK is covered too** (`WebKitWebDriver` + MiniBrowser, `/tmp/opencode/jerrytour/wd-flow.js`): the tour's `@property` radii, `mask-image` hole, `color-mix` colours and `AudioContext` all work in the engine the native app actually ships — **40/40**, all 8 lines, Skip, Escape, replay, layout restore, zero console errors. The spotlight hole was proven by pixels, not by eye: with a fresh-frame marker (WebKitWebDriver sometimes returns a stale compositor frame — always verify before measuring) the topbar strip reads sd 3.0 while the hole sits on the chat and **sd 24.6 when it moves onto the topbar**, so the hole lights exactly its target and nothing else.
   - **Gotcha while testing:** each WebDriver session gets a fresh profile, so the flow is always a *real* first run — create passcode → wizard → Finish. Never click a "Replay welcome tour" button found via `querySelectorAll("button")`: the one in the hidden settings dialog matches, and the tour then opens over the passcode gate, silently measuring the wrong screen.
   - **Manual native checks (WebKitGTK has no CDP, but `WebKitWebDriver` covers the flow — what is left needs a real display and speakers):**
     1. Delete `~/.local/share/com.jerryai.jerry/`, run `cargo tauri dev`, create a passcode, pick or download the model, **Finish setup**.
     2. The app must land **unlocked** on the Welcome conversation — not frozen behind the wizard. The tour then opens on its own.
     3. Jerry's card is at the bottom; each Next moves a visible bright hole to sidebar → chat → stats → topbar → gear. Nothing is hidden behind the card, and the voice-download toast (top of the window, ~65 MB) never covers the buttons.
     4. All eight lines are **audible**; the butler avatar carries the flowing spectrum. (Audible only in the native app: the browser preview's `synthesize_voice` mock returns an all-zero buffer on purpose — no voice model can run in a tab — so a silent tour in a URL-bar window is expected, not a bug.)
     5. **Skip tour**, **✕** and **Escape** all end it immediately, restore the sidebar/stats to how they were, and leave the app usable. Reopening from **Settings → Welcome Experience → Replay welcome tour** works too.
     6. Relaunch: the tour does **not** run again; `config.json` shows `welcome_tour_completed: true`.

## Stage 16 — Real-app run: three bugs found by actually using it (manual native check)

26. **Stage 16 — Drove the shipped app end-to-end** (unlock → tour → chat with the real `lfm3vl.gguf`) instead of the browser preview, and found three bugs that only appear natively:
   - **Send reloaded the page back to the lock screen** (regression from `6262948`, Dec 22): the `isSending` wrapper `sendMessage()` stopped forwarding the submit event, so `handleSend()` got `undefined` and threw before `preventDefault()` — the form then performed its **default submit → navigation → full reload → gate**. The typed message vanished and nothing was sent. Fix: `sendMessage(event)` cancels the default synchronously first, then forwards the event. Symptom to remember: *typing works, Enter "sends", and you're back at "Welcome back."*
   - **Every native `save_settings` call failed silently** (wire-key mismatch): the frontend has always sent `search_max`, but `UserSettings.search_max_results` had no serde rename/alias, so deserialization failed on every save. The frontend swallowed the error and fell back to localStorage — settings *looked* to work, but `config.json` never changed, and the next launch loaded stale backend values over them. Fix: `#[serde(rename = "search_max", alias = "search_max_results")]` + `user_settings_accepts_the_frontend_payload_shape` test that deserializes the **exact frontend JSON** (Rust round-trip tests built the struct in Rust and Stage 13's Playwright run used the browser mock — both share the JS/Rust shape internally and can't see a cross-boundary key mismatch; pin the wire shape with real payload JSON).
   - **Tour froze mid-step when Next was pressed while Jerry was speaking:** `stopVoice()` retires the native session, so the backend's later `finished` event is ignored by the `session.active` guard and `speakNative`'s promise never settles — the tour `await`s each line (`await spoken`), so one click during speech hung the loop forever (Skip/Escape dead too). Fix: `stopVoice` calls `session.settle(true)` (the resolve handle stored on the session); `true` = "handled natively" so the Web Audio fallback doesn't re-synthesise the stopped line.
   - **TTS latency verified with real speaker capture** (`parec` on the sink monitor): first tour line starts **+0.27–0.43 s** after clicking Replay (the `warm_voice` preload runs during `ensureVoiceAssets`, so the model is in memory before line 1), subsequent lines **+0.19 s**. Speech runs ~5 s per line with clear gaps.
   - **`cargo test` 111 pass** (new wire-shape test). Verified natively: unlock with passcode → tour advances through all 8 steps *including Next pressed during speech* → `config.json` gains `welcome_tour_completed: true` → Settings toggle (web search off → on) writes `config.json` both ways → real chat send streams a reply from `lfm3vl.gguf` with **no reload**, conversation persists encrypted (`.jr` shows no plaintext) after restart.
   - **Manual verification steps:** (1) type a message, press Enter → the reply streams and the lock screen never reappears; (2) Settings → flip any toggle → quit and relaunch → the value survived (this is the `save_settings` path, not localStorage); (3) Replay welcome tour → press Next *while a line is still speaking* → the tour advances instead of freezing; (4) first tour line is audible within ~half a second of the click.

## Stage 17 — JerryV2 default, formal tour script, search opens the browser (manual native check)

23. **Stage 17 (complete):** three user-facing changes, one session:
    - **Default voice is JerryV2.** `default_voice_default()` (store.rs), the sanitize fallback, the `default_settings()` test helper, `SETTINGS_DEFAULTS.voice_default` and the initial app state all say `"jerryv2"`; the settings UI's radio buttons and hint in `index.html` match. A saved config keeps whatever the user picked (builtin included) — this only seeds fresh/unset configs. Synthesis is unchanged and still falls back to builtin when `JerryV2.safetensors` is missing (`voice_name_for`), so the new default can never produce silence.
    - **Formal welcome tour script replaced** (user-approved wording; obvious typos fixed: "your password", "everyday", "Up here"; sign-off says "Jerry AI 0.1" to match the release). The 8 lines map 1:1 onto the existing `SPOTLIGHT_TARGETS` shape (greeting → tour promise → sidebar → chat → stats → topbar → settings → sign-off), so no spotlight/logic changes. Formal still speaks with the JerryV2 voice; warm/concise are untouched.
    - **Web results are browser-only** *(superseded by Stage 18 — result rows now send to Jerry with the fetched page text; only URL links still open the browser)*. `injectSearchCitations`/`buildSearchCitationMessage` removed — search results (and webpage text) are never appended to the conversation as a system message anymore. Sending a message now just closes the panel and clears the search state. Clicking a result calls `open_external_link` → OS default browser (the user's Chromium). The browser-preview mock gained an `open_external_link` case (`window.open`) so preview clicks work instead of throwing.
    - Verified: `cargo test` (store defaults/sanitize assertions updated to jerryv2), `cargo fmt`/`clippy` clean, `node --check` on app.js + welcome.js.
    - Manual checks: (1) fresh profile → Settings → Voice → "Default voice" shows JerryV2 selected; (2) replay the welcome tour on Formal → the eight new lines, spotlight still lands sidebar → chat → stats → topbar → gear, sign-off "Welcome to Jerry AI 0.1, you're cleared to proceed."; (3) search → click a result → opens in the system browser; send a message → no system citation message appears in the conversation and the panel closes.

## Stage 18 — Search results go to Jerry with the full page text (manual native check)

27. **Stage 18 (complete):** clicking a search result now sends it to Jerry immediately — the typed query and the result leave as one message, the page's **full text** is fetched and handed to the model as context, the panel closes, and the reply streams. Only the small URL text under a result (and the reference card's "Open page" button) still opens the OS default browser. Supersedes Stage 17's "browser-only" bullet above.
    - **Rust — `fetch_page_text` command** (`search.rs`, registered in `lib.rs`): reqwest + scraper. Guards: http/https only, `text/html`/`application/xhtml` content-type gate (files/downloads refused in plain language), 4 MB body cap checked against both `Content-Length` and actual streamed chunks, 40k-char text cap (~10k tokens — room left in a 20k context) with a truncation marker the model can see. Extraction prefers `main`/`article`/`[role=main]`, else `body`; walks the tree dropping `script/style/noscript/template/svg/canvas/iframe/nav/head`, block tags become paragraphs, whitespace normalized. Errors are plain language ("Couldn't reach that page: it took too long to answer").
    - **Frontend — `sendSearchPickToJerry(result)`** (`app.js`): gates on `RECEIVING` like the composer (busy reply → toast, no silent no-op), appends the user message (`query` read from `app.searchQuery`, set when the search ran — there is no `#searchInput`), fetches the page, appends the text as a **system** message, then `streamReply()`/`simulateReply()`. Fetch failure appends a failure note instead ("Page Jerry could not open … do not guess at its contents") so the reply always streams and honestly says the page couldn't be opened. `searchPickBusy` makes `handleSend` refuse while a pick's page is loading (one conversation, one reply). A "Opening that page for Jerry…" toast appears if the fetch passes 1.5 s (cleared the moment the fetch settles, not after the reply).
    - **System messages render as a compact `.ref-card`** (label + `Title:` + "Open page" button), never the full page text — the text rides to the model only. The old `.system-bubble` CSS was replaced. Result rows show `cursor: pointer` + focus ring; aria-label says "Send result N to Jerry".
    - **Mock:** browser preview has a `fetch_page_text` case returning a canned page, so the whole flow runs without a backend.
    - **Tests:** 7 unit tests in `search.rs` (title/prose extraction incl. entity decoding, script/nav/style drop without `main`, `main` preference over header/footer, 40k truncation + marker, non-http/invalid-URL refusal, local one-shot-server fetch, `application/pdf` refusal) + opt-in `live_page_fetch_reads_a_real_page` (real doc.rust-lang.org page — verified: title + 947 chars). Totals: **127 pass + 9 ignored**, `cargo fmt`/`clippy -D warnings` clean, `node --check` clean.
    - **Automated UI verification:** headless-Chromium CDP driver (`/tmp/opencode/jerry-search-test/drive.js`) runs create passcode → wizard → finish → tour skip → open conversation → search → click URL (browser opens, panel stays, no message) → click row (panel closes, user message carries query+result, ref-card label/title/Open page correct, full text NOT rendered, card button opens browser, reply streams, zero console errors) — **14/14, twice**.
    - **Manual native checks:** (1) search → click a result row → your message + a "Page Jerry read" card appear and the reply streams from the real page content; (2) the URL line under a result still opens your browser; (3) a paywalled/404 page → the reply says Jerry couldn't read the page instead of guessing; (4) very long page → the model's context notes where reading stopped.

## Stage 19 — Voice Agent Mode (manual native check)

28. **Stage 19 (complete):** Voice Agent mode — a second, voice-first way to talk to Jerry, built to `docs/architecture/voice-agent-plan.md` (the design authority; §12 holds the spike-verified API contract). **The topbar gains a top-center Chat | Voice Agent segmented control** (`#modeSwitch`, persisted in localStorage as `jerry.mode`, restored on launch — the agent auto-starts when the saved mode comes back). Selecting Voice Agent hides the chat column, search panel, and composer and shows `#voiceStage`: a status orb (phase-colored, RMS-reactive, wake-flash), phase line, live partial transcript, streaming reply, Talk/Stop controls, and one-time setup cards. The ambient canvas re-attaches behind the stage (`initAmbient` picks the host from `app.mode`).

    - **Pipeline (fully local):** mic (cpal 16 kHz mono f32, `voice/capture.rs`, tokio bounded queue, `try_send` from the audio thread — never blocks; native-16k preferred with box-average/linear resample fallback; mic-gate flag drops audio in Thinking/Speaking) → wake word (`voice/wake.rs`, livekit-wakeword v2 `.onnx` — **the user's own trained `hey_jerry.onnx` (Apache-2.0, owned by the user) bundled into the binary via `include_bytes!` and materialised into `voice/wake/` on demand; no download, no picker**; 80 ms frames, max score over all model keys) → TinyASR streaming STT (`voice/stt.rs` — **dedicated `jerry-stt` worker thread**: `Session<'m>` borrows `Models`, so models + sessions live as two locals of one thread, not one struct; English pack + Silero VAD auto-download (~35 MB) into `data_dir/voice/stt/`, gunzipped in memory; `low_cpu` sessions with a monotonic clock; live `Commit`/`Eou`/`Partial` events) → final transcript → the selected chat model (`voice/agent.rs` `RealTurn`: the same `engine_port_for` + `stream_chat` path chat uses, with a loopback channel for token deltas, a voice system prompt injected at request time (never persisted), 40-message history cap, dashboard telemetry) → Phonon 31M TTS (`NativeTts`: the existing rodio worker, sentence chunks queued one at a time — each cut-off-free because the next is sent only after the previous `finished` event; per-sentence completion tracking; RMS forwarded for the orb).
    - **State machine (`voice/state.rs` + `AgentCore`):** Standby → Listening → Thinking → Speaking, every move through the pure `transition()` table; the turn-end gate **follows the recognizer's events, never audio levels** (see gotcha #6): a committed sentence + the model's end-of-turn head (EOU p ≥ 0.5) + 0.6 s of event silence finalizes; commit alone settles after 1.2 s of event silence; word-bearing partials with no commit flush after 2 s; 12 s with no activity at all (configurable, `voice_inactivity_secs`) returns to Standby; a Speaking stall guard (max(inactivity, 30 s)) cuts a wedged playback worker. Half-duplex v1: the mic is gated in Thinking/Speaking — no barge-in. Follow-up: a finished reply goes straight back to Listening, no wake word needed.
    - **SEARCH: protocol (plan §6 option B):** the voice system prompt tells the model to start with `SEARCH: <query>` when it needs external information; the core holds the reply until the stream ends (or diverges — "Searching for cats…" is prose, the colon is the boundary), then `RealTurn::search_turn` runs `search_web` + `fetch_page_text` (Stage 18 behavior — real page text, never citations) and re-prompts; **one search per turn** — a second marker is spoken literally. The `Searching` event maps to the machine's SEARCHING state (jade ambient). The option-A native-tool-calling probe remains future work.
    - **Live generation view (2027-01-01):** the stage shows the model generating, token by token, in a collapsible panel (`#voiceGeneration`) — reasoning in a muted italic block set apart by a rule, the answer below it, streaming exactly like the transcript streams what Jerry heard. A user fold is respected for the session; the panel clears at every new turn. **Reasoning extraction is now real:** llama-server b13706 with LFM3-VL sends the model's thinking as `delta.reasoning_content` (verified by probing the real engine + model — the server log confirms "chat template supports preserving reasoning, enabled by default"), and `SseParser` now yields `StreamDelta { text, reasoning }` for both fields. `stream_chat_with_reasoning` forwards reasoning to a sink that never touches the reply text — speech, persistence, and the SEARCH protocol only ever see the answer. **Note:** the chat view's collapsible "Thinking" block (`message.reasoning` in app.js) has existed since Stage 12 but was never fed — nothing set the field. The extraction now exists; wiring chat to persist/show reasoning (a `reasoning` field on `Message` + the chat render path) is a small, self-contained follow-up.
    - **Commands (`lib.rs`):** `start_voice_agent(model, channel)` / `stop_voice_agent` / `voice_agent_interrupt` (Escape barge-in) / `voice_agent_talk` (the Talk button doubles as Start when off) / `get_voice_agent_status` / `reset_voice_conversation` (delete the standing voice session, create a fresh one; the stage's two-click "New voice chat" button — turns also re-resolve the session per turn, so deleting it from the sidebar mid-session just starts the next turn fresh instead of failing) / `ensure_stt_assets(channel)` + `cancel_stt_download` / `set_voice_agent_config`. (`pick_wake_word_model` existed briefly while the wake model was user-picked; the model is bundled now and the command is gone.) The runner clears its `AppState.voice_agent` slot on exit **only if the slot still holds its own session id** (mic death / STT failure end the runner without the frontend asking; a stop→restart race can't clear the new handle).
    - **Frontend contract:** `web/voice.js` (`window.JerryVoice`) renders the stage and never invokes — `app.js` stays the only `invoke` caller and passes handlers in (same contract as spectrum/ambient/welcome). `VALID_TRANSITIONS` + the ambient module's `ValidTransitions` table both gained the voice loop's edges (follow-up speaking→receiving, standby returns to idle, thinking→speaking, searching→speaking) — the two tables had diverged once already (idle→speaking, allowed in app.js since Stage 12, refused by ambient). Mock backend: a scripted agent lap (wake → partials → final → thinking → searching → speaking with RMS ticks → follow-up listening) so the whole stage previews without hardware.
    - **Verified:** `cargo test` **219 pass** + 13 ignored (full-loop lap, event-driven gate incl. stale-head retraction + noisy-room immunity, splitter run-on cap, SEARCH protocol incl. one-per-turn + colon boundary + explicit-request trigger, wire format incl. `generation`, single-flight speech queue + failed-sentence tolerance, Esc interrupt transitions (Thinking/Speaking→Listening, Listening→Standby), mic capture resampler/downmix/frame carry + live mic probe, wake frame carry + threshold + bundled-model materialise/load, STT conversion + gunzip CRC, config migration, SseParser reasoning/answer split verified against the real b13706 wire shape); `cargo fmt`/`clippy -D warnings` clean; `node --check` clean. **Live:** `live_stt` transcribes the fixture wav through the real worker ("Hey LiveKit!", 0.75 s incl. model load); `live_wakeword` wakes at 0.777 on positive and stays silent on negative; `live_agent_pipeline` runs the full runner on fake ports (real STT, scripted turn, recording sink) — all verified. **Browser preview:** headless-Chromium CDP driver (`/tmp/opencode/voice-agent-test/drive.js`) — fresh install → passcode → wizard → tour skip → voice mode → full scripted lap (all five phases via MutationObserver, transcript, generation panel with reasoning separated + collapse/expand, RMS, follow-up listening) → mic badge on/off → stop/start → back to chat → reload restores voice mode + auto-start + ambient behind stage — **43/43, zero console errors/exceptions**.
    - **Gotchas found the hard way (all fixed, remembered here):** (1) the ambient `initAudio` awaits `AudioContext.resume()`, which hangs forever with no user gesture (headless runs) — `setMode` therefore never awaits `initAmbient`; presentation must not gate the agent. (2) Deltas and TurnDone arrive while sentences are already playing — the core accepts them in Speaking, not just Thinking (a stream that ends mid-playback is the normal case). (3) The optional wake-word card must never hide the Talk button — only the blocking STT/voice cards do. (4) A test that feeds STT audio one-chunk-per-message deadlocks: trailing chunks produce no messages, so the Flush never sends — feed all audio up front, like the mic does. (5) `DownloadError::Canceled` carries no text — `ensure_stt_assets` maps it to "Download cancelled." via the cancel flag instead of surfacing an empty message. (6) **The turn-end gate must never re-derive "is the user speaking?" from audio levels.** The first live "nothing happens when I finish talking" bug was an energy model: a fixed 0.012 RMS speech floor read the user's room ambient (~0.05) as continuous speech, so the quiet clock never advanced and committed sentences never finalized — *while TinyASR heard the user perfectly* (the log showed the commits and end-of-turn heads arriving on schedule). An adaptive noise floor was tried and abandoned: it cannot bootstrap in exactly the rooms it exists for (ambient above the initial threshold means the floor never learns). The gate is now **event-driven**: TinyASR's commits, end-of-turn heads, and word-bearing partials are the ground truth; wall-clock time between events is the backstop (0.6 s EOU settle / 1.2 s commit settle / 2.0 s flush / 12 s inactivity). Empty partials (noise re-decodes) deliberately do not count as activity, so a noisy room can never hold the inactivity clock open. Audio levels remain in the logs as pure diagnostics (`agent: audio N chunks … mean rms …`) — that log line is what cracked the bug. (7) **Speech is single-flight, and one bad sentence must never kill a turn.** The native TTS worker treats a second `Speak` arriving mid-line as "say this now" (correct for the chat UI's speaker buttons) — so a reply whose sentences were handed over LLM-fast got every sentence but the last cut to a fragment (`tts: ... Stopped` in a row in the live log), and a punctuation-only sentence then failed synthesis ("nothing to synthesize") and, via the old failure path, killed the turn *and* latched the cancel flag forever (never reset — later turns streamed against a permanently-set flag), while a deferred sentence in the worker still played after the stop, sounding like Jerry reverting to the previous answer. Fixes: the runner holds sentences in a single-flight `SpeechQueue` (next launches only on the previous sentence's done; stop drops pending with synthesized outcomes; teardown stops the worker); the core never queues wordless sentences (alphanumeric check) and `NativeTts` belt-and-braces refuses empty text; a failed sentence now reports and is skipped, the turn completes; `spawn_turn` resets the cancel flag; generation events are emitted only while a turn is live. The worker's cut-over semantics stay for the UI path — the agent simply never gives it two lines at once. (8) **Escape interrupts, and brevity/search are enforced in depth.** `voice_agent_interrupt` (frontend Esc, slotted into the existing unwind chain after menus/dialogs): Speaking/Thinking → cut speech + cancel turn → Listening behind the speaker-tail shield; Listening → Standby; Standby → agent off. **"Hey Jerry" also barges in** (plan §16): capture delivers audio in every state and the runner routes it — STT only in Listening, wake detector in Standby/Thinking/Speaking — so saying the wake word mid-speech/mid-thought fires the same interrupt and the user's next words become the next prompt. (9) **`chat_request` must preserve a leading system message.** Its history trim was `skip_while(role != "user")`, which silently dropped a leading system prompt before it ever reached the model — the voice brevity/search instructions never arrived (a direct cause of the long-list/disclaimer answers; the prompt-strengthening alone could never have worked). It now stops skipping at system too; the welcome-intro drop behavior is unchanged (regression tests both ways). **Tools are real now (plan §16):** `RealTurn` runs a tool loop (≤4 rounds) — native JSON `tool_calls` when the model supports them (LFM3-VL verified live against b13706; parser reassembles fragments by index) with the `!!!name(args)!!!` marker fallback (`ToolCallGate` holds a call-shaped reply back from speech, prefix-aware) and legacy `SEARCH:` parsed into the same call. `search(query, max_results)` returns an indexed list stored in per-turn `ToolState`; the model picks numbers and `read([indices])` fetches those pages and condenses them in a *separate ephemeral conversation* (keep every detail, lose only bulk; never persisted, discarded after) whose notes return as the tool result. Only the final answer persists. Adding a tool = one registry row (`TOOL_REGISTRY` drives the native `tools` payload — descriptions under 15 words and flat primitive parameters, test-enforced for the 1.9B) + one `ToolCall` variant + parser arms + one `execute_tool` arm; search results return as compact one-line `[i] title | snippet | url` rows. The engine now launches with `--jinja` (verified live on b13706 + LFM3-VL: native tool_calls and separate `reasoning_content` both survive; without it the server's older built-in template conversion handles calls). The generation panel scrolls (340px cap) and follow-scrolls while streaming — long answers to complex prompts are expected and readable at the reader's pace. **Never teach both syntaxes at once, and mock tool output is worse than none.** Live bug: with the marker syntax in the prompt *and* native `tools` sent, LFM3-VL simulated `[Tool result] <result>1. "…"</result>` blocks as answer text (invented titles, no URLs) and Jerry read ~2800 chars of them aloud. Three guards now: (a) the system prompt splits by model class — native models get function-calling words with **no** `!!!` syntax (the probe configuration that produced clean native calls), marker models get the syntax; (b) `ToolCallGate` also holds `[Tool result]`/`<result>` prefixes, so simulated output never reaches speech; (c) at stream end `looks_like_fake_tool_output` discards a held fake reply and retries once with a corrective message (never persisted; if it already reached speech, the turn fails plainly instead of speaking/persisting garbage). (10) **Reasoning tokens count against `max_tokens`.** The original 240-token voice cap starved post-tool rounds: search and read executed fine, then the final stream spent its whole budget on `reasoning_content` and answered with 0 chars (`ttft None`, "didn't send a reply", straight to Standby after a long search — the log's `turn: streamed 0 chars` line is the tell). The cap is now 768 (brevity is the prompt's job; the cap is only a backstop), plus a one-time empty-reply retry at 2048 before a turn is allowed to die. Live failure behind the search work: asked to "search the web", LFM3-VL disclaimed internet access and answered from memory in a long markdown list — the prompt alone ("keep replies short") did not stop it. Three layers now: (a) the voice system prompt states search IS available via `SEARCH:` (disclaimers forbidden), caps replies at ~3 short sentences/~50 words with 2–3 points max even for "techniques" asks, and bans markdown structures outright; (b) an explicit-request trigger in `RealTurn::turn` ("search the web", "look it up", "google …") goes straight to the lookup — the model's discretion is out of the loop; (c) `max_tokens: 240` on every voice request caps length at the engine. The lookup itself (`lookup_context`) now synthesizes AI-overview style from the top 3 results + the top page's text with a ≤3-sentence synthesis instruction. (The `gemini-search` MCP wraps Google AI Mode behind a token — tested 2027-01-01, `no_token` here — which end users can't have and Jerry's no-cloud rule bars regardless.)
    - **Known pre-existing wart (not touched):** `cancel_voice_download` flips `state.download_cancel` while `download_voice_assets` uses a local flag — the Phonon download's Cancel button never actually cancels. The STT download uses its own static flag and works. Fix when next in that code.
    - **Post-implementation review (2027-01-01, plan §13):** four audits against the real crate APIs + hardware behavior. Framing verified safe (livekit-wakeword's `predict` takes any i16 length and frames internally; TinyASR's `push` takes any 16 kHz f32 length) and hardened with compile-time `const assert`s tying `capture::FRAME_SAMPLES`/`SAMPLE_RATE` to both crates. Three real fixes: (1) `start_capture` opens in two plans — native 16 kHz first, device default + resampler on any build/play failure (advertised ranges can fail to activate on Windows laptops/beamforming arrays); (2) the follow-up Listening episode drops its first 5 chunks (400 ms speaker-tail shield — `player.empty()` fires while the device buffer/reverb still hold Jerry's own voice; the wake/talk entry has no shield); (3) a closed STT channel is now fatal-and-reported instead of wedging the core in Listening forever (a closed audio channel reports mic death).
    - **Integration test (found bug #4):** `live_agent_pipeline_runs_a_full_turn` drives the REAL runner on fake ports — fake mic (the fixture wav, chunked like capture.rs), the real STT worker on the real model, a scripted turn engine, a recording TTS sink — asserting the whole event sequence (Talk → Listening → real transcript "Hey LiveKit!" → Thinking → two sentences → Speaking → follow-up Listening → clean teardown). Designing it exposed a fourth real bug: a **short reply whose playback finished before the LLM stream ended** wedged the agent in Speaking (the `ReplyFinished` edge lived only in `on_tts_done`, and no further TtsDone would ever come) — `complete_turn` now runs the follow-up transition itself when everything is already played. `run()` also takes an `on_exit` closure instead of an `AppHandle`, which is what made the runner testable. Tests: **193 pass** + 12 ignored.
    - **Manual native checks:** (1) switch to Voice Agent → the stage appears, chat hides, the **microphone badge reads "Microphone on"** and the phase says *Say "Hey Jerry" — or press Talk* (the wake model is bundled — there is no picker); (2) first run on a fresh profile → the ~35 MB speech-recognition card downloads with progress + Cancel, then the agent starts; (3) Talk → speak → partial transcript streams live, final transcript lands, Jerry thinks and **speaks the reply aloud** through the existing voice; (4) saying "Hey Jerry" wakes the agent (flash + Listening) without pressing anything; (5) follow-up: after a reply finishes, speak again — no wake word needed; 12 s of silence returns to Standby; (6) ask something needing the web ("what's the weather…") → the stage shows "Searching the web…" and Jerry answers from the fetched page; (7) switch back to Chat mid-reply → the agent stops, the badge reads "Microphone off", the chat is intact; (8) relaunch → the voice stage comes back by itself; (9) unplug the mic mid-session → a plain-language error, no hang; (10) during any turn the **Generation panel** streams the model's output token by token — LFM3-VL's thinking appears in the muted "Reasoning" block, the answer below it; the panel folds/unfolds via its header, and a fold is respected until you unfold it again; (11) **Escape barges in**: press Esc mid-speech → Jerry cuts off instantly and the stage goes straight to Listening (behind the 400 ms tail shield); Esc while Listening → Standby (badge still on, wake word armed); Esc in Standby → agent off (badge off); (12) **"Search the web for …" actually searches**: the stage shows *Searching the web…*, and the spoken answer is a short synthesis of the fetched sources — never "I don't have internet access", and short (a techniques question gets 2–3 points spoken, not a list); (13) **tools beyond search**: ask something needing the web without saying "search" (e.g. "what's the weather in Berlin today?") — LFM3-VL should call the search tool natively (stage shows *Searching…*), pick results to read, and answer from condensed notes; the Generation panel shows the whole flow (and scrolls if long); (14) **"Hey Jerry" barges in**: while Jerry is mid-sentence, say "Hey Jerry" — he cuts off instantly, the stage goes to Listening, and your next sentence is the new prompt; (15) **New voice chat**: click "New voice chat" (arms to "Click again to clear this conversation"), click again → the old Voice Session is deleted from the sidebar, a fresh empty one created, the agent restarts listening with no memory of the old chat; deleting the Voice Session from the sidebar mid-session likewise just starts the next turn fresh.
    - **The wake model is bundled (2027-01-01):** the user trained `hey_jerry.onnx` themselves (livekit-wakeword CLI, Google Colab T4, ~7.4 MB; config in `assets/wake/hey_jerry.yaml`: 500 positives, 500 confusables, hard negatives hey terry/gerry/larry/perry, 0.5 FPPH target). **Owned by the user, Apache-2.0** — the CC BY-NC-SA concern that bars bundling *third-party* pre-trained wake models does not apply, so the file ships inside the binary (`include_bytes!` in `voice/wake.rs`, provenance in `assets/wake/README.md`) and is materialised into `voice/wake/hey_jerry.onnx` on demand (`ensure_wake_model`; replaced when an update's embedded bytes change size). No download, no first-run wait, works offline; `Config::wake_word_model` is legacy (kept so old configs parse, never read) and the picker command/UI are gone. Validated with a one-off diagnostic (since removed): v2 streaming format loads; synthesized "Hey Jerry" phrases score **0.56–0.94** with *both* Phonon voices (voices the model never trained on), all four training hard negatives score **≤ 0.18**, controls ~0.002 — the 0.5 threshold sits in a wide, safe gap. Score map key is `hey_jerry` (file stem), which the max-over-keys detector handles regardless of naming. Unit tests cover materialise + load-from-embedded-bytes.
