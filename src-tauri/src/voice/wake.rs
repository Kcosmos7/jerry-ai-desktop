//! Wake-word detection — the always-on half of the Voice Agent.
//!
//! The model is a livekit-wakeword **v2 streaming** `.onnx`, supplied by
//! the user (path in `Config::wake_word_model`). Jerry never downloads or
//! bundles one: every pre-trained wake model is non-commercial, and
//! "Hey Jerry" has to be trained with the LiveKit tooling anyway. The
//! crate runs the graph through the pure-Rust tract backend — no C++ ONNX
//! Runtime is linked (Stage 1 spike, plan §12.1/12.3).
//!
//! The detector eats 16 kHz mono f32 in whatever chunks the mic delivers,
//! converts to i16, carries the sub-frame remainder, and scores whole
//! 80 ms frames (1280 samples). The score map is keyed by the model file
//! stem — `"hey_livekit"` for the dev stand-in, `"hey_jerry"` for the
//! user's trained model — so the decision takes the **max over all
//! keys**, never a hardcoded name.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use livekit_wakeword::WakeWordModel;

/// The bundled wake model: the user's own trained `hey_jerry.onnx`
/// (Apache-2.0, owned by the user — the licence concern that bars
/// bundling third-party pre-trained wake models does not apply to this
/// one; see `assets/wake/README.md`). Embedded with `include_bytes!` so
/// it ships inside every build: no download, no first-run wait, works
/// offline — and 7.4 MB is nothing next to the rest of the app. The
/// crate loads models from paths, so it is materialised into the data
/// dir on demand (`ensure_wake_model`).
pub const BUNDLED_WAKE_MODEL: &[u8] = include_bytes!("../../../assets/wake/hey_jerry.onnx");

/// Where the bundled model lives on disk: `data_dir/voice/wake/hey_jerry.onnx`.
pub fn bundled_wake_model_path(data_dir: &Path) -> PathBuf {
    data_dir.join("voice").join("wake").join("hey_jerry.onnx")
}

/// Write the embedded model to the data dir when it is missing, or when
/// the embedded bytes changed size — an app update carrying a retrained
/// model replaces the old materialised copy. Returns the path to load.
pub fn ensure_wake_model(data_dir: &Path) -> Result<PathBuf, String> {
    let path = bundled_wake_model_path(data_dir);
    let needs_write = match std::fs::metadata(&path) {
        Ok(meta) => meta.len() != BUNDLED_WAKE_MODEL.len() as u64,
        Err(_) => true,
    };
    if needs_write {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Jerry couldn't set up the wake word: {e}"))?;
        }
        std::fs::write(&path, BUNDLED_WAKE_MODEL)
            .map_err(|e| format!("Jerry couldn't set up the wake word: {e}"))?;
    }
    Ok(path)
}

/// 16 kHz — the rate the v2 streaming models are trained at.
pub const SAMPLE_RATE: u32 = livekit_wakeword::SAMPLE_RATE as u32;
/// 80 ms of 16 kHz audio: the model's frame size.
pub const FRAME_SAMPLES: usize = livekit_wakeword::FRAME_SAMPLES;

// Compile-time framing contract (review finding, 2027-01-01): the
// capture thread must emit exactly what this detector consumes. The
// crate's `predict` tolerates any chunk length (it frames internally),
// but the constants must not drift apart silently across a dependency
// bump — a build failure is the cheapest place to catch that.
const _: () = assert!(
    livekit_wakeword::FRAME_SAMPLES == crate::voice::capture::FRAME_SAMPLES,
    "capture frame size must match livekit-wakeword's FRAME_SAMPLES"
);
const _: () = assert!(
    livekit_wakeword::SAMPLE_RATE as u32 == crate::voice::capture::SAMPLE_RATE,
    "capture sample rate must match livekit-wakeword's SAMPLE_RATE"
);

/// Loads a wake-word model and turns mic audio into detections.
pub struct WakeDetector {
    model: WakeWordModel,
    threshold: f32,
    /// Sub-frame remainder: mic chunks are not 1280-aligned, so the left-
    /// over samples wait for the next chunk.
    carry: Vec<i16>,
}

impl WakeDetector {
    /// Load the model from `path`. A wrong-format file (the v1 classifier
    /// shape, a truncated download, an arbitrary ONNX) is refused here —
    /// `WakeWordModel::new` validates the streaming contract at load —
    /// with a plain-language message the stage can show verbatim.
    pub fn load(path: &Path, threshold: f32) -> Result<Self, String> {
        let model = WakeWordModel::new(&[path.to_path_buf()], SAMPLE_RATE).map_err(|e| {
            format!(
                "That file isn't a wake-word model Jerry can use ({e}). Wake models are \
                 trained with the LiveKit wake-word tools in the v2 streaming format."
            )
        })?;
        Ok(Self {
            model,
            threshold,
            carry: Vec::new(),
        })
    }

