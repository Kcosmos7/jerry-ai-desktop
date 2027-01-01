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

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;

use crate::llama::LlamaBinary;
use crate::store::{GgufArch, Message};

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
    /// The slider target and cache choice this launch was planned against —
    /// compared on the next send to decide whether a restart is needed.
    pub target_ctx: u32,
    pub kv_override: Option<String>,
    child: tokio::process::Child,
}

impl Engine {
    /// Stop the engine process (also happens automatically on drop).
    pub async fn stop(&mut self) {
        let _ = self.child.kill().await;
    }
}

/* ---------------- orphaned-engine reaping ---------------- */

/// Where the app records the PID of the engine it just spawned, so a
/// later launch can clean up after a hard kill. `kill_on_drop` never
/// runs when the process is SIGKILLed or SIGTERM'd without a handler
/// (every `cargo tauri dev` rebuild does exactly that), and orphaned
/// servers used to accumulate — seven stale 81920-context engines once
/// filled RAM and swap until the gate refused to start any engine at
/// all ("can't free up enough memory", 2027-01-01).
pub fn engine_pid_file(data_dir: &Path) -> PathBuf {
    data_dir.join("engine.pid")
}

/// Remember the engine's PID right after spawn. Best-effort: a pid file
/// we can't write only costs a future reap, never this launch.
fn record_engine_pid(data_dir: &Path, pid: u32) {
    let _ = std::fs::write(engine_pid_file(data_dir), pid.to_string());
}

/// Kill an engine a previous run left behind, if it is still alive and
/// is really one of ours. Called once at app startup on its own thread —
/// it must never delay the UI. Returns true when a stale engine was
/// found and stopped. The pid file is removed on every path: a record
/// we refused (dead pid, reused pid, not our binary) is a record that
/// must not be retried forever.
pub fn reap_stale_engine(data_dir: &Path) -> bool {
    let pid_file = engine_pid_file(data_dir);
    let Ok(contents) = std::fs::read_to_string(&pid_file) else {
        return false;
    };
    let pid: u32 = match contents.trim().parse() {
        Ok(pid) => pid,
        Err(_) => {
            let _ = std::fs::remove_file(&pid_file);
            return false;
        }
    };
    // Never chase pid 0, ourselves, or a pid that has already exited.
    if pid == 0 || pid == std::process::id() || !pid_alive(pid) {
        let _ = std::fs::remove_file(&pid_file);
        return false;
    }
    // The recorded pid may have been reused by an unrelated process
    // since we wrote it — only kill when the live process really is a
    // Jerry engine (its executable lives under our llama/ directory;
    // on Windows, where paths aren't readable this way, the image name
    // must be llama-server.exe).
    if !process_is_our_engine(pid, data_dir) {
        let _ = std::fs::remove_file(&pid_file);
        return false;
    }
    terminate(pid, false); // SIGTERM: llama-server shuts down cleanly
    if wait_until_dead(pid, Duration::from_millis(1500)) {
        let _ = std::fs::remove_file(&pid_file);
        eprintln!("engine: reaped stale engine (pid {pid})");
        return true;
    }
    terminate(pid, true); // didn't budge — force it
    if wait_until_dead(pid, Duration::from_millis(500)) {
        let _ = std::fs::remove_file(&pid_file);
        eprintln!("engine: reaped stale engine (pid {pid})");
        return true;
    }
    // Still alive after a forced kill — a process wedged in
    // uninterruptible I/O (heavy swap) can delay death past any wait.
    // Keep the record so the NEXT launch tries again instead of
    // leaking this engine forever.
    eprintln!("engine: stale engine (pid {pid}) would not stop - retrying next launch");
    false
}

/// Poll `pid_alive` until the process is gone or the budget runs out.
fn wait_until_dead(pid: u32, budget: Duration) -> bool {
    let deadline = Instant::now() + budget;
    while pid_alive(pid) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

/// The directory our engines live in (`<data>/llama`), resolved so it
/// compares equal to the fully-resolved path the OS reports.
fn engine_root(data_dir: &Path) -> PathBuf {
    let root = data_dir.join("llama");
    std::fs::canonicalize(&root).unwrap_or(root)
}

/// Is the process at `pid` live (a zombie counts as dead)?
#[cfg(target_os = "linux")]
fn pid_alive(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    // "<pid> (<comm>) <state> …" — comm may contain spaces and parens,
    // so the state is what follows the LAST ')'. 'Z' is a zombie: the
    // process is over, only its exit record lingers.
    match stat
        .rsplit_once(')')
        .map(|(_, rest)| rest.trim().chars().next())
    {
        Some(Some('Z')) | Some(None) | None => false,
        Some(Some(_)) => true,
    }
}

/// Is the process at `pid` live? `kill(pid, 0)` probes without signaling.
#[cfg(all(unix, not(target_os = "linux")))]
fn pid_alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

/// Is the process at `pid` live? `tasklist` answers with one line per
/// match and "INFO: No tasks" when the pid doesn't exist.
#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    tasklist_image(pid).is_some()
}

/// Send `pid` a polite stop, or a forced one when it refused.
#[cfg(unix)]
fn terminate(pid: u32, force: bool) {
    let signal = if force { libc::SIGKILL } else { libc::SIGTERM };
    unsafe {
        libc::kill(pid as i32, signal);
    }
}

/// Windows consoles have no graceful close — `taskkill /F` it is.
#[cfg(windows)]
fn terminate(pid: u32, _force: bool) {
    let _ = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/F"])
        .status();
}

/// Would killing `pid` hit one of our engines? Verified against the
/// live process, never against the record alone: pids get reused.
#[cfg(target_os = "linux")]
fn process_is_our_engine(pid: u32, data_dir: &Path) -> bool {
    // /proc/<pid>/exe is the fully-resolved executable path.
    let root = engine_root(data_dir);
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .map(|exe| exe.starts_with(root))
        .unwrap_or(false)
}

/// BSD `ps -o comm=` prints the executable's full path.
#[cfg(all(unix, not(target_os = "linux")))]
fn process_is_our_engine(pid: u32, data_dir: &Path) -> bool {
    let root = engine_root(data_dir);
    let Ok(out) = std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .output()
    else {
        return false;
    };
    let comm = String::from_utf8_lossy(&out.stdout).trim().to_string();
    out.status.success() && !comm.is_empty() && comm.starts_with(root)
}

/// Windows: `tasklist` exposes only the image name — enough here, since
/// we only ever record pids of processes we spawned ourselves.
#[cfg(windows)]
fn process_is_our_engine(pid: u32, _data_dir: &Path) -> bool {
    tasklist_image(pid)
        .map(|name| name.eq_ignore_ascii_case("llama-server.exe"))
        .unwrap_or(false)
}

/// The image name of `pid` on Windows, or None when it isn't running.
#[cfg(windows)]
fn tasklist_image(pid: u32) -> Option<String> {
    let out = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    if text.contains("INFO: No tasks") || !out.status.success() {
        return None;
    }
    // CSV row: "name.exe","1234","Console","1","1,234 K"
    text.trim().split('"').next().map(str::to_string)
}

/// How the engine is launched: the context window it gets and the KV-cache
/// quality it uses. `target_ctx`/`kv_override` are never passed to
/// `llama-server` — they record what this launch was planned against (the
/// user's saved slider target and cache choice) so the next send can tell
/// whether settings changed and a restart is needed.
#[derive(Clone, Debug)]
pub struct EngineConfig {
    /// Effective context — `min(target, what RAM carries)`.
    pub ctx_size: u32,
    /// Concrete cache quality (Auto is resolved to f16/q8_0/q4_0 before
    /// launch, so the flags are always passed).
    pub kv_quant: Option<String>,
    /// The user's slider target this launch was sized against.
    pub target_ctx: u32,
    /// Raw Advanced-panel cache choice (`None` = Auto).
    pub kv_override: Option<String>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            ctx_size: CONTEXT_SIZE.parse().unwrap_or(4096),
            kv_quant: None,
            target_ctx: CONTEXT_SIZE.parse().unwrap_or(4096),
            kv_override: None,
        }
    }
}

