//! The Voice Agent orchestrator — wake → listen → think → speak, on a
//! loop.
//!
//! Split in two on purpose:
//!
//! * **`AgentCore`** is the pure brain: the four-state machine, the
//!   turn-end gate, the transcript accumulation, the sentence splitter,
//!   the SEARCH-command handling. No I/O, no channels, no models — every
//!   method takes events and returns `AgentAction`s the runner executes.
//!   The whole conversation logic is unit-tested offline (plan §9).
//! * **`VoiceAgentRunner`** is the thin async shell: it owns the mic
//!   channel, the STT worker channel, the turn tasks, the TTS sink, and
//!   the wake detector, and drives the core with a `tokio::select!` loop.
//!
//! The turn itself (model call) is behind the `TurnEngine` trait and
//! playback behind `SpeechSink`, so tests can inject scripts; production
//! wires the real chat path (`engine_port_for` + `stream_chat` with a
//! loopback channel) and the existing native TTS worker.

use std::collections::VecDeque;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager, State};

use super::capture;
use super::state::{transition, InactivityTimer, Trigger, VoiceState};
use super::stt::{SttCmd, SttMsg, STT_LANGUAGE};
use super::wake::{ensure_wake_model, WakeDetector};
use crate::inference;
use crate::store;
use crate::telemetry;

/* ============================================================
Vocabulary shared with the frontend and the STT worker.
============================================================ */

/// One recognized word (converted from `tinyasr::Word` — the core never
/// touches TinyASR types, so everything here is testable offline).
#[derive(Debug, Clone, PartialEq)]
pub struct SpokenWord {
    pub text: String,
    /// Seconds from the session start.
    pub start: f32,
    pub end: f32,
}

/// What an STT episode reports.
#[derive(Debug, Clone, PartialEq)]
pub enum Recognized {
    /// Live text: `open` is the full-context re-decode of the current
    /// sentence, `tail` the streaming pass after it (newest, least sure).
    Partial {
        open: Vec<SpokenWord>,
        tail: Vec<SpokenWord>,
    },
    /// Final words of a sentence — TinyASR commits them live, at its
    /// end-of-turn head or after 3 s of silence (spike-verified).
    Committed(Vec<SpokenWord>),
    /// The end-of-turn head at a pause: `p` = P(the speaker finished).
    EndOfTurn { at: f32, p: f32 },
}

/// Events pushed to the frontend over the agent channel. Tagged
/// snake_case, matching the existing `VoiceEvent` convention.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum VoiceAgentEvent {
    /// The state machine moved: `standby` / `listening` / `thinking` /
    /// `speaking`.
    State { state: VoiceState },
    /// The wake word crossed the threshold.
    WakeDetected { score: f32 },
    /// Live transcript of what is being said right now.
    PartialTranscript { text: String },
    /// The finished utterance — what the model is about to see.
    FinalTranscript { text: String },
    /// The reply asked for a web search; `query` is what's being looked up.
    Searching { query: String },
    /// The search came back: the stage's results list. `index` is the
    /// 1-based number the model uses to pick pages (`read([n])`).
    SearchResults {
        query: String,
        results: Vec<SearchResultView>,
    },
    /// The exact text just handed to the model as the search tool result
    /// (the indexed list). The stage shows it verbatim in the pane's
    /// lower half — what Jerry was actually given, not a summary of it.
    SearchInfo { text: String },
    /// The model picked results to read in full. The stage marks them
    /// and switches its lower half to the condensation view.
    SearchPicked { indices: Vec<usize> },
    /// One picked page, exactly as fetched (the text Jerry reads). The
    /// stage's top half shows the live page when the site allows
    /// embedding, else this text with a plain-language notice.
    SearchPage {
        index: usize,
        title: String,
        url: String,
        text: String,
        embed_refused: bool,
    },
    /// One streamed piece of the page-condensation notes (the ephemeral
    /// conversation that turns fetched pages into dense notes).
    /// `reasoning` marks the condense conversation's own thinking tokens
    /// — the stage shows them muted above the notes as they arrive.
    SearchCondensing { text: String, reasoning: bool },
    /// The finished notes — byte-for-byte what the read tool result
    /// carries back to the main model thread. The stage keeps them in
    /// its lower half as the exact context; the pane itself merges into
    /// the final answer when the main thread's stream begins, and
    /// auto-closes on its timer once the reply has finished.
    SearchNotes { text: String },
    /// One sentence of the reply (streaming cadence — speech-sized).
    Reply { text: String },
    /// One piece of the model's generation, as it streams: `reasoning`
    /// marks the model's thinking (the stage shows it muted, separate
    /// from the answer); `false` marks the answer text. Token-level —
    /// this is the live "watch Jerry generate" view.
    Generation { text: String, reasoning: bool },
    /// The full reply text has been handed to speech.
    ReplyDone {},
    /// Loudness of Jerry's voice right now (~30×/s) — the stage orb
    /// pulses with it.
    Rms { value: f32 },
    /// Something went wrong; `message` is plain language, shown as-is.
    Error { message: String },
}

/// One search result as the stage renders it (title/snippet/url plus the
/// 1-based index the model picks by).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SearchResultView {
    pub index: usize,
    pub title: String,
    pub url: String,
    pub snippet: String,
}

impl SearchResultView {
    fn from_results(results: &[crate::search::SearchResult]) -> Vec<Self> {
        results
            .iter()
            .enumerate()
            .map(|(index, result)| Self {
                index: index + 1,
                title: result.title.clone(),
                url: result.url.clone(),
                snippet: result.snippet.clone(),
            })
            .collect()
    }
}

/// Commands from the frontend.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AgentCmd {
    /// The Talk button: enter Listening without a wake word.
    Talk,
    /// Escape pressed: interrupt Jerry (mid-thought/mid-sentence →
    /// listen again; already listening → step back to standby).
    Interrupt,
    /// Stop the agent entirely (the frontend switching back to Chat).
    Stop,
}

/// How a queued sentence's playback ended.
#[derive(Debug, Clone, PartialEq)]
pub enum TtsOutcome {
    /// The sentence finished playing, audibly.
    Finished,
    /// It was cut off (stop, or the next line took over).
    Stopped,
    /// Playback failed; the message is plain language.
    Failed(String),
}

/// Signals from the turn tasks and the TTS sink back into the loop.
#[derive(Debug)]
pub enum Signal {
    /// One token of the reply, as it streams.
    Delta(String),
    /// One token of the model's reasoning (shown live, kept out of the
    /// reply text — the core never sees these).
    ReasoningDelta(String),
    /// The production turn detected an explicit user search request and
    /// is looking it up (the core stays in Thinking; the stage shows
    /// the searching phase).
    Searching(String),
    /// Search results arrived — forwarded to the stage verbatim.
    SearchResults {
        query: String,
        results: Vec<crate::search::SearchResult>,
    },
    /// The exact tool-result text handed to the model for this search.
    SearchInfo(String),
    /// The model picked these 1-based results to read in full.
    SearchPicked(Vec<usize>),
    /// One fetched page, as Jerry will read it.
    SearchPage {
        index: usize,
        title: String,
        url: String,
        text: String,
        embed_refused: bool,
    },
    /// One streamed piece of the condensation notes — `reasoning` marks
    /// the condense conversation's thinking (shown muted, above the
    /// notes); `false` marks the notes themselves.
    SearchCondensingDelta { text: String, reasoning: bool },
    /// The finished condensation notes (exactly what the read tool
    /// result carries to the main thread).
    SearchNotes(String),
    /// The turn finished: the full text, or a plain-language failure.
    TurnDone(Result<String, String>),
    /// A queued sentence's playback ended.
    TtsDone { id: u64, outcome: TtsOutcome },
    /// Loudness of the playing audio (forwarded to the UI as-is).
    Rms(f32),
}

/// What the core asks the runner to do. Pure data — the runner owns the
/// I/O behind every variant.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentAction {
    /// Push an event to the frontend.
    Emit(VoiceAgentEvent),
    /// Open (`true`) or close (`false`) the microphone gate.
    MicGate(bool),
    /// Begin a new STT episode.
    OpenTranscript,
    /// Flush the open STT episode (its `Closed` ends the turn setup).
    FlushTranscript,
    /// This audio chunk belongs in the open STT session.
    PushTranscript,
    /// Run one model turn over the final transcript.
    StartTurn { transcript: String },
    /// The reply asked for a web search: look it up, re-prompt, speak.
    Search { query: String },
    /// Queue one sentence for playback.
    Speak { id: u64, sentence: String },
    /// Cut off whatever is playing.
    StopTts,
    /// Cancel the in-flight model turn (stop).
    CancelTurn,
    /// Reset the wake detector's streaming state.
    WakeReset,
}

/* ============================================================
Injectable ports.
============================================================ */

/// One model turn, streamed. The future is boxed because the trait is
/// object-safe and the runner spawns the turns as tasks; implementations
/// capture cloned owned state, never `&self`.
pub type TurnFuture = Pin<Box<dyn Future<Output = Result<String, String>> + Send>>;

pub trait TurnEngine: Send + Sync {
    /// One reply turn: `transcript` is the user's final words; `on_delta`
    /// receives token text as it streams (called from the stream loop —
    /// keep it fast and non-blocking). The callback is `Send + Sync`
    /// because it travels inside an `Arc` into spawned tasks.
    fn turn(&self, transcript: String, on_delta: Arc<dyn Fn(String) + Send + Sync>) -> TurnFuture;

    /// The follow-up turn after a `SEARCH:` command: look the query up,
    /// hand the page text back to the model, stream the final answer.
    fn search_turn(&self, query: String, on_delta: Arc<dyn Fn(String) + Send + Sync>)
        -> TurnFuture;
}

/// Sentence playback. `on_done` fires exactly once per sentence when its
/// audio ends (finished, stopped, or failed) — from whatever thread the
/// sink runs on.
pub trait SpeechSink: Send + Sync {
    fn speak(&self, id: u64, sentence: &str, on_done: Arc<dyn Fn(TtsOutcome) + Send + Sync>);
    fn stop(&self);
}

/* ============================================================
Pure text helpers.
============================================================ */

