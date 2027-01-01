# Voice Agent Mode — Design Plan

**Date:** 2026-12-31
**Status:** Design complete; **Stage 1 spike done and passed** (2026-12-31) — both engines compile and produce real results on bundled audio; see §12 for the recorded facts. No app changes yet; Stage 2 (voice module split) is next.

---

## 1. Overview

Voice Agent mode adds a second, voice-first way to talk to Jerry. The topbar gains a **Chat | Voice Agent** segmented control (top-center, like the Chat/Cowork/Code selector). Selecting **Voice Agent** swaps the main area for a full-screen voice stage: the user speaks, Jerry listens, answers aloud, and stays in the conversation until an inactivity timeout returns it to standby.

**Pipeline (v1, fully local):**

```
mic → wake-word ONNX (livekit-wakeword v2) → TinyASR streaming STT
     → final transcript → LFM3-VL chat model → streamed reply
     → Phonon 31M TTS (existing native playback) → speakers
```

**Goals**

- Talk and hold conversations using the user's chosen model (the existing model chip).
- Wake word ("Hey Jerry") detected locally, always-on in standby; no cloud, no accounts.
- Phase 2 (designed here): converse and search the web when the model needs more information.
- Phase 3 (placeholder only, deferred): autonomous on-screen tasks.

**Non-goals (v1)**

- Barge-in / full-duplex: v1 is half-duplex — the mic is gated (muted) while Jerry speaks.
- Vision input (the `mmproj` projector is still out of scope, as before).
- Multiple STT languages: v1 ships English only (one language per TinyASR session by design).

---

## 2. Components — verified facts

### 2.1 Wake word: `livekit-wakeword` v2 (Apache-2.0)

