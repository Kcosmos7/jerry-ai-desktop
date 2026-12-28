//! Streaming downloads for model files.
//!
//! Bytes land in a temporary `.part` file that only becomes the real file
//! once every byte has arrived, so a crash or a kill can never leave a
//! half-written model in Jerry's storage. Anything left behind anyway is
//! swept on the next start (`Store::sweep_partial_downloads`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use reqwest::Response;
use serde::Serialize;
use tokio::io::AsyncWriteExt;

/// Progress updates streamed to the popup while a download runs.
#[derive(Serialize, Clone)]
pub struct DownloadProgress {
    pub received: u64,
    pub total: u64,
}

/// How a download ended.
#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DownloadOutcome {
    Completed { path: String },
    Canceled,
}

/// Why a download didn't finish. The command layer turns each variant into
/// the right plain-language message.
#[derive(Debug)]
pub enum DownloadError {
    /// The response wasn't a model file (an HTML error page, an empty body,
    /// a stream that stopped before the four GGUF magic bytes arrived...).
    NotAModelFile,
    /// The user pressed Cancel — surfaced as an outcome, not an error.
    Canceled,
    /// The connection failed somewhere along the way, or stopped short.
    Network,
    /// Writing to the model folder failed.
    Io(String),
}

impl DownloadError {
    pub fn user_message(&self) -> String {
        match self {
            DownloadError::NotAModelFile => {
                "That link doesn't point to a model file — please try a different source."
                    .to_string()
            }
            // Canceled is reported through `DownloadOutcome`, never as text.
            DownloadError::Canceled => String::new(),
            DownloadError::Network => {
                "The connection stopped — please check your internet and try again.".to_string()
            }
            DownloadError::Io(error) => format!("Jerry couldn't save the model file. ({error})"),
        }
    }
}

/// What a freshly downloaded file has to look like to be accepted.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FileCheck {
    /// The first four bytes must be the GGUF magic. This is right for
    /// model files and wrong for everything else: applying it to the
    /// voice assets rejected `config.json` — the second file in the
    /// list — every single time, so voice could never be downloaded.
    Gguf,
    /// Accept whatever arrives. For the non-model voice assets.
    Any,
}

/// The temporary sibling of `dest` a download writes to.
fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_owned();
    name.push(".part");
    dest.with_file_name(name)
}

/// Close and delete the partial file, then hand back the original error.
async fn cleanup(file: tokio::fs::File, part: PathBuf, error: DownloadError) -> DownloadError {
    drop(file);
    let _ = tokio::fs::remove_file(&part).await;
    error
}

