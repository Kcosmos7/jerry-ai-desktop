//! Microphone capture for the Voice Agent — 16 kHz mono f32 on a tap.
//!
//! A dedicated cpal input stream runs on the audio thread and pushes
//! 80 ms frames (1280 samples — the livekit-wakeword frame size and a
//! comfortable TinyASR push size) into a bounded channel the agent
//! consumes. The audio thread never blocks and never allocates per
//! sample: when the mic is gated (Thinking/Speaking — half-duplex v1)
//! frames are dropped and the frame buffer cleared, so no audio from
//! before the gate can leak into the next session, and when the agent
//! falls behind, the newest frames are dropped rather than backing up
//! the device.
//!
//! Rate handling: 16 kHz is requested from the device first (every
//! modern audio daemon — PipeWire, PulseAudio, WASAPI, CoreAudio —
//! resamples for us). If the device cannot do 16 kHz, the native rate
//! is captured and resampled here: box-average decimation for integer
//! ratios (48k→16k), linear interpolation otherwise. That fallback is
//! rare; the common path asks the OS to do it properly.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, SupportedStreamConfig, SupportedStreamConfigRange};

/// Everything downstream speaks 16 kHz mono f32 in [-1, 1] — TinyASR's
/// `SAMPLE_RATE` and livekit-wakeword's `SAMPLE_RATE` agree.
pub const SAMPLE_RATE: u32 = 16_000;

/// 80 ms of 16 kHz audio: livekit-wakeword's frame size, and a
/// comfortable TinyASR push size.
pub const FRAME_SAMPLES: usize = 1280;

/// Bounded queue depth in frames (4 seconds of audio) for the channel
/// `start_capture` feeds. The agent consumes far faster than real time;
/// if it ever falls this far behind, dropping is the right call — a
/// stale transcript is worse than a missing one.
pub const QUEUE_FRAMES: usize = 50;

/// The sample format the device delivers in (the two formats the whole
/// codebase speaks; anything else is refused in plain language).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapturedFormat {
    F32,
    I16,
}

/// Keeps the cpal stream alive. Dropping the handle stops the stream —
/// cpal tears the audio thread down — so the runner only needs to own it.
pub struct CaptureHandle {
    stream: Box<dyn StreamTrait + Send>,
    /// Set by the cpal error callback when the device dies mid-session
    /// (unplugged mic, permission revoked). The runner polls it and
    /// reports a plain-language error instead of listening to silence.
    pub device_error: Arc<AtomicBool>,
    /// Diagnostic: frames dropped because the agent was behind.
    pub dropped_frames: Arc<AtomicU64>,
}

impl CaptureHandle {
    /// Stop the microphone. Consuming `self` drops the stream, which is
    /// cpal's stop.
    pub fn stop(self) {
        drop(self.stream);
    }
}