- **Crate:** `livekit-wakeword 0.2.0` on crates.io (repo: `livekit/rust-sdks`), Apache-2.0. API verified from source: `WakeWordModel::new(&[paths], sample_rate)`, `predict(&mut self, audio_chunk: &[i16]) -> Result<HashMap<String, f32>>`, `predict_clip`, `reset`, `model_names`.
- **v2 streaming models only.** The crate rejects v1 classifier models (`WakeWordError::NotStreamingModel`) — old models must be retrained. The model runs at 16 kHz in 80 ms frames (1280 samples; `SAMPLE_RATE = 16_000`, `FRAME_SAMPLES = 1280`).
- **Pure-Rust inference.** The crate's `build.rs` auto-selects the tract backend (`use_tract` cfg) on every target except aarch64-Windows, via `ort::set_api(ort_tract::api())` — no C++ ONNX Runtime is linked. The standard model is ~7 MB.
- **Model: bundled, user-trained.** *Original design:* Jerry never downloads or bundles a wake-word model (openWakeWord's pre-trained models are CC BY-NC-SA 4.0 — non-commercial), the path lived in the app config, and the user trained `hey_jerry.onnx` with the livekit-wakeword CLI. *Resolved 2027-01-01:* the user trained `hey_jerry.onnx` themselves (Colab T4; Apache-2.0, owned by the user — the restriction that bars bundling **third-party** pre-trained models does not apply to a self-trained one), so the file now ships **inside the binary** (`include_bytes!`, provenance in `assets/wake/README.md`) and is materialised into `voice/wake/` on demand — no download, no first-run wait, works offline. The picker command/UI and `Config::wake_word_model` are legacy (the field stays so old configs parse; it is never read).
- **Wake trigger:** max score over models ≥ threshold (default `0.5`).

### 2.2 Speech-to-text: TinyASR (Apache-2.0)

- **Git dependency on `dkaraush/tinyasr`**, pinned to rev **`388ffb2eb7d3`** (main HEAD, 2026-12-31) — do not use crates.io `tinyasr 0.1.0` (stale, GPL-3.0, old API). The repo is Apache-2.0 since 2026-12-29. Re-verify the `Event`/`Word` shapes (§12) at every rev bump.
- **Zero-dependency pure Rust** (no ONNX Runtime, no C FFI): `tinyasr::Models::load(tinyasr::Files { asr: &[u8], vad: &[u8] })` takes the recognizer (`.tzf`, uncompressed — the host unzips a `.tzf.gz` first) and the Silero VAD ONNX file. `flate2` is already a Jerry dependency for the unzip step. `Session::new(&models, &lang, Default::default())` takes **exactly one language**; `push(&mic)` yields `Event::Commit` / `Event::Replace` / `Event::Partial` (word vectors with `text`, `start`, `end`, `join`); `finish()` flushes. `SAMPLE_RATE = 16_000`.
- **Assets:** language packs `.tzf.gz` (~30–38 MiB) on Hugging Face `TelegramMessenger/TinyASR`, plus the Silero VAD ONNX. v1 downloads the English pack on first use into `data_dir/voice/stt/` and decompresses in memory. Language selection / tinylid detection is a later enhancement.
- **`Event` shape — confirmed by the spike** (rev `388ffb2eb7d3`, §12): `Commit(Vec<Word>)`, `Replace(Vec<Word>)`, `Partial { open: Vec<Word>, tail: Vec<Word> }`, `Eou { at: f32, p: f32 }`; `Word { text: String, start: f32, end: f32, join: bool }`. The English pack carries an end-of-turn head, so `Eou` fires at pauses (observed `at 1.44s, p=0.533`) — that is the end-of-turn signal `agent.rs` waits on.

### 2.3 LLM and TTS — existing, unchanged

- LLM: the selected GGUF via the existing `llama-server` chat pipeline (SSE `/v1/chat/completions`). The voice agent reuses the chat path; the transcript becomes a user message in a voice-session conversation.
- TTS: Phonon 31M via the existing native playback worker (`voice::speak_voice`, rodio output, JerryV2 default voice). The agent speaks sentence chunks so first audio starts before the reply finishes.

### 2.4 Mic capture

- `cpal` is already in the dependency tree via `rodio 0.23` — add it as a direct dependency for input. Continuous 16 kHz mono f32 capture on a dedicated thread (`jerry-mic-in`), feeding a channel/ring buffer consumed by the wake detector and the STT session. No new native dependency.
- **Review amendment (2027-01-01, §13.2):** requesting 16 kHz is the right *first* plan but not a safe *only* plan — advertised ranges can fail to activate on real hardware (Windows laptops, WASAPI shared-mode mix mismatches, beamforming arrays). The implementation opens in two plans: native 16 kHz first; on any build/play failure, the device default + the in-callback resampler. Capture only hard-fails when no plan works or the device delivers a format outside {F32, I16}.

---

## 3. Rust architecture

The existing `src-tauri/src/voice.rs` becomes a **directory module** `src-tauri/src/voice/` (`voice/mod.rs` keeps the current TTS code and command paths `voice::speak_voice` etc. unchanged; the invoke_handler is untouched). New modules:

| Module | Responsibility |
|---|---|
| `voice/mod.rs` | Existing TTS (Phonon 31M) — unchanged. |
| `voice/state.rs` | Pure state machine: `VoiceState::{Standby, Listening, Thinking, Speaking}` + transition rules + inactivity timeout. No I/O — unit-testable. |
| `voice/capture.rs` | cpal 16 kHz mono f32 capture thread → channel of chunks; mic mute gate (drops audio while TTS plays). |
| `voice/wake.rs` | Loads the configured `.onnx` via `livekit-wakeword`, scores 80 ms frames, returns detections. |
| `voice/stt.rs` | TinyASR asset download + `Session` wrapper: partials/final transcripts as `Word` vectors. |
| `voice/agent.rs` | Orchestrator: wake → STT session → transcript → LLM reply → sentence-chunked TTS; timeout handling; event emission. |

### 3.1 State machine (`voice/state.rs`)

```rust
pub enum VoiceState {
    Standby,    // Only the wake detector runs; TinyASR idle, LLM untouched.
    Listening,  // TinyASR streaming session open; partials emitted.
    Thinking,   // Final transcript sent to the LLM; waiting for reply.
    Speaking,   // Mic gated; sentence chunks play through Phonon.
}
```

Transitions (all guarded, illegal ones are no-ops):

```
Standby   --wake(score >= threshold)--> Listening
Standby   --manual talk button-------> Listening
Listening --final transcript---------> Thinking
Listening --inactivity timeout-------> Standby
Thinking  --reply started------------> Speaking
Thinking  --reply empty / error------> Standby
Speaking  --reply finished-----------> Listening  (follow-up, timer reset)
Speaking  --inactivity timeout-------> Standby
Listening --user stops---------------> Standby
```

The inactivity timer is configurable (default **12 s**), reset on every wake, final transcript, and finished reply. `Listening`/`Speaking` are the only states where the timer runs.

**Review amendments (2027-01-01, §13.3–13.4):**

- The table's `Speaking --inactivity timeout--> Standby` row is implemented as a **playback stall guard**: a Speaking-only timer of `max(inactivity, 30 s)`, reset by every sentence's `finished` event; expiry means the playback worker wedged, so it reports a plain-language error before returning to Standby (a literal user-inactivity timeout makes no sense while Jerry is the one making sound). Long replies cannot trip it: the splitter caps sentences at 180 chars (~12–15 s of speech), always under the guard floor.
- `Thinking` has **no timer by design**: the first turn legitimately includes the engine download/start, `stream_chat`'s 600 s cap covers hangs, and Stop always works — the same contract the chat path has.
- A **follow-up** Listening episode (Speaking → Listening, no wake word) opens behind a **speaker-tail shield**: its first 5 chunks (400 ms) are dropped before the gate sees energy and the STT session hears anything, because `player.empty()` fires while the device buffer and the room's reverb still hold Jerry's own voice. The wake/talk entry has no shield (Jerry was silent in Standby, and the mic was already open).

### 3.2 Event wire format

The agent reports through a `Channel<VoiceAgentEvent>` registered by `start_voice_agent` (same pattern as `watch_stats` / `speak_voice`). Events are tagged, snake_case, matching the existing `VoiceEvent` convention:

```json
{"event": "state", "state": "listening"}
{"event": "wake_detected", "score": 0.93}
{"event": "partial_transcript", "text": "what time is it"}
{"event": "final_transcript", "text": "What time is it?"}
{"event": "reply", "text": "It is…"}
{"event": "generation", "text": "Hmm", "reasoning": true}
{"event": "generation", "text": "It is", "reasoning": false}
{"event": "searching", "query": "the time"}
{"event": "rms", "value": 0.42}
{"event": "error", "message": "Couldn't hear you. Try again."}
```

(`generation` streams the model's output token by token — `reasoning: true`
marks the model's thinking, shown muted and separate from the answer; see
§14. `rms` feeds the orb's pulse while Jerry speaks.)

`voice:state` payloads use the four `VoiceState` names; the frontend maps them onto the existing `setAppState` (Standby→`idle`, Listening→`receiving`, Thinking→`thinking`, Speaking→`speaking`).

### 3.3 Tauri commands (registered in `lib.rs` invoke_handler)

| Command | Purpose |
|---|---|
| `start_voice_agent(channel)` | Start the capture + standby loop. |
| `stop_voice_agent()` | Stop capture, close STT session, return to idle. |
| `get_voice_agent_status()` | `{ wake_word_model: Option<String>, wake_word_ready, stt_ready, stt_language }` |
| `set_wake_word_model(path)` | Persist the `.onnx` path in `Config`. |
| `set_voice_agent_config(inactivity_secs, threshold)` | Persist timer/threshold. |

---

## 4. Config additions (`store.rs`)

All fields `#[serde(default)]` so existing configs keep parsing (the established migration pattern):

```rust
/// LEGACY (2027-01-01): the wake model is bundled in the binary
/// (§2.1) — this field is kept so old configs parse and is never read.
#[serde(default)]
pub wake_word_model: Option<String>,
/// Inactivity timer before returning to Standby (seconds; default 12).
#[serde(default = "default_voice_inactivity_secs")]
pub voice_inactivity_secs: u64,
/// Wake-word score threshold (default 0.5).
#[serde(default = "default_voice_threshold")]
pub voice_threshold: f32,
```

The mode selector is frontend-only state (like the theme in localStorage); the backend has no mode concept — the agent simply starts/stops.

---

## 5. Frontend

- **Topbar segmented control** (`#modeSwitch`): two buttons, `Chat` / `Voice Agent`, centered in the topbar (`role="tablist"`, `aria-selected`). Switching to Voice Agent hides `#chatScroller`, `#composer-wrap`, `#searchPanel` and shows the voice stage; switching back restores. The model chip stays visible (Phase 1 uses the selected model).
- **Voice stage** (`#voiceStage`, full-screen, replaces the chat area): status orb + phase text ("Listening…", "Thinking…", "Speaking…", "Say 'Hey Jerry' to talk"), live partial transcript, and the latest reply text. Reuses the welcome tour's spectrum-ring styling; the ambient canvas stays behind it.
- **`web/voice.js`** — new module following the `spectrum.js`/`ambient.js` pattern: renders the stage and subscribes to the agent channel. It must **not** call `invoke` directly; `app.js` stays the only invoke caller and passes handles in.
- **Fallbacks:** if no wake model is configured, the stage says so plainly and offers a manual **Talk** button (push-to-talk) — the feature works before `hey_jerry.onnx` exists. If the mic can't open, the stage shows a plain-language error and a retry.
- **Browser preview:** the existing mock backend gains `start_voice_agent` / `stop_voice_agent` / `get_voice_agent_status` stubs with a canned transcript so the stage can be previewed without hardware.

---

## 6. Phase 2 — search during conversation (design now)

Two candidate mechanisms; the spike decides:

- **A. Native tool calling (preferred, pending probe).** The engine speaks OpenAI-compatible `/v1/chat/completions` SSE, and llama.cpp supports `tools` / `tool_calls`. Probe whether LFM3-VL-2B (and the other three catalog models) emit reliable `tool_calls` for a `search_web` tool. If yes, the agent executes the call (`search_web_cmd` + `fetch_page_text`), then continues the stream with the result.
- **B. `SEARCH:` marker protocol (fallback, model-agnostic).** The system prompt instructs the model to reply `SEARCH: <query>` when it needs external information. The agent detects the marker, runs the existing search + page-fetch path, and re-prompts with the fetched text; the final answer is spoken. Works on every catalog model with no probe.

**Recommendation:** ship Phase 2 on option B; run the option-A probe in the spike stage and switch if LFM3-VL tool calling is reliable. Either way, search results are fetched page text (Stage 18 behavior), never citation lists, and the transcript/reply flow through the same events as Phase 1.

---

## 7. Phase 3 — autonomous on-screen tasks (placeholder only)

Deferred. Sketch: the model emits structured intents (`ACTION: open_url <url>`, `ACTION: type <text>`), a task runner executes them through the existing Tauri opener/dialog plugins, and results stream back as observations. No implementation or UI in this plan; revisit only after Phases 1–2 are stable.

---

## 8. Latency budget (targets)

| Step | Target | Basis |
|---|---|---|
| Wake detection | ≤ 1 s after phrase | 80 ms frames; ~16.5 ms CPU per second of audio (LiveKit benchmark) |
| STT partials | streaming, ~real-time | TinyASR streaming pass |
| STT final | ~0.3 s warm per phrase | TinyASR benchmark |
| LLM first token | existing engine TTFT | unchanged |
| First audio out | < 1 s after reply start | sentence-chunked TTS, existing streaming playback |

---

## 9. Testing strategy

- **Unit tests (CI-safe, offline):** state machine transitions (Standby→Wake→Listening→Thinking→Speaking→timeout→Standby); mic gating during TTS (audio dropped while `Speaking`); transcript assembly from `Word` vectors (partial vs. final); wake threshold decision (pure function over a score stream); inactivity timeout arithmetic.
- **Offline pipeline test:** drive `agent.rs` with a fake audio source (bundled 16 kHz mono wav) — no mic, no speakers. This exercises wake → STT → LLM-stub → TTS-stub end to end. **Done (2027-01-01), one notch stronger than planned:** `live_agent_pipeline_runs_a_full_turn` runs the real runner on fake ports with the *real* STT worker on the *real* model (only the turn engine and TTS sink are stubbed). Designing it exposed bug #4 below.
- **Opt-in ignored tests:** `live_stt` (real TinyASR model, ~30–38 MiB download), `live_wakeword` (real `hey_livekit.onnx` + bundled wav), `live_voice_agent` (full loop, needs mic + speakers). Follow the existing `live_*` convention and `/tmp/opencode` cache pattern.
- **Wire-format tests:** serde shape of `VoiceAgentEvent` (like `voice_events_serialize_to_the_wire_format`).

---

## 10. Staged build order

1. **Spike (no app changes):** ✅ **DONE 2026-12-31** — tinyasr git dep (rev `388ffb2eb7d3`) compiles + transcribed the fixture wav (`Commit: "Hey LiveKit!"`); `livekit-wakeword 0.2.0` compiles + scores the fixture wavs (positive 0.947 ≥ 0.5, negative 0.174 < 0.5); tract (pure-Rust) backend confirmed — no ONNX Runtime linked. Recorded in §12.
2. **Voice module split:** ✅ **DONE** — `voice.rs` → `voice/` directory; `state.rs` state machine + tests (commit `a073c8f`).
3. **Pipeline:** ✅ **DONE** — `capture.rs` + `wake.rs` + `stt.rs` + `agent.rs`; 8 commands + the event channel (same commit). Deviations from this plan, all recorded: the STT session lives on a dedicated worker thread (a `Session<'m>` borrow makes the models+session struct impossible); the agent core is pure (actions in, actions out) with the async runner as thin glue.
4. **Frontend:** ✅ **DONE** — mode selector + voice stage + `voice.js`; app.js wiring; the ambient module's transition table synced with app.js's (they had diverged). Browser driver: 35/35, zero console errors.
5. **Phase 2:** ✅ **DONE on option B** — `SEARCH:` marker, one search per turn, page-text re-prompt (§6). The option-A probe was not run; it remains the upgrade path if the marker proves unreliable on real models.
6. **Tests + docs:** ✅ **DONE** — 190 unit tests pass; `live_stt` + `live_wakeword` verified against real models; manual native checks documented in AGENTS.md Stage 19 (they need a human voice — the one thing no driver can supply).

---

## 11. Risks / open questions

- **Wake model training:** "Hey Jerry" does not exist pre-trained; training needs the livekit-wakeword CLI (GPU + LiveKit Inference TTS). Until then, development uses `hey_livekit.onnx` and/or the Talk button. **Resolved 2027-01-01:** the user trained `hey_jerry.onnx` themselves (Colab T4; Apache-2.0, owned by the user) and it is now **bundled in the binary** (§2.1). Validated same day: v2 format loads, synthesized phrases score 0.56–0.94 (both Phonon voices), training hard negatives ≤ 0.18, threshold 0.5 sits in a wide gap.
- **TinyASR pinning:** the git dependency may churn; pin a rev and re-verify the `Event` shape at each bump. **Pinned: `388ffb2eb7d3`.**
- **STT language:** one language per session; English-only v1. Pack selection / tinylid is future work.
- **LFM3-VL tool calling** is unknown (Phase 2 probe).
- **Mic permissions** on Linux are generally granted by default, but the capture thread must surface a plain-language failure if the device is missing or busy.
- **Speaker tail / echo (added by the 2027-01-01 review):** without echo cancellation, anything the speakers play can come back through the mic. v1's half-duplex gate covers Thinking/Speaking, and the follow-up Listening episode's 400 ms shield (§3.1 amendments) covers the device-buffer/reverb tail at the transition — but a loud room and a fast talker can still beat it. The real fix is acoustic echo cancellation or barge-in; both are future work, and the shield's chunk count is the knob.
- **STT worker death (added by the 2027-01-01 review):** a panicked recognition worker used to leave the agent wedged in Listening (a Flush that never answers). The runner now treats a closed STT channel as fatal — plain-language error, clean stop, the session-identity slot freed for an immediate restart.

---

## 12. Spike findings (Stage 1, 2026-12-31) — the implementation contract

Spike project: `/tmp/opencode/voice-agent-spike` (throwaway; two bins `wake_spike`, `stt_spike`, both **PASS**). Assets cached in its `assets/`. Re-run with `cargo run --bin wake_spike` / `cargo run --bin stt_spike`.

### 12.1 Dependencies that compiled

```toml
tinyasr = { git = "https://github.com/dkaraush/tinyasr", rev = "388ffb2eb7d3" }
livekit-wakeword = "0.2"
hound = "3"      # spike-only wav reader; the app will not need it
flate2 = "1"     # already a Jerry dependency (gunzip)
```

`livekit-wakeword 0.2` pulls `ort 2.0.0-rc.11` + `ort-tract 0.2.0+0.22` + `tract 0.22.7` — all pure Rust. **Tract backend confirmed:** `ldd` on the built binary shows no ONNX Runtime shared library (5 libs total), and the build log compiles `tract-core`/`tract-onnx`/`ort-tract`. First dev build took ~10.5 min on this machine (cold cache) — CI will need that budget once these deps land in `src-tauri`.

### 12.2 tinyasr API — exact shapes (rev `388ffb2eb7d3`)

```rust
pub const SAMPLE_RATE: u32 = 16_000;          // all audio in/out: mono f32 in [-1, 1]
pub const DEFAULT_BEAM: usize = 4;            // 1 = greedy (fastest)

pub struct Files<'a> { pub asr: &'a [u8], pub vad: &'a [u8] }  // .tzf + silero_vad.onnx, UNCOMPRESSED
impl Models {
    pub fn load(f: Files) -> Result<Models, &'static str>;
    pub fn langs(&self) -> Vec<&str>;         // en-es-it-pt pack → ["en", "es", "it", "pt"]
    pub fn set_threads(&mut self, threads: usize);
    pub fn chunk_ms(&self) -> u32;            // streaming chunk size of the recognizer
}
impl Session {
    pub fn new(m: &Models, lang: &str, opt: Options) -> Result<Session, String>; // exactly ONE language
    pub fn push(&mut self, x: &[f32]) -> Vec<Event>;   // any chunk length works (spike used 1600 = 100 ms)
    pub fn finish(&mut self) -> Vec<Event>;
}
pub struct Options {
    pub clock: Option<Box<dyn Fn() -> f64>>,  // monotonic seconds; supply in live sessions
    pub decode_rtf: f32,                      // default 0.1
    pub beam: usize,                          // default 4; full-context re-decodes only
    pub low_cpu: bool,                        // default false — set true for live sessions
}
pub struct Word { pub text: String, pub start: f32, pub end: f32, pub join: bool }
pub enum Event {
    Commit(Vec<Word>),                        // final words; never change
    Replace(Vec<Word>),                       // replaces all committed words (tinypar full-context reformat at finish)
    Partial { open: Vec<Word>, tail: Vec<Word> }, // open = full-context re-decode, tail = streaming pass (newest, least sure)
    Eou { at: f32, p: f32 },                  // end-of-turn head at a pause: time s, P(speaker finished)
}
```

Observed behaviour on the fixture wav (2.18 s of "Hey LiveKit"): models loaded from gunzipped bytes (asr 36,923,569 B, vad 2,204,103 B); event order `Partial{open:"",tail:""}` → `Eou{at:1.44, p:0.533}` → `Commit(["Hey LiveKit!"])`. **The English pack carries an end-of-turn head**, so `Eou` is a real end-of-turn signal — `agent.rs` should end a turn on a high-enough `p` after a pause (without the head, sentences only end after 1.6 s of silence). Language codes are normalized by `one_lang` (case, `uz`-style plain codes, script variants), so `"en"` is safe to pass verbatim.

Implementation notes for `voice/stt.rs`:
- Live sessions: `Options { clock: Some(monotonic), low_cpu: true, .. }` — `low_cpu` spaces re-decodes and shortens the EOU window so STT shares the CPU with the LLM engine; `clock` keeps re-decodes under ~1/3 of real time on slow devices.
- Partial transcript text = `open` + `tail` word texts joined (that is what the frontend shows live); final text = the `Commit` words (a `Replace` at `finish()` may reformat them when tinypar is loaded — we do not load tinypar, so commits are final as they arrive).
- `Word.start`/`Word.end` are seconds from session start — usable for timing/partial-progress UI later.

### 12.3 livekit-wakeword API — exact shapes (0.2.0)

```rust
pub const SAMPLE_RATE: u32 = 16_000;
pub const FRAME_SAMPLES: usize = 1280;        // 80 ms frames
impl WakeWordModel {
    pub fn new(paths: &[PathBuf], sample_rate: u32) -> Result<Self, WakeWordError>; // v2 streaming models only
    pub fn predict(&mut self, frame: &[i16]) -> Result<HashMap<String, f32>>;       // keyed by model name
    pub fn reset(&mut self) -> Result<(), WakeWordError>;                           // between sessions
}
```

Observed on the fixture wavs: `positive.wav` max score **0.947**, `negative.wav` max score **0.174** — the default 0.5 threshold separates them with wide margin. Implementation notes for `voice/wake.rs`:
- The score map is keyed by the model file stem (`"hey_livekit"` for the dev stand-in; it will be `"hey_jerry"` for the user's trained model) — **take the max over all values**, never look up a hardcoded name.
- Feed exactly `FRAME_SAMPLES` i16 samples per `predict` call; keep a sub-frame remainder and carry it to the next call (mic chunks will not be 1280-aligned).
- `reset()` when returning to Standby or starting a new session so a half-built score cannot leak across turns.

### 12.4 Assets (verified downloads, exact files)

| File | Source | Size | Notes |
|---|---|---|---|
| `hey_livekit.onnx` | `livekit/rust-sdks` → `livekit-wakeword/tests/fixtures/` | 7,406,178 B | dev stand-in wake model; user trains `hey_jerry.onnx` later |
| `positive.wav` / `negative.wav` | same fixtures dir | 69,738 / 64,044 B | 16 kHz mono; positive says "Hey LiveKit" |
| `en-es-it-pt.tzf.gz` | HF `TelegramMessenger/TinyASR` → `models/` | 32,201,841 B → 36,923,569 B | English pack (also es/it/pt); gunzip before `Models::load` |
| `silero_vad.onnx.gz` | same | 1,936,861 B → 2,204,103 B | Silero VAD v5/v6 ONNX |

The Stage 3 `voice/stt.rs` downloader targets the two `models/` files into `data_dir/voice/stt/` (existing `download::save_response_to` + `FileCheck::Any`, since neither is a GGUF). The wake `.onnx` is **never** downloaded by Jerry — the user supplies the path (§4.1); `hey_livekit.onnx` stays a dev-only fixture.

---

## 13. Post-implementation review (2027-01-01) — four audits, verdicts, fixes

A critical review of the implemented pipeline against the real crate APIs and real hardware behavior, run before the feature called itself done. Three areas produced real fixes (all in code, all test-covered — 192 unit tests pass); one confirmed the design safe and added hardening.

### 13.1 Data types & framing — SAFE (verified against sources, hardened)

Checked against the crate sources, not memory:

- `livekit-wakeword 0.2.0` (`wakeword.rs`): `predict(&mut self, audio_chunk: &[i16])` accepts **any chunk length** — the crate frames internally at `FRAME_SAMPLES` (1280) and keeps sub-frame samples for the next call ("Samples that do not fill a step are kept for the next call"). It re-normalizes i16 → f32 itself (`÷ 32768.0`), so Jerry's f32→i16 (×32767) round-trips at 0.003% loss — irrelevant to ML scoring. `SAMPLE_RATE`/`FRAME_SAMPLES` are `usize` consts (16000/1280).
- `tinyasr` (rev `388ffb2eb7d3`, `session.rs`): `push(&[f32])` — "Feed 16 kHz audio (any length)"; internal 40 ms (640-sample) frames, so 1280-sample chunks are exactly two internal frames. `SAMPLE_RATE: u32 = 16_000` is public.
- `capture.rs` emits 16 kHz mono f32 in [-1, 1] in exact 1280-sample frames — the intersection of both contracts. The two live tests (real fixture wavs, real models, real worker) are the end-to-end proof.

**Hardening added:** compile-time `const assert`s tie `capture::FRAME_SAMPLES`/`SAMPLE_RATE` to both crates' constants — a dependency bump that changes either fails the build instead of drifting silently. (`wake.rs`'s manual frame carry is belt-and-braces: the crate frames internally anyway.)

### 13.2 16 kHz on real hardware — REAL ISSUE, FIXED

Requesting 16 kHz via `supported_input_configs` + `try_with_sample_rate(16000)` is the right *first* plan (the OS daemon resamples with proper filtering), but an advertised range is a promise, not a guarantee: Windows laptops, shared-mode WASAPI mix mismatches, and beamforming mic arrays report ranges they cannot activate. The original code treated a failed `build_input_stream`/`play` on the preferred config as **fatal** — capture hard-failed on hardware the device-default path would have handled fine.

**Fix:** `start_capture` runs two opening plans — (1) native 16 kHz; on any build/play failure, (2) `default_input_config` + the in-callback resampler (box-average for integer ratios, linear otherwise). The failure is logged and only surfaced if the second plan fails too.

### 13.3 The Speaking → Listening moment — REAL ISSUE, FIXED

`player.empty()` fires when rodio's queue is drained — but the **device output buffer and the room's reverb** still hold Jerry's own voice for a few hundred milliseconds. Opening the mic and the STT session at that instant fed his tail back into recognition: false transcripts, or Jerry answering himself. The wake/talk entry has no such risk (Jerry was silent in Standby, mic already open).

**Fix:** a speaker-tail shield — a follow-up Listening episode drops its first **5 chunks (400 ms)** before the gate sees energy and the STT session hears anything. Counted in chunks, not wall-clock, so it stays deterministic under test. 400 ms + TinyASR's VAD covers the device tail and most reverb; the real fix is echo cancellation / barge-in (§11).

### 13.4 State machine & timers — AUDITED, ONE REAL GAP FIXED

Every edge of the §3.1 table was re-checked against the implementation:

- **Long replies cannot cut Jerry off:** the Speaking stall guard (`max(inactivity, 30 s)`) resets on every sentence's `finished` event; the splitter caps sentences at 180 chars (~12–15 s of speech), so a healthy sentence always beats the guard.
- **The plan's "Speaking --inactivity timeout--> Standby" row** is the stall guard → `Error` → Standby (see §3.1 amendments) — the table and the code now agree in writing.
- **Thinking has no timer by design** — same contract as chat (§3.1 amendments).
- **REAL GAP fixed:** a panicked STT worker closed its channel silently and the core sat in Listening-finalizing forever — no Flush answer, no audio path, no exit but the mode switch. The runner now treats a closed STT channel as fatal (plain-language error, clean stop, session-identity slot freed). A closed audio channel is likewise reported as mic death instead of exiting silently.
- **Verified no stale-signal paths:** `TurnDone` always precedes the `ReplyFinished` that follows it; `TtsDone` fires exactly once per sentence; `outstanding_tts` is saturating and reset per turn; wake/Talk are ignored outside Standby; `ReplyDone` emits once per turn; the finalize path is single-entry (`finalizing` flag).
- **BUG #4, found while building the integration test (§9): a short reply could wedge the agent in Speaking.** If a sentence's playback finished *before* the LLM stream ended, its `TtsDone` arrived while `turn_done` was still false — and once the stream ended with `outstanding_tts == 0`, no further `TtsDone` would ever come, so the `ReplyFinished` edge (which lived only in `on_tts_done`) never fired. Jerry sat gated in Speaking until the 30 s stall guard errored him out. `complete_turn` now runs the follow-up transition itself when the stream ends with everything already played; both paths share `begin_follow_up_listening()`. Unit-tested (`a_short_reply_that_finished_playing_before_the_stream_still_follows_up`).

---

## 14. The live generation view (2027-01-01) — reasoning separated from the answer

A user-facing addition after the first live test: **the stage shows the model
generating, token by token** — the same live cadence as the transcript shows
what Jerry heard — in a collapsible panel (`#voiceGeneration`):

- **Reasoning block** (muted, italic, set apart by a rule): the model's
  thinking, when it emits any. **Answer block**: the reply text, streaming.
- The panel clears at every new turn; the user's fold choice is respected
  for the session (a fold never force-opens on the next generation).
- The old sentence-level `#voiceReply` line was replaced by this panel —
  the answer streams here earlier and finer; the `reply` wire event still
  exists (contract + mock) but the stage no longer renders it separately.

### 14.1 The wire fact that made it possible (probed, not assumed)

LFM3-VL is a reasoning model, and the question was where its thinking goes.
Probed the real engine + model directly (llama-server **b13706**, the exact
binary Jerry downloads): the server sends the thinking as a **separate
`delta.reasoning_content` field** in the SSE stream, with `content: null`
during the reasoning phase, and the server log confirms *"chat template
supports preserving reasoning, it is enabled by default (may use more
tokens, disable via --no-reasoning-preserve)"*. No engine-flag change was
needed.

### 14.2 What changed

- `inference.rs`: `SseParser::push` now yields `StreamDelta { text,
  reasoning }` for both delta fields (reasoning first when a chunk carries
  both; null/empty skipped). `stream_chat` is unchanged for chat (a wrapper
  over `stream_chat_inner` with no reasoning sink); the voice path uses
  `stream_chat_with_reasoning`, whose sink forwards reasoning tokens as
  they arrive.
- `voice/agent.rs`: `Signal::ReasoningDelta` → the runner emits
  `VoiceAgentEvent::Generation { text, reasoning }` per token. **Reasoning
  never enters the core**: the splitter, the SEARCH protocol, speech, and
  persistence only ever see the answer — a model that "thinks" about
  searching cannot trigger a search, and reasoning is never spoken.
- `RealTurn` holds the signal sender (the `TurnEngine` trait and its test
  stubs are unchanged — only the production engine cares about reasoning).
- Frontend: the collapsible panel; the mock lap streams reasoning + answer
  chunks; the driver asserts the split and the fold (43/43).

### 14.3 Follow-up this unlocked (not done)

The chat view's collapsible "Thinking" block (`message.reasoning` in
app.js) has existed since Stage 12 but was **never fed** — nothing set the
field, because the parser discarded `reasoning_content`. The extraction now
exists; wiring chat to persist and show reasoning (a `reasoning` field on
`Message` + the chat render path + the store round trip) is a small,
self-contained task. Voice turns deliberately do not persist reasoning in
v1 — the conversation keeps the question and the spoken answer.
- **BUG #5, from live testing (2027-01-01, same day): the TTS hand-off raced itself.** Three compounding faults, visible in one log excerpt: (a) sentences were handed to the TTS worker LLM-fast, and the worker's designed "say this now" cut-over chopped every sentence but the last to a fragment (`Stopped` in a row); (b) a punctuation-only sentence reached the synthesizer, failed ("nothing to synthesize"), and the failure path killed the whole turn mid-stream — *and* latched the shared cancel flag, which no code path ever reset, poisoning later turns; (c) a deferred sentence still in the worker played *after* that stop, which read as Jerry reverting to the previous answer while generating the next. Fixes: a **single-flight speech queue** in the runner (next sentence launches only on the previous one's done; stop drops pending with synthesized outcomes; teardown stops the worker), a wordless-sentence filter (alphanumeric check in the core, empty-text guard in the sink), failed sentences are now reported and **skipped** rather than fatal, the cancel flag resets at every turn spawn, and generation events emit only while a turn is live. The worker's cut-over semantics stay — they are the chat UI's speaker-button behavior; the agent simply never gives it two lines at once.

---

## 15. Interrupt (Escape) + search reliability + brevity (2027-01-01)

Three live-test findings, fixed together:

- **Escape barge-in.** `voice_agent_interrupt` → `AgentCore::on_interrupt`:
  Thinking/Speaking → cut speech, cancel turn, back to Listening behind
  the speaker-tail shield (new `Trigger::Interrupt` edges in `state.rs`);
  Listening → Standby; Standby → the frontend turns the agent off. The
  frontend slots the interrupt into the existing Escape unwind chain
  (after menus/dialogs, so Esc still closes those first) and asks
  `voice.js` for the current phase via `getPhase()`.
- **The model must actually search.** Live failure: asked to "search the
  web", LFM3-VL disclaimed internet access and answered from memory at
  length. Two layers now: (a) the voice system prompt states plainly
  that web search IS available via `SEARCH:` and forbids disclaimers;
  (b) an **explicit-request trigger** (`explicit_search_query` —
  "search the web", "look it up", "google …", …) makes `RealTurn::turn`
  go straight to the lookup, skipping the model's discretion entirely.
  A `Signal::Searching` keeps the stage's searching phase honest on
  this path too.
- **The lookup synthesizes AI-overview style.** `lookup_context` gathers
  the top 3 results (titles + snippets) plus the top page's text and
  instructs a ≤3-sentence spoken synthesis — the local equivalent of
  Google's AI Overview (the `gemini-search` MCP wraps Google AI Mode
  behind a token end users can't have, and Jerry's no-cloud-APIs rule
  bars that route regardless; tested 2027-01-01: `no_token` in this
  environment).