fn words_text(words: &[SpokenWord]) -> String {
    words
        .iter()
        .map(|w| w.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The live partial: open (re-decoded) + tail (streaming), de-duplicated
/// by construction — the tail continues after the open.
fn partial_text(open: &[SpokenWord], tail: &[SpokenWord]) -> String {
    let open = words_text(open);
    let tail = words_text(tail);
    match (open.is_empty(), tail.is_empty()) {
        (true, _) => tail,
        (_, true) => open,
        _ => format!("{open} {tail}"),
    }
}

/// Collapse whitespace — transcripts and model output both carry runs of
/// spaces/newlines that the UI and TTS do not want.
fn normalize_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Strip the markdown a chat model loves and TTS reads out loud:
/// emphasis stars, code backticks, header hashes. Whitespace collapses.
fn speakable_text(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '*' | '#' | '`'))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The `SEARCH:` marker protocol (plan §6, option B): a reply that *starts*
/// with `SEARCH:` (any case) is a lookup command, nothing else. "Searching
/// for cats…" must not match — the colon is the boundary. Returns the
/// query (first line after the marker) or `None`.
fn search_query(text: &str) -> Option<String> {
    let trimmed = text.trim_start();
    if !trimmed.to_ascii_lowercase().starts_with("search:") {
        return None;
    }
    let rest = &trimmed["search:".len()..];
    let query = rest.split('\n').next().unwrap_or("").trim().to_string();
    if query.is_empty() {
        None
    } else {
        Some(query)
    }
}

/* ============================================================
The turn-end gate — when is a listening episode over?
============================================================ */

// The turn-end gate follows the **recognizer's events**, not audio
// levels. The energy model this replaced (an RMS speech floor) was deaf
// in real rooms: the second live bug had the user's ambient at ~0.05
// RMS — above any fixed floor that wouldn't misread a quiet room — so
// every chunk looked like speech, `quiet` never advanced, and a
// committed sentence never finalized the turn *while TinyASR heard the
// user perfectly* (the log showed the commits and end-of-turn heads
// arriving on schedule). Events are the ground truth: the recognizer's
// own Silero VAD and end-of-turn head already answered "is the user
// speaking?" far better than any level threshold. Wall-clock time
// between events is the backstop.
//
// The settles below are event silences: how long the recognition stream
// must stay quiet before the gate acts.
/// A committed sentence plus the model's "finished" head, then 0.6 s of
/// event silence: the turn is over. A fast continuation resets the
/// clock with its own partials.
const EOU_SETTLE: Duration = Duration::from_millis(600);
/// A committed sentence but the head never confirmed: 1.2 s of event
/// silence settles it anyway.
const COMMIT_SETTLE: Duration = Duration::from_millis(1200);
/// Speech that produced partials but no commit (a hum, a word the head
/// ignored): flush after 2 s of event silence and see what the
/// recognizer made of it.
const OPEN_SETTLE: Duration = Duration::from_millis(2000);
/// The end-of-turn probability that counts as "finished" — the crate's
/// own default threshold, and what the spike observed on a real
/// completed utterance (0.533).
const EOU_FINAL: f32 = 0.5;
/// Speaking-state stall guard floor: a sentence can legitimately run
/// longer than the inactivity setting, so the guard never sits below
/// this. Expiry means the playback worker wedged.
const STALL_FLOOR: Duration = Duration::from_secs(30);

/// Chunks dropped when a **follow-up** Listening episode opens (5 ×
/// 80 ms = 400 ms) — the speaker-tail shield. `player.empty()` fires
/// when rodio's queue is drained, but the device output buffer and the
/// room's reverb still hold Jerry's own voice for a few hundred
/// milliseconds; opening the mic and the STT session at that instant
/// would feed his tail back into recognition (false transcripts, or
/// worse, Jerry answering himself). The wake/talk entry needs no shield:
/// Jerry was silent in Standby, and the mic was already open. The real
/// fix is echo cancellation / barge-in (future); this is the v1 shield.
const EAR_OPEN_CHUNKS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateDecision {
    Keep,
    Finalize,
    Standby,
}

/// Decides when a Listening episode ends from the **recognizer's
/// events** and the wall-clock time between them — never from audio
/// levels. Commits, end-of-turn heads, and word-bearing partials are
/// the ground truth (TinyASR's own VAD does the speech detection);
/// event silence is what the settles measure.
#[derive(Debug, Clone)]
pub struct TurnGate {
    /// A sentence has been committed this episode.
    had_commit: bool,
    /// The latest end-of-turn head said "finished" (p ≥ EOU_FINAL).
    /// A fresh head saying "not finished" overturns it.
    eou_finished: bool,
    /// Any activity that means the user is present: a commit, a
    /// word-bearing partial, or a "finished" head. Room noise produces
    /// none of these, so it can never hold the inactivity clock open.
    spoke: bool,
    /// Wall time since the last activity event.
    since_event: Duration,
    inactivity: Duration,
}

impl TurnGate {
    pub fn new(inactivity: Duration) -> Self {
        Self {
            had_commit: false,
            eou_finished: false,
            spoke: false,
            since_event: Duration::ZERO,
            inactivity,
        }
    }

    /// A fresh Listening episode.
    pub fn reset(&mut self) {
        *self = Self::new(self.inactivity);
    }

    /// Advance the wall clock by one chunk of mic audio. Audio levels
    /// are deliberately ignored — see the constants above.
    pub fn tick(&mut self, chunk: Duration) {
        self.since_event += chunk;
    }

    pub fn on_committed(&mut self) {
        self.had_commit = true;
        self.spoke = true;
        self.since_event = Duration::ZERO;
    }

    /// A partial with words in it: the streaming pass is decoding the
    /// user. (Empty partials — noise re-decodes — deliberately do not
    /// count, or a noisy room could hold the inactivity clock open.)
    pub fn on_partial_words(&mut self) {
        self.spoke = true;
        self.since_event = Duration::ZERO;
    }

    /// An end-of-turn head: `p` = P(the speaker has finished).
    pub fn on_eou(&mut self, p: f32) {
        if p >= EOU_FINAL {
            self.eou_finished = true;
            self.spoke = true;
            self.since_event = Duration::ZERO;
        } else {
            // A fresh "not finished" overturns any earlier judgment —
            // a stale head must never cut off the next sentence.
            self.eou_finished = false;
        }
    }

    pub fn decide(&self) -> GateDecision {
        if self.had_commit && self.eou_finished {
            // The model's own head says the speaker is finished and a
            // sentence is committed: that is the turn ending. The short
            // event-silence settle lets a fast continuation (its
            // partials reset the clock) keep talking.
            if self.since_event >= EOU_SETTLE {
                return GateDecision::Finalize;
            }
            return GateDecision::Keep;
        }
        if self.had_commit && self.since_event >= COMMIT_SETTLE {
            // Committed but the head never confirmed: settle anyway.
            return GateDecision::Finalize;
        }
        if self.spoke && self.since_event >= OPEN_SETTLE {
            // Speech that produced no commit: flush and see what the
            // recognizer made of it.
            return GateDecision::Finalize;
        }
        if !self.spoke && self.since_event >= self.inactivity {
            // Waked Jerry and said nothing at all: inactivity ends it.
            return GateDecision::Standby;
        }
        GateDecision::Keep
    }
}

/* ============================================================
The sentence splitter — streaming text in, speakable
sentences out.
============================================================ */

#[derive(Debug, Clone)]
pub struct SentenceSplitter {
    buf: String,
    /// A run-on with no terminator must still be spoken in pieces.
    max_len: usize,
}

impl SentenceSplitter {
    pub fn new() -> Self {
        Self {
            buf: String::new(),
            max_len: 180,
        }
    }

    /// Add streamed text; return the sentences that are now complete.
    pub fn push(&mut self, delta: &str) -> Vec<String> {
        self.buf.push_str(delta);
        let mut out = Vec::new();
        while let Some(end) = self.find_sentence_end() {
            let sentence: String = self.buf.drain(..end).collect();
            let trimmed = sentence.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
        // Hard cap: cut at the last space when the buffer gets long.
        if self.buf.trim().len() >= self.max_len {
            let mut head_len = self.buf.len().min(self.max_len);
            while head_len > 0 && !self.buf.is_char_boundary(head_len) {
                head_len -= 1;
            }
            let head = &self.buf[..head_len];
            if let Some(cut) = head.rfind(char::is_whitespace) {
                let sentence = head[..cut].trim().to_string();
                if !sentence.is_empty() {
                    self.buf.drain(..cut + 1);
                    out.push(sentence);
                }
            }
        }
        out
    }

    /// The remainder at the end of a reply.
    pub fn flush(&mut self) -> Vec<String> {
        let rest = std::mem::take(&mut self.buf);
        let trimmed = rest.trim();
        if trimmed.is_empty() {
            Vec::new()
        } else {
            vec![trimmed.to_string()]
        }
    }

    /// First `. ! ?` (with runs like `?!` or `…`) or newline that is
    /// followed by whitespace or the buffer end. `3.5` does not match —
    /// a digit after the dot means mid-number.
    fn find_sentence_end(&self) -> Option<usize> {
        let bytes = self.buf.as_bytes();
        for (idx, ch) in self.buf.char_indices() {
            if !matches!(ch, '.' | '!' | '?' | '\n' | '…') {
                continue;
            }
            // Consume the whole run of terminators ("?!", "...").
            let mut end = idx + ch.len_utf8();
            while end < bytes.len() {
                let next = self.buf[end..].chars().next().expect("in bounds");
                if matches!(next, '.' | '!' | '?' | '…') {
                    end += next.len_utf8();
                } else {
                    break;
                }
            }
            match self.buf[end..].chars().next() {
                None => return Some(end),
                Some(c) if c.is_whitespace() => return Some(end),
                _ => continue,
            }
        }
        None
    }
}

/* ============================================================
The core — pure conversation logic.
============================================================ */

pub struct AgentCore {
    state: VoiceState,
    gate: TurnGate,
    /// Speaking-only stall guard: if playback goes quiet-but-not-finished
    /// for this long, the worker wedged and the turn ends in error.
    stall: InactivityTimer,

    // --- Listening episode ---
    finalizing: bool,
    pending_text: String,
    last_partial: String,
    /// Chunks left to drop on a follow-up episode (the speaker-tail
    /// shield — see `EAR_OPEN_CHUNKS`). Zero on wake/talk entries.
    ear_open: usize,

    // --- Current turn ---
    reply_buf: String,
    splitter: SentenceSplitter,
    /// The reply's start has been decided (it is not a SEARCH command).
    search_checked: bool,
    /// One search per turn — a second `SEARCH:` is spoken literally.
    search_done: bool,
    turn_done: bool,
    text_emitted: bool,
    outstanding_tts: usize,
    next_id: u64,
}

impl AgentCore {
    pub fn new(inactivity_secs: u64) -> Self {
        let inactivity = Duration::from_secs(inactivity_secs.max(1));
        Self {
            state: VoiceState::Standby,
            gate: TurnGate::new(inactivity),
            stall: InactivityTimer::new(inactivity.max(STALL_FLOOR)),
            finalizing: false,
            pending_text: String::new(),
            last_partial: String::new(),
            ear_open: 0,
            reply_buf: String::new(),
            splitter: SentenceSplitter::new(),
            search_checked: false,
            search_done: false,
            turn_done: false,
            text_emitted: false,
            outstanding_tts: 0,
            next_id: 1,
        }
    }

    pub fn state(&self) -> VoiceState {
        self.state
    }

    /// How long the runner may sleep before the Speaking stall guard
    /// fires. `None` = no deadline (the loop waits on events).
    pub fn stall_remaining(&self) -> Option<Duration> {
        self.stall.remaining_at(Instant::now())
    }

    /// Has the stall guard actually expired? The runner re-checks this
    /// when its sleep elapses, so a spurious deadline can never end a
    /// healthy turn.
    pub fn stall_expired(&self) -> bool {
        self.stall.expired_at(Instant::now())
    }

    /* ---- entering states ---- */

    pub fn on_wake(&mut self, score: f32) -> Vec<AgentAction> {
        if self.state != VoiceState::Standby {
            return Vec::new();
        }
        let mut actions = vec![AgentAction::Emit(VoiceAgentEvent::WakeDetected { score })];
        actions.extend(self.begin_listening());
        actions
    }

    pub fn on_talk(&mut self) -> Vec<AgentAction> {
        if self.state != VoiceState::Standby {
            return Vec::new();
        }
        self.begin_listening()
    }

    fn begin_listening(&mut self) -> Vec<AgentAction> {
        // The machine is the only source of truth: the callers guarantee
        // Standby, and Standby --Wake--> Listening is the edge (Talk is
        // the same edge per the plan's transition table).
        self.state = transition(self.state, Trigger::Wake).expect("caller guarantees Standby");
        self.gate.reset();
        self.pending_text.clear();
        self.last_partial.clear();
        self.finalizing = false;
        self.stall.clear();
        vec![
            AgentAction::Emit(VoiceAgentEvent::State {
                state: VoiceState::Listening,
            }),
            AgentAction::MicGate(true),
            AgentAction::OpenTranscript,
            AgentAction::WakeReset,
        ]
    }

    /* ---- leaving states ---- */

    fn leave_episode(&mut self) {
        self.gate.reset();
        self.pending_text.clear();
        self.last_partial.clear();
        self.finalizing = false;
        self.stall.clear();
        self.ear_open = 0;
    }

    /// The machine's exit to Standby, with the trigger that earned it.
    fn standby_actions(&mut self, trigger: Trigger) -> Vec<AgentAction> {
        self.state = transition(self.state, trigger).expect("caller guarantees a legal edge");
        self.leave_episode();
        vec![
            AgentAction::Emit(VoiceAgentEvent::State {
                state: VoiceState::Standby,
            }),
            AgentAction::MicGate(true),
            AgentAction::WakeReset,
        ]
    }

    pub fn on_timeout(&mut self) -> Vec<AgentAction> {
        match self.state {
            VoiceState::Listening => {
                // Waked Jerry, said nothing: the inactivity timer ran
                // out. No error — the UI just returns to standby.
                self.standby_actions(Trigger::Timeout)
            }
            VoiceState::Speaking => {
                // Playback stalled (no finished event for the whole
                // guard window): end the turn honestly.
                let mut actions = vec![AgentAction::Emit(VoiceAgentEvent::Error {
                    message: "Jerry's voice stopped responding. Please try again.".to_string(),
                })];
                actions.extend(self.standby_actions(Trigger::Timeout));
                actions.push(AgentAction::StopTts);
                actions.push(AgentAction::CancelTurn);
                actions
            }
            // Standby: nothing to time out. Thinking: the model call has
            // its own timeout; the user can always Stop.
            VoiceState::Thinking | VoiceState::Standby => Vec::new(),
        }
    }

    /// Escape held down: interrupt whatever Jerry is doing.
    ///
    /// - Thinking/Speaking: cut the speech, cancel the turn, and go
    ///   straight back to Listening behind the speaker-tail shield —
    ///   the user barges in and talks over the silence.
    /// - Listening: step back to Standby (the wake word takes over
    ///   again; a second Escape, handled by the frontend, turns the
    ///   agent off entirely).
    /// - Standby: nothing to interrupt.
    pub fn on_interrupt(&mut self) -> Vec<AgentAction> {
        match self.state {
            VoiceState::Thinking | VoiceState::Speaking => {
                let mut actions = vec![AgentAction::StopTts, AgentAction::CancelTurn];
                self.state = transition(self.state, Trigger::Interrupt)
                    .expect("interrupt is legal from Thinking and Speaking");
                self.leave_episode();
                // Drop the interrupted turn's generation state outright;
                // the next turn's finalize resets it too, but a late
                // signal from the cancelled turn must find a clean core.
                self.reply_buf.clear();
                self.splitter = SentenceSplitter::new();
                self.search_checked = false;
                self.search_done = false;
                self.turn_done = false;
                self.text_emitted = false;
                self.outstanding_tts = 0;
                // The speaker was cut mid-word: its tail is in the room.
                self.ear_open = EAR_OPEN_CHUNKS;
                actions.push(AgentAction::Emit(VoiceAgentEvent::State {
                    state: VoiceState::Listening,
                }));
                actions.push(AgentAction::MicGate(true));
                actions.push(AgentAction::OpenTranscript);
                actions.push(AgentAction::WakeReset);
                actions
            }
            VoiceState::Listening => self.standby_actions(Trigger::Stop),
            VoiceState::Standby => Vec::new(),
        }
    }

    pub fn on_stop(&mut self) -> Vec<AgentAction> {
        let mut actions = vec![
            AgentAction::StopTts,
            AgentAction::CancelTurn,
            AgentAction::MicGate(true),
            AgentAction::WakeReset,
        ];
        if self.state != VoiceState::Standby {
            self.state = transition(self.state, Trigger::Stop).expect("every state stops");
            actions.push(AgentAction::Emit(VoiceAgentEvent::State {
                state: VoiceState::Standby,
            }));
        }
        self.leave_episode();
        actions
    }

    pub fn on_mic_died(&mut self) -> Vec<AgentAction> {
        let mut actions = vec![AgentAction::Emit(VoiceAgentEvent::Error {
            message: "The microphone stopped responding. Check it's still connected and try again."
                .to_string(),
        })];
        actions.extend(self.on_stop());
        actions
    }

    pub fn on_error(&mut self, message: String) -> Vec<AgentAction> {
        let mut actions = vec![AgentAction::Emit(VoiceAgentEvent::Error { message })];
        let was = self.state;
        if transition(was, Trigger::Error).is_some() {
            actions.extend(self.standby_actions(Trigger::Error));
            if was == VoiceState::Speaking || was == VoiceState::Thinking {
                actions.push(AgentAction::StopTts);
                actions.push(AgentAction::CancelTurn);
            }
        } else {
            // Standby: report and stay (the runner decides whether the
            // failure is fatal — an STT load failure is).
            self.leave_episode();
        }
        actions
    }

    /* ---- audio in ---- */

    pub fn feed_audio(&mut self, chunk: &[f32]) -> Vec<AgentAction> {
        match self.state {
            // Standby: the runner feeds the wake detector, not the core.
            VoiceState::Standby => Vec::new(),
            VoiceState::Listening => {
                if self.finalizing {
                    // The episode is flushing; this chunk belongs to the
                    // past.
                    return Vec::new();
                }
                if self.ear_open > 0 {
                    // The speaker-tail shield: drop the chunk entirely —
                    // the STT session must not hear Jerry's own voice.
                    self.ear_open -= 1;
                    return Vec::new();
                }
                let dur = Duration::from_secs_f64(chunk.len() as f64 / capture::SAMPLE_RATE as f64);
                self.gate.tick(dur);
                self.settle(true)
            }
            // Gated at the capture; defensive no-ops.
            VoiceState::Thinking | VoiceState::Speaking => Vec::new(),
        }
    }

    /// Apply the gate's decision. `allow_push` distinguishes the audio
    /// path (a kept decision means "push this chunk") from the event
    /// path (nothing to push).
    fn settle(&mut self, allow_push: bool) -> Vec<AgentAction> {
        if self.state != VoiceState::Listening || self.finalizing {
            return Vec::new();
        }
        match self.gate.decide() {
            GateDecision::Keep => {
                if allow_push {
                    vec![AgentAction::PushTranscript]
                } else {
                    Vec::new()
                }
            }
            GateDecision::Finalize => self.request_finalize(),
            GateDecision::Standby => self.standby_actions(Trigger::Timeout),
        }
    }

    fn request_finalize(&mut self) -> Vec<AgentAction> {
        self.finalizing = true;
        vec![AgentAction::FlushTranscript]
    }

    /* ---- recognition events in ---- */

    pub fn on_recognized(&mut self, events: Vec<Recognized>) -> Vec<AgentAction> {
        if self.state != VoiceState::Listening {
            return Vec::new(); // stale events from a closed episode
        }
        if self.finalizing {
            // Flush results: only committed text still matters; the
            // `Closed` message finishes the episode.
            for event in events {
                if let Recognized::Committed(words) = event {
                    append_words(&mut self.pending_text, &words);
                }
            }
            return Vec::new();
        }
        let mut actions = Vec::new();
        for event in events {
            match event {
                Recognized::Committed(words) => {
                    append_words(&mut self.pending_text, &words);
                    self.gate.on_committed();
                }
                Recognized::Partial { open, tail } => {
                    let text = partial_text(&open, &tail);
                    if !text.is_empty() {
                        // Word-bearing partial: the user is active, and
                        // the settle clocks reset. (Empty partials are
                        // noise re-decodes — they deliberately do not
                        // count, so a noisy room can never hold the
                        // inactivity clock open.)
                        self.gate.on_partial_words();
                        if text != self.last_partial {
                            self.last_partial = text.clone();
                            actions.push(AgentAction::Emit(VoiceAgentEvent::PartialTranscript {
                                text,
                            }));
                        }
                    }
                }
                Recognized::EndOfTurn { p, .. } => {
                    self.gate.on_eou(p);
                }
            }
        }
        actions.extend(self.settle(false));
        actions
    }

    /// The flushed session is closed: finish the episode with whatever
    /// text accumulated.
    pub fn on_transcript_closed(&mut self) -> Vec<AgentAction> {
        if self.state == VoiceState::Listening && self.finalizing {
            self.finish_finalize()
        } else {
            Vec::new()
        }
    }

    fn finish_finalize(&mut self) -> Vec<AgentAction> {
        self.finalizing = false;
        let text = normalize_text(&self.pending_text);
        self.pending_text.clear();
        self.last_partial.clear();
        if text.is_empty() {
            // Nothing speakable (a cough, room noise): stay Listening
            // with a fresh gate.
            self.gate.reset();
            return Vec::new();
        }
        // Listening --FinalTranscript--> Thinking
        self.state =
            transition(self.state, Trigger::FinalTranscript).expect("caller guarantees Listening");
        self.gate.reset();
        self.stall.clear();
        // Fresh turn state.
        self.reply_buf.clear();
        self.splitter = SentenceSplitter::new();
        self.search_checked = false;
        self.search_done = false;
        self.turn_done = false;
        self.text_emitted = false;
        self.outstanding_tts = 0;
        vec![
            AgentAction::Emit(VoiceAgentEvent::FinalTranscript { text: text.clone() }),
            AgentAction::Emit(VoiceAgentEvent::State {
                state: VoiceState::Thinking,
            }),
            // The mic stays open during Thinking: the runner feeds the
            // wake detector (not STT) so "Hey Jerry" can barge in
            // mid-thought. STT consumption is gated by state routing,
            // not by dropping audio at the capture.
            AgentAction::MicGate(true),
            AgentAction::StartTurn { transcript: text },
        ]
    }

    /* ---- reply streaming in ---- */

    pub fn on_reply_delta(&mut self, delta: &str) -> Vec<AgentAction> {
        // Deltas stream while the early sentences are already playing,
        // so both Thinking and Speaking accept them. (Once anything has
        // been queued, `search_checked`/`search_done` are set — the
        // undecided branch below can only run in Thinking.)
        if self.state != VoiceState::Thinking && self.state != VoiceState::Speaking {
            return Vec::new();
        }
        self.reply_buf.push_str(delta);
        if self.search_done || self.search_checked {
            // Released: stream straight into the splitter.
            let sentences = self.splitter.push(delta);
            return self.queue_sentences(sentences);
        }
        // Undecided: is this the SEARCH: command?
        let trimmed = self.reply_buf.trim_start();
        if trimmed.is_empty() {
            return Vec::new();
        }
        if trimmed.to_ascii_lowercase().starts_with("search:") {
            return Vec::new(); // wait for the stream to end and confirm
        }
        // Diverged — a normal reply. Release everything buffered.
        self.search_checked = true;
        let buffered = std::mem::take(&mut self.reply_buf);
        let sentences = self.splitter.push(&buffered);
        self.queue_sentences(sentences)
    }

    pub fn on_reply_done(&mut self, result: Result<String, String>) -> Vec<AgentAction> {
        let Ok(text) = result else {
            return self.on_error(result.unwrap_err());
        };
        // The stream can end while the first sentences are already
        // playing (Speaking) — that is the normal case, not a stale
        // signal. Anything else (Standby, Listening) is stale.
        if self.state != VoiceState::Thinking && self.state != VoiceState::Speaking {
            return Vec::new();
        }
        self.turn_done = true;
        // The authoritative full text wins if deltas were ever lost
        // (the channel is lossless — this only keeps the search check
        // honest).
        if self.reply_buf.trim().is_empty() {
            self.reply_buf = text;
        }

        if self.search_done {
            // Second pass (post-search): everything goes to speech.
            let sentences = self.splitter.flush();
            let mut actions = self.queue_sentences(sentences);
            actions.extend(self.complete_turn());
            return actions;
        }
        if !self.search_checked {
            if let Some(query) = search_query(&self.reply_buf) {
                // SEARCH: confirmed — look it up, then re-prompt. The
                // second turn streams through the same delta path with
                // `search_done` set, so it can never search again.
                self.search_done = true;
                self.search_checked = true;
                self.reply_buf.clear();
                self.splitter = SentenceSplitter::new();
                return vec![
                    AgentAction::Emit(VoiceAgentEvent::Searching {
                        query: query.clone(),
                    }),
                    AgentAction::Search { query },
                ];
            }
            // Not a search: release the whole reply at once.
            self.search_checked = true;
            let buffered = std::mem::take(&mut self.reply_buf);
            let sentences = self.splitter.push(&buffered);
            let mut actions = self.queue_sentences(sentences);
            actions.extend(self.complete_turn());
            return actions;
        }
        // Released mid-stream: flush the splitter's remainder.
        let sentences = self.splitter.flush();
        let mut actions = self.queue_sentences(sentences);
        actions.extend(self.complete_turn());
        actions
    }

    /// Turn the splitter's output into Reply + Speak actions, entering
    /// Speaking with the first one (Thinking --ReplyStarted--> Speaking).
    /// The Reply event is the streaming text the stage displays; the
    /// Speak action queues the same sentence for the speakers.
    fn queue_sentences(&mut self, sentences: Vec<String>) -> Vec<AgentAction> {
        let mut actions = Vec::new();
        for sentence in sentences {
            let speakable = speakable_text(&sentence);
            // Nothing speakable — empty after stripping, or punctuation
            // only ("…", "—"): the synthesizer rejects wordless text
            // ("nothing to synthesize"), and one such sentence must
            // never reach the speaker (live bug: it failed the whole
            // turn mid-stream).
            if !speakable.chars().any(|c| c.is_alphanumeric()) {
                continue;
            }
            self.outstanding_tts += 1;
            if self.state == VoiceState::Thinking {
                self.state = transition(self.state, Trigger::ReplyStarted)
                    .expect("the first speech starts the reply");
                self.stall.reset();
                actions.push(AgentAction::Emit(VoiceAgentEvent::State {
                    state: VoiceState::Speaking,
                }));
            }
            let id = self.next_id;
            self.next_id += 1;
            actions.push(AgentAction::Emit(VoiceAgentEvent::Reply {
                text: speakable.clone(),
            }));
            actions.push(AgentAction::Speak {
                id,
                sentence: speakable,
            });
        }
        actions
    }

    /// After the stream ends: announce the text is complete, and end the
    /// turn if nothing speakable came of it.
    fn complete_turn(&mut self) -> Vec<AgentAction> {
        let mut actions = Vec::new();
        if !self.text_emitted {
            self.text_emitted = true;
            actions.push(AgentAction::Emit(VoiceAgentEvent::ReplyDone {}));
        }
        if self.state == VoiceState::Thinking {
            // A non-empty reply with nothing speakable (all markdown
            // stripped, or an empty model) ends the turn.
            actions.extend(self.standby_actions(Trigger::ReplyEmpty));
        }
        if self.state == VoiceState::Speaking {
            if self.turn_done && self.outstanding_tts == 0 {
                // A short reply whose playback finished BEFORE the
                // stream ended: the last `TtsDone` already came and
                // went, so the follow-up transition happens here —
                // waiting for a `TtsDone` that will never arrive would
                // wedge the agent in Speaking until the stall guard
                // fired it out 30 s later.
                actions.extend(self.begin_follow_up_listening());
            } else {
                // Audio is pending: the stall guard must be running.
                self.stall.reset();
            }
        }
        actions
    }

    /// Speaking --ReplyFinished--> Listening: the conversation continues
    /// without a new wake word, behind the speaker-tail shield. Shared
    /// by the two paths that can reach it — the last sentence's
    /// `finished` event, and a stream that ended with everything
    /// already played (short replies).
    fn begin_follow_up_listening(&mut self) -> Vec<AgentAction> {
        self.state = transition(self.state, Trigger::ReplyFinished)
            .expect("a finished reply returns to Listening");
        self.gate.reset();
        self.pending_text.clear();
        self.last_partial.clear();
        self.finalizing = false;
        // The speaker is still ringing from this very reply — the
        // follow-up episode opens behind the shield, not at full volume.
        self.ear_open = EAR_OPEN_CHUNKS;
        vec![
            AgentAction::Emit(VoiceAgentEvent::State {
                state: VoiceState::Listening,
            }),
            AgentAction::MicGate(true),
            AgentAction::OpenTranscript,
            AgentAction::WakeReset,
        ]
    }

    pub fn on_tts_done(&mut self, _id: u64, outcome: TtsOutcome) -> Vec<AgentAction> {
        self.outstanding_tts = self.outstanding_tts.saturating_sub(1);
        match outcome {
            TtsOutcome::Failed(message) => {
                // One bad sentence must not kill the turn (live bug: a
                // punctuation-only sentence failed synthesis and the
                // whole reply + generation died with it). Report it,
                // skip the sentence, and carry on: the stream's next
                // sentences still play, and when everything is done the
                // follow-up transition fires as usual. (A dead device
                // fails every sentence — each reports, none is spoken —
                // and the turn still ends cleanly.)
                let mut actions = vec![AgentAction::Emit(VoiceAgentEvent::Error { message })];
                if self.state == VoiceState::Speaking && self.turn_done && self.outstanding_tts == 0
                {
                    actions.extend(self.begin_follow_up_listening());
                }
                actions
            }
            TtsOutcome::Stopped | TtsOutcome::Finished => {
                let mut actions = Vec::new();
                if self.state == VoiceState::Speaking {
                    self.stall.reset();
                    if self.turn_done && self.outstanding_tts == 0 {
                        actions.extend(self.begin_follow_up_listening());
                    }
                }
                actions
            }
        }
    }
}

fn append_words(text: &mut String, words: &[SpokenWord]) {
    for word in words {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&word.text);
    }
}

/* ============================================================
Status + handle (frontend-facing).
============================================================ */

/// Everything the voice stage needs to decide what to show.
#[derive(Debug, Clone, Serialize)]
pub struct VoiceAgentStatus {
    /// The TinyASR pack + VAD are downloaded.
    pub stt_ready: bool,
    /// Always `"en"` in v1.
    pub stt_language: String,
    pub inactivity_secs: u64,
    pub threshold: f32,
    /// The Phonon TTS assets are ready (Jerry can speak).
    pub voice_ready: bool,
    /// A microphone exists on this machine.
    pub mic_available: bool,
    /// An agent is running right now.
    pub running: bool,
}

pub fn build_status(data_dir: &Path, config: &store::Config, running: bool) -> VoiceAgentStatus {
    VoiceAgentStatus {
        stt_ready: super::stt::stt_assets_ready(data_dir),
        stt_language: STT_LANGUAGE.to_string(),
        inactivity_secs: config.voice_inactivity_secs,
        threshold: config.voice_threshold,
        voice_ready: matches!(
            super::voice_assets_status(data_dir),
            super::VoiceAssetsStatus::Ready
        ),
        mic_available: capture::microphone_available(),
        running,
    }
}

/// Session identity for the AppState slot: the runner clears the slot
/// on the way out **only while the slot still holds its own session**,
/// so a fast stop→restart can never have the old runner clear the new
/// one's handle.
static NEXT_SESSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The frontend's grip on a running agent: commands go in, everything
/// else flows over the event channel.
#[derive(Clone)]
pub struct AgentHandle {
    pub cmd_tx: tokio::sync::mpsc::UnboundedSender<AgentCmd>,
    pub session: u64,
}

/* ============================================================
Start-up: validate, wire the ports, spawn the runner.
============================================================ */

/// The conversation every voice turn lands in — one standing session,
/// reused across launches so the voice agent remembers the thread.
pub const VOICE_CONVERSATION_TITLE: &str = "Voice Session";

/// The system prompt for voice turns. Not persisted — injected at
/// request time, so the conversation stays clean for the Chat view.
/// Identity + how replies are delivered (read aloud, no markdown).
/// Deliberately light — the user trimmed the earlier brevity and
/// disclaimer rules (2027-01-01). If a behavior like disclaiming
/// internet access or long lists ever comes back, fix it at the
/// mechanism level (explicit-search instruction, tool loop,
/// max_tokens backstop), not by stacking prompt prohibitions.
const VOICE_PROMPT_BASE: &str = "You are Jerry, a private local AI companion, talking with the user aloud in a voice conversation. Your replies are read aloud by text-to-speech. Never use markdown, bullets, numbered lists, headings, bold, or code blocks in your spoken replies. Plain flowing spoken sentences only.";

/// Tool instructions for models WITH native function calling: describe
/// the tools and the workflow, never the marker syntax — teaching both
/// at once made LFM3-VL simulate tool results as text instead of
/// calling (live bug). The probe that produced clean native calls used
/// exactly this shape: tools param + a plain description.
const VOICE_PROMPT_TOOLS_NATIVE: &str = "You have two function tools: search and read. search returns a numbered list of web results with titles, URLs and short descriptions — snippets only, a table of contents, not the full story. read fetches the full text of the results you pick and returns dense notes with every detail kept. \
Workflow: call search whenever the user asks you to look something up or the question needs current or external information. When results arrive, pick the 1 to 3 most relevant numbers and call read with them. When the notes arrive, answer the user directly in a short spoken reply. If the snippets already answer, answer without reading. If results don't help, search again with different words.";

/// Tool instructions for marker-fallback models: the exact call syntax
/// plus the same workflow.
const VOICE_PROMPT_TOOLS_MARKER: &str = "You have two tools: search and read. search(query, max_results) searches the web and returns a numbered list of results with titles, URLs and short descriptions — those are snippets only, a table of contents, not the full story. read([numbers]) fetches the full text of the results you pick and returns dense notes with every detail kept and the filler removed. \
To use a tool, reply with ONLY the tool call and nothing else: !!!search(\"your query\", 4)!!! or !!!read([1, 3])!!!. Tool results arrive as messages starting with [Tool result] — they are information for you, not the user speaking; never greet them or answer them directly. \
Workflow: call search whenever the user asks you to look something up or the question needs current or external information. When results arrive, pick the 1 to 3 most relevant numbers and call read with them. When the notes arrive, answer the user directly in a short spoken reply. If the snippets already answer, answer without reading. If results don't help, search again with different words.";

/// The full voice system prompt for a model class: base + the tool
/// section that matches how this model actually calls tools.
fn voice_system_prompt(native_tools: bool) -> String {
    if native_tools {
        format!("{VOICE_PROMPT_BASE} {VOICE_PROMPT_TOOLS_NATIVE}")
    } else {
        format!("{VOICE_PROMPT_BASE} {VOICE_PROMPT_TOOLS_MARKER}")
    }
}

pub async fn start(
    app: AppHandle,
    model: String,
    channel: Channel<VoiceAgentEvent>,
    state: &State<'_, crate::AppState>,
) -> Result<AgentHandle, String> {
    let config = state.store.read_config()?;

    // 1. The selected model must exist and be on disk.
    let model_path = config
        .models
        .get(&model)
        .map(str::to_string)
        .ok_or_else(|| {
            "That model isn't set up yet — pick a model file from the model menu first.".to_string()
        })?;
    if !Path::new(&model_path).exists() {
        return Err(
            "The selected model file is missing — pick it again from the model menu.".to_string(),
        );
    }

    // 2. Speech recognition must be downloaded (the stage offers it).
    if !super::stt::stt_assets_ready(&state.store.data_dir) {
        return Err("Jerry's speech recognition isn't downloaded yet — tap Download on the voice stage first.".to_string());
    }

    // 3. Jerry's voice must be ready.
    if !matches!(
        super::voice_assets_status(&state.store.data_dir),
        super::VoiceAssetsStatus::Ready
    ) {
        return Err(
            "Jerry's voice isn't downloaded yet — finish the voice setup first.".to_string(),
        );
    }

    let threshold = config.voice_threshold;
    let inactivity_secs = config.voice_inactivity_secs;

    // 4. The wake model is bundled (the user's own trained model,
    // Apache-2.0): materialise it into the data dir and load it. The
    // stage has no model picker any more — `Config::wake_word_model` is
    // legacy (kept so old configs parse) and no longer consulted.
    let wake_path = ensure_wake_model(&state.store.data_dir)?;
    let detector = Some(
        tauri::async_runtime::spawn_blocking(move || WakeDetector::load(&wake_path, threshold))
            .await
            .map_err(|e| format!("Jerry couldn't check the wake word model: {e}"))??,
    );

    // 5. The standing voice conversation (seeded so it shows in the
    // sidebar; each turn re-resolves it — see RealTurn).
    let key = state.unlocked_key()?;
    let _ = find_or_create_voice_conversation(state, &key)?;

    // 6. Voice + volume from settings (the same resolution speak_voice uses).
    let voice_id = if config.voice_default == "builtin" {
        super::VoiceId::BuiltIn
    } else {
        super::VoiceId::JerryV2
    };
    let voice_name = super::voice_name_for(&state.store.data_dir, voice_id).to_string();
    let volume = config.voice_volume;

    // 7. The synth into memory now: the first line of a session pays the
    //    load, exactly like speak_voice does.
    {
        let cache = super::get_synth_cache();
        if cache.lock().await.is_none() {
            super::load_synth_into_cache(&state.store.data_dir)
                .await
                .map_err(|e| e.user_message())?;
        }
    }

    // 8. Ports.
    let (audio_tx, audio_rx) = tokio::sync::mpsc::channel::<Vec<f32>>(capture::QUEUE_FRAMES);
    // Standby: the mic is open for the wake detector.
    let gated = Arc::new(AtomicBool::new(false));
    let capture_handle = capture::start_capture(gated.clone(), audio_tx)?;
    let (stt_tx, stt_rx) = super::stt::spawn_stt_worker(state.store.data_dir.clone());
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCmd>();
    let (sig_tx, sig_rx) = tokio::sync::mpsc::unbounded_channel::<Signal>();
    let turn_cancel = Arc::new(AtomicBool::new(false));

    let engine: Arc<dyn TurnEngine> = Arc::new(RealTurn {
        app: app.clone(),
        model: model.clone(),
        cancel: turn_cancel.clone(),
        sig_tx: sig_tx.clone(),
    });
    let tts: Arc<dyn SpeechSink> = Arc::new(NativeTts {
        voice: voice_name,
        volume,
        sig_tx: sig_tx.clone(),
    });

    let world = World {
        core: AgentCore::new(inactivity_secs),
        emit: Box::new(move |event: VoiceAgentEvent| {
            let _ = channel.send(event);
        }),
        gated,
        stt_tx,
        sig_tx,
        turn_cancel,
        tts,
        speech_queue: SpeechQueue::default(),
        engine,
        detector,
    };
    let session = NEXT_SESSION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let clear_slot = {
        let app = app.clone();
        move || {
            if let Some(state) = app.try_state::<crate::AppState>() {
                if let Ok(mut slot) = state.voice_agent.lock() {
                    if slot
                        .as_ref()
                        .is_some_and(|handle| handle.session == session)
                    {
                        *slot = None;
                    }
                }
            }
        }
    };
    tauri::async_runtime::spawn(async move {
        run(
            world,
            audio_rx,
            cmd_rx,
            sig_rx,
            stt_rx,
            Some(capture_handle),
            Box::new(clear_slot),
        )
        .await;
    });

    Ok(AgentHandle { cmd_tx, session })
}

fn find_or_create_voice_conversation(
    state: &State<'_, crate::AppState>,
    key: &[u8; 32],
) -> Result<String, String> {
    find_or_create_voice_conversation_in(&state.store, key)
}

fn find_or_create_voice_conversation_in(
    store: &store::Store,
    key: &[u8; 32],
) -> Result<String, String> {
    if let Some(existing) = store
        .list_conversations(key)
        .into_iter()
        .find(|c| c.title == VOICE_CONVERSATION_TITLE)
    {
        return Ok(existing.id);
    }
    let mut conversation = store.new_conversation(key)?;
    conversation.title = VOICE_CONVERSATION_TITLE.to_string();
    store.save_conversation(key, &conversation)?;
    Ok(conversation.id)
}

/// Start over: delete every standing voice-session conversation and
/// create a fresh empty one. The stage's "New voice chat" button —
/// the old session's history (and its tokens) go away entirely.
pub fn reset_voice_conversations(store: &store::Store, key: &[u8; 32]) -> Result<String, String> {
    for summary in store.list_conversations(key) {
        if summary.title == VOICE_CONVERSATION_TITLE {
            store.delete_conversation(&summary.id)?;
        }
    }
    find_or_create_voice_conversation_in(store, key)
}

/* ============================================================
The runner — async glue around the pure core.
============================================================ */

/// Everything mutable the action executor touches. The receivers live
/// outside (destructured into `run`), so the select loop's borrows never
/// fight the body's.
struct World {
    core: AgentCore,
    emit: Box<dyn Fn(VoiceAgentEvent) + Send>,
    gated: Arc<AtomicBool>,
    stt_tx: std::sync::mpsc::Sender<SttCmd>,
    sig_tx: tokio::sync::mpsc::UnboundedSender<Signal>,
    turn_cancel: Arc<AtomicBool>,
    tts: Arc<dyn SpeechSink>,
    /// Sentences waiting for the speaker, one in flight at a time (see
    /// `SpeechQueue` — the single-flight discipline the TTS worker's
    /// cut-over semantics require).
    speech_queue: SpeechQueue,
    engine: Arc<dyn TurnEngine>,
    detector: Option<WakeDetector>,
}

/// The runner's speech queue: **one sentence in flight, ever.**
///
/// The native TTS worker treats a second `Speak` arriving mid-line as
/// "say this now" — it cuts the current line off and plays the new one.
/// That is right for the chat UI (click another message's speaker) and
/// disastrous for a reply: the core queues sentences as the stream
/// produces them, LLM-fast, so every sentence but the last was cut to a
/// fragment (the live log showed `Stopped` after `Stopped`). The runner
/// therefore holds sentences here and launches the next only when the
/// previous reports done — every sentence plays in full, in order, and
/// nothing is ever sitting in the worker's channel to outlive a stop.
///
/// `clear` (on stop) drops the pending sentences; the runner synthesizes
/// `Stopped` outcomes for them so the core's outstanding count stays
/// honest, while the in-flight sentence still gets its real outcome
/// from the worker.
#[derive(Default)]
struct SpeechQueue {
    pending: VecDeque<(u64, String)>,
    in_flight: Option<u64>,
}

impl SpeechQueue {
    /// Queue a sentence; returns it for immediate launch when nothing
    /// is in flight.
    fn enqueue(&mut self, id: u64, sentence: String) -> Option<(u64, String)> {
        if self.in_flight.is_none() {
            self.in_flight = Some(id);
            Some((id, sentence))
        } else {
            self.pending.push_back((id, sentence));
            None
        }
    }

    /// The in-flight sentence finished (or was stopped/failed): launch
    /// the next pending one, if any. Unknown or already-cleared ids are
    /// ignored — a synthesized outcome for a dropped sentence must not
    /// resurrect the queue.
    fn on_done(&mut self, id: u64) -> Option<(u64, String)> {
        if self.in_flight == Some(id) {
            self.in_flight = None;
            let next = self.pending.pop_front();
            if let Some((next_id, _)) = &next {
                self.in_flight = Some(*next_id);
            }
            next
        } else {
            None
        }
    }

    fn is_in_flight(&self, id: u64) -> bool {
        self.in_flight == Some(id)
    }

    /// Drop every pending sentence (a stop): returns their ids so the
    /// runner can report them stopped. The in-flight sentence is not
    /// included — it still delivers its own outcome.
    fn clear(&mut self) -> Vec<u64> {
        self.in_flight = None;
        self.pending.drain(..).map(|(id, _)| id).collect()
    }
}

impl World {
    fn run_actions(&mut self, actions: Vec<AgentAction>) {
        for action in actions {
            match action {
                AgentAction::Emit(event) => {
                    // Lifecycle logs — states, word counts, and counts of
                    // what happened. Transcript and reply TEXT never goes
                    // to the log; the dev instance streams stderr and the
                    // logs are the only witness to a live run.
                    match &event {
                        VoiceAgentEvent::State { state } => eprintln!("agent: state {state:?}"),
                        VoiceAgentEvent::FinalTranscript { text } => {
                            eprintln!(
                                "turn: final transcript ({} words)",
                                text.split_whitespace().count()
                            );
                        }
                        VoiceAgentEvent::Error { message } => {
                            eprintln!("agent: error: {message}");
                        }
                        _ => {}
                    }
                    (self.emit)(event)
                }
                AgentAction::MicGate(open) => self.gated.store(!open, Ordering::Relaxed),
                AgentAction::OpenTranscript => {
                    eprintln!("stt: opening a session");
                    let _ = self.stt_tx.send(SttCmd::Start {
                        language: STT_LANGUAGE.to_string(),
                    });
                }
                AgentAction::FlushTranscript => {
                    eprintln!("stt: flushing the session");
                    let _ = self.stt_tx.send(SttCmd::Flush);
                }
                AgentAction::PushTranscript => {
                    // Handled inline in the audio branch (the chunk is
                    // already in hand there).
                }
                AgentAction::StartTurn { transcript } => {
                    eprintln!(
                        "turn: starting ({} words)",
                        transcript.split_whitespace().count()
                    );
                    self.spawn_turn(false, transcript, String::new())
                }
                AgentAction::Search { query } => {
                    eprintln!("turn: searching the web");
                    self.spawn_turn(true, String::new(), query)
                }
                AgentAction::Speak { id, sentence } => {
                    // Single-flight: queue here, launch only when the
                    // speaker is free — never two sentences at the
                    // worker at once (see SpeechQueue).
                    if let Some((launch_id, launch_text)) = self.speech_queue.enqueue(id, sentence)
                    {
                        self.launch_speak(launch_id, &launch_text);
                    }
                }
                AgentAction::StopTts => {
                    // Drop every pending sentence and report each one
                    // stopped, so the core's outstanding count stays
                    // honest; the in-flight sentence gets its real
                    // (stopped) outcome from the worker.
                    let dropped = self.speech_queue.clear();
                    if !dropped.is_empty() {
                        eprintln!("tts: stop — dropped {} queued sentence(s)", dropped.len());
                    } else {
                        eprintln!("tts: stop");
                    }
                    for dropped_id in dropped {
                        let _ = self.sig_tx.send(Signal::TtsDone {
                            id: dropped_id,
                            outcome: TtsOutcome::Stopped,
                        });
                    }
                    self.tts.stop()
                }
                AgentAction::CancelTurn => self.turn_cancel.store(true, Ordering::Relaxed),
                AgentAction::WakeReset => {
                    if let Some(detector) = &mut self.detector {
                        detector.reset();
                    }
                }
            }
        }
    }

    /// Hand one sentence to the speaker right now. Called only when the
    /// queue says nothing is in flight.
    fn launch_speak(&mut self, id: u64, sentence: &str) {
        eprintln!("tts: speaking sentence #{id}");
        let sig = self.sig_tx.clone();
        let on_done: Arc<dyn Fn(TtsOutcome) + Send + Sync> = Arc::new(move |outcome| {
            let _ = sig.send(Signal::TtsDone { id, outcome });
        });
        self.tts.speak(id, sentence, on_done);
    }

    fn spawn_turn(&mut self, search: bool, transcript: String, query: String) {
        // Every turn starts un-cancelled. The flag is only ever set (by
        // a Stop/error action or teardown); without this reset, one
        // cancelled turn would poison every later turn's stream.
        self.turn_cancel.store(false, Ordering::Relaxed);
        let engine = self.engine.clone();
        let sig = self.sig_tx.clone();
        let delta_sig = sig.clone();
        let on_delta: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |text: String| {
            let _ = delta_sig.send(Signal::Delta(text));
        });
        tauri::async_runtime::spawn(async move {
            let result = if search {
                engine.search_turn(query, on_delta).await
            } else {
                engine.turn(transcript, on_delta).await
            };
            let _ = sig.send(Signal::TurnDone(result));
        });
    }
}