/// Arguments for `llama-server`: loopback only, given model, modest context.
///
/// `--metrics` is always passed — the stats sidebar reads generation rates
/// from `/metrics`, which only exists when the flag is present.
pub fn build_server_args(model_path: &str, port: u16, cfg: &EngineConfig) -> Vec<String> {
    let mut args = vec![
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--port".to_string(),
        port.to_string(),
        "--model".to_string(),
        model_path.to_string(),
        "--ctx-size".to_string(),
        cfg.ctx_size.to_string(),
        "--metrics".to_string(),
        // Jinja chat templates: llama-server translates each model's
        // native tool-call dialect (LFM3-VL's XML) into standard OpenAI
        // JSON tool_calls. Verified live on b13706 + LFM3-VL (2027-01-01):
        // native tool calls and separate reasoning_content both survive
        // the flag; without it the template conversion is the server's
        // older built-in path.
        "--jinja".to_string(),
    ];
    if let Some(quant) = &cfg.kv_quant {
        args.push("--cache-type-k".to_string());
        args.push(quant.clone());
        args.push("--cache-type-v".to_string());
        args.push(quant.clone());
    }
    args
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
    // Drop leading non-conversation messages (the stored welcome intro)
    // — but preserve a leading system prompt: the predicate must stop
    // at "system" too, or a system-first history (the voice agent's)
    // silently loses its instructions before they reach the model.
    let history: Vec<Value> = messages
        .iter()
        .skip_while(|message| message.role != "user" && message.role != "system")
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
    if let (Some(object), Some(sampling)) =
        (body.as_object_mut(), sampling_for(model_key).as_object())
    {
        for (key, value) in sampling {
            object.insert(key.clone(), value.clone());
        }
    }
    body
}

/// The engine's own per-request token counts, stamped on the final
/// streamed chunk (`timings.prompt_n` / `timings.predicted_n`). These are
/// measurements the engine took while generating — never estimated here.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TokenCounts {
    /// Prompt tokens the engine read for this request.
    pub prompt_tokens: u64,
    /// Tokens the engine generated for this request.
    pub generated_tokens: u64,
}

/// Incremental Server-Sent Events reader for `data:` lines.
///
/// Feeding it arbitrary byte slices (as the HTTP body arrives) yields any
/// complete text deltas inside them. `[DONE]` sets a flag the caller checks.
/// The engine's `timings` measurement (when present) is kept alongside —
/// observed, never computed.
#[derive(Default)]
pub struct SseParser {
    buffer: String,
    done: bool,
    token_counts: Option<TokenCounts>,
    /// Native tool-call fragments by index: (id, name, arguments-so-far).
    tool_calls: std::collections::BTreeMap<usize, (String, String, String)>,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed raw bytes; returns the deltas that completed in this chunk —
    /// answer text (`delta.content`) and, for reasoning models, the
    /// model's thinking (`delta.reasoning_content`), each tagged.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<StreamDelta> {
        self.buffer.push_str(&String::from_utf8_lossy(bytes));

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
            if let Some(mut chunk_deltas) = extract_deltas(data) {
                deltas.append(&mut chunk_deltas);
            }
            if let Some(counts) = extract_token_counts(data) {
                // The final chunk carries it; if a stream ever sent more
                // than one, the last (most complete) measurement wins.
                self.token_counts = Some(counts);
            }
            accumulate_tool_calls(&mut self.tool_calls, data);
        }
        deltas
    }

    pub fn saw_done(&self) -> bool {
        self.done
    }

    /// The engine's token counts from the final chunk, once seen.
    pub fn take_token_counts(&mut self) -> Option<TokenCounts> {
        self.token_counts.take()
    }

    /// The native tool calls reassembled from their fragments, in index
    /// order. Fragments without a name yet are dropped.
    pub fn take_tool_calls(&mut self) -> Vec<CompletedToolCall> {
        std::mem::take(&mut self.tool_calls)
            .into_iter()
            .filter_map(|(_, (id, name, arguments))| {
                if name.is_empty() {
                    None
                } else {
                    Some(CompletedToolCall {
                        id,
                        name,
                        arguments,
                    })
                }
            })
            .collect()
    }
}

/// Fold one payload's `delta.tool_calls` fragments into the accumulator:
/// the first fragment of a call carries `id` + `function.name`, every
/// fragment appends to `function.arguments` (verified against
/// llama-server b13706 + LFM3-VL tool calling, 2027-01-01).
fn accumulate_tool_calls(
    map: &mut std::collections::BTreeMap<usize, (String, String, String)>,
    data: &str,
) {
    let Ok(value) = serde_json::from_str::<Value>(data) else {
        return;
    };
    let Some(calls) = value
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|choice| choice.get("delta"))
        .and_then(|delta| delta.get("tool_calls"))
        .and_then(Value::as_array)
    else {
        return;
    };
    for (position, call) in calls.iter().enumerate() {
        let index = call
            .get("index")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(position);
        let entry = map.entry(index).or_default();
        if let Some(id) = call.get("id").and_then(Value::as_str) {
            entry.0 = id.to_string();
        }
        if let Some(function) = call.get("function") {
            if let Some(name) = function.get("name").and_then(Value::as_str) {
                entry.1.push_str(name);
            }
            if let Some(args) = function.get("arguments").and_then(Value::as_str) {
                entry.2.push_str(args);
            }
        }
    }
}

/// One streamed piece of a reply.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamDelta {
    pub text: String,
    /// `true` = the model's reasoning (`delta.reasoning_content` — what
    /// reasoning models like LFM3-VL think before answering; llama.cpp's
    /// server emits it as its own delta field, verified against b13706),
    /// `false` = the answer (`delta.content`).
    pub reasoning: bool,
}