- **Brevity is enforced in depth:** the prompt caps replies at ~3 short
  sentences / ~50 words (2–3 points max even for "techniques" asks, no
  markdown structures ever), and every voice request carries
  `max_tokens: 240` so a rambling list stops at the engine even if the
  model ignores the prompt.

---

## 16. Real tool calling (2027-01-01) — native JSON first, marker fallback

The `SEARCH:` marker protocol (§6 option B) is superseded by a general
tool loop inside `RealTurn` — the shape future tools (open_url, type,
…) will plug into without touching the core:

- **Registry:** `ToolCall::{Search{query,max_results}, Read{indices},
  Unknown}` + `native_tool_defs()` (OpenAI schemas) + `execute_tool`.
  Adding a tool = one variant + one def + one match arm.
- **Native JSON calls verified live:** LFM3-VL + llama-server b13706
  emits proper `tool_calls` deltas with `tools`+`tool_choice: auto`
  sent (finish_reason `tool_calls`). `SseParser` reassembles the
  fragments by index into `CompletedToolCall`s on `StreamedReply`.
  Only `lfm3vl` sends `tools` today (`native_tools_supported`) — other
  catalog models join when verified; all use the fallback meanwhile.
- **Marker fallback `!!!name(args)!!!`** (e.g. `!!!search("why is the
  sky blue", 4)!!!`, `!!!read([1, 3])!!!`) also probed working on
  LFM3-VL. `ToolCallGate` holds a reply's tokens back from speech
  while it could still be a call (prefix-aware: `"!"`, `"sear"` …);
  a held reply at stream end is executed, never spoken. The legacy
  `SEARCH:` line parses into the same `Search` call.
