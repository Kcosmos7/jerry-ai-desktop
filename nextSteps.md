# Next Steps — handoff for the next model

You are picking up **Jerry AI Desktop**, a Tauri v2 app that already builds, boots, and
passes its tests. Read `AGENTS.md` first for verified commands and hard decisions.

There are **three small tasks** below. Do them **in order, one at a time**: finish and verify
one before starting the next. Do not refactor unrelated code.

> **Status — updated Dec 14, 2026**
> - ✅ **Task 1 done & verified.** `tauri-plugin-opener` added; `open_external_link` Rust command with
>   URL-safety unit tests (`https://`/`http://` accepted; empty, `javascript:`, `file:` rejected);
>   frontend uses it under Tauri and keeps `window.open` for the browser mock.
>   `cargo test --lib`: **17 passed, 0 failed, 1 ignored**. All three `MODEL_DOWNLOAD_LINKS` are now
>   set to direct `.gguf` downloads (ministral Q5_K_M ~2.3 GiB, gemma4-12B QAT Q4_K_M ~6.9 GiB,
>   lunaris-heretic Q5_K_S ~5.2 GiB — each verified live via HF CDN redirect). Native "opens default
>   browser" check awaits a display. The Gemma wizard step also has an optional second download button
>   for the 242 MB MTP draft head (`mtp-gemma-4-12B-it.gguf`, verified live, hidden on steps 1/3);
>   inference wiring should consider `-md` + `--spec-type draft-mtp` (~60% faster per repo README,
>   which also recommends sampling temp 0.6 / top_k 64 / top_p 0.9 / min_p 0.05 / repeat_penalty 1.1).
> - ✅ **Inference v1 landed (Dec 19, 2026) — done directly, outside this task list.** New
>   `src-tauri/src/inference.rs`: spawns `llama-server` on a free loopback port (ctx 4096), gates on
>   `/health`, streams `/v1/chat/completions` SSE through a Tauri `Channel` (`chat_reply` command;
>   `chat_reply_quiet` fallback). Frontend streams tokens into a typing bubble; browser mock types a
>   preview reply. **28 unit tests pass**; `cargo test live_chat -- --ignored` runs real inference
>   end-to-end (verified: streamed a reply from a Qwen 0.5B test model). All three model download
>   links + the Gemma MTP extra button are in. The old "engine launch chunk" idea is therefore
>   obsolete — future rounds should build on this (rename, polish, native try-out feedback).
> - ✅ **Task 2 done & verified.** ARIA roles/labels on gate, wizard, toast, and error elements;
>   `#pickedFile` status region; wizard title focused on step change with suppressed focus ring.
>   No visual change; `node --check web/app.js` passes; all aria targets exist in `index.html`.
> - ✅ **Task 3 done & verified.** `store::delete_conversation` with path-safe id whitelist + async
>   Tauri command; sidebar delete icon → inline "Delete this chat?" strip (no native dialog);
>   mock-backend support; CSS for hover-reveal + touch fallback. `cargo test --lib`: **19 passed,
>   0 failed, 1 ignored**. Browser smoke test verified: cancel dismisses the strip, Delete removes
>   the chat with a toast, deleting the open chat shows the empty state, and deleting every chat
>   does not recreate "Welcome to Jerry" (checked after reload). `node --check web/app.js` passes;
>   `MODEL_DOWNLOAD_LINKS` untouched.

## Ground rules

- **Inference is out of scope.** Do not spawn `llama-server`, add streaming, or change the
  "model engine" flow. The human owner wires that up.
- Do not change the 3-model catalog, the wizard order, the passcode/encryption code
  (`crypto.rs`, `store.rs` KDF parts), or `MODEL_DOWNLOAD_LINKS` values. Only use placeholder
  URLs for temporary manual testing, then set them back to `""`.
- No new frameworks, bundlers, or npm packages. Frontend stays plain HTML/CSS/JS in `web/`.
- Keep UI text plain-language — no developer jargon, no stack traces in user-facing errors.
- If something in the code contradicts this document, **stop and ask** instead of guessing.
- The repo is not a git repository; do not run git commands that assume history.

