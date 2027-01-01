//! Voice — speech synthesis (Phonon 31M via `ptts`) and, from Stage 2 on,
//! the Voice Agent mode pipeline that lives beside it in this directory.
//!
//! This file keeps the synthesis side: it downloads the model and voice
//! assets on first use, caches them in memory, and provides the
//! `synthesize` / `speak_voice` commands for the frontend. The agent
//! modules (`state`, `capture`, `wake`, `stt`, `agent`) are siblings —
//! being descendants of this module, they can also reach the synthesis
//! internals (worker channel, voice resolution) without new visibility.

pub mod agent;
pub mod capture;
pub mod state;
pub mod stt;
pub mod wake;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use once_cell::sync::OnceCell;
use ptts::{
    checkpoint::read_config,
    preprocess::Lang,
    synth::{SpeechOptions, Synth, SynthBuilder},
};
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tauri::State;
use thiserror::Error;
use tokio::sync::Mutex;

use crate::download::{save_response_to, DownloadProgress, FileCheck};

/// Global cache for the loaded Phonon Synth instance.
static SYNTH_CACHE: OnceCell<Arc<Mutex<Option<Synth>>>> = OnceCell::new();

/// Which voice to use for synthesis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VoiceId {
    /// The built-in default voice shipped with Phonon 31M.
    BuiltIn,
    /// The JerryV2 custom voice (assets/voice/JerryV2.safetensors).
    JerryV2,
}

/// Where voice assets live on disk.
fn voice_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("voice")
}

fn model_file_path(data_dir: &Path) -> PathBuf {
    voice_dir(data_dir).join("phonon-31m-en-q8.gguf")
}

fn model_config_path(data_dir: &Path) -> PathBuf {
    voice_dir(data_dir).join("config.json")
}

fn builtin_voice_path(data_dir: &Path) -> PathBuf {
    voice_dir(data_dir).join("default-voice.safetensors")
}

fn jerryv2_voice_path(data_dir: &Path) -> PathBuf {
    voice_dir(data_dir).join("JerryV2.safetensors")
}

fn tokenizer_path(data_dir: &Path) -> PathBuf {
    voice_dir(data_dir).join("tokenizer.json")
}

/// Download URLs (verified against Hugging Face).
///
/// The local file keeps its own name (`phonon-31m-en-q8.gguf`) even
/// though upstream renamed the asset to `model.q8.gguf` in December
/// 2026: the local name is what `model_file_path()` has always handed to
/// the synthesiser, so leaving it alone means anyone who already has the
/// file keeps it instead of downloading 64 MB again.
const MODEL_URL: &str =
    "https://huggingface.co/gradium/phonon-31m-en/resolve/main/model.q8.gguf?download=true";
const MODEL_BYTES: u64 = 64_512_352; // q8 GGUF

const CONFIG_URL: &str =
    "https://huggingface.co/gradium/phonon-31m-en/resolve/main/config.json?download=true";
const CONFIG_BYTES: u64 = 4_634;

const TOKENIZER_URL: &str =
    "https://huggingface.co/gradium/phonon-31m-en/resolve/main/tokenizer.json?download=true";
const TOKENIZER_BYTES: u64 = 277_967;

const BUILTIN_VOICE_URL: &str = "https://huggingface.co/gradium/phonon-31m-en/resolve/main/default-voice.safetensors?download=true";
const BUILTIN_VOICE_BYTES: u64 = 256_136;

/// Status of voice assets for the frontend.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum VoiceAssetsStatus {
    Missing,
    Downloading { progress: f32 },
    Ready,
    Error { message: String },
}