/// Mic-level telemetry: the first chunk is logged the moment it arrives,
/// then a summary every ~10 s of audio. "Is the microphone actually
/// delivering sound, and how loud?" is the first question every live
/// voice bug asks, and the logs are the only witness. Counts and RMS
/// only — audio content is never logged.
#[derive(Default)]
struct AudioStats {
    chunks: u64,
    sum_rms: f64,
    next_summary: u64,
    started: Option<Instant>,
}

/// ~10 s of 80 ms frames.
const SUMMARY_EVERY_CHUNKS: u64 = 125;

impl AudioStats {
    fn observe(&mut self, chunk: &[f32]) {
        // Pure diagnostics: the turn-end gate no longer reads audio
        // levels (it follows the recognizer's events), but the level
        // stream is still the first thing to check when a live run
        // misbehaves — "is the mic actually delivering sound?"
        let rms = if chunk.is_empty() {
            0.0
        } else {
            (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len() as f32).sqrt()
        };
        if self.started.is_none() {
            self.started = Some(Instant::now());
            eprintln!("agent: first audio chunk (rms {rms:.4})");
        }
        self.chunks += 1;
        self.sum_rms += rms as f64;
        if self.chunks >= self.next_summary {
            let elapsed = self
                .started
                .map(|s| s.elapsed().as_secs_f64())
                .unwrap_or_default();
            let mean = self.sum_rms / self.chunks as f64;
            eprintln!(
                "agent: audio {} chunks in {:.0}s, mean rms {mean:.4}",
                self.chunks, elapsed
            );
            self.next_summary += SUMMARY_EVERY_CHUNKS;
        }
    }
}

/// Recognition-event logging: commit counts and end-of-turn heads only —
/// partials are the live UI's business, and transcript text never goes
/// to the log.
fn log_recognized(events: &[Recognized]) {
    let commits = events
        .iter()
        .filter(|e| matches!(e, Recognized::Committed(_)))
        .count();
    if commits > 0 {
        eprintln!("stt: {commits} sentence(s) committed");
    }
    for event in events {
        if let Recognized::EndOfTurn { p, .. } = event {
            if *p >= EOU_FINAL {
                eprintln!("stt: end-of-turn head (p={p:.2})");
                break;
            }
        }
    }
}

