mod crypto;
mod download;
mod inference;
mod llama;
mod memory;
#[cfg(test)]
mod palette;
mod search;
mod store;
mod system;
mod telemetry;
mod voice;

use std::collections::VecDeque;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use download::{DownloadError, DownloadOutcome, DownloadProgress};
use search::SearchResponse;
use store::{Conversation, ConversationSummary, ModelPaths, Store, UserSettings};

pub struct AppState {
    store: Store,
    master: Mutex<Option<[u8; 32]>>,
    /// The running llama-server, if any. A tokio mutex so chats (which hold
    /// it across awaits) are serialized and the engine can't be swapped
    /// mid-reply.
    engine: tokio::sync::Mutex<Option<inference::Engine>>,
    /// Serializes engine downloads so the wizard and a chat can't race.
    ensure_lock: tokio::sync::Mutex<()>,
    /// True while a model download runs — one at a time.
    download_active: AtomicBool,
    /// Flipped by `cancel_download` to abort the running download.
    download_cancel: AtomicBool,
    /// Loopback port of the running engine (0 = none). Mirrored out of the
    /// engine mutex so the stats poller can read it while a reply holds
    /// that lock for its whole duration.
    engine_port: AtomicU16,
    /// Where live stats snapshots go — set once by `watch_stats`.
    stats_tx: Mutex<Option<tauri::ipc::Channel<inference::EngineStats>>>,
    /// Makes sure the stats poller task starts only once.
    stats_started: AtomicBool,
    /// Recent chat requests for the Advanced dashboard: real per-request
    /// timings, oldest dropped past `telemetry::HISTORY_CAP`.
    history: Mutex<VecDeque<telemetry::RequestRecord>>,
    /// Set by `stop_generation` to cut the in-flight chat stream short.
    generation_cancel: AtomicBool,
    /// Serializes read-modify-write on memories.jr so concurrent commands
    /// can't interleave a load with another command's save.
    memory_lock: Mutex<()>,
    /// The running Voice Agent, if any. One at a time: `start_voice_agent`
    /// reserves the slot, `stop_voice_agent` takes it and sends the
    /// runner's Stop command.
    voice_agent: Mutex<Option<voice::agent::AgentHandle>>,
}

impl AppState {
    fn unlocked_key(&self) -> Result<[u8; 32], String> {
        self.master
            .lock()
            .map_err(|_| "Jerry's internal state hiccuped. Please try again.".to_string())?
            .ok_or_else(|| "Jerry is locked. Please unlock first.".to_string())
    }

    fn set_key(&self, key: [u8; 32]) -> Result<(), String> {
        let mut guard = self
            .master
            .lock()
            .map_err(|_| "Jerry's internal state hiccuped. Please try again.".to_string())?;
        *guard = Some(key);
        Ok(())
    }

    fn lock_memory(&self) -> Result<std::sync::MutexGuard<'_, ()>, String> {
        self.memory_lock
            .lock()
            .map_err(|_| "Jerry's memory is busy. Please try again.".to_string())
    }

    fn llama_ready(&self) -> bool {
        llama::find_existing(&self.store.data_dir).is_some()
    }

    /// Add one request to the dashboard history — both chat paths record
    /// through here. A poisoned lock must never break a chat: telemetry is
    /// best-effort, so the record is simply dropped.
    fn record_request(&self, record: telemetry::RequestRecord) {
        if let Ok(mut history) = self.history.lock() {
            telemetry::push_record(&mut history, record);
        }
    }
}

#[derive(Serialize)]
pub struct StartupState {
    first_run: bool,
    setup_complete: bool,
    models: ModelPaths,
    llama_ready: bool,
}

#[derive(Serialize)]
pub struct AppSnapshot {
    setup_complete: bool,
    models: ModelPaths,
    conversations: Vec<ConversationSummary>,
    llama_ready: bool,
}

#[derive(Serialize)]
pub struct PickedModel {
    name: String,
    path: String,
    /// Plain-language warning when the file had to stay where it was.
    notice: Option<String>,
}

#[derive(Serialize)]
pub struct DebugInfo {
    data_dir: String,
    setup_complete: bool,
    models: ModelPaths,
    llama_path: Option<String>,
    llama_bin_dir: Option<String>,
    conversation_files: usize,
    unlocked: bool,
}

fn snapshot_for(state: &AppState, key: &[u8; 32], config: &store::Config) -> AppSnapshot {
    AppSnapshot {
        setup_complete: config.setup_complete,
        models: config.models.clone(),
        conversations: state.store.list_conversations(key),
        llama_ready: state.llama_ready(),
    }
}

#[tauri::command]
fn get_app_state(state: State<'_, AppState>) -> Result<StartupState, String> {
    let llama_ready = state.llama_ready();
    if !state.store.config_exists() {
        return Ok(StartupState {
            first_run: true,
            setup_complete: false,
            models: ModelPaths::default(),
            llama_ready,
        });
    }
    let config = state.store.read_config()?;
    Ok(StartupState {
        first_run: false,
        setup_complete: config.setup_complete,
        models: config.models,
        llama_ready,
    })
}

#[tauri::command]
async fn create_passcode(passcode: String, state: State<'_, AppState>) -> Result<(), String> {
    if state.store.config_exists() {
        return Err("A passcode is already set up on this computer.".to_string());
    }
    let trimmed = passcode.trim();
    if trimmed.len() < 4 {
        return Err("Please use at least 4 characters.".to_string());
    }
    let (master, _config) = state.store.create_config(trimmed)?;
    state.set_key(master)?;
    Ok(())
}

#[tauri::command]
async fn unlock_app(passcode: String, state: State<'_, AppState>) -> Result<AppSnapshot, String> {
    let (master, config) = state.store.verify_passcode(passcode.trim())?;
    let snapshot = snapshot_for(&state, &master, &config);
    state.set_key(master)?;
    Ok(snapshot)
}

#[tauri::command]
async fn pick_model_file(
    app: AppHandle,
    model: String,
    state: State<'_, AppState>,
) -> Result<Option<PickedModel>, String> {
    state.unlocked_key()?;
    if !store::is_catalog_key(&model) {
        return Err("That model isn't part of Jerry's catalog.".to_string());
    }

    // The native file dialog must not block the main thread, so run the
    // blocking picker on a worker thread and await it.
    let dialog_app = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        dialog_app
            .dialog()
            .file()
            .add_filter("Model file", &["gguf"])
            .blocking_pick_file()
    })
    .await
    .map_err(|error| format!("Jerry couldn't open the file chooser: {error}"))?;

    let Some(file) = picked else {
        return Ok(None);
    };

    let path = file
        .into_path()
        .map_err(|error| format!("Jerry couldn't read that file: {error}"))?;
    let original_name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string());

    // Take ownership: move the file into Jerry's storage so it can't be
    // deleted from Downloads by accident. A cross-drive copy can take a
    // while, so this runs off the runtime too.
    let data_dir = state.store.data_dir.clone();
    let key = model.clone();
    let adopted = tauri::async_runtime::spawn_blocking(move || {
        Store { data_dir }.adopt_model_file(&path, &key)
    })
    .await
    .map_err(|error| format!("Jerry couldn't take ownership of that file: {error}"))??;

    let path_string = adopted.path.to_string_lossy().to_string();
    let mut config = state.store.read_config()?;
    config.models.set(&model, path_string.clone());
    state.store.save_config(&config)?;

    Ok(Some(PickedModel {
        name: original_name.unwrap_or_else(|| path_string.clone()),
        path: path_string,
        notice: adopted.notice,
    }))
}

#[tauri::command]
async fn complete_setup(state: State<'_, AppState>) -> Result<AppSnapshot, String> {
    let key = state.unlocked_key()?;
    let mut config = state.store.read_config()?;
    if config.models.lfm3vl.is_none() {
        return Err("Please choose the LFM3-VL model file first.".to_string());
    }
    state.store.ensure_welcome(&key)?;
    config.setup_complete = true;
    state.store.save_config(&config)?;
    Ok(snapshot_for(&state, &key, &config))
}