    /// Feed one chunk of 16 kHz mono f32 audio. Returns the highest score
    /// seen in this chunk's frames when it crosses the threshold — the
    /// wake event — or `None` to keep listening.
    pub fn feed(&mut self, samples: &[f32]) -> Option<f32> {
        self.carry.extend(samples.iter().map(|s| f32_to_i16(*s)));
        let frames = take_frames(&mut self.carry);
        let mut best = 0.0f32;
        for frame in &frames {
            // A mid-session inference error means the model is wedged;
            // log it and treat the chunk as "no detection" rather than
            // killing the conversation. The model was validated at load.
            match self.model.predict(frame) {
                Ok(scores) => best = best.max(best_score(&scores)),
                Err(e) => eprintln!("wake: predict failed: {e}"),
            }
        }
        crossed(best, self.threshold)
    }

    /// Clear the model's streaming state and the frame remainder. Called
    /// whenever the agent enters (or leaves) Listening so a half-built
    /// score from a previous utterance can never trigger a false wake.
    pub fn reset(&mut self) {
        if let Err(e) = self.model.reset() {
            eprintln!("wake: reset failed: {e}");
        }
        self.carry.clear();
    }
}

/// f32 in [-1, 1] → i16 PCM, clamped. 1.0 maps to 32767.
pub fn f32_to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32767.0) as i16
}

/// Cut whole frames out of `carry`, leaving the remainder. Frames are
/// copied out (one 2.5 KB allocation per 80 ms — the audio thread does
/// not care, and the agent task stays simple).
pub fn take_frames(carry: &mut Vec<i16>) -> Vec<Vec<i16>> {
    let mut frames = Vec::new();
    while carry.len() >= FRAME_SAMPLES {
        let frame: Vec<i16> = carry.drain(..FRAME_SAMPLES).collect();
        frames.push(frame);
    }
    frames
}

/// The highest score across every model in the graph. The key is the
/// model file stem, which changes with the user's trained model — so the
/// decision must never look a name up.
pub fn best_score(scores: &HashMap<String, f32>) -> f32 {
    scores.values().copied().fold(0.0f32, f32::max)
}