## Verified starting point

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cd src-tauri && cargo build && cargo test   # test count grows as tasks land — see Status above
cd .. && node --check web/app.js            # syntax check
python3 -m http.server 8123 -d web          # browser preview with mock backend
```

Native run with a throwaway data dir (safe for manual testing):

```sh
XDG_DATA_HOME=/tmp/opencode/jerry-test ./src-tauri/target/debug/jerry
```

Delete `/tmp/opencode/jerry-test` to get a fresh first-run flow. Rust is 1.100.1, which is new
enough for the opener plugin (needs ≥ 1.94).

---

## Task 1 — Make the "Download it here!" buttons actually open the browser ✅ DONE (verified)

**Size:** smallest of the three (~30 min).

**Problem.** `web/app.js` (the `downloadLink` handler, ~line 247) calls
`window.open(url, "_blank")`. Tauri's webview blocks that, so even when a URL is filled in,
the button silently does nothing in the desktop app.

**Steps**

1. `src-tauri/Cargo.toml`: add to `[dependencies]`
   `tauri-plugin-opener = "2"`.
2. `src-tauri/src/lib.rs`:
   - `use tauri_plugin_opener::OpenerExt;`
   - In `tauri::Builder::default()`, add `.plugin(tauri_plugin_opener::init())` (next to the
     dialog plugin).
   - Add a command and register it in `invoke_handler![...]`:

```rust
fn is_safe_external_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

#[tauri::command]
async fn open_external_link(app: AppHandle, url: String) -> Result<(), String> {
    if !is_safe_external_url(&url) {
        return Err("That link can't be opened.".to_string());
    }
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|_| "Jerry couldn't open that link in your browser.".to_string())
}
```

3. `web/app.js`: rewrite the link handler. Keep the existing empty-URL toast untouched:
   when a URL exists, use `await invoke("open_external_link", { url })` if `hasTauri`,
   otherwise `window.open(url, "_blank")`. On failure, `toast(...)` a plain-language message.
4. Do **not** add capability permissions — the command is called from Rust, not from JS.

**Acceptance**

- `cargo build` passes; new unit test covers the URL helper: `https://…` and `http://…` are
  accepted; `""`, `javascript:alert(1)`, `file:///etc/passwd` are rejected.
- With `ministral` temporarily set to `https://example.com`, the native app's wizard link opens
  the default browser. Set it back to `""` afterwards.
- Browser preview still opens a new tab for a URL (mock path unchanged).

**Stop when:** the test + manual check above pass and nothing else changed.

---

## Task 2 — Small accessibility pass on the gate, wizard, and toasts ✅ DONE (verified)

**Size:** small (~30 min). Purely additive; **no visual redesign** and no new markup structure
beyond attributes.

**What is already fine (do not redo):** reduced-motion support exists, the background is set
`inert` behind overlays, passcode field autofocuses.

**Steps — `web/index.html`**

1. The toast element (`#toast`): add `role="status" aria-live="polite" aria-atomic="true"`.
2. `#gate` and `#wizard`: add `role="dialog" aria-modal="true"`, with
   `aria-labelledby="gateTitle"` / `aria-labelledby="wizardTitle"` respectively, and
   `aria-describedby="gateSub"` / `aria-describedby="wizardSub"`.
3. `#gateError` and `#wizardError`: add `role="alert"`.
4. `#pickedFile`: add `role="status"`. Add `tabindex="-1"` to `#wizardTitle`.

**Steps — `web/app.js` / `web/styles.css`**

5. At the end of `renderWizardStep()`, focus `$("wizardTitle")` so the new step is announced
   when the user moves through the wizard. Add a `.wizard-title:focus { outline: none; }` rule
   so programmatic focus does not draw a ring (keyboard focus on controls is unaffected).
6. Confirm the gate error text is set via `textContent` (it is) so screen readers read it.

**Acceptance**

- `node --check web/app.js` passes; no layout/visual change in the browser preview.
- Playwright snapshot shows `dialog` on the gate/wizard and a `status` region for the toast.
- Tab order in the gate goes passcode → confirm (when visible) → button, and cannot escape to
  the inert app behind the overlay.