/// Open the default input device and start feeding 16 kHz mono f32 frames
/// into `tx`. `gated` is the shared mute flag: while it is true the
/// callback drops audio (Thinking/Speaking states) and clears its buffers.
///
/// The channel is a **tokio bounded** one and the callback uses
/// `try_send`: the audio thread must never block, and a full queue means
/// the agent is behind — dropping the newest frames is correct (a stale
/// transcript is worse than a missing one).
///
/// Two opening plans, in order:
///
/// 1. **Native 16 kHz** — the best path: the OS audio daemon (PipeWire,
///    PulseAudio, WASAPI, CoreAudio) resamples the mic with proper
///    filtering before it ever reaches us.
/// 2. **Device default + our resampler** — taken when no supported range
///    contains 16 kHz, *and* when a 16 kHz range **fails to activate**.
///    That second case is the one that matters on real hardware: plenty
///    of Windows laptops and USB mic arrays advertise ranges they cannot
///    actually open (shared-mode mix mismatches, exclusive holds,
///    beamforming arrays). An advertised range is a promise, not a
///    guarantee — so a failed build or `play` falls through to the
///    default config instead of ending the session with a raw cpal error.
///
/// Errors are plain language — the voice stage shows them verbatim.
pub fn start_capture(
    gated: Arc<AtomicBool>,
    tx: tokio::sync::mpsc::Sender<Vec<f32>>,
) -> Result<CaptureHandle, String> {
    let device = cpal::default_host().default_input_device().ok_or_else(|| {
        "Jerry couldn't find a microphone. Check that one is connected and allowed.".to_string()
    })?;

    let device_error = Arc::new(AtomicBool::new(false));
    let dropped_frames = Arc::new(AtomicU64::new(0));

    // Plan 1: a native 16 kHz config (mono before stereo — the callback
    // downmixes; f32 before i16).
    let chosen: Option<(SupportedStreamConfig, CapturedFormat)> = device
        .supported_input_configs()
        .ok()
        .map(|ranges| ranges.collect::<Vec<_>>())
        .and_then(|ranges| pick_config(&ranges));

    if let Some((sc, format)) = chosen {
        match open_stream(
            &device,
            sc.config(),
            format,
            None,
            gated.clone(),
            tx.clone(),
            dropped_frames.clone(),
            device_error.clone(),
        ) {
            Ok(stream) => {
                return Ok(CaptureHandle {
                    stream: Box::new(stream),
                    device_error,
                    dropped_frames,
                })
            }
            Err(e) => {
                // The advertised 16 kHz range would not open. Say so in
                // the log and try the device default — the user only
                // hears about it if that fails too.
                eprintln!("capture: native 16 kHz config refused ({e}); falling back to the device default")
            }
        }
    }

    // Plan 2: the device default (whatever the OS says the mic really
    // runs at), resampled here when it is not 16 kHz.
    let default = device
        .default_input_config()
        .map_err(|e| format!("Jerry couldn't open the microphone: {e}"))?;
    let format = match default.sample_format() {
        SampleFormat::F32 => CapturedFormat::F32,
        SampleFormat::I16 => CapturedFormat::I16,
        other => {
            return Err(format!(
                "Jerry couldn't open the microphone: it delivers {other:?} audio, \
                 which Jerry can't read yet. Try a different microphone."
            ))
        }
    };
    let rate = default.sample_rate();
    let resampler = (rate != SAMPLE_RATE).then(|| Resampler::new(rate, SAMPLE_RATE));
    let stream = open_stream(
        &device,
        default.config(),
        format,
        resampler,
        gated,
        tx,
        dropped_frames.clone(),
        device_error.clone(),
    )?;

    Ok(CaptureHandle {
        stream: Box::new(stream),
        device_error,
        dropped_frames,
    })
}

/// Build one input stream and start it. The pump (conversion, optional
/// resampling, frame assembly, queue) is owned by the callback. An error
/// here means the configuration did not activate — the caller decides
/// whether to fall back to another plan or surface it.
// Eight arguments, four of them the callback's plumbing (gate, queue,
// two diagnostic flags) — one struct per caller would be more ceremony
// than clarity. Same call `run()` makes.
#[allow(clippy::too_many_arguments)]
fn open_stream(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    format: CapturedFormat,
    resampler: Option<Resampler>,
    gated: Arc<AtomicBool>,
    tx: tokio::sync::mpsc::Sender<Vec<f32>>,
    dropped: Arc<AtomicU64>,
    device_error: Arc<AtomicBool>,
) -> Result<cpal::Stream, String> {
    let mut pump = Pump {
        gated,
        channels: config.channels,
        converted: Vec::new(),
        frames: Frames {
            tx,
            dropped,
            resampler,
            resampled: Vec::new(),
            carry: Vec::new(),
        },
    };

    let timeout = Some(Duration::from_millis(100));
    let stream = match format {
        CapturedFormat::F32 => {
            let err_flag = device_error.clone();
            let err_cb = move |err: cpal::Error| {
                eprintln!("capture: microphone error: {err}");
                err_flag.store(true, Ordering::Relaxed);
            };
            device
                .build_input_stream::<f32, _, _>(
                    config,
                    move |data: &[f32], _info| {
                        if pump.gated.load(Ordering::Relaxed) {
                            // Gated: drop everything and forget the partial
                            // frame, so gated audio never mixes into the
                            // next session.
                            pump.frames.carry.clear();
                            return;
                        }
                        downmix_into(data, pump.channels, &mut pump.converted);
                        pump.frames.feed(&pump.converted);
                    },
                    err_cb,
                    timeout,
                )
                .map_err(|e| format!("Jerry couldn't open the microphone: {e}"))?
        }
        CapturedFormat::I16 => {
            let err_flag = device_error.clone();
            let err_cb = move |err: cpal::Error| {
                eprintln!("capture: microphone error: {err}");
                err_flag.store(true, Ordering::Relaxed);
            };
            device
                .build_input_stream::<i16, _, _>(
                    config,
                    move |data: &[i16], _info| {
                        if pump.gated.load(Ordering::Relaxed) {
                            pump.frames.carry.clear();
                            return;
                        }
                        i16_downmix_into(data, pump.channels, &mut pump.converted);
                        pump.frames.feed(&pump.converted);
                    },
                    err_cb,
                    timeout,
                )
                .map_err(|e| format!("Jerry couldn't open the microphone: {e}"))?
        }
    };

    // Streams are created stopped — `play` is what actually starts the
    // callback (true for input streams too, despite the name). A play
    // failure is an activation failure like any other: it returns Err so
    // the caller can fall back.
    stream
        .play()
        .map_err(|e| format!("Jerry couldn't start the microphone: {e}"))?;
    Ok(stream)
}

