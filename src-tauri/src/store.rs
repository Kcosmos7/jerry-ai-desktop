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

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::crypto::{
    decrypt_conversation, encrypt_conversation, setup_passcode, verify_passcode, CryptoError,
    MasterKey,
};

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
    /// Output-token budget for the voice agent's page-condensing pass,
    /// chosen in Advanced settings (5000..=18000, default 7000). It has
    /// to cover BOTH the condense conversation's reasoning tokens and
    /// the dense notes it writes.
    #[serde(default = "default_condense_max_tokens")]
    pub condense_max_tokens: u32,

    // ---- User preferences, loaded by `get_settings` (Stage 13) ----
    // Every field carries a `default` so config files written before the
    // settings screens existed keep parsing — that default IS the
    // migration: old installs come up with these defaults and the next
    // save writes them out.
    /// Web search button offered in the composer.
    #[serde(default = "default_web_search_enabled")]
    pub web_search_enabled: bool,
    /// How many results a search may return (held to 1..=8 on save).
    #[serde(default = "default_search_max_results")]
    pub search_max_results: u8,
    /// How long the voice agent's search-details pane stays open after
    /// the merged notes appear, in seconds (held to 2..=10 on save).
    #[serde(default = "default_search_panel_secs")]
    pub search_panel_secs: u8,
    /// Whether the performance sidebar starts open (matches the frontend's
    /// old localStorage default: on unless the user turned it off).
    #[serde(default = "default_stats_default")]
    pub stats_default: bool,
    /// Ambient animation around the chat area.
    #[serde(default = "default_ambient_enabled")]
    pub ambient_enabled: bool,
    /// Ambient strength: `"subtle"`, `"normal"` or `"expressive"`.
    #[serde(default = "default_ambient_intensity")]
    pub ambient_intensity: String,
    /// Voice output available at all.
    #[serde(default = "default_voice_enabled")]
    pub voice_enabled: bool,
    /// Speak each finished reply without being asked.
    #[serde(default = "default_voice_auto_play")]
    pub voice_auto_play: bool,
    /// Which voice to use: `"builtin"` or `"jerryv2"`. Defaults to
    /// Jerry's own voice; a saved config keeps whatever was chosen.
    #[serde(default = "default_voice_default")]
    pub voice_default: String,
    /// Playback volume, 0.0..=1.0.
    #[serde(default = "default_voice_volume")]
    pub voice_volume: f32,
    /// Output device the user picked ("" = whatever the system uses).
    #[serde(default = "default_voice_sink_id")]
    pub voice_sink_id: String,

    // ---- Welcome tour (Stage 14) ----
    /// Whether the one-time welcome tour has been completed.
    #[serde(default = "default_welcome_tour_completed")]
    pub welcome_tour_completed: bool,
    /// Tour script version — bumped when the tour content changes so
    /// returning users can see updates.
    #[serde(default = "default_welcome_tour_version")]
    pub welcome_tour_version: u32,
    /// User can disable the tour in Settings → Welcome.
    #[serde(default = "default_welcome_tour_enabled")]
    pub welcome_tour_enabled: bool,

    // ---- Voice Agent (Stage 16+) ----
    /// LEGACY — no longer read. The wake model is now the user's own
    /// trained `hey_jerry.onnx` (Apache-2.0), bundled into the binary
    /// and materialised into `voice/wake/` on demand. The field stays
    /// so configs written by earlier builds keep parsing; a value here
    /// is simply ignored.
    #[serde(default)]
    pub wake_word_model: Option<String>,
    /// Seconds the voice agent waits with nothing happening before it
    /// returns to Standby (default 12). Held to 3..=120 when saved.
    #[serde(default = "default_voice_inactivity_secs")]
    pub voice_inactivity_secs: u64,
    /// Wake-word score threshold, 0..1 (default 0.5 — the livekit-wakeword
    /// default). Held to 0.1..=0.9 when saved.
    #[serde(default = "default_voice_threshold")]
    pub voice_threshold: f32,
}

/* ---- defaults for the user preferences above (see `Config`) ---- */

fn default_web_search_enabled() -> bool {
    // ON: search has shipped enabled-by-default since Stage 10 — a fresh
    // install (and every pre-Stage-13 config) must keep that behavior.
    true
}

fn default_search_max_results() -> u8 {
    8
}

fn default_search_panel_secs() -> u8 {
    2
}

fn default_stats_default() -> bool {
    true
}

fn default_ambient_enabled() -> bool {
    true
}

fn default_ambient_intensity() -> String {
    "normal".to_string()
}

fn default_voice_enabled() -> bool {
    false
}

fn default_voice_auto_play() -> bool {
    false
}

fn default_voice_default() -> String {
    // Jerry's own voice is the default. Synthesis still falls back to
    // builtin when JerryV2.safetensors is missing (voice_name_for), so
    // this can never produce silence.
    "jerryv2".to_string()
}

fn default_voice_volume() -> f32 {
    1.0
}

fn default_voice_sink_id() -> String {
    String::new()
}

/* ---- Welcome tour defaults (Stage 14) ---- */

fn default_welcome_tour_completed() -> bool {
    false
}

fn default_welcome_tour_version() -> u32 {
    0
}

fn default_welcome_tour_enabled() -> bool {
    true
}

/* ---- Page-condensing budget (Advanced settings) ---- */

/// Default output-token budget for the voice agent's page-condensing pass.
pub const CONDENSE_MAX_TOKENS_DEFAULT: u32 = 7000;
/// Smallest budget the Advanced panel accepts.
pub const CONDENSE_MAX_TOKENS_MIN: u32 = 5000;
/// Largest budget the Advanced panel accepts.
pub const CONDENSE_MAX_TOKENS_MAX: u32 = 18000;

fn default_condense_max_tokens() -> u32 {
    CONDENSE_MAX_TOKENS_DEFAULT
}

/* ---- Voice Agent defaults (Stage 16+) ---- */

fn default_voice_inactivity_secs() -> u64 {
    12
}

fn default_voice_threshold() -> f32 {
    0.5
}