/// Errors that can occur during voice operations.
#[derive(Debug, Error)]
pub enum VoiceError {
    #[error("download failed: {0}")]
    Download(String),
    #[error("initialization failed: {0}")]
    Init(String),
    #[error("synthesis failed: {0}")]
    Synthesis(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

impl VoiceError {
    fn user_message(&self) -> String {
        match self {
            VoiceError::Download(msg) => format!("Couldn't download voice assets: {}", msg),
            VoiceError::Init(msg) => format!("Couldn't initialize voice engine: {}", msg),
            VoiceError::Synthesis(msg) => format!("Couldn't generate speech: {}", msg),
            VoiceError::Io(err) => format!("File error: {}", err),
        }
    }
}

/// Audio buffer returned by synthesis.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioBuffer {
    /// Raw PCM samples (interleaved if stereo).
    pub samples: Vec<f32>,
    /// Sample rate in Hz (Phonon 31M outputs 24000 Hz).
    pub sample_rate: u32,
    /// Number of channels (1 for mono, 2 for stereo).
    pub channels: u16,
}

/// Get or initialize the global synth cache.
fn get_synth_cache() -> Arc<Mutex<Option<Synth>>> {
    SYNTH_CACHE
        .get_or_init(|| Arc::new(Mutex::new(None)))
        .clone()
}

/// Ensure the voice directory exists.
async fn ensure_voice_dir(data_dir: &Path) -> Result<PathBuf, VoiceError> {
    let dir = voice_dir(data_dir);
    tokio::fs::create_dir_all(&dir).await?;
    Ok(dir)
}

/// Download a file with progress reporting, reusing the download infrastructure.
async fn download_with_progress(
    url: &str,
    dest: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    check: FileCheck,
    on_progress: impl FnMut(u64, u64) + Send,
) -> Result<u64, VoiceError> {
    let response = reqwest::Client::new()
        .get(url)
        .send()
        .await
        .map_err(|e| VoiceError::Download(format!("network error: {}", e)))?;

    // A file that upstream renamed or removed answers 404 with a short
    // text body, which the GGUF check downstream would report as "that
    // link doesn't point to a model file" — advice the user cannot act
    // on, because these links are ours, not theirs. Say what happened.
    if !response.status().is_success() {
        return Err(VoiceError::Download(
            "the voice files are not available from the server right now. \
             Please try again later."
                .to_string(),
        ));
    }

    if let Some(total) = response.content_length() {
        let parent = dest.parent().unwrap_or(Path::new("."));
        let free = std::fs::metadata(parent)
            .and_then(|_| fs4::available_space(parent))
            .unwrap_or(u64::MAX);
        if total > free {
            return Err(VoiceError::Download(format!(
                "Need {} but only {} free",
                format_bytes(total),
                format_bytes(free)
            )));
        }
    }

    let received = save_response_to(response, dest, cancel, check, on_progress)
        .await
        .map_err(|e| VoiceError::Download(e.user_message()))?;

    Ok(received)
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1_000_000_000.0)
    } else if bytes >= 1_000_000 {
        format!("{} MB", (bytes as f64 / 1_000_000.0).round() as u64)
    } else if bytes >= 1_000 {
        format!("{} KB", (bytes as f64 / 1_000.0).round() as u64)
    } else {
        format!("{} bytes", bytes)
    }
}

/// Download all required voice assets.
async fn download_voice_assets_internal(
    data_dir: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    progress_tx: Option<Channel<DownloadProgress>>,
) -> Result<(), VoiceError> {
    ensure_voice_dir(data_dir).await?;

    let files = [
        (MODEL_URL, model_file_path(data_dir), MODEL_BYTES),
        (CONFIG_URL, model_config_path(data_dir), CONFIG_BYTES),
        (TOKENIZER_URL, tokenizer_path(data_dir), TOKENIZER_BYTES),
        (
            BUILTIN_VOICE_URL,
            builtin_voice_path(data_dir),
            BUILTIN_VOICE_BYTES,
        ),
    ];

    let total_bytes: u64 = files.iter().map(|(_, _, b)| *b).sum();

    // Bytes already behind us, so the four files report one steady bar.
    // Without this the counter restarted at zero for every file, so the
    // toast jumped 94% → 0% → 4% and never reached 100%.
    let mut finished: u64 = 0;

    for (url, dest, _expected_bytes) in files {
        if dest.exists() {
            finished += std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
            if let Some(tx) = &progress_tx {
                let _ = tx.send(DownloadProgress {
                    received: finished,
                    total: total_bytes,
                });
            }
            continue;
        }

        if let Some(tx) = &progress_tx {
            let _ = tx.send(DownloadProgress {
                received: finished,
                total: total_bytes,
            });
        }

        let progress_wrapper = |received: u64, _total: u64| {
            if let Some(tx) = &progress_tx {
                let _ = tx.send(DownloadProgress {
                    received: finished + received,
                    total: total_bytes,
                });
            }
        };

        // Only the model is a GGUF. The config, tokenizer and voice
        // embeddings are ordinary files and must never be held to the
        // magic-byte check — that is what made every voice download fail.
        let check = if dest.extension().and_then(|e| e.to_str()) == Some("gguf") {
            FileCheck::Gguf
        } else {
            FileCheck::Any
        };
        download_with_progress(url, &dest, cancel, check, progress_wrapper).await?;
        finished += std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    }

    // Land on a whole bar. The byte counts above match the files exactly
    // today, but a file that grows upstream would otherwise leave the
    // progress stuck just short of done forever.
    if let Some(tx) = &progress_tx {
        let _ = tx.send(DownloadProgress {
            received: total_bytes,
            total: total_bytes,
        });
    }

    // JerryV2 voice is bundled with the app - copy from assets if not present
    let jerryv2_path = jerryv2_voice_path(data_dir);
    if !jerryv2_path.exists() {
        if let Some(bundled) = bundled_jerryv2() {
            tokio::fs::copy(&bundled, &jerryv2_path).await?;
        }
        // Not finding it is not fatal: voice_name_for() falls back to
        // the built-in voice, so Jerry still speaks.
    }

    Ok(())
}