#[tauri::command]
async fn new_conversation(state: State<'_, AppState>) -> Result<Conversation, String> {
    let key = state.unlocked_key()?;
    state.store.new_conversation(&key)
}

#[tauri::command]
async fn load_conversation(id: String, state: State<'_, AppState>) -> Result<Conversation, String> {
    let key = state.unlocked_key()?;
    state.store.load_conversation(&key, &id)
}

#[tauri::command]
async fn append_message(
    id: String,
    role: String,
    content: String,
    state: State<'_, AppState>,
) -> Result<Conversation, String> {
    let key = state.unlocked_key()?;
    state.store.append_message(&key, &id, &role, &content)
}

#[tauri::command]
async fn delete_conversation(id: String, state: State<'_, AppState>) -> Result<(), String> {
    state.unlocked_key()?;
    state.store.delete_conversation(&id)
}

#[tauri::command]
async fn ensure_engine(state: State<'_, AppState>) -> Result<String, String> {
    let data_dir = state.store.data_dir.clone();
    let _guard = state.ensure_lock.lock().await;
    let binary = llama::ensure_llama_server(&data_dir).await?;
    Ok(binary.path.to_string_lossy().to_string())
}

/// Reply to the conversation's latest user message by running the selected
/// model. Text deltas stream through `channel` while they arrive; the full
/// reply is persisted and the updated conversation returned.
///
/// Every attempt — streaming or quiet, success or failure — lands in the
/// dashboard's request history with the timings measured while it ran.
async fn chat_reply_inner(
    id: String,
    model: String,
    channel: &Option<tauri::ipc::Channel<String>>,
    state: &State<'_, AppState>,
) -> Result<Conversation, String> {
    timed_chat(state, run_chat_reply(id, model, channel, state))
        .await
        .map(|(conversation, _)| conversation)
}

/// Time one chat-family request and file it in the dashboard history —
/// both chat paths and regenerate share this.
async fn timed_chat<F>(
    state: &State<'_, AppState>,
    run: F,
) -> Result<(Conversation, inference::StreamedReply), String>
where
    F: Future<Output = Result<(Conversation, inference::StreamedReply), String>>,
{
    let timer = telemetry::RequestTimer::start();
    let outcome = run.await;
    let record = match &outcome {
        Ok((_, streamed)) => timer.finished_ok(
            streamed.ttft_ms,
            streamed.tokens,
            streamed.text.chars().count(),
        ),
        Err(error) => timer.finished_err(error),
    };
    state.record_request(record);
    outcome
}

/// The body both chat fronts share: `Channel` can't live inside `Option`
/// (it isn't `Deserialize`), so `chat_reply` and `chat_reply_quiet` are
/// thin wrappers over this one body. Returns the updated conversation
/// alongside the streamed reply, so the caller can record its measurements.
async fn run_chat_reply(
    id: String,
    model: String,
    channel: &Option<tauri::ipc::Channel<String>>,
    state: &State<'_, AppState>,
) -> Result<(Conversation, inference::StreamedReply), String> {
    let key = state.unlocked_key()?;
    let conversation = state.store.load_conversation(&key, &id)?;
    run_chat_reply_loaded(
        &key,
        id,
        model,
        channel,
        state,
        conversation,
        ReplyWrite::Append,
    )
    .await
}

/// Where a finished reply lands on disk.
enum ReplyWrite {
    /// Normal chat: the reply becomes a new message at the end.
    Append,
    /// Regenerate: the reply is written over message `index`. `keep` is
    /// the conversation exactly as it stands on disk right now, handed
    /// back untouched whenever nothing was produced — so a failed or
    /// stopped regeneration never loses the previous reply.
    Replace { index: usize, keep: Conversation },
}

impl ReplyWrite {
    /// The conversation to return when no reply was produced.
    fn untouched(&self, history: &Conversation) -> Conversation {
        match self {
            ReplyWrite::Append => history.clone(),
            ReplyWrite::Replace { keep, .. } => keep.clone(),
        }
    }

    /// Persist a produced reply, returning the updated conversation.
    fn persist(
        &self,
        store: &Store,
        key: &[u8; 32],
        id: &str,
        text: &str,
    ) -> Result<Conversation, String> {
        match self {
            ReplyWrite::Append => store.append_message(key, id, "assistant", text),
            ReplyWrite::Replace { index, .. } => store.replace_message(key, id, *index, text),
        }
    }
}

/// Run one reply over `history` — the messages the model actually sees —
/// and land it where `write` says. Nothing reaches the disk until there
/// is a reply to write, which is what makes Regenerate safe: a failure
/// or a stop leaves the previous reply exactly where it was.
async fn run_chat_reply_loaded(
    key: &[u8; 32],
    id: String,
    model: String,
    channel: &Option<tauri::ipc::Channel<String>>,
    state: &State<'_, AppState>,
    history: Conversation,
    write: ReplyWrite,
) -> Result<(Conversation, inference::StreamedReply), String> {
    // A Stop from an earlier reply must not cancel this one. The flag is
    // cleared exactly here — before the engine starts — so a Stop pressed
    // while this request is starting still lands (it is read again below
    // and by the stream itself).
    begin_generation(&state.generation_cancel);
    let port = engine_port_for(&model, state).await?;
    // A stop request that arrived while the engine was starting still
    // cancels before any token is requested.
    if state.generation_cancel.load(Ordering::Relaxed) {
        return Ok((
            write.untouched(&history),
            inference::StreamedReply {
                text: String::new(),
                ttft_ms: None,
                tokens: None,
                cancelled: true,
                tool_calls: Vec::new(),
            },
        ));
    }
    // Persistent memory: recall a few memories relevant to the latest user
    // message and slip them in as an ephemeral system message for THIS
    // request only — never persisted, gone with the response. Zero hits (or
    // a recall failure) leaves the request byte-identical to one without
    // memory; it can never break a reply.
    let mut request_messages = history.messages.clone();
    let query = history
        .messages
        .iter()
        .rev()
        .find(|message| message.role == "user")
        .map(|message| message.content.clone());
    if let Some(query) = query {
        match memory::MemoryStore::new(state.store.data_dir.clone()).recall_for_prompt(
            key,
            &query,
            memory::RECALL_DEFAULT_LIMIT,
        ) {
            Ok(Some(block)) => request_messages.insert(
                0,
                store::Message {
                    role: "system".to_string(),
                    content: block,
                    ts: 0,
                },
            ),
            Ok(None) => {}
            Err(error) => eprintln!("memory: recall failed (continuing without it): {error}"),
        }
    }
    let body = inference::chat_request(&model, &request_messages);
    let streamed = inference::stream_chat(port, &body, channel, &state.generation_cancel).await?;
    if streamed.cancelled {
        // Stopped. A normal send keeps whatever arrived — there is
        // nothing to fall back to. A regenerate falls back to the reply
        // it was replacing: a stopped regeneration means "never mind",
        // and a short fragment is never worth trading a finished answer
        // for. Either way nothing is lost.
        if matches!(write, ReplyWrite::Append) && !streamed.text.trim().is_empty() {
            let conversation = write.persist(&state.store, key, &id, &streamed.text)?;
            return Ok((conversation, streamed));
        }
        return Ok((write.untouched(&history), streamed));
    }
    if streamed.text.trim().is_empty() {
        return Err("The model didn't send a reply. Please try again.".to_string());
    }

    let conversation = write.persist(&state.store, key, &id, &streamed.text)?;
    Ok((conversation, streamed))
}