- **The loop (≤4 tool rounds/turn, local messages only):** stream →
  call? execute → append assistant-call + tool-result → stream again.
  `search` returns an **indexed** result list (title/URL/snippet) and
  stores it in the turn's `ToolState`; the model picks numbers and
  `read` fetches those pages, then condenses them in a **separate
  ephemeral conversation** (system prompt: keep every fact, lose only
  bulk; max_tokens 900; never persisted, discarded after) whose dense
  notes return as the read tool's result. Only the final spoken answer
  is persisted. Explicit "search the web" requests seed the loop with
  a search execution before the first stream (model discretion removed).
- **Found en route (fixed):** `chat_request`'s
  `skip_while(role != "user")` silently **dropped leading system
  messages** — the voice system prompt (brevity + search instructions)
  never reached the model at all. Now system-first histories keep
  their system prompt; the welcome-intro drop is unchanged. This alone
  explains much of the long-answer/disclaimer behavior.
- **Barge-in by wake word:** capture now delivers audio in every
  state; the runner routes it (STT only in Listening, wake detector in
  Standby/Thinking/Speaking). "Hey Jerry" mid-speech/mid-thought fires
  `on_interrupt` — speech cut, generation cancelled, back to Listening
  behind the tail shield, and the user's continuing words become the
  next prompt. Jerry's own voice reaches the detector too; the trained
  model's hard negatives are the safeguard (a false wake costs one
  interrupted reply).