/// Stream `response` into `dest`, renaming the `.part` file only once every
/// byte has arrived. `on_progress(received, total)` fires as chunks land —
/// the caller decides how often to surface that. Flipping `cancel` aborts
/// and cleans up after itself.
pub async fn save_response_to(
    mut response: Response,
    dest: &Path,
    cancel: &AtomicBool,
    check: FileCheck,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<u64, DownloadError> {
    let total = response.content_length().unwrap_or(0);
    let part = part_path(dest);

    let mut file = match tokio::fs::File::create(&part).await {
        Ok(file) => file,
        Err(error) => return Err(DownloadError::Io(error.to_string())),
    };

    // For a GGUF check the first bytes are held back until there are
    // enough to identify the file — the magic can split across chunks.
    let mut head: Vec<u8> = Vec::new();
    let mut identified = false;
    let mut received: u64 = 0;

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(cleanup(file, part, DownloadError::Canceled).await);
        }
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(_) => {
                return Err(cleanup(file, part, DownloadError::Network).await);
            }
        };

        if !identified {
            head.extend_from_slice(&chunk);
            if check == FileCheck::Gguf {
                if head.len() < 4 {
                    continue;
                }
                if &head[..4] != b"GGUF" {
                    return Err(cleanup(file, part, DownloadError::NotAModelFile).await);
                }
            }
            identified = true;
        }

        // The held-back head (first flush) or the chunk itself.
        let pending: &[u8] = if head.is_empty() { &chunk } else { &head };
        if let Err(error) = file.write_all(pending).await {
            return Err(cleanup(file, part, DownloadError::Io(error.to_string())).await);
        }
        received += pending.len() as u64;
        head.clear();
        on_progress(received, total);
    }

    if !identified {
        // The body ended before four bytes arrived — nothing to save.
        return Err(cleanup(file, part, DownloadError::NotAModelFile).await);
    }
    if total > 0 && received < total {
        // The server promised more than it sent (a dropped connection can
        // look like a clean end-of-body) — never save a truncated model.
        return Err(cleanup(file, part, DownloadError::Network).await);
    }

    drop(file);
    if let Err(error) = tokio::fs::rename(&part, dest).await {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(DownloadError::Io(error.to_string()));
    }
    Ok(received)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    /// A one-shot HTTP server on a random port. When `pause` is set, the
    /// first bytes are flushed, the server stalls, then the rest follows —
    /// giving a cancel time to land mid-download.
    fn serve_once(body: Vec<u8>, pause: Option<Duration>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request); // wait for the GET
            let header = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\ncontent-type: application/octet-stream\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            match pause {
                Some(delay) => {
                    let split = body.len().min(8);
                    let _ = stream.write_all(&body[..split]);
                    let _ = stream.flush();
                    std::thread::sleep(delay);
                    let _ = stream.write_all(&body[split..]);
                }
                None => {
                    let _ = stream.write_all(&body);
                }
            }
        });
        format!("http://{addr}/model.gguf")
    }

    /// A server that promises `content-length` bytes, sends a few, and hangs up.
    fn serve_truncated() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request);
            let header = "HTTP/1.1 200 OK\r\ncontent-length: 1000\r\nconnection: close\r\n\r\n";
            let _ = stream.write_all(header.as_bytes());
            let mut body = b"GGUF\x03\x00\x00\x00".to_vec();
            body.extend_from_slice(&[7u8; 40]);
            let _ = stream.write_all(&body);
            // stream dropped here: far fewer bytes than promised
        });
        format!("http://{addr}/model.gguf")
    }

    fn gguf_body() -> Vec<u8> {
        let mut body = b"GGUF\x03\x00\x00\x00".to_vec();
        body.extend_from_slice(&[7u8; 500]);
        body
    }

    fn temp_dest(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jerry-dl-{tag}-{}", crate::store::now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        dir.join("model.gguf")
    }

    #[tokio::test]
    async fn downloads_to_the_final_file_and_reports_progress() {
        let url = serve_once(gguf_body(), None);
        let dest = temp_dest("ok");
        let cancel = AtomicBool::new(false);
        let mut ticks = 0u32;
        let mut last = (0u64, 0u64);

        let response = reqwest::get(&url).await.expect("response");
        let received = save_response_to(
            response,
            &dest,
            &cancel,
            FileCheck::Gguf,
            |received, total| {
                ticks += 1;
                last = (received, total);
            },
        )
        .await
        .expect("download");

        assert_eq!(received, 508);
        assert!(dest.exists());
        assert!(!part_path(&dest).exists(), "no .part left behind");
        assert!(ticks >= 1, "progress must fire");
        assert_eq!(last, (508, 508), "final tick carries the real total");

        let _ = std::fs::remove_dir_all(dest.parent().expect("parent"));
    }

    #[tokio::test]
    async fn refuses_a_response_that_is_not_a_model_file() {
        let url = serve_once(b"<html>not found</html>".to_vec(), None);
        let dest = temp_dest("bad");
        let cancel = AtomicBool::new(false);

        let response = reqwest::get(&url).await.expect("response");
        let error = save_response_to(response, &dest, &cancel, FileCheck::Gguf, |_, _| {})
            .await
            .expect_err("must refuse");
        assert!(matches!(error, DownloadError::NotAModelFile));
        assert!(!dest.exists());
        assert!(!part_path(&dest).exists());

        let _ = std::fs::remove_dir_all(dest.parent().expect("parent"));
    }

    /// The voice assets are not models. When the caller says it is not
    /// looking for a GGUF, a JSON body has to be saved as-is — the old
    /// unconditional magic check rejected `config.json` every time.
    #[tokio::test]
    async fn accepts_a_non_model_file_when_no_gguf_is_expected() {
        let body = br#"{"model_type": "gradium_phonon_tts"}"#.to_vec();
        let url = serve_once(body.clone(), None);
        let dest = temp_dest("config");
        let cancel = AtomicBool::new(false);

        let response = reqwest::get(&url).await.expect("response");
        let received = save_response_to(response, &dest, &cancel, FileCheck::Any, |_, _| {})
            .await
            .expect("must accept a non-GGUF body");
        assert_eq!(received, body.len() as u64);
        assert_eq!(std::fs::read(&dest).expect("read back"), body);
        assert!(!part_path(&dest).exists());

        let _ = std::fs::remove_dir_all(dest.parent().expect("parent"));
    }

    #[tokio::test]
    async fn cancelling_mid_download_leaves_nothing_behind() {
        let url = serve_once(gguf_body(), Some(Duration::from_secs(3)));
        let dest = temp_dest("cancel");
        let cancel = AtomicBool::new(false);

        let response = reqwest::get(&url).await.expect("response");
        let error = save_response_to(
            response,
            &dest,
            &cancel,
            FileCheck::Gguf,
            |_received, _total| {
                // The first progress tick means the magic bytes landed — cancel now.
                cancel.store(true, Ordering::Relaxed);
            },
        )
        .await
        .expect_err("must cancel");
        assert!(matches!(error, DownloadError::Canceled));
        assert!(!dest.exists());
        assert!(!part_path(&dest).exists());

        let _ = std::fs::remove_dir_all(dest.parent().expect("parent"));
    }

    #[tokio::test]
    async fn a_truncated_stream_is_never_saved() {
        let url = serve_truncated();
        let dest = temp_dest("trunc");
        let cancel = AtomicBool::new(false);

        let response = reqwest::get(&url).await.expect("response");
        let error = save_response_to(response, &dest, &cancel, FileCheck::Gguf, |_, _| {})
            .await
            .expect_err("must not save a short file");
        assert!(matches!(error, DownloadError::Network));
        assert!(
            !dest.exists(),
            "a partial model must never become the model"
        );
        assert!(!part_path(&dest).exists());

        let _ = std::fs::remove_dir_all(dest.parent().expect("parent"));
    }
}