/// Pull `choices[0].delta` out of one `data:` payload: reasoning first,
/// then the answer — one chunk can carry both fields at once. Null and
/// empty fields yield nothing (the reasoning phase sends
/// `{"role":"assistant","content":null}` chunks).
fn extract_deltas(data: &str) -> Option<Vec<StreamDelta>> {
    let value: Value = serde_json::from_str(data).ok()?;
    let delta = value.get("choices")?.get(0)?.get("delta")?;
    let mut out = Vec::new();
    if let Some(text) = delta.get("reasoning_content").and_then(Value::as_str) {
        if !text.is_empty() {
            out.push(StreamDelta {
                text: text.to_string(),
                reasoning: true,
            });
        }
    }
    if let Some(text) = delta.get("content").and_then(Value::as_str) {
        if !text.is_empty() {
            out.push(StreamDelta {
                text: text.to_string(),
                reasoning: false,
            });
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Pull the engine's own `timings` measurement out of a `data:` payload.
///
/// The engine stamps it on the final streamed chunk, so this is a real
/// per-request number — if it isn't there, the caller gets `None` instead
/// of an estimate.
fn extract_token_counts(data: &str) -> Option<TokenCounts> {
    let value: Value = serde_json::from_str(data).ok()?;
    let timings = value.get("timings")?;
    Some(TokenCounts {
        prompt_tokens: timings.get("prompt_n")?.as_u64()?,
        generated_tokens: timings.get("predicted_n")?.as_u64()?,
    })
}

/// The engine log says the model's architecture is unknown to it. Either the
/// cached engine predates the model (an old build without `lfm3` support) or
/// the file is junk — and the fix is the same either way: drop the cached
/// engine so the next attempt runs the current release. If the file really is
/// broken, that second attempt fails again and `explain_failure` gives the
/// honest "damaged file" answer instead.
pub fn needs_engine_refresh(log_tail: &str) -> bool {
    log_tail
        .to_lowercase()
        .contains("unknown model architecture")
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
pub async fn start(
    binary: &LlamaBinary,
    model_path: &str,
    data_dir: &Path,
    cfg: &EngineConfig,
) -> Result<Engine, String> {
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
        .args(build_server_args(model_path, port, cfg))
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
    // Leave a trail: if this process is hard-killed later, the next
    // launch reaps the engine instead of letting it pile up (see
    // `reap_stale_engine`).
    record_engine_pid(data_dir, child.id().unwrap_or(0));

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
                    target_ctx: cfg.target_ctx,
                    kv_override: cfg.kv_override.clone(),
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

/// One streamed reply plus the measurements taken while it streamed.
/// Nothing here is estimated: the text is what arrived, the timings and
/// counts were observed along the way.
/// One completed native tool call from the stream (`delta.tool_calls`
/// fragments reassembled by index — the OpenAI streaming shape).
#[derive(Debug, Clone, PartialEq)]
pub struct CompletedToolCall {
    pub id: String,
    pub name: String,
    /// The arguments JSON text, exactly as streamed.
    pub arguments: String,
}

#[derive(Debug, PartialEq)]
pub struct StreamedReply {
    /// The accumulated reply text.
    pub text: String,
    /// Milliseconds from request dispatch to the first delta handed to
    /// the channel. `None` on the quiet path (no channel) or when no
    /// delta ever arrived.
    pub ttft_ms: Option<u64>,
    /// The engine's token counts from the final chunk — `None` when the
    /// stream ended without one (e.g. a broken connection).
    pub tokens: Option<TokenCounts>,
    /// The stream was cut short by a stop request (`stop_generation`)
    /// rather than by the model finishing. The partial text is kept.
    pub cancelled: bool,
    /// Native tool calls the model emitted (`delta.tool_calls`), in
    /// order. Empty for models without tool calling and for every chat
    /// request (chat never sends `tools`, so this stays empty there).
    pub tool_calls: Vec<CompletedToolCall>,
}

/// POST a chat request and stream the reply.
///
/// Returns everything received so far — even when the connection breaks
/// mid-reply — as long as at least some text arrived. An `Err` means nothing
/// usable came back, with a plain-language reason.
///
/// Streaming behavior is unchanged; the reply simply carries the timings
/// and token counts observed along the way for the dashboard.
pub async fn stream_chat(
    port: u16,
    body: &Value,
    on_delta: &Option<tauri::ipc::Channel<String>>,
    cancel: &AtomicBool,
) -> Result<StreamedReply, String> {
    stream_chat_inner(port, body, on_delta, None, cancel).await
}

/// The voice-agent variant: the model's reasoning (`delta.reasoning_content`)
/// is forwarded to `on_reasoning` as it arrives — the voice stage shows it
/// live, kept visually separate from the answer. Answer deltas flow exactly
/// as in [`stream_chat`] (channel + `StreamedReply.text`); reasoning never
/// joins the reply text, so speech, persistence, and the SEARCH protocol
/// only ever see the answer.
pub async fn stream_chat_with_reasoning(
    port: u16,
    body: &Value,
    on_delta: &Option<tauri::ipc::Channel<String>>,
    on_reasoning: &mut (dyn FnMut(String) + Send),
    cancel: &AtomicBool,
) -> Result<StreamedReply, String> {
    stream_chat_inner(port, body, on_delta, Some(on_reasoning), cancel).await
}

async fn stream_chat_inner(
    port: u16,
    body: &Value,
    on_delta: &Option<tauri::ipc::Channel<String>>,
    mut on_reasoning: Option<&mut (dyn FnMut(String) + Send)>,
    cancel: &AtomicBool,
) -> Result<StreamedReply, String> {
    // "Request dispatch" for time-to-first-token: from here to the first
    // delta the UI receives.
    let dispatched = Instant::now();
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
        return Err("The model engine couldn't handle that request. Please try again.".to_string());
    }

    let mut parser = SseParser::new();
    let mut text = String::new();
    let mut ttft_ms: Option<u64> = None;

    enum WaitOutcome {
        Chunk(Vec<u8>),
        End,
        Cancelled,
    }

    let mut stream_broken = false;
    let mut cancelled = false;
    loop {
        // Wait for the next chunk, but notice a stop request within
        // ~200 ms so the UI can cancel promptly.
        let outcome = loop {
            tokio::select! {
                maybe = response.chunk() => match maybe {
                    Ok(Some(bytes)) => break WaitOutcome::Chunk(bytes.to_vec()),
                    Ok(None) => break WaitOutcome::End,
                    Err(_) => {
                        stream_broken = true;
                        break WaitOutcome::End;
                    }
                },
                _ = tokio::time::sleep(Duration::from_millis(200)) => {
                    if cancel.load(Ordering::Relaxed) {
                        break WaitOutcome::Cancelled;
                    }
                }
            }
        };
        match outcome {
            WaitOutcome::Chunk(bytes) => {
                for delta in parser.push(&bytes) {
                    if delta.reasoning {
                        // Reasoning never joins the reply text: it is
                        // not spoken, persisted, or searched over — the
                        // voice stage shows it, and that is all it does.
                        if let Some(sink) = on_reasoning.as_mut() {
                            sink(delta.text);
                        }
                        continue;
                    }
                    text.push_str(&delta.text);
                    if let Some(channel) = on_delta {
                        // The first token the UI actually sees — stamped
                        // once, on the way to the channel. The quiet path
                        // never enters here, so it has no first token to
                        // time (its `ttft_ms` stays `None`).
                        if ttft_ms.is_none() {
                            ttft_ms = Some(dispatched.elapsed().as_millis() as u64);
                        }
                        let _ = channel.send(delta.text);
                    }
                }
                if parser.saw_done() {
                    break;
                }
            }
            WaitOutcome::End => {
                // Connection broke or the stream ended: keep whatever
                // arrived, complain only if nothing did.
                if stream_broken && text.is_empty() {
                    return Err(
                        "The connection to the model engine broke before any reply came in. Please try again."
                            .to_string(),
                    );
                }
                break;
            }
            WaitOutcome::Cancelled => {
                cancelled = true;
                break;
            }
        }
    }

    Ok(StreamedReply {
        text,
        ttft_ms,
        tokens: parser.take_token_counts(),
        cancelled,
        tool_calls: parser.take_tool_calls(),
    })
}

/* ---------------- dynamic context sizing ---------------- */

/// RAM kept free for the operating system and anything else the user opens
/// while chatting. Calibrated Dec 2026: the engine alone holds ~800 MB
/// beyond the model file (measured: 1.9 GB RSS for LFM3's 1.1 GB file),
/// and the standing decision is a solid 4 GB cushion on top of the model.
pub const OS_HEADROOM: u64 = 4 * 1024 * 1024 * 1024;
/// First run sizes the slider to this percentage of usable RAM.
const FIRST_RUN_PERCENT: u64 = 15;
/// Standing preferences, on the slider's 1024-step grid: at least ~20k
/// tokens when RAM allows, about 80k when it's plentiful.
pub const PREFERRED_MIN_CTX: u32 = 20_480;
pub const PREFERRED_MAX_CTX: u32 = 81_920;
/// Smallest context the engine starts with — the slider's own floor.
pub const MIN_CTX: u32 = 2048;
/// Largest target the slider accepts (kept in step with `save_advanced`).
pub const MAX_CTX: u32 = 131_072;

/// KV-cache bytes one token costs at the given cache quality.
///
/// `bpt = elem_size(quant) × Σ_layers kv_heads × (key_length + value_length)`
///
/// `elem_size` is bytes per element including block overhead (llama.cpp
/// block layouts): f16 = 2, q8_0 = 34/32, q4_0 = 18/32. Unknown qualities
/// fall back to f16 — the most expensive step of the Auto ladder — so an
/// unrecognised value can only ever make the budget more conservative.
///
/// Sliding-window layers are excluded when the header carries a per-layer
/// pattern: their cache is bounded by the window (256 tokens on LFM3) and
/// doesn't grow with the context. Verified against the real engine —
/// `llama-server` allocates 12,288 B/token at f16 for LFM3-VL, which is
/// 6 full-attention layers × 4 KV heads × 128 dims × (K+V) × 2 bytes
/// (measured by RSS delta across context sizes: 12,265 B/token).
pub fn bytes_per_token(arch: &GgufArch, quant: &str) -> u64 {
    let elem_size = match quant {
        "f32" => 4.0,
        "f16" | "bf16" => 2.0,
        "f8_e4m3" => 1.0,
        "q8_0" => 34.0 / 32.0,
        "q4_0" | "iq4_nl" => 18.0 / 32.0,
        "q4_1" => 20.0 / 32.0,
        "q5_0" => 26.0 / 32.0,
        "q5_1" => 28.0 / 32.0,
        _ => 2.0,
    };
    let has_pattern = arch.sliding.iter().any(|&sliding| sliding);
    let sum_heads = |include: fn(&bool) -> bool| -> u64 {
        arch.kv_heads
            .iter()
            .zip(&arch.sliding)
            .filter(|(_, sliding)| include(sliding))
            .map(|(heads, _)| u64::from(*heads))
            .sum()
    };
    // Pattern present → window-limited layers don't scale with the
    // context. If that would exclude every layer, count them all instead
    // (over-estimating is always the safe direction).
    let heads = if has_pattern {
        let scaling = sum_heads(|sliding| !sliding);
        if scaling > 0 {
            scaling
        } else {
            sum_heads(|_| true)
        }
    } else {
        sum_heads(|_| true)
    };
    let dims = u64::from(arch.key_length) + u64::from(arch.value_length);
    (elem_size * heads as f64 * dims as f64).ceil() as u64
}

/// The Auto ladder: the finest cache quality whose full target context fits
/// the budget (f16 → q8_0 → q4_0). When nothing fits the target, the
/// coarsest quality wins — it buys the largest context, and no finer
/// quality could fit that larger context either.
pub fn pick_kv_quant(budget: u64, target_ctx: u32, arch: &GgufArch) -> &'static str {
    for quant in ["f16", "q8_0", "q4_0"] {
        let cost = bytes_per_token(arch, quant).saturating_mul(u64::from(target_ctx));
        if cost <= budget {
            return quant;
        }
    }
    "q4_0"
}

/// What the cache may draw on: free RAM minus the model file (its weights
/// load alongside the cache) minus the OS headroom.
fn usable_budget(free_ram: u64, model_bytes: u64) -> u64 {
    free_ram.saturating_sub(model_bytes.saturating_add(OS_HEADROOM))
}

/// Free RAM the engine may draw on: `MemAvailable` on Linux — what the
/// kernel says is available to new workloads, including reclaimable page
/// cache. When it can't be determined (other platforms, unreadable
/// procfs), returns `u64::MAX` so sizing treats RAM as unconstrained and
/// falls back to the user's own target instead of inventing a limit we
/// can't verify.
pub fn free_ram() -> u64 {
    read_mem_available().unwrap_or(u64::MAX)
}

#[cfg(target_os = "linux")]
fn read_mem_available() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text
        .lines()
        .find(|line| line.starts_with("MemAvailable:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    (kb > 0).then_some(kb * 1024)
}

#[cfg(not(target_os = "linux"))]
fn read_mem_available() -> Option<u64> {
    None
}

/// The first-run slider target: exactly 15% of the RAM that's usable for
/// the cache, held between the standing preferences — never below ~20k
/// when the machine can carry it, never above ~80k — and always within
/// the slider's own range.
pub fn first_run_target_ctx(free_ram: u64, model_bytes: u64, arch: &GgufArch) -> u32 {
    let budget = usable_budget(free_ram, model_bytes);
    let bpt = bytes_per_token(arch, "f16").max(1);
    // u128: budget × percent can overflow u64 on very large machines.
    let mut tokens =
        (u128::from(budget) * FIRST_RUN_PERCENT as u128 / 100 / u128::from(bpt)) as u64;
    if tokens < u64::from(PREFERRED_MIN_CTX)
        && budget >= u64::from(PREFERRED_MIN_CTX).saturating_mul(bpt)
    {
        tokens = u64::from(PREFERRED_MIN_CTX);
    }
    tokens
        .min(u64::from(PREFERRED_MAX_CTX))
        .max(u64::from(MIN_CTX)) as u32
}

/// What the engine should launch with, given the user's target and what
/// the machine can actually carry right now.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextPlan {
    /// Effective context passed to `--ctx-size`.
    pub ctx_size: u32,
    /// Concrete cache quality passed to `--cache-type-k`/`--cache-type-v`.
    pub kv_quant: String,
    /// The effective context fell below the user's target — RAM forced it.
    pub backed_off: bool,
}

/// Size the engine: pick the cache quality, clamp the target to what
/// currently fits, and refuse (in plain language) when not even the
/// smallest supported context would fit.
///
/// `free_ram` of `u64::MAX` means "unknown" and leaves the target alone.
pub fn plan_context(
    target_ctx: u32,
    free_ram: u64,
    model_bytes: u64,
    arch: &GgufArch,
    kv_override: Option<&str>,
) -> Result<ContextPlan, String> {
    let target = target_ctx.clamp(MIN_CTX, MAX_CTX);
    let budget = usable_budget(free_ram, model_bytes);
    let quant = match kv_override {
        Some(override_) if override_ != "auto" && crate::store::valid_kv_quant(override_) => {
            override_
        }
        _ => pick_kv_quant(budget, target, arch),
    };
    let bpt = bytes_per_token(arch, quant).max(1);
    let fits = budget / bpt;
    if fits < u64::from(MIN_CTX) {
        return Err(
            "Jerry can't free up enough memory to run the model right now. \
             Close some other apps and try again."
                .to_string(),
        );
    }
    // Effective context = the smaller of the user's target and the hard
    // ceiling. The ~20k floor follows automatically: while RAM can carry
    // 20k (and the target is at least that), the ceiling is above it —
    // below that,20k genuinely doesn't fit.
    let ctx_size = u64::from(target).min(fits) as u32;
    Ok(ContextPlan {
        ctx_size,
        kv_quant: quant.to_string(),
        backed_off: ctx_size < target,
    })
}

/* ---------------- live stats for the sidebar ---------------- */

/// One snapshot of the running engine, polled twice a second and pushed to
/// the stats sidebar. Every field is plain data the UI can render directly.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct EngineStats {
    /// False when no engine process is running (fresh app, before the
    /// first reply).
    pub running: bool,
    /// Context window the engine was started with, in tokens.
    pub ctx: u32,
    /// Tokens in the current (or most recent) sequence — how much of the
    /// window the conversation is using.
    pub used: u32,
    /// The engine is working on a request right now.
    pub processing: bool,
    /// Prompt-evaluation progress while `processing`: tokens done so far
    /// and total to read. Both are 0 outside the reading phase.
    pub prefill_done: u32,
    pub prefill_total: u32,
    /// Server-measured generation speed (tokens/s) from `/metrics`.
    pub gen_tps: Option<f64>,
    /// Server-measured prompt-reading speed (tokens/s) from `/metrics`.
    pub prompt_tps: Option<f64>,
}

impl EngineStats {
    /// The state to show when nothing is running.
    pub fn idle() -> Self {
        Self {
            running: false,
            ctx: 0,
            used: 0,
            processing: false,
            prefill_done: 0,
            prefill_total: 0,
            gen_tps: None,
            prompt_tps: None,
        }
    }
}

/// Read `/slots` (always on) and `/metrics` (needs `--metrics`) once.
///
/// Returns `None` when the engine can't be reached — the caller falls back
/// to the idle state instead of showing a broken sidebar.
pub async fn fetch_stats(port: u16) -> Option<EngineStats> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(900))
        .build()
        .ok()?;
    let response = client
        .get(format!("http://127.0.0.1:{port}/slots"))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body = response.text().await.ok()?;
    let mut stats = parse_slots(&body)?;

    // Rates are a bonus: a missing or slow /metrics must never break the
    // sidebar, so this leg is best-effort.
    if let Ok(response) = client
        .get(format!("http://127.0.0.1:{port}/metrics"))
        .send()
        .await
    {
        if response.status().is_success() {
            if let Ok(body) = response.text().await {
                apply_metrics(&mut stats, &body);
            }
        }
    }
    Some(stats)
}