async fn run(
    mut world: World,
    mut audio_rx: tokio::sync::mpsc::Receiver<Vec<f32>>,
    mut cmd_rx: tokio::sync::mpsc::UnboundedReceiver<AgentCmd>,
    mut sig_rx: tokio::sync::mpsc::UnboundedReceiver<Signal>,
    mut stt_rx: tokio::sync::mpsc::UnboundedReceiver<SttMsg>,
    mut capture_handle: Option<capture::CaptureHandle>,
    on_exit: Box<dyn FnOnce() + Send>,
) {
    let mut exit = false;
    let mut audio_stats = AudioStats::default();
    // The machine decides the initial gate: Standby keeps the mic open
    // for the wake detector (start_capture began with it open too — this
    // is the same truth, stated once).
    world
        .gated
        .store(!world.core.state().mic_open(), Ordering::Relaxed);
    while !exit {
        // A yanked USB mic must not leave Jerry listening to silence.
        if let Some(handle) = &capture_handle {
            if handle.device_error.load(Ordering::Relaxed) {
                let actions = world.core.on_mic_died();
                world.run_actions(actions);
                break;
            }
        }

        let deadline = world.core.stall_remaining();
        let sleep = async move {
            match deadline {
                Some(dur) => tokio::time::sleep(dur).await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            maybe_chunk = audio_rx.recv() => {
                match maybe_chunk {
                    Some(chunk) => {
                        audio_stats.observe(&chunk);
                        let state_before = world.core.state();
                        let mut actions = world.core.feed_audio(&chunk);
                        if state_before == VoiceState::Listening {
                            // Listening: STT owns the mic.
                            if actions
                                .iter()
                                .any(|a| matches!(a, AgentAction::PushTranscript))
                            {
                                let _ = world.stt_tx.send(SttCmd::Audio(chunk));
                            }
                        } else if let Some(detector) = &mut world.detector {
                            // Standby/Thinking/Speaking: the wake
                            // detector owns the mic. In Standby a wake
                            // opens Listening; mid-turn a wake is the
                            // barge-in — cut whatever Jerry is doing and
                            // listen to what the user says next. (Jerry's
                            // own voice also reaches the detector here;
                            // the trained model's hard negatives keep his
                            // sentences from matching "Hey Jerry".)
                            if let Some(score) = detector.feed(&chunk) {
                                actions = if state_before == VoiceState::Standby {
                                    world.core.on_wake(score)
                                } else {
                                    world.core.on_interrupt()
                                };
                            }
                        }
                        world.run_actions(actions);
                    }
                    // The capture channel closed: the mic is gone (the
                    // stream died without even firing the error callback).
                    // Report it plainly instead of exiting silently.
                    None => {
                        let actions = world.core.on_mic_died();
                        world.run_actions(actions);
                        exit = true;
                    }
                }
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(AgentCmd::Talk) => {
                        let actions = world.core.on_talk();
                        world.run_actions(actions);
                    }
                    Some(AgentCmd::Interrupt) => {
                        let actions = world.core.on_interrupt();
                        world.run_actions(actions);
                    }
                    Some(AgentCmd::Stop) => {
                        let actions = world.core.on_stop();
                        world.run_actions(actions);
                        exit = true;
                    }
                    None => exit = true,
                }
            }
            sig = sig_rx.recv() => {
                if let Some(signal) = sig {
                    // Generation is shown only while a turn is actually
                    // live: a background turn task that outlived its
                    // turn (a TTS failure sent the core to Standby while
                    // the stream completed) must not paint the stage.
                    let generating = matches!(
                        world.core.state(),
                        VoiceState::Thinking | VoiceState::Speaking
                    );
                    let actions = match signal {
                        Signal::Delta(text) => {
                            // The live generation view: answer tokens
                            // stream straight to the stage as they arrive.
                            if generating {
                                (world.emit)(VoiceAgentEvent::Generation {
                                    text: text.clone(),
                                    reasoning: false,
                                });
                            }
                            world.core.on_reply_delta(&text)
                        }
                        Signal::ReasoningDelta(text) => {
                            if generating {
                                (world.emit)(VoiceAgentEvent::Generation {
                                    text,
                                    reasoning: true,
                                });
                            }
                            Vec::new()
                        }
                        Signal::Searching(query) => {
                            // An explicit user search request: the turn
                            // is looking it up before answering. The core
                            // stays in Thinking — only the stage phase
                            // (and the shared app state) move.
                            if generating {
                                (world.emit)(VoiceAgentEvent::Searching { query });
                            }
                            Vec::new()
                        }
                        // The search-detail stages (results → picked →
                        // pages → condensing → notes) ride the same
                        // signal channel straight to the stage pane.
                        // Like Searching, they never touch the core —
                        // the turn is still in Thinking throughout, and
                        // a stopped turn's late signals die quietly
                        // behind the `generating` gate.
                        Signal::SearchResults { query, results } => {
                            if generating {
                                (world.emit)(VoiceAgentEvent::SearchResults {
                                    query,
                                    results: SearchResultView::from_results(&results),
                                });
                            }
                            Vec::new()
                        }
                        Signal::SearchInfo(text) => {
                            if generating {
                                (world.emit)(VoiceAgentEvent::SearchInfo { text });
                            }
                            Vec::new()
                        }
                        Signal::SearchPicked(indices) => {
                            if generating {
                                (world.emit)(VoiceAgentEvent::SearchPicked { indices });
                            }
                            Vec::new()
                        }
                        Signal::SearchPage {
                            index,
                            title,
                            url,
                            text,
                            embed_refused,
                        } => {
                            if generating {
                                (world.emit)(VoiceAgentEvent::SearchPage {
                                    index,
                                    title,
                                    url,
                                    text,
                                    embed_refused,
                                });
                            }
                            Vec::new()
                        }
                        Signal::SearchCondensingDelta { text, reasoning } => {
                            if generating {
                                (world.emit)(VoiceAgentEvent::SearchCondensing { text, reasoning });
                            }
                            Vec::new()
                        }
                        Signal::SearchNotes(text) => {
                            if generating {
                                (world.emit)(VoiceAgentEvent::SearchNotes { text });
                            }
                            Vec::new()
                        }
                        Signal::TurnDone(result) => world.core.on_reply_done(result),
                        Signal::TtsDone { id, outcome } => {
                            // Free the speaker slot first, then let the
                            // core react, then launch the next sentence
                            // (unless the core's reaction stopped speech
                            // and cleared the queue in between).
                            let next = world.speech_queue.on_done(id);
                            let actions = world.core.on_tts_done(id, outcome);
                            world.run_actions(actions);
                            if let Some((next_id, next_text)) = next {
                                if world.speech_queue.is_in_flight(next_id) {
                                    world.launch_speak(next_id, &next_text);
                                }
                            }
                            continue;
                        }
                        Signal::Rms(value) => {
                            (world.emit)(VoiceAgentEvent::Rms { value });
                            Vec::new()
                        }
                    };
                    world.run_actions(actions);
                }
            }
            stt = stt_rx.recv() => {
                match stt {
                    Some(msg) => {
                        let fatal = matches!(msg, SttMsg::Failed(_));
                        if let SttMsg::Recognized(events) = &msg {
                            log_recognized(events);
                        }
                        let actions = match msg {
                            SttMsg::Recognized(events) => world.core.on_recognized(events),
                            SttMsg::Closed => world.core.on_transcript_closed(),
                            SttMsg::Failed(e) => world.core.on_error(e),
                            SttMsg::Ready => Vec::new(),
                        };
                        world.run_actions(actions);
                        if fatal {
                            // Speech recognition is dead — the agent can
                            // never listen again. Stop cleanly.
                            let actions = world.core.on_stop();
                            world.run_actions(actions);
                            exit = true;
                        }
                    }
                    // The channel closed without a message: the worker
                    // panicked or died mid-episode. Left alone, the core
                    // would sit in Listening forever (a Flush that never
                    // answers, audio that goes nowhere) — the only exit
                    // would be the mode switch. Say so and stop cleanly;
                    // the session-identity slot cleanup frees the agent
                    // for a restart.
                    None => {
                        let actions = world.core.on_error(
                            "Speech recognition stopped running. Please start the voice agent again."
                                .to_string(),
                        );
                        world.run_actions(actions);
                        let actions = world.core.on_stop();
                        world.run_actions(actions);
                        exit = true;
                    }
                }
            }
            _ = sleep => {
                // Re-check the deadline: a spurious wakeup must never
                // end a healthy turn.
                if world.core.stall_expired() {
                    let actions = world.core.on_timeout();
                    world.run_actions(actions);
                }
            }
        }
    }

    // Teardown: cancel any turn, cut any speech still playing (the
    // worker is global and outlives this runner — without this, the
    // last sentence finishes into the next mode), stop the mic, shut
    // the STT worker down (its models free with it).
    world.turn_cancel.store(true, Ordering::Relaxed);
    world.tts.stop();
    if let Some(handle) = capture_handle.take() {
        let dropped = handle.dropped_frames.load(Ordering::Relaxed);
        if dropped > 0 {
            eprintln!("capture: dropped {dropped} frame(s) — the agent fell behind");
        }
        handle.stop();
    }
    let _ = world.stt_tx.send(SttCmd::Shutdown);

    // Free the AppState slot. The production closure clears it only if
    // the slot still holds THIS session (see `start()`) — a mic death
    // or an STT failure ends the runner without the frontend asking,
    // and the slot must not stay occupied ("already running" forever),
    // while a stop→restart race can never have the old runner clear
    // the new one's handle. Tests pass a plain flag.
    on_exit();
}

/* ============================================================
Production ports: the real chat path + the real TTS worker.
============================================================ */

struct RealTurn {
    app: AppHandle,
    model: String,
    /// No captured conversation id: each turn re-resolves the standing
    /// voice session (`find_or_create_voice_conversation`), so deleting
    /// it from the sidebar (or "New voice chat") mid-session simply
    /// starts the next turn in a fresh conversation instead of failing
    /// every later turn against a missing file.
    cancel: Arc<AtomicBool>,
    /// Where reasoning tokens go as they stream (the stage shows them
    /// live). Held here so the `TurnEngine` trait — and its test stubs —
    /// stay unchanged: only the production engine cares about reasoning.
    sig_tx: tokio::sync::mpsc::UnboundedSender<Signal>,
}

impl TurnEngine for RealTurn {
    fn turn(&self, transcript: String, on_delta: Arc<dyn Fn(String) + Send + Sync>) -> TurnFuture {
        let app = self.app.clone();
        let model = self.model.clone();
        let cancel = self.cancel.clone();
        let sig_tx = self.sig_tx.clone();
        Box::pin(async move {
            let state = app.state::<crate::AppState>();
            let key = state.unlocked_key()?;
            // The engine starts (and downloads, on the very first turn)
            // through the same path chat uses — restart rules included.
            let port = crate::engine_port_for(&model, &state).await?;
            eprintln!("turn: engine on port {port}");
            let conv_id = find_or_create_voice_conversation(&state, &key)?;
            state
                .store
                .append_message(&key, &conv_id, "user", &transcript)?;
            let conversation = state.store.load_conversation(&key, &conv_id)?;
            let native = native_tools_supported(&model);
            let mut messages = voice_request_messages(&conversation.messages, None, native);
            let mut tool_state = ToolState::default();
            let mut extra: Vec<serde_json::Value> = Vec::new();

            // An explicit "search the web" appends an instruction telling
            // the model to formulate the query itself: one short search
            // sentence, then call the tool. Searching the raw transcript
            // ("can you search the web and tell me…") makes poor queries
            // and teaches the model nothing; the formulated query is both
            // better search input and the model's own words.
            if let Some(instruction) = explicit_search_instruction(&transcript) {
                messages.push(instruction);
            }

            // The tool loop: stream → (tool call? execute + continue :
            // answer). Answer tokens reach the core through the gate;
            // tool-call replies are held back from speech entirely.
            // Only the final answer is persisted — tool rounds are
            // local to this turn.
            let mut rounds = 0usize;
            let mut retry_cap: Option<u64> = None;
            let mut empty_retried = false;
            let mut fake_retried = false;
            let mut final_mode = false;
            loop {
                let mut body = inference::chat_request(&model, &messages);
                match retry_cap {
                    Some(cap) => cap_tokens(&mut body, cap),
                    None => cap_voice_length(&mut body),
                }
                retry_cap = None;
                if native && !final_mode {
                    if let Some(object) = body.as_object_mut() {
                        object.insert("tools".to_string(), native_tool_defs());
                        object.insert("tool_choice".to_string(), serde_json::json!("auto"));
                    }
                }
                if !extra.is_empty() {
                    if let Some(arr) = body
                        .get_mut("messages")
                        .and_then(serde_json::Value::as_array_mut)
                    {
                        arr.extend(extra.iter().cloned());
                    }
                }

                let gate = Arc::new(Mutex::new(ToolCallGate::new(on_delta.clone())));
                let gate_sink: Arc<dyn Fn(String) + Send + Sync> = {
                    let gate = gate.clone();
                    Arc::new(move |text: String| gate.lock().unwrap().push(&text))
                };
                let on_reasoning = reasoning_sink(&sig_tx);
                let streamed =
                    stream_with_deltas(port, &body, &cancel, &gate_sink, &on_reasoning, &state)
                        .await?;

                if streamed.cancelled {
                    // Stopped mid-reply: the partial text stands, and the
                    // core has already left this turn.
                    return Ok(streamed.text);
                }

                // Native first (its content is usually empty), then the
                // held marker call. Remember whether the gate held the
                // whole reply (nothing reached speech) — the fake-output
                // discard below can only safely retry in that case.
                let gate_held = !gate.lock().unwrap().decided;
                let detected: Option<(ToolCall, PendingKind)> = streamed
                    .tool_calls
                    .first()
                    .map(|native_call| {
                        (
                            tool_call_from_native(native_call),
                            PendingKind::Native(native_call.clone()),
                        )
                    })
                    .or_else(|| {
                        gate.lock()
                            .unwrap()
                            .finish()
                            .map(|(call, raw)| (call, PendingKind::Marker(raw)))
                    });

                let Some((call, kind)) = detected else {
                    if looks_like_fake_tool_output(&streamed.text) {
                        // The model simulated tool results instead of
                        // calling (live bug: invented <result> lists read
                        // aloud). Never spoken, never persisted: if the
                        // gate held it all, discard and retry once with a
                        // correction; if it already reached speech, fail
                        // the turn plainly (the core stops the audio).
                        if gate_held && !fake_retried {
                            fake_retried = true;
                            eprintln!(
                                "turn: fake tool output discarded — retrying with a correction"
                            );
                            messages.push(store::Message {
                                role: "user".to_string(),
                                content: "You wrote tool results yourself instead of calling \
                                          a tool. Tool results are provided by the system \
                                          only after you make the actual call. Now either \
                                          make the real tool call, or answer the user directly."
                                    .to_string(),
                                ts: 0,
                            });
                            continue;
                        }
                        return Err(
                            "Jerry got confused while looking that up. Please try again."
                                .to_string(),
                        );
                    }
                    if streamed.text.trim().is_empty() {
                        // No answer and no call: the model spent its whole
                        // budget reasoning (or was cut off mid-thought).
                        // One retry of the same request with a much larger
                        // budget before giving up on the turn.
                        if !empty_retried {
                            empty_retried = true;
                            retry_cap = Some(EMPTY_RETRY_MAX_TOKENS);
                            eprintln!("turn: empty reply — retrying with a larger budget");
                            continue;
                        }
                        return Err("The model didn't send a reply. Please try again.".to_string());
                    }
                    // A legacy SEARCH: that slipped the gate (preamble
                    // before it) is never persisted either.
                    if search_query(&streamed.text).is_none() {
                        state
                            .store
                            .append_message(&key, &conv_id, "assistant", &streamed.text)?;
                    }
                    return Ok(streamed.text);
                };

                // A detected call, logged by name — the log is the only
                // witness to how a tool loop spent its rounds.
                let call_name = match &call {
                    ToolCall::Search { .. } => "search",
                    ToolCall::Read { .. } => "read",
                    ToolCall::Unknown { name } => name.as_str(),
                };
                eprintln!("turn: tool call {call_name} (round {})", rounds + 1);

                if rounds >= 4 && !final_mode {
                    // Out of tool rounds: don't die mid-search. One last
                    // stream with tools OFF and a direct instruction to
                    // answer from what it already has — the user gets an
                    // answer from the snippets/notes gathered so far
                    // instead of an error drop to Standby.
                    eprintln!("turn: tool limit reached — final answer stream");
                    final_mode = true;
                    extra.push(assistant_call_json(&kind));
                    extra.push(tool_result_json(
                        native,
                        "Tool limit reached. Do not call any more tools — answer \
                         the user directly now, briefly, using what you have.",
                        kind.tool_call_id(),
                    ));
                    continue;
                }
                if rounds >= 4 {
                    return Err(
                        "Jerry looked things up a few times and got stuck. Please try again."
                            .to_string(),
                    );
                }
                rounds += 1;
                let result =
                    execute_tool(&call, &mut tool_state, &state, &model, &cancel, &sig_tx).await;
                extra.push(assistant_call_json(&kind));
                extra.push(tool_result_json(native, &result, kind.tool_call_id()));
            }
        })
    }

    fn search_turn(
        &self,
        query: String,
        on_delta: Arc<dyn Fn(String) + Send + Sync>,
    ) -> TurnFuture {
        let app = self.app.clone();
        let model = self.model.clone();
        let cancel = self.cancel.clone();
        let sig_tx = self.sig_tx.clone();
        Box::pin(async move {
            // 1. Look it up — top results + the first page's text are the
            //    payload (Stage 18 behavior), synthesized into a short
            //    spoken answer, never a citation list read aloud.
            let context = lookup_context(&query, &sig_tx).await;
            // 2. Re-prompt with the results and stream the final answer.
            let state = app.state::<crate::AppState>();
            let key = state.unlocked_key()?;
            let port = crate::engine_port_for(&model, &state).await?;
            eprintln!("turn: engine on port {port} (search follow-up)");
            let conv_id = find_or_create_voice_conversation(&state, &key)?;
            let conversation = state.store.load_conversation(&key, &conv_id)?;
            let messages = voice_request_messages(
                &conversation.messages,
                Some((&query, &context)),
                native_tools_supported(&model),
            );
            let mut body = inference::chat_request(&model, &messages);
            cap_voice_length(&mut body);
            let on_reasoning = reasoning_sink(&sig_tx);
            let streamed =
                stream_with_deltas(port, &body, &cancel, &on_delta, &on_reasoning, &state).await?;
            if streamed.cancelled {
                return Ok(streamed.text);
            }
            if streamed.text.trim().is_empty() {
                return Err("The model didn't send a reply. Please try again.".to_string());
            }
            state
                .store
                .append_message(&key, &conv_id, "assistant", &streamed.text)?;
            Ok(streamed.text)
        })
    }
}

/// The messages one voice turn sees: the voice system prompt, the most
/// recent history (voice sessions run long; the engine's context is
/// sized for chat and a wall of history would crowd it out), and — on a
/// search follow-up — the marker message plus the fetched page text.
fn voice_request_messages(
    history: &[store::Message],
    search: Option<(&str, &str)>,
    native_tools: bool,
) -> Vec<store::Message> {
    const MAX_HISTORY: usize = 40;
    let mut messages = vec![store::Message {
        role: "system".to_string(),
        content: voice_system_prompt(native_tools),
        ts: 0,
    }];
    let start = history.len().saturating_sub(MAX_HISTORY);
    messages.extend(history[start..].iter().cloned());
    if let Some((query, context)) = search {
        messages.push(store::Message {
            role: "assistant".to_string(),
            content: format!("SEARCH: {query}"),
            ts: 0,
        });
        messages.push(store::Message {
            role: "system".to_string(),
            content: context.to_string(),
            ts: 0,
        });
    }
    messages
}

/// Does the user explicitly ask for a web search in this transcript?
/// ("search the web", "look it up", "google …".) When they do, the turn
/// searches directly instead of trusting the model to choose — the live
/// failure was a model that disclaimed internet access and answered
/// from memory at length. Returns the transcript as the query (search
/// engines cope fine with a natural-language query).
/// The instruction appended when the user explicitly asked for a web
/// search: the model formulates ONE short query sentence itself and
/// calls the tool with it — never the raw transcript as the query.
fn explicit_search_instruction(transcript: &str) -> Option<store::Message> {
    explicit_search_query(transcript)?;
    Some(store::Message {
        role: "user".to_string(),
        content: "[Instruction] The user asked you to search the web. Call the \
                  search tool now with ONE short search query sentence that \
                  captures exactly what they want to know, and nothing else."
            .to_string(),
        ts: 0,
    })
}

fn explicit_search_query(transcript: &str) -> Option<String> {
    const TRIGGERS: &[&str] = &[
        "search the web",
        "search online",
        "search the internet",
        "look it up",
        "look up",
        "google",
        "search for",
        "search about",
        "check online",
        "check the web",
        "browse the web",
        "on the internet",
        "from the internet",
        "web search",
        "find out",
    ];
    let lower = transcript.to_ascii_lowercase();
    if TRIGGERS.iter().any(|t| lower.contains(t)) {
        Some(transcript.trim().to_string())
    } else {
        None
    }
}

/// Look `query` up and build the context message for the follow-up
/// prompt: the top results' titles+snippets plus the first page's text,
/// AI-overview style — several sources, synthesized into a short answer.
/// Returns the system-role context the model answers from.
async fn lookup_context(
    query: &str,
    sig_tx: &tokio::sync::mpsc::UnboundedSender<Signal>,
) -> String {
    let context = match crate::search::search_web(query, Some(3)).await {
        Ok(response) if !response.results.is_empty() => {
            // Same stage flow as the tool loop: results, the picked top
            // page, then the finished context as the merged notes.
            let _ = sig_tx.send(Signal::SearchResults {
                query: query.to_string(),
                results: response.results.clone(),
            });
            let mut sources = String::new();
            for result in response.results.iter().take(3) {
                sources.push_str(&format!(
                    "- {} ({}): {}\n",
                    result.title, result.url, result.snippet
                ));
            }
            let _ = sig_tx.send(Signal::SearchPicked(vec![1]));
            // The top page's readable text, capped (fetch_page_text
            // already caps at 40k with a marker; take the first 4k
            // chars — room alongside the system prompt and history).
            let page_text = match crate::search::fetch_page_text(&response.results[0].url).await {
                Ok(page) => {
                    let _ = sig_tx.send(Signal::SearchPage {
                        index: 1,
                        title: page.title.clone(),
                        url: page.url.clone(),
                        text: page.text.clone(),
                        embed_refused: page.embed_refused,
                    });
                    page.text.chars().take(4000).collect::<String>()
                }
                Err(_) => String::new(),
            };
            format!(
                "I looked up \"{query}\". Top results:\n{sources}\
                 Top page excerpt:\n{page_text}\n\n\
                 Answer the user's question now, based on these sources, in plain \
                 spoken sentences. Do not reply with SEARCH: again. If the sources \
                 don't help, say so plainly."
            )
        }
        Ok(_) => search_context_empty(query),
        Err(e) => search_context_failed(query, &e.to_string()),
    };
    let _ = sig_tx.send(Signal::SearchInfo(context.clone()));
    let _ = sig_tx.send(Signal::SearchNotes(context.clone()));
    context
}

/// Cap a voice reply's length at the engine level — the backstop that
/// bounds a ramble whatever the prompt says (the prompt no longer
/// carries brevity rules; the user trimmed them, 2027-01-01).
/// The default voice reply budget. Reasoning tokens (`reasoning_content`)
/// count against `max_tokens`, and a post-tool round can spend hundreds
/// thinking before it answers — the original 240 cap starved exactly
/// those rounds into empty replies (live bug: search+read succeeded,
/// the final stream produced 0 chars, turn died, back to Standby).
/// 768 leaves room to think and answer while still bounding a ramble;
/// the prompt does the brevity work, this is only the backstop.
const VOICE_MAX_TOKENS: u64 = 768;
/// The one empty-reply retry budget (see the turn loop).
const EMPTY_RETRY_MAX_TOKENS: u64 = 2048;

fn cap_voice_length(body: &mut serde_json::Value) {
    cap_tokens(body, VOICE_MAX_TOKENS);
}

fn cap_tokens(body: &mut serde_json::Value, max: u64) {
    if let Some(object) = body.as_object_mut() {
        object.insert("max_tokens".to_string(), serde_json::json!(max));
    }
}

/* ============================================================
Tools — the registry the model calls.

Two calling conventions, one execution path:
- Native JSON tool calls (`delta.tool_calls`) when the model's
  template supports them (LFM3-VL verified live, 2027-01-01).
- The marker fallback `!!!name(args)!!!` for models that can't —
  a reply consisting of exactly one call, held back from speech by
  ToolCallGate until the stream ends.
`search(query, max_results)` returns an indexed result list; the
model then picks numbers and `read([indices])` fetches those pages
and condenses them in a SEPARATE ephemeral conversation (never
persisted) whose dense notes become the read tool's result.
New tools join TOOL_DEFS + execute_tool; nothing else changes.
============================================================ */

/// One tool the model can call, parsed from either convention.
#[derive(Debug, Clone, PartialEq)]
enum ToolCall {
    Search { query: String, max_results: usize },
    Read { indices: Vec<usize> },
    Unknown { name: String },
}

/// Per-turn tool state: the last search's results, by index — what
/// `read` refers to. Lives only for one turn.
#[derive(Default)]
struct ToolState {
    last_results: Vec<crate::search::SearchResult>,
}

