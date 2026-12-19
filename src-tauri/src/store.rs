//! Local persistence: config, encrypted conversations, and model paths.
//!
//! Layout inside the app data directory:
//!   config.json              install salt, model paths, encrypted canary
//!   conversations/<id>.jr    encrypted conversation payloads
//!   llama/                   llama-server download + extracted engine
//!   models/                  every adopted or downloaded .gguf

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use rand::RngCore;
use serde::{Deserialize, Serialize};

use crate::crypto::{self, CANARY_CONFIG, CANARY_CONVERSATION};

const CONFIG_FILE: &str = "config.json";
const CONVERSATIONS_DIR: &str = "conversations";
const MODELS_DIR: &str = "models";
const PARTIAL_SUFFIX: &str = ".part";

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct ModelPaths {
    #[serde(default)]
    pub lfm3vl: Option<String>,
    #[serde(default)]
    pub ministral: Option<String>,
    #[serde(default)]
    pub gemma: Option<String>,
    #[serde(default)]
    pub lunaris: Option<String>,
}

impl ModelPaths {
    /// Point `key` at `path`; false for keys outside the catalog.
    pub fn set(&mut self, key: &str, path: String) -> bool {
        let slot = match key {
            "lfm3vl" => &mut self.lfm3vl,
            "ministral" => &mut self.ministral,
            "gemma" => &mut self.gemma,
            "lunaris" => &mut self.lunaris,
            _ => return false,
        };
        *slot = Some(path);
        true
    }

    /// The configured file for `key`, if any.
    pub fn get(&self, key: &str) -> Option<&str> {
        match key {
            "lfm3vl" => self.lfm3vl.as_deref(),
            "ministral" => self.ministral.as_deref(),
            "gemma" => self.gemma.as_deref(),
            "lunaris" => self.lunaris.as_deref(),
            _ => None,
        }
    }
}

/// Keys that map to a configured model file.
pub fn is_catalog_key(key: &str) -> bool {
    matches!(key, "lfm3vl" | "ministral" | "gemma" | "lunaris")
}

/// Keys a download may target: the catalog plus Gemma's extra file.
pub fn is_download_key(key: &str) -> bool {
    is_catalog_key(key) || key == "gemma_mtp"
}

