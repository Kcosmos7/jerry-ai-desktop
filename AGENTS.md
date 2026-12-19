# AGENTS.md — Jerry AI Desktop

**State**: the project is no longer greenfield. A working Tauri v2 app lives in `src-tauri/` (Rust) and `web/` (static frontend). Trust the code and executable config over these notes; when you verify a command works, record it here (and fix stale entries). Only verified commands belong in this file — do not add speculative ones.

## What Jerry is
A local AI chat client for non-computer-savvy users. Runs entirely on-device: no cloud APIs, no accounts, no telemetry. Tauri v2 desktop app (Rust backend); inference runs through local model CLI processes spawned from the Rust side — their stdout is streamed into the UI. Do **not** pivot to LM Studio/Ollama REST APIs unless explicitly asked.

## Hard decisions (do not relitigate without asking)
- Backend strategy: spawn per-model CLIs and stream output. Implemented (Dec 2026): `src-tauri/src/inference.rs` starts `llama-server` on a free loopback port with `--ctx-size 4096`, gates on `/health`, and streams `/v1/chat/completions` SSE through a Tauri `Channel` into the chat bubble (`chat_reply`; `chat_reply_quiet` is the no-channel fallback). Per-model sampling: gemma 0.6/64/0.9/0.05/1.1 (from its model card), lunaris 0.8/0.95/1.1, ministral 0.7/0.9. Prompt format = each GGUF's embedded chat template (leading assistant intro dropped). Verified by `cargo test live_chat -- --ignored` (real engine + model, real streamed reply). Do not relitigate without asking.
- Model catalog is closed and hardcoded to exactly 3 models — there is no "add a model" settings UI:
  - Gemma 12B QAT Q4 (general)
  - Ministral 3 3B (reasoning)
  - Lunaris 8B (uncensored / creative storytelling)
- Users supply their own `.gguf` files; Jerry validates the `GGUF` header and stores only the path. Ministral is required; Gemma and Lunaris can be skipped and added later from the model menu.
- `llama-server` itself is auto-downloaded from official llama.cpp GitHub releases (CPU builds, Metal on macOS) into the app data dir.
- Frontend: plain static `web/` (HTML + CSS + JS, no bundler), loaded via `frontendDist: "../web"` and `withGlobalTauri: true`.
- Encryption: at-rest conversations use the "Triple Weave" cipher (`src-tauri/src/crypto.rs`). The key is derived from the user passcode with PBKDF2 and only ever lives in memory; nothing usable is written to disk.
- UX bar: usable by someone who has never opened a terminal. One-tap chat, plain-language errors, minimal or no settings surface. No developer jargon in the UI. Developer mode is hidden (Ctrl+Shift+Alt+D) and never advertised.

## Layout
- `src-tauri/src/lib.rs` — Tauri commands, app state, window setup.
- `src-tauri/src/store.rs` — config, KDF, encrypted conversation files, GGUF validation.
- `src-tauri/src/crypto.rs` — Triple Weave implementation + tests.
- `src-tauri/src/llama.rs` — engine locate/download/extract + tests.
- `web/index.html`, `web/app.js`, `web/styles.css` — the whole UI. `app.js` includes a browser mock backend so the flow can be previewed without Tauri.
- App data dir (Linux): `~/.local/share/com.jerryai.jerry/` — `config.json`, `conversations/*.jr`, `llama/`.

## Undecided — ask before choosing
- Where model weights live on disk (Jerry points at user files; no managed weights folder yet).
- How `llama-server` should be launched per model (ports, context size, prompt format) — decided Dec 2026 (free loopback port, ctx 4096, GGUF chat templates, per-model sampling); see the backend strategy note above.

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
cargo test           # 28 unit tests pass + 2 ignored live tests: crypto, store (incl. conversation deletion), GGUF validation, llama asset matching, URL safety, inference (args, sampling, SSE parsing, failure messages)
cargo test live_download -- --ignored   # opt-in: really downloads llama-server from GitHub
cargo test live_chat -- --ignored       # opt-in: engine + ~470 MB test model into /tmp/opencode, real streamed reply
```

Preview the UI in a browser (uses the built-in mock backend, no Tauri needed):

```sh
python3 -m http.server 8123 -d web   # then open http://localhost:8123
```

Verified manually: native app boots and its WebView calls the Rust backend; browser flow covers create passcode → 3-step model wizard → finish → encrypted message send → model menu. The native file picker itself must be exercised by hand (it is a native dialog, not scriptable).

## Manual UI checks (run after UI changes)
1. Fresh app data: passcode screen appears; short/mismatched passcodes show plain-language errors.
2. Create passcode → wizard step 1 requires a model file (Continue disabled until picked; "Skip for now" absent).
3. Steps 2 and 3 can be skipped; step 2 (Gemma) also shows an optional second download link ("Want faster replies?…") for the MTP speed-up file — it must NOT appear on steps 1 or 3. Finishing lands on the home screen with a "Welcome to Jerry" conversation.
4. The Welcome conversation shows the intro message; sending a message updates the sidebar title.
5. Model menu opens above the chip, marks unconfigured models "Not set up yet — click to add it", and picking a file upgrades that entry.
6. Relaunch: unlock screen appears; wrong passcode is rejected; correct passcode restores conversations.
7. `~/.local/share/com.jerryai.jerry/conversations/*.jr` contains no readable message text (encrypted at rest).
8. Delete flow: create a chat, send a message, hover the row and click its delete icon → an inline "Delete this chat?" strip appears in the sidebar (no native dialog); Cancel dismisses it; Delete removes the chat with a toast. Deleting the currently open chat shows the empty state, and deleting every chat does not recreate "Welcome to Jerry".
9. Chat flow (needs a real .gguf picked in the wizard): send a message → a typing bubble appears, tokens stream in live, the reply persists after relaunch. First send downloads the engine (~22 MB) and may take a moment — plain-language status shows. Switching the model chip and sending again restarts the engine. With no model file picked, sending shows "That model isn't set up yet…".
