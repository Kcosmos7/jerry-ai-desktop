//! The Voice Agent state machine — pure logic, no I/O.
//!
//! Voice Agent mode is a four-state loop around the microphone:
//!
//! ```text
//! Standby   --wake / talk----------> Listening
//! Listening --final transcript-----> Thinking
//! Listening --inactivity / stop----> Standby
//! Thinking  --first audio----------> Speaking
//! Thinking  --empty / error / stop-> Standby
//! Speaking  --all audio played-----> Listening   (follow-up, timer reset)
//! Speaking  --error / timeout/stop-> Standby
//! ```
//!
//! Everything here is a plain function or struct over injected time, so the
//! whole loop is unit-testable without a microphone, a model, or a clock.
//! The async runner in `agent.rs` owns the real ports (capture, STT, LLM,
//! TTS) and drives this machine with the triggers below.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Where the voice agent is in its loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VoiceState {
    /// Only the wake-word detector runs; TinyASR is idle, the LLM untouched.
    /// The microphone is open (the wake detector needs it).
    Standby,
    /// A TinyASR session is open and the user is speaking. Partials stream
    /// to the UI. The microphone is open.
    Listening,
    /// The final transcript went to the model; waiting for the reply.
    /// The microphone is gated — half-duplex v1.
    Thinking,
    /// Jerry is speaking (or the reply is still generating into queued
    /// sentences). The microphone is gated so the speakers cannot feed
    /// back into the transcript.
    Speaking,
}

impl VoiceState {
    /// Whether capture delivers audio to the runner in this state.
    /// Delivery is constant now — barge-in needs the wake detector fed
    /// while Jerry is thinking and speaking ("Hey Jerry" interrupts
    /// him). What differs per state is *consumption*, routed by the
    /// runner: STT hears audio only in Listening; the wake detector
    /// hears it in Standby/Thinking/Speaking. Jerry never transcribes
    /// his own voice because the STT session is simply never fed
    /// outside Listening. Half-duplex v1 keeps speech itself gated;
    /// the wake word is the barge-in channel. The runner sets the
    /// capture gate from this on every start.
    pub fn mic_open(&self) -> bool {
        true
    }
}

/// What just happened — the only inputs the state machine reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// The wake word crossed the threshold (or the user pressed Talk).
    Wake,
    /// The STT session produced a final transcript for this turn.
    FinalTranscript,
    /// The inactivity timer ran out (user went quiet / walked away).
    Timeout,
    /// The first audio of the reply started playing.
    ReplyStarted,
    /// Every queued sentence finished playing.
    ReplyFinished,
    /// The reply produced nothing speakable (empty model output).
    ReplyEmpty,
    /// Anything failed — STT, the model, playback. Plain-language errors
    /// go to the UI separately; this just ends the turn.
    Error,
    /// The user (or the frontend switching back to Chat) stopped the agent.
    Stop,
    /// The user pressed Escape to interrupt Jerry mid-thought or
    /// mid-sentence: cut the speech, cancel the turn, and listen again.
    Interrupt,
}

/// The single transition path. `None` means the trigger is illegal in the
/// current state — a no-op, never a panic and never a surprise jump.
pub fn transition(current: VoiceState, trigger: Trigger) -> Option<VoiceState> {
    use Trigger::*;
    use VoiceState::*;
    match (current, trigger) {
        (Standby, Wake) => Some(Listening),
        (Listening, FinalTranscript) => Some(Thinking),
        (Thinking, ReplyStarted) => Some(Speaking),
        (Speaking, ReplyFinished) => Some(Listening),

        // Escape barge-in: Jerry stops talking/thinking and listens
        // again — never from Standby (nothing to interrupt) or
        // Listening (the core steps back to Standby instead; see
        // AgentCore::on_interrupt).
        (Thinking, Interrupt) => Some(Listening),
        (Speaking, Interrupt) => Some(Listening),

        (Listening, Timeout) => Some(Standby),
        (Speaking, Timeout) => Some(Standby),
        (Listening, Error) => Some(Standby),
        (Thinking, ReplyEmpty) => Some(Standby),
        (Thinking, Error) => Some(Standby),
        (Speaking, Error) => Some(Standby),

        // Stop ends the agent wherever it stands; the runner tears the
        // whole session down, so the state it lands on no longer matters —
        // Standby is the honest answer for the machine itself.
        (Standby, Stop) => Some(Standby),
        (Listening, Stop) => Some(Standby),
        (Thinking, Stop) => Some(Standby),
        (Speaking, Stop) => Some(Standby),

        // Everything else is illegal: a wake word while Jerry is thinking
        // must not open a second STT session, a timeout while idle must not
        // do anything, and so on.
        _ => None,
    }
}