/// OpenAI-style tool definitions for the native path (probed: LFM3-VL
/// emits proper `tool_calls` with these, finish_reason "tool_calls").
/// One registered tool: its name, its (deliberately tiny) description,
/// and its flat-primitive parameter schema. This table is the single
/// source for the native `tools` payload; adding a tool is a spec
/// row here + a `ToolCall` variant + an `execute_tool` arm + parsers
/// in `tool_call_from_native` / `parse_marker_call`.
///
/// Sizing rules for a 1.9B model (enforced by tests where cheap):
/// description under 15 words, parameters flat primitives only
/// (string / integer / number / boolean / enum — no nested objects,
/// no arrays), and compact single-line results so tool outputs don't
/// blow the context window.
struct ToolSpec {
    name: &'static str,
    description: &'static str,
    parameters: fn() -> serde_json::Value,
}

fn search_parameters() -> serde_json::Value {
    serde_json::json!({"type": "object", "properties": {
        "query": {"type": "string", "description": "Search query"},
        "max_results": {"type": "integer", "description": "Result count, default 4"}
    }, "required": ["query"]})
}

fn read_parameters() -> serde_json::Value {
    serde_json::json!({"type": "object", "properties": {
        "results": {"type": "string", "description": "Result numbers, comma-separated, e.g. 1,3"}
    }, "required": ["results"]})
}

const TOOL_REGISTRY: &[ToolSpec] = &[
    ToolSpec {
        name: "search",
        description: "Search the web; returns numbered results with URLs and snippets.",
        parameters: search_parameters,
    },
    ToolSpec {
        name: "read",
        description: "Read picked search results; returns dense notes with all details.",
        parameters: read_parameters,
    },
];

fn tool_spec(name: &str) -> Option<&'static ToolSpec> {
    TOOL_REGISTRY.iter().find(|spec| spec.name == name)
}

/// The OpenAI `tools` payload, generated from the registry so the
/// schema the model sees can never drift from what execution accepts.
fn native_tool_defs() -> serde_json::Value {
    serde_json::json!(TOOL_REGISTRY
        .iter()
        .map(|spec| {
            serde_json::json!({
                "type": "function",
                "function": {
                    "name": spec.name,
                    "description": spec.description,
                    "parameters": (spec.parameters)()
                }
            })
        })
        .collect::<Vec<_>>())
}

/// Models verified to emit native tool calls. Others use the marker
/// fallback alone (their prompt teaches the syntax either way, and the
/// gate handles both).
fn native_tools_supported(model: &str) -> bool {
    model == "lfm3vl"
}

fn tool_call_from_native(call: &inference::CompletedToolCall) -> ToolCall {
    // Registry is the authority: a name that isn't registered is an
    // Unknown call (its result tells the model what exists).
    if tool_spec(&call.name).is_none() {
        return ToolCall::Unknown {
            name: call.name.clone(),
        };
    }
    let args: serde_json::Value =
        serde_json::from_str(&call.arguments).unwrap_or(serde_json::Value::Null);
    match call.name.as_str() {
        "search" => ToolCall::Search {
            query: args["query"].as_str().unwrap_or_default().to_string(),
            max_results: args["max_results"]
                .as_u64()
                .map(|n| (n as usize).clamp(1, 8))
                .unwrap_or(4),
        },
        "read" => ToolCall::Read {
            indices: read_indices_from(&args),
        },
        other => ToolCall::Unknown {
            name: other.to_string(),
        },
    }
}

/// Does this reply look like the model *simulating* tool output
/// (invented `[Tool result]` / `<result>` blocks) instead of calling?
/// Such text must never be spoken or persisted — the loop discards it
/// and retries with a correction, or fails the turn plainly.
fn looks_like_fake_tool_output(text: &str) -> bool {
    let lower = text.trim_start().to_ascii_lowercase();
    lower.starts_with("[tool result]") || lower.starts_with("<result>") || text.contains("<result>")
}

