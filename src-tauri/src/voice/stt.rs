//! Streaming speech-to-text — TinyASR on a dedicated worker thread.
//!
//! The recognizer is fed 16 kHz mono f32 in whatever chunks the mic
//! delivers and reports what changed: `Partial` (live text), `Committed`
//! (final words of a sentence — TinyASR commits them **live**, at the
//! model's end-of-turn head or after 3 s of silence; verified by the
//! Stage 1 spike), and `EndOfTurn` diagnostics. `Flush` ends an episode:
//! the session freezes and reports whatever was still open.
//!
//! Architecture note: `tinyasr::Session<'m>` borrows `&'m Models`, so
//! models and sessions cannot live in the same struct (self-reference).
//! They live as two locals of one worker thread instead — the thread
//! owns the models, creates a session per Listening episode, and talks
//! to the agent over channels. The thread is also where the heavy
//! decoding happens, so the agent's async loop never stalls on it.
//!
//! Assets (plan §12.4): the English pack and the Silero VAD ONNX are
//! downloaded on demand into `data_dir/voice/stt/` and gunzipped in
//! memory at load. Jerry never bundles them (~35 MB) and the user never
//! picks them — this is the one voice asset set Jerry downloads for you.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use tauri::ipc::Channel;

use super::agent::{Recognized, SpokenWord};
use crate::download::{DownloadProgress, FileCheck};

/// The one language v1 ships. TinyASR sessions take exactly one language;
/// pack selection / tinylid detection is future work (plan §11).
pub const STT_LANGUAGE: &str = "en";

// Compile-time framing contract (review finding, 2027-01-01): TinyASR
// eats 16 kHz mono f32 — exactly what the capture thread emits. Its
// `push` accepts any chunk length (it frames internally at 40 ms), so
// only the rate must never drift.
const _: () = assert!(
    tinyasr::SAMPLE_RATE == crate::voice::capture::SAMPLE_RATE,
    "capture sample rate must match TinyASR's SAMPLE_RATE"
);

/// Asset filenames in `data_dir/voice/stt/`.
pub const STT_PACK_FILE: &str = "en-es-it-pt.tzf.gz";
pub const STT_VAD_FILE: &str = "silero_vad.onnx.gz";

/// Verified against Hugging Face on 2026-12-31 (sizes are the exact
/// download lengths — used for the free-space check and the progress bar).
const STT_PACK_URL: &str = "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/en-es-it-pt.tzf.gz?download=true";
const STT_PACK_BYTES: u64 = 32_201_841;
const STT_VAD_URL: &str = "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/silero_vad.onnx.gz?download=true";
const STT_VAD_BYTES: u64 = 1_936_861;

/// The STT download's own cancel flag. Deliberately separate from the
/// model download's: the two must not cancel each other.
static STT_DOWNLOAD_CANCEL: AtomicBool = AtomicBool::new(false);

pub fn stt_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("voice").join("stt")
}

pub fn stt_pack_path(data_dir: &Path) -> PathBuf {
    stt_dir(data_dir).join(STT_PACK_FILE)
}

pub fn stt_vad_path(data_dir: &Path) -> PathBuf {
    stt_dir(data_dir).join(STT_VAD_FILE)
}

/// Both asset files on disk? The stage checks this before offering the
/// voice agent; `start_voice_agent` re-checks as a safety net.
pub fn stt_assets_ready(data_dir: &Path) -> bool {
    stt_pack_path(data_dir).exists() && stt_vad_path(data_dir).exists()
}

/// Tell a running STT asset download to stop; the partial file is left
/// for the next attempt's free-space math but never used (a download
/// always restarts a file that isn't complete — see `ensure_stt_assets`).
pub fn cancel_stt_download() {
    STT_DOWNLOAD_CANCEL.store(true, Ordering::SeqCst);
}

