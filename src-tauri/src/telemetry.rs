//! Real per-request inference timings for the Advanced dashboard.
//!
//! Every number recorded here was measured while the request ran: wall
//! clock from the system, time-to-first-token from the streaming call,
//! token counts stamped by the engine itself on the final streamed chunk.
//! Nothing is estimated or invented — anything that couldn't be measured
//! stays `None`.

use std::collections::VecDeque;
use std::time::Instant;

use serde::Serialize;

use crate::inference::TokenCounts;

/// How many requests the dashboard history keeps. The oldest records fall
/// off the front, so the buffer can never grow without bound.
pub const HISTORY_CAP: usize = 50;

/// One finished chat request — the raw material for the dashboard's
/// request history, performance cards, and error summaries.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct RequestRecord {
    /// Wall-clock time the request began (milliseconds since the Unix epoch).
    pub started_at_ms: u64,
    /// Milliseconds from dispatch to the first token handed to the UI.
    /// `None` on the quiet path (no streaming channel) or when no token
    /// ever arrived.
    pub ttft_ms: Option<u64>,
    /// Whole-request wall time in milliseconds — includes engine startup
    /// when this send needed a restart, which is what the user waited for.
    pub duration_ms: u64,
    /// The reply finished and was saved to the conversation.
    pub ok: bool,
    /// The plain-language error the user saw, when the request failed.
    pub error: Option<String>,
    /// Characters in the reply that came back (0 when there was none).
    pub reply_chars: usize,
    /// Prompt tokens the engine read — from the engine's own `timings`
    /// on the final streamed chunk; `None` when the stream ended without one.
    pub prompt_tokens: Option<u64>,
    /// Tokens the engine generated for this request (same source).
    pub generated_tokens: Option<u64>,
}

/// Timing captured the moment a chat request starts, so the record can be
/// completed the same way whether the request succeeds or fails.
pub struct RequestTimer {
    started_at_ms: u64,
    instant: Instant,
}

impl RequestTimer {
    pub fn start() -> Self {
        Self {
            started_at_ms: crate::store::now_ms(),
            instant: Instant::now(),
        }
    }

    /// The record for a request that produced a reply: its measured
    /// timings, counts, and length ride along as given.
    pub fn finished_ok(
        &self,
        ttft_ms: Option<u64>,
        tokens: Option<TokenCounts>,
        reply_chars: usize,
    ) -> RequestRecord {
        RequestRecord {
            started_at_ms: self.started_at_ms,
            ttft_ms,
            duration_ms: self.instant.elapsed().as_millis() as u64,
            ok: true,
            error: None,
            reply_chars,
            prompt_tokens: tokens.map(|counts| counts.prompt_tokens),
            generated_tokens: tokens.map(|counts| counts.generated_tokens),
        }
    }

    /// The record for a request that failed with a plain-language error:
    /// there was no reply, so beyond the duration nothing was measured.
    pub fn finished_err(&self, error: &str) -> RequestRecord {
        RequestRecord {
            started_at_ms: self.started_at_ms,
            ttft_ms: None,
            duration_ms: self.instant.elapsed().as_millis() as u64,
            ok: false,
            error: Some(error.to_string()),
            reply_chars: 0,
            prompt_tokens: None,
            generated_tokens: None,
        }
    }
}

