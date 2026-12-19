//! Runs `llama-server` for a chosen model and streams chat replies.
//!
//! The engine is spawned on demand with a free localhost port, polled until
//! its `/health` endpoint answers, and then used as an OpenAI-compatible
//! endpoint. Replies arrive as Server-Sent Events; each text delta is handed
//! to a callback (the Tauri channel) while the full reply is accumulated for
//! persistence.
//!
//! Every user-facing failure is a plain-language sentence. Technical detail
//! from the engine is written to `server.log` in the app data directory and
//! only used to pick the right friendly message.

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::AsyncReadExt;

use crate::llama::LlamaBinary;
use crate::store::Message;

/// How long a model gets to load before we give up (large files on slow disks).
const LOAD_TIMEOUT: Duration = Duration::from_secs(180);
/// Context size handed to the engine — enough for ordinary chats without
/// asking for gigabytes of KV cache on modest machines.
const CONTEXT_SIZE: &str = "4096";
const HEALTH_POLL: Duration = Duration::from_millis(400);

/// A running `llama-server` process bound to a localhost port.
pub struct Engine {
    /// Absolute path of the model this engine was started with.
    pub model_path: String,
    /// Loopback port serving the OpenAI-compatible API.
    pub port: u16,
    child: tokio::process::Child,
}

impl Engine {
    /// Stop the engine process (also happens automatically on drop).
    pub async fn stop(&mut self) {
        let _ = self.child.kill().await;
    }
}

/// Arguments for `llama-server`: loopback only, given model, modest context.
pub fn build_server_args(model_path: &str, port: u16) -> Vec<String> {
    vec![
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--port".to_string(),
        port.to_string(),
        "--model".to_string(),
        model_path.to_string(),
        "--ctx-size".to_string(),
        CONTEXT_SIZE.to_string(),
    ]
}

/// Ask the OS for a free loopback port.
pub fn free_port() -> Result<u16, String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(|err| format!("Jerry couldn't prepare a port for the model engine. ({err})"))?;
    let port = listener
        .local_addr()
        .map_err(|err| format!("Jerry couldn't prepare a port for the model engine. ({err})"))?
        .port();
    Ok(port)
}

/// Per-model sampling, following each model's published guidance where we
/// have it (Gemma's and LFM3's values come from their model cards).
pub fn sampling_for(model_key: &str) -> Value {
    match model_key {
        "lfm3vl" => json!({
            "temperature": 0.1,
            "top_k": 50,
            "top_p": 1.0,
            "min_p": 0.0,
            "repeat_penalty": 1.1,
        }),
        "gemma" => json!({
            "temperature": 0.6,
            "top_k": 64,
            "top_p": 0.9,
            "min_p": 0.05,
            "repeat_penalty": 1.1,
        }),
        "lunaris" => json!({
            "temperature": 0.8,
            "top_p": 0.95,
            "repeat_penalty": 1.1,
        }),
        _ => json!({
            "temperature": 0.7,
            "top_p": 0.9,
        }),
    }
}

/// Build the `/v1/chat/completions` body from stored conversation messages.
///
/// The seeded "Welcome to Jerry" intro is dropped so prompts always begin
/// with a user message, which every shipped chat template expects.
pub fn chat_request(model_key: &str, messages: &[Message]) -> Value {
    let history: Vec<Value> = messages
        .iter()
        .skip_while(|message| message.role != "user")
        .filter(|message| !message.content.trim().is_empty())
        .map(|message| {
            json!({
                "role": message.role,
                "content": message.content,
            })
        })
        .collect();

    let mut body = json!({
        "model": model_key,
        "stream": true,
        "messages": history,
    });
    if let (Some(object), Some(sampling)) = (body.as_object_mut(), sampling_for(model_key).as_object()) {
        for (key, value) in sampling {
            object.insert(key.clone(), value.clone());
        }
    }
    body
}