/// The threshold decision as a pure function: `Some(score)` when the
/// chunk woke Jerry, `None` otherwise. Exactly the boundary is a wake
/// (>=, matching the crate's documented default behaviour).
pub fn crossed(max_score: f32, threshold: f32) -> Option<f32> {
    (max_score >= threshold).then_some(max_score)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f32_to_i16_spans_the_pcm_range_and_clamps() {
        assert_eq!(f32_to_i16(0.0), 0);
        assert_eq!(f32_to_i16(1.0), 32767);
        assert_eq!(f32_to_i16(-1.0), -32767);
        assert_eq!(f32_to_i16(0.5), 16383); // 16383.5 truncates toward zero
        assert_eq!(f32_to_i16(-0.5), -16383);
        // Out-of-range input clamps instead of wrapping.
        assert_eq!(f32_to_i16(4.0), 32767);
        assert_eq!(f32_to_i16(-9.0), -32767);
    }

    #[test]
    fn frames_are_cut_at_1280_and_the_remainder_carries() {
        let mut carry = Vec::new();
        // A short chunk: no whole frame yet, everything carries.
        carry.extend_from_slice(&[7i16; 1000]);
        assert!(take_frames(&mut carry).is_empty());
        assert_eq!(carry.len(), 1000);

        // The next chunk completes one frame and leaves a remainder.
        carry.extend_from_slice(&[9i16; 500]);
        let frames = take_frames(&mut carry);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].len(), FRAME_SAMPLES);
        assert_eq!(frames[0][999], 7); // boundary: last carried sample
        assert_eq!(frames[0][1000], 9); // first new sample
        assert_eq!(carry.len(), 220);

        // Exact multiples drain fully.
        carry.extend_from_slice(&[1i16; FRAME_SAMPLES - 220]);
        let frames = take_frames(&mut carry);
        assert_eq!(frames.len(), 1);
        assert!(carry.is_empty());
    }

    #[test]
    fn best_score_takes_the_max_over_every_key() {
        let mut scores = HashMap::new();
        scores.insert("hey_livekit".to_string(), 0.2f32);
        scores.insert("hey_jerry".to_string(), 0.9f32);
        assert_eq!(best_score(&scores), 0.9);

        let empty: HashMap<String, f32> = HashMap::new();
        assert_eq!(best_score(&empty), 0.0);
    }

    #[test]
    fn the_threshold_boundary_is_a_wake() {
        assert_eq!(crossed(0.6, 0.5), Some(0.6));
        assert_eq!(crossed(0.5, 0.5), Some(0.5)); // exactly at it: wake
        assert_eq!(crossed(0.4999, 0.5), None);
        assert_eq!(crossed(0.0, 0.5), None);
    }

    #[test]
    fn the_bundled_model_materialises_into_the_data_dir() {
        let dir = std::env::temp_dir().join(format!("jerry-wake-test-{}", crate::store::now_ms()));
        let path = ensure_wake_model(&dir).expect("materialise");
        assert!(path.exists());
        let written = std::fs::read(&path).expect("read back");
        assert_eq!(written, BUNDLED_WAKE_MODEL);
        // A second call finds the file in place — no rewrite, same bytes.
        let again = ensure_wake_model(&dir).expect("materialise again");
        assert_eq!(path, again);
        assert_eq!(std::fs::read(&again).expect("read"), BUNDLED_WAKE_MODEL);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_bundled_model_loads_as_a_v2_streaming_model() {
        // The real contract check: the embedded bytes — the user's
        // trained hey_jerry.onnx, straight out of the binary — must load
        // through the production loader. A wrong include_bytes! path
        // fails at compile time; a stale or empty file fails here.
        let dir = std::env::temp_dir().join(format!("jerry-wake-load-{}", crate::store::now_ms()));
        let path = ensure_wake_model(&dir).expect("materialise");
        let _detector = WakeDetector::load(&path, 0.5)
            .expect("the embedded model must be a valid v2 streaming model");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod live {
    //! The real model, the real fixture wavs, the real decision —
    //! opt-in (`cargo test live_wakeword -- --ignored`), following the
    //! existing live-test convention: assets cache under /tmp/opencode,
    //! and the test re-downloads only what is missing.
    use super::*;

    const FIXTURES: &str =
        "https://raw.githubusercontent.com/livekit/rust-sdks/main/livekit-wakeword/tests/fixtures";

    fn cache_dir() -> std::path::PathBuf {
        std::path::PathBuf::from("/tmp/opencode/jerry-test-wake")
    }

    async fn fetch(name: &str) -> std::path::PathBuf {
        let dir = cache_dir();
        std::fs::create_dir_all(&dir).expect("cache dir");
        let path = dir.join(name);
        if path.exists() {
            return path;
        }
        let bytes = reqwest::get(format!("{FIXTURES}/{name}"))
            .await
            .expect("fetch fixture")
            .error_for_status()
            .expect("fixture status")
            .bytes()
            .await
            .expect("fixture bytes");
        std::fs::write(&path, &bytes).expect("write fixture");
        path
    }

    /// 16 kHz mono PCM → f32 in [-1, 1]. The fixtures are 16-bit.
    fn read_wav_f32(path: &std::path::Path) -> Vec<f32> {
        let mut reader = hound::WavReader::open(path).expect("open wav");
        let spec = reader.spec();
        assert_eq!(spec.sample_rate, 16_000, "fixture must be 16 kHz");
        assert_eq!(spec.channels, 1, "fixture must be mono");
        assert_eq!(spec.bits_per_sample, 16, "fixture must be 16-bit");
        reader
            .samples::<i16>()
            .map(|s| s.expect("sample") as f32 / 32768.0)
            .collect()
    }

    #[tokio::test]
    #[ignore = "downloads the ~7 MB hey_livekit.onnx + fixture wavs, then runs real inference"]
    async fn live_wakeword_detects_the_fixture_phrase() {
        let onnx = fetch("hey_livekit.onnx").await;
        let positive = fetch("positive.wav").await;
        let negative = fetch("negative.wav").await;

        let mut detector = WakeDetector::load(&onnx, 0.5).expect("the released model loads");

        // positive.wav: someone saying "Hey LiveKit" — must wake.
        let samples = read_wav_f32(&positive);
        let mut wake = None;
        for chunk in samples.chunks(FRAME_SAMPLES) {
            if let Some(score) = detector.feed(chunk) {
                wake = Some(score);
                break;
            }
        }
        let score = wake.expect("positive.wav should cross the 0.5 threshold");
        assert!(score >= 0.5, "wake score {score} below threshold");
        println!("live_wakeword: woke at score {score:.3}");

        // negative.wav: no wake word — must stay silent the whole way.
        detector.reset();
        let samples = read_wav_f32(&negative);
        for chunk in samples.chunks(FRAME_SAMPLES) {
            assert!(
                detector.feed(chunk).is_none(),
                "negative.wav must never cross the threshold"
            );
        }
        println!("live_wakeword: negative.wav stayed below threshold");
    }
}
