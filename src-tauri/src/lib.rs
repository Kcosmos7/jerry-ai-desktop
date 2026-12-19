mod crypto;
mod download;
mod inference;
mod llama;
mod store;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use serde::Serialize;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use download::{DownloadError, DownloadOutcome, DownloadProgress};
use store::{Conversation, ConversationSummary, ModelPaths, Store};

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

    fn llama_ready(&self) -> bool {
        llama::find_existing(&self.store.data_dir).is_some()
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
/// `Channel` can't live inside `Option` (it isn't `Deserialize`), so the
/// streaming and non-streaming fronts are thin wrappers over one body.
async fn chat_reply_inner(
    id: String,
    model: String,
    channel: &Option<tauri::ipc::Channel<String>>,
    state: &State<'_, AppState>,
) -> Result<Conversation, String> {
    let key = state.unlocked_key()?;
    let config = state.store.read_config()?;
    let model_path = config
        .models
        .get(&model)
        .map(str::to_string)
        .ok_or_else(|| {
            "That model isn't set up yet — pick a model file from the model menu first.".to_string()
        })?;

    // Hold the engine lock for the whole reply: chats serialize, and a
    // model switch can't kill the server mid-stream.
    let mut engine_guard = state.engine.lock().await;
    let needs_restart = engine_guard
        .as_ref()
        .map(|engine| engine.model_path != model_path)
        .unwrap_or(true);
    if needs_restart {
        if let Some(mut old) = engine_guard.take() {
            old.stop().await;
        }
        let binary = {
            let _download = state.ensure_lock.lock().await;
            llama::ensure_llama_server(&state.store.data_dir).await?
        };
        let engine = inference::start(&binary, &model_path, &state.store.data_dir).await?;
        *engine_guard = Some(engine);
    }
    let port = engine_guard
        .as_ref()
        .map(|engine| engine.port)
        .ok_or_else(|| "The model engine isn't running. Please try again.".to_string())?;

    let conversation = state.store.load_conversation(&key, &id)?;
    let body = inference::chat_request(&model, &conversation.messages);
    let reply = inference::stream_chat(port, &body, channel).await?;
    if reply.trim().is_empty() {
        return Err("The model didn't send a reply. Please try again.".to_string());
    }

    state
        .store
        .append_message(&key, &id, "assistant", &reply)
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

#[tauri::command]
fn engine_ready(state: State<'_, AppState>) -> bool {
    state.llama_ready()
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
    let outcome = download::save_response_to(response, &dest, cancel, |received, total| {
        // Keep the webview responsive: at most one progress message per 120ms.
        let now = std::time::Instant::now();
        let due = last_sent
            .map(|sent| now.duration_since(sent) >= std::time::Duration::from_millis(120))
            .unwrap_or(true);
        if due {
            last_sent = Some(now);
            let _ = channel.send(DownloadProgress { received, total });
        }
    })
    .await;

    match outcome {
        Ok(_) => {
            // Catalog models become selectable the moment the file lands.
            if model != "gemma_mtp" {
                let mut config = state.store.read_config()?;
                config.models.set(&model, dest.to_string_lossy().to_string());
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
            let store = Store::new(data_dir).map_err(std::io::Error::other)?;
            app.manage(AppState {
                store,
                master: Mutex::new(None),
                engine: tokio::sync::Mutex::new(None),
                ensure_lock: tokio::sync::Mutex::new(()),
                download_active: AtomicBool::new(false),
                download_cancel: AtomicBool::new(false),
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
            engine_ready,
            get_free_space,
            download_model,
            cancel_download,
            debug_info,
            open_external_link,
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
}