/// The user preferences the settings screens read and write: web search,
/// performance sidebar, ambient animation, voice, and welcome tour.
/// Snake_case JSON names, one per `Config` field of the same name.
/// Out-of-range values are corrected on save ([`UserSettings::sanitized`]),
/// never rejected — a settings screen must not be able to fail with an
/// error the user can't act on.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct UserSettings {
    pub web_search_enabled: bool,
    /// Wire name is `search_max`, not the `Config` field's name: that is
    /// the key `web/app.js` (and its browser mock) has always sent and
    /// read, and serde rejects a payload missing `search_max_results` —
    /// which made every native `save_settings` fail silently while the
    /// frontend fell back to localStorage. The alias keeps a hand-written
    /// `search_max_results` accepted too.
    #[serde(rename = "search_max", alias = "search_max_results")]
    pub search_max_results: u8,
    /// Seconds the voice search-details pane lingers on the merged
    /// notes before it closes (2..=10). Carries a serde default so a
    /// payload written before this field existed still parses.
    #[serde(default = "default_search_panel_secs")]
    pub search_panel_secs: u8,
    pub stats_default: bool,
    pub ambient_enabled: bool,
    pub ambient_intensity: String,
    pub voice_enabled: bool,
    pub voice_auto_play: bool,
    pub voice_default: String,
    pub voice_volume: f32,
    pub voice_sink_id: String,
    // Welcome tour (Stage 14)
    pub welcome_tour_completed: bool,
    pub welcome_tour_version: u32,
    pub welcome_tour_enabled: bool,
}

impl Config {
    /// The condense pass's token budget, clamped to the range the
    /// Advanced panel exposes — a hand-edited config can never push the
    /// request outside what the UI allows.
    pub fn condense_budget(&self) -> u32 {
        self.condense_max_tokens
            .clamp(CONDENSE_MAX_TOKENS_MIN, CONDENSE_MAX_TOKENS_MAX)
    }

    /// The user preferences stored in this config, as the settings
    /// screens see them.
    pub fn user_settings(&self) -> UserSettings {
        UserSettings {
            web_search_enabled: self.web_search_enabled,
            search_max_results: self.search_max_results,
            search_panel_secs: self.search_panel_secs,
            stats_default: self.stats_default,
            ambient_enabled: self.ambient_enabled,
            ambient_intensity: self.ambient_intensity.clone(),
            voice_enabled: self.voice_enabled,
            voice_auto_play: self.voice_auto_play,
            voice_default: self.voice_default.clone(),
            voice_volume: self.voice_volume,
            voice_sink_id: self.voice_sink_id.clone(),
            // Welcome tour (Stage 14)
            welcome_tour_completed: self.welcome_tour_completed,
            welcome_tour_version: self.welcome_tour_version,
            welcome_tour_enabled: self.welcome_tour_enabled,
        }
    }
}

impl UserSettings {
    /// Coerce every value into the range the app actually supports:
    /// results 1..=8, intensity/voice from their known sets, volume
    /// 0.0..=1.0 (NaN becomes full volume), device id at most 256
    /// characters, welcome tour version clamped to >= 0. Booleans pass
    /// through untouched.
    pub fn sanitized(mut self) -> UserSettings {
        self.search_max_results = self.search_max_results.clamp(1, 8);
        self.search_panel_secs = self.search_panel_secs.clamp(2, 10);
        if !matches!(
            self.ambient_intensity.as_str(),
            "subtle" | "normal" | "expressive"
        ) {
            self.ambient_intensity = "normal".to_string();
        }
        if !matches!(self.voice_default.as_str(), "builtin" | "jerryv2") {
            self.voice_default = "jerryv2".to_string();
        }
        self.voice_volume = if self.voice_volume.is_nan() {
            1.0
        } else {
            self.voice_volume.clamp(0.0, 1.0)
        };
        if self.voice_sink_id.chars().count() > 256 {
            self.voice_sink_id = self.voice_sink_id.chars().take(256).collect();
        }
        // Welcome tour (Stage 14): u32 can't be negative in JSON, but
        // guard against hand-edited configs with a signed int that
        // serde coerces to a huge u32 — clamp absurdly large values to 0.
        if self.welcome_tour_version > 10_000 {
            self.welcome_tour_version = 0;
        }
        self
    }

    /// Write these preferences into `config`, sanitized on the way in.
    pub fn apply_to(self, config: &mut Config) {
        let settings = self.sanitized();
        config.web_search_enabled = settings.web_search_enabled;
        config.search_max_results = settings.search_max_results;
        config.search_panel_secs = settings.search_panel_secs;
        config.stats_default = settings.stats_default;
        config.ambient_enabled = settings.ambient_enabled;
        config.ambient_intensity = settings.ambient_intensity;
        config.voice_enabled = settings.voice_enabled;
        config.voice_auto_play = settings.voice_auto_play;
        config.voice_default = settings.voice_default;
        config.voice_volume = settings.voice_volume;
        config.voice_sink_id = settings.voice_sink_id;
        // Welcome tour (Stage 14)
        config.welcome_tour_completed = settings.welcome_tour_completed;
        config.welcome_tour_version = settings.welcome_tour_version;
        config.welcome_tour_enabled = settings.welcome_tour_enabled;
    }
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

pub struct Store {
    pub data_dir: PathBuf,
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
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
        // Create sentinel with calibrated Argon2id params (Keystone v1).
        setup_passcode(&self.data_dir, passcode).map_err(|e| e.to_string())?;

        // Verify to get the master key.
        let master = verify_passcode(&self.data_dir, passcode).map_err(|e| e.to_string())?;

        // Config no longer stores salt/canary — Keystone uses the sentinel.
        let config = Config {
            version: 1,
            salt: String::new(), // Unused in Keystone v1, kept for compat.
            setup_complete: false,
            models: ModelPaths::default(),
            canary: String::new(), // Unused in Keystone v1, kept for compat.
            kv_quant: None,
            target_ctx: None,
            condense_max_tokens: default_condense_max_tokens(),
            web_search_enabled: default_web_search_enabled(),
            search_max_results: default_search_max_results(),
            search_panel_secs: default_search_panel_secs(),
            stats_default: default_stats_default(),
            ambient_enabled: default_ambient_enabled(),
            ambient_intensity: default_ambient_intensity(),
            voice_enabled: default_voice_enabled(),
            voice_auto_play: default_voice_auto_play(),
            voice_default: default_voice_default(),
            voice_volume: default_voice_volume(),
            voice_sink_id: default_voice_sink_id(),
            // Welcome tour (Stage 14)
            welcome_tour_completed: default_welcome_tour_completed(),
            welcome_tour_version: default_welcome_tour_version(),
            welcome_tour_enabled: default_welcome_tour_enabled(),
            // Voice Agent (Stage 16+)
            wake_word_model: None,
            voice_inactivity_secs: default_voice_inactivity_secs(),
            voice_threshold: default_voice_threshold(),
        };
        self.save_config(&config)?;
        Ok((master.to_bytes(), config))
    }