/// The inactivity timer: how long the agent waits in Listening/Speaking
/// with nothing happening before it returns to Standby.
///
/// Time is injected (`reset_at` / `expired_at` take an `Instant`), so tests
/// drive the whole lifecycle deterministically. The runner calls `reset`
/// on every wake, final transcript, and finished reply, and checks
/// `expired_at(Instant::now())` each loop iteration.
#[derive(Debug, Clone)]
pub struct InactivityTimer {
    duration: Duration,
    started: Option<Instant>,
}

impl InactivityTimer {
    pub fn new(duration: Duration) -> Self {
        Self {
            duration,
            started: None,
        }
    }

    /// Start (or restart) the countdown.
    pub fn reset(&mut self) {
        self.started = Some(Instant::now());
    }

    /// Start (or restart) the countdown at a given instant, so the whole
    /// lifecycle is deterministic under test.
    #[cfg(test)]
    pub fn reset_at(&mut self, now: Instant) {
        self.started = Some(now);
    }

    /// Stop the countdown (a state where the timer must not run).
    pub fn clear(&mut self) {
        self.started = None;
    }

    #[cfg(test)]
    pub fn running(&self) -> bool {
        self.started.is_some()
    }

    /// True once at least `duration` has passed since the last reset.
    /// Before the first reset the timer never expires.
    pub fn expired_at(&self, now: Instant) -> bool {
        match self.started {
            Some(started) => now.saturating_duration_since(started) >= self.duration,
            None => false,
        }
    }