/// The outcome of taking a picked file into Jerry's storage.
#[derive(Debug)]
pub struct Adopted {
    /// Where the model now lives (the original path when it had to stay).
    pub path: PathBuf,
    /// Plain-language warning when the original couldn't be moved.
    pub notice: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Config {
    pub version: u32,
    pub salt: String,
    pub setup_complete: bool,
    pub models: ModelPaths,
    pub canary: String,
    /// KV-cache quantization chosen in Advanced settings (`None` = Auto,
    /// where the engine keeps its default). Added with `default` so configs
    /// written before the Advanced panel still parse.
    #[serde(default)]
    pub kv_quant: Option<String>,
    /// Target context (tokens) chosen in Advanced settings — the control
    /// persists here; the dynamic-context logic reads it to size the engine.
    #[serde(default)]
    pub target_ctx: Option<u32>,
}

/// Cache-quantization values the engine accepts, plus `"auto"` meaning
/// "don't pass the flags at all". Checked before anything is saved so a
/// stray value can never reach the engine's command line.
pub fn valid_kv_quant(value: &str) -> bool {
    value == "auto"
        || matches!(
            value,
            "f32"
                | "f16"
                | "bf16"
                | "f8_e4m3"
                | "q8_0"
                | "q4_0"
                | "q4_1"
                | "iq4_nl"
                | "q5_0"
                | "q5_1"
        )
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Message {
    pub role: String,
    pub content: String,
    pub ts: u64,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct ConversationPayload {
    pub title: String,
    pub messages: Vec<Message>,
    pub updated: u64,
}

#[derive(Serialize, Clone)]
pub struct ConversationSummary {
    pub id: String,
    pub title: String,
    pub updated: u64,
}

#[derive(Serialize, Clone)]
pub struct Conversation {
    pub id: String,
    pub title: String,
    pub messages: Vec<Message>,
    pub updated: u64,
}

#[derive(Serialize, Deserialize)]
struct ConversationFile {
    v: u32,
    id: String,
    updated: u64,
    ciphertext: String,
}

pub struct Store {
    pub data_dir: PathBuf,
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn random_hex(byte_count: usize) -> String {
    let mut bytes = vec![0u8; byte_count];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

#[cfg(unix)]
fn restrict(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn restrict(_path: &Path, _mode: u32) {}

fn write_private(path: &Path, contents: &[u8]) -> Result<(), String> {
    fs::write(path, contents).map_err(|error| format!("Couldn't save to disk: {error}"))?;
    restrict(path, 0o600);
    Ok(())
}

impl Store {
    pub fn new(data_dir: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&data_dir)
            .map_err(|error| format!("Couldn't create Jerry's data folder: {error}"))?;
        let store = Self { data_dir };
        fs::create_dir_all(store.conversations_dir())
            .map_err(|error| format!("Couldn't create the conversations folder: {error}"))?;
        restrict(&store.data_dir, 0o700);
        restrict(&store.conversations_dir(), 0o700);
        // A crash or a kill mid-download leaves `.part` files behind; the
        // next start clears them so nothing half-written lingers.
        store.sweep_partial_downloads();
        Ok(store)
    }

    fn config_path(&self) -> PathBuf {
        self.data_dir.join(CONFIG_FILE)
    }

    fn conversations_dir(&self) -> PathBuf {
        self.data_dir.join(CONVERSATIONS_DIR)
    }

    pub fn config_exists(&self) -> bool {
        self.config_path().exists()
    }

    pub fn read_config(&self) -> Result<Config, String> {
        let raw = fs::read_to_string(self.config_path())
            .map_err(|_| "Jerry isn't set up on this computer yet.".to_string())?;
        serde_json::from_str(&raw)
            .map_err(|_| "Jerry's settings file is damaged and can't be read.".to_string())
    }

    pub fn save_config(&self, config: &Config) -> Result<(), String> {
        let raw = serde_json::to_vec_pretty(config)
            .map_err(|error| format!("Couldn't prepare the settings file: {error}"))?;
        write_private(&self.config_path(), &raw)
    }

    pub fn create_config(&self, passcode: &str) -> Result<([u8; 32], Config), String> {
        let salt_bytes: [u8; 16] = {
            let mut salt = [0u8; 16];
            rand::thread_rng().fill_bytes(&mut salt);
            salt
        };
        let master = crypto::derive_master_key(passcode, &salt_bytes);
        let canary = hex::encode(crypto::weave_encrypt(
            &master,
            b"config",
            CANARY_CONFIG,
        ));
        let config = Config {
            version: 1,
            salt: hex::encode(salt_bytes),
            setup_complete: false,
            models: ModelPaths::default(),
            canary,
            kv_quant: None,
            target_ctx: None,
        };
        self.save_config(&config)?;
        Ok((master, config))
    }

    pub fn verify_passcode(&self, passcode: &str) -> Result<([u8; 32], Config), String> {
        let config = self.read_config()?;
        let salt = hex::decode(&config.salt)
            .map_err(|_| "Jerry's settings file is damaged and can't be read.".to_string())?;
        let master = crypto::derive_master_key(passcode, &salt);
        let canary = hex::decode(&config.canary)
            .map_err(|_| "Jerry's settings file is damaged and can't be read.".to_string())?;
        let decoded = crypto::weave_decrypt(&master, b"config", &canary);
        if decoded == CANARY_CONFIG {
            Ok((master, config))
        } else {
            Err("That passcode doesn't look right. Please try again.".to_string())
        }
    }

    pub fn new_conversation(&self, master: &[u8; 32]) -> Result<Conversation, String> {
        let id = format!("{}-{}", now_ms(), random_hex(4));
        let conversation = Conversation {
            id,
            title: "New chat".to_string(),
            messages: Vec::new(),
            updated: now_ms(),
        };
        self.save_conversation(master, &conversation)?;
        Ok(conversation)
    }

    pub fn save_conversation(
        &self,
        master: &[u8; 32],
        conversation: &Conversation,
    ) -> Result<(), String> {
        let payload = ConversationPayload {
            title: conversation.title.clone(),
            messages: conversation.messages.clone(),
            updated: conversation.updated,
        };
        let payload_bytes = serde_json::to_vec(&payload)
            .map_err(|error| format!("Couldn't prepare the conversation: {error}"))?;

        let mut plaintext = Vec::with_capacity(CANARY_CONVERSATION.len() + payload_bytes.len());
        plaintext.extend_from_slice(CANARY_CONVERSATION);
        plaintext.extend_from_slice(&payload_bytes);

        let ciphertext = crypto::weave_encrypt(master, conversation.id.as_bytes(), &plaintext);
        let wrapper = ConversationFile {
            v: 1,
            id: conversation.id.clone(),
            updated: conversation.updated,
            ciphertext: hex::encode(ciphertext),
        };
        let raw = serde_json::to_vec(&wrapper)
            .map_err(|error| format!("Couldn't prepare the conversation file: {error}"))?;
        write_private(&self.conversation_path(&conversation.id), &raw)
    }

    fn conversation_path(&self, id: &str) -> PathBuf {
        self.conversations_dir().join(format!("{id}.jr"))
    }

    pub fn load_conversation(
        &self,
        master: &[u8; 32],
        id: &str,
    ) -> Result<Conversation, String> {
        let raw = fs::read_to_string(self.conversation_path(id))
            .map_err(|_| "That conversation couldn't be found.".to_string())?;
        let wrapper: ConversationFile = serde_json::from_str(&raw)
            .map_err(|_| "That conversation file is damaged.".to_string())?;
        let ciphertext = hex::decode(&wrapper.ciphertext)
            .map_err(|_| "That conversation file is damaged.".to_string())?;
        let plaintext = crypto::weave_decrypt(master, id.as_bytes(), &ciphertext);

        if plaintext.len() < CANARY_CONVERSATION.len()
            || &plaintext[..CANARY_CONVERSATION.len()] != CANARY_CONVERSATION
        {
            return Err(
                "That conversation can't be unlocked with this passcode.".to_string(),
            );
        }

        let payload: ConversationPayload = serde_json::from_slice(&plaintext[CANARY_CONVERSATION.len()..])
            .map_err(|_| "That conversation file is damaged.".to_string())?;

        Ok(Conversation {
            id: id.to_string(),
            title: payload.title,
            messages: payload.messages,
            updated: payload.updated,
        })
    }

    pub fn list_conversations(&self, master: &[u8; 32]) -> Vec<ConversationSummary> {
        let mut summaries = Vec::new();
        let Ok(entries) = fs::read_dir(self.conversations_dir()) else {
            return summaries;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("jr") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(|stem| stem.to_string())
            else {
                continue;
            };
            if let Ok(conversation) = self.load_conversation(master, &id) {
                summaries.push(ConversationSummary {
                    id: conversation.id,
                    title: conversation.title,
                    updated: conversation.updated,
                });
            }
        }
        summaries.sort_by(|a, b| b.updated.cmp(&a.updated));
        summaries
    }

    pub fn append_message(
        &self,
        master: &[u8; 32],
        id: &str,
        role: &str,
        content: &str,
    ) -> Result<Conversation, String> {
        let mut conversation = self.load_conversation(master, id)?;
        if conversation.title == "New chat" && role == "user" {
            let trimmed = content.trim();
            let mut title: String = trimmed.chars().take(42).collect();
            if trimmed.chars().count() > 42 {
                title.push('…');
            }
            if !title.is_empty() {
                conversation.title = title;
            }
        }
        conversation.messages.push(Message {
            role: role.to_string(),
            content: content.to_string(),
            ts: now_ms(),
        });
        conversation.updated = now_ms();
        self.save_conversation(master, &conversation)?;
        Ok(conversation)
    }

    /// Conversation ids become file names, so only path-safe characters are allowed.
    fn valid_conversation_id(id: &str) -> bool {
        !id.is_empty()
            && id.len() <= 64
            && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    }

    pub fn delete_conversation(&self, id: &str) -> Result<(), String> {
        if !Self::valid_conversation_id(id) {
            return Err("That conversation couldn't be found.".to_string());
        }
        fs::remove_file(self.conversation_path(id))
            .map_err(|_| "That conversation couldn't be found.".to_string())
    }

    pub fn ensure_welcome(&self, master: &[u8; 32]) -> Result<(), String> {
        if !self.list_conversations(master).is_empty() {
            return Ok(());
        }
        let mut conversation = self.new_conversation(master)?;
        conversation.title = "Welcome to Jerry".to_string();
        conversation.messages.push(Message {
            role: "assistant".to_string(),
            content: "Hi, I'm Jerry. This conversation lives only on your computer, encrypted with your passcode. Once a model is connected, I'll be able to reply here.".to_string(),
            ts: now_ms(),
        });
        self.save_conversation(master, &conversation)?;
        Ok(())
    }

    pub fn conversation_file_count(&self) -> usize {
        fs::read_dir(self.conversations_dir())
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| entry.path().extension().and_then(|e| e.to_str()) == Some("jr"))
                    .count()
            })
            .unwrap_or(0)
    }

    /// Jerry's own folder for model files, created on demand.
    pub fn models_dir(&self) -> Result<PathBuf, String> {
        let dir = self.data_dir.join(MODELS_DIR);
        fs::create_dir_all(&dir)
            .map_err(|error| format!("Jerry couldn't prepare its model folder. ({error})"))?;
        Ok(dir)
    }

    /// Where a download or adoption puts the file for `key`.
    pub fn model_file_path(&self, key: &str) -> Result<PathBuf, String> {
        if !is_download_key(key) {
            return Err("That model isn't part of Jerry's catalog.".to_string());
        }
        Ok(self.models_dir()?.join(format!("{key}.gguf")))
    }

    /// Bytes this user can still write on the drive holding the model folder.
    pub fn free_space(&self) -> Result<u64, String> {
        let dir = self.models_dir()?;
        fs4::available_space(&dir)
            .map_err(|error| format!("Jerry couldn't check your free storage. ({error})"))
    }

    /// Best-effort cleanup of `.part` files a crash or kill left behind.
    pub fn sweep_partial_downloads(&self) {
        let Ok(dir) = self.models_dir() else { return };
        let Ok(entries) = fs::read_dir(&dir) else { return };
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().ends_with(PARTIAL_SUFFIX) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// Move `src` into Jerry's model folder as `<key>.gguf`, so an important
    /// file can't be deleted from Downloads by accident. The GGUF header is
    /// checked before anything is touched; a rename that isn't possible
    /// (different drive, permissions) falls back to copy-then-delete, and only
    /// if that fails too does the original path get kept — with a notice.
    pub fn adopt_model_file(&self, src: &Path, key: &str) -> Result<Adopted, String> {
        validate_gguf_path(src)?;
        let dest = self.model_file_path(key)?;
        let models = self.models_dir()?;
        let models_canon = fs::canonicalize(&models).unwrap_or_else(|_| models.clone());
        let src_canon = fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());

        // Already inside Jerry's storage: leave it exactly where it is.
        if src_canon.starts_with(&models_canon) {
            return Ok(Adopted {
                path: src.to_path_buf(),
                notice: None,
            });
        }

        // Same drive: a rename is instant and atomic.
        if fs::rename(src, &dest).is_ok() {
            return Ok(Adopted {
                path: dest,
                notice: None,
            });
        }

        // Different drive (or odd permissions): copy across, then remove the
        // original — the copy only becomes the real file once it's complete.
        let temp = models.join(format!(".{key}{PARTIAL_SUFFIX}"));
        if fs::copy(src, &temp).is_ok() && fs::rename(&temp, &dest).is_ok() {
            return Ok(match fs::remove_file(src) {
                Ok(()) => Adopted {
                    path: dest,
                    notice: None,
                },
                Err(_) => Adopted {
                    path: dest,
                    notice: Some(
                        "Jerry saved the file in its own storage, but couldn't remove the \
                         original — you can delete it yourself."
                            .to_string(),
                    ),
                },
            });
        }
        let _ = fs::remove_file(&temp);

        // Last resort: keep using the file where it is.
        Ok(Adopted {
            path: src.to_path_buf(),
            notice: Some(
                "Jerry couldn't move that file into its own storage, so it will keep using \
                 it where it is — please don't delete it."
                    .to_string(),
            ),
        })
    }
}

/// Check that a path points to a readable GGUF model file.
pub fn validate_gguf_path(path: &Path) -> Result<(), String> {
    let metadata = fs::metadata(path).map_err(|_| "That file couldn't be opened.".to_string())?;
    if !metadata.is_file() {
        return Err("That isn't a model file.".to_string());
    }
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if extension != "gguf" {
        return Err("Please choose a .gguf model file.".to_string());
    }
    let mut file = fs::File::open(path).map_err(|_| "That file couldn't be opened.".to_string())?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)
        .map_err(|_| "That file doesn't look like a model file.".to_string())?;
    if &magic != b"GGUF" {
        return Err("That file doesn't look like a model file (missing GGUF header).".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(tag: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("jerry-test-{tag}-{}", now_ms()));
        let _ = fs::remove_dir_all(&dir);
        Store::new(dir).expect("store")
    }

    #[test]
    fn passcode_round_trip_and_wrong_passcode() {
        let store = temp_store("pass");
        let (master, _config) = store.create_config("hunter2!").expect("config");
        let (verified, _config) = store.verify_passcode("hunter2!").expect("verify");
        assert_eq!(master, verified);
        assert!(store.verify_passcode("wrong passcode").is_err());
        let _ = fs::remove_dir_all(&store.data_dir);
    }

    #[test]
    fn config_reads_pre_lfm3_files_and_round_trips_all_four_models() {
        // A config written before LFM3-VL existed must still deserialize.
        let legacy = r#"{"version":1,"salt":"abc","setup_complete":false,"models":{"ministral":"/m/min.gguf","gemma":"/m/g.gguf","lunaris":"/m/l.gguf"},"canary":"c"}"#;
        let parsed: Config = serde_json::from_str(legacy).expect("legacy config parses");
        assert!(parsed.models.lfm3vl.is_none());
        assert_eq!(parsed.models.ministral.as_deref(), Some("/m/min.gguf"));

        // And all four paths survive a save/load round trip.
        let store = temp_store("models");
        let (_master, mut config) = store.create_config("1234").expect("config");
        config.models.lfm3vl = Some("/m/lfm3.gguf".to_string());
        config.models.ministral = Some("/m/min.gguf".to_string());
        config.models.gemma = Some("/m/g.gguf".to_string());
        config.models.lunaris = Some("/m/l.gguf".to_string());
        store.save_config(&config).expect("save");
        let reloaded = store.read_config().expect("read back");
        assert_eq!(reloaded.models.lfm3vl.as_deref(), Some("/m/lfm3.gguf"));
        assert_eq!(reloaded.models.ministral.as_deref(), Some("/m/min.gguf"));
        assert_eq!(reloaded.models.gemma.as_deref(), Some("/m/g.gguf"));
        assert_eq!(reloaded.models.lunaris.as_deref(), Some("/m/l.gguf"));
        let _ = fs::remove_dir_all(&store.data_dir);
    }

    #[test]
    fn advanced_settings_default_when_missing_and_values_are_validated() {
        // A config written before the Advanced panel existed still parses,
        // with both settings falling back to "not chosen".
        let legacy = r#"{"version":1,"salt":"abc","setup_complete":false,"models":{},"canary":"c"}"#;
        let parsed: Config = serde_json::from_str(legacy).expect("legacy config parses");
        assert!(parsed.kv_quant.is_none());
        assert!(parsed.target_ctx.is_none());

        // And a config carrying them survives the save/load round trip.
        let store = temp_store("advanced");
        let (_master, mut config) = store.create_config("1234").expect("config");
        config.kv_quant = Some("q8_0".to_string());
        config.target_ctx = Some(8192);
        store.save_config(&config).expect("save");
        let reloaded = store.read_config().expect("read back");
        assert_eq!(reloaded.kv_quant.as_deref(), Some("q8_0"));
        assert_eq!(reloaded.target_ctx, Some(8192));

        // Only known values may reach the engine's command line.
        assert!(valid_kv_quant("auto"));
        assert!(valid_kv_quant("f16"));
        assert!(valid_kv_quant("q8_0"));
        assert!(valid_kv_quant("q4_0"));
        assert!(valid_kv_quant("iq4_nl"));
        assert!(!valid_kv_quant("banana"));
        assert!(!valid_kv_quant("--cache-type-k f32"));
        let _ = fs::remove_dir_all(&store.data_dir);
    }

    #[test]
    fn model_paths_set_and_get_follow_the_catalog() {
        let mut paths = ModelPaths::default();
        assert!(paths.set("lfm3vl", "/m/a.gguf".to_string()));
        assert_eq!(paths.get("lfm3vl"), Some("/m/a.gguf"));
        assert!(!paths.set("gemma_mtp", "/m/x.gguf".to_string()));
        assert!(paths.get("gemma_mtp").is_none());
        assert!(is_catalog_key("lunaris"));
        assert!(!is_catalog_key("../../etc/passwd"));
        assert!(is_download_key("gemma_mtp"));
        assert!(!is_download_key("../../../tmp/evil"));
    }

    /// A believable little model file (GGUF magic + padding).
    fn fake_gguf(path: &Path) {
        let mut bytes = b"GGUF\x03\x00\x00\x00".to_vec();
        bytes.extend_from_slice(&[7u8; 64]);
        fs::write(path, bytes).expect("write gguf");
    }

    /// A scratch folder outside Jerry's data dir, standing in for Downloads.
    fn outside_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jerry-adopt-{tag}-{}", now_ms()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("source dir");
        dir
    }

    #[test]
    fn adopt_moves_a_picked_file_into_the_model_folder() {
        let store = temp_store("adopt");
        let src_dir = outside_dir("move");
        let src = src_dir.join("LFM3-VL-2B-Q4_K_M.gguf");
        fake_gguf(&src);

        let adopted = store.adopt_model_file(&src, "lfm3vl").expect("adopt");
        assert!(adopted.notice.is_none());
        assert_eq!(adopted.path, store.data_dir.join("models").join("lfm3vl.gguf"));
        assert!(adopted.path.exists());
        assert!(!src.exists(), "the original must be gone from its old home");

        let _ = fs::remove_dir_all(&store.data_dir);
        let _ = fs::remove_dir_all(&src_dir);
    }

    #[test]
    fn adopt_rejects_a_non_model_file_before_touching_it() {
        let store = temp_store("adopt-bad");
        let src_dir = outside_dir("bad");
        let src = src_dir.join("notes.txt");
        fs::write(&src, b"definitely not a model").expect("write");

        let error = store.adopt_model_file(&src, "gemma").expect_err("must reject");
        assert!(error.contains("model"), "plain-language error, got: {error}");
        assert!(src.exists(), "nothing may be touched before validation");
        assert!(!store.data_dir.join("models").join("gemma.gguf").exists());

        let _ = fs::remove_dir_all(&store.data_dir);
        let _ = fs::remove_dir_all(&src_dir);
    }

    #[test]
    fn adopt_leaves_a_file_that_already_lives_in_storage_alone() {
        let store = temp_store("adopt-same");
        let dir = store.models_dir().expect("models dir");
        let stored = dir.join("gemma.gguf");
        fake_gguf(&stored);

        let adopted = store.adopt_model_file(&stored, "gemma").expect("adopt");
        assert!(adopted.notice.is_none());
        assert_eq!(adopted.path, stored);
        assert!(stored.exists());

        let _ = fs::remove_dir_all(&store.data_dir);
    }

    #[cfg(unix)]
    #[test]
    fn adopt_copies_when_the_file_sits_on_another_drive() {
        use std::os::unix::fs::MetadataExt;

        // /dev/shm is its own mount, so a rename from it to the temp dir
        // fails with EXDEV and the copy fallback has to do the work.
        let shm = std::path::Path::new("/dev/shm");
        let temp = std::env::temp_dir();
        if !shm.exists() {
            return;
        }
        let temp_dev = fs::metadata(&temp).map(|m| m.dev()).unwrap_or(0);
        let shm_dev = fs::metadata(shm).map(|m| m.dev()).unwrap_or(0);
        if temp_dev == 0 || temp_dev == shm_dev {
            return; // same drive: nothing to prove on this machine
        }

        let store = temp_store("adopt-cross");
        let src = shm.join(format!("jerry-cross-{}.gguf", now_ms()));
        fake_gguf(&src);

        let adopted = store.adopt_model_file(&src, "lunaris").expect("adopt");
        assert!(adopted.notice.is_none(), "a clean copy needs no warning");
        assert!(adopted.path.starts_with(store.data_dir.join("models")));
        assert!(adopted.path.exists());
        assert!(fs::read(&adopted.path).expect("read").starts_with(b"GGUF"));
        assert!(!src.exists());

        let _ = fs::remove_dir_all(&store.data_dir);
        let _ = fs::remove_file(&src);
    }

    #[cfg(unix)]
    #[test]
    fn adopt_keeps_the_original_when_storage_cannot_be_written() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        // Root ignores directory modes — nothing to prove there.
        if fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(1) == 0 {
            return;
        }
        let store = temp_store("adopt-ro");
        let dir = store.models_dir().expect("models dir");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).expect("readonly");