/// Incremental Server-Sent Events reader for `data:` lines.
///
/// Feeding it arbitrary byte slices (as the HTTP body arrives) yields any
/// complete text deltas inside them. `[DONE]` sets a flag the caller checks.
#[derive(Default)]
pub struct SseParser {
    buffer: String,
    done: bool,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed raw bytes; returns the text deltas that completed in this chunk.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.buffer
            .push_str(&String::from_utf8_lossy(bytes));

        let mut deltas = Vec::new();
        while let Some(newline) = self.buffer.find('\n') {
            let line: String = self.buffer.drain(..=newline).collect();
            let line = line.trim_end();

            let Some(data) = line.strip_prefix("data:") else {
                continue; // event:, id:, comments, blank lines
            };
            let data = data.trim();
            if data == "[DONE]" {
                self.done = true;
                continue;
            }
            if let Some(text) = extract_delta(data) {
                deltas.push(text);
            }
        }
        deltas
    }

    pub fn saw_done(&self) -> bool {
        self.done
    }
}

/// Pull `choices[0].delta.content` out of one `data:` payload.
fn extract_delta(data: &str) -> Option<String> {
    let value: Value = serde_json::from_str(data).ok()?;
    value
        .get("choices")?
        .get(0)?
        .get("delta")?
        .get("content")?
        .as_str()
        .map(str::to_string)
}

/// The engine log says the model's architecture is unknown to it. Either the
/// cached engine predates the model (an old build without `lfm3` support) or
/// the file is junk — and the fix is the same either way: drop the cached
/// engine so the next attempt runs the current release. If the file really is
/// broken, that second attempt fails again and `explain_failure` gives the
/// honest "damaged file" answer instead.
pub fn needs_engine_refresh(log_tail: &str) -> bool {
    log_tail.to_lowercase().contains("unknown model architecture")
}

/// Turn the engine's log tail into the right plain-language explanation.
pub fn explain_failure(log_tail: &str) -> String {
    let lower = log_tail.to_lowercase();
    if lower.contains("out of memory")
        || lower.contains("failed to allocate")
        || lower.contains("cannot allocate")
        || lower.contains("std::bad_alloc")
        || lower.contains("no memory")
    {
        "Your computer ran out of memory while loading that model. Close some other apps and try again, or pick a smaller model.".to_string()
    } else if lower.contains("gguf")
        || lower.contains("invalid model")
        || lower.contains("unknown model architecture")
        || lower.contains("is not a valid")
    {
        "That model file couldn't be read — it may be damaged or only partly downloaded. Try downloading it again.".to_string()
    } else if lower.contains("no such file")
        || lower.contains("cannot open")
        || lower.contains("failed to open")
        || lower.contains("does not exist")
    {
        "Jerry couldn't find the model file. It may have been moved — pick it again from the model menu.".to_string()
    } else {
        "The model engine stopped before it was ready. Please try again.".to_string()
    }
}

/// Last few kilobytes of the engine log, for failure diagnosis only.
async fn log_tail(path: &Path) -> String {
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return String::new();
    };
    let mut bytes = Vec::new();
    // Read at most the last 8 KiB.
    let len = file.metadata().await.map(|meta| meta.len()).unwrap_or(0);
    if len > 8192 {
        use tokio::io::AsyncSeekExt;
        let _ = file.seek(std::io::SeekFrom::Start(len - 8192)).await;
    }
    let _ = file.read_to_end(&mut bytes).await;
    String::from_utf8_lossy(&bytes).to_string()
}