/// Append one record to the history, dropping the oldest past the cap.
pub fn push_record(history: &mut VecDeque<RequestRecord>, record: RequestRecord) {
    while history.len() >= HISTORY_CAP {
        history.pop_front();
    }
    history.push_back(record);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A record with every optional field empty, for spreading over.
    fn blank_record(started_at_ms: u64) -> RequestRecord {
        RequestRecord {
            started_at_ms,
            ttft_ms: None,
            duration_ms: 0,
            ok: true,
            error: None,
            reply_chars: 0,
            prompt_tokens: None,
            generated_tokens: None,
        }
    }

    #[test]
    fn history_keeps_only_the_newest_fifty_requests() {
        let mut history = VecDeque::new();
        for index in 0..(HISTORY_CAP + 7) {
            push_record(&mut history, blank_record(index as u64));
        }
        assert_eq!(history.len(), HISTORY_CAP, "the buffer must stay capped");
        assert_eq!(
            history.front().expect("still has records").started_at_ms,
            7,
            "the oldest records fall off the front"
        );
        assert_eq!(
            history.back().expect("still has records").started_at_ms,
            (HISTORY_CAP + 6) as u64,
            "the newest record is kept"
        );
    }

    #[test]
    fn a_finished_reply_records_only_what_was_measured() {
        let timer = RequestTimer::start();
        std::thread::sleep(Duration::from_millis(10));
        let record = timer.finished_ok(
            Some(142),
            Some(TokenCounts {
                prompt_tokens: 36,
                generated_tokens: 4,
            }),
            512,
        );

        assert!(record.ok);
        assert_eq!(record.error, None);
        assert_eq!(record.ttft_ms, Some(142));
        assert_eq!(record.prompt_tokens, Some(36));
        assert_eq!(record.generated_tokens, Some(4));
        assert_eq!(record.reply_chars, 512);
        // The duration is measured from the same instant the timer started,
        // so it must have caught at least the sleep above.
        assert!(record.duration_ms >= 10, "got {} ms", record.started_at_ms);
        // A real wall-clock date: well after 2020, never the zero default.
        assert!(record.started_at_ms > 1_600_000_000_000);
    }

    #[test]
    fn a_reply_without_streaming_or_engine_counts_stays_none() {
        let timer = RequestTimer::start();
        // Quiet path: no channel to time, no engine `timings` to read.
        let record = timer.finished_ok(None, None, 24);
        assert!(record.ok);
        assert_eq!(
            record.ttft_ms, None,
            "quiet requests have no first token to time"
        );
        assert_eq!(record.prompt_tokens, None);
        assert_eq!(record.generated_tokens, None);
        assert_eq!(record.reply_chars, 24, "the reply itself is still real");
        assert_eq!(record.error, None);
    }

    #[test]
    fn a_failed_request_keeps_the_plain_language_error() {
        let timer = RequestTimer::start();
        let record =
            timer.finished_err("The model engine stopped before it was ready. Please try again.");

        assert!(!record.ok);
        assert_eq!(
            record.error.as_deref(),
            Some("The model engine stopped before it was ready. Please try again.")
        );
        // A failure had no reply and nothing the engine reported.
        assert_eq!(record.ttft_ms, None);
        assert_eq!(record.reply_chars, 0);
        assert_eq!(record.prompt_tokens, None);
        assert_eq!(record.generated_tokens, None);
        assert!(record.started_at_ms > 1_600_000_000_000);
    }

    #[test]
    fn records_serialize_with_the_snake_case_fields_the_frontend_reads() {
        // The frontend wires its mock against this exact shape, so pin it.
        let record = RequestRecord {
            started_at_ms: 1_797_742_361_000,
            ttft_ms: Some(142),
            duration_ms: 1_830,
            ok: true,
            error: None,
            reply_chars: 512,
            prompt_tokens: Some(36),
            generated_tokens: Some(3),
        };
        let value = serde_json::to_value(&record).expect("serializes");
        let object = value.as_object().expect("a JSON object");
        for field in [
            "started_at_ms",
            "ttft_ms",
            "duration_ms",
            "ok",
            "error",
            "reply_chars",
            "prompt_tokens",
            "generated_tokens",
        ] {
            assert!(object.contains_key(field), "missing field: {field}");
        }
        assert_eq!(object.len(), 8, "no extra fields");
        assert_eq!(value["ttft_ms"], 142);
        assert_eq!(value["error"], serde_json::Value::Null);
    }
}