/// Result numbers from a native `read` call's arguments, in every shape
/// templates actually emit: the flat string schema ("1,3"), an array
/// under either key, or a bare number. Anything else is empty — and an
/// empty read must explain itself (see execute_tool), never loop.
fn read_indices_from(args: &serde_json::Value) -> Vec<usize> {
    fn ints(value: &serde_json::Value) -> Vec<usize> {
        match value {
            serde_json::Value::String(text) => collect_ints(text),
            serde_json::Value::Array(items) => items
                .iter()
                .filter_map(|item| item.as_u64().map(|n| n as usize))
                .collect(),
            serde_json::Value::Number(number) => number
                .as_u64()
                .map(|n| vec![n as usize])
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }
    let mut indices = ints(&args["results"]);
    if indices.is_empty() {
        indices = ints(&args["indices"]);
    }
    if indices.is_empty() {
        indices = ints(&args["index"]);
    }
    indices
}

/// Parse a complete reply as a tool call: the marker form
/// `!!!search("query", 4)!!!` / `!!!read([1, 2])!!!`, or the legacy
/// `SEARCH: query` line. `None` = ordinary answer text.
fn parse_tool_call(text: &str) -> Option<ToolCall> {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("!!!") {
        let inner = rest.strip_suffix("!!!").unwrap_or(rest);
        return parse_marker_call(inner);
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("search:") {
        let query = trimmed[trimmed.len() - rest.len()..]
            .split('\n')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        if query.is_empty() {
            return None;
        }
        return Some(ToolCall::Search {
            query,
            max_results: 4,
        });
    }
    None
}

fn parse_marker_call(inner: &str) -> Option<ToolCall> {
    let inner = inner.trim();
    if let Some(rest) = inner.strip_prefix("search") {
        // The name must end at a call boundary, not run into a word.
        if !rest.starts_with(|c: char| c == '(' || c.is_whitespace()) {
            return None;
        }
        let open = rest.find('"')?;
        let after_open = &rest[open + 1..];
        let mut close = None;
        let mut chars = after_open.char_indices();
        while let Some((index, ch)) = chars.next() {
            if ch == '\\' {
                chars.next();
                continue;
            }
            if ch == '"' {
                close = Some(index);
                break;
            }
        }
        let close = close?;
        let query = after_open[..close].trim().to_string();
        if query.is_empty() {
            return None;
        }
        let max_results = first_int(&after_open[close + 1..])
            .map(|n| n.clamp(1, 8))
            .unwrap_or(4);
        return Some(ToolCall::Search { query, max_results });
    }
    if let Some(rest) = inner.strip_prefix("read") {
        if !rest.starts_with(|c: char| c == '(' || c.is_whitespace()) {
            return None;
        }
        let indices = collect_ints(rest);
        if indices.is_empty() {
            return None;
        }
        return Some(ToolCall::Read { indices });
    }
    None
}

fn first_int(text: &str) -> Option<usize> {
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let run: String = text[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    run.parse().ok()
}

fn collect_ints(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            current.push(ch);
        } else if !current.is_empty() {
            if let Ok(n) = current.parse::<usize>() {
                out.push(n);
            }
            current.clear();
        }
    }
    if !current.is_empty() {
        if let Ok(n) = current.parse::<usize>() {
            out.push(n);
        }
    }
    out
}

/// Holds answer tokens back from speech while a reply might still turn
/// out to be a tool call: forwards nothing until the text diverges from
/// a call prefix (`!!!` / legacy `SEARCH:`), then releases everything
/// buffered. A reply that ends still-held is a tool call — `finish`
/// hands it to the loop, never to the speaker.
struct ToolCallGate {
    held: String,
    decided: bool,
    forward: Arc<dyn Fn(String) + Send + Sync>,
}

impl ToolCallGate {
    fn new(forward: Arc<dyn Fn(String) + Send + Sync>) -> Self {
        Self {
            held: String::new(),
            decided: false,
            forward,
        }
    }

    fn push(&mut self, delta: &str) {
        if self.decided {
            (self.forward)(delta.to_string());
            return;
        }
        self.held.push_str(delta);
        let trimmed = self.held.trim_start();
        if trimmed.is_empty() {
            return;
        }
        // Still possibly a call — including a streamed PREFIX of the
        // marker ("!" / "!!" before the third bang arrives, or a partial
        // "sear" on its way to "search:"). Fake tool output is held too:
        // a model simulating "[Tool result] <result>…" instead of
        // calling must never reach speech (live bug: invented result
        // lists read aloud sentence by sentence).
        let lower = trimmed.to_ascii_lowercase();
        if trimmed.starts_with("!!!")
            || "!!!".starts_with(trimmed)
            || lower.starts_with("search:")
            || "search:".starts_with(&lower)
            || lower.starts_with("[tool result]")
            || "[tool result]".starts_with(&lower)
            || trimmed.starts_with("<result>")
            || "<result>".starts_with(trimmed)
        {
            return;
        }
        self.decided = true;
        let held = std::mem::take(&mut self.held);
        (self.forward)(held);
    }

    /// At stream end: the parsed call + its raw text, when the reply
    /// stayed held (a call-only reply). `None` for ordinary answers.
    fn finish(&mut self) -> Option<(ToolCall, String)> {
        if self.decided {
            return None;
        }
        let raw = self.held.trim().to_string();
        parse_tool_call(&raw).map(|call| (call, raw))
    }
}

/// How a detected call was made: native JSON (keeps its id for the
/// tool-result linkage) or the marker fallback (raw text).
enum PendingKind {
    Native(inference::CompletedToolCall),
    Marker(String),
}

impl PendingKind {
    fn tool_call_id(&self) -> Option<String> {
        match self {
            PendingKind::Native(call) => Some(call.id.clone()),
            PendingKind::Marker(_) => None,
        }
    }
}

/// The assistant-side history entry for a call, in the shape the next
/// request needs: OpenAI `tool_calls` for native, the raw marker text
/// for the fallback.
fn assistant_call_json(kind: &PendingKind) -> serde_json::Value {
    match kind {
        PendingKind::Native(call) => serde_json::json!({
            "role": "assistant",
            "content": null,
            "tool_calls": [{
                "id": call.id,
                "type": "function",
                "function": {"name": call.name, "arguments": call.arguments}
            }]
        }),
        PendingKind::Marker(raw) => serde_json::json!({
            "role": "assistant",
            "content": raw
        }),
    }
}

/// The tool result fed back into the loop: a proper `tool` message for
/// native calls, a bracketed user turn for the marker fallback (whose
/// templates have no tool role to render).
fn tool_result_json(native: bool, result: &str, tool_call_id: Option<String>) -> serde_json::Value {
    if native {
        if let Some(id) = tool_call_id {
            return serde_json::json!({
                "role": "tool",
                "tool_call_id": id,
                "content": result
            });
        }
    }
    serde_json::json!({
        "role": "user",
        "content": format!("[Tool result]\n{result}")
    })
}

/// Execute one tool call for the loop. `search` stores its results in
/// the turn's ToolState; `read` fetches the picked pages and condenses
/// them in a separate ephemeral conversation (never persisted).
async fn execute_tool(
    call: &ToolCall,
    tool_state: &mut ToolState,
    state: &State<'_, crate::AppState>,
    model: &str,
    cancel: &AtomicBool,
    sig_tx: &tokio::sync::mpsc::UnboundedSender<Signal>,
) -> String {
    match call {
        ToolCall::Search { query, max_results } => {
            let _ = sig_tx.send(Signal::Searching(query.clone()));
            let out = match crate::search::search_web(query, Some((*max_results).clamp(1, 8))).await
            {
                Ok(response) => {
                    tool_state.last_results = response.results.clone();
                    // The stage pane's split view: results up top, and
                    // the exact text handed to the model below.
                    let _ = sig_tx.send(Signal::SearchResults {
                        query: query.clone(),
                        results: tool_state.last_results.clone(),
                    });
                    if tool_state.last_results.is_empty() {
                        format!("No web results found for \"{query}\".")
                    } else {
                        // Compact one-line results: index, title, snippet,
                        // URL — the 1.9B model's context budget matters.
                        let mut out = format!("Results for \"{query}\":\n");
                        for (index, result) in tool_state.last_results.iter().enumerate() {
                            out.push_str(&format!(
                                "[{}] {} | {} | {}\n",
                                index + 1,
                                result.title,
                                result.snippet,
                                result.url
                            ));
                        }
                        out.push_str(
                            "Call read with result numbers for full pages, \
                             or answer directly if snippets suffice.",
                        );
                        out
                    }
                }
                Err(e) => format!("The search didn't work: {e}"),
            };
            let _ = sig_tx.send(Signal::SearchInfo(out.clone()));
            out
        }
        ToolCall::Read { indices } => {
            // Not a new search: the model picked from the results already
            // on stage. The pane marks its picks and follows the pages.
            let _ = sig_tx.send(Signal::SearchPicked(indices.clone()));
            if tool_state.last_results.is_empty() {
                return "No search results to read yet — call search first.".to_string();
            }
            if indices.is_empty() {
                return format!(
                    "Read needs result numbers (e.g. results=1,3). Valid now: 1..={}.",
                    tool_state.last_results.len()
                );
            }
            let mut pages: Vec<(usize, String, String, String)> = Vec::new();
            let mut notes: Vec<String> = Vec::new();
            for index in indices {
                match tool_state.last_results.get(index.saturating_sub(1)) {
                    Some(result) => match crate::search::fetch_page_text(&result.url).await {
                        Ok(page) => {
                            // Each page lands on stage the moment it is
                            // fetched, before condensation even starts.
                            let _ = sig_tx.send(Signal::SearchPage {
                                index: *index,
                                title: page.title.clone(),
                                url: page.url.clone(),
                                text: page.text.clone(),
                                embed_refused: page.embed_refused,
                            });
                            pages.push((*index, page.title, page.url.clone(), page.text));
                        }
                        Err(e) => {
                            notes.push(format!("[{index}] couldn't open {}: {e}", result.url))
                        }
                    },
                    None => notes.push(format!(
                        "[{index}] no such result (valid: 1..={})",
                        tool_state.last_results.len()
                    )),
                }
            }
            if pages.is_empty() {
                return format!("None of those pages could be read.\n{}", notes.join("\n"));
            }
            let condensed = condense_pages(state, model, cancel, &pages, sig_tx).await;
            // What the read result is about to carry to the main thread —
            // the stage merges into exactly this text.
            let _ = sig_tx.send(Signal::SearchNotes(condensed.clone()));
            let mut out = format!(
                "Notes condensed from the pages you picked:\n{condensed}\n\
                 Now answer the user directly in a short spoken reply using these \
                 notes. Only call another tool if essential."
            );
            if !notes.is_empty() {
                out.push_str(&format!(
                    "\n\nPages that couldn't be read:\n{}",
                    notes.join("\n")
                ));
            }
            out
        }
        ToolCall::Unknown { name } => {
            let available = TOOL_REGISTRY
                .iter()
                .map(|spec| spec.name)
                .collect::<Vec<_>>()
                .join(", ");
            format!("Unknown tool '{name}'. Available tools: {available}.")
        }
    }
}

/// The separate, ephemeral condensation conversation: the picked pages
/// go to the model with one job — keep every detail, lose only the
/// bulk. Nothing here is persisted; the conversation is discarded the
/// moment the notes come back. Falls back to raw excerpts when the
/// condensation request fails or comes back empty.
async fn condense_pages(
    state: &State<'_, crate::AppState>,
    model: &str,
    cancel: &AtomicBool,
    pages: &[(usize, String, String, String)],
    sig_tx: &tokio::sync::mpsc::UnboundedSender<Signal>,
) -> String {
    const CONDENSE_PROMPT: &str = "You condense web pages for another AI assistant. \
Keep EVERY fact, name, number, date, price and detail from the pages. \
Remove filler, repetition and navigation boilerplate only. \
Write dense notes that are shorter than the source but lose nothing important. \
Organize the notes by page number. Plain text, no preamble.";

    let fallback = || {
        pages
            .iter()
            .map(|(index, title, url, text)| {
                let excerpt: String = text.chars().take(1500).collect();
                format!("=== Page [{index}] {title} ({url}) ===\n{excerpt}")
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    };

    let port = match crate::engine_port_for(model, state).await {
        Ok(port) => port,
        Err(_) => return fallback(),
    };
    let joined = pages
        .iter()
        .map(|(index, title, url, text)| {
            let body: String = text.chars().take(6000).collect();
            format!("=== Page [{index}] {title} ({url}) ===\n{body}")
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let messages = vec![
        store::Message {
            role: "system".to_string(),
            content: CONDENSE_PROMPT.to_string(),
            ts: 0,
        },
        store::Message {
            role: "user".to_string(),
            content: joined,
            ts: 0,
        },
    ];
    // The budget lives in Advanced settings (5k–18k, default 7k) and is
    // read fresh for every condense pass, so a change applies on the
    // very next search. It must cover BOTH the model's reasoning
    // (`reasoning_content` counts against `max_tokens`) and the dense
    // notes it writes.
    let budget = state
        .store
        .read_config()
        .map(|config| config.condense_budget())
        .unwrap_or(store::CONDENSE_MAX_TOKENS_DEFAULT) as u64;
    let mut body = inference::chat_request(model, &messages);
    cap_tokens(&mut body, budget);
    // Streamed like a normal turn (telemetry included) — the deltas go
    // to the stage's condensation view instead of to speech. The
    // conversation's own reasoning tokens ride along too: the stage
    // shows them muted above the notes, so the user watches the
    // condense model think before it writes.
    let sig = sig_tx.clone();
    let on_delta: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |text: String| {
        let _ = sig.send(Signal::SearchCondensingDelta {
            text,
            reasoning: false,
        });
    });
    let sig = sig_tx.clone();
    let on_reasoning: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |text: String| {
        let _ = sig.send(Signal::SearchCondensingDelta {
            text,
            reasoning: true,
        });
    });
    match stream_with_deltas(port, &body, cancel, &on_delta, &on_reasoning, state).await {
        Ok(streamed) if !streamed.cancelled && !streamed.text.trim().is_empty() => streamed.text,
        _ => fallback(),
    }
}

fn search_context_failed(query: &str, error: &str) -> String {
    format!(
        "I tried to look up \"{query}\" but the search didn't work out: {error}. \
         Answer from what you know if you can, and say plainly if you couldn't look it up. \
         Do not reply with SEARCH: again."
    )
}

fn search_context_empty(query: &str) -> String {
    format!(
        "I looked up \"{query}\" but found no results. Say plainly that you couldn't find \
         anything, and answer from what you know if you can. Do not reply with SEARCH: again."
    )
}

/// The reasoning sink for a production turn: reasoning tokens go straight
/// to the signal channel, where the runner shows them on the stage. They
/// never reach the core — the splitter, the SEARCH protocol, and speech
/// only ever see the answer.
fn reasoning_sink(
    sig_tx: &tokio::sync::mpsc::UnboundedSender<Signal>,
) -> Arc<dyn Fn(String) + Send + Sync> {
    let sig = sig_tx.clone();
    Arc::new(move |text: String| {
        let _ = sig.send(Signal::ReasoningDelta(text));
    })
}

/// Stream one chat request, forwarding every delta to `on_delta` through
/// a loopback channel (and every reasoning token to `on_reasoning`), and
/// file the real measurements in the dashboard history (voice turns are
/// real requests — the dashboard stays honest).
async fn stream_with_deltas(
    port: u16,
    body: &serde_json::Value,
    cancel: &AtomicBool,
    on_delta: &Arc<dyn Fn(String) + Send + Sync>,
    on_reasoning: &Arc<dyn Fn(String) + Send + Sync>,
    state: &State<'_, crate::AppState>,
) -> Result<inference::StreamedReply, String> {
    let sink = on_delta.clone();
    let channel = Channel::new(move |body: tauri::ipc::InvokeResponseBody| {
        // The loopback channel delivers the serialized payload: a
        // `Channel<String>` send arrives as JSON-encoded text.
        if let tauri::ipc::InvokeResponseBody::Json(text) = body {
            if let Ok(delta) = serde_json::from_str::<String>(&text) {
                sink(delta);
            }
        }
        Ok(())
    });
    let reasoning = on_reasoning.clone();
    let mut reasoning_cb = move |text: String| reasoning(text);
    let timer = telemetry::RequestTimer::start();
    let streamed = match inference::stream_chat_with_reasoning(
        port,
        body,
        &Some(channel),
        &mut reasoning_cb,
        cancel,
    )
    .await
    {
        Ok(streamed) => streamed,
        Err(e) => {
            eprintln!("turn: failed: {e}");
            let record = timer.finished_err(&e);
            state.record_request(record);
            return Err(e);
        }
    };
    eprintln!(
        "turn: streamed {} chars (ttft {:?}, cancelled {})",
        streamed.text.chars().count(),
        streamed.ttft_ms,
        streamed.cancelled
    );
    let record = timer.finished_ok(
        streamed.ttft_ms,
        streamed.tokens,
        streamed.text.chars().count(),
    );
    state.record_request(record);
    Ok(streamed)
}

/// The production speech sink: sentences go to the existing native
/// playback worker (the one `speak_voice` uses), and each sentence's
/// `VoiceEvent` stream is watched for its `finished` — the on_done fires
/// at the audible end, and `rms` feeds the stage orb.
struct NativeTts {
    voice: String,
    volume: f32,
    sig_tx: tokio::sync::mpsc::UnboundedSender<Signal>,
}

impl SpeechSink for NativeTts {
    fn speak(&self, _id: u64, sentence: &str, on_done: Arc<dyn Fn(TtsOutcome) + Send + Sync>) {
        // Belt and braces (the core already filters): wordless text
        // fails synthesis with "nothing to synthesize" — report this
        // sentence done instead of letting it reach the worker.
        if sentence.trim().is_empty() {
            on_done(TtsOutcome::Finished);
            return;
        }
        let tx = match super::voice_worker_tx() {
            Ok(tx) => tx,
            Err(e) => {
                on_done(TtsOutcome::Failed(e));
                return;
            }
        };
        let sig = self.sig_tx.clone();
        let sink = on_done.clone();
        let events = Channel::new(move |body: tauri::ipc::InvokeResponseBody| {
            // The worker's `Channel<VoiceEvent>` delivers the serialized
            // event: JSON text on the Json arm, raw bytes if a host ever
            // hands them over directly.
            let value = match body {
                tauri::ipc::InvokeResponseBody::Json(text) => {
                    serde_json::from_str(&text).unwrap_or(serde_json::Value::Null)
                }
                tauri::ipc::InvokeResponseBody::Raw(bytes) => {
                    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
                }
            };
            match value.get("event").and_then(serde_json::Value::as_str) {
                Some("rms") => {
                    if let Some(v) = value.get("value").and_then(serde_json::Value::as_f64) {
                        let _ = sig.send(Signal::Rms(v as f32));
                    }
                }
                Some("finished") => {
                    let stopped = value
                        .get("stopped")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false);
                    let error = value
                        .get("error")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string);
                    let outcome = match error {
                        Some(message) => TtsOutcome::Failed(message),
                        None if stopped => TtsOutcome::Stopped,
                        None => TtsOutcome::Finished,
                    };
                    eprintln!("tts: sentence ended ({outcome:?})");
                    sink(outcome);
                }
                _ => {}
            }
            Ok(())
        });
        let _ = tx.send(super::VoiceCmd::Speak {
            text: sentence.to_string(),
            voice: self.voice.clone(),
            volume: self.volume.clamp(0.0, 1.0),
            events,
        });
    }

    fn stop(&self) {
        if let Some(Ok(tx)) = super::VOICE_TX.get() {
            let _ = tx.send(super::VoiceCmd::Stop);
        }
    }
}

/* ============================================================
Tests — the whole conversation logic, offline (plan §9).
============================================================ */

#[cfg(test)]
mod tests {
    use super::*;

    /* ---- helpers ---- */

    const CHUNK: usize = capture::FRAME_SAMPLES; // 1280 samples = 80 ms

    fn loud_samples() -> Vec<f32> {
        vec![0.5; CHUNK] // RMS 0.5 — comfortably "speech"
    }

    fn quiet_samples() -> Vec<f32> {
        vec![0.0; CHUNK]
    }

    fn word(text: &str) -> SpokenWord {
        SpokenWord {
            text: text.to_string(),
            start: 0.0,
            end: 0.1,
        }
    }

    fn commit(words: &[&str]) -> Recognized {
        Recognized::Committed(words.iter().map(|w| word(w)).collect())
    }

    fn partial(open: &[&str], tail: &[&str]) -> Recognized {
        Recognized::Partial {
            open: open.iter().map(|w| word(w)).collect(),
            tail: tail.iter().map(|w| word(w)).collect(),
        }
    }

    fn eou(p: f32) -> Recognized {
        Recognized::EndOfTurn { at: 1.0, p }
    }

    fn emitted(actions: &[AgentAction]) -> Vec<&VoiceAgentEvent> {
        actions
            .iter()
            .filter_map(|a| match a {
                AgentAction::Emit(e) => Some(e),
                _ => None,
            })
            .collect()
    }

    fn has_speaks(actions: &[AgentAction]) -> Vec<(u64, String)> {
        actions
            .iter()
            .filter_map(|a| match a {
                AgentAction::Speak { id, sentence } => Some((*id, sentence.clone())),
                _ => None,
            })
            .collect()
    }

    fn wake(core: &mut AgentCore) -> Vec<AgentAction> {
        let actions = core.on_wake(0.9);
        assert_eq!(core.state(), VoiceState::Listening);
        actions
    }

    /// Speak loud audio until the gate sees speech, then run the turn to
    /// the Thinking state. Returns the core in Thinking.
    fn to_thinking(core: &mut AgentCore, transcript_words: &[&str]) -> Vec<AgentAction> {
        let mut actions = wake(core);
        actions.extend(core.feed_audio(&loud_samples()));
        actions.extend(core.on_recognized(vec![commit(transcript_words)]));
        // Settle past COMMIT_SETTLE with silence.
        for _ in 0..20 {
            actions.extend(core.feed_audio(&quiet_samples()));
        }
        actions.extend(core.on_recognized(vec![])); // flush results (none)
        actions.extend(core.on_transcript_closed());
        assert_eq!(core.state(), VoiceState::Thinking);
        actions
    }

    /* ---- the wake / talk entry ---- */

    #[test]
    fn wake_opens_a_listening_episode() {
        let mut core = AgentCore::new(12);
        let actions = wake(&mut core);
        let events = emitted(&actions);
        assert!(events.iter().any(
            |e| matches!(e, VoiceAgentEvent::WakeDetected { score } if (*score - 0.9).abs() < 1e-6)
        ));
        assert!(events.iter().any(|e| matches!(
            e,
            VoiceAgentEvent::State {
                state: VoiceState::Listening
            }
        )));
        assert!(actions.contains(&AgentAction::MicGate(true)));
        assert!(actions.contains(&AgentAction::OpenTranscript));
        assert!(actions.contains(&AgentAction::WakeReset));
    }

    #[test]
    fn wake_is_ignored_while_busy() {
        let mut core = AgentCore::new(12);
        wake(&mut core);
        assert!(core.on_wake(0.95).is_empty()); // already Listening
                                                // In Thinking / Speaking a wake must never open a second session.
        to_thinking(&mut core, &["hello"]);
        assert!(core.on_wake(0.95).is_empty());
    }

    #[test]
    fn talk_button_wakes_without_an_event() {
        let mut core = AgentCore::new(12);
        let actions = core.on_talk();
        assert_eq!(core.state(), VoiceState::Listening);
        assert!(!emitted(&actions)
            .iter()
            .any(|e| matches!(e, VoiceAgentEvent::WakeDetected { .. })));
        assert!(actions.contains(&AgentAction::OpenTranscript));
        // Talk while busy: no-op.
        assert!(core.on_talk().is_empty());
    }

    /* ---- listening: partials, commits, finalizing ---- */

    #[test]
    fn partials_stream_to_the_ui_without_duplicates() {
        let mut core = AgentCore::new(12);
        wake(&mut core);
        let actions = core.on_recognized(vec![partial(&["hello"], &["wor", "ld"])]);
        assert_eq!(
            emitted(&actions),
            vec![&VoiceAgentEvent::PartialTranscript {
                text: "hello wor ld".to_string()
            }]
        );
        // Same text again: no duplicate event.
        assert!(core
            .on_recognized(vec![partial(&["hello"], &["wor", "ld"])])
            .is_empty());
        // Changed text: new event.
        let actions = core.on_recognized(vec![partial(&["hello"], &["world"])]);
        assert_eq!(
            emitted(&actions),
            vec![&VoiceAgentEvent::PartialTranscript {
                text: "hello world".to_string()
            }]
        );
    }

    #[test]
    fn commit_settle_finalizes_the_turn() {
        let mut core = AgentCore::new(12);
        wake(&mut core);
        core.feed_audio(&loud_samples());
        core.on_recognized(vec![commit(&["Hello", "there"])]);
        // 1.2 s of silence = 15 chunks of 80 ms → the settle rule fires.
        let mut flushed = false;
        for _ in 0..16 {
            let actions = core.feed_audio(&quiet_samples());
            if actions.contains(&AgentAction::FlushTranscript) {
                flushed = true;
                break;
            }
        }
        assert!(flushed, "commit + 1.2s silence must finalize");
        // Flush results accumulate; Closed finishes the episode.
        let actions = core.on_recognized(vec![commit(&["extra"])]);
        assert!(actions.is_empty()); // finalizing: text only, no actions
        let actions = core.on_transcript_closed();
        assert_eq!(core.state(), VoiceState::Thinking);
        assert!(emitted(&actions).iter().any(|e| matches!(
            e,
            VoiceAgentEvent::FinalTranscript { text } if text == "Hello there extra"
        )));
        // The mic stays delivered into Thinking (wake detector barge-in);
        // STT consumption is what gates, routed in the runner.
        assert!(actions.contains(&AgentAction::MicGate(true)));
        assert!(matches!(
            actions.iter().find(|a| matches!(a, AgentAction::StartTurn { .. })),
            Some(AgentAction::StartTurn { transcript }) if transcript == "Hello there extra"
        ));
    }

    #[test]
    fn end_of_turn_finalizes_faster_than_the_settle_rule() {
        let mut core = AgentCore::new(12);
        wake(&mut core);
        core.feed_audio(&loud_samples());
        core.on_recognized(vec![eou(0.6), commit(&["Done"])]);
        // The model's own head says finished: 0.6 s of settle, not 1.2.
        let mut at_quiet = None;
        for i in 0..16 {
            let actions = core.feed_audio(&quiet_samples());
            if actions.contains(&AgentAction::FlushTranscript) {
                at_quiet = Some(i + 1);
                break;
            }
        }
        let chunks = at_quiet.expect("EOU must finalize the turn");
        assert!(
            chunks <= 8,
            "EOU settle should fire by ~0.6s (8 chunks), fired at {chunks}"
        );
    }

    #[test]
    fn resuming_speech_cancels_a_pending_finalize() {
        let mut core = AgentCore::new(12);
        wake(&mut core);
        core.on_recognized(vec![eou(0.6), commit(&["First sentence"])]);
        // 0.4 s of event silence — not yet the 0.6 s settle...
        for _ in 0..5 {
            core.feed_audio(&quiet_samples());
        }
        // ...the user resumes: their next words arrive as partials and
        // reset the settle clock — the stale "finished" must not cut
        // them off.
        core.on_recognized(vec![partial(&["and", "then"], &[])]);
        for _ in 0..5 {
            let actions = core.feed_audio(&quiet_samples());
            assert!(!actions.contains(&AgentAction::FlushTranscript));
        }
        assert_eq!(core.state(), VoiceState::Listening);
    }

    #[test]
    fn speech_that_never_commits_flushes_and_may_stay_listening() {
        let mut core = AgentCore::new(12);
        wake(&mut core);
        // The streaming pass decodes a word but nothing ever commits
        // (a hum, a stray sound): the flush backstop must still fire.
        core.on_recognized(vec![partial(&["um"], &[])]);
        let mut flushed = false;
        for _ in 0..30 {
            let actions = core.feed_audio(&quiet_samples());
            if actions.contains(&AgentAction::FlushTranscript) {
                flushed = true;
                break;
            }
        }
        assert!(
            flushed,
            "2s of event silence after speech must flush the open text"
        );
        // The flush produced nothing: stay Listening, fresh gate.
        core.on_recognized(vec![]);
        let actions = core.on_transcript_closed();
        assert!(actions.is_empty());
        assert_eq!(core.state(), VoiceState::Listening);
        // And a new utterance can still work afterwards.
        core.on_recognized(vec![commit(&["Now it commits"])]);
        for _ in 0..20 {
            core.feed_audio(&quiet_samples());
        }
        core.on_transcript_closed();
        assert_eq!(core.state(), VoiceState::Thinking);
    }

    #[test]
    fn total_silence_returns_to_standby() {
        let mut core = AgentCore::new(12);
        wake(&mut core);
        // 12 s of nothing = 150 chunks of 80 ms.
        let mut stood_by = false;
        for _ in 0..160 {
            let actions = core.feed_audio(&quiet_samples());
            if emitted(&actions).iter().any(|e| {
                matches!(
                    e,
                    VoiceAgentEvent::State {
                        state: VoiceState::Standby
                    }
                )
            }) {
                stood_by = true;
                break;
            }
        }
        assert!(stood_by, "12s of silence must return to Standby");
        assert_eq!(core.state(), VoiceState::Standby);
    }

    /* ---- the full loop ---- */

    #[test]
    fn a_full_conversation_lap_works() {
        let mut core = AgentCore::new(12);
        let mut actions = to_thinking(&mut core, &["Hello", "there"]);

        // The model streams a two-sentence reply.
        actions.extend(core.on_reply_delta("Hello! "));
        actions.extend(core.on_reply_delta("How are you?"));
        let speaks = has_speaks(&actions);
        assert_eq!(speaks.len(), 2);
        assert_eq!(speaks[0].1, "Hello!");
        assert_eq!(speaks[1].1, "How are you?");
        assert!(emitted(&actions).iter().any(|e| matches!(
            e,
            VoiceAgentEvent::State {
                state: VoiceState::Speaking
            }
        )));
        assert_eq!(core.state(), VoiceState::Speaking);

        // The stream ends: text complete, audio pending.
        let actions = core.on_reply_done(Ok("Hello! How are you?".to_string()));
        assert!(emitted(&actions)
            .iter()
            .any(|e| matches!(e, VoiceAgentEvent::ReplyDone {})));

        // Sentence one finishes: still Speaking (one outstanding).
        let actions = core.on_tts_done(speaks[0].0, TtsOutcome::Finished);
        assert!(actions.is_empty());
        assert_eq!(core.state(), VoiceState::Speaking);

        // Sentence two finishes: the conversation continues — Listening
        // again, mic open, fresh session, no wake word needed.
        let actions = core.on_tts_done(speaks[1].0, TtsOutcome::Finished);
        assert_eq!(core.state(), VoiceState::Listening);
        assert!(actions.contains(&AgentAction::MicGate(true)));
        assert!(actions.contains(&AgentAction::OpenTranscript));
        assert!(actions.contains(&AgentAction::WakeReset));
    }

    #[test]
    fn a_follow_up_turn_works_without_a_new_wake() {
        let mut core = AgentCore::new(12);
        to_thinking(&mut core, &["first"]);
        // Finish the first lap.
        let actions = core.on_reply_delta("Sure.");
        let speaks = has_speaks(&actions);
        core.on_reply_done(Ok("Sure.".to_string()));
        let _actions = core.on_tts_done(speaks[0].0, TtsOutcome::Finished);
        // Back in Listening — the conversation continues with no wake
        // word, and a wake now would be ignored.
        assert_eq!(core.state(), VoiceState::Listening);
        assert!(core.on_wake(0.9).is_empty());
        // The follow-up episode opens behind the speaker-tail shield:
        // the first moments are dropped, then the utterance flows.
        for _ in 0..EAR_OPEN_CHUNKS {
            assert!(core.feed_audio(&loud_samples()).is_empty());
        }
        core.feed_audio(&loud_samples());
        core.on_recognized(vec![commit(&["and", "again"])]);
        for _ in 0..20 {
            core.feed_audio(&quiet_samples());
        }
        core.on_transcript_closed();
        assert_eq!(core.state(), VoiceState::Thinking);
    }

    #[test]
    fn the_speaker_tail_shield_drops_the_first_follow_up_chunks() {
        // The room-side half of the follow-up transition: loud chunks
        // (Jerry's own tail still ringing out of the speakers) are
        // dropped for the whole window, the gate never sees them as
        // speech, and audio flows again right after it.
        let mut core = AgentCore::new(12);
        to_thinking(&mut core, &["hi"]);
        let actions = core.on_reply_delta("Done.");
        let speaks = has_speaks(&actions);
        core.on_reply_done(Ok("Done.".to_string()));
        core.on_tts_done(speaks[0].0, TtsOutcome::Finished);
        assert_eq!(core.state(), VoiceState::Listening);
        for _ in 0..EAR_OPEN_CHUNKS {
            assert!(core.feed_audio(&loud_samples()).is_empty());
        }
        assert!(core
            .feed_audio(&loud_samples())
            .contains(&AgentAction::PushTranscript));
    }

    #[test]
    fn a_short_reply_that_finished_playing_before_the_stream_still_follows_up() {
        let mut core = AgentCore::new(12);
        to_thinking(&mut core, &["hi"]);
        // One short sentence queues, and its playback finishes BEFORE
        // the stream ends — the TtsDone comes first, and no further
        // TtsDone will ever follow the TurnDone.
        let actions = core.on_reply_delta("Sure.");
        let speaks = has_speaks(&actions);
        let actions = core.on_tts_done(speaks[0].0, TtsOutcome::Finished);
        assert!(actions.is_empty());
        assert_eq!(core.state(), VoiceState::Speaking);
        // The stream ends with nothing pending: the follow-up must
        // happen at the TurnDone, not in a TtsDone that never comes.
        // (Without this, a short reply wedged the agent in Speaking
        // until the 30 s stall guard fired it out.)
        let actions = core.on_reply_done(Ok("Sure.".to_string()));
        assert_eq!(core.state(), VoiceState::Listening);
        assert!(actions.contains(&AgentAction::OpenTranscript));
        assert!(actions.contains(&AgentAction::MicGate(true)));
    }

    #[test]
    fn the_wake_entry_has_no_speaker_tail_shield() {
        // Jerry was silent in Standby and the mic was already open — the
        // user is mid-utterance, so their first chunks must NOT be
        // dropped (that would eat the start of their sentence).
        let mut core = AgentCore::new(12);
        wake(&mut core);
        assert!(core
            .feed_audio(&loud_samples())
            .contains(&AgentAction::PushTranscript));
    }

    /* ---- the SEARCH: protocol (plan §6, option B) ---- */

    #[test]
    fn a_search_command_is_looked_up_and_answered() {
        let mut core = AgentCore::new(12);
        to_thinking(&mut core, &["weather", "please"]);

        // The model asks for a search.
        let actions = core.on_reply_delta("SEARCH: weather in paris");
        assert!(actions.is_empty()); // undecided — wait for the stream end
        let actions = core.on_reply_done(Ok("SEARCH: weather in paris".to_string()));
        assert!(emitted(&actions).iter().any(|e| matches!(
            e,
            VoiceAgentEvent::Searching { query } if query == "weather in paris"
        )));
        assert!(actions.contains(&AgentAction::Search {
            query: "weather in paris".to_string()
        }));
        assert_eq!(core.state(), VoiceState::Thinking); // still thinking

        // The second turn streams the answer — straight to speech.
        let actions = core.on_reply_delta("It's sunny in Paris, 22 degrees.");
        let speaks = has_speaks(&actions);
        assert_eq!(speaks.len(), 1);
        assert_eq!(speaks[0].1, "It's sunny in Paris, 22 degrees.");
        let actions = core.on_reply_done(Ok("It's sunny in Paris, 22 degrees.".to_string()));
        assert!(emitted(&actions)
            .iter()
            .any(|e| matches!(e, VoiceAgentEvent::ReplyDone {})));
        let _actions = core.on_tts_done(speaks[0].0, TtsOutcome::Finished);
        assert_eq!(core.state(), VoiceState::Listening);
    }

    #[test]
    fn a_second_search_marker_is_spoken_not_executed() {
        let mut core = AgentCore::new(12);
        to_thinking(&mut core, &["query"]);
        // The first reply triggers the one allowed search.
        core.on_reply_done(Ok("SEARCH: something".to_string()));
        // One search per turn: the second turn's marker is literal text,
        // spoken aloud — and no second Search action can ever appear.
        core.on_reply_delta("SEARCH: again");
        let actions = core.on_reply_done(Ok("SEARCH: again".to_string()));
        let speaks = has_speaks(&actions);
        assert_eq!(speaks.len(), 1);
        assert_eq!(speaks[0].1, "SEARCH: again");
        assert!(!actions
            .iter()
            .any(|a| matches!(a, AgentAction::Search { .. })));
        assert!(!emitted(&actions)
            .iter()
            .any(|e| matches!(e, VoiceAgentEvent::Searching { .. })));
    }

    #[test]
    fn the_marker_needs_its_colon() {
        assert_eq!(search_query("SEARCH: cats"), Some("cats".to_string()));
        assert_eq!(search_query("search:cats"), Some("cats".to_string()));
        assert_eq!(search_query(" Search:   cats  "), Some("cats".to_string()));
        // Multi-line: only the first line is the query.
        assert_eq!(
            search_query("SEARCH: cats\nbecause reasons"),
            Some("cats".to_string())
        );
        // "Searching for cats…" is prose, not a command.
        assert_eq!(search_query("Searching for cats…"), None);
        assert_eq!(search_query("It is 3 o'clock."), None);
        assert_eq!(search_query("SEARCH:"), None); // empty query
        assert_eq!(search_query(""), None);
    }

    #[test]
    fn a_normal_reply_releases_as_soon_as_it_diverges() {
        let mut core = AgentCore::new(12);
        to_thinking(&mut core, &["time"]);
        // First delta already diverges from "search:" → immediate speech.
        let actions = core.on_reply_delta("It is three o'clock.");
        let speaks = has_speaks(&actions);
        assert_eq!(speaks.len(), 1);
        assert_eq!(speaks[0].1, "It is three o'clock.");
    }

    /* ---- failure paths ---- */

    #[test]
    fn a_turn_error_returns_to_standby() {
        let mut core = AgentCore::new(12);
        to_thinking(&mut core, &["hello"]);
        let actions = core.on_reply_done(Err("The model engine stopped responding.".to_string()));
        assert!(emitted(&actions).iter().any(|e| matches!(
            e,
            VoiceAgentEvent::Error { message } if message == "The model engine stopped responding."
        )));
        assert_eq!(core.state(), VoiceState::Standby);
        assert!(actions.contains(&AgentAction::MicGate(true)));
    }

    #[test]
    fn a_failed_sentence_is_skipped_not_fatal() {
        // Live bug: one sentence failing synthesis (a punctuation-only
        // fragment) killed the whole turn — standby, cancel latched,
        // generation orphaned onto the stage. Now: report it, skip the
        // sentence, and the turn completes normally.
        let mut core = AgentCore::new(12);
        to_thinking(&mut core, &["hello"]);
        let mut speaks = has_speaks(&core.on_reply_delta("One sentence. "));
        speaks.extend(has_speaks(&core.on_reply_delta("And another.")));
        assert_eq!(speaks.len(), 2);
        core.on_reply_done(Ok("One sentence. And another.".to_string()));

        let actions = core.on_tts_done(speaks[0].0, TtsOutcome::Failed("device gone".into()));
        assert!(emitted(&actions)
            .iter()
            .any(|e| matches!(e, VoiceAgentEvent::Error { message } if message == "device gone")));
        assert_eq!(core.state(), VoiceState::Speaking, "the turn carries on");
        assert!(!actions.contains(&AgentAction::StopTts));
        assert!(!actions.contains(&AgentAction::CancelTurn));

        // The surviving sentence finishes: follow-up as usual.
        core.on_tts_done(speaks[1].0, TtsOutcome::Finished);
        assert_eq!(core.state(), VoiceState::Listening);
    }

    #[test]
    fn a_failed_last_sentence_still_follows_up() {
        let mut core = AgentCore::new(12);
        to_thinking(&mut core, &["hello"]);
        let actions = core.on_reply_delta("One sentence.");
        let speaks = has_speaks(&actions);
        core.on_reply_done(Ok("One sentence.".to_string()));
        let actions = core.on_tts_done(speaks[0].0, TtsOutcome::Failed("device gone".into()));
        assert!(emitted(&actions)
            .iter()
            .any(|e| matches!(e, VoiceAgentEvent::Error { .. })));
        assert_eq!(core.state(), VoiceState::Listening);
    }

    #[test]
    fn punctuation_only_sentences_are_never_spoken() {
        // The wordless fragment that failed synthesis live: it must be
        // filtered before it ever becomes a Speak action.
        let mut core = AgentCore::new(12);
        to_thinking(&mut core, &["hello"]);
        let actions = core.on_reply_delta("…");
        assert!(has_speaks(&actions).is_empty());
        assert_eq!(core.state(), VoiceState::Thinking);
        let actions = core.on_reply_done(Ok("…".to_string()));
        assert!(has_speaks(&actions).is_empty());
        assert_eq!(core.state(), VoiceState::Standby);
    }

    #[test]
    fn speech_queue_is_single_flight_and_in_order() {
        let mut queue = SpeechQueue::default();
        // First sentence launches immediately...
        assert_eq!(
            queue.enqueue(1, "One.".to_string()),
            Some((1, "One.".to_string()))
        );
        // ...the rest wait, in order.
        assert_eq!(queue.enqueue(2, "Two.".to_string()), None);
        assert_eq!(queue.enqueue(3, "Three.".to_string()), None);
        assert_eq!(
            queue.on_done(1),
            Some((2, "Two.".to_string())),
            "finishing must launch the next"
        );
        assert_eq!(queue.on_done(2), Some((3, "Three.".to_string())));
        assert_eq!(queue.on_done(3), None);
        // A stray/duplicate outcome launches nothing.
        assert_eq!(queue.on_done(2), None);
        assert_eq!(queue.on_done(999), None);
    }

    #[test]
    fn speech_queue_clear_drops_pending_and_reports_them() {
        let mut queue = SpeechQueue::default();
        assert!(queue.enqueue(1, "One.".to_string()).is_some());
        assert!(queue.enqueue(2, "Two.".to_string()).is_none());
        assert!(queue.enqueue(3, "Three.".to_string()).is_none());
        // Stop: pending reported dropped (the runner synthesizes their
        // Stopped outcomes); the in-flight one is not among them.
        assert_eq!(queue.clear(), vec![2, 3]);
        assert!(!queue.is_in_flight(1));
        // The real outcome for the cut in-flight sentence arrives later:
        // it must not resurrect anything.
        assert_eq!(queue.on_done(1), None);
        // And the queue is reusable for the next turn.
        assert_eq!(
            queue.enqueue(4, "Four.".to_string()),
            Some((4, "Four.".to_string()))
        );
    }

    #[test]
    fn a_reply_with_nothing_speakable_ends_the_turn() {
        let mut core = AgentCore::new(12);
        to_thinking(&mut core, &["hello"]);
        // Markdown-only output: everything strips away.
        let actions = core.on_reply_done(Ok("***".to_string()));
        assert!(emitted(&actions)
            .iter()
            .any(|e| matches!(e, VoiceAgentEvent::ReplyDone {})));
        assert!(emitted(&actions).iter().any(|e| matches!(
            e,
            VoiceAgentEvent::State {
                state: VoiceState::Standby
            }
        )));
        assert_eq!(core.state(), VoiceState::Standby);
    }

    #[test]
    fn an_empty_model_reply_ends_the_turn() {
        let mut core = AgentCore::new(12);
        to_thinking(&mut core, &["hello"]);
        let _actions = core.on_reply_done(Ok("   ".to_string()));
        assert_eq!(core.state(), VoiceState::Standby);
    }

    #[test]
    fn interrupt_while_speaking_goes_back_to_listening_behind_the_shield() {
        let mut core = AgentCore::new(12);
        to_thinking(&mut core, &["hello"]);
        core.on_reply_delta("Speaking now.");
        let actions = core.on_interrupt();
        assert_eq!(core.state(), VoiceState::Listening);
        assert!(actions.contains(&AgentAction::StopTts));
        assert!(actions.contains(&AgentAction::CancelTurn));
        assert!(actions.contains(&AgentAction::MicGate(true)));
        assert!(actions.contains(&AgentAction::OpenTranscript));
        assert!(actions.contains(&AgentAction::WakeReset));
        assert!(emitted(&actions).iter().any(|e| matches!(
            e,
            VoiceAgentEvent::State {
                state: VoiceState::Listening
            }
        )));
        // The cut speaker's tail is shielded, then audio flows.
        for _ in 0..EAR_OPEN_CHUNKS {
            assert!(core.feed_audio(&loud_samples()).is_empty());
        }
        assert!(core
            .feed_audio(&loud_samples())
            .contains(&AgentAction::PushTranscript));
        // A late TtsDone from the cut sentence is harmless in Listening.
        let _ = core.on_tts_done(1, TtsOutcome::Stopped);
        assert_eq!(core.state(), VoiceState::Listening);
    }

    #[test]
    fn interrupt_while_thinking_cancels_and_listens() {
        let mut core = AgentCore::new(12);
        to_thinking(&mut core, &["hello"]);
        let actions = core.on_interrupt();
        assert_eq!(core.state(), VoiceState::Listening);
        assert!(actions.contains(&AgentAction::CancelTurn));
        assert!(actions.contains(&AgentAction::OpenTranscript));
        // The cancelled turn's late completion is ignored.
        let actions = core.on_reply_done(Ok("too late".to_string()));
        assert!(actions.is_empty());
        assert_eq!(core.state(), VoiceState::Listening);
    }

    #[test]
    fn interrupt_while_listening_steps_back_to_standby() {
        let mut core = AgentCore::new(12);
        wake(&mut core);
        let actions = core.on_interrupt();
        assert_eq!(core.state(), VoiceState::Standby);
        assert!(actions.contains(&AgentAction::MicGate(true)));
        // In Standby there is nothing to interrupt (the frontend turns
        // the agent off itself on a second Escape).
        assert!(core.on_interrupt().is_empty());
    }

    #[test]
    fn stop_tears_down_everything() {
        let mut core = AgentCore::new(12);
        to_thinking(&mut core, &["hello"]);
        core.on_reply_delta("Speaking now.");
        let actions = core.on_stop();
        assert!(actions.contains(&AgentAction::StopTts));
        assert!(actions.contains(&AgentAction::CancelTurn));
        assert!(actions.contains(&AgentAction::MicGate(true)));
        assert!(actions.contains(&AgentAction::WakeReset));
        assert_eq!(core.state(), VoiceState::Standby);
    }

    #[test]
    fn mic_death_reports_and_stops() {
        let mut core = AgentCore::new(12);
        wake(&mut core);
        let actions = core.on_mic_died();
        assert!(emitted(&actions).iter().any(
            |e| matches!(e, VoiceAgentEvent::Error { message } if message.contains("microphone"))
        ));
        assert!(actions.contains(&AgentAction::StopTts));
        assert_eq!(core.state(), VoiceState::Standby);
    }

    #[test]
    fn the_speaking_stall_guard_reports_and_cuts() {
        let mut core = AgentCore::new(12);
        to_thinking(&mut core, &["hello"]);
        core.on_reply_delta("A very long sentence.");
        // The guard fires (the runner calls on_timeout when the sleep
        // elapses; the timing itself is InactivityTimer's job, tested
        // in state.rs).
        let actions = core.on_timeout();
        assert!(emitted(&actions).iter().any(|e| matches!(
            e,
            VoiceAgentEvent::Error { message } if message.contains("stopped responding")
        )));
        assert_eq!(core.state(), VoiceState::Standby);
        assert!(actions.contains(&AgentAction::StopTts));
        assert!(actions.contains(&AgentAction::CancelTurn));
        // Standby has nothing to time out.
        let mut core2 = AgentCore::new(12);
        assert!(core2.on_timeout().is_empty());
    }

    #[test]
    fn listening_timeout_via_the_machine_also_works() {
        let mut core = AgentCore::new(12);
        wake(&mut core);
        // on_timeout in Listening: the inactivity path (used when the
        // runner's deadline fires before any audio arrives).
        let actions = core.on_timeout();
        assert_eq!(core.state(), VoiceState::Standby);
        assert!(actions.contains(&AgentAction::MicGate(true)));
    }

    /* ---- the turn-end gate, directly ---- */

    #[test]
    fn the_gate_follows_the_recognizers_events() {
        let mut gate = TurnGate::new(Duration::from_secs(12));
        let chunk = Duration::from_millis(80);
        assert_eq!(gate.decide(), GateDecision::Keep);

        // Words decoding, nothing committed yet → keep until OPEN_SETTLE.
        gate.on_partial_words();
        for _ in 0..20 {
            gate.tick(chunk);
        }
        assert_eq!(gate.decide(), GateDecision::Keep); // 1.6s < 2.0s
        for _ in 0..5 {
            gate.tick(chunk);
        }
        assert_eq!(gate.decide(), GateDecision::Finalize); // 2.0s — flush path

        // With a commit, the settle rule is faster (1.2s).
        let mut gate = TurnGate::new(Duration::from_secs(12));
        gate.on_partial_words();
        gate.on_committed();
        for _ in 0..14 {
            gate.tick(chunk);
        }
        assert_eq!(gate.decide(), GateDecision::Keep); // 1.12s < 1.2s
        gate.tick(chunk);
        assert_eq!(gate.decide(), GateDecision::Finalize); // 1.2s

        // With a fresh end-of-turn head, even faster (0.6s).
        let mut gate = TurnGate::new(Duration::from_secs(12));
        gate.on_committed();
        gate.on_eou(0.6);
        for _ in 0..7 {
            gate.tick(chunk);
        }
        assert_eq!(gate.decide(), GateDecision::Keep); // 0.56s < 0.6s
        gate.tick(chunk);
        assert_eq!(gate.decide(), GateDecision::Finalize); // 0.64s

        // No activity at all: inactivity ends it.
        let mut gate = TurnGate::new(Duration::from_secs(12));
        for _ in 0..149 {
            gate.tick(chunk);
        }
        assert_eq!(gate.decide(), GateDecision::Keep);
        gate.tick(chunk); // 12.0s
        assert_eq!(gate.decide(), GateDecision::Standby);
    }

    #[test]
    fn the_gate_is_deaf_to_room_noise_by_design() {
        // The second live bug: a room whose ambient sat above any fixed
        // speech floor made every chunk look like speech, the quiet
        // clock never advanced, and committed sentences never finalized
        // — while TinyASR heard the user perfectly. The gate now follows
        // only the recognizer's events: whatever the mic delivers,
        // commits + end-of-turn heads + a short event silence finalize
        // the turn, and pure inactivity (noise produces no events)
        // returns to Standby.
        let mut gate = TurnGate::new(Duration::from_secs(12));
        let chunk = Duration::from_millis(80);
        gate.on_committed();
        gate.on_eou(0.56);
        for _ in 0..8 {
            gate.tick(chunk);
        }
        assert_eq!(gate.decide(), GateDecision::Finalize);

        let mut idle = TurnGate::new(Duration::from_secs(12));
        for _ in 0..150 {
            idle.tick(chunk);
        }
        assert_eq!(idle.decide(), GateDecision::Standby);
    }

    #[test]
    fn empty_partials_do_not_count_as_activity() {
        // Noise re-decodes produce empty partials; they must not hold
        // the inactivity clock open — otherwise a noisy room could keep
        // the agent listening forever. The core filters them before the
        // gate ever sees them.
        let mut core = AgentCore::new(12);
        wake(&mut core);
        for i in 0..150 {
            core.feed_audio(&quiet_samples());
            if i % 4 == 0 {
                core.on_recognized(vec![partial(&[], &[])]);
            }
        }
        assert_eq!(core.state(), VoiceState::Standby);
    }

    #[test]
    fn a_fresh_low_head_overturns_a_stale_finished_call() {
        // A stale "finished" must never cut off the next sentence: a
        // fresh head saying "not finished" cancels it.
        let mut gate = TurnGate::new(Duration::from_secs(12));
        let chunk = Duration::from_millis(80);
        gate.on_committed();
        gate.on_eou(0.6);
        for _ in 0..8 {
            gate.tick(chunk);
        }
        assert_eq!(gate.decide(), GateDecision::Finalize); // 0.64s: done

        let mut gate = TurnGate::new(Duration::from_secs(12));
        gate.on_committed();
        gate.on_eou(0.6);
        gate.on_eou(0.3); // the user keeps going; the head retracts
        for _ in 0..8 {
            gate.tick(chunk);
        }
        // 0.64s of event silence with a commit but no standing
        // "finished": the commit settle (1.2s) has not fired yet.
        assert_eq!(gate.decide(), GateDecision::Keep);
    }

    #[test]
    fn a_quiet_mic_still_finalizes_on_commits() {
        // The full path the live bug hit: wake, the recognizer commits
        // (whatever the mic level is — the gate never looks), and the
        // turn must reach Thinking on the commit settle alone.
        let mut core = AgentCore::new(12);
        wake(&mut core);
        core.on_recognized(vec![commit(&["Hello", "there"])]);
        for _ in 0..20 {
            core.feed_audio(&quiet_samples());
        }
        core.on_transcript_closed();
        assert_eq!(core.state(), VoiceState::Thinking);
    }

    /* ---- the sentence splitter ---- */

    #[test]
    fn splitter_cuts_at_terminators_and_runs() {
        let mut splitter = SentenceSplitter::new();
        assert!(splitter.push("Hello ").is_empty());
        assert_eq!(splitter.push("world! "), vec!["Hello world!".to_string()]);
        // Runs count as one end; the ellipsis ends too (and stays).
        assert_eq!(
            splitter.push("Really?! Yes…"),
            vec!["Really?!".to_string(), "Yes…".to_string()]
        );
        // Newlines end sentences; the next one follows in the same push.
        assert_eq!(
            splitter.push("Line one.\nLine two."),
            vec!["Line one.".to_string(), "Line two.".to_string()]
        );
        // A decimal point does not.
        assert!(splitter.push("It is 3.5 degrees outside").is_empty());
    }

    #[test]
    fn splitter_caps_run_ons_at_the_last_space() {
        let mut splitter = SentenceSplitter::new();
        let run_on = "word ".repeat(60); // 300 chars, no terminator
        let sentences = splitter.push(&run_on);
        assert!(!sentences.is_empty(), "a run-on must be cut");
        for sentence in &sentences {
            assert!(sentence.chars().count() <= 180);
        }
        // The remainder stays buffered until more text or a flush.
        let rest = splitter.flush();
        assert!(rest.iter().all(|s| s.chars().count() <= 180));
    }

    #[test]
    fn splitter_flush_returns_the_remainder_once() {
        let mut splitter = SentenceSplitter::new();
        splitter.push("Tail of the reply");
        assert_eq!(splitter.flush(), vec!["Tail of the reply".to_string()]);
        assert!(splitter.flush().is_empty());
    }

    #[test]
    fn speakable_text_strips_markdown() {
        assert_eq!(speakable_text("**bold** and `code`"), "bold and code");
        assert_eq!(speakable_text("# Heading\nbody"), "Heading body");
        assert_eq!(speakable_text("  spaced   out  "), "spaced out");
        assert_eq!(speakable_text("***"), "");
    }

    /* ---- text helpers ---- */

    #[test]
    fn marker_tool_calls_parse_in_their_shapes() {
        // The user's syntax, plus the shapes a streaming 2B model
        // actually emits (probed: !!!search("..." 4)!!! with no comma).
        assert_eq!(
            parse_tool_call("!!!search(\"why is the sky blue\", 4)!!!"),
            Some(ToolCall::Search {
                query: "why is the sky blue".to_string(),
                max_results: 4
            })
        );
        assert_eq!(
            parse_tool_call("!!!search(\"what is the weather in Berlin today\" 4)!!!"),
            Some(ToolCall::Search {
                query: "what is the weather in Berlin today".to_string(),
                max_results: 4
            })
        );
        assert_eq!(
            parse_tool_call("!!!search(\"cats\")!!!"),
            Some(ToolCall::Search {
                query: "cats".to_string(),
                max_results: 4
            })
        );
        assert_eq!(
            parse_tool_call("!!!read([1, 3])!!!"),
            Some(ToolCall::Read {
                indices: vec![1, 3]
            })
        );
        assert_eq!(
            parse_tool_call("!!!read(2)!!!"),
            Some(ToolCall::Read { indices: vec![2] })
        );
        // Legacy SEARCH: still understood.
        assert_eq!(
            parse_tool_call("SEARCH: best pizza in Rome"),
            Some(ToolCall::Search {
                query: "best pizza in Rome".to_string(),
                max_results: 4
            })
        );
        // Ordinary answers and lookalikes are not calls.
        assert_eq!(
            parse_tool_call("The sky is blue because of Rayleigh scattering."),
            None
        );
        assert_eq!(parse_tool_call("!!!searchlight is a band!!!"), None);
        assert_eq!(parse_tool_call(""), None);
    }

    #[test]
    fn reset_voice_conversations_deletes_and_recreates_fresh() {
        let dir =
            std::env::temp_dir().join(format!("jerry-voice-reset-{}", crate::store::now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = store::Store::new(dir.clone()).expect("store");
        let (key, _) = store.create_config("1234").expect("config");

        // Seed a voice session with some history, plus an unrelated chat.
        let first_id = find_or_create_voice_conversation_in(&store, &key).expect("seed");
        store
            .append_message(&key, &first_id, "user", "hello there")
            .expect("append");
        store.new_conversation(&key).expect("other chat");

        // Reset: exactly one Voice Session remains, empty, under a new id.
        let new_id = reset_voice_conversations(&store, &key).expect("reset");
        assert_ne!(new_id, first_id);
        let sessions: Vec<_> = store
            .list_conversations(&key)
            .into_iter()
            .filter(|c| c.title == VOICE_CONVERSATION_TITLE)
            .collect();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, new_id);
        let fresh = store.load_conversation(&key, &new_id).expect("load fresh");
        assert!(fresh.messages.is_empty(), "a new voice chat starts empty");

        // Find-or-create now reuses the fresh one (per-turn resolution).
        assert_eq!(
            find_or_create_voice_conversation_in(&store, &key).expect("find"),
            new_id
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_gate_holds_tool_calls_back_from_speech() {
        let forwarded: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = forwarded.clone();
        let mut gate = ToolCallGate::new(Arc::new(move |text: String| {
            sink.lock().unwrap().push(text);
        }));
        // A call streamed token by token: nothing forwarded while held.
        for token in ["!!", "!search(", "\"cats\"", ", 4)", "!!!"] {
            gate.push(token);
        }
        assert!(forwarded.lock().unwrap().is_empty());
        assert_eq!(
            gate.finish(),
            Some((
                ToolCall::Search {
                    query: "cats".to_string(),
                    max_results: 4
                },
                "!!!search(\"cats\", 4)!!!".to_string()
            ))
        );

        // An ordinary answer diverges at once and releases everything.
        let forwarded2 = forwarded.clone();
        let mut gate = ToolCallGate::new(Arc::new(move |text: String| {
            forwarded2.lock().unwrap().push(text);
        }));
        gate.push("Hel");
        gate.push("lo there.");
        assert_eq!(
            forwarded.lock().unwrap().clone(),
            vec!["Hel".to_string(), "lo there.".to_string()]
        );
        assert_eq!(gate.finish(), None);
    }

    #[test]
    fn the_voice_length_cap_leaves_room_for_reasoning() {
        // Live bug: a 240-token cap let a post-tool round spend its whole
        // budget reasoning and answer with 0 chars. The cap must stay
        // well above a reasoning burst; brevity is the prompt's job.
        let mut body = serde_json::json!({"model": "lfm3vl"});
        cap_voice_length(&mut body);
        assert_eq!(body["max_tokens"], serde_json::json!(VOICE_MAX_TOKENS));
        const {
            assert!(VOICE_MAX_TOKENS >= 768);
            assert!(EMPTY_RETRY_MAX_TOKENS > VOICE_MAX_TOKENS);
        }
    }

    #[test]
    fn the_gate_holds_simulated_tool_results_back_from_speech() {
        // Live bug: the model invented "[Tool result] <result>1. …</result>"
        // blocks instead of calling, and they were spoken sentence by
        // sentence. The gate must hold fake-output prefixes too, and the
        // loop must recognize them at stream end.
        let forwarded: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = forwarded.clone();
        let mut gate = ToolCallGate::new(Arc::new(move |text: String| {
            sink.lock().unwrap().push(text);
        }));
        for token in [
            "[Tool ",
            "result]\n<result>1. ",
            "\"Fake\" - invented",
            "</result>",
        ] {
            gate.push(token);
        }
        assert!(
            forwarded.lock().unwrap().is_empty(),
            "simulated tool output must never reach speech"
        );
        assert_eq!(gate.finish(), None, "fake output is not a parseable call");
        assert!(looks_like_fake_tool_output(
            "[Tool result]\n<result>1. \"Fake\"</result>"
        ));
        assert!(looks_like_fake_tool_output("<result>anything</result>"));
        assert!(!looks_like_fake_tool_output(
            "The sky is blue because of Rayleigh scattering."
        ));
        assert!(!looks_like_fake_tool_output(""));
    }

    #[test]
    fn native_and_marker_prompts_teach_only_their_own_syntax() {
        // Teaching both syntaxes at once made the model simulate results
        // instead of calling. Native models get function-calling words
        // only; marker models get the !!! syntax only.
        let native = voice_system_prompt(true);
        assert!(native.contains("function"), "native prompt: {native}");
        assert!(
            !native.contains("!!!"),
            "native prompt must not teach markers: {native}"
        );
        let marker = voice_system_prompt(false);
        assert!(marker.contains("!!!search("), "marker prompt: {marker}");
        // Both keep the shared base (identity + read-aloud delivery).
        assert!(native.contains("read aloud by text-to-speech"));
        assert!(marker.contains("read aloud by text-to-speech"));
        // The base is deliberately light: no brevity caps, no
        // disclaimer bans (user-trimmed, 2027-01-01). If those ever
        // come back, they belong in mechanisms, not the prompt.
        assert!(!native.contains("50 words"));
        assert!(!marker.contains("50 words"));
    }

    #[test]
    fn every_tool_description_is_under_15_words() {
        // The 1.9B constraint: every registered tool (and every parameter
        // description) stays tiny, or the model stops calling reliably.
        for spec in TOOL_REGISTRY {
            let words = spec.description.split_whitespace().count();
            assert!(
                words < 15,
                "tool {} description is {words} words (>= 15): {:?}",
                spec.name,
                spec.description
            );
            let params = (spec.parameters)();
            assert_eq!(params["type"], "object", "{} params", spec.name);
            for (key, schema) in params["properties"].as_object().expect("properties object") {
                let kind = schema["type"].as_str().unwrap_or_default();
                assert!(
                    ["string", "integer", "number", "boolean"].contains(&kind),
                    "{} param {key} is {kind:?} — flat primitives only",
                    spec.name
                );
            }
        }
    }

    #[test]
    fn native_defs_are_generated_from_the_registry() {
        let defs = native_tool_defs();
        let arr = defs.as_array().expect("tools array");
        assert_eq!(arr.len(), TOOL_REGISTRY.len());
        for (index, spec) in TOOL_REGISTRY.iter().enumerate() {
            assert_eq!(arr[index]["function"]["name"], spec.name);
            assert_eq!(arr[index]["function"]["description"], spec.description);
        }
        assert!(tool_spec("search").is_some());
        assert!(tool_spec("bogus").is_none());
    }

    #[test]
    fn native_read_call_parses_flat_string_numbers() {
        let call = inference::CompletedToolCall {
            id: "c1".to_string(),
            name: "read".to_string(),
            arguments: "{\"results\": \"1, 3\"}".to_string(),
        };
        assert_eq!(
            tool_call_from_native(&call),
            ToolCall::Read {
                indices: vec![1, 3]
            }
        );
        // The array form some templates emit unprompted still works.
        let call = inference::CompletedToolCall {
            id: "c2".to_string(),
            name: "read".to_string(),
            arguments: "{\"indices\": [2, 4]}".to_string(),
        };
        assert_eq!(
            tool_call_from_native(&call),
            ToolCall::Read {
                indices: vec![2, 4]
            }
        );
    }

    #[test]
    fn explicit_search_instruction_asks_for_one_query_sentence() {
        // The user-visible fix: the raw transcript is NEVER the search
        // query — the model formulates one short query sentence itself.
        let instruction = explicit_search_instruction(
            "can you search the web and tell me what are some good photography techniques",
        )
        .expect("explicit request produces an instruction");
        assert_eq!(instruction.role, "user");
        assert!(
            instruction
                .content
                .contains("ONE short search query sentence"),
            "instruction: {}",
            instruction.content
        );
        assert!(
            instruction.content.contains("search the web"),
            "instruction names the request: {}",
            instruction.content
        );
        // Ordinary turns get no instruction.
        assert!(explicit_search_instruction("what's the weather like today?").is_none());
    }

    #[test]
    fn native_read_call_parses_every_argument_shape() {
        // Templates emit read numbers many ways; a mis-parse that yields
        // an empty read previously looped the model until rounds ran out.
        let from_args = |arguments: &str| {
            tool_call_from_native(&inference::CompletedToolCall {
                id: "c".to_string(),
                name: "read".to_string(),
                arguments: arguments.to_string(),
            })
        };
        assert_eq!(
            from_args("{\"results\": \"1,3\"}"),
            ToolCall::Read {
                indices: vec![1, 3]
            }
        );
        assert_eq!(
            from_args("{\"results\": [1, 3]}"),
            ToolCall::Read {
                indices: vec![1, 3]
            }
        );
        assert_eq!(
            from_args("{\"indices\": [2]}"),
            ToolCall::Read { indices: vec![2] }
        );
        assert_eq!(
            from_args("{\"index\": 4}"),
            ToolCall::Read { indices: vec![4] }
        );
        assert_eq!(from_args("{}"), ToolCall::Read { indices: vec![] });
    }

    #[test]
    fn explicit_search_requests_are_detected() {
        // The live failure: a user explicitly asked for a web search and
        // the model disclaimed internet access instead. These must all
        // take the direct lookup path now.
        for phrase in [
            "can you search the web and tell me what are some good photography techniques",
            "Search the web for the weather today",
            "please look it up",
            "google the capital of Australia",
            "search for flights to Berlin",
            "check online for train times",
            "find out how tall the Eiffel Tower is",
        ] {
            assert!(
                explicit_search_query(phrase).is_some(),
                "should trigger a direct lookup: {phrase:?}"
            );
        }
        // Ordinary conversation never triggers it.
        for phrase in [
            "what's the weather like today?",
            "tell me a story about a dragon",
            "how do I take a good photo of something bright?",
            "what time is it?",
        ] {
            assert!(
                explicit_search_query(phrase).is_none(),
                "should not trigger a lookup: {phrase:?}"
            );
        }
    }

    #[test]
    fn text_helpers_normalize() {
        assert_eq!(normalize_text("  hello   there\n you  "), "hello there you");
        assert_eq!(
            partial_text(&[word("a"), word("b")], &[word("c")]),
            "a b c".to_string()
        );
        assert_eq!(partial_text(&[], &[word("c")]), "c".to_string());
        assert_eq!(partial_text(&[word("a")], &[]), "a".to_string());
        assert_eq!(partial_text(&[], &[]), "".to_string());
    }

    /* ---- the wire format (frontend contract) ---- */

    #[test]
    fn agent_events_serialize_to_the_wire_format() {
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::State {
                state: VoiceState::Listening
            })
            .unwrap(),
            r#"{"event":"state","state":"listening"}"#
        );
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::WakeDetected { score: 0.9 }).unwrap(),
            r#"{"event":"wake_detected","score":0.9}"#
        );
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::PartialTranscript {
                text: "hi".to_string()
            })
            .unwrap(),
            r#"{"event":"partial_transcript","text":"hi"}"#
        );
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::FinalTranscript {
                text: "hi".to_string()
            })
            .unwrap(),
            r#"{"event":"final_transcript","text":"hi"}"#
        );
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::Searching {
                query: "cats".to_string()
            })
            .unwrap(),
            r#"{"event":"searching","query":"cats"}"#
        );
        // The search-pane stages: results (1-based indices the model
        // picks by), the exact info text, the picks, a fetched page,
        // condensing deltas, and the final merged notes.
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::SearchResults {
                query: "cats".to_string(),
                results: vec![SearchResultView {
                    index: 1,
                    title: "Cats".to_string(),
                    url: "https://example.com/cats".to_string(),
                    snippet: "All about cats".to_string(),
                }],
            })
            .unwrap(),
            r#"{"event":"search_results","query":"cats","results":[{"index":1,"title":"Cats","url":"https://example.com/cats","snippet":"All about cats"}]}"#
        );
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::SearchInfo {
                text: "Results for \"cats\":\n[1] Cats".to_string()
            })
            .unwrap(),
            r#"{"event":"search_info","text":"Results for \"cats\":\n[1] Cats"}"#
        );
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::SearchPicked {
                indices: vec![1, 3]
            })
            .unwrap(),
            r#"{"event":"search_picked","indices":[1,3]}"#
        );
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::SearchPage {
                index: 2,
                title: "Cats".to_string(),
                url: "https://example.com/cats".to_string(),
                text: "Meow.".to_string(),
                embed_refused: true,
            })
            .unwrap(),
            r#"{"event":"search_page","index":2,"title":"Cats","url":"https://example.com/cats","text":"Meow.","embed_refused":true}"#
        );
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::SearchCondensing {
                text: "Cats are…".to_string(),
                reasoning: false,
            })
            .unwrap(),
            r#"{"event":"search_condensing","text":"Cats are…","reasoning":false}"#
        );
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::SearchCondensing {
                text: "Looking at the pages…".to_string(),
                reasoning: true,
            })
            .unwrap(),
            r#"{"event":"search_condensing","text":"Looking at the pages…","reasoning":true}"#
        );
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::SearchNotes {
                text: "Cats are small mammals.".to_string()
            })
            .unwrap(),
            r#"{"event":"search_notes","text":"Cats are small mammals."}"#
        );
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::Reply {
                text: "hi".to_string()
            })
            .unwrap(),
            r#"{"event":"reply","text":"hi"}"#
        );
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::Generation {
                text: "Hmm".to_string(),
                reasoning: true,
            })
            .unwrap(),
            r#"{"event":"generation","text":"Hmm","reasoning":true}"#
        );
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::Generation {
                text: "Hi".to_string(),
                reasoning: false,
            })
            .unwrap(),
            r#"{"event":"generation","text":"Hi","reasoning":false}"#
        );
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::ReplyDone {}).unwrap(),
            r#"{"event":"reply_done"}"#
        );
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::Rms { value: 0.42 }).unwrap(),
            r#"{"event":"rms","value":0.42}"#
        );
        assert_eq!(
            serde_json::to_string(&VoiceAgentEvent::Error {
                message: "oops".to_string()
            })
            .unwrap(),
            r#"{"event":"error","message":"oops"}"#
        );
    }

    #[test]
    fn voice_request_messages_carry_system_prompt_history_and_search_tail() {
        let history = vec![
            store::Message {
                role: "user".to_string(),
                content: "hi".to_string(),
                ts: 1,
            },
            store::Message {
                role: "assistant".to_string(),
                content: "hey".to_string(),
                ts: 2,
            },
        ];
        let plain = voice_request_messages(&history, None, false);
        assert_eq!(plain[0].role, "system");
        assert!(plain[0].content.contains("voice conversation"));
        assert_eq!(plain.len(), 3);

        let searched = voice_request_messages(&history, Some(("cats", "page text")), false);
        assert_eq!(searched.len(), 5);
        assert_eq!(searched[3].role, "assistant");
        assert_eq!(searched[3].content, "SEARCH: cats");
        assert_eq!(searched[4].role, "system");
        assert!(searched[4].content.contains("page text"));
    }

    #[test]
    fn history_is_capped_for_the_model_context() {
        let history: Vec<store::Message> = (0..100)
            .map(|i| store::Message {
                role: "user".to_string(),
                content: format!("msg {i}"),
                ts: i,
            })
            .collect();
        let messages = voice_request_messages(&history, None, false);
        // system + the most recent 40.
        assert_eq!(messages.len(), 41);
        assert_eq!(messages[1].content, "msg 60");
    }
}