    pub fn verify_passcode(&self, passcode: &str) -> Result<([u8; 32], Config), String> {
        let master = verify_passcode(&self.data_dir, passcode).map_err(|e| match e {
            CryptoError::WrongPasscode => "That passcode didn't work. Try again.".to_string(),
            CryptoError::SentinelNotFound => "Jerry isn't set up on this computer yet.".to_string(),
            CryptoError::LegacyFormat => {
                "Jerry's settings file is damaged and can't be read.".to_string()
            }
            _ => format!("Couldn't verify passcode: {e}"),
        })?;

        let config = self.read_config()?;
        Ok((master.to_bytes(), config))
    }

    pub fn new_conversation(&self, master: &[u8; 32]) -> Result<Conversation, String> {
        let id = Uuid::new_v4().to_string();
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

        let uuid = Uuid::parse_str(&conversation.id)
            .map_err(|_| "Invalid conversation UUID".to_string())?;
        let master_key = MasterKey::new(*master);
        let ciphertext = encrypt_conversation(&master_key, &uuid, &payload_bytes)
            .map_err(|e| format!("Couldn't encrypt conversation: {e}"))?;
        write_private(&self.conversation_path(&conversation.id), &ciphertext)
    }

    fn conversation_path(&self, id: &str) -> PathBuf {
        self.conversations_dir().join(format!("{id}.jr"))
    }