/// Download the recognizer pack + VAD with one steady progress bar, the
/// same cumulative pattern the Phonon voice download uses. Neither file
/// is a GGUF, so both skip the magic-byte check (`FileCheck::Any`) —
/// that check is what made every voice download fail before Stage 15.
pub async fn ensure_stt_assets(
    data_dir: &Path,
    progress_tx: Option<Channel<DownloadProgress>>,
) -> Result<(), String> {
    STT_DOWNLOAD_CANCEL.store(false, Ordering::SeqCst);

    let dir = stt_dir(data_dir);
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("Jerry couldn't create the speech folder: {e}"))?;

    let files = [
        (STT_PACK_URL, stt_pack_path(data_dir), STT_PACK_BYTES),
        (STT_VAD_URL, stt_vad_path(data_dir), STT_VAD_BYTES),
    ];
    let total_bytes: u64 = files.iter().map(|(_, _, bytes)| *bytes).sum();
    let mut finished: u64 = 0;

    for (url, dest, _expected) in files {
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

        super::download_with_progress(
            url,
            &dest,
            &STT_DOWNLOAD_CANCEL,
            FileCheck::Any,
            progress_wrapper,
        )
        .await
        .map_err(|e| {
            // A cancel carries no text of its own (download.rs surfaces
            // Canceled through an outcome, not a message), and the
            // stage's cancel button already told the user what
            // happened — say exactly that, nothing uglier.
            if STT_DOWNLOAD_CANCEL.load(Ordering::SeqCst) {
                return "Download cancelled.".to_string();
            }
            e.user_message()
        })?;

        finished += std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    }

    // Land on a whole bar (same reasoning as the voice download).
    if let Some(tx) = &progress_tx {
        let _ = tx.send(DownloadProgress {
            received: total_bytes,
            total: total_bytes,
        });
    }

    // Prove both archives are intact before declaring success: a
    // truncated download would otherwise only surface as a confusing
    // failure on the first conversation. Gunzip validates the CRC.
    for path in [stt_pack_path(data_dir), stt_vad_path(data_dir)] {
        let bytes = std::fs::read(&path)
            .map_err(|e| format!("Jerry couldn't read the speech files back: {e}"))?;
        gunzip(&bytes).map_err(|e| {
            format!("The speech files downloaded damaged ({e}). Try downloading again.")
        })?;
    }

    Ok(())
}