    /// How much is left until expiry, or `None` when the timer is not
    /// running. The runner sleeps exactly this long between loop turns.
    pub fn remaining_at(&self, now: Instant) -> Option<Duration> {
        let started = self.started?;
        let elapsed = now.saturating_duration_since(started);
        Some(self.duration.saturating_sub(elapsed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(state: VoiceState, trigger: Trigger) -> Option<VoiceState> {
        transition(state, trigger)
    }

    // ---- the documented loop, edge by edge ----

    #[test]
    fn the_documented_loop_transitions() {
        assert_eq!(
            t(VoiceState::Standby, Trigger::Wake),
            Some(VoiceState::Listening)
        );
        assert_eq!(
            t(VoiceState::Listening, Trigger::FinalTranscript),
            Some(VoiceState::Thinking)
        );
        assert_eq!(
            t(VoiceState::Thinking, Trigger::ReplyStarted),
            Some(VoiceState::Speaking)
        );
        // Follow-up: the conversation continues without a new wake word.
        assert_eq!(
            t(VoiceState::Speaking, Trigger::ReplyFinished),
            Some(VoiceState::Listening)
        );
        // …and a full second lap works.
        assert_eq!(
            t(VoiceState::Listening, Trigger::FinalTranscript),
            Some(VoiceState::Thinking)
        );
    }

    #[test]
    fn timeouts_and_failures_return_to_standby() {
        assert_eq!(
            t(VoiceState::Listening, Trigger::Timeout),
            Some(VoiceState::Standby)
        );
        assert_eq!(
            t(VoiceState::Speaking, Trigger::Timeout),
            Some(VoiceState::Standby)
        );
        assert_eq!(
            t(VoiceState::Listening, Trigger::Error),
            Some(VoiceState::Standby)
        );
        assert_eq!(
            t(VoiceState::Thinking, Trigger::Error),
            Some(VoiceState::Standby)
        );
        assert_eq!(
            t(VoiceState::Speaking, Trigger::Error),
            Some(VoiceState::Standby)
        );
        assert_eq!(
            t(VoiceState::Thinking, Trigger::ReplyEmpty),
            Some(VoiceState::Standby)
        );
    }

    #[test]
    fn interrupt_returns_to_listening_from_thinking_and_speaking() {
        assert_eq!(
            t(VoiceState::Thinking, Trigger::Interrupt),
            Some(VoiceState::Listening)
        );
        assert_eq!(
            t(VoiceState::Speaking, Trigger::Interrupt),
            Some(VoiceState::Listening)
        );
        // Nothing to interrupt while idle; Listening steps back via Stop
        // instead (the core's choice, not the machine's).
        assert_eq!(t(VoiceState::Standby, Trigger::Interrupt), None);
        assert_eq!(t(VoiceState::Listening, Trigger::Interrupt), None);
    }

    #[test]
    fn stop_lands_on_standby_from_every_state() {
        for state in [
            VoiceState::Standby,
            VoiceState::Listening,
            VoiceState::Thinking,
            VoiceState::Speaking,
        ] {
            assert_eq!(
                t(state, Trigger::Stop),
                Some(VoiceState::Standby),
                "{state:?}"
            );
        }
    }

    #[test]
    fn illegal_triggers_are_no_ops() {
        // A wake word while busy must never open a second session.
        assert_eq!(t(VoiceState::Thinking, Trigger::Wake), None);
        assert_eq!(t(VoiceState::Speaking, Trigger::Wake), None);
        // Nothing happens to an idle timer that is not running.
        assert_eq!(t(VoiceState::Standby, Trigger::Timeout), None);
        assert_eq!(t(VoiceState::Standby, Trigger::FinalTranscript), None);
        assert_eq!(t(VoiceState::Standby, Trigger::ReplyStarted), None);
        assert_eq!(t(VoiceState::Standby, Trigger::ReplyFinished), None);
        // A finished reply in Listening is nonsense (it belongs to Speaking).
        assert_eq!(t(VoiceState::Listening, Trigger::ReplyFinished), None);
        assert_eq!(t(VoiceState::Listening, Trigger::ReplyStarted), None);
        assert_eq!(t(VoiceState::Thinking, Trigger::FinalTranscript), None);
        assert_eq!(t(VoiceState::Speaking, Trigger::FinalTranscript), None);
        assert_eq!(t(VoiceState::Speaking, Trigger::ReplyStarted), None);
    }

    #[test]
    fn audio_is_delivered_in_every_state_for_the_wake_detector() {
        // Barge-in: the wake word must be hearable while Jerry talks.
        // Consumption (STT vs. detector) is the runner's routing job.
        for state in [
            VoiceState::Standby,
            VoiceState::Listening,
            VoiceState::Thinking,
            VoiceState::Speaking,
        ] {
            assert!(state.mic_open(), "{state:?}");
        }
    }

    #[test]
    fn state_names_are_the_wire_format() {
        // The event payload serializes to exactly these lowercase strings
        // (serde `rename_all = "lowercase"` is the wire format).
        assert_eq!(
            serde_json::to_string(&VoiceState::Standby).unwrap(),
            "\"standby\""
        );
        assert_eq!(
            serde_json::to_string(&VoiceState::Listening).unwrap(),
            "\"listening\""
        );
        assert_eq!(
            serde_json::to_string(&VoiceState::Thinking).unwrap(),
            "\"thinking\""
        );
        assert_eq!(
            serde_json::to_string(&VoiceState::Speaking).unwrap(),
            "\"speaking\""
        );
        let parsed: VoiceState = serde_json::from_str("\"speaking\"").unwrap();
        assert_eq!(parsed, VoiceState::Speaking);
    }

    // ---- the inactivity timer ----

    #[test]
    fn timer_never_expires_before_it_starts() {
        let timer = InactivityTimer::new(Duration::from_secs(12));
        let now = Instant::now();
        assert!(!timer.running());
        assert!(!timer.expired_at(now));
        assert_eq!(timer.remaining_at(now), None);
    }

    #[test]
    fn timer_expires_exactly_at_its_duration() {
        let mut timer = InactivityTimer::new(Duration::from_secs(12));
        let start = Instant::now();
        timer.reset_at(start);
        assert!(timer.running());

        // One millisecond short: still running.
        assert!(!timer.expired_at(start + Duration::from_millis(11_999)));
        assert_eq!(
            timer.remaining_at(start + Duration::from_millis(11_999)),
            Some(Duration::from_millis(1))
        );
        // Exactly at the deadline: expired.
        assert!(timer.expired_at(start + Duration::from_secs(12)));
        assert_eq!(
            timer.remaining_at(start + Duration::from_secs(12)),
            Some(Duration::ZERO)
        );
        // Past it: expired, remaining clamps at zero (never wraps).
        assert!(timer.expired_at(start + Duration::from_secs(30)));
        assert_eq!(
            timer.remaining_at(start + Duration::from_secs(30)),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn timer_reset_restarts_the_countdown() {
        let mut timer = InactivityTimer::new(Duration::from_secs(12));
        let start = Instant::now();
        timer.reset_at(start);
        // A reset halfway through (a wake, a transcript, a finished reply)
        // pushes the deadline out by the full duration again.
        timer.reset_at(start + Duration::from_secs(6));
        assert!(!timer.expired_at(start + Duration::from_secs(12)));
        assert!(timer.expired_at(start + Duration::from_secs(18)));
    }

    #[test]
    fn timer_clear_stops_it() {
        let mut timer = InactivityTimer::new(Duration::from_secs(12));
        let now = Instant::now();
        timer.reset_at(now);
        assert!(timer.expired_at(now + Duration::from_secs(13)));
        timer.clear();
        assert!(!timer.running());
        assert!(!timer.expired_at(now + Duration::from_secs(13)));
    }
}