/// The loopback port of the running engine, starting it when the model
/// or the settings this launch uses changed. Shared by every chat path.
async fn engine_port_for(model: &str, state: &State<'_, AppState>) -> Result<u16, String> {
    let mut config = state.store.read_config()?;
    let model_path = config
        .models
        .get(model)
        .map(str::to_string)
        .ok_or_else(|| {
            "That model isn't set up yet — pick a model file from the model menu first.".to_string()
        })?;

    // The context target the engine sizes against: the saved slider value,
    // or — asked for the first time — the 15%-of-RAM default, persisted.
    let target_ctx = resolve_target_ctx(&state.store, &mut config)?;

    // Hold the engine lock for the whole reply: chats serialize, and a
    // model switch can't kill the server mid-stream.
    let mut engine_guard = state.engine.lock().await;
    // Restart when the settings this engine was launched with changed —
    // model, slider target, or cache choice. Day-to-day RAM fluctuation
    // deliberately does NOT restart it: the plan is recomputed from real
    // free RAM at every launch instead.
    let needs_restart = engine_guard
        .as_ref()
        .map(|engine| {
            engine.model_path != model_path
                || engine.target_ctx != target_ctx
                || engine.kv_override != config.kv_quant
        })
        .unwrap_or(true);
    if needs_restart {
        if let Some(mut old) = engine_guard.take() {
            old.stop().await;
        }
        state.engine_port.store(0, Ordering::Relaxed);
        let binary = {
            let _download = state.ensure_lock.lock().await;
            llama::ensure_llama_server(&state.store.data_dir).await?
        };
        // Size the engine from real free RAM: the model file and the OS
        // headroom come off the top, the Auto ladder picks the finest
        // cache quality the rest can carry, and the target backs off when
        // RAM can't hold it (the stats sidebar says so in plain words).
        // An unreadable header falls back to conservative sizing — a
        // shorter conversation view beats a start that can't fit in RAM.
        let arch = store::read_gguf_arch(std::path::Path::new(&model_path))
            .unwrap_or_else(|_| store::GgufArch::conservative());
        let model_bytes = std::fs::metadata(&model_path)
            .map(|meta| meta.len())
            .unwrap_or(0);
        let plan = inference::plan_context(
            target_ctx,
            inference::free_ram(),
            model_bytes,
            &arch,
            config.kv_quant.as_deref(),
        )?;
        let engine_cfg = inference::EngineConfig {
            ctx_size: plan.ctx_size,
            kv_quant: Some(plan.kv_quant),
            target_ctx,
            kv_override: config.kv_quant.clone(),
        };
        let engine =
            inference::start(&binary, &model_path, &state.store.data_dir, &engine_cfg).await?;
        state.engine_port.store(engine.port, Ordering::Relaxed);
        *engine_guard = Some(engine);
    }
    let port = engine_guard
        .as_ref()
        .map(|engine| engine.port)
        .ok_or_else(|| "The model engine isn't running. Please try again.".to_string())?;
    Ok(port)
}

/// Work out what a regeneration should do: the history the model runs
/// over (everything before the old reply) and where a produced reply
/// lands (written over the old one). Pure — it never touches disk, which
/// is the whole point: the old reply is only overwritten once a new one
/// exists, so a failure or a stop further down can't lose it.
fn plan_regeneration(
    conversation: &Conversation,
    index: usize,
) -> Result<(Conversation, ReplyWrite), String> {
    if index >= conversation.messages.len() {
        return Err("That reply doesn't exist in this conversation.".to_string());
    }
    if conversation.messages[index].role != "assistant" {
        return Err("That message isn't a reply.".to_string());
    }
    if index + 1 != conversation.messages.len() {
        return Err("Only the latest reply can be regenerated.".to_string());
    }
    let history = Conversation {
        id: conversation.id.clone(),
        title: conversation.title.clone(),
        messages: conversation.messages[..index].to_vec(),
        updated: conversation.updated,
    };
    let write = ReplyWrite::Replace {
        index,
        keep: conversation.clone(),
    };
    Ok((history, write))
}

/// Regenerate the latest reply: re-run the model on the same preceding
/// history and write the new reply over the old one — but only once a new
/// reply exists. The old answer stays on disk until then, so a failure or
/// a stop can never lose it. The new reply streams into the UI like a
/// normal one, and the result lands in the dashboard history.
async fn regenerate_message(
    id: String,
    index: u32,
    model: String,
    channel: &Option<tauri::ipc::Channel<String>>,
    state: &State<'_, AppState>,
) -> Result<(Conversation, inference::StreamedReply), String> {
    let key = state.unlocked_key()?;
    let conversation = state.store.load_conversation(&key, &id)?;
    let (history, write) = plan_regeneration(&conversation, index as usize)?;
    run_chat_reply_loaded(&key, id, model, channel, state, history, write).await
}

async fn regenerate_message_inner(
    id: String,
    index: u32,
    model: String,
    channel: &Option<tauri::ipc::Channel<String>>,
    state: &State<'_, AppState>,
) -> Result<Conversation, String> {
    timed_chat(state, regenerate_message(id, index, model, channel, state))
        .await
        .map(|(conversation, _)| conversation)
}

#[tauri::command]
async fn chat_reply(
    id: String,
    model: String,
    channel: tauri::ipc::Channel<String>,
    state: State<'_, AppState>,
) -> Result<Conversation, String> {
    chat_reply_inner(id, model, &Some(channel), &state).await
}

/// Same as `chat_reply` but without token streaming — used when the webview
/// can't construct a channel (still returns the finished reply).
#[tauri::command]
async fn chat_reply_quiet(
    id: String,
    model: String,
    state: State<'_, AppState>,
) -> Result<Conversation, String> {
    chat_reply_inner(id, model, &None, &state).await
}

/// Stop the in-flight chat generation: the next chunk boundary notices
/// the flag and the stream ends, keeping whatever partial text
/// arrived. The engine itself keeps running.
#[tauri::command]
fn stop_generation(state: State<'_, AppState>) -> Result<(), String> {
    state.generation_cancel.store(true, Ordering::Relaxed);
    Ok(())
}

/// Clear the stop flag as a new chat request begins. A Stop meant for an
/// earlier reply must never cancel the next one; the flag is re-armed by
/// `stop_generation` whenever the user actually presses Stop.
fn begin_generation(cancel: &AtomicBool) {
    cancel.store(false, Ordering::Relaxed);
}

/// Regenerate the latest reply: the target message (an assistant
/// message, by index) is dropped and the model re-runs on the same
/// preceding history. The new reply streams like a normal one.
#[tauri::command]
async fn regenerate_reply(
    id: String,
    index: u32,
    model: String,
    channel: tauri::ipc::Channel<String>,
    state: State<'_, AppState>,
) -> Result<Conversation, String> {
    regenerate_message_inner(id, index, model, &Some(channel), &state).await
}

#[tauri::command]
fn engine_ready(state: State<'_, AppState>) -> bool {
    state.llama_ready()
}

/// Push live engine stats to the stats sidebar. The channel is stored and
/// one poller task starts (on the first call only) — it reads `/slots` and
/// `/metrics` twice a second until the app closes, and reports the idle
/// state whenever no engine is running.
#[tauri::command]
fn watch_stats(
    app: AppHandle,
    channel: tauri::ipc::Channel<inference::EngineStats>,
    state: State<'_, AppState>,
) {
    if let Ok(mut slot) = state.stats_tx.lock() {
        *slot = Some(channel);
    }
    if state.stats_started.swap(true, Ordering::Relaxed) {
        return;
    }

    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let state = app.state::<AppState>();
            let port = state.engine_port.load(Ordering::Relaxed);
            let stats = if port == 0 {
                inference::EngineStats::idle()
            } else {
                inference::fetch_stats(port)
                    .await
                    .unwrap_or_else(inference::EngineStats::idle)
            };
            let locked = state.stats_tx.lock();
            if let Ok(guard) = locked {
                if let Some(tx) = guard.as_ref() {
                    let _ = tx.send(stats);
                }
            }
        }
    });
}