    pub fn load_conversation(&self, master: &[u8; 32], id: &str) -> Result<Conversation, String> {
        let path = self.conversation_path(id);
        let ciphertext =
            fs::read(&path).map_err(|_| "That conversation couldn't be found.".to_string())?;

        let uuid = Uuid::parse_str(id).map_err(|_| "Invalid conversation UUID".to_string())?;
        let master_key = MasterKey::new(*master);

        let plaintext = decrypt_conversation(&master_key, &uuid, &ciphertext)
            .map_err(|e| match e {
                CryptoError::LegacyFormat => {
                    // Legacy .jr file (pre-Keystone) — log once, don't crash.
                    eprintln!(
                        "WARNING: Legacy conversation file '{}' cannot be decrypted (Triple Weave format).",
                        id
                    );
                    "That conversation was created with an older version of Jerry and can no longer be opened.".to_string()
                }
                CryptoError::Aead(_) => "That conversation can't be unlocked with this passcode.".to_string(),
                CryptoError::WrongPasscode => "That conversation can't be unlocked with this passcode.".to_string(),
                _ => format!("Couldn't decrypt conversation: {e}"),
            })?;

        let payload: ConversationPayload = serde_json::from_slice(&plaintext)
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
        summaries.sort_by_key(|a| std::cmp::Reverse(a.updated));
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

    /// Write a new reply over an existing message. Regenerate uses this
    /// instead of truncating first: the previous reply stays on disk
    /// until there is a replacement for it, so a failed or stopped
    /// regeneration can never lose the answer that was already there.
    pub fn replace_message(
        &self,
        master: &[u8; 32],
        id: &str,
        index: usize,
        content: &str,
    ) -> Result<Conversation, String> {
        let mut conversation = self.load_conversation(master, id)?;
        let message = conversation
            .messages
            .get_mut(index)
            .ok_or_else(|| "That reply doesn't exist in this conversation.".to_string())?;
        message.content = content.to_string();
        message.ts = now_ms();
        conversation.updated = now_ms();
        self.save_conversation(master, &conversation)?;
        Ok(conversation)
    }

    /// Conversation ids become file names, so only path-safe characters are allowed.
    fn valid_conversation_id(id: &str) -> bool {
        !id.is_empty()
            && id.len() <= 64
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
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
        let Ok(entries) = fs::read_dir(&dir) else {
            return;
        };
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .ends_with(PARTIAL_SUFFIX)
            {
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

/* ---------------- GGUF architecture, read for context sizing ---------------- */

/// Attention facts read from a GGUF header — everything needed to size the
/// KV cache. Every per-layer vector has exactly `n_layer` entries.
#[derive(Clone, Debug, PartialEq)]
pub struct GgufArch {
    pub n_layer: u32,
    /// KV heads per layer. Broadcast from the usual single number when the
    /// header carries one; LFM3 writes one entry per layer instead.
    pub kv_heads: Vec<u32>,
    pub key_length: u32,
    pub value_length: u32,
    /// Per-layer sliding-window flag when the header carries a pattern;
    /// all `false` when it doesn't.
    pub sliding: Vec<bool>,
}

impl GgufArch {
    /// Used when a header can't be read: a plain llama-shaped model whose
    /// f16 cache costs 131,072 B/token — about 10× LFM3's — so sizing errs
    /// small (a shorter conversation view) instead of risking a start that
    /// runs the machine out of memory.
    pub fn conservative() -> Self {
        Self {
            n_layer: 32,
            kv_heads: vec![8; 32],
            key_length: 128,
            value_length: 128,
            sliding: vec![false; 32],
        }
    }
}

/// Read the attention facts a GGUF v2/v3 header declares for its architecture.
///
/// The walk follows the spec (ggml/docs/gguf.md): `u64`-length strings, a
/// 4-byte value-type slot, `u64` array counts — and numeric metadata may be
/// written as either 32- or 64-bit, so both are accepted. Keys are matched
/// by suffix because the prefix is the architecture's own name
/// (`llama.attention.head_count_kv`, `lfm3.…`). Anything unreadable is an
/// error here; the caller substitutes [`GgufArch::conservative`] and the
/// model still runs.
pub fn read_gguf_arch(path: &Path) -> Result<GgufArch, String> {
    use std::collections::HashMap;
    use std::io::BufReader;

    let file =
        fs::File::open(path).map_err(|_| "That model file couldn't be opened.".to_string())?;
    let mut reader = BufReader::new(file);

    let mut magic = [0u8; 4];
    read_exact(&mut reader, &mut magic)?;
    if &magic != b"GGUF" {
        return Err("That file doesn't have a GGUF header.".to_string());
    }
    let version = read_u32(&mut reader)?;
    if version != 2 && version != 3 {
        // v1 used 32-bit lengths throughout; no modern file is v1.
        return Err("That model file uses an old format version.".to_string());
    }
    let _tensor_count = read_u64(&mut reader)?;
    let entry_count = read_u64(&mut reader)?;
    if entry_count > 100_000 {
        return Err("That model file's header looks wrong.".to_string());
    }

    // Keys we size the cache from. Suffix-matched so the architecture
    // prefix (`llama.`, `lfm3.`, …) doesn't have to be known yet.
    const WANTED: &[&str] = &[
        "general.architecture",
        ".block_count",
        ".attention.head_count",
        ".attention.head_count_kv",
        ".attention.key_length",
        ".attention.value_length",
        ".attention.head_dim",
        ".embedding_length",
        ".attention.sliding_window_pattern",
    ];

    #[derive(Clone)]
    enum Found {
        Str(String),
        Ints(Vec<u64>),
    }
    let mut found: HashMap<String, Found> = HashMap::new();

    for _ in 0..entry_count {
        let key = read_string(&mut reader)?;
        let value_type = read_u32(&mut reader)?;
        if WANTED
            .iter()
            .any(|suffix| key == *suffix || key.ends_with(suffix))
        {
            let value = match value_type {
                8 => Found::Str(read_string(&mut reader)?),
                other => Found::Ints(read_ints(&mut reader, other)?),
            };
            found.insert(key, value);
        } else {
            skip_value(&mut reader, value_type)?;
        }
    }

    let architecture = match found.get("general.architecture") {
        Some(Found::Str(name)) => name.clone(),
        _ => return Err("That model file doesn't name its architecture.".to_string()),
    };
    let lookup = |suffix: &str| -> Option<&Found> { found.get(&format!("{architecture}{suffix}")) };
    let one_int = |suffix: &str| -> Result<u64, String> {
        match lookup(suffix) {
            Some(Found::Ints(values)) if !values.is_empty() => Ok(values[0]),
            _ => Err(format!("That model file doesn't declare {suffix}.")),
        }
    };

    let n_layer_u64 = one_int(".block_count")?;
    if n_layer_u64 == 0 || n_layer_u64 > 512 {
        return Err("That model file's layer count looks wrong.".to_string());
    }
    let n_layer = n_layer_u64 as u32;

    // KV heads per layer: an array (LFM3), one number, or — per the spec —
    // absent meaning "same as the query heads".
    let kv_heads = match lookup(".attention.head_count_kv") {
        Some(Found::Ints(values)) if values.len() == 1 => vec![values[0] as u32; n_layer as usize],
        Some(Found::Ints(values)) if values.len() == n_layer as usize => values
            .iter()
            .map(|&v| u32::try_from(v).unwrap_or(u32::MAX))
            .collect(),
        Some(Found::Ints(_)) => {
            return Err("That model file's KV-head list looks wrong.".to_string())
        }
        _ => {
            let heads = one_int(".attention.head_count")?;
            vec![heads.min(4096) as u32; n_layer as usize]
        }
    };

    // Head dimension: `key_length`, else `head_dim`, else the spec's
    // default of embedding_length / head_count.
    let head_dim = match lookup(".attention.key_length").or_else(|| lookup(".attention.head_dim")) {
        Some(Found::Ints(values)) if !values.is_empty() && values[0] > 0 => values[0],
        _ => {
            let embd = one_int(".embedding_length")?;
            let heads = one_int(".attention.head_count")?;
            if heads == 0 {
                return Err("That model file doesn't declare its head size.".to_string());
            }
            embd / heads
        }
    };
    let value_length = match lookup(".attention.value_length") {
        Some(Found::Ints(values)) if !values.is_empty() && values[0] > 0 => values[0],
        _ => head_dim,
    };
    if head_dim > 65_536 || value_length > 65_536 {
        return Err("That model file's head size looks wrong.".to_string());
    }

    // Sliding-window pattern is optional; a missing or misshapen one just
    // means "count every layer", which can only over-estimate the cache.
    let sliding = match lookup(".attention.sliding_window_pattern") {
        Some(Found::Ints(values)) if values.len() == n_layer as usize => {
            values.iter().map(|&v| v != 0).collect()
        }
        _ => vec![false; n_layer as usize],
    };

    let arch = GgufArch {
        n_layer,
        kv_heads,
        key_length: head_dim as u32,
        value_length: value_length as u32,
        sliding,
    };
    if arch.kv_heads.iter().sum::<u32>() == 0 {
        return Err("That model file declares no KV heads.".to_string());
    }
    Ok(arch)
}

fn read_exact(reader: &mut impl Read, buf: &mut [u8]) -> Result<(), String> {
    reader
        .read_exact(buf)
        .map_err(|_| "That model file's header couldn't be read.".to_string())
}

fn read_u32(reader: &mut impl Read) -> Result<u32, String> {
    let mut buf = [0u8; 4];
    read_exact(reader, &mut buf)?;
    Ok(u32::from_le_bytes(buf))
}

fn read_u64(reader: &mut impl Read) -> Result<u64, String> {
    let mut buf = [0u8; 8];
    read_exact(reader, &mut buf)?;
    Ok(u64::from_le_bytes(buf))
}

/// A GGUF string: `u64` byte length, then the bytes (GGUF v2/v3).
fn read_string(reader: &mut impl Read) -> Result<String, String> {
    let len = read_u64(reader)?;
    if len > 64 * 1024 * 1024 {
        return Err("That model file's header looks wrong.".to_string());
    }
    let mut buf = vec![0u8; len as usize];
    read_exact(reader, &mut buf)?;
    String::from_utf8(buf).map_err(|_| "That model file's header isn't valid text.".to_string())
}

/// Byte width of a fixed-size GGUF value type (see `gguf_metadata_value_type`).
fn fixed_value_size(value_type: u32) -> Option<usize> {
    match value_type {
        0 | 1 | 7 => Some(1), // u8, i8, bool
        2 | 3 => Some(2),     // u16, i16
        4..=6 => Some(4),     // u32, i32, f32
        10..=12 => Some(8),   // u64, i64, f64
        _ => None,
    }
}

/// Consume a value we don't need without materializing it — tokenizer
/// vocabularies alone can be megabytes of strings.
fn skip_value(reader: &mut impl Read, value_type: u32) -> Result<(), String> {
    match value_type {
        8 => {
            read_string(reader)?;
            Ok(())
        }
        9 => {
            let elem_type = read_u32(reader)?;
            let count = read_u64(reader)?;
            if count > 50_000_000 {
                return Err("That model file's header looks wrong.".to_string());
            }
            match fixed_value_size(elem_type) {
                Some(size) => {
                    skip_bytes(reader, size.saturating_mul(count as usize))?;
                    Ok(())
                }
                None if elem_type == 8 => {
                    for _ in 0..count {
                        read_string(reader)?;
                    }
                    Ok(())
                }
                // Nested arrays don't occur in model files; treat the
                // unknown as unreadable rather than guessing an encoding.
                _ => Err("That model file uses an unsupported header shape.".to_string()),
            }
        }
        other => match fixed_value_size(other) {
            Some(size) => {
                let mut buf = vec![0u8; size];
                read_exact(reader, &mut buf)?;
                Ok(())
            }
            None => Err("That model file uses an unknown value type.".to_string()),
        },
    }
}

fn skip_bytes(reader: &mut impl Read, mut len: usize) -> Result<(), String> {
    let mut buf = vec![0u8; 8 * 1024];
    while len > 0 {
        let chunk = len.min(buf.len());
        read_exact(reader, &mut buf[..chunk])?;
        len -= chunk;
    }
    Ok(())
}

/// Read an integer-valued metadata entry (scalar or array; u8–u64, i8–i64,
/// bool) as `u64`s. The sizing keys are never floats or strings — anything
/// else is a shape this reader refuses rather than guesses at.
fn read_ints(reader: &mut impl Read, value_type: u32) -> Result<Vec<u64>, String> {
    if value_type != 9 {
        return Ok(vec![read_int_value(reader, value_type)?]);
    }
    let elem_type = read_u32(reader)?;
    let count = read_u64(reader)?;
    if count > 1_000_000 {
        return Err("That model file's header looks wrong.".to_string());
    }
    let mut values = Vec::with_capacity(count.min(4096) as usize);
    for _ in 0..count {
        values.push(read_int_value(reader, elem_type)?);
    }
    Ok(values)
}

fn read_int_value(reader: &mut impl Read, value_type: u32) -> Result<u64, String> {
    match value_type {
        0 | 7 => {
            let mut b = [0u8; 1];
            read_exact(reader, &mut b)?;
            Ok(b[0] as u64)
        }
        1 => {
            let mut b = [0u8; 1];
            read_exact(reader, &mut b)?;
            Ok(b[0] as i8 as i64 as u64)
        }
        2 => {
            let mut b = [0u8; 2];
            read_exact(reader, &mut b)?;
            Ok(u16::from_le_bytes(b) as u64)
        }
        3 => {
            let mut b = [0u8; 2];
            read_exact(reader, &mut b)?;
            Ok(i16::from_le_bytes(b) as i64 as u64)
        }
        4 => read_u32(reader).map(u64::from),
        5 => read_u32(reader).map(|v| v as i32 as i64 as u64),
        10 => read_u64(reader),
        11 => read_u64(reader).map(|v| v as i64 as u64),
        6 | 12 => Err("That model file stores a sizing value as a decimal.".to_string()),
        8 => Err("That model file stores a sizing value as text.".to_string()),
        _ => Err("That model file uses an unknown value type.".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::RngCore;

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
        let legacy =
            r#"{"version":1,"salt":"abc","setup_complete":false,"models":{},"canary":"c"}"#;
        let parsed: Config = serde_json::from_str(legacy).expect("legacy config parses");
        assert!(parsed.kv_quant.is_none());
        assert!(parsed.target_ctx.is_none());
        assert_eq!(parsed.condense_max_tokens, CONDENSE_MAX_TOKENS_DEFAULT);
        assert_eq!(parsed.condense_budget(), 7000);

        // And a config carrying them survives the save/load round trip.
        let store = temp_store("advanced");
        let (_master, mut config) = store.create_config("1234").expect("config");
        assert_eq!(config.condense_max_tokens, 7000);
        config.kv_quant = Some("q8_0".to_string());
        config.target_ctx = Some(8192);
        config.condense_max_tokens = 12_000;
        store.save_config(&config).expect("save");
        let reloaded = store.read_config().expect("read back");
        assert_eq!(reloaded.kv_quant.as_deref(), Some("q8_0"));
        assert_eq!(reloaded.target_ctx, Some(8192));
        assert_eq!(reloaded.condense_max_tokens, 12_000);
        assert_eq!(reloaded.condense_budget(), 12_000);

        // Out-of-range values in a hand-edited config clamp when used.
        let mut wild = reloaded;
        wild.condense_max_tokens = 1;
        assert_eq!(wild.condense_budget(), CONDENSE_MAX_TOKENS_MIN);
        wild.condense_max_tokens = 999_999;
        assert_eq!(wild.condense_budget(), CONDENSE_MAX_TOKENS_MAX);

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

    /// The settings as a brand-new install gets them — the defaults every
    /// pre-Stage-13 config file must fall back to.
    fn default_settings() -> UserSettings {
        UserSettings {
            web_search_enabled: true,
            search_max_results: 8,
            search_panel_secs: 2,
            stats_default: true,
            ambient_enabled: true,
            ambient_intensity: "normal".to_string(),
            voice_enabled: false,
            voice_auto_play: false,
            voice_default: "jerryv2".to_string(),
            voice_volume: 1.0,
            voice_sink_id: String::new(),
            // Welcome tour (Stage 14)
            welcome_tour_completed: false,
            welcome_tour_version: 0,
            welcome_tour_enabled: true,
        }
    }

    #[test]
    fn settings_default_when_missing_from_a_pre_stage13_config() {
        // A config written before the settings screens existed holds only
        // the older fields — it must still parse, and every preference
        // must come back at its default.
        let legacy = r#"{"version":1,"salt":"abc","setup_complete":false,"models":{"gemma":"/m/g.gguf"},"canary":"c","kv_quant":"q8_0","target_ctx":4096}"#;
        let parsed: Config = serde_json::from_str(legacy).expect("pre-stage-13 config parses");
        assert_eq!(parsed.user_settings(), default_settings());
        // The migration doesn't disturb the older settings either.
        assert_eq!(parsed.kv_quant.as_deref(), Some("q8_0"));
        assert_eq!(parsed.target_ctx, Some(4096));
        // …and the Stage 16+ voice-agent fields fall back to their
        // defaults on a config written before they existed.
        assert_eq!(parsed.wake_word_model, None);
        assert_eq!(parsed.voice_inactivity_secs, 12);
        assert_eq!(parsed.voice_threshold, 0.5);
    }

    #[test]
    fn voice_agent_config_round_trips_through_the_config_file() {
        let store = temp_store("voice-agent");
        let (_master, mut config) = store.create_config("1234").expect("config");
        assert_eq!(config.wake_word_model, None);
        assert_eq!(config.voice_inactivity_secs, 12);
        assert_eq!(config.voice_threshold, 0.5);

        config.wake_word_model = Some("/home/user/hey_jerry.onnx".to_string());
        config.voice_inactivity_secs = 20;
        config.voice_threshold = 0.65;
        store.save_config(&config).expect("save");

        let reloaded = store.read_config().expect("read back");
        assert_eq!(
            reloaded.wake_word_model.as_deref(),
            Some("/home/user/hey_jerry.onnx")
        );
        assert_eq!(reloaded.voice_inactivity_secs, 20);
        assert_eq!(reloaded.voice_threshold, 0.65);
        let _ = fs::remove_dir_all(&store.data_dir);
    }

    #[test]
    fn user_settings_round_trip_through_the_config_file() {
        let store = temp_store("settings");
        let (_master, mut config) = store.create_config("1234").expect("config");

        let settings = UserSettings {
            web_search_enabled: false,
            search_max_results: 5,
            search_panel_secs: 6,
            stats_default: false,
            ambient_enabled: false,
            ambient_intensity: "subtle".to_string(),
            voice_enabled: true,
            voice_auto_play: true,
            voice_default: "jerryv2".to_string(),
            voice_volume: 0.4,
            voice_sink_id: "speaker-1".to_string(),
            // Welcome tour (Stage 14)
            welcome_tour_completed: true,
            welcome_tour_version: 2,
            welcome_tour_enabled: false,
        };
        settings.clone().apply_to(&mut config);
        store.save_config(&config).expect("save");

        let reloaded = store.read_config().expect("read back").user_settings();
        assert_eq!(reloaded, settings);
        let _ = fs::remove_dir_all(&store.data_dir);
    }

    #[test]
    fn settings_sanitize_out_of_range_values_instead_of_rejecting() {
        // Every field pushed past its range comes back corrected.
        let mut wild = default_settings();
        wild.ambient_intensity = "wild".to_string();
        wild.voice_volume = 1.7;
        wild.search_max_results = 99;
        wild.search_panel_secs = 60;
        wild.voice_default = "x".to_string();
        wild.voice_sink_id = "z".repeat(300);
        let clean = wild.sanitized();
        assert_eq!(clean.ambient_intensity, "normal");
        assert_eq!(clean.voice_volume, 1.0);
        assert_eq!(clean.search_max_results, 8);
        assert_eq!(clean.search_panel_secs, 10);
        assert_eq!(clean.voice_default, "jerryv2");
        assert_eq!(clean.voice_sink_id.chars().count(), 256);

        // The low end clamps too, and a missing volume becomes full.
        let mut low = default_settings();
        low.voice_volume = -0.2;
        low.search_max_results = 0;
        low.search_panel_secs = 0;
        let clean = low.sanitized();
        assert_eq!(clean.voice_volume, 0.0);
        assert_eq!(clean.search_max_results, 1);
        assert_eq!(clean.search_panel_secs, 2);

        let mut nan = default_settings();
        nan.voice_volume = f32::NAN;
        assert_eq!(nan.sanitized().voice_volume, 1.0);

        // Known-good values pass through untouched.
        let mut good = default_settings();
        good.ambient_intensity = "expressive".to_string();
        good.voice_default = "jerryv2".to_string();
        good.voice_volume = 0.4;
        assert_eq!(good.clone().sanitized(), good);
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
        assert_eq!(
            adopted.path,
            store.data_dir.join("models").join("lfm3vl.gguf")
        );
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

        let error = store
            .adopt_model_file(&src, "gemma")
            .expect_err("must reject");
        assert!(
            error.contains("model"),
            "plain-language error, got: {error}"
        );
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

        let raw = fs::read(store.conversation_path(&conversation.id)).expect("raw");
        // File should start with JKST magic and not contain plaintext.
        assert_eq!(
            &raw[..4],
            b"JKST",
            "conversation must use Keystone v1 format"
        );
        assert!(
            !raw.windows(11).any(|w| w == b"hello world"),
            "conversation must be encrypted on disk"
        );

        let _ = fs::remove_dir_all(&store.data_dir);
    }

    #[test]
    fn replace_message_overwrites_in_place_and_keeps_the_rest() {
        let store = temp_store("replace");
        let (master, _config) = store.create_config("1234").expect("config");
        let conversation = store.new_conversation(&master).expect("new conversation");
        store
            .append_message(&master, &conversation.id, "user", "question")
            .expect("append user");
        store
            .append_message(&master, &conversation.id, "assistant", "first answer")
            .expect("append assistant");

        let updated = store
            .replace_message(&master, &conversation.id, 1, "second answer")
            .expect("replace");
        assert_eq!(
            updated.messages.len(),
            2,
            "replace must not add or drop messages"
        );
        assert_eq!(updated.messages[0].content, "question");
        assert_eq!(updated.messages[1].content, "second answer");

        let loaded = store
            .load_conversation(&master, &conversation.id)
            .expect("reload");
        assert_eq!(loaded.messages[1].content, "second answer");

        // Out-of-range targets fail without touching the file.
        assert!(store
            .replace_message(&master, &conversation.id, 7, "nope")
            .is_err());
        assert!(store
            .replace_message(&master, &conversation.id, 2, "nope")
            .is_err());
        let unchanged = store
            .load_conversation(&master, &conversation.id)
            .expect("reload");
        assert_eq!(unchanged.messages.len(), 2);

        let _ = fs::remove_dir_all(&store.data_dir);
    }

    #[test]
    fn wrong_key_cannot_decrypt() {
        let store = temp_store("key");
        let (master, _config) = store.create_config("correct horse").expect("config");
        let conversation = store.new_conversation(&master).expect("new conversation");
        // Use a random master key (different from the one used to encrypt)
        let mut wrong = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut wrong);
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

    /* ---------- GGUF architecture reader ---------- */

    fn push_string(buf: &mut Vec<u8>, text: &str) {
        buf.extend_from_slice(&(text.len() as u64).to_le_bytes());
        buf.extend_from_slice(text.as_bytes());
    }

    fn push_entry(buf: &mut Vec<u8>, key: &str, value_type: u32, value: &[u8]) {
        push_string(buf, key);
        buf.extend_from_slice(&value_type.to_le_bytes());
        if value_type == 8 {
            // String values carry a u64 length prefix of their own.
            buf.extend_from_slice(&(value.len() as u64).to_le_bytes());
        }
        buf.extend_from_slice(value);
    }

    /// Build a minimal GGUF v3 header: magic, version, tensor/entry counts,
    /// then metadata entries. Entries with `value_type` 9 are arrays whose
    /// payload already includes the element type and count.
    fn synthetic_gguf(entries: &[(String, u32, Vec<u8>)]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"GGUF");
        buf.extend_from_slice(&3u32.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes()); // no tensors needed
        buf.extend_from_slice(&(entries.len() as u64).to_le_bytes());
        for (key, value_type, value) in entries {
            push_entry(&mut buf, key, *value_type, value);
        }
        buf
    }

    /// Payload for a value declared as type 4 (u32).
    fn scalar_int(value: u64) -> Vec<u8> {
        (value as u32).to_le_bytes().to_vec()
    }

    fn int_array(values: &[u64], elem_type: u32) -> Vec<u8> {
        let mut buf = elem_type.to_le_bytes().to_vec();
        buf.extend_from_slice(&(values.len() as u64).to_le_bytes());
        for value in values {
            match elem_type {
                4 => buf.extend_from_slice(&(*value as u32).to_le_bytes()),
                5 => buf.extend_from_slice(&(*value as i32).to_le_bytes()),
                _ => panic!("test only writes u32/i32 arrays"),
            }
        }
        buf
    }

    fn write_gguf(tag: &str, entries: &[(String, u32, Vec<u8>)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("jerry-arch-{tag}-{}", now_ms()));
        fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("model.gguf");
        fs::write(&path, synthetic_gguf(entries)).expect("write");
        path
    }

    /// The real LFM3-VL header shape, as entries: per-layer KV-head and
    /// sliding-window arrays (i32), scalar sizes, arch-prefixed keys.
    fn lfm3_entries() -> Vec<(String, u32, Vec<u8>)> {
        let kv_heads: Vec<u64> = (0..24)
            .map(|index| if index >= 2 && index % 2 == 0 { 4 } else { 0 })
            .collect();
        let mut sliding = vec![0u64; 24];
        for index in [4usize, 8, 12, 16, 20] {
            sliding[index] = 1;
        }
        vec![
            ("general.architecture".into(), 8, "lfm3".into()),
            ("lfm3.block_count".into(), 4, scalar_int(24)),
            ("lfm3.attention.head_count".into(), 4, scalar_int(16)),
            (
                "lfm3.attention.head_count_kv".into(),
                9,
                int_array(&kv_heads, 5),
            ),
            ("lfm3.attention.key_length".into(), 4, scalar_int(128)),
            ("lfm3.attention.value_length".into(), 4, scalar_int(128)),
            (
                "lfm3.attention.sliding_window_pattern".into(),
                9,
                int_array(&sliding, 5),
            ),
            ("tokenizer.ggml.model".into(), 8, "gpt2".into()),
        ]
    }

    #[test]
    fn gguf_arch_reader_parses_the_real_lfm3_shape() {
        let path = write_gguf("lfm3", &lfm3_entries());
        let arch = read_gguf_arch(&path).expect("reads");
        assert_eq!(arch.n_layer, 24);
        assert_eq!(arch.key_length, 128);
        assert_eq!(arch.value_length, 128);
        assert_eq!(arch.kv_heads.len(), 24);
        assert_eq!(arch.kv_heads[2], 4);
        assert_eq!(arch.kv_heads[3], 0, "odd layers carry no KV heads");
        assert_eq!(arch.sliding.iter().filter(|&&s| s).count(), 5);
        let _ = fs::remove_dir_all(path.parent().expect("dir"));
    }

    #[test]
    fn gguf_arch_reader_broadcasts_a_scalar_kv_head_count() {
        // The common llama shape: one number, not a per-layer list.
        let entries = vec![
            ("general.architecture".into(), 8, "llama".into()),
            ("llama.block_count".into(), 4, scalar_int(32)),
            ("llama.attention.head_count".into(), 4, scalar_int(32)),
            ("llama.attention.head_count_kv".into(), 4, scalar_int(8)),
            ("llama.attention.key_length".into(), 4, scalar_int(128)),
            ("llama.attention.value_length".into(), 4, scalar_int(128)),
        ];
        let path = write_gguf("llama", &entries);
        let arch = read_gguf_arch(&path).expect("reads");
        assert_eq!(arch.n_layer, 32);
        assert_eq!(arch.kv_heads, vec![8; 32]);
        assert_eq!(arch.sliding, vec![false; 32], "no pattern means none");
        let _ = fs::remove_dir_all(path.parent().expect("dir"));
    }

    #[test]
    fn gguf_arch_reader_falls_back_when_head_count_kv_is_absent() {
        // Per the spec, a missing head_count_kv means "same as query heads".
        let entries = vec![
            ("general.architecture".into(), 8, "llama".into()),
            ("llama.block_count".into(), 4, scalar_int(4)),
            ("llama.attention.head_count".into(), 4, scalar_int(6)),
            ("llama.attention.head_dim".into(), 4, scalar_int(64)),
        ];
        let path = write_gguf("nokv", &entries);
        let arch = read_gguf_arch(&path).expect("reads");
        assert_eq!(arch.kv_heads, vec![6; 4]);
        assert_eq!(arch.key_length, 64);
        assert_eq!(arch.value_length, 64, "value_length defaults to head_dim");
        let _ = fs::remove_dir_all(path.parent().expect("dir"));
    }

    #[test]
    fn gguf_arch_reader_rejects_garbage_and_truncated_headers() {
        let dir = std::env::temp_dir().join(format!("jerry-arch-bad-{}", now_ms()));
        fs::create_dir_all(&dir).expect("dir");

        let not_gguf = dir.join("not.gguf");
        fs::write(&not_gguf, b"NOPE nope nope").expect("write");
        assert!(read_gguf_arch(&not_gguf).is_err());

        // Valid magic, then truncation mid-header.
        let truncated = dir.join("trunc.gguf");
        fs::write(&truncated, b"GGUF\x03\x00\x00\x00").expect("write");
        assert!(read_gguf_arch(&truncated).is_err());

        // A header without an architecture name can't be sized.
        let no_arch = write_gguf("noarch", &[("llama.block_count".into(), 4, scalar_int(4))]);
        assert!(read_gguf_arch(&no_arch).is_err());
        let _ = fs::remove_dir_all(no_arch.parent().expect("dir"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gguf_arch_reader_skips_entries_it_does_not_need() {
        // Real headers carry tokenizer vocabularies (string arrays) before
        // the sizing keys — the walk must skip them without desyncing.
        let mut entries = vec![
            ("general.architecture".into(), 8, "llama".into()),
            ("tokenizer.ggml.tokens".into(), 9, {
                let mut buf = 8u32.to_le_bytes().to_vec(); // elem type: string
                buf.extend_from_slice(&2u64.to_le_bytes());
                push_string(&mut buf, "hello");
                push_string(&mut buf, "world");
                buf
            }),
            ("llama.block_count".into(), 4, scalar_int(2)),
            ("llama.attention.head_count".into(), 4, scalar_int(4)),
            ("llama.attention.head_count_kv".into(), 4, scalar_int(2)),
            ("llama.attention.key_length".into(), 4, scalar_int(32)),
        ];
        // Also throw in an f32 scalar and a float array to exercise
        // skip_value's fixed-size paths.
        entries.push((
            "llama.rope.scale_factor".into(),
            6,
            1.0f32.to_le_bytes().to_vec(),
        ));
        entries.push(("llama.expert_used_ids".into(), 9, {
            let mut buf = 4u32.to_le_bytes().to_vec();
            buf.extend_from_slice(&3u64.to_le_bytes());
            for expert in [1u32, 2, 3] {
                buf.extend_from_slice(&expert.to_le_bytes());
            }
            buf
        }));
        let path = write_gguf("skip", &entries);
        let arch = read_gguf_arch(&path).expect("reads past the junk");
        assert_eq!(arch.n_layer, 2);
        assert_eq!(arch.kv_heads, vec![2; 2]);
        let _ = fs::remove_dir_all(path.parent().expect("dir"));
    }

    /* ---------- Welcome tour (Stage 14) ---------- */

    #[test]
    fn welcome_tour_defaults_when_missing_from_legacy_config() {
        // A config written before Stage 14 (no welcome fields) must parse,
        // and every welcome field must come back at its default.
        let legacy =
            r#"{"version":1,"salt":"abc","setup_complete":false,"models":{},"canary":"c"}"#;
        let parsed: Config = serde_json::from_str(legacy).expect("legacy config parses");
        assert!(!parsed.welcome_tour_completed);
        assert_eq!(parsed.welcome_tour_version, 0);
        assert!(parsed.welcome_tour_enabled);

        // The UserSettings view must also reflect the defaults.
        let settings = parsed.user_settings();
        assert!(!settings.welcome_tour_completed);
        assert_eq!(settings.welcome_tour_version, 0);
        assert!(settings.welcome_tour_enabled);
    }

    /// The exact JSON `web/app.js` sends to `save_settings` (its
    /// `currentSettings()` / `sanitizeSettings()` shape). Deserializing it
    /// must succeed — it once didn't: the frontend's key is `search_max`
    /// while the struct field was `search_max_results` with no alias, so
    /// every native save failed and settings only lived in localStorage
    /// until the next launch overwrote them with stale backend values.
    #[test]
    fn user_settings_accepts_the_frontend_payload_shape() {
        let from_frontend = r#"{
            "web_search_enabled": true,
            "search_max": 5,
            "search_panel_secs": 7,
            "stats_default": false,
            "ambient_enabled": false,
            "ambient_intensity": "subtle",
            "voice_enabled": true,
            "voice_auto_play": false,
            "voice_default": "jerryv2",
            "voice_volume": 0.5,
            "voice_sink_id": "sink-1",
            "welcome_tour_completed": true,
            "welcome_tour_version": 1,
            "welcome_tour_enabled": false
        }"#;
        let parsed: UserSettings =
            serde_json::from_str(from_frontend).expect("frontend payload must deserialize");
        assert_eq!(parsed.search_max_results, 5);
        assert_eq!(parsed.search_panel_secs, 7);
        assert!(parsed.welcome_tour_completed);

        // A payload from before `search_panel_secs` existed (previous
        // app version) still parses and lands on the 2s default — the
        // serde default is what keeps an upgrade from silently losing
        // every setting the way the missing `search_max` alias once did.
        let preexisting = from_frontend.replace("\"search_panel_secs\": 7,\n            ", "");
        let parsed: UserSettings =
            serde_json::from_str(&preexisting).expect("pre-field payload must deserialize");
        assert_eq!(parsed.search_panel_secs, 2);

        // And what `get_settings` returns must be readable by the same
        // frontend key, so the round trip survives a restart.
        let out = serde_json::to_string(&parsed).expect("serialize");
        assert!(out.contains("\"search_max\":5"), "wire key changed: {out}");

        // The legacy spelling still parses (hand-edited configs, old clients).
        let legacy = from_frontend.replace("\"search_max\":", "\"search_max_results\":");
        let parsed: UserSettings = serde_json::from_str(&legacy).expect("alias must parse");
        assert_eq!(parsed.search_max_results, 5);
    }

    #[test]
    fn welcome_tour_round_trip_through_config_file() {
        let store = temp_store("welcome-tour");
        let (_master, mut config) = store.create_config("1234").expect("config");

        let settings = UserSettings {
            web_search_enabled: true,
            search_max_results: 5,
            search_panel_secs: 4,
            stats_default: true,
            ambient_enabled: true,
            ambient_intensity: "normal".to_string(),
            voice_enabled: false,
            voice_auto_play: false,
            voice_default: "builtin".to_string(),
            voice_volume: 1.0,
            voice_sink_id: String::new(),
            // Welcome tour (Stage 14)
            welcome_tour_completed: true,
            welcome_tour_version: 3,
            welcome_tour_enabled: false,
        };
        settings.clone().apply_to(&mut config);
        store.save_config(&config).expect("save");

        let reloaded = store.read_config().expect("read back").user_settings();
        assert_eq!(reloaded, settings);

        // Also verify the raw Config fields persisted.
        let raw = store.read_config().expect("read raw");
        assert!(raw.welcome_tour_completed);
        assert_eq!(raw.welcome_tour_version, 3);
        assert!(!raw.welcome_tour_enabled);

        let _ = fs::remove_dir_all(&store.data_dir);
    }

    #[test]
    fn welcome_tour_sanitize_version_clamps_absurd_values() {
        // u32 in JSON can't be negative, but a hand-edited config with a
        // signed integer that serde coerces to a huge u32 should be
        // clamped to 0 rather than kept as-is.
        let mut settings = default_settings();
        settings.welcome_tour_version = 999; // normal bump — accepted
        assert_eq!(settings.clone().sanitized().welcome_tour_version, 999);

        // Absurdly large (simulating a negative i32 that wrapped) → clamped.
        settings.welcome_tour_version = 100_000;
        assert_eq!(settings.sanitized().welcome_tour_version, 0);
    }
}