/// The bundled JerryV2 voice, if it can be found. Checked in order of
/// how likely each place is to be right:
///
/// 1. the working directory — a run started from the repository root,
/// 2. beside the executable — a packaged build,
/// 3. the crate's own directory at build time. `CARGO_MANIFEST_DIR` is
///    baked in by rustc, so this candidate does not care where the app
///    is launched from.
///
/// Candidate 3 is the one that actually matters: `cargo tauri dev` and
/// `./target/debug/jerry` both run with `src-tauri/` as the working
/// directory, where `assets/voice/` does not exist, and the executable
/// sits in `target/debug/` with no `assets/` above it either. Before
/// this, every launch from the normal place silently skipped the copy,
/// the synthesiser was built without Jerry's voice, and every line
/// he tried to speak failed.
fn bundled_jerryv2() -> Option<PathBuf> {
    let mut candidates = vec![PathBuf::from("assets/voice/JerryV2.safetensors")];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("../assets/voice/JerryV2.safetensors"));
        }
    }
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../assets/voice/JerryV2.safetensors"),
    );
    candidates.into_iter().find(|path| path.exists())
}

/// Which synthesiser voice to actually ask for. Jerry's formal voice requests his
/// own voice, but that file is optional — when it is missing the line
/// must still be spoken, just with the built-in voice. Silence is never
/// the right fallback for a greeting.
fn voice_name_for(data_dir: &Path, voice_id: VoiceId) -> &'static str {
    match voice_id {
        VoiceId::BuiltIn => "builtin",
        VoiceId::JerryV2 if jerryv2_voice_path(data_dir).exists() => "jerryv2",
        VoiceId::JerryV2 => "builtin",
    }
}

/// Load the Synth into the cache.
async fn load_synth_into_cache(data_dir: &Path) -> Result<(), VoiceError> {
    let model_path = model_file_path(data_dir);
    let config_path = model_config_path(data_dir);
    let tokenizer_path = tokenizer_path(data_dir);
    let builtin_voice_path = builtin_voice_path(data_dir);
    let jerryv2_path = jerryv2_voice_path(data_dir);

    // Load config
    let config =
        read_config(&config_path).map_err(|e| VoiceError::Init(format!("read config: {}", e)))?;

    // Build Synth
    let mut builder = SynthBuilder::new(config, &model_path, Lang::En)
        .tokenizer_file(&tokenizer_path)
        .add_voice("builtin", &builtin_voice_path);

    if jerryv2_path.exists() {
        builder = builder.add_voice("jerryv2", &jerryv2_path);
    }

    let synth = builder
        .build()
        .map_err(|e| VoiceError::Init(format!("build synth: {}", e)))?;

    let cache = get_synth_cache();
    let mut guard = cache.lock().await;
    *guard = Some(synth);

    Ok(())
}

/// Initialize voice assets: download if needed, then load into memory.
pub async fn ensure_voice_assets(
    data_dir: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    progress_tx: Option<Channel<DownloadProgress>>,
) -> Result<(), VoiceError> {
    download_voice_assets_internal(data_dir, cancel, progress_tx).await?;
    load_synth_into_cache(data_dir).await?;
    Ok(())
}

/// Synthesize speech from text using the specified voice.
pub async fn synthesize(
    data_dir: &Path,
    text: &str,
    voice_id: VoiceId,
) -> Result<AudioBuffer, VoiceError> {
    // Ensure synth is loaded
    {
        let cache = get_synth_cache();
        let guard = cache.lock().await;
        if guard.is_none() {
            drop(guard);
            load_synth_into_cache(data_dir).await?;
        }
    }

    let cache = get_synth_cache();
    let guard = cache.lock().await;
    let synth = guard
        .as_ref()
        .ok_or_else(|| VoiceError::Init("synth not loaded".into()))?;

    let voice_name = voice_name_for(data_dir, voice_id);

    // Synthesize using ptts
    let opts = SpeechOptions::default().voice(voice_name);
    let pcm = synth
        .say_with(text, &opts)
        .map_err(|e| VoiceError::Synthesis(e.to_string()))?;

    let sample_rate = synth.sample_rate();
    let channels = 1; // Phonon outputs mono

    Ok(AudioBuffer {
        samples: pcm,
        sample_rate,
        channels,
    })
}

/// Check if voice assets are downloaded and ready.
pub fn voice_assets_status(data_dir: &Path) -> VoiceAssetsStatus {
    let model_path = model_file_path(data_dir);
    let config_path = model_config_path(data_dir);
    let tokenizer_path = tokenizer_path(data_dir);
    let builtin_voice_path = builtin_voice_path(data_dir);

    if model_path.exists()
        && config_path.exists()
        && tokenizer_path.exists()
        && builtin_voice_path.exists()
    {
        VoiceAssetsStatus::Ready
    } else {
        VoiceAssetsStatus::Missing
    }
}

/// Tauri command: get voice assets status.
#[tauri::command]
pub async fn get_voice_assets_status(
    state: State<'_, crate::AppState>,
) -> Result<VoiceAssetsStatus, String> {
    let _key = state.unlocked_key()?;
    let _config = state.store.read_config()?;
    let status = voice_assets_status(&state.store.data_dir);
    Ok(status)
}

