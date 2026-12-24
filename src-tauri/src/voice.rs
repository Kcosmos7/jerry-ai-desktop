//! Voice synthesis using Phonon 31M via the `ptts` crate.
//!
//! Downloads the model and voice assets on first use, caches them in memory,
//! and provides a `synthesize` command for the frontend.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use once_cell::sync::OnceCell;
use ptts::{
    checkpoint::read_config,
    preprocess::{Lang, Normalize},
    synth::{Synth, SynthBuilder, SpeechOptions},
    Error as PttsError,
};
use serde::{Deserialize, Serialize};
use tauri::{State};
use tauri::ipc::Channel;
use thiserror::Error;
use tokio::sync::Mutex;

use crate::download::{DownloadProgress, FileCheck, save_response_to};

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

impl VoiceId {
    fn as_str(&self) -> &'static str {
        match self {
            VoiceId::BuiltIn => "builtin",
            VoiceId::JerryV2 => "jerryv2",
        }
    }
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
const MODEL_URL: &str = "https://huggingface.co/gradium/phonon-31m-en/resolve/main/model.q8.gguf?download=true";
const MODEL_BYTES: u64 = 64_512_352; // q8 GGUF

const CONFIG_URL: &str = "https://huggingface.co/gradium/phonon-31m-en/resolve/main/config.json?download=true";
const CONFIG_BYTES: u64 = 4_634;

const TOKENIZER_URL: &str = "https://huggingface.co/gradium/phonon-31m-en/resolve/main/tokenizer.json?download=true";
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
    #[error("model not downloaded: {0}")]
    NotDownloaded(String),
    #[error("download failed: {0}")]
    Download(String),
    #[error("initialization failed: {0}")]
    Init(String),
    #[error("synthesis failed: {0}")]
    Synthesis(String),
    #[error("audio encoding failed: {0}")]
    Encoding(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

impl VoiceError {
    fn user_message(&self) -> String {
        match self {
            VoiceError::NotDownloaded(_) => "Voice model isn't downloaded yet. Enable voice in settings to download it.".to_string(),
            VoiceError::Download(msg) => format!("Couldn't download voice assets: {}", msg),
            VoiceError::Init(msg) => format!("Couldn't initialize voice engine: {}", msg),
            VoiceError::Synthesis(msg) => format!("Couldn't generate speech: {}", msg),
            VoiceError::Encoding(msg) => format!("Couldn't encode audio: {}", msg),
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
        (BUILTIN_VOICE_URL, builtin_voice_path(data_dir), BUILTIN_VOICE_BYTES),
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
                let _ = tx.send(DownloadProgress { received: finished, total: total_bytes });
            }
            continue;
        }

        if let Some(tx) = &progress_tx {
            let _ = tx.send(DownloadProgress { received: finished, total: total_bytes });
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
        let _ = tx.send(DownloadProgress { received: total_bytes, total: total_bytes });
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
    let config = read_config(&config_path)
        .map_err(|e| VoiceError::Init(format!("read config: {}", e)))?;

    // Build Synth
    let mut builder = SynthBuilder::new(config, &model_path, Lang::En)
        .tokenizer_file(&tokenizer_path)
        .add_voice("builtin", &builtin_voice_path);

    if jerryv2_path.exists() {
        builder = builder.add_voice("jerryv2", &jerryv2_path);
    }

    let synth = builder.build()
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
    let synth = guard.as_ref().ok_or_else(|| VoiceError::Init("synth not loaded".into()))?;

    let voice_name = voice_name_for(data_dir, voice_id);

    // Synthesize using ptts
    let opts = SpeechOptions::default().voice(voice_name);
    let pcm = synth.say_with(text, &opts)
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

    if model_path.exists() && config_path.exists() && tokenizer_path.exists() && builtin_voice_path.exists() {
        VoiceAssetsStatus::Ready
    } else {
        VoiceAssetsStatus::Missing
    }
}

/// Tauri command: get voice assets status.
#[tauri::command]
pub async fn get_voice_assets_status(state: State<'_, crate::AppState>) -> Result<VoiceAssetsStatus, String> {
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
    state.download_cancel.store(true, std::sync::atomic::Ordering::SeqCst);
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

    #[test]
    fn voice_assets_status_variants() {
        let missing = VoiceAssetsStatus::Missing;
        let ready = VoiceAssetsStatus::Ready;
        let downloading = VoiceAssetsStatus::Downloading { progress: 0.5 };
        let error = VoiceAssetsStatus::Error { message: "test".into() };
        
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
        let path = bundled_jerryv2()
            .expect("assets/voice/JerryV2.safetensors ships with the repo");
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
    #[tokio::test]
    #[ignore = "downloads the ~65 MB Phonon voice model, then synthesises real audio"]
    async fn live_voice_synthesises_a_real_line() {
        let dir = PathBuf::from("/tmp/opencode/jerry-test-voice");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("voice data dir");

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
        println!("live_voice: {seconds:.2}s at {} Hz, peak {peak:.3}", buffer.sample_rate);

        let _ = std::fs::remove_dir_all(&dir);
    }
}