/// Settings shown in the Advanced panel.
#[derive(Serialize)]
pub struct AdvancedSettings {
    kv_quant: String,
    /// Always present after the first read — see `resolve_target_ctx`.
    target_ctx: Option<u32>,
    /// Output-token budget for the voice agent's page-condensing pass.
    condense_max_tokens: u32,
}

/// The context target the engine is sized against: the user's saved slider
/// value, or — the first time it's asked for — exactly 15% of the RAM
/// usable for the cache (model file and OS headroom subtracted), held to
/// the standing 20k–80k preferences. Persisted so the number stays put
/// while free RAM fluctuates day to day.
fn resolve_target_ctx(store: &Store, config: &mut store::Config) -> Result<u32, String> {
    if let Some(target) = config.target_ctx {
        return Ok(target);
    }
    let (model_bytes, arch) = model_footprint(config);
    let target = inference::first_run_target_ctx(inference::free_ram(), model_bytes, &arch);
    config.target_ctx = Some(target);
    store.save_config(config)?;
    Ok(target)
}

/// File size and attention facts of the model first-run sizing runs
/// against: the required LFM3 model when configured, else any configured
/// model, else conservative defaults (sizing errs small).
fn model_footprint(config: &store::Config) -> (u64, store::GgufArch) {
    let path = config
        .models
        .lfm3vl
        .clone()
        .or_else(|| config.models.ministral.clone())
        .or_else(|| config.models.gemma.clone())
        .or_else(|| config.models.lunaris.clone());
    let Some(path) = path else {
        return (0, store::GgufArch::conservative());
    };
    let bytes = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
    let arch = store::read_gguf_arch(std::path::Path::new(&path))
        .unwrap_or_else(|_| store::GgufArch::conservative());
    (bytes, arch)
}

/// Reset the Advanced panel to the standing recommendation: target
/// context = the first-run sizing (15% of usable RAM, held to the
/// standing 20k–80k preferences), KV quality = Auto and the condense
/// budget back to its default.
#[tauri::command]
fn reset_advanced(state: State<'_, AppState>) -> Result<AdvancedSettings, String> {
    state.unlocked_key()?;
    let mut config = state.store.read_config()?;
    let (model_bytes, arch) = model_footprint(&config);
    let target = inference::first_run_target_ctx(inference::free_ram(), model_bytes, &arch);
    config.kv_quant = None;
    config.target_ctx = Some(target);
    config.condense_max_tokens = store::CONDENSE_MAX_TOKENS_DEFAULT;
    state.store.save_config(&config)?;
    Ok(AdvancedSettings {
        kv_quant: "auto".to_string(),
        target_ctx: Some(target),
        condense_max_tokens: store::CONDENSE_MAX_TOKENS_DEFAULT,
    })
}

#[tauri::command]
fn get_advanced(state: State<'_, AppState>) -> Result<AdvancedSettings, String> {
    state.unlocked_key()?;
    let mut config = state.store.read_config()?;
    let target_ctx = resolve_target_ctx(&state.store, &mut config)?;
    let condense_max_tokens = config.condense_budget();
    Ok(AdvancedSettings {
        kv_quant: config.kv_quant.unwrap_or_else(|| "auto".to_string()),
        target_ctx: Some(target_ctx),
        condense_max_tokens,
    })
}

/// Persist the Advanced panel. Both values take effect the next time the
/// model engine starts — which happens on the next send. Returns the
/// stored settings so the panel can refresh from the source of truth.
#[tauri::command]
fn save_advanced(
    kv_quant: String,
    target_ctx: Option<u32>,
    condense_max_tokens: Option<u32>,
    state: State<'_, AppState>,
) -> Result<AdvancedSettings, String> {
    state.unlocked_key()?;
    if !store::valid_kv_quant(&kv_quant) {
        return Err("That memory setting isn't one Jerry knows — please pick another.".to_string());
    }
    if let Some(ctx) = target_ctx {
        if !(inference::MIN_CTX..=inference::MAX_CTX).contains(&ctx) {
            return Err(
                "That conversation length is outside the range Jerry supports.".to_string(),
            );
        }
    }
    if let Some(tokens) = condense_max_tokens {
        if !(store::CONDENSE_MAX_TOKENS_MIN..=store::CONDENSE_MAX_TOKENS_MAX).contains(&tokens) {
            return Err("That condense budget is outside the range Jerry supports.".to_string());
        }
    }
    let mut config = state.store.read_config()?;
    config.kv_quant = if kv_quant == "auto" {
        None
    } else {
        Some(kv_quant)
    };
    config.target_ctx = target_ctx;
    if let Some(tokens) = condense_max_tokens {
        config.condense_max_tokens = tokens;
    }
    state.store.save_config(&config)?;
    let condense_max_tokens = config.condense_budget();
    Ok(AdvancedSettings {
        kv_quant: config.kv_quant.unwrap_or_else(|| "auto".to_string()),
        target_ctx: config.target_ctx,
        condense_max_tokens,
    })
}

/* ---- memory ------------------------------------------------------------
 * Jerry's persistent memory: a single Keystone-v1-encrypted memories.jr at
 * the data-dir root. Entries are indexed (id / tags / active↔superseded);
 * embeddings are derived data and never persisted — see memory.rs's module
 * docs. Exact JSON shapes (snake_case, so the frontend can wire a mock):
 *
 *   MemoryEntry {
 *     "id": "uuid-v4",
 *     "text": "Prefers dark mode.",
 *     "tags": ["preferences"],
 *     "created_at_ms": 1797742361000,
 *     "updated_at_ms": 1797742361000,
 *     "status": "active" | "superseded",
 *     "superseded_by": "uuid-v4" | null     (absent when active)
 *   }
 *   MemoryList { "entries": [MemoryEntry], "active": 3, "superseded": 1 }
 *   MemoryHit  { "entry": MemoryEntry, "score": 4.0 }
 *
 * Every command gates on the app being unlocked and serializes against the
 * memory lock; every error is plain language.
 * ------------------------------------------------------------------------ */

#[tauri::command]
fn memory_list(state: State<'_, AppState>) -> Result<memory::MemoryList, String> {
    let key = state.unlocked_key()?;
    let _guard = state.lock_memory()?;
    memory::MemoryStore::new(state.store.data_dir.clone()).list(&key)
}

#[tauri::command]
fn memory_add(
    state: State<'_, AppState>,
    text: String,
    tags: Vec<String>,
    supersedes: Option<String>,
) -> Result<memory::MemoryEntry, String> {
    let key = state.unlocked_key()?;
    let _guard = state.lock_memory()?;
    memory::MemoryStore::new(state.store.data_dir.clone()).add(
        &key,
        &text,
        &tags,
        supersedes.as_deref(),
    )
}

#[tauri::command]
fn memory_update(
    state: State<'_, AppState>,
    id: String,
    text: String,
    tags: Vec<String>,
) -> Result<memory::MemoryEntry, String> {
    let key = state.unlocked_key()?;
    let _guard = state.lock_memory()?;
    memory::MemoryStore::new(state.store.data_dir.clone()).update(&key, &id, &text, &tags)
}

#[tauri::command]
fn memory_delete(state: State<'_, AppState>, id: String) -> Result<(), String> {
    let key = state.unlocked_key()?;
    let _guard = state.lock_memory()?;
    memory::MemoryStore::new(state.store.data_dir.clone()).delete(&key, &id)
}

/// Supersede `old_id` — add a replacement memory and mark the old one
/// superseded, atomically, in the same write.
#[tauri::command]
fn memory_supersede(
    state: State<'_, AppState>,
    old_id: String,
    new_text: String,
    new_tags: Vec<String>,
) -> Result<memory::MemoryEntry, String> {
    let key = state.unlocked_key()?;
    let _guard = state.lock_memory()?;
    memory::MemoryStore::new(state.store.data_dir.clone())
        .supersede(&key, &old_id, &new_text, &new_tags)
}

