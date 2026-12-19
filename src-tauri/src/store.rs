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

#[derive(Serialize, Deserialize, Clone)]
pub struct Config {
    pub version: u32,
    pub salt: String,
    pub setup_complete: bool,
    pub models: ModelPaths,
    pub canary: String,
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
        let (master, _config) = store.create_config("1234").expect("config");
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