/// Pull the sidebar numbers out of a `/slots` JSON body.
///
/// The engine serves a slim shape for fresh slots (`n_ctx`,
/// `is_processing`) and adds `n_prompt_tokens` / `n_prompt_tokens_processed`
/// once a slot has seen a prompt — so the busiest slot wins, then any slot
/// that has held a prompt, then the first one.
fn parse_slots(body: &str) -> Option<EngineStats> {
    let value: Value = serde_json::from_str(body).ok()?;
    let slots = value.as_array()?;

    let processing = slots
        .iter()
        .any(|slot| slot["is_processing"].as_bool() == Some(true));
    let active = slots
        .iter()
        .find(|slot| slot["is_processing"].as_bool() == Some(true))
        .or_else(|| slots.iter().find(|slot| !slot["n_prompt_tokens"].is_null()))
        .or_else(|| slots.first())?;

    let mut stats = EngineStats::idle();
    stats.running = true;
    stats.processing = processing;
    stats.ctx = active["n_ctx"].as_u64().unwrap_or(0) as u32;
    stats.used = active["n_prompt_tokens"].as_u64().unwrap_or(0) as u32;
    if processing {
        stats.prefill_total = stats.used;
        stats.prefill_done = active["n_prompt_tokens_processed"].as_u64().unwrap_or(0) as u32;
    }
    Some(stats)
}