#[cfg(test)]
mod live {
    //! The full runner, offline except for the recognition model — plan
    //! §9's "offline pipeline test", one notch stronger: a fake microphone
    //! (the fixture wav, chunked exactly like `capture.rs` chunks the real
    //! one), the **real** STT worker on the **real** TinyASR model, a
    //! scripted turn engine, and a recording TTS sink. This is the part of
    //! the pipeline the pure-core tests cannot reach: the select loop, the
    //! action executor, the signal routing, the turn task, the sink
    //! interface. Opt-in: `cargo test live_agent_pipeline -- --ignored`.
    use super::*;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use super::super::stt::spawn_stt_worker;

    // The same assets live_stt/live_wakeword use, in this test's own
    // cache so it stays self-contained (the files are identical URLs —
    // a second copy of ~35 MB on disk, nothing more).
    const CACHE: &str = "/tmp/opencode/jerry-test-agent";
    const PACK_URL: &str =
        "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/en-es-it-pt.tzf.gz?download=true";
    const VAD_URL: &str =
        "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/silero_vad.onnx.gz?download=true";
    const WAV_URL: &str =
        "https://raw.githubusercontent.com/livekit/rust-sdks/main/livekit-wakeword/tests/fixtures/positive.wav";
    const PACK_NAME: &str = "en-es-it-pt.tzf.gz";
    const VAD_NAME: &str = "silero_vad.onnx.gz";