/// Tauri command: synthesize voice.
#[tauri::command]
pub async fn synthesize_voice(
    text: String,
    voice: String,
    state: State<'_, crate::AppState>,
) -> Result<AudioBuffer, String> {
    state.unlocked_key()?;

    let voice_id = match voice.as_str() {
        "builtin" => VoiceId::BuiltIn,
        "jerryv2" => VoiceId::JerryV2,
        _ => return Err("Unknown voice. Use 'builtin' or 'jerryv2'.".into()),
    };

    synthesize(&state.store.data_dir, &text, voice_id)
        .await
        .map_err(|e| e.user_message())
}

/// Tauri command: download voice assets with progress.
#[tauri::command]
pub async fn download_voice_assets(
    channel: Channel<DownloadProgress>,
    state: State<'_, crate::AppState>,
) -> Result<VoiceAssetsStatus, String> {
    state.unlocked_key()?;

    let cancel = std::sync::atomic::AtomicBool::new(false);
    ensure_voice_assets(&state.store.data_dir, &cancel, Some(channel))
        .await
        .map_err(|e| e.user_message())?;

    Ok(voice_assets_status(&state.store.data_dir))
}

/// Tauri command: cancel voice assets download.
#[tauri::command]
pub fn cancel_voice_download(state: State<'_, crate::AppState>) {
    state
        .download_cancel
        .store(true, std::sync::atomic::Ordering::SeqCst);
}

/* ============================================================
Native playback — Jerry owns the speakers (rodio → PipeWire).

WebKit's AudioContext carried nothing but digital silence on
real hardware (a live 24 kHz stream whose monitor capture read
peak 0.0000), so playback moved into Rust: a dedicated thread
owns the audio device, the Synth streams PCM chunks straight
into rodio's queue, and the frontend hears about progress
through a Channel. The old synthesize-then-play path stays as
the automatic fallback for machines where the audio device
cannot be opened.
============================================================ */

/// One instruction for the playback thread.
enum VoiceCmd {
    /// Synthesize `text` and stream it to the speakers.
    Speak {
        text: String,
        /// Resolved voice name (`builtin` / `jerryv2`) — resolved by the
        /// command, which is the only side that knows the data dir.
        voice: String,
        volume: f32,
        events: Channel<VoiceEvent>,
    },
    /// Cut off whatever is playing.
    Stop,
}

/// Progress messages sent to the frontend while a line plays.
///
/// Public because it appears in the `speak_voice` command signature.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum VoiceEvent {
    /// Synthesis has started; the first chunks are on their way.
    Started,
    /// Loudness right now (0..=1, volume applied), ~30×/s — feeds the
    /// ambient animation's audio reactivity.
    Rms { value: f32 },
    /// The line finished, was stopped, or failed. The last message
    /// for a Speak; `stopped` distinguishes the user cutting it off.
    Finished {
        stopped: bool,
        error: Option<String>,
    },
}

/// Sender to the playback thread, starting it on first use.
///
/// `Err` here means the audio device could not be opened at all — the
/// frontend treats that as its cue to fall back to the Web Audio path.
static VOICE_TX: OnceCell<Result<std::sync::mpsc::Sender<VoiceCmd>, String>> = OnceCell::new();

fn voice_worker_tx() -> Result<&'static std::sync::mpsc::Sender<VoiceCmd>, String> {
    VOICE_TX
        .get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<VoiceCmd>();
            match spawn_voice_worker(rx) {
                Ok(()) => Ok(tx),
                Err(e) => Err(e),
            }
        })
        .as_ref()
        .map_err(|e| e.clone())
}

/// Open the audio device and run the playback loop forever.
fn spawn_voice_worker(rx: std::sync::mpsc::Receiver<VoiceCmd>) -> Result<(), String> {
    let device = rodio::DeviceSinkBuilder::open_default_sink()
        .map_err(|e| format!("couldn't open the audio device: {e}"))?;

    std::thread::Builder::new()
        .name("jerry-voice-out".into())
        .spawn(move || {
            eprintln!("voice: audio thread running on the system default output");
            // Kept alive for the thread's lifetime: dropping it closes
            // the device.
            let device = device;
            let cache = get_synth_cache();
            // Each line gets a fresh Player on the shared mixer — a new
            // queue with clean semantics, and stopping the old one cannot
            // bleed into the new line.
            let mut current: Option<rodio::Player> = None;

            while let Ok(cmd) = rx.recv() {
                match cmd {
                    VoiceCmd::Stop => {
                        if let Some(player) = &current {
                            player.stop();
                        }
                    }
                    VoiceCmd::Speak {
                        text,
                        voice,
                        volume,
                        events,
                    } => {
                        // Cut whatever is playing before the new line.
                        if let Some(player) = &current {
                            player.stop();
                        }
                        // A Speak that raced in while another line was
                        // generating was deferred, not dropped — it plays
                        // next, which is what the caller asked for.
                        let mut pending = Some((text, voice, volume, events));
                        while let Some((text, voice, volume, events)) = pending.take() {
                            let player = rodio::Player::connect_new(device.mixer());
                            pending =
                                speak_into_sink(&cache, &player, &rx, text, voice, volume, events);
                            current = Some(player);
                            if pending.is_none() {
                                break;
                            }
                        }
                    }
                }
            }
        })
        .map_err(|e| format!("couldn't start the audio thread: {e}"))
        .map(|_| ())
}