/// Fold Prometheus-style `/metrics` text into a stats snapshot: the
/// generation rate (the sidebar's "Speed"), the prompt rate, and the
/// engine-wide busy flag. Unknown lines are ignored.
fn apply_metrics(stats: &mut EngineStats, body: &str) {
    for line in body.lines() {
        if line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(name), Some(raw)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Ok(value) = raw.parse::<f64>() else {
            continue;
        };
        match name {
            "llamacpp:predicted_tokens_seconds" => stats.gen_tps = Some(value),
            "llamacpp:prompt_tokens_seconds" => stats.prompt_tps = Some(value),
            "llamacpp:requests_processing" if value > 0.0 => {
                stats.processing = true;
            }
            _ => {}
        }
    }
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
    fn server_args_bind_loopback_with_model_and_metrics() {
        let args = build_server_args("/models/ministral.gguf", 8947, &EngineConfig::default());
        assert_eq!(args[..4], ["--host", "127.0.0.1", "--port", "8947"]);
        assert_eq!(args[4], "--model");
        assert_eq!(args[5], "/models/ministral.gguf");
        assert_eq!(args[6], "--ctx-size");
        assert_eq!(args[7], "4096");
        assert_eq!(args[8], "--metrics", "the stats sidebar needs /metrics");
        assert_eq!(
            args[9], "--jinja",
            "jinja templates translate native tool calls"
        );
        assert_eq!(args.len(), 10);
        assert!(
            !args.iter().any(|arg| arg == "--cache-type-k"),
            "with no quality chosen, no cache flags are passed"
        );
    }

    /// A decoy "engine": a real long-lived process whose executable
    /// sits under the engine root, exactly where a real orphan's would.
    /// The caller always reaps it — the test polls `try_wait` until the
    /// decoy is gone (that poll IS the assertion).
    #[cfg(unix)]
    #[allow(clippy::zombie_processes)]
    fn spawn_decoy(dir: &Path) -> std::process::Child {
        let llama = dir.join("llama");
        std::fs::create_dir_all(&llama).expect("llama dir");
        let decoy = llama.join("llama-server");
        std::fs::copy("/bin/sleep", &decoy).expect("copy sleep");
        // A fork can fail transiently while the machine is under strain
        // (a rebuild running alongside the tests, a full disk, swap at
        // 100% — observed only in those windows, never in 150+ calm
        // runs). Retry, and keep the real OS error if every attempt
        // fails so the next occurrence is diagnosable.
        let mut last_err = None;
        for attempt in 0..3 {
            match std::process::Command::new(&decoy).arg("300").spawn() {
                Ok(child) => return child,
                Err(err) => {
                    last_err = Some(err);
                    if attempt < 2 {
                        std::thread::sleep(Duration::from_millis(250));
                    }
                }
            }
        }
        panic!(
            "spawn decoy after 3 attempts: {}",
            last_err.expect("at least one attempt")
        );
    }

    #[cfg(unix)]
    #[test]
    fn stale_engine_is_reaped_on_startup() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut child = spawn_decoy(dir.path());
        record_engine_pid(dir.path(), child.id());

        let reaped = reap_stale_engine(dir.path());

        // A delivered signal can take a moment to land on a loaded
        // machine — poll before calling it a failure, and report what
        // the reaper decided so any real failure is diagnosable. No
        // panics between spawn and the reap below: every path ends by
        // killing (no-op on an already-reaped child) and waiting.
        let mut stopped = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if child.try_wait().is_ok_and(|status| status.is_some()) {
                stopped = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            stopped,
            "the decoy engine must be stopped (reaper said reaped={reaped})"
        );
        // A successful reap consumes the record; a refused or failed one
        // keeps it for the next launch (never here — see the poll above).
        if reaped {
            assert!(
                !engine_pid_file(dir.path()).exists(),
                "a successful reap consumes the record"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn reaper_never_kills_a_stranger_pid() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Outside the engine root: what a reused pid looks like when an
        // unrelated process happens to inherit it.
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("300")
            .spawn()
            .expect("spawn stranger");
        record_engine_pid(dir.path(), child.id());

        // Observe first, reap the child, THEN assert — so no panic path
        // can leave the stranger behind un-waited.
        let refused = !reap_stale_engine(dir.path());
        let untouched = child.try_wait().is_ok_and(|status| status.is_none());
        let record_gone = !engine_pid_file(dir.path()).exists();
        let _ = child.kill();
        let _ = child.wait();

        assert!(refused, "a stranger is never ours");
        assert!(untouched, "the stranger must be untouched");
        assert!(record_gone, "the refusal consumes the record");
    }

    #[cfg(unix)]
    #[test]
    fn reaper_clears_a_dead_pid_record() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("0.05")
            .spawn()
            .expect("spawn");
        let pid = child.id();
        child.wait().expect("wait for exit");

        record_engine_pid(dir.path(), pid);
        assert!(
            !reap_stale_engine(dir.path()),
            "a dead pid is nothing to reap"
        );
        assert!(!engine_pid_file(dir.path()).exists());
    }

    #[test]
    fn reaper_refuses_to_kill_the_app_itself() {
        let dir = tempfile::tempdir().expect("tempdir");
        record_engine_pid(dir.path(), std::process::id());

        assert!(!reap_stale_engine(dir.path()));
        assert!(!engine_pid_file(dir.path()).exists());
        // Reaching here alive IS the assertion.
    }

    #[test]
    fn reaper_ignores_a_malformed_record() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(engine_pid_file(dir.path()), "not a pid").expect("write");

        assert!(!reap_stale_engine(dir.path()));
        assert!(!engine_pid_file(dir.path()).exists());
    }

    #[test]
    fn server_args_apply_the_context_and_kv_cache_override() {
        let cfg = EngineConfig {
            ctx_size: 8192,
            kv_quant: Some("q8_0".to_string()),
            ..Default::default()
        };
        let args = build_server_args("/models/m.gguf", 9001, &cfg);
        assert_eq!(args[6], "--ctx-size");
        assert_eq!(args[7], "8192");
        let k = args
            .iter()
            .position(|arg| arg == "--cache-type-k")
            .expect("k flag");
        assert_eq!(args[k + 1], "q8_0");
        let v = args
            .iter()
            .position(|arg| arg == "--cache-type-v")
            .expect("v flag");
        assert_eq!(args[v + 1], "q8_0");
    }

    /* ---------- dynamic context sizing ---------- */

    /// LFM3-VL's real header shape (read from the shipped file): 24 layers,
    /// 4 KV heads on the even layers from 2 on (11 layers), sliding window
    /// every 4th layer from 4 (5 of those) — leaving 6 layers whose cache
    /// grows with the context.
    fn lfm3_arch() -> GgufArch {
        let mut kv_heads = vec![0u32; 24];
        for (index, heads) in kv_heads.iter_mut().enumerate() {
            if index >= 2 && index % 2 == 0 {
                *heads = 4;
            }
        }
        let mut sliding = vec![false; 24];
        for index in [4usize, 8, 12, 16, 20] {
            sliding[index] = true;
        }
        GgufArch {
            n_layer: 24,
            kv_heads,
            key_length: 128,
            value_length: 128,
            sliding,
        }
    }

    /// A plain32-layer llama-shaped model (also the conservative fallback).
    fn llama_arch() -> GgufArch {
        GgufArch {
            n_layer: 32,
            kv_heads: vec![8; 32],
            key_length: 128,
            value_length: 128,
            sliding: vec![false; 32],
        }
    }

    const GIB: u64 = 1024 * 1024 * 1024;
    const LFM3_FILE: u64 = 1_099_627_104;

    /// Free RAM that leaves exactly `budget` usable after the model file
    /// and the OS headroom come off the top.
    fn free_for(budget: u64) -> u64 {
        budget + LFM3_FILE + OS_HEADROOM
    }

    #[test]
    fn bytes_per_token_matches_the_measured_engine() {
        let arch = lfm3_arch();
        // Cross-checked against llama-server by RSS delta across context
        // sizes: f16 measured 12,265 (exact 12,288), q8_0 measured 6,531
        // (exact 6,528), q4_0 measured 3,456 on the cleanest pair.
        assert_eq!(bytes_per_token(&arch, "f16"), 12_288);
        assert_eq!(bytes_per_token(&arch, "q8_0"), 6_528);
        assert_eq!(bytes_per_token(&arch, "q4_0"), 3_456);
        assert_eq!(bytes_per_token(&arch, "f32"), 24_576);
        // Unknown qualities price as f16 — the safest ladder step.
        assert_eq!(
            bytes_per_token(&arch, "banana"),
            bytes_per_token(&arch, "f16")
        );
    }

    #[test]
    fn bytes_per_token_counts_every_layer_without_a_pattern() {
        // No sliding-window pattern → every KV layer scales (the
        // conservative fallback shape: 32 × 8 × 256 dims × f16).
        assert_eq!(bytes_per_token(&llama_arch(), "f16"), 131_072);
    }

    #[test]
    fn auto_ladder_picks_the_finest_quality_that_fits_the_target() {
        let arch = lfm3_arch();
        let target = 81_920u32;
        let f16_cost = bytes_per_token(&arch, "f16") * u64::from(target);
        let q8_cost = bytes_per_token(&arch, "q8_0") * u64::from(target);
        assert_eq!(pick_kv_quant(f16_cost, target, &arch), "f16");
        assert_eq!(pick_kv_quant(f16_cost - 1, target, &arch), "q8_0");
        assert_eq!(pick_kv_quant(q8_cost, target, &arch), "q8_0");
        assert_eq!(pick_kv_quant(q8_cost - 1, target, &arch), "q4_0");
        assert_eq!(pick_kv_quant(0, target, &arch), "q4_0");
    }

    #[test]
    fn plenty_of_ram_keeps_the_target_at_f16() {
        let plan = plan_context(81_920, 32 * GIB, LFM3_FILE, &lfm3_arch(), None).expect("plans");
        assert_eq!(plan.ctx_size, 81_920);
        assert_eq!(plan.kv_quant, "f16");
        assert!(!plan.backed_off);
    }

    #[test]
    fn mid_ram_steps_the_cache_down_but_keeps_the_target() {
        // 700 MB of budget: f16 (1.007 GB at target) doesn't fit, q8_0
        // (534 MB) does — and the ceiling still clears the target.
        let budget = 700_000_000;
        let plan =
            plan_context(81_920, free_for(budget), LFM3_FILE, &lfm3_arch(), None).expect("plans");
        assert_eq!(plan.kv_quant, "q8_0");
        assert_eq!(plan.ctx_size, 81_920);
        assert!(!plan.backed_off);
    }

    #[test]
    fn tight_ram_backs_off_to_the_twenty_k_preference() {
        // Budget buys exactly the ~20k preference at the coarsest quality.
        let budget = u64::from(PREFERRED_MIN_CTX) * bytes_per_token(&lfm3_arch(), "q4_0");
        let plan =
            plan_context(81_920, free_for(budget), LFM3_FILE, &lfm3_arch(), None).expect("plans");
        assert_eq!(plan.kv_quant, "q4_0");
        assert_eq!(plan.ctx_size, PREFERRED_MIN_CTX);
        assert!(plan.backed_off, "the sidebar must be able to say so");
    }

    #[test]
    fn absurdly_low_ram_fails_in_plain_words() {
        // 5 MB of budget: even the smallest supported context doesn't fit.
        let err = plan_context(81_920, free_for(5_000_000), LFM3_FILE, &lfm3_arch(), None)
            .expect_err("must refuse");
        assert!(err.contains("enough memory"), "got: {err}");
        assert!(err.contains("Close some other apps"), "got: {err}");
    }

    #[test]
    fn unknown_free_ram_keeps_the_users_target() {
        // u64::MAX = "couldn't tell" → no invented limit, no backoff.
        let plan = plan_context(81_920, u64::MAX, LFM3_FILE, &lfm3_arch(), None).expect("plans");
        assert_eq!(plan.ctx_size, 81_920);
        assert_eq!(plan.kv_quant, "f16");
        assert!(!plan.backed_off);
    }

    #[test]
    fn a_cache_override_beats_the_ladder() {
        let plan =
            plan_context(81_920, 32 * GIB, LFM3_FILE, &lfm3_arch(), Some("q8_0")).expect("plans");
        assert_eq!(plan.kv_quant, "q8_0");
        // An unusable stored value falls back to Auto rather than reaching
        // the engine's command line.
        let plan =
            plan_context(81_920, 32 * GIB, LFM3_FILE, &lfm3_arch(), Some("banana")).expect("plans");
        assert_eq!(plan.kv_quant, "f16");
    }

    #[test]
    fn first_run_caps_at_the_eighty_k_preference() {
        let target = first_run_target_ctx(64 * GIB, LFM3_FILE, &lfm3_arch());
        assert_eq!(target, PREFERRED_MAX_CTX);
    }

    #[test]
    fn first_run_is_exactly_fifteen_percent_of_usable_ram() {
        // Usable budget of 4 GB → 15% = 600 MB ÷ 12,288 B/token.
        let budget = 4_000_000_000;
        let target = first_run_target_ctx(free_for(budget), LFM3_FILE, &lfm3_arch());
        assert_eq!(target, (4_000_000_000u64 * 15 / 100 / 12_288) as u32);
        assert_eq!(target, 48_828);
    }

    #[test]
    fn first_run_floors_at_the_twenty_k_preference_when_ram_carries_it() {
        // 15% of a 1 GB budget is only ~12k tokens, but 20k fits easily.
        let budget = 1_000_000_000;
        let target = first_run_target_ctx(free_for(budget), LFM3_FILE, &lfm3_arch());
        assert_eq!(target, PREFERRED_MIN_CTX);
    }

    #[test]
    fn first_run_never_drops_below_the_slider_floor() {
        // No budget at all → the slider's own minimum, never below it.
        let target = first_run_target_ctx(LFM3_FILE + OS_HEADROOM, LFM3_FILE, &lfm3_arch());
        assert_eq!(target, MIN_CTX);
        assert!((MIN_CTX..=MAX_CTX).contains(&target));
    }

    #[test]
    fn free_ram_is_sane_where_it_can_be_read() {
        let ram = free_ram();
        if cfg!(target_os = "linux") {
            assert!(ram > 0, "procfs should answer on Linux");
            assert_ne!(ram, u64::MAX, "Linux must not fall back to unknown");
        }
        // Any value must at least be usable by the sizing math.
        assert!(usable_budget(ram, 0) <= ram);
    }

    #[test]
    fn slots_snapshot_reports_context_and_prompt_progress() {
        // Shape captured from the real engine while a prompt was processing.
        let busy = r#"[{"id":0,"n_ctx":4096,"speculative":false,"is_processing":true,"id_task":7,"n_prompt_tokens":120,"n_prompt_tokens_processed":45,"n_prompt_tokens_cache":0,"next_token":[{"has_next_token":true,"n_decoded":12}]},{"id":1,"n_ctx":4096,"speculative":false,"is_processing":false}]"#;
        let stats = parse_slots(busy).expect("parses");
        assert!(stats.running);
        assert!(stats.processing);
        assert_eq!(stats.ctx, 4096);
        assert_eq!(stats.used, 120);
        assert_eq!(stats.prefill_total, 120);
        assert_eq!(stats.prefill_done, 45);
    }

    #[test]
    fn slots_snapshot_handles_a_fresh_engine_and_garbage() {
        // Fresh engine: every slot is a slim object with no prompt yet.
        let idle = r#"[{"id":0,"n_ctx":4096,"speculative":false,"is_processing":false},{"id":1,"n_ctx":4096,"speculative":false,"is_processing":false}]"#;
        let stats = parse_slots(idle).expect("parses");
        assert!(stats.running);
        assert!(!stats.processing);
        assert_eq!(stats.ctx, 4096);
        assert_eq!(stats.used, 0);
        assert_eq!(stats.gen_tps, None);

        assert!(parse_slots("not json at all").is_none());
        assert!(parse_slots("{}").is_none());
    }

    #[test]
    fn completed_slot_still_reports_its_sequence_length() {
        // Captured right after a real reply: the slot keeps its token
        // count around, which is exactly the "context used" number.
        let done = r#"[{"id":0,"n_ctx":4096,"speculative":false,"is_processing":false,"n_prompt_tokens":55,"n_prompt_tokens_processed":0}]"#;
        let stats = parse_slots(done).expect("parses");
        assert!(!stats.processing);
        assert_eq!(stats.used, 55);
        assert_eq!(stats.ctx, 4096);
    }

    /// A minimal HTTP server that answers `/slots` then `/metrics` once
    /// each, like the engine does for the stats poller.
    #[test]
    fn fetch_stats_reads_slots_and_metrics_from_a_local_engine() {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut buf = [0u8; 4096];
                let read = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..read]).to_string();
                let body = if request.contains("/slots") {
                    r#"[{"id":0,"n_ctx":4096,"speculative":false,"is_processing":false,"n_prompt_tokens":12}]"#
                } else {
                    "llamacpp:predicted_tokens_seconds 41.5\nllamacpp:prompt_tokens_seconds 140.2\n"
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let stats = runtime
            .block_on(fetch_stats(port))
            .expect("stats from the fake engine");
        assert!(stats.running);
        assert_eq!(stats.ctx, 4096);
        assert_eq!(stats.used, 12);
        assert_eq!(stats.gen_tps, Some(41.5));
        assert_eq!(stats.prompt_tps, Some(140.2));
    }

    #[test]
    fn fetch_stats_reports_nothing_when_the_engine_is_gone() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime");
        // A port with nothing listening — the poller treats this as idle.
        let port = free_port().expect("a port should be available");
        assert!(runtime.block_on(fetch_stats(port)).is_none());
    }

    #[test]
    fn metrics_rates_feed_speed_and_the_busy_flag() {
        let body = "\
# HELP llamacpp:prompt_tokens_seconds Average prompt throughput in tokens/s
# TYPE llamacpp:prompt_tokens_seconds gauge
llamacpp:prompt_tokens_seconds 150.818
# TYPE llamacpp:predicted_tokens_seconds gauge
llamacpp:predicted_tokens_seconds 40.8936
# TYPE llamacpp:requests_processing gauge
llamacpp:requests_processing 1
# TYPE llamacpp:prompt_tokens_total counter
llamacpp:prompt_tokens_total 16
";
        let mut stats =
            parse_slots(r#"[{"id":0,"n_ctx":4096,"is_processing":false}]"#).expect("parses");
        apply_metrics(&mut stats, body);
        assert_eq!(stats.gen_tps, Some(40.8936));
        assert_eq!(stats.prompt_tps, Some(150.818));
        assert!(stats.processing, "engine-wide busy flag must land");
        // Counters must not leak into the rate fields.
        assert_ne!(stats.gen_tps, Some(16.0));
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
    fn chat_request_preserves_a_leading_system_prompt() {
        // Regression: skip_while(role != "user") dropped a leading
        // system message entirely — the voice agent's brevity/search
        // instructions never reached the model. The welcome-intro drop
        // must survive (see chat_request_streams_and_skips_the_welcome_intro).
        let messages = vec![
            message("system", "Keep replies short."),
            message("user", "Hello!"),
            message("assistant", "Hi again."),
        ];
        let body = chat_request("ministral", &messages);
        let history = body["messages"].as_array().expect("messages array");
        assert_eq!(history.len(), 3);
        assert_eq!(history[0]["role"], "system");
        assert_eq!(history[0]["content"], "Keep replies short.");
        assert_eq!(history[1]["role"], "user");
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
        assert!(!needs_engine_refresh(
            "llama_model_loader: failed to allocate memory"
        ));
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

        assert_eq!(
            deltas,
            vec![
                StreamDelta {
                    text: "Hello".to_string(),
                    reasoning: false
                },
                StreamDelta {
                    text: " there".to_string(),
                    reasoning: false
                },
            ]
        );
        assert!(parser.saw_done());
    }

    #[test]
    fn the_parser_splits_reasoning_from_the_answer() {
        // Verified shape against llama-server b13706 with LFM3-VL: the
        // model's thinking arrives as `delta.reasoning_content`, the
        // answer as `delta.content`, and the reasoning phase sends
        // `content: null` chunks.
        let mut parser = SseParser::new();
        let line = |json: &str| format!("data: {json}\n").into_bytes();

        let deltas = parser.push(&line(
            r#"{"choices":[{"delta":{"role":"assistant","content":null}}]}"#,
        ));
        assert!(
            deltas.is_empty(),
            "the role/announcement chunk yields nothing"
        );

        let deltas = parser.push(&line(
            r#"{"choices":[{"delta":{"reasoning_content":"We need to compute 17 * 23."}}]}"#,
        ));
        assert_eq!(
            deltas,
            vec![StreamDelta {
                text: "We need to compute 17 * 23.".to_string(),
                reasoning: true
            }]
        );

        let deltas = parser.push(&line(r#"{"choices":[{"delta":{"content":"391."}}]}"#));
        assert_eq!(
            deltas,
            vec![StreamDelta {
                text: "391.".to_string(),
                reasoning: false
            }]
        );

        // A chunk carrying both fields yields both, reasoning first.
        let deltas = parser.push(&line(
            r#"{"choices":[{"delta":{"reasoning_content":"done.","content":"Hi"}}]}"#,
        ));
        assert_eq!(
            deltas,
            vec![
                StreamDelta {
                    text: "done.".to_string(),
                    reasoning: true
                },
                StreamDelta {
                    text: "Hi".to_string(),
                    reasoning: false
                },
            ]
        );
    }

    #[test]
    fn sse_parser_ignores_non_data_lines_and_bad_json() {
        let mut parser = SseParser::new();
        let bytes = b": keep-alive\nevent: message\nid: 3\ndata: not-json\n\n";
        assert!(parser.push(bytes).is_empty());
        assert!(!parser.saw_done());
    }

    #[test]
    fn the_parser_reassembles_native_tool_call_fragments() {
        // The exact fragment shape llama-server b13706 streams for
        // LFM3-VL (probed 2027-01-01): id+name first, arguments in
        // pieces, finish_reason "tool_calls".
        let mut parser = SseParser::new();
        let fragments = [
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"search","arguments":"{"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"query\":"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"Berlin weather\"}"}}]}}]}"#,
            r#"data: {"choices":[{"finish_reason":"tool_calls","delta":{}}]}"#,
            "data: [DONE]",
        ];
        for fragment in fragments {
            let _ = parser.push(format!("{fragment}\n").as_bytes());
        }
        assert_eq!(
            parser.take_tool_calls(),
            vec![CompletedToolCall {
                id: "call_1".to_string(),
                name: "search".to_string(),
                arguments: "{\"query\":\"Berlin weather\"}".to_string(),
            }]
        );
        assert!(parser.take_tool_calls().is_empty(), "taken once");
    }

    #[test]
    fn sse_parser_keeps_the_engine_token_counts_from_the_final_chunk() {
        let mut parser = SseParser::new();
        assert_eq!(parser.take_token_counts(), None, "nothing seen yet");

        let deltas = parser.push(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n\
              data: {\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{}}],\"object\":\"chat.completion.chunk\",\"timings\":{\"prompt_n\":36,\"predicted_n\":4}}\n\n\
              data: [DONE]\n",
        );
        // Streaming behavior is unchanged: the deltas come out exactly as
        // before, the measurement rides along beside them.
        assert_eq!(
            deltas,
            vec![StreamDelta {
                text: "Hi".to_string(),
                reasoning: false
            }]
        );
        assert_eq!(
            parser.take_token_counts(),
            Some(TokenCounts {
                prompt_tokens: 36,
                generated_tokens: 4,
            })
        );
        assert_eq!(parser.take_token_counts(), None, "taken once");
        assert!(parser.saw_done());
    }

    /// A minimal engine stand-in: accepts one chat request and answers
    /// with a short SSE reply — two text deltas, then the final chunk
    /// carrying the engine's own `timings` measurement, then `[DONE]`.
    fn spawn_fake_engine() -> u16 {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
            "data: {\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{}}],\"object\":\"chat.completion.chunk\",\"timings\":{\"prompt_n\":36,\"predicted_n\":4}}\n\n",
            "data: [DONE]\n\n",
        );
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            // Read the whole request — headers, then the declared body —
            // before answering, so the socket closes cleanly underneath
            // the response instead of resetting it.
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let Ok(read) = stream.read(&mut buf) else {
                    return;
                };
                if read == 0 {
                    return;
                }
                request.extend_from_slice(&buf[..read]);
                let Some(header_end) = request.windows(4).position(|window| window == b"\r\n\r\n")
                else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&request[..header_end]);
                let content_length = headers
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if request.len() >= header_end + 4 + content_length {
                    break;
                }
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        });
        port
    }

    #[test]
    fn stream_chat_with_a_channel_reports_ttft_tokens_and_text() {
        let port = spawn_fake_engine();
        let seen: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let sink = seen.clone();
        let channel = tauri::ipc::Channel::new(move |message| -> tauri::Result<()> {
            if let tauri::ipc::InvokeResponseBody::Json(json) = &message {
                if let Ok(text) = serde_json::from_str::<String>(json) {
                    if let Ok(mut deltas) = sink.lock() {
                        deltas.push(text);
                    }
                }
            }
            Ok(())
        });

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let body = json!({ "model": "ministral", "stream": true, "messages": [] });
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let streamed = runtime
            .block_on(stream_chat(port, &body, &Some(channel), &cancel))
            .expect("stream should complete");

        assert_eq!(streamed.text, "Hello", "the reply text is unchanged");
        let ttft = streamed
            .ttft_ms
            .expect("the first token handed to the channel is timed");
        assert!(ttft < 60_000, "a local round trip: {ttft} ms");
        assert_eq!(
            streamed.tokens,
            Some(TokenCounts {
                prompt_tokens: 36,
                generated_tokens: 4,
            }),
            "the engine's own counts ride along"
        );
        let deltas = seen.lock().expect("channel sink");
        assert_eq!(
            *deltas,
            vec!["Hel".to_string(), "lo".to_string()],
            "deltas reach the channel in order"
        );
    }

    #[test]
    fn stream_chat_on_the_quiet_path_has_no_ttft_but_still_reads_tokens() {
        let port = spawn_fake_engine();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let body = json!({ "model": "ministral", "stream": true, "messages": [] });
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let streamed = runtime
            .block_on(stream_chat(port, &body, &None, &cancel))
            .expect("stream should complete");

        assert_eq!(streamed.text, "Hello");
        assert_eq!(
            streamed.ttft_ms, None,
            "without a channel there is no first token to time"
        );
        assert_eq!(
            streamed.tokens,
            Some(TokenCounts {
                prompt_tokens: 36,
                generated_tokens: 4,
            }),
            "engine counts are read either way"
        );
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
            assert!(
                !message.contains("llama"),
                "raw engine names leak: {message}"
            );
            assert!(
                !message.contains("GGUF"),
                "raw format names leak: {message}"
            );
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
            path: PathBuf::from(if cfg!(windows) {
                "C:\\Windows\\System32\\timeout.exe"
            } else {
                "/bin/sleep"
            }),
            bin_dir: PathBuf::from(if cfg!(windows) {
                "C:\\Windows\\System32"
            } else {
                "/bin"
            }),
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
            target_ctx: 4096,
            kv_override: None,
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
                &EngineConfig::default(),
            )
            .await
            .expect("engine should reach healthy state");

            let messages = vec![Message {
                role: "user".to_string(),
                content: "Say hello in exactly three words.".to_string(),
                ts: 0,
            }];
            let body = chat_request("ministral", &messages);
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let streamed = stream_chat(engine.port, &body, &None, &cancel)
                .await
                .expect("stream should complete");
            assert!(
                !streamed.text.trim().is_empty(),
                "the model should have said something"
            );
            assert!(
                streamed.ttft_ms.is_none(),
                "the quiet path has no channel, so no first token is timed"
            );
            println!("live reply: {:?}", streamed.text);
            println!("live token counts: {:?}", streamed.tokens);

            engine.stop().await;
        });
    }
}