/// Spawn `llama-server` for `model_path` and wait until `/health` answers.
pub async fn start(binary: &LlamaBinary, model_path: &str, data_dir: &Path) -> Result<Engine, String> {
    let port = free_port()?;
    let log_path = data_dir.join("llama").join("server.log");
    if let Some(parent) = log_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|err| format!("Couldn't prepare a place for the model engine log. ({err})"))?;
    }

    let stdout = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|err| format!("Couldn't open the model engine log. ({err})"))?;
    let stderr = stdout
        .try_clone()
        .map_err(|err| format!("Couldn't open the model engine log. ({err})"))?;

    let mut command = tokio::process::Command::new(&binary.path);
    command
        .current_dir(&binary.bin_dir)
        .args(build_server_args(model_path, port))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .kill_on_drop(true);

    // Release tarballs keep their shared libraries next to the binary or in
    // a sibling lib/ folder; point the dynamic linker at both.
    let lib_dirs = format!(
        "{}:{}",
        binary.bin_dir.display(),
        binary.bin_dir.join("../lib").display()
    );
    if cfg!(target_os = "linux") {
        let existing = std::env::var("LD_LIBRARY_PATH").unwrap_or_default();
        let merged = if existing.is_empty() {
            lib_dirs
        } else {
            format!("{lib_dirs}:{existing}")
        };
        command.env("LD_LIBRARY_PATH", merged);
    } else if cfg!(target_os = "macos") {
        let existing = std::env::var("DYLD_LIBRARY_PATH").unwrap_or_default();
        let merged = if existing.is_empty() {
            lib_dirs
        } else {
            format!("{lib_dirs}:{existing}")
        };
        command.env("DYLD_LIBRARY_PATH", merged);
    }

    let mut child = command
        .spawn()
        .map_err(|err| format!("Jerry couldn't start the model engine. ({err})"))?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|err| format!("Jerry couldn't reach the model engine. ({err})"))?;
    let health_url = format!("http://127.0.0.1:{port}/health");
    let deadline = Instant::now() + LOAD_TIMEOUT;

    loop {
        if let Ok(Some(exit_status)) = child.try_wait() {
            let tail = log_tail(&log_path).await;
            let _ = exit_status; // the log explains the failure
            if needs_engine_refresh(&tail) {
                // The engine itself is the problem — clear it so the next
                // send downloads the current release, then ask for a retry.
                let _ = tokio::fs::remove_dir_all(data_dir.join("llama")).await;
                return Err("Jerry's model engine couldn't read that model, so it refreshed itself — please try sending again.".to_string());
            }
            return Err(explain_failure(&tail));
        }

        if let Ok(response) = client.get(&health_url).send().await {
            if response.status().is_success() {
                return Ok(Engine {
                    model_path: model_path.to_string(),
                    port,
                    child,
                });
            }
            // 503 means "still loading" — keep waiting.
        }

        if Instant::now() >= deadline {
            let _ = child.kill().await;
            return Err("The model took too long to start. Please try again.".to_string());
        }

        tokio::time::sleep(HEALTH_POLL).await;
    }
}