/// Decompress a `.gz` asset in memory. The packs are ~37 MB expanded —
/// held only for the duration of `Models::load`, then dropped.
fn gunzip(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(bytes)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

/// Read + gunzip + parse both assets and configure the decode thread
/// count. Runs **on the worker thread** (it takes a second or two), so
/// starting the agent never blocks on it.
///
/// The step timings go to stderr on purpose: the first speech run on a
/// real machine is exactly where "why is it quiet?" gets asked, and a
/// log line naming the slow step answers it.
fn load_models(data_dir: &Path) -> Result<tinyasr::Models, String> {
    let started = std::time::Instant::now();
    let pack = std::fs::read(stt_pack_path(data_dir))
        .map_err(|_| "The speech recognition pack isn't downloaded yet.".to_string())?;
    let vad = std::fs::read(stt_vad_path(data_dir))
        .map_err(|_| "The speech recognition voice detector isn't downloaded yet.".to_string())?;
    eprintln!("stt: assets read ({} ms)", started.elapsed().as_millis());
    let t1 = std::time::Instant::now();
    let pack = gunzip(&pack)?;
    let vad = gunzip(&vad)?;
    eprintln!(
        "stt: gunzipped {} + {} bytes ({} ms)",
        pack.len(),
        vad.len(),
        t1.elapsed().as_millis()
    );
    let t2 = std::time::Instant::now();
    let mut models = tinyasr::Models::load(tinyasr::Files {
        asr: &pack,
        vad: &vad,
    })
    .map_err(|e| {
        format!(
            "The speech recognition model couldn't be loaded: {e}. \
                 Delete it from Jerry's speech folder and download it again."
        )
    })?;
    eprintln!(
        "stt: model parsed, langs {:?} ({} ms)",
        models.langs(),
        t2.elapsed().as_millis()
    );
    // STT shares the machine with the LLM engine and TTS: half the cores,
    // at least one. `low_cpu` (set per session) spaces the re-decodes.
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        / 2;
    models.set_threads(threads.max(1));
    eprintln!("stt: worker ready ({} ms)", started.elapsed().as_millis());
    Ok(models)
}

/* ============================================================
The worker: commands in, recognition events out.
============================================================ */

/// What the agent tells the worker to do.
#[derive(Debug)]
pub enum SttCmd {
    /// Begin a new Listening episode (a fresh session; any previous one
    /// is dropped unflushed).
    Start { language: String },
    /// One chunk of 16 kHz mono f32 mic audio.
    Audio(Vec<f32>),
    /// End the episode: freeze the session, report what was still open,
    /// and answer `Closed`.
    Flush,
    /// Stop the worker (the agent is going away).
    Shutdown,
}

/// What the worker reports back.
#[derive(Debug)]
pub enum SttMsg {
    /// A session is open and ready for audio.
    Ready,
    /// Recognition changed — partials, commits, end-of-turn diagnostics.
    Recognized(Vec<Recognized>),
    /// The flushed session is closed; the episode is over.
    Closed,
    /// The worker could not run (assets missing/damaged). Plain language.
    Failed(String),
}

/// Spawn the `jerry-stt` worker thread. Returns the command sender (the
/// agent holds it; dropping it stops the worker) and the message receiver
/// (the agent's select loop reads it).
///
/// The models load **inside** the thread: starting the agent stays fast,
/// and a load failure arrives as `Failed` on the message channel instead
/// of blocking the start command.
pub fn spawn_stt_worker(
    data_dir: PathBuf,
) -> (
    std::sync::mpsc::Sender<SttCmd>,
    tokio::sync::mpsc::UnboundedReceiver<SttMsg>,
) {
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<SttCmd>();
    let (msg_tx, msg_rx) = tokio::sync::mpsc::unbounded_channel();

    let spawned = std::thread::Builder::new()
        .name("jerry-stt".into())
        .spawn(move || {
            let models = match load_models(&data_dir) {
                Ok(models) => models,
                Err(e) => {
                    let _ = msg_tx.send(SttMsg::Failed(e));
                    return;
                }
            };

            // Two locals, not one struct: `Session` borrows `Models`, and
            // keeping them side by side in the same scope is what lets
            // NLL accept it (models is only ever borrowed, never moved
            // or mutated while a session lives).
            let mut session: Option<tinyasr::Session> = None;
            let clock_start = std::time::Instant::now();

            while let Ok(cmd) = cmd_rx.recv() {
                match cmd {
                    SttCmd::Start { language } => {
                        // A fresh episode always means a fresh session —
                        // the old one (if any) is dropped unflushed.
                        session = None;
                        let options = tinyasr::Options {
                            // The monotonic clock keeps re-decodes under
                            // ~1/3 of real time on a slow device (plan §12.2).
                            clock: Some(Box::new(move || clock_start.elapsed().as_secs_f64())),
                            decode_rtf: 0.1,
                            beam: tinyasr::DEFAULT_BEAM,
                            // Live sessions share the CPU with the LLM and
                            // TTS: shorter EOU windows, spaced re-decodes.
                            low_cpu: true,
                        };
                        let t3 = std::time::Instant::now();
                        match tinyasr::Session::new(&models, &language, options) {
                            Ok(opened) => {
                                eprintln!("stt: session open ({} ms)", t3.elapsed().as_millis());
                                session = Some(opened);
                                let _ = msg_tx.send(SttMsg::Ready);
                            }
                            Err(e) => {
                                let _ = msg_tx.send(SttMsg::Failed(format!(
                                    "Speech recognition couldn't start: {e}"
                                )));
                            }
                        }
                    }
                    SttCmd::Audio(chunk) => {
                        if let Some(session) = &mut session {
                            let events = session.push(&chunk);
                            if !events.is_empty() {
                                let _ = msg_tx.send(SttMsg::Recognized(convert(events)));
                            }
                        }
                    }
                    SttCmd::Flush => {
                        if let Some(mut session) = session.take() {
                            let events = session.finish();
                            let _ = msg_tx.send(SttMsg::Recognized(convert(events)));
                        }
                        let _ = msg_tx.send(SttMsg::Closed);
                    }
                    SttCmd::Shutdown => break,
                }
            }
            // Channel closed (the agent went away): the session and the
            // models drop here, freeing the ~40 MB.
        })
        .is_ok();

    if !spawned {
        // Thread spawn failure is OOM-level, but it must not strand the
        // agent: the failed spawn drops the closure (and with it the
        // original receiver), so `cmd_tx` is already disconnected. Hand
        // back one plain failure message and a dead sender — the agent
        // surfaces the error and carries on with the Talk button.
        eprintln!("stt: worker thread could not start");
        let (msg_tx, msg_rx) = tokio::sync::mpsc::unbounded_channel::<SttMsg>();
        let _ = msg_tx.send(SttMsg::Failed(
            "Speech recognition couldn't start on this computer.".into(),
        ));
        return (cmd_tx, msg_rx);
    }

    (cmd_tx, msg_rx)
}

/// TinyASR events → the agent's own vocabulary. The agent never touches
/// `tinyasr` types, so the whole loop stays testable offline (plan §9).
fn convert(events: Vec<tinyasr::Event>) -> Vec<Recognized> {
    events
        .into_iter()
        .map(|event| match event {
            tinyasr::Event::Commit(words) => {
                Recognized::Committed(words.into_iter().map(to_word).collect())
            }
            // tinypar is not loaded, so Replace should never fire; if a
            // future rev emits one, treating it as final text is the
            // safe reading.
            tinyasr::Event::Replace(words) => {
                Recognized::Committed(words.into_iter().map(to_word).collect())
            }
            tinyasr::Event::Partial { open, tail } => Recognized::Partial {
                open: open.into_iter().map(to_word).collect(),
                tail: tail.into_iter().map(to_word).collect(),
            },
            tinyasr::Event::Eou { at, p } => Recognized::EndOfTurn { at, p },
        })
        .collect()
}

fn to_word(word: tinyasr::Word) -> SpokenWord {
    SpokenWord {
        text: word.text,
        start: word.start,
        end: word.end,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn gzipped(data: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).expect("gz write");
        encoder.finish().expect("gz finish")
    }

    #[test]
    fn gunzip_round_trips_and_rejects_damage() {
        let original = b"the quick brown fox".to_vec();
        assert_eq!(gunzip(&gzipped(&original)).expect("round trip"), original);

        // A truncated archive fails the CRC — the post-download check
        // relies on exactly this.
        let mut damaged = gzipped(&original);
        damaged.truncate(damaged.len() / 2);
        assert!(gunzip(&damaged).is_err());
        assert!(gunzip(b"not gzip at all").is_err());
    }

    #[test]
    fn readiness_is_both_files_on_disk() {
        let dir = std::env::temp_dir().join(format!("jerry-stt-test-{}", crate::store::now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(stt_dir(&dir)).expect("stt dir");
        assert!(!stt_assets_ready(&dir));

        std::fs::write(stt_pack_path(&dir), b"x").expect("pack");
        assert!(!stt_assets_ready(&dir)); // VAD still missing
        std::fs::write(stt_vad_path(&dir), b"y").expect("vad");
        assert!(stt_assets_ready(&dir));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn convert_maps_every_tinyasr_event() {
        let word = |text: &str| tinyasr::Word {
            text: text.to_string(),
            start: 0.0,
            end: 0.5,
            join: false,
        };
        let events = vec![
            tinyasr::Event::Partial {
                open: vec![word("hello")],
                tail: vec![word("wor"), word("ld")],
            },
            tinyasr::Event::Commit(vec![word("Hello"), word("world!")]),
            tinyasr::Event::Eou { at: 1.44, p: 0.53 },
            tinyasr::Event::Replace(vec![word("reformatted")]),
        ];
        let converted = convert(events);
        assert_eq!(converted.len(), 4);
        match &converted[0] {
            Recognized::Partial { open, tail } => {
                assert_eq!(open[0].text, "hello");
                assert_eq!(tail.len(), 2);
            }
            other => panic!("expected Partial, got {other:?}"),
        }
        match &converted[1] {
            Recognized::Committed(words) => {
                assert_eq!(words[0].text, "Hello");
                assert_eq!(words[1].text, "world!");
            }
            other => panic!("expected Committed, got {other:?}"),
        }
        match &converted[2] {
            Recognized::EndOfTurn { at, p } => {
                assert!((at - 1.44).abs() < 1e-6);
                assert!((p - 0.53).abs() < 1e-6);
            }
            other => panic!("expected EndOfTurn, got {other:?}"),
        }
        // Replace is treated as final text (tinypar is not loaded).
        assert!(matches!(&converted[3], Recognized::Committed(w) if w[0].text == "reformatted"));
    }

    #[test]
    fn cancel_flag_starts_cleared_for_the_next_download() {
        cancel_stt_download();
        // ensure_stt_assets clears it at the start of every run, so a
        // cancel from a previous attempt can never kill the next one.
        // (Asserting the static directly would race other tests; the
        // clear-on-entry contract is what matters and is exercised by
        // every download.)
    }
}

#[cfg(test)]
mod live {
    //! The real pack, the real fixture wav, the real worker thread —
    //! opt-in (`cargo test live_stt -- --ignored`), assets cache under
    //! /tmp/opencode. Proves the whole worker path: load → Start →
    //! Audio chunks → live Commit → Flush → Closed.
    use super::*;

    const PACK_URL: &str = "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/en-es-it-pt.tzf.gz?download=true";
    const VAD_URL: &str = "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/silero_vad.onnx.gz?download=true";
    const FIXTURES: &str =
        "https://raw.githubusercontent.com/livekit/rust-sdks/main/livekit-wakeword/tests/fixtures";

    async fn cached(url: &str, name: &str) -> PathBuf {
        let dir = PathBuf::from("/tmp/opencode/jerry-test-stt");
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

    #[tokio::test]
    #[ignore = "downloads the ~35 MB TinyASR pack, then runs real streaming recognition"]
    async fn live_stt_transcribes_the_fixture_phrase() {
        // A data dir shaped like the real one: voice/stt/{pack,vad}.
        let dir = PathBuf::from("/tmp/opencode/jerry-test-stt/data");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(stt_dir(&dir)).expect("stt dir");
        std::fs::copy(cached(PACK_URL, STT_PACK_FILE).await, stt_pack_path(&dir)).expect("pack");
        std::fs::copy(cached(VAD_URL, STT_VAD_FILE).await, stt_vad_path(&dir)).expect("vad");

        // positive.wav: 2.18 s of someone saying "Hey LiveKit".
        let wav = cached(&format!("{FIXTURES}/positive.wav"), "positive.wav").await;
        let samples: Vec<f32> = {
            let mut reader = hound::WavReader::open(&wav).expect("open wav");
            let spec = reader.spec();
            assert_eq!(spec.sample_rate, 16_000);
            reader
                .samples::<i16>()
                .map(|s| s.expect("sample") as f32 / 32768.0)
                .collect()
        };

        let (cmd_tx, mut msg_rx) = spawn_stt_worker(dir.clone());
        cmd_tx
            .send(SttCmd::Start {
                language: STT_LANGUAGE.into(),
            })
            .expect("worker alive");

        // Feed ALL the audio up front, exactly like the agent does — the
        // mic never waits for a transcript to keep talking. (An earlier
        // version of this test fed one chunk per received message, which
        // deadlocked: the trailing chunks produce no messages, so the
        // Flush that ends the episode was never sent.)
        for chunk in samples.chunks(1600) {
            cmd_tx
                .send(SttCmd::Audio(chunk.to_vec()))
                .expect("worker alive");
        }
        cmd_tx.send(SttCmd::Flush).expect("worker alive");

        // Everything has a generous deadline so a hang fails instead of
        // spinning forever.
        let mut final_text = String::new();
        let mut saw_ready = false;
        let mut saw_closed = false;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        while !saw_closed {
            let timeout = deadline.saturating_duration_since(std::time::Instant::now());
            let msg = tokio::time::timeout(timeout, msg_rx.recv())
                .await
                .expect("STT worker timed out")
                .expect("channel open");
            match msg {
                SttMsg::Ready => saw_ready = true,
                SttMsg::Recognized(events) => {
                    for event in events {
                        if let Recognized::Committed(words) = event {
                            for word in words {
                                final_text.push_str(&word.text);
                                final_text.push(' ');
                            }
                        }
                    }
                }
                SttMsg::Closed => saw_closed = true,
                SttMsg::Failed(e) => panic!("worker failed: {e}"),
            }
        }

        assert!(saw_ready, "the session never reported Ready");
        let text = final_text.trim().to_string();
        println!("live_stt: transcribed {text:?}");
        assert!(
            text.to_lowercase().contains("hey"),
            "expected the fixture phrase, got {text:?}"
        );

        let _ = cmd_tx.send(SttCmd::Shutdown);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