#[tauri::command]
fn memory_search(
    state: State<'_, AppState>,
    query: String,
    limit: Option<usize>,
) -> Result<Vec<memory::MemoryHit>, String> {
    let key = state.unlocked_key()?;
    let _guard = state.lock_memory()?;
    memory::MemoryStore::new(state.store.data_dir.clone()).search(&key, &query, limit.unwrap_or(3))
}

/// Hard-forget every superseded entry. Returns how many were forgotten.
#[tauri::command]
fn memory_purge_superseded(state: State<'_, AppState>) -> Result<u64, String> {
    let key = state.unlocked_key()?;
    let _guard = state.lock_memory()?;
    memory::MemoryStore::new(state.store.data_dir.clone()).purge_superseded(&key)
}

/// The preferences behind the settings screens (web search, performance
/// sidebar, ambient animation, voice). Readable only while unlocked.
#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> Result<UserSettings, String> {
    state.unlocked_key()?;
    Ok(state.store.read_config()?.user_settings())
}

/// Persist the settings screens' values. Anything out of range is
/// corrected rather than rejected, and the corrected values come back so
/// the frontend can adopt what was actually stored.
#[tauri::command]
fn save_settings(
    state: State<'_, AppState>,
    settings: UserSettings,
) -> Result<UserSettings, String> {
    state.unlocked_key()?;
    let mut config = state.store.read_config()?;
    let sanitized = settings.sanitized();
    sanitized.clone().apply_to(&mut config);
    state.store.save_config(&config)?;
    Ok(sanitized)
}

/// The Advanced dashboard's request history: the last 50 chat requests,
/// oldest first, every number measured while the request ran — nothing is
/// estimated.
///
/// Exact JSON shape (snake_case, so the frontend can wire a mock):
/// ```json
/// {
///   "records": [
///     {
///       "started_at_ms": 1797742361000,
///       "ttft_ms": 142,
///       "duration_ms": 1830,
///       "ok": true,
///       "error": null,
///       "reply_chars": 512,
///       "prompt_tokens": 36,
///       "generated_tokens": 3
///     }
///   ]
/// }
/// ```
/// `ttft_ms` is null when there was no streaming channel (quiet path) or
/// no token ever arrived; `prompt_tokens`/`generated_tokens` are null when
/// the engine's final chunk didn't carry them; `error` is null when `ok`
/// is true and holds the plain-language message otherwise.
#[tauri::command]
fn get_telemetry(state: State<'_, AppState>) -> Result<TelemetrySnapshot, String> {
    state.unlocked_key()?;
    let records = state
        .history
        .lock()
        .map(|history| history.iter().cloned().collect())
        // A poisoned lock yields an empty history rather than an error —
        // telemetry is best-effort and must not break the dashboard.
        .unwrap_or_default();
    Ok(TelemetrySnapshot { records })
}

/// What `get_telemetry` hands back — see that command's doc comment for
/// the exact JSON shape.
#[derive(Serialize)]
pub struct TelemetrySnapshot {
    records: Vec<telemetry::RequestRecord>,
}

/// Bytes still free on the drive that holds Jerry's model folder — shown in
/// the download popup before anything is downloaded.
#[tauri::command]
fn get_free_space(state: State<'_, AppState>) -> Result<u64, String> {
    state.unlocked_key()?;
    state.store.free_space()
}

/// Tell the running download to stop; it cleans up its partial file.
#[tauri::command]
fn cancel_download(state: State<'_, AppState>) {
    state.download_cancel.store(true, Ordering::Relaxed);
}

/// Human-readable byte counts for plain-language messages.
fn format_bytes(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1_000_000_000.0)
    } else if bytes >= 1_000_000 {
        format!("{} MB", (bytes as f64 / 1_000_000.0).round() as u64)
    } else if bytes >= 1_000 {
        format!("{} KB", (bytes as f64 / 1_000.0).round() as u64)
    } else {
        format!("{bytes} bytes")
    }
}

/// Download `url` into Jerry's model folder as `<model>.gguf`, streaming
/// progress through `channel` — and, for catalog models, pointing the config
/// at the finished file so it's ready to use the moment it lands.
#[tauri::command]
async fn download_model(
    model: String,
    url: String,
    channel: tauri::ipc::Channel<DownloadProgress>,
    state: State<'_, AppState>,
) -> Result<DownloadOutcome, String> {
    state.unlocked_key()?;
    if !store::is_download_key(&model) {
        return Err("That model isn't part of Jerry's catalog.".to_string());
    }
    if !is_safe_external_url(&url) {
        return Err("That link can't be opened.".to_string());
    }
    if state.download_active.swap(true, Ordering::SeqCst) {
        return Err(
            "Jerry is already downloading something — please wait for it to finish.".to_string(),
        );
    }
    let result = run_download(model, url, channel, &state).await;
    state.download_active.store(false, Ordering::SeqCst);
    result
}

async fn run_download(
    model: String,
    url: String,
    channel: tauri::ipc::Channel<DownloadProgress>,
    state: &State<'_, AppState>,
) -> Result<DownloadOutcome, String> {
    state.download_cancel.store(false, Ordering::SeqCst);
    let dest = state.store.model_file_path(&model)?;

    let response = reqwest::Client::new()
        .get(&url)
        .send()
        .await
        .map_err(|_| DownloadError::Network.user_message())?;

    // Refuse before a single byte is written if the drive can't hold it.
    if let Some(total) = response.content_length() {
        let free = state.store.free_space()?;
        if total > free {
            return Err(format!(
                "This download needs {}, but only {} is free. Free up some space and try again.",
                format_bytes(total),
                format_bytes(free)
            ));
        }
    }

    let cancel = &state.download_cancel;
    let mut last_sent: Option<std::time::Instant> = None;
    let outcome = download::save_response_to(
        response,
        &dest,
        cancel,
        download::FileCheck::Gguf,
        |received, total| {
            // Keep the webview responsive: at most one progress message per 120ms.
            let now = std::time::Instant::now();
            let due = last_sent
                .map(|sent| now.duration_since(sent) >= std::time::Duration::from_millis(120))
                .unwrap_or(true);
            if due {
                last_sent = Some(now);
                let _ = channel.send(DownloadProgress { received, total });
            }
        },
    )
    .await;

    match outcome {
        Ok(_) => {
            // Catalog models become selectable the moment the file lands.
            if model != "gemma_mtp" {
                let mut config = state.store.read_config()?;
                config
                    .models
                    .set(&model, dest.to_string_lossy().to_string());
                state.store.save_config(&config)?;
            }
            Ok(DownloadOutcome::Completed {
                path: dest.to_string_lossy().to_string(),
            })
        }
        Err(DownloadError::Canceled) => Ok(DownloadOutcome::Canceled),
        Err(error) => Err(error.user_message()),
    }
}

#[tauri::command]
fn debug_info(state: State<'_, AppState>) -> Result<DebugInfo, String> {
    let config = state.store.read_config().ok();
    let unlocked = state
        .master
        .lock()
        .map(|guard| guard.is_some())
        .unwrap_or(false);
    let engine = llama::find_existing(&state.store.data_dir);
    Ok(DebugInfo {
        data_dir: state.store.data_dir.to_string_lossy().to_string(),
        setup_complete: config
            .as_ref()
            .map(|config| config.setup_complete)
            .unwrap_or(false),
        models: config
            .as_ref()
            .map(|config| config.models.clone())
            .unwrap_or_default(),
        llama_path: engine
            .as_ref()
            .map(|binary| binary.path.to_string_lossy().to_string()),
        llama_bin_dir: engine
            .as_ref()
            .map(|binary| binary.bin_dir.to_string_lossy().to_string()),
        conversation_files: state.store.conversation_file_count(),
        unlocked,
    })
}

fn is_safe_external_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