    async fn cached(name: &str, url: &str) -> PathBuf {
        let dir = PathBuf::from(CACHE);
        std::fs::create_dir_all(&dir).expect("cache dir");
        let path = dir.join(name);
        if path.exists() {
            return path;
        }
        let bytes = reqwest::get(url)
            .await
            .expect("fetch")
            .error_for_status()
            .expect("status")
            .bytes()
            .await
            .expect("bytes");
        std::fs::write(&path, &bytes).expect("write");
        path
    }

    /// A turn engine on a script: two deltas, then done. The search path
    /// is never exercised here (the canned reply holds no marker).
    struct ScriptedTurn;

    impl TurnEngine for ScriptedTurn {
        fn turn(
            &self,
            _transcript: String,
            on_delta: Arc<dyn Fn(String) + Send + Sync>,
        ) -> TurnFuture {
            Box::pin(async move {
                on_delta("Hello! ".to_string());
                tokio::time::sleep(Duration::from_millis(30)).await;
                on_delta("The pipeline works end to end.".to_string());
                Ok("Hello! The pipeline works end to end.".to_string())
            })
        }

        fn search_turn(
            &self,
            _query: String,
            _on_delta: Arc<dyn Fn(String) + Send + Sync>,
        ) -> TurnFuture {
            Box::pin(async move { Err("this test never searches".to_string()) })
        }
    }

    /// A TTS sink that records sentences and reports playback finished a
    /// moment later — asynchronously, like the real worker, so the
    /// TtsDone/TurnDone ordering matches production.
    struct RecordingTts {
        sentences: Arc<Mutex<Vec<String>>>,
    }

    impl SpeechSink for RecordingTts {
        fn speak(&self, _id: u64, sentence: &str, on_done: Arc<dyn Fn(TtsOutcome) + Send + Sync>) {
            self.sentences.lock().unwrap().push(sentence.to_string());
            let on_done = on_done.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                on_done(TtsOutcome::Finished);
            });
        }

        fn stop(&self) {}
    }

    /// Poll the collected events until `predicate` holds, or fail after
    /// `timeout`. The runner emits into an Arc<Mutex<Vec>>, so this is
    /// the simplest honest wait.
    async fn wait_for_event(
        events: &Arc<Mutex<Vec<VoiceAgentEvent>>>,
        predicate: impl Fn(&VoiceAgentEvent) -> bool,
        timeout: Duration,
        label: &str,
    ) -> VoiceAgentEvent {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(found) = events.lock().unwrap().iter().find(|e| predicate(e)) {
                return found.clone();
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {label}; events so far: {:#?}",
                events.lock().unwrap()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[tokio::test]
    #[ignore = "runs the real TinyASR worker on the real fixture wav (~35 MB assets, cached)"]
    async fn live_agent_pipeline_runs_a_full_turn() {
        // ---- assets + data dir ----
        let cache = PathBuf::from(CACHE);
        let data_dir = cache.join("data");
        let stt_dir = data_dir.join("voice").join("stt");
        let _ = std::fs::remove_dir_all(&data_dir);
        std::fs::create_dir_all(&stt_dir).expect("stt dir");
        std::fs::copy(cached(PACK_NAME, PACK_URL).await, stt_dir.join(PACK_NAME)).expect("pack");
        std::fs::copy(cached(VAD_NAME, VAD_URL).await, stt_dir.join(VAD_NAME)).expect("vad");

        // The fixture: 2.18 s of someone saying "Hey LiveKit".
        let wav = cached("positive.wav", WAV_URL).await;
        let samples: Vec<f32> = {
            let mut reader = hound::WavReader::open(&wav).expect("open wav");
            let spec = reader.spec();
            assert_eq!(spec.sample_rate, 16_000);
            assert_eq!(spec.channels, 1);
            reader
                .samples::<i16>()
                .map(|s| s.expect("sample") as f32 / 32768.0)
                .collect()
        };

        // ---- the runner, on fake ports ----
        let (audio_tx, audio_rx) = tokio::sync::mpsc::channel::<Vec<f32>>(64);
        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (sig_tx, sig_rx) = tokio::sync::mpsc::unbounded_channel();
        let (stt_tx, stt_rx) = spawn_stt_worker(data_dir.clone());

        let events: Arc<Mutex<Vec<VoiceAgentEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let collector = events.clone();
        let sentences: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        let world = World {
            core: AgentCore::new(12),
            emit: Box::new(move |event: VoiceAgentEvent| {
                collector.lock().unwrap().push(event);
            }),
            gated: Arc::new(AtomicBool::new(false)),
            stt_tx,
            sig_tx,
            turn_cancel: Arc::new(AtomicBool::new(false)),
            tts: Arc::new(RecordingTts {
                sentences: sentences.clone(),
            }),
            speech_queue: SpeechQueue::default(),
            engine: Arc::new(ScriptedTurn),
            detector: None, // no wake model in this test — the Talk path
        };

        let exited = Arc::new(AtomicBool::new(false));
        let exit_flag = exited.clone();
        let runner = tokio::spawn(run(
            world,
            audio_rx,
            cmd_rx,
            sig_rx,
            stt_rx,
            None, // no capture handle — the fake mic IS the channel
            Box::new(move || exit_flag.store(true, Ordering::Relaxed)),
        ));

        // ---- Talk opens the episode, the wav is the user ----
        cmd_tx.send(AgentCmd::Talk).expect("runner alive");
        wait_for_event(
            &events,
            |e| {
                matches!(
                    e,
                    VoiceAgentEvent::State {
                        state: VoiceState::Listening
                    }
                )
            },
            Duration::from_secs(60),
            "listening",
        )
        .await;

        // Feed the wav in capture-sized chunks, exactly like the real
        // capture thread does.
        for chunk in samples.chunks(capture::FRAME_SAMPLES) {
            audio_tx.send(chunk.to_vec()).await.expect("runner reading");
        }
        // The real mic keeps talking after the speech ends: feed silence
        // until the turn finalizes (the gate needs quiet chunks to
        // settle — a frozen channel is a dead mic, covered elsewhere).
        let silence = vec![0.0f32; capture::FRAME_SAMPLES];
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let done = events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, VoiceAgentEvent::FinalTranscript { .. }));
            if done {
                break;
            }
            assert!(Instant::now() < deadline, "the turn never finalized");
            audio_tx
                .send(silence.clone())
                .await
                .expect("runner reading");
            tokio::time::sleep(Duration::from_millis(40)).await;
        }

        // ---- what the real STT heard ----
        let final_event = wait_for_event(
            &events,
            |e| matches!(e, VoiceAgentEvent::FinalTranscript { .. }),
            Duration::from_secs(10),
            "final transcript",
        )
        .await;
        let transcript = match final_event {
            VoiceAgentEvent::FinalTranscript { text } => text,
            _ => unreachable!(),
        };
        println!("live_agent_pipeline: transcript {transcript:?}");
        assert!(
            transcript.to_lowercase().contains("livekit"),
            "the real STT should hear the fixture phrase, got {transcript:?}"
        );

        // ---- the scripted reply, spoken by the recording sink ----
        wait_for_event(
            &events,
            |e| {
                matches!(
                    e,
                    VoiceAgentEvent::State {
                        state: VoiceState::Thinking
                    }
                )
            },
            Duration::from_secs(10),
            "thinking",
        )
        .await;
        wait_for_event(
            &events,
            |e| matches!(e, VoiceAgentEvent::Reply { .. }),
            Duration::from_secs(10),
            "reply",
        )
        .await;
        wait_for_event(
            &events,
            |e| matches!(e, VoiceAgentEvent::ReplyDone {}),
            Duration::from_secs(10),
            "reply done",
        )
        .await;
        wait_for_event(
            &events,
            |e| {
                matches!(
                    e,
                    VoiceAgentEvent::State {
                        state: VoiceState::Speaking
                    }
                )
            },
            Duration::from_secs(10),
            "speaking",
        )
        .await;

        let spoken = sentences.lock().unwrap().clone();
        assert_eq!(
            spoken,
            vec![
                "Hello!".to_string(),
                "The pipeline works end to end.".to_string()
            ],
            "the splitter should have produced exactly these sentences"
        );

        // ---- the follow-up: back to Listening, no wake word ----
        // (A dedicated loop, not wait_for_event: the predicate needs the
        // whole event list, and wait_for_event calls predicates while it
        // holds the lock — re-locking inside would deadlock.)
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let listenings = events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| {
                    matches!(
                        e,
                        VoiceAgentEvent::State {
                            state: VoiceState::Listening
                        }
                    )
                })
                .count();
            if listenings >= 2 {
                break;
            }
            assert!(Instant::now() < deadline, "no follow-up listening");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        // ---- stop: clean teardown ----
        cmd_tx.send(AgentCmd::Stop).expect("runner alive");
        runner.await.expect("runner should not panic");
        assert!(exited.load(Ordering::Relaxed), "on_exit should have run");

        let _ = std::fs::remove_dir_all(&data_dir);
        println!("live_agent_pipeline: full turn completed");
    }
}