/// Is a microphone present at all? Cheap enough to call from the status
/// command; the heavy part (opening a stream) only happens on start.
pub fn microphone_available() -> bool {
    cpal::default_host().default_input_device().is_some()
}

/// The state the audio callback carries between calls. Owned by the
/// closure — the callback is `FnMut`, so everything here is `&mut`.
///
/// Split in two so the borrows line up: the callback converts into
/// `converted` (one field), then `frames.feed` reads it while mutating
/// only its own fields — disjoint borrows of one struct, no lifetimes
/// to juggle.
struct Pump {
    gated: Arc<AtomicBool>,
    channels: u16,
    /// Conversion + downmix scratch: the callback's input side.
    converted: Vec<f32>,
    frames: Frames,
}

/// The output side: resampling, frame assembly, and the queue.
struct Frames {
    tx: tokio::sync::mpsc::Sender<Vec<f32>>,
    dropped: Arc<AtomicU64>,
    /// `None` when the device already runs at 16 kHz.
    resampler: Option<Resampler>,
    /// Resampler output scratch (disjoint from its input).
    resampled: Vec<f32>,
    /// Resampled samples that have not made a whole frame yet.
    carry: Vec<f32>,
}

impl Frames {
    /// One callback's worth of mono 16 kHz audio: resample if needed,
    /// buffer, and emit whole frames. Never blocks — a full queue drops
    /// the newest frames (the agent is behind; stale audio is useless).
    fn feed(&mut self, mono: &[f32]) {
        let out: &[f32] = match &mut self.resampler {
            Some(resampler) => {
                self.resampled.clear();
                resampler.process(mono, &mut self.resampled);
                &self.resampled
            }
            None => mono,
        };
        self.carry.extend_from_slice(out);
        while self.carry.len() >= FRAME_SAMPLES {
            let frame: Vec<f32> = self.carry.drain(..FRAME_SAMPLES).collect();
            if self.tx.try_send(frame).is_err() {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// Pick the best device config for 16 kHz capture: mono before stereo,
/// f32 before i16, exactly 16 kHz when the device supports it. `None`
/// means "use the device default and resample" (the caller decides).
pub fn pick_config(
    ranges: &[SupportedStreamConfigRange],
) -> Option<(SupportedStreamConfig, CapturedFormat)> {
    for channels in [1u16, 2] {
        for format in [SampleFormat::F32, SampleFormat::I16] {
            for range in ranges {
                if range.channels() == channels
                    && range.sample_format() == format
                    && range.contains_rate(SAMPLE_RATE)
                {
                    if let Some(config) = range.try_with_sample_rate(SAMPLE_RATE) {
                        let captured = match format {
                            SampleFormat::F32 => CapturedFormat::F32,
                            SampleFormat::I16 => CapturedFormat::I16,
                            // Unreachable: only F32/I16 were matched above.
                            _ => continue,
                        };
                        return Some((config, captured));
                    }
                }
            }
        }
    }
    None
}

/// f32 → mono f32 in `dst`: stereo (or wider) averaged per frame, mono
/// copied. `src.len()` is a multiple of `channels` by cpal's contract.
fn downmix_into(src: &[f32], channels: u16, dst: &mut Vec<f32>) {
    dst.clear();
    if channels <= 1 {
        dst.extend_from_slice(src);
        return;
    }
    let channels = channels as usize;
    dst.reserve(src.len() / channels);
    for frame in src.chunks(channels) {
        let sum: f32 = frame.iter().sum();
        dst.push(sum / channels as f32);
    }
}

/// i16 PCM → mono f32 in [-1, 1] in `dst`: convert and downmix in one
/// pass. 32767 maps to ~1.0; -32768 to ~-1.0.
fn i16_downmix_into(src: &[i16], channels: u16, dst: &mut Vec<f32>) {
    dst.clear();
    if channels <= 1 {
        dst.reserve(src.len());
        for s in src {
            dst.push(*s as f32 / 32768.0);
        }
        return;
    }
    let channels = channels as usize;
    dst.reserve(src.len() / channels);
    for frame in src.chunks(channels) {
        let sum: f32 = frame.iter().map(|s| *s as f32 / 32768.0).sum();
        dst.push(sum / channels as f32);
    }
}

/// Sample-rate conversion for the rare device that cannot do 16 kHz.
///
/// Integer decimation (48k→16k, 32k→16k) uses box averaging — a real
/// anti-aliasing filter, one add per output sample. Everything else
/// (upsampling from 8k headsets, non-integer ratios like 44.1k→16k)
/// uses linear interpolation with the phase carried across calls.
pub struct Resampler {
    mode: ResampleMode,
    carry: Vec<f32>,
    /// Linear mode state, in absolute positions on the global input
    /// stream: `pos` is where the next output sample falls, `consumed`
    /// is how many samples have been fed. `prev_last` is the previous
    /// call's final sample, so an interpolation can straddle the chunk
    /// boundary (its left partner lives in the last call).
    pos: f64,
    consumed: f64,
    prev_last: f32,
}

enum ResampleMode {
    /// Average each window of `window` input samples.
    Box { window: usize },
    /// Linear interpolation; `step` input samples per output sample.
    Linear { step: f64 },
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        let ratio = from as f64 / to as f64;
        let mode = if from <= to {
            // Upsampling (or identical rates): linear interpolation.
            ResampleMode::Linear { step: ratio }
        } else if ratio >= 1.0 && ratio.fract() == 0.0 {
            ResampleMode::Box {
                window: ratio as usize,
            }
        } else {
            ResampleMode::Linear { step: ratio }
        };
        Self {
            mode,
            carry: Vec::new(),
            pos: 0.0,
            consumed: 0.0,
            prev_last: 0.0,
        }
    }

    /// Consume `input`, appending converted samples to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        match &mut self.mode {
            ResampleMode::Box { window } => {
                let w = *window;
                self.carry.extend_from_slice(input);
                while self.carry.len() >= w {
                    let sum: f32 = self.carry[..w].iter().sum();
                    out.push(sum / w as f32);
                    self.carry.drain(..w);
                }
            }
            ResampleMode::Linear { step } => {
                let step = *step;
                if input.is_empty() {
                    return;
                }
                let call_start = self.consumed;
                let call_end = call_start + input.len() as f64;
                // Output only where both interpolation partners exist:
                // `pos < call_end - 1` guarantees input[i+1] is in this
                // call (i >= -1 is guaranteed because the previous call
                // left `pos >= call_end - 1`, and i == -1 uses
                // `prev_last` as the left partner).
                while self.pos < call_end - 1.0 {
                    let local = self.pos - call_start;
                    let i = local.floor() as isize;
                    let frac = (local - i as f64) as f32;
                    let left = if i < 0 {
                        self.prev_last
                    } else {
                        input[i as usize]
                    };
                    let right = input[(i + 1) as usize];
                    out.push(left * (1.0 - frac) + right * frac);
                    self.pos += step;
                }
                self.prev_last = input[input.len() - 1];
                self.consumed = call_end;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- format conversion ----

    #[test]
    fn mono_passes_through_and_stereo_averages() {
        let mut dst = Vec::new();
        let mono = [0.25f32, -0.5, 0.75];
        downmix_into(&mono, 1, &mut dst);
        assert_eq!(dst, mono);

        let stereo = [1.0f32, -1.0, 0.5, 0.25, 0.0, 0.0];
        downmix_into(&stereo, 2, &mut dst);
        assert_eq!(dst, &[0.0, 0.375, 0.0]);
    }

    #[test]
    fn i16_converts_to_the_full_float_range() {
        let mut dst = Vec::new();
        i16_downmix_into(&[0, 32767, -32768, 16384], 1, &mut dst);
        assert_eq!(dst.len(), 4);
        assert_eq!(dst[0], 0.0);
        assert!((dst[1] - 1.0).abs() < 1e-4);
        assert!((dst[2] + 1.0).abs() < 1e-4);
        assert!((dst[3] - 0.5).abs() < 1e-4);

        // Stereo i16 averages per frame, in float range.
        i16_downmix_into(&[32767, -32767, 16384, 16384], 2, &mut dst);
        assert_eq!(dst.len(), 2);
        assert!(dst[0].abs() < 1e-4);
        assert!((dst[1] - 0.5).abs() < 1e-4);
    }

    // ---- the resampler ----

    #[test]
    fn box_mode_averages_windows_and_carries_remainders() {
        let mut r = Resampler::new(48_000, 16_000); // window 3
        let mut out = Vec::new();
        // A partial window across two calls must still average correctly.
        r.process(&[1.0, 2.0], &mut out);
        assert!(out.is_empty());
        r.process(&[3.0, 4.0, 5.0, 6.0], &mut out);
        // carry [1,2,3] → 2.0; then [4,5,6] → 5.0; remainder [nothing].
        assert_eq!(out, &[2.0, 5.0]);
        r.process(&[7.0, 8.0, 9.0], &mut out);
        assert_eq!(out, &[2.0, 5.0, 8.0]);
    }

    #[test]
    fn box_mode_preserves_a_sub_nyquist_tone() {
        // 1 kHz at 48 kHz, decimated 3:1 — well under the new 8 kHz
        // Nyquist, so the tone survives with ~box-filter attenuation.
        let input: Vec<f32> = (0..48_000)
            .map(|i| (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48_000.0).sin())
            .collect();
        let mut r = Resampler::new(48_000, 16_000);
        let mut out = Vec::new();
        r.process(&input, &mut out);
        assert_eq!(out.len(), 16_000);
        // Amplitude of the reconstructed tone (skip the first samples,
        // where the window is still filling).
        let peak = out[100..].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.9, "1 kHz tone attenuated too much: {peak}");
    }

    #[test]
    fn linear_mode_interpolates_and_carries_phase() {
        // 16k → 32k upsampling: step 0.5, linear mode.
        let mut r = Resampler::new(16_000, 32_000);
        let mut out = Vec::new();
        r.process(&[0.0, 1.0, 2.0, 3.0], &mut out);
        assert_eq!(out, &[0.0, 0.5, 1.0, 1.5, 2.0, 2.5]);
        // The phase carries across the chunk boundary: the output at
        // global position 3.0 interpolates the previous chunk's last
        // sample (3.0) with this chunk's first (4.0).
        r.process(&[4.0, 5.0], &mut out);
        assert_eq!(out.len(), 10);
        assert!((out[6] - 3.0).abs() < 1e-6);
        assert!((out[7] - 3.5).abs() < 1e-6);
        assert!((out[8] - 4.0).abs() < 1e-6);
        assert!((out[9] - 4.5).abs() < 1e-6);
    }

    #[test]
    fn integer_downsampling_picks_box_mode() {
        // 32k → 16k is an integer ratio: box averaging, not linear.
        let mut r = Resampler::new(32_000, 16_000);
        let mut out = Vec::new();
        r.process(&[0.0, 1.0, 2.0, 3.0], &mut out);
        assert_eq!(out, &[0.5, 2.5]);
    }

    #[test]
    fn non_integer_downsample_uses_linear() {
        // 44.1k → 16k is not an integer ratio; linear interpolation
        // still tracks a slow tone (this is the rare-fallback path).
        let mut r = Resampler::new(44_100, 16_000);
        let input: Vec<f32> = (0..44_100)
            .map(|i| (2.0 * std::f32::consts::PI * 500.0 * i as f32 / 44_100.0).sin())
            .collect();
        let mut out = Vec::new();
        r.process(&input, &mut out);
        // ~44100 * 16000/44100 = 16000 outputs, minus boundary effects.
        assert!((15_900..16_100).contains(&out.len()), "len {}", out.len());
        let peak = out[100..].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.9, "500 Hz tone attenuated too much: {peak}");
    }

    // ---- config picking (real cpal types, synthetic ranges) ----

    fn range(
        channels: u16,
        min: u32,
        max: u32,
        format: SampleFormat,
    ) -> SupportedStreamConfigRange {
        SupportedStreamConfigRange::new(
            channels,
            min,
            max,
            cpal::SupportedBufferSize::Unknown,
            format,
        )
    }

    #[test]
    fn pick_config_prefers_mono_f32_16k() {
        let ranges = [
            range(2, 44_100, 48_000, SampleFormat::F32), // stereo, no 16k
            range(1, 8_000, 48_000, SampleFormat::I16),  // mono i16 16k
            range(1, 8_000, 48_000, SampleFormat::F32),  // mono f32 16k ← best
        ];
        let (config, format) = pick_config(&ranges).expect("a 16k config");
        assert_eq!(config.channels(), 1);
        assert_eq!(config.sample_rate(), 16_000);
        assert_eq!(format, CapturedFormat::F32);
    }

    #[test]
    fn pick_config_falls_back_to_stereo_and_i16() {
        let ranges = [range(2, 16_000, 16_000, SampleFormat::I16)];
        let (config, format) = pick_config(&ranges).expect("stereo i16 16k");
        assert_eq!(config.channels(), 2);
        assert_eq!(format, CapturedFormat::I16);
    }

    #[test]
    fn pick_config_returns_none_when_16k_is_absent() {
        let ranges = [range(1, 44_100, 48_000, SampleFormat::F32)];
        assert!(pick_config(&ranges).is_none());
    }

    // ---- the frame pump's gating contract (pure part) ----

    /// The live-mic probe: opens the real device and reports what it
    /// actually delivers. Speak during the window — the mean RMS against
    /// the 0.012 speech floor is the first thing to check when "nothing
    /// happens" after talking. Opt-in:
    /// `cargo test live_capture_probe -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "opens the real microphone — speak during the 12 s window"]
    async fn live_capture_probe_reports_mic_levels() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let gated = Arc::new(AtomicBool::new(false));
        let handle = start_capture(gated, tx).expect("capture should open on this machine");

        let seconds = 12.0f64;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(seconds);
        let mut chunks = 0usize;
        let mut sum_rms = 0f64;
        let mut max_rms = 0f32;
        while std::time::Instant::now() < deadline {
            match tokio::time::timeout(std::time::Duration::from_millis(300), rx.recv()).await {
                Ok(Some(chunk)) => {
                    chunks += 1;
                    let rms = if chunk.is_empty() {
                        0.0
                    } else {
                        (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len() as f32).sqrt()
                    };
                    sum_rms += rms as f64;
                    max_rms = max_rms.max(rms);
                }
                Ok(None) => break,
                Err(_) => {}
            }
        }
        handle.stop();

        let mean = if chunks > 0 {
            sum_rms / chunks as f64
        } else {
            0.0
        };
        eprintln!(
            "capture probe: {chunks} chunks in {seconds}s, mean rms {mean:.4}, max rms {max_rms:.4} (speech floor {SPEECH_RMS_FLOOR})"
        );
        assert!(
            chunks > 0,
            "the microphone delivered NO audio at all — capture is structurally broken here"
        );
    }

    /// Mirror of the agent's speech floor, for the probe's log line.
    const SPEECH_RMS_FLOOR: f32 = 0.012;

    #[tokio::test]
    async fn gated_capture_drops_audio_and_clears_the_buffer() {
        // The gate lives in the cpal callback, which cannot run here —
        // but its two halves are pure: the gate check and the buffer
        // clear. Simulate the callback body directly.
        let gated = Arc::new(AtomicBool::new(true));
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<f32>>(4);
        let mut frames = Frames {
            tx,
            dropped: Arc::new(AtomicU64::new(0)),
            resampler: None,
            resampled: Vec::new(),
            carry: vec![0.0; FRAME_SAMPLES - 1],
        };

        // Gated: the partial frame is cleared and nothing is sent.
        if gated.load(Ordering::Relaxed) {
            frames.carry.clear();
        }
        assert!(frames.carry.is_empty());
        assert!(rx.try_recv().is_err());

        // Ungated: a full frame is emitted.
        gated.store(false, Ordering::Relaxed);
        frames.carry.extend_from_slice(&[0.1; FRAME_SAMPLES]);
        frames.feed(&[]);
        assert_eq!(rx.recv().await.expect("a frame").len(), FRAME_SAMPLES);
    }
}