#[tauri::command]
async fn open_external_link(app: AppHandle, url: String) -> Result<(), String> {
    if !is_safe_external_url(&url) {
        return Err("That link can't be opened.".to_string());
    }
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|_| "Jerry couldn't open that link in your browser.".to_string())
}

/// Response for the update check command.
#[derive(Serialize, Deserialize)]
pub struct UpdateInfo {
    pub update_available: bool,
    pub current_version: String,
    pub latest_version: String,
    pub notes_url: String,
    pub download_url: Option<String>,
    pub is_arch_package: bool,
}

/// Search the web using multiple engines (DuckDuckGo → Bing → Google fallback).
/// Returns structured results with citations for the conversation.
/// `max_results` is the caller's cap (camelCase `maxResults` from JS),
/// held to 1..=8; the 2s spacing between requests and the 15s timeouts
/// stay fixed — they are safety guards, not preferences.
#[tauri::command]
async fn search_web_cmd(
    query: String,
    max_results: Option<usize>,
) -> Result<SearchResponse, String> {
    let cap = search::clamp_max_results(max_results);
    search::search_web(&query, Some(cap))
        .await
        .map_err(|e| e.to_string())
}

/// Fetch a page and return its readable text, so a picked search result is
/// sent to the model as the real page content instead of a title/snippet.
/// Errors are plain language — the frontend shows them as-is.
#[tauri::command]
async fn fetch_page_text(url: String) -> Result<search::PageText, String> {
    search::fetch_page_text(&url).await
}

/// Check for updates by querying version.json (GitHub Pages) with fallback
/// to GitHub Releases API. Returns update info or current version if no update.
#[tauri::command]
async fn check_update() -> Result<UpdateInfo, String> {
    const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
    const PAGES_URL: &str = "https://Kcosmos7.github.io/jerry-ai-desktop/version.json";
    const API_URL: &str = "https://api.github.com/repos/Kcosmos7/jerry-ai-desktop/releases/latest";

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    check_update_from(&client, PAGES_URL, API_URL, CURRENT_VERSION).await
}

/// The URL-probing half of `check_update`, separated so tests can point
/// both sources at a local server.
///
/// Try GitHub Pages first (no rate limits), then fall back to the GitHub
/// Releases API. Both results must be returned as-is: an earlier version
/// of this code only ever returned the fallback, so a *successful* Pages
/// fetch fell through to "no update" and the banner never appeared while
/// Pages was up.
async fn check_update_from(
    client: &reqwest::Client,
    pages_url: &str,
    api_url: &str,
    current_version: &str,
) -> Result<UpdateInfo, String> {
    if let Ok(info) = try_fetch_version(client, pages_url, current_version, true).await {
        return Ok(info);
    }
    if let Ok(info) = try_fetch_version(client, api_url, current_version, false).await {
        return Ok(info);
    }

    // Both failed — return current version, no update
    Ok(UpdateInfo {
        update_available: false,
        current_version: current_version.to_string(),
        latest_version: current_version.to_string(),
        notes_url: format!(
            "https://github.com/Kcosmos7/jerry-ai-desktop/releases/tag/v{current_version}"
        ),
        download_url: None,
        is_arch_package: running_is_pacman_install(),
    })
}

async fn try_fetch_version(
    client: &reqwest::Client,
    url: &str,
    current_version: &str,
    is_pages: bool,
) -> Result<UpdateInfo, String> {
    let response = client
        .get(url)
        .header("User-Agent", format!("Jerry/{}", current_version))
        .send()
        .await
        .map_err(|e| format!("Request failed: {e}"))?;

    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }

    // Only the fields this command actually uses are decoded; the rest of
    // the published JSON is ignored (serde skips unknown fields).
    #[derive(Deserialize)]
    struct VersionJson {
        version: String,
        assets: Assets,
    }

    #[derive(Deserialize)]
    struct Assets {
        arch: Option<String>,
    }

    #[derive(Deserialize)]
    struct GitHubRelease {
        tag_name: String,
        assets: Vec<GitHubAsset>,
    }

    #[derive(Deserialize)]
    struct GitHubAsset {
        name: String,
        browser_download_url: String,
    }

    // Read response body once as text, then parse as needed
    let body = response
        .text()
        .await
        .map_err(|e| format!("Body read error: {e}"))?;

    let (latest_version, arch_url) = if is_pages {
        let vj: VersionJson =
            serde_json::from_str(&body).map_err(|e| format!("JSON parse error: {e}"))?;
        (vj.version, vj.assets.arch)
    } else {
        let rel: GitHubRelease =
            serde_json::from_str(&body).map_err(|e| format!("JSON parse error: {e}"))?;
        let latest = rel.tag_name.trim_start_matches('v').to_string();
        let arch_url = rel
            .assets
            .iter()
            .find(|a| a.name.ends_with(".pkg.tar.zst"))
            .map(|a| a.browser_download_url.clone());
        (latest, arch_url)
    };

    // Compare versions (simple semantic version comparison)
    let update_available = compare_versions(current_version, &latest_version) < 0;

    Ok(UpdateInfo {
        update_available,
        current_version: current_version.to_string(),
        latest_version: latest_version.clone(),
        notes_url: format!(
            "https://github.com/Kcosmos7/jerry-ai-desktop/releases/tag/v{latest_version}"
        ),
        download_url: arch_url,
        is_arch_package: running_is_pacman_install(),
    })
}