- **Scrollable generation:** the panel body caps at 340px with its own
  scrollbar and follow-scrolls while streaming; long answers from
  complex prompts are expected and readable at the user's pace (the
  brevity prompt/cap still shape *spoken* replies).
- **Reasoning counts against `max_tokens` (live bug, §16 follow-up):** the
  first tool-loop test searched and read successfully, then the final
  stream produced 0 chars (`ttft None`) and the turn died to Standby —
  the model spent its whole 240-token budget on `reasoning_content`
  after the tool results. Voice cap raised to 768 (prompt does brevity;
  cap is a backstop), plus a one-time empty-reply retry at 2048 before
  a turn may fail.
- **Simulated tool output (live bug, same day):** with both syntaxes taught
  at once (marker text in the prompt + native `tools` sent), LFM3-VL
  *invented* `[Tool result] <result>…` blocks as answer content — fake
  result lists read aloud (~2800 chars, ~45 sentences). Fixes, layered:
  the system prompt splits by model class (`voice_system_prompt(native)` —
  native models never see `!!!` syntax, the exact probe configuration that
  produced clean native calls); `ToolCallGate` also holds `[tool result]`/
  `<result>` prefixes; and `looks_like_fake_tool_output` discards a held
  fake reply at stream end with one corrective retry — fake output is
  never persisted or spoken.

