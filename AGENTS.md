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
- Encryption: at-rest conversations use the "Triple Weave" cipher (`src-tauri/src/crypto.rs`). The key is derived from the user passcode with PBKDF2 and only ever lives in memory; nothing usable is written to disk.
- UX bar: usable by someone who has never opened a terminal. One-tap chat, plain-language errors, one separate "Advanced" settings panel for runtime tuning and no other settings surface. No developer jargon in the UI. Developer mode is hidden (Ctrl+Shift+Alt+D) and never advertised.
- Visual identity: **Soft Spectrum** — the full spec lives in `designsystem.md` (committed; it wins over older visual notes). Warm neutral surfaces, Manrope UI font + IBM Plex Mono for technical values (bundled `.woff2` in `web/fonts/`, zero runtime font requests), periwinkle accent, and one signature animation: the flowing spectrum around the composer and behind the unlock/welcome areas only — never behind messages, never on ordinary buttons. All colors/fonts/spacing/timings are CSS variables in `web/tokens.css`. **Decisions locked Dec 19 2026:** the earlier "grey grain behind the chat area" idea is *dropped* (superseded by the spectrum); the Advanced dashboard shows only *real* telemetry (a small additive Rust layer records per-request TTFT/duration/history — no fabricated graphs); topbar gear → General settings → "Advanced settings" row opens the old Advanced dialog; one commit per stage. The overhaul also absorbs the previously-planned Tasks 8/9: assistant replies become unbubbled paragraphs with copy/regenerate/actions (no avatar), and on-device Markdown rendering arrives with vendored `marked` + `highlight.js` in `web/vendor/` (pinned, escaped model output, no CDN).
- Runtime visibility: a right-hand metrics sidebar shows model name, avg t/s, loaded context, context used, and prompt-processing progress (llama-server `/slots` for state; `/metrics` for rates, which requires passing `--metrics`). Reasoning is shown in the chat as collapsible thinking blocks, not in the sidebar.
- Advanced settings live in a **separate** panel (not the sidebar): target-context slider and KV cache quant override (`--cache-type-k`/`--cache-type-v`; allowed f32/f16/bf16/f8_e4m3/q8_0/q4_0/q4_1/iq4_nl/q5_0/q5_1).
- Dynamic context: on first run the target-context slider initializes to **exactly 15% of free RAM converted to tokens**; when RAM can't carry the target, the effective context backs off on its own. Standing preferences: keep ≥ 20k tokens when possible, 80k when RAM allows. KV cache quant is Auto (f16 → q8_0 → q4_0) unless overridden in Advanced settings.

## Layout
- `src-tauri/src/lib.rs` — Tauri commands, app state, window setup.
- `src-tauri/src/store.rs` — config, KDF, encrypted conversation files, GGUF validation.
- `src-tauri/src/crypto.rs` — Triple Weave implementation + tests.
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
cargo test           # 80 unit tests pass + 2 ignored live tests: crypto, store (incl. conversation deletion, config/model-path round trip incl. advanced settings, model adoption + free space + .part sweep, GGUF architecture reader incl. synthetic-header shapes), GGUF validation, llama asset matching, URL safety, download streaming (progress, cancel, truncation, non-model refusal), inference (args incl. metrics/KV flags, per-model sampling, SSE parsing, engine-refresh detection, failure messages, stats parsers + fetch, context sizing: bytes-per-token vs. measured engine, Auto KV ladder, RAM scenarios incl. plain-language refusal, first-run 15% target), lib (stop-flag reset so one Stop never cancels the next reply), byte formatting
cargo test live_download -- --ignored   # opt-in: really downloads llama-server from GitHub
cargo test live_chat -- --ignored       # opt-in: engine + ~470 MB test model into /tmp/opencode, real streamed reply
```

Preview the UI in a browser (uses the built-in mock backend, no Tauri needed):

```sh
python3 -m http.server 8123 -d web   # then open http://localhost:8123
```

Packaging (the `tauri` CLI comes from npm, not cargo):

```sh
export PATH="$HOME/.cargo/bin:$(npm prefix -g)/bin:$PATH"
npm install -g @tauri-apps/cli        # one-time install (tauri-cli 2.13.1)
cd src-tauri && tauri build -b pacman # release build → target/release/bundle/pacman/{PKGBUILD,.SRCINFO,Jerry_<ver>_x86_64.tar.gz}
```

`tauri build -b pacman` regenerates `PKGBUILD`/`.SRCINFO` from `tauri.conf.json` on every run (pkgname `jerry-ai-desktop-bin`, source URL + homepage included). To prove a generated PKGBUILD actually packages, copy it next to its tarball in a scratch dir and run `makepkg` — verified: produces `jerry-ai-desktop-bin-0.1.0-1-x86_64.pkg.tar.zst` containing `usr/bin/jerry`, the `.desktop` file, hicolor icons and the AGPL LICENSE. All 11 `depends` were checked against the live Arch repos (note: the package is `libsoup3`, **not** `libsoup` — Tauri's doc template gets this wrong).

Verified manually: native app boots and its WebView calls the Rust backend; browser flow covers create passcode → single-step model wizard → finish → encrypted message send → model menu, plus the download popup (size + free space → confirm → progress → configured; cancel; Gemma's second MTP action; "I already have the file"). The native file picker itself must be exercised by hand (it is a native dialog, not scriptable).

## Releasing (AUR)

Package name: `jerry-ai-desktop-bin` (`jerry` and `jerry-git` are taken on the AUR; `jerry-ai*` was free). Bundling is enabled in `tauri.conf.json`; license AGPL-3.0-only with `LICENSE` installed to `/usr/share/licenses/`.

Verified so far: git init + commits; `tauri build -b pacman` (bundle + PKGBUILD + .SRCINFO, 6.10 MiB tarball); `makepkg` builds the package; the packaged binary launches. **Not yet verified (needs a real GitHub repo + AUR account): pushing to GitHub, the tag → draft-release workflow, `gh release upload`, and the AUR push itself.**

Per-release ritual (the upload step is the unverified one):
1. Bump `version` in `src-tauri/tauri.conf.json` **and** `src-tauri/Cargo.toml` (they must match — `tauri-action` reads the conf), commit, tag `vX.Y.Z`, `git push --follow-tags` → CI builds deb/AppImage and opens a **draft** release.
2. `cd src-tauri && tauri build -b pacman` — regenerates PKGBUILD with the new `pkgver` and a `sha512sums` that matches **this** local tarball (CI's tarball would have a different hash, which is why CI does not build the pacman bundle).
3. `gh release upload vX.Y.Z src-tauri/target/release/bundle/pacman/*` then `gh release edit vX.Y.Z --draft=false` — **unverified**: `tauri-action` does not discover pacman artifacts (only deb/rpm/AppImage), and `gh release upload` against drafts has been buggy in the past (cli/cli#5252); confirm on the first release.
4. Copy `PKGBUILD` + `.SRCINFO` from the release (or from step 2) into the AUR clone `ssh://aur@aur.archlinux.org/jerry-ai-desktop-bin.git`, `makepkg --printsrcinfo > .SRCINFO`, commit, push.
5. Users update with their normal AUR helper (`yay -Syu`).

## Manual UI checks (run after UI changes)
1. Fresh app data: passcode screen appears; short/mismatched passcodes show plain-language errors.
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