        let src_dir = outside_dir("ro");
        let src = src_dir.join("model.gguf");
        fake_gguf(&src);

        let adopted = store.adopt_model_file(&src, "gemma").expect("adopt");
        assert_eq!(adopted.path, src, "the file must stay where it was");
        let notice = adopted.notice.expect("a plain-language warning");
        assert!(notice.contains("don't delete"), "got: {notice}");
        assert!(src.exists());
        assert!(!dir.join("gemma.gguf").exists());

        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).expect("restore");
        let _ = fs::remove_dir_all(&store.data_dir);
        let _ = fs::remove_dir_all(&src_dir);
    }

    #[test]
    fn free_space_reports_bytes_for_the_model_folder() {
        let store = temp_store("space");
        let free = store.free_space().expect("space");
        assert!(free > 0);
        let _ = fs::remove_dir_all(&store.data_dir);
    }

    #[test]
    fn sweep_clears_only_partial_downloads() {
        let store = temp_store("sweep");
        let dir = store.models_dir().expect("models dir");
        fs::write(dir.join("gemma.gguf.part"), b"half").expect("part");
        fs::write(dir.join("gemma.gguf"), b"GGUFwhole").expect("whole");

        store.sweep_partial_downloads();

        assert!(!dir.join("gemma.gguf.part").exists());
        assert!(dir.join("gemma.gguf").exists());

        let _ = fs::remove_dir_all(&store.data_dir);
    }

    #[test]
    fn conversations_are_saved_encrypted_and_loaded() {
        let store = temp_store("conv");
        let (master, _config) = store.create_config("1234").expect("config");
        let conversation = store.new_conversation(&master).expect("new conversation");
        let updated = store
            .append_message(&master, &conversation.id, "user", "hello world")
            .expect("append");
        assert_eq!(updated.messages.len(), 1);
        assert_eq!(updated.title, "hello world");

        let summaries = store.list_conversations(&master);
        assert_eq!(summaries.len(), 1);

        let loaded = store
            .load_conversation(&master, &conversation.id)
            .expect("load");
        assert_eq!(loaded.messages[0].content, "hello world");

        let raw = fs::read_to_string(store.conversation_path(&conversation.id)).expect("raw");
        assert!(!raw.contains("hello world"), "conversation must be encrypted on disk");

        let _ = fs::remove_dir_all(&store.data_dir);
    }

    #[test]
    fn wrong_key_cannot_decrypt() {
        let store = temp_store("key");
        let (master, _config) = store.create_config("correct horse").expect("config");
        let conversation = store.new_conversation(&master).expect("new conversation");
        let wrong = crypto::derive_master_key("wrong", b"0123456789abcdef");
        assert!(store.load_conversation(&wrong, &conversation.id).is_err());
        let _ = fs::remove_dir_all(&store.data_dir);
    }

    #[test]
    fn welcome_conversation_is_created_once() {
        let store = temp_store("welcome");
        let (master, _config) = store.create_config("1234").expect("config");
        store.ensure_welcome(&master).expect("welcome");
        store.ensure_welcome(&master).expect("welcome again");
        assert_eq!(store.list_conversations(&master).len(), 1);
        let _ = fs::remove_dir_all(&store.data_dir);
    }

    #[test]
    fn delete_conversation_removes_file_and_list_entry() {
        let store = temp_store("delete");
        let (master, _config) = store.create_config("1234").expect("config");
        let conversation = store.new_conversation(&master).expect("new conversation");
        store
            .append_message(&master, &conversation.id, "user", "hello")
            .expect("append");

        let path = store.conversation_path(&conversation.id);
        assert!(path.exists(), ".jr file should exist before delete");

        store.delete_conversation(&conversation.id).expect("delete");
        assert!(!path.exists(), ".jr file must be gone from disk");
        assert!(store.list_conversations(&master).is_empty());
        let _ = fs::remove_dir_all(&store.data_dir);
    }

    #[test]
    fn delete_rejects_unknown_and_unsafe_ids() {
        let store = temp_store("delete-bad");
        let (_master, _config) = store.create_config("1234").expect("config");
        assert!(store.delete_conversation("no-such-id").is_err());
        for bad in ["", "../evil", "a/b", "x y"] {
            assert!(
                store.delete_conversation(bad).is_err(),
                "id must be rejected: {bad:?}"
            );
        }
        let _ = fs::remove_dir_all(&store.data_dir);
    }

    #[test]
    fn gguf_files_are_validated() {
        let dir = std::env::temp_dir().join(format!("jerry-gguf-{}", now_ms()));
        fs::create_dir_all(&dir).expect("dir");
        let bad = dir.join("bad.gguf");
        fs::write(&bad, b"NOPE").expect("write");
        assert!(validate_gguf_path(&bad).is_err());

        let good = dir.join("good.gguf");
        fs::write(&good, b"GGUFrest").expect("write");
        assert!(validate_gguf_path(&good).is_ok());

        assert!(validate_gguf_path(&dir.join("missing.gguf")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