/// POST a chat request and stream the reply.
///
/// Returns everything received so far — even when the connection breaks
/// mid-reply — as long as at least some text arrived. An `Err` means nothing
/// usable came back, with a plain-language reason.
pub async fn stream_chat(
    port: u16,
    body: &Value,
    on_delta: &Option<tauri::ipc::Channel<String>>,
) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|err| format!("Jerry couldn't reach the model engine. ({err})"))?;

    let url = format!("http://127.0.0.1:{port}/v1/chat/completions");
    let mut response = client
        .post(&url)
        .json(body)
        .send()
        .await
        .map_err(|err| format!("Jerry couldn't reach the model engine. ({err})"))?;

    if !response.status().is_success() {
        return Err(
            "The model engine couldn't handle that request. Please try again.".to_string(),
        );
    }

    let mut parser = SseParser::new();
    let mut text = String::new();

    loop {
        match response.chunk().await {
            Ok(Some(bytes)) => {
                for delta in parser.push(&bytes) {
                    text.push_str(&delta);
                    if let Some(channel) = on_delta {
                        let _ = channel.send(delta);
                    }
                }
                if parser.saw_done() {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => {
                // Connection broke: keep whatever arrived, complain only if
                // nothing did.
                if text.is_empty() {
                    return Err(
                        "The connection to the model engine broke before any reply came in. Please try again."
                            .to_string(),
                    );
                }
                break;
            }
        }
    }

    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn message(role: &str, content: &str) -> Message {
        Message {
            role: role.to_string(),
            content: content.to_string(),
            ts: 0,
        }
    }

    #[test]
    fn server_args_bind_loopback_with_model_and_context() {
        let args = build_server_args("/models/ministral.gguf", 8947);
        assert_eq!(args[..4], ["--host", "127.0.0.1", "--port", "8947"]);
        assert_eq!(args[4], "--model");
        assert_eq!(args[5], "/models/ministral.gguf");
        assert_eq!(args[6], "--ctx-size");
        assert_eq!(args[7], "4096");
        assert_eq!(args.len(), 8);
    }

    #[test]
    fn free_port_returns_a_usable_loopback_port() {
        let port = free_port().expect("a port should be available");
        assert!(port > 0);
    }

    #[test]
    fn chat_request_streams_and_skips_the_welcome_intro() {
        let messages = vec![
            message("assistant", "Hi, I'm Jerry."),
            message("user", "Hello!"),
            message("assistant", "Hi again."),
        ];
        let body = chat_request("ministral", &messages);

        assert_eq!(body["stream"], true);
        assert_eq!(body["model"], "ministral");
        let history = body["messages"].as_array().expect("messages array");
        assert_eq!(history.len(), 2, "leading assistant intro must be dropped");
        assert_eq!(history[0]["role"], "user");
        assert_eq!(history[0]["content"], "Hello!");
        assert_eq!(body["temperature"], 0.7);
    }

    #[test]
    fn chat_request_uses_gemma_sampling_from_its_model_card() {
        let body = chat_request("gemma", &[message("user", "hi")]);
        assert_eq!(body["temperature"], 0.6);
        assert_eq!(body["top_k"], 64);
        assert_eq!(body["min_p"], 0.05);
        assert_eq!(body["repeat_penalty"], 1.1);
    }

    #[test]
    fn chat_request_uses_lfm3vl_sampling_from_its_model_card() {
        let body = chat_request("lfm3vl", &[message("user", "hi")]);
        assert_eq!(body["temperature"], 0.1);
        assert_eq!(body["top_k"], 50);
        assert_eq!(body["top_p"], 1.0);
        assert_eq!(body["min_p"], 0.0);
        assert_eq!(body["repeat_penalty"], 1.1);
    }

    #[test]
    fn unknown_architecture_log_asks_for_an_engine_refresh() {
        assert!(needs_engine_refresh("unknown model architecture: 'lfm3'"));
        assert!(needs_engine_refresh("Unknown Model Architecture: 'LFM3'"));
        assert!(!needs_engine_refresh("llama_model_loader: failed to allocate memory"));
        assert!(!needs_engine_refresh(""));
    }

    #[test]
    fn sse_parser_reassembles_lines_split_across_chunks() {
        let mut parser = SseParser::new();
        let first = b"data: {\"choices\":[{\"delta\":{\"content\":\"Hel";
        let second = b"lo\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\" there\"}}]}\n";
        let third = b"data: [DONE]\n";

        let mut deltas = parser.push(first);
        deltas.extend(parser.push(second));
        deltas.extend(parser.push(third));

        assert_eq!(deltas, vec!["Hello", " there"]);
        assert!(parser.saw_done());
    }

    #[test]
    fn sse_parser_ignores_non_data_lines_and_bad_json() {
        let mut parser = SseParser::new();
        let bytes = b": keep-alive\nevent: message\nid: 3\ndata: not-json\n\n";
        assert!(parser.push(bytes).is_empty());
        assert!(!parser.saw_done());
    }

    #[test]
    fn failure_messages_are_plain_language() {
        let out_of_memory = explain_failure("llama_model_loader: failed to allocate memory");
        assert!(out_of_memory.contains("ran out of memory"));

        let corrupt = explain_failure("unknown model architecture gemma4");
        assert!(corrupt.contains("damaged"));

        let missing = explain_failure("error opening model file: No such file or directory");
        assert!(missing.contains("couldn't find the model file"));

        let generic = explain_failure("something unexpected happened");
        assert!(generic.contains("stopped before it was ready"));
        // No developer jargon anywhere.
        for message in [out_of_memory, corrupt, missing, generic] {
            assert!(!message.contains("llama"), "raw engine names leak: {message}");
            assert!(!message.contains("GGUF"), "raw format names leak: {message}");
        }
    }

    #[test]
    fn welcome_only_conversation_produces_an_empty_prompt() {
        let messages = vec![message("assistant", "Hi, I'm Jerry.")];
        let body = chat_request("ministral", &messages);
        assert!(body["messages"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn stop_terminates_a_spawned_process() {
        // A process that never exits on its own: sleep.
        let binary = LlamaBinary {
            path: PathBuf::from(if cfg!(windows) { "C:\\Windows\\System32\\timeout.exe" } else { "/bin/sleep" }),
            bin_dir: PathBuf::from(if cfg!(windows) { "C:\\Windows\\System32" } else { "/bin" }),
        };
        let mut command = tokio::process::Command::new(&binary.path);
        if cfg!(unix) {
            command.arg("60");
        } else {
            command.args(["300", "0"]);
        }
        command.kill_on_drop(true);
        let child = command.spawn().expect("spawn helper");
        let mut engine = Engine {
            model_path: "test".to_string(),
            port: 1,
            child,
        };
        engine.stop().await;
        // stop() awaits kill(); reaching here without hanging is the assertion.
    }

    /// Downloads a real llama-server and a small test model, starts the
    /// engine, and streams a real reply. Ignored by default so normal test
    /// runs stay offline and fast; run explicitly with:
    /// `cargo test live_chat -- --ignored`
    ///
    /// Downloads are cached under /tmp/opencode so re-runs are quick.
    #[test]
    #[ignore = "downloads llama-server and a test model, then runs real inference"]
    fn live_chat_streams_a_reply_from_a_real_model() {
        let engine_root = std::path::PathBuf::from("/tmp/opencode/jerry-test-engine");
        let model_dir = std::path::PathBuf::from("/tmp/opencode/jerry-test-model");
        let model_path = model_dir.join("qwen2.5-0.5b-instruct-q4_k_m.gguf");

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime");

        runtime.block_on(async {
            let binary = crate::llama::ensure_llama_server(&engine_root)
                .await
                .expect("engine download should succeed");

            tokio::fs::create_dir_all(&model_dir)
                .await
                .expect("model dir");
            if !model_path.exists() {
                let url = "https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct-GGUF/resolve/main/qwen2.5-0.5b-instruct-q4_k_m.gguf";
                let bytes = reqwest::get(url)
                    .await
                    .expect("model download should start")
                    .bytes()
                    .await
                    .expect("model download should finish");
                assert!(
                    bytes.len() > 100_000_000,
                    "model download looks too small: {} bytes",
                    bytes.len()
                );
                tokio::fs::write(&model_path, &bytes)
                    .await
                    .expect("model save");
            }

            // The health gate: this fails if spawn args, libs, or the
            // download layout are wrong.
            let mut engine = start(
                &binary,
                model_path.to_str().expect("utf-8 path"),
                &engine_root,
            )
            .await
            .expect("engine should reach healthy state");

            let messages = vec![Message {
                role: "user".to_string(),
                content: "Say hello in exactly three words.".to_string(),
                ts: 0,
            }];
            let body = chat_request("ministral", &messages);
            let reply = stream_chat(engine.port, &body, &None)
                .await
                .expect("stream should complete");
            assert!(
                !reply.trim().is_empty(),
                "the model should have said something"
            );
            println!("live reply: {reply:?}");

            engine.stop().await;
        });
    }
}