---

## 17. Registry discipline + `--jinja` (2027-01-01)

Hardening the tool layer for a 1.9B model and for the tools that follow:

- **Registry-first:** `TOOL_REGISTRY` (`ToolSpec{name, description,
  parameters}`) is the single source for the native `tools` payload —
  `native_tool_defs()` generates the OpenAI schemas from it, so the
  schema the model sees can never drift from what execution accepts.
  Adding a tool = one registry row + one `ToolCall` variant + parser
  arms (native/marker) + one `execute_tool` arm. Unknown native names
  resolve through the registry to `ToolCall::Unknown`.
- **1.9B sizing rules, test-enforced:** every tool description under
  15 words; parameters flat primitives only (string/integer/number/
  boolean — `read` takes result numbers as one comma-separated
  *string*, not an array); compact returns (search results are
  single-line `[i] title | snippet | url` rows; `read` returns dense
  condensed notes). Tests walk the registry and fail any violation.
- **`--jinja` enabled on the engine** (`build_server_args`): verified
  live on b13706 + LFM3-VL before enabling — with the flag, native
  `tool_calls` still emit (8 fragments) and reasoning still arrives as
  separate `reasoning_content` (343 deltas, no `<think>` leakage into
  content), byte-for-byte the same behavior as without it, but now via
  the jinja template path that translates LFM3's native XML tool
  output into standard OpenAI JSON.