/// True when this copy of Jerry was installed by pacman (Arch/CachyOS),
/// i.e. when telling the user to run `pacman -Syu jerry-ai-desktop-bin`
/// is actually correct. `cfg!(target_os = "linux")` used to stand in for
/// this, which sent AppImage and .deb users to pacman. The exe must live
/// under /usr (an AppImage runs from a mount under /tmp) and pacman's
/// local database must contain our package (a .deb can be in /usr too,
/// but there is no pacman database on Debian/Ubuntu).
fn is_pacman_install(exe: &std::path::Path, pacman_local: &std::path::Path) -> bool {
    if !exe.starts_with("/usr") {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(pacman_local) else {
        return false;
    };
    entries.flatten().any(|e| {
        e.file_name()
            .to_string_lossy()
            .starts_with("jerry-ai-desktop-bin-")
    })
}

/// The running process's answer to [`is_pacman_install`].
fn running_is_pacman_install() -> bool {
    #[cfg(target_os = "linux")]
    {
        let exe = std::env::current_exe().unwrap_or_default();
        is_pacman_install(&exe, std::path::Path::new("/var/lib/pacman/local"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

fn compare_versions(current: &str, latest: &str) -> i8 {
    // Simple semver comparison: split by '.' and compare each component numerically
    let current_parts: Vec<u64> = current.split('.').map(|s| s.parse().unwrap_or(0)).collect();
    let latest_parts: Vec<u64> = latest.split('.').map(|s| s.parse().unwrap_or(0)).collect();

    let max_len = current_parts.len().max(latest_parts.len());
    for i in 0..max_len {
        let c = current_parts.get(i).copied().unwrap_or(0);
        let l = latest_parts.get(i).copied().unwrap_or(0);
        if c < l {
            return -1;
        } else if c > l {
            return 1;
        }
    }
    0
}

/* ============================================================
Voice Agent (Stage 16+) — the frontend's grip on the agent.
The runner itself lives in `voice::agent`; these commands are
the only surface it exposes.
============================================================ */

/// Start the voice agent for `model` (the model chip's selection).
/// Events stream over `channel` as `VoiceAgentEvent`s.
#[tauri::command]
async fn start_voice_agent(
    app: AppHandle,
    model: String,
    channel: tauri::ipc::Channel<voice::agent::VoiceAgentEvent>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let _key = state.unlocked_key()?;
    // One agent at a time. The slot is checked before the heavy start
    // (models, mic, synth) so a double-tap cannot orphan a runner; a
    // race between two simultaneous starts is prevented by the frontend
    // (the button disables while starting).
    {
        let slot = state
            .voice_agent
            .lock()
            .map_err(|_| "Jerry's internal state hiccuped. Please try again.".to_string())?;
        if slot.is_some() {
            return Err("The voice agent is already running.".to_string());
        }
    }
    let handle = voice::agent::start(app, model, channel, &state).await?;
    let mut slot = state
        .voice_agent
        .lock()
        .map_err(|_| "Jerry's internal state hiccuped. Please try again.".to_string())?;
    *slot = Some(handle);
    Ok(())
}

/// Stop the voice agent entirely (the frontend switching back to Chat).
/// Idempotent: stopping a stopped agent does nothing.
#[tauri::command]
fn stop_voice_agent(state: State<'_, AppState>) {
    if let Ok(mut slot) = state.voice_agent.lock() {
        if let Some(handle) = slot.take() {
            let _ = handle.cmd_tx.send(voice::agent::AgentCmd::Stop);
        }
    }
}

/// Escape pressed: interrupt Jerry — cut the speech, cancel the turn,
/// and listen again (or step back to standby when already listening).
#[tauri::command]
fn voice_agent_interrupt(state: State<'_, AppState>) -> Result<(), String> {
    let _key = state.unlocked_key()?;
    let slot = state
        .voice_agent
        .lock()
        .map_err(|_| "Jerry's internal state hiccuped. Please try again.".to_string())?;
    match slot.as_ref() {
        Some(handle) => handle
            .cmd_tx
            .send(voice::agent::AgentCmd::Interrupt)
            .map_err(|_| "The voice agent stopped running. Start it again.".to_string()),
        None => Err("The voice agent isn't running.".to_string()),
    }
}

/// The Talk button: enter Listening without a wake word. Works before
/// any wake model exists — the feature is usable out of the box.
#[tauri::command]
fn voice_agent_talk(state: State<'_, AppState>) -> Result<(), String> {
    let _key = state.unlocked_key()?;
    let slot = state
        .voice_agent
        .lock()
        .map_err(|_| "Jerry's internal state hiccuped. Please try again.".to_string())?;
    match slot.as_ref() {
        Some(handle) => handle
            .cmd_tx
            .send(voice::agent::AgentCmd::Talk)
            .map_err(|_| "The voice agent stopped running. Start it again.".to_string()),
        None => Err("The voice agent isn't running.".to_string()),
    }
}

/// Start over with a fresh voice conversation: delete the standing
/// voice session(s) and create an empty one. The frontend stops the
/// agent first, then restarts it against the new conversation.
#[tauri::command]
async fn reset_voice_conversation(state: State<'_, AppState>) -> Result<(), String> {
    let key = state.unlocked_key()?;
    voice::agent::reset_voice_conversations(&state.store, &key)?;
    Ok(())
}

/// Everything the voice stage needs to decide what to show.
#[tauri::command]
async fn get_voice_agent_status(
    state: State<'_, AppState>,
) -> Result<voice::agent::VoiceAgentStatus, String> {
    let _key = state.unlocked_key()?;
    let config = state.store.read_config()?;
    let running = state
        .voice_agent
        .lock()
        .map(|slot| slot.is_some())
        .unwrap_or(false);
    Ok(voice::agent::build_status(
        &state.store.data_dir,
        &config,
        running,
    ))
}

/// Download the speech-recognition assets (~35 MB) with progress. The
/// one voice asset set Jerry downloads for the user — the stage offers
/// it before the agent can start.
#[tauri::command]
async fn ensure_stt_assets(
    channel: tauri::ipc::Channel<DownloadProgress>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let _key = state.unlocked_key()?;
    voice::stt::ensure_stt_assets(&state.store.data_dir, Some(channel)).await
}

/// Tell a running STT download to stop.
#[tauri::command]
fn cancel_stt_download() {
    voice::stt::cancel_stt_download();
}

/// Persist the voice agent's tunables (inactivity timer, wake threshold).
/// Out-of-range values are corrected, never rejected — the same rule
/// every settings path follows.
#[tauri::command]
async fn set_voice_agent_config(
    inactivity_secs: Option<u64>,
    threshold: Option<f32>,
    state: State<'_, AppState>,
) -> Result<voice::agent::VoiceAgentStatus, String> {
    let _key = state.unlocked_key()?;
    let mut config = state.store.read_config()?;
    if let Some(secs) = inactivity_secs {
        config.voice_inactivity_secs = secs.clamp(3, 120);
    }
    if let Some(value) = threshold {
        config.voice_threshold = if value.is_nan() {
            0.5
        } else {
            value.clamp(0.1, 0.9)
        };
    }
    state.store.save_config(&config)?;
    let running = state
        .voice_agent
        .lock()
        .map(|slot| slot.is_some())
        .unwrap_or(false);
    Ok(voice::agent::build_status(
        &state.store.data_dir,
        &config,
        running,
    ))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let data_dir = app
                .path()
                .app_data_dir()
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            // Clean up after a previous run that was hard-killed (a
            // SIGKILL leaves kill_on_drop no chance — `cargo tauri dev`
            // rebuilds leak an engine every time, and they used to
            // accumulate until RAM was too tight to start any engine).
            // Its own thread: the reap must never delay the UI.
            {
                let data_dir = data_dir.clone();
                std::thread::spawn(move || {
                    inference::reap_stale_engine(&data_dir);
                });
            }
            let store = Store::new(data_dir).map_err(std::io::Error::other)?;
            app.manage(AppState {
                store,
                master: Mutex::new(None),
                engine: tokio::sync::Mutex::new(None),
                ensure_lock: tokio::sync::Mutex::new(()),
                download_active: AtomicBool::new(false),
                download_cancel: AtomicBool::new(false),
                engine_port: AtomicU16::new(0),
                stats_tx: Mutex::new(None),
                stats_started: AtomicBool::new(false),
                history: Mutex::new(VecDeque::new()),
                generation_cancel: AtomicBool::new(false),
                memory_lock: Mutex::new(()),
                voice_agent: Mutex::new(None),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_app_state,
            create_passcode,
            unlock_app,
            pick_model_file,
            complete_setup,
            new_conversation,
            load_conversation,
            append_message,
            delete_conversation,
            ensure_engine,
            chat_reply,
            chat_reply_quiet,
            stop_generation,
            regenerate_reply,
            engine_ready,
            watch_stats,
            get_advanced,
            save_advanced,
            reset_advanced,
            memory_list,
            memory_add,
            memory_update,
            memory_delete,
            memory_supersede,
            memory_search,
            memory_purge_superseded,
            get_settings,
            save_settings,
            get_telemetry,
            system::get_system_status,
            get_free_space,
            download_model,
            cancel_download,
            debug_info,
            open_external_link,
            check_update,
            search_web_cmd,
            fetch_page_text,
            voice::get_voice_assets_status,
            voice::synthesize_voice,
            voice::speak_voice,
            voice::stop_voice,
            voice::warm_voice,
            voice::download_voice_assets,
            voice::cancel_voice_download,
            start_voice_agent,
            stop_voice_agent,
            voice_agent_interrupt,
            voice_agent_talk,
            get_voice_agent_status,
            reset_voice_conversation,
            ensure_stt_assets,
            cancel_stt_download,
            set_voice_agent_config,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Jerry");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_external_url_accepts_http_and_https() {
        assert!(is_safe_external_url("https://example.com/download"));
        assert!(is_safe_external_url("http://example.com"));
    }

    #[test]
    fn safe_external_url_rejects_everything_else() {
        assert!(!is_safe_external_url(""));
        assert!(!is_safe_external_url("javascript:alert(1)"));
        assert!(!is_safe_external_url("file:///etc/passwd"));
    }

    #[test]
    fn byte_counts_read_in_plain_language() {
        assert_eq!(format_bytes(1_099_627_104), "1.1 GB");
        assert_eq!(format_bytes(253_707_328), "254 MB");
        assert_eq!(format_bytes(1_400), "1 KB");
        assert_eq!(format_bytes(42), "42 bytes");
    }

    /// The update banner may only say "update via `pacman -Syu`" when that
    /// is true: an AppImage runs from a mount under /tmp, and a .deb in
    /// /usr sits on a system with no pacman database at all.
    #[test]
    fn pacman_advice_only_for_a_real_pacman_install() {
        let base = std::env::temp_dir().join(format!("jerry-pacman-test-{}", std::process::id()));
        let local = base.join("local");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&local).unwrap();

        let packaged = std::path::Path::new("/usr/bin/jerry");
        let appimage = std::path::Path::new("/tmp/.mount_jerryXXXX/jerry");

        // Database exists but not for our package (a .deb on Arch, say)
        assert!(!is_pacman_install(packaged, &local));

        // Our package is installed, but the running copy is an AppImage
        std::fs::create_dir(local.join("jerry-ai-desktop-bin-0.1.0-1")).unwrap();
        assert!(!is_pacman_install(appimage, &local));

        // Both conditions hold: a genuine pacman install
        assert!(is_pacman_install(packaged, &local));

        // No pacman database on the machine at all
        assert!(!is_pacman_install(packaged, &base.join("nope")));

        // Some other package's entry, not ours
        let other = base.join("other");
        std::fs::create_dir_all(other.join("vim-9.1.0-1")).unwrap();
        assert!(!is_pacman_install(packaged, &other));

        let _ = std::fs::remove_dir_all(&base);
    }

    /// A one-shot HTTP/1.1 server for a single canned response, so the
    /// update check can be exercised without touching the network.
    fn serve_once(body: &'static str, content_type: &'static str) -> String {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    content_type,
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        format!("http://{addr}/version.json")
    }

    /// A URL on a port nothing listens on — the connection is refused
    /// immediately, standing in for "GitHub Pages is down".
    fn dead_url() -> String {
        // Bind and drop to get a port that is very likely closed.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        format!("http://{addr}/version.json")
    }

    fn client() -> reqwest::Client {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap()
    }

    /// Regression: a *successful* Pages response must be returned as-is.
    /// The old code only ever returned the API fallback, so the banner
    /// never appeared while Pages was up.
    #[tokio::test]
    async fn a_live_pages_response_is_returned_not_swallowed() {
        let pages = serve_once(
            r#"{"version":"9.9.9","date":"2026-12-27","notes_url":"x","assets":{"arch":"https://example.com/j.pkg.tar.zst"}}"#,
            "application/json",
        );
        let info = check_update_from(&client(), &pages, &dead_url(), "0.1.0")
            .await
            .unwrap();
        assert!(info.update_available);
        assert_eq!(info.latest_version, "9.9.9");
    }

    /// Pages down → the Releases API is still tried, and its answer wins.
    #[tokio::test]
    async fn pages_down_falls_back_to_the_releases_api() {
        let api = serve_once(
            r#"{"tag_name":"v5.0.0","html_url":"x","assets":[{"name":"Jerry_5.0.0_amd64.AppImage","browser_download_url":"https://example.com/j.AppImage"},{"name":"jerry-5.0.0-1-x86_64.pkg.tar.zst","browser_download_url":"https://example.com/j.pkg.tar.zst"}]}"#,
            "application/json",
        );
        let info = check_update_from(&client(), &dead_url(), &api, "0.1.0")
            .await
            .unwrap();
        assert!(info.update_available);
        assert_eq!(info.latest_version, "5.0.0");
        assert_eq!(
            info.download_url.as_deref(),
            Some("https://example.com/j.pkg.tar.zst")
        );
    }

    /// Both sources down → no update claimed, current version reported,
    /// never an error the UI would have to translate.
    #[tokio::test]
    async fn both_sources_down_reports_no_update_quietly() {
        let info = check_update_from(&client(), &dead_url(), &dead_url(), "0.1.0")
            .await
            .unwrap();
        assert!(!info.update_available);
        assert_eq!(info.current_version, "0.1.0");
        assert_eq!(info.latest_version, "0.1.0");
    }

    /// A Pages response that is *older* than the running build is not an
    /// update (e.g. testing a pre-release build against the live site).
    #[tokio::test]
    async fn an_older_published_version_is_not_an_update() {
        let pages = serve_once(
            r#"{"version":"0.0.1","date":"2020-01-01","notes_url":"x","assets":{}}"#,
            "application/json",
        );
        let info = check_update_from(&client(), &pages, &dead_url(), "0.1.0")
            .await
            .unwrap();
        assert!(!info.update_available);
        assert_eq!(info.latest_version, "0.0.1");
    }

    #[test]
    fn a_stop_from_one_reply_does_not_cancel_the_next() {
        let cancel = AtomicBool::new(false);
        // The user stops a reply: the flag goes up...
        cancel.store(true, Ordering::Relaxed);
        assert!(cancel.load(Ordering::Relaxed));
        // ...and the next request clears it before the engine starts.
        begin_generation(&cancel);
        assert!(!cancel.load(Ordering::Relaxed));
        // A Stop pressed while that request is starting still lands.
        cancel.store(true, Ordering::Relaxed);
        assert!(cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn a_reply_that_never_arrives_leaves_the_conversation_as_it_was() {
        let message = |role: &str, content: &str| store::Message {
            role: role.to_string(),
            content: content.to_string(),
            ts: 0,
        };
        // The conversation on disk: a question and its answer.
        let on_disk = Conversation {
            id: "c1".to_string(),
            title: "New chat".to_string(),
            messages: vec![
                message("user", "question"),
                message("assistant", "first answer"),
            ],
            updated: 7,
        };
        // What the model is shown: everything before the old answer.
        let history = Conversation {
            messages: on_disk.messages[..1].to_vec(),
            ..on_disk.clone()
        };

        // Regenerate: when nothing was produced, the caller is handed the
        // conversation exactly as it stands on disk — old reply intact.
        let write = ReplyWrite::Replace {
            index: 1,
            keep: on_disk.clone(),
        };
        let untouched = write.untouched(&history);
        assert_eq!(
            untouched.messages.len(),
            2,
            "a failed or stopped regenerate must keep the previous reply"
        );
        assert_eq!(untouched.messages[1].content, "first answer");

        // Normal chat: nothing written yet either, so the history *is*
        // the on-disk conversation and comes back unchanged.
        let append = ReplyWrite::Append;
        assert_eq!(append.untouched(&history).messages.len(), 1);
        assert_eq!(append.untouched(&history).updated, 7);
    }

    #[test]
    fn the_regenerate_plan_splits_history_from_the_reply_it_replaces() {
        let message = |role: &str, content: &str| store::Message {
            role: role.to_string(),
            content: content.to_string(),
            ts: 0,
        };
        let conversation = Conversation {
            id: "c1".to_string(),
            title: "Topic".to_string(),
            messages: vec![
                message("user", "first question"),
                message("assistant", "first answer"),
                message("user", "second question"),
                message("assistant", "second answer"),
            ],
            updated: 3,
        };

        // Only the last reply may be regenerated.
        let (history, write) = plan_regeneration(&conversation, 3).expect("plan");
        assert_eq!(
            history.messages.len(),
            3,
            "the model must not be shown the reply it is replacing"
        );
        assert_eq!(history.messages[2].content, "second question");

        // If nothing comes back, the caller gets the conversation with
        // the old reply still in it.
        let untouched = write.untouched(&history);
        assert_eq!(untouched.messages.len(), 4);
        assert_eq!(untouched.messages[3].content, "second answer");

        for (index, expected) in [
            (4, "That reply doesn't exist in this conversation."),
            (1, "Only the latest reply can be regenerated."),
            (0, "That message isn't a reply."),
        ] {
            let error = match plan_regeneration(&conversation, index) {
                Ok(_) => panic!("index {index} should have been rejected"),
                Err(error) => error,
            };
            assert_eq!(error, expected, "index {index}");
        }
    }
}