/// Synthesize `text` and stream the PCM chunks into `player`, reporting
/// progress on `events`. Blocks the playback thread for the whole line —
/// that is its job. Returns a `Speak` command that raced in mid-line, if
/// one arrived; the caller cuts this line off and plays it next.
fn speak_into_sink(
    cache: &Arc<Mutex<Option<Synth>>>,
    player: &rodio::Player,
    rx: &std::sync::mpsc::Receiver<VoiceCmd>,
    text: String,
    voice: String,
    volume: f32,
    events: Channel<VoiceEvent>,
) -> Option<(String, String, f32, Channel<VoiceEvent>)> {
    player.set_volume(volume.clamp(0.0, 1.0));
    let _ = events.send(VoiceEvent::Started);

    // The frontend always runs the assets download before speaking, so
    // an empty cache here means the model never loaded — report and let
    // the caller fall back rather than hang.
    let guard = cache.blocking_lock();
    let Some(synth) = guard.as_ref() else {
        let _ = events.send(VoiceEvent::Finished {
            stopped: false,
            error: Some("the voice model is not loaded yet".into()),
        });
        return None;
    };

    let opts = SpeechOptions::default().voice(voice);
    let mut stream = match synth.stream_with(&text, &opts) {
        Ok(stream) => stream,
        Err(e) => {
            let _ = events.send(VoiceEvent::Finished {
                stopped: false,
                error: Some(format!("synthesis failed: {e}")),
            });
            return None;
        }
    };
    let sample_rate = stream.sample_rate();
    // RMS is reported about thirty times a second — enough for a fluid
    // ambient reaction without flooding the IPC channel.
    let rms_every = (sample_rate as f64 / 30.0).max(1.0);
    let mut samples_since_rms = 0f64;
    let mut stopped = false;
    // The played audio is kept so the drain phase can keep reporting the
    // envelope at the playhead — synthesis finishes before the speaker
    // does, and the animation must follow the audible part.
    let mut played: Vec<f32> = Vec::new();
    let mut playback_start: Option<std::time::Instant> = None;

    let mut deferred: Option<(String, String, f32, Channel<VoiceEvent>)> = None;
    for chunk in stream.by_ref() {
        // A Stop (or a second Speak — "say this now") mid-line cuts this
        // one off; the new Speak is returned so the caller plays it next.
        loop {
            match rx.try_recv() {
                Ok(VoiceCmd::Stop) => stopped = true,
                Ok(VoiceCmd::Speak {
                    text,
                    voice,
                    volume,
                    events,
                }) => {
                    deferred = Some((text, voice, volume, events));
                    stopped = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => stopped = true,
            }
            if stopped {
                break;
            }
        }
        if stopped {
            player.stop();
            break;
        }

        match chunk {
            Ok(pcm) => {
                let chunk_rms = chunk_rms(&pcm) * volume.clamp(0.0, 1.0);
                samples_since_rms += pcm.len() as f64;
                if samples_since_rms >= rms_every {
                    samples_since_rms = 0.0;
                    let _ = events.send(VoiceEvent::Rms { value: chunk_rms });
                }
                if playback_start.is_none() {
                    playback_start = Some(std::time::Instant::now());
                }
                played.extend_from_slice(&pcm);
                // rodio 0.23 takes NonZero channel counts and rates; the
                // sample data itself stays plain f32.
                let channels = std::num::NonZeroU16::new(1).expect("mono is not zero");
                let rate = std::num::NonZeroU32::new(sample_rate).expect("sample rate is not zero");
                player.append(rodio::buffer::SamplesBuffer::new(channels, rate, pcm));
            }
            Err(e) => {
                player.stop();
                let _ = events.send(VoiceEvent::Finished {
                    stopped: false,
                    error: Some(format!("synthesis failed: {e}")),
                });
                return deferred;
            }
        }
    }

    if stopped {
        let _ = events.send(VoiceEvent::Finished {
            stopped: true,
            error: None,
        });
        return deferred;
    }

    // Generation is done but the queue may still be playing — wait for
    // the speaker to actually fall silent before declaring the line
    // finished, so the frontend's Stop button and state machine switch
    // over at the audible end, not at the synthesis end. Stays
    // responsive to Stop the whole time.
    loop {
        if player.empty() {
            break;
        }
        match rx.try_recv() {
            Ok(VoiceCmd::Stop) => {
                player.stop();
                let _ = events.send(VoiceEvent::Finished {
                    stopped: true,
                    error: None,
                });
                return deferred;
            }
            Ok(VoiceCmd::Speak {
                text: next_text,
                voice: next_voice,
                volume: next_volume,
                events: next_events,
            }) => {
                deferred = Some((next_text, next_voice, next_volume, next_events));
                // The new line takes over; report this line as cut off so
                // its listener resets its UI. `events` is the current
                // line's channel; the matched one now lives in `deferred`.
                player.stop();
                let _ = events.send(VoiceEvent::Finished {
                    stopped: true,
                    error: None,
                });
                return deferred;
            }
            // Nothing waiting (or the command layer is gone): the queued
            // audio still plays to the end either way, and the envelope
            // keeps flowing from the audio at the playhead.
            Err(_) => {
                if let Some(start) = playback_start {
                    let pos = (start.elapsed().as_secs_f64() * sample_rate as f64) as usize;
                    if pos < played.len() {
                        let window =
                            &played[pos..(pos + sample_rate as usize / 20).min(played.len())];
                        let _ = events.send(VoiceEvent::Rms {
                            value: chunk_rms(window) * volume.clamp(0.0, 1.0),
                        });
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(33));
            }
        }
    }
    let _ = events.send(VoiceEvent::Finished {
        stopped: false,
        error: None,
    });
    deferred
}

/// Loudness of a PCM chunk (0..≈1 for ordinary speech), the same
/// envelope the ambient animation follows.
fn chunk_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f32 = samples.iter().map(|s| s * s).sum();
    (sum / samples.len() as f32).sqrt()
}

/// Tauri command: speak a line through the native output. Returns as
/// soon as the line is queued; progress arrives on `on_event`.
#[tauri::command]
pub async fn speak_voice(
    text: String,
    voice: String,
    volume: f32,
    on_event: Channel<VoiceEvent>,
    state: State<'_, crate::AppState>,
) -> Result<(), String> {
    state.unlocked_key()?;

    let voice_name = match voice.as_str() {
        "builtin" => "builtin",
        "jerryv2" => voice_name_for(&state.store.data_dir, VoiceId::JerryV2),
        _ => return Err("Unknown voice. Use 'builtin' or 'jerryv2'.".into()),
    };

    // The first line of a session pays the model load. Doing it here
    // (awaited) keeps the native path self-sufficient: without this an
    // empty cache made the worker report "not loaded", the frontend
    // fell back to Web Audio, and the user waited out a full-line
    // synthesis before hearing a word.
    {
        let cache = get_synth_cache();
        let missing = cache.lock().await.is_none();
        if missing {
            load_synth_into_cache(&state.store.data_dir)
                .await
                .map_err(|e| e.user_message())?;
        }
    }

    let tx = match voice_worker_tx() {
        Ok(tx) => tx,
        Err(e) => {
            // The one failure the user can act on — say it in plain words
            // and leave a trace for diagnosis.
            eprintln!("voice: native playback unavailable: {e}");
            return Err(e);
        }
    };
    eprintln!(
        "voice: speak_voice queued ({} chars, voice {}, volume {:.2})",
        text.len(),
        voice_name,
        volume
    );
    tx.send(VoiceCmd::Speak {
        text,
        voice: voice_name.to_string(),
        volume: volume.clamp(0.0, 1.0),
        events: on_event,
    })
    .map_err(|_| "The voice engine stopped running. Restart Jerry and try again.".into())
}

/// Tauri command: stop native playback immediately.
#[tauri::command]
pub fn stop_voice(state: State<'_, crate::AppState>) {
    let _ = state;
    if let Some(Ok(tx)) = VOICE_TX.get() {
        let _ = tx.send(VoiceCmd::Stop);
    }
}

/// Tauri command: load the voice model into memory ahead of the first
/// line. The welcome tour calls this the moment it opens so the greeting
/// never stalls on loading; a no-op once warm.
#[tauri::command]
pub async fn warm_voice(state: State<'_, crate::AppState>) -> Result<(), String> {
    state.unlocked_key()?;
    let cache = get_synth_cache();
    let missing = cache.lock().await.is_none();
    if missing {
        load_synth_into_cache(&state.store.data_dir)
            .await
            .map_err(|e| e.user_message())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    fn temp_data_dir() -> PathBuf {
        let dir = env::temp_dir().join(format!("jerry-voice-test-{}", crate::store::now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn voice_id_serialization() {
        let builtin = VoiceId::BuiltIn;
        let jerryv2 = VoiceId::JerryV2;

        let builtin_json = serde_json::to_string(&builtin).unwrap();
        let jerryv2_json = serde_json::to_string(&jerryv2).unwrap();

        assert_eq!(builtin_json, "\"builtin\"");
        assert_eq!(jerryv2_json, "\"jerryv2\"");

        let parsed_builtin: VoiceId = serde_json::from_str(&builtin_json).unwrap();
        let parsed_jerryv2: VoiceId = serde_json::from_str(&jerryv2_json).unwrap();

        assert_eq!(parsed_builtin, VoiceId::BuiltIn);
        assert_eq!(parsed_jerryv2, VoiceId::JerryV2);
    }

    #[test]
    fn audio_buffer_serialization() {
        let buffer = AudioBuffer {
            samples: vec![0.1, 0.2, 0.3],
            sample_rate: 24000,
            channels: 1,
        };

        let json = serde_json::to_string(&buffer).unwrap();
        let parsed: AudioBuffer = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed.samples, buffer.samples);
        assert_eq!(parsed.sample_rate, buffer.sample_rate);
        assert_eq!(parsed.channels, buffer.channels);
    }

    /// The RMS envelope drives the ambient animation: constant amplitude
    /// in, that amplitude out; silence in, zero out.
    #[test]
    fn chunk_rms_measures_loudness() {
        // A constant ±0.5 square wave has RMS exactly 0.5.
        let loud: Vec<f32> = (0..480)
            .map(|i| if i % 2 == 0 { 0.5 } else { -0.5 })
            .collect();
        assert!((chunk_rms(&loud) - 0.5).abs() < 1e-6);

        assert_eq!(chunk_rms(&[]), 0.0);
        assert_eq!(chunk_rms(&[0.0; 480]), 0.0);

        // A quieter wave must read quieter — the animation dims with it.
        let quiet: Vec<f32> = (0..480)
            .map(|i| if i % 2 == 0 { 0.1 } else { -0.1 })
            .collect();
        assert!(chunk_rms(&quiet) < chunk_rms(&loud));
    }

    /// The frontend matches on `event` names and fields, so the wire
    /// format is a contract: started / rms / finished, snake-cased.
    #[test]
    fn voice_events_serialize_to_the_wire_format() {
        let started = serde_json::to_string(&VoiceEvent::Started).unwrap();
        assert_eq!(started, r#"{"event":"started"}"#);

        let rms = serde_json::to_string(&VoiceEvent::Rms { value: 0.42 }).unwrap();
        assert_eq!(rms, r#"{"event":"rms","value":0.42}"#);

        let done = serde_json::to_string(&VoiceEvent::Finished {
            stopped: false,
            error: None,
        })
        .unwrap();
        assert_eq!(done, r#"{"event":"finished","stopped":false,"error":null}"#);

        let failed = serde_json::to_string(&VoiceEvent::Finished {
            stopped: true,
            error: Some("device gone".into()),
        })
        .unwrap();
        assert!(failed.contains(r#""event":"finished""#) && failed.contains("device gone"));
    }

    #[test]
    fn voice_assets_status_variants() {
        let missing = VoiceAssetsStatus::Missing;
        let ready = VoiceAssetsStatus::Ready;
        let downloading = VoiceAssetsStatus::Downloading { progress: 0.5 };
        let error = VoiceAssetsStatus::Error {
            message: "test".into(),
        };

        let missing_json = serde_json::to_string(&missing).unwrap();
        let ready_json = serde_json::to_string(&ready).unwrap();
        let downloading_json = serde_json::to_string(&downloading).unwrap();
        let error_json = serde_json::to_string(&error).unwrap();

        assert!(missing_json.contains("missing"));
        assert!(ready_json.contains("ready"));
        assert!(downloading_json.contains("downloading"));
        assert!(error_json.contains("error"));
    }

    /// The bundled voice must be findable from the working directory the
    /// app actually runs with (`src-tauri/`), not just the repository root.
    #[test]
    fn bundled_voice_is_findable_from_the_build() {
        let path = bundled_jerryv2().expect("assets/voice/JerryV2.safetensors ships with the repo");
        assert!(path.exists(), "{path:?} does not exist");
        assert!(path.ends_with("assets/voice/JerryV2.safetensors"));
    }

    /// Asking for Jerry's voice when his file is absent must fall back
    /// to the built-in voice, never to silence.
    #[test]
    fn missing_custom_voice_falls_back_to_builtin() {
        let dir = temp_data_dir();
        assert_eq!(voice_name_for(&dir, VoiceId::JerryV2), "builtin");

        // Once the file exists (simulated here), the custom voice is used.
        let voice_path = jerryv2_voice_path(&dir);
        std::fs::create_dir_all(voice_dir(&dir)).unwrap();
        std::fs::write(&voice_path, b"fake").unwrap();
        assert_eq!(voice_name_for(&dir, VoiceId::JerryV2), "jerryv2");
        assert_eq!(voice_name_for(&dir, VoiceId::BuiltIn), "builtin");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Downloads the real Phonon voice model and synthesises a real line,
    /// then checks the audio actually came back. This is the only test
    /// that proves Jerry can speak on the native side — in particular
    /// that the bundled JerryV2 voice was found and copied, which the
    /// browser preview can never exercise (it has no backend).
    ///
    /// Ignored by default so normal test runs stay offline and fast;
    /// run explicitly with `cargo test live_voice -- --ignored`.
    /// Assets are cached under /tmp/opencode so re-runs are quick.
    /// Each live voice test needs its **own** data dir. They used to share
    /// one hardcoded path and both started with `remove_dir_all`, so under
    /// a parallel `cargo test -- --ignored` one test wiped the directory
    /// the other was mid-download into — the loser died with
    /// "couldn't save the model file (No such file or directory)". It only
    /// ever surfaced when the whole ignored set ran at once (CI), because
    /// the documented local invocations name a single test.
    fn voice_test_dir(tag: &str) -> PathBuf {
        let dir = PathBuf::from(format!("/tmp/opencode/jerry-test-voice-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("voice data dir");
        dir
    }

    #[tokio::test]
    #[ignore = "downloads the ~65 MB Phonon voice model, then synthesises real audio"]
    async fn live_voice_synthesises_a_real_line() {
        let dir = voice_test_dir("synth");

        let cancel = std::sync::atomic::AtomicBool::new(false);
        ensure_voice_assets(&dir, &cancel, None)
            .await
            .expect("voice assets should download");

        assert!(
            matches!(voice_assets_status(&dir), VoiceAssetsStatus::Ready),
            "voice assets not ready after download"
        );
        assert!(
            jerryv2_voice_path(&dir).exists(),
            "the bundled JerryV2 voice was never copied into the data dir — \
             Jerry's custom voice would silently fall back to the built-in voice"
        );

        let line = "Good evening, sir. Welcome to Jerry.";
        let buffer = synthesize(&dir, line, VoiceId::JerryV2)
            .await
            .expect("synthesis should succeed");

        assert!(buffer.sample_rate > 0, "bad sample rate");
        assert_eq!(buffer.channels, 1, "Phonon outputs mono");
        assert!(!buffer.samples.is_empty(), "no audio was produced");
        // A real sentence is a couple of seconds of audio; anything under
        // half a second means the synthesiser returned a stub.
        let seconds = buffer.samples.len() as f32 / buffer.sample_rate as f32;
        assert!(
            seconds > 0.5,
            "audio too short to be the sentence: {seconds:.2}s"
        );

        // It must not be digital silence.
        let peak = buffer.samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.01, "audio is silent (peak {peak})");
        println!(
            "live_voice: {seconds:.2}s at {} Hz, peak {peak:.3}",
            buffer.sample_rate
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Native playback, end to end: the same worker the app uses, the
    /// real audio device, real streamed chunks. Actually audible while
    /// it runs — this test plays a sentence through the speakers and
    /// fails if the line never finishes, errors out, or carries no
    /// loudness events for the ambient animation.
    #[tokio::test]
    #[ignore = "plays a sentence through the real audio device (needs speakers)"]
    async fn live_voice_plays_natively() {
        // Open the speaker *before* downloading anything: a headless
        // machine (a CI runner has no sound card) can't play, and the
        // ~65 MB download would be wasted. When there is no device the
        // test reports why and passes — but if a device does open, every
        // assertion below is a hard failure, exactly as before.
        let (tx, rx) = std::sync::mpsc::channel::<VoiceCmd>();
        if let Err(reason) = spawn_voice_worker(rx) {
            println!("skipping live_voice_plays_natively: no usable audio device ({reason})");
            return;
        }

        let dir = voice_test_dir("play");

        let cancel = std::sync::atomic::AtomicBool::new(false);
        ensure_voice_assets(&dir, &cancel, None)
            .await
            .expect("voice assets should download");

        // Collect the wire events the frontend would receive.
        let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let collector = Arc::clone(&seen);
        let channel = Channel::new(move |body| {
            let text = match body {
                tauri::ipc::InvokeResponseBody::Json(value) => value.to_string(),
                tauri::ipc::InvokeResponseBody::Raw(bytes) => {
                    String::from_utf8_lossy(&bytes).into_owned()
                }
            };
            collector.lock().unwrap().push(text);
            Ok(())
        });

        tx.send(VoiceCmd::Speak {
            text: "Jerry speaks straight from the engine now.".into(),
            voice: "builtin".into(),
            volume: 0.8,
            events: channel,
        })
        .expect("the worker should be alive");

        // A line takes a few seconds; give it a minute before giving up.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let got = seen.lock().unwrap().clone();
            let finished = got.iter().any(|e| e.contains("\"finished\""));
            assert!(
                finished || std::time::Instant::now() < deadline,
                "worker never reported finished; got {got:?}"
            );
            if finished {
                assert!(
                    !got.iter()
                        .any(|e| e.contains("\"finished\"") && !e.contains("\"error\":null")),
                    "playback should not error: {got:?}"
                );
                assert!(
                    got.iter().any(|e| e.contains("\"rms\"")),
                    "loudness events feed the ambient animation; got {got:?}"
                );
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