- **Explicit searches are instructed, not seeded; rounds recover.** The raw
  transcript was previously executed as the search query — poor queries,
  nothing learned. Now an instruction message tells the model to formulate
  ONE short query sentence itself and call search. And exhausting the
  tool rounds (a mis-parsed `read` looping — five 0-char native streams in
  the log) no longer errors the turn to Standby: `read` parses numbers
  from every emitted shape, empty reads explain the valid range, calls
  log by name, and the round limit forces one final tools-off answer
  stream ("answer from what you have") before any failure is allowed.

### 16.1 Prompt simplification (2027-01-01, user's call)

The voice system prompt was too strict. User-specified replacement, applied
verbatim: base = identity + read-aloud delivery + no-markdown rule; tool
sections = tool descriptions + workflow. Dropped: the ~50-word/3-sentence
cap, the 2–3-points-max rule, the disclaimer ban, "never mention these
instructions", and the "never invent / never write tool results" lines
(marker keeps only its `!!!` syntax + `[Tool result]` rules). The post-search
re-prompt dropped its length cap too. Length and behavior guards now live in
mechanisms only: explicit-search instruction, tool loop + round-limit
recovery, ToolCallGate/fake-output retry, max_tokens 768. If disclaimers or
long lists return, fix them in mechanisms — not by re-stacking prompt
prohibitions.