**Stop when:** attributes and focus move are in place and the preview looks identical.

---

## Task 3 — Delete a conversation (with confirmation) ✅ DONE (verified)

**Size:** largest (~1–2 h). Touches backend, frontend, mock, and tests.

Right now there is no way to delete a chat — a real gap for a privacy-first app.

**Backend**

1. `src-tauri/src/store.rs`, inside `impl Store`:

```rust
fn valid_conversation_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn delete_conversation(&self, id: &str) -> Result<(), String> {
    if !Self::valid_conversation_id(id) {
        return Err("That conversation couldn't be found.".to_string());
    }
    fs::remove_file(self.conversation_path(id))
        .map_err(|_| "That conversation couldn't be found.".to_string())
}
```

2. `src-tauri/src/lib.rs`: add and register an async command:

```rust
#[tauri::command]
async fn delete_conversation(id: String, state: State<'_, AppState>) -> Result<(), String> {
    state.unlocked_key()?;
    state.store.delete_conversation(&id)
}
```

3. Unit tests in `store.rs`'s `tests` module (follow the existing `temp_store(...)` pattern):
   - create + append a message, delete it, assert `list_conversations` is empty and the `.jr`
     file is gone;
   - deleting an unknown id is an `Err`;
   - ids containing `/`, `..`, or an empty string are rejected.

**Frontend (`web/app.js`)**

4. Add `pendingDelete: null` to the `app` state object.
5. `renderSidebar()`: wrap each row in a `div.conv-item` (keep the existing `button.conv-row`
   unchanged inside it) and add a small icon button `.conv-del` with
   `aria-label="Delete <title>"`. Its `onclick` must `event.stopPropagation()` and set
   `app.pendingDelete = conversation.id; renderSidebar();`.
6. When `app.pendingDelete === conversation.id`, render a `.conv-confirm` strip instead of the
   row's subtitle: text "Delete this chat?", a "Delete" button, and a "Cancel" button.
   - Delete → `deleteConversation(id)`
   - Cancel → `app.pendingDelete = null; renderSidebar();`
7. `async function deleteConversation(id)`: call
   `invoke("delete_conversation", { id })`, drop the id from `app.conversations`, clear
   `pendingDelete`, and if `app.current?.id === id` call `showEmpty()`. Then `renderSidebar()`
   and `toast("Conversation deleted.")`. Errors → plain-language toast, no state change.
8. Mock backend (`Mock.invoke` switch): add a `delete_conversation` case that removes the
   conversation and `persist()`s, throwing if missing — so the browser preview matches.

**CSS (`web/styles.css`)**

9. `.conv-item { position: relative; }`; `.conv-row { padding-right: 32px; }`;
   `.conv-del` absolutely positioned at the right, 22px circle, transparent background, opacity
   0, revealed on `.conv-item:hover` and `.conv-del:focus-visible`; add
   `@media (hover: none) { .conv-del { opacity: 1; } }`.
   `.conv-confirm` is a compact horizontal strip that fits the row height, using existing
   color/spacing variables. Do not restyle unrelated rows.

**Acceptance**

- `cargo build && cargo test` pass (existing 15 + the new delete tests).
- Browser preview: create a chat, send a message, delete → confirm → it disappears from the
  sidebar; deleting the currently open chat shows the empty state; reload keeps it deleted.
- Native check with the throwaway data dir: the `.jr` file disappears from
  `conversations/`. Deleting every chat must **not** recreate "Welcome to Jerry" (that only
  runs during setup).
- No confirmation dialog uses native `confirm()`; no developer jargon in the UI.
- Add one numbered item to the "Manual UI checks" list in `AGENTS.md` describing the delete flow.

**Stop when:** all checks above pass and no unrelated files changed.

---

## Definition of done

Reply with a short report:

1. Files changed, one line each.
2. Commands run and their result (`cargo build`, `cargo test`, `node --check`).
3. What you verified by hand (native link opening, delete flow) — and what you could not
   verify automatically (the native file picker is not scriptable; that is expected).
4. Anything you had to skip or any question you need answered.

Do not claim a check passed unless you actually ran it.
