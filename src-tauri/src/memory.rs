//! Jerry's persistent memory store — `memories.jr`.
//!
//! One encrypted file at the data-dir root (`<data_dir>/memories.jr`), using
//! the exact Keystone v1 envelope conversations use — the same `JKST` magic,
//! the same five roles (Role 2, per-file key derived from the file's own
//! random UUID v4), the same Role 4 padding — with two deliberate upgrades:
//! the 21-byte header is passed as the AEAD associated data (see
//! `crypto::encrypt_envelope`), and every write is a temp file + `rename`,
//! so a crash can never leave a half-written memory file behind.
//!
//! PAYLOAD (inside the encrypted envelope)
//! =======================================
//! ```json
//! {
//!   "version": 1,
//!   "created_at_ms": 0,
//!   "updated_at_ms": 0,
//!   "entries": [ { "id": "…", "text": "…", "tags": ["…"], … } ]
//! }
//! ```
//!
//! INDEXING
//! ========
//! The payload's `entries` array is the source of truth; the in-memory
//! `MemoryIndex` (by id, by tag, and the active/superseded partitions) is
//! rebuilt from it after every mutation. Nothing index-like is duplicated
//! on disk — the file stays the single authoritative copy. At the entry
//! cap (10,000) a rebuild is microseconds.
//!
//! EMBEDDINGS / RAG SEAM
//! =====================
//! Embeddings are DERIVED data, never persisted by v1: an index can be
//! rebuilt from the text entries at any time, so storing vectors would
//! only couple the file format to a specific model (and bloat it ~6 KB per
//! entry) for no benefit until a local embedder is chosen. Instead:
//!   * entries may carry a reserved, optional `embedding` block
//!     (`{ model, dim, vector }`) that round-trips untouched — a future
//!     writer can opt into in-payload vectors with no format change;
//!   * recall scoring lives behind one function (`score_entry`), so a
//!     cosine term can be blended in next to the lexical one;
//!   * the chat injection (`recall_for_prompt`) already funnels through
//!     `search`, so RAG plugs into a single place.
//!
//! LIFECYCLE (the anti-stale contract)
//! ===================================
//!   * `active`     — returned by search/recall; shown by default.
//!   * `superseded` — kept for audit, never returned by recall; linked to
//!     the entry that replaced it (`superseded_by`).
//!   * `delete`     — hard removal (forget).
//!   * `supersede`  — adds a replacement entry, marks the old one
//!     superseded and links the two.
//!   * `purge`      — hard-deletes every superseded entry.
//!
//! Duplicate texts are refused at insertion so Jerry can't accumulate
//! near-identical stale facts; updates and supersedes keep `updated_at_ms`
//! current so the freshest phrasing always wins ties in recall.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::crypto::{decrypt_envelope, encrypt_envelope, CryptoError, MasterKey};
use crate::store::now_ms;

/// The memory file, at the data-dir root next to `config.json`.
const MEMORIES_FILE: &str = "memories.jr";
/// Payload schema version written by this build.
const PAYLOAD_VERSION: u32 = 1;
/// Longest a single memory may be (characters, not bytes — enforced on the
/// trimmed text before it is stored).
pub const MEMORY_TEXT_MAX: usize = 4000;
/// Hard ceiling on entries; well past any real personal-memory workload.
const MEMORY_ENTRIES_MAX: usize = 10_000;
/// Longest a single tag may be after normalization.
const TAG_MAX: usize = 64;
/// Most tags one entry may carry.
const TAGS_MAX: usize = 16;
/// Most hits a recall request returns by default.
pub const RECALL_DEFAULT_LIMIT: usize = 3;

/// How many query terms must hit before a memory is considered relevant.
const MIN_RECALL_SCORE: f32 = 1.0;

/// Reserved optional embedding block. v1 never writes one; it exists so a
/// future embedder can persist vectors inside the same encrypted payload
/// without a format change.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct EmbeddingBlock {
    /// Model identifier, e.g. "nomic-embed-text-v1.5".
    pub model: String,
    /// Vector dimension.
    pub dim: u32,
    /// The embedding itself.
    pub vector: Vec<f32>,
}

/// Lifecycle status of a memory entry.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemoryStatus {
    /// In force — eligible for recall.
    Active,
    /// Retired by a replacement — kept for audit, excluded from recall.
    Superseded,
}

/// One remembered fact.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct MemoryEntry {
    /// UUID v4, minted at creation.
    pub id: String,
    /// The fact, plain language (trimmed, at most [`MEMORY_TEXT_MAX`] chars).
    pub text: String,
    /// Free-form tags, normalized (trimmed, lowercased, deduped — see
    /// `normalize_tags`).
    #[serde(default)]
    pub tags: Vec<String>,
    /// Milliseconds since the Unix epoch.
    pub created_at_ms: u64,
    /// Milliseconds since the Unix epoch; bumped by every mutation.
    pub updated_at_ms: u64,
    /// Active or superseded.
    pub status: MemoryStatus,
    /// For superseded entries: the id of the entry that replaced them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// Reserved — see module docs. Never written by v1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<EmbeddingBlock>,
}

/// The versioned JSON document inside the encrypted envelope.
#[derive(Serialize, Deserialize, Clone)]
struct MemoriesPayload {
    version: u32,
    created_at_ms: u64,
    updated_at_ms: u64,
    entries: Vec<MemoryEntry>,
}

impl MemoriesPayload {
    fn empty() -> Self {
        Self {
            version: PAYLOAD_VERSION,
            created_at_ms: now_ms(),
            updated_at_ms: now_ms(),
            entries: Vec::new(),
        }
    }
}

/// A recall hit: the entry and the lexical relevance score.
#[derive(Serialize, Clone, Debug)]
pub struct MemoryHit {
    /// The matching memory.
    pub entry: MemoryEntry,
    /// Higher is better; only meaningful within one query.
    pub score: f32,
}

/// What the list command returns: entries plus per-status counts so the UI
/// can render badges without a second pass.
#[derive(Serialize, Clone, Debug)]
pub struct MemoryList {
    /// Active entries first, then superseded; each group newest-first.
    pub entries: Vec<MemoryEntry>,
    /// How many are active.
    pub active: u64,
    /// How many are superseded.
    pub superseded: u64,
}

/// In-memory index over the payload. Rebuilt after every mutation —
/// see the module docs for why nothing is index-persisted.
#[derive(Default)]
struct MemoryIndex {
    by_id: HashMap<String, usize>,
    by_tag: HashMap<String, HashSet<String>>,
    active: HashSet<String>,
    superseded: HashSet<String>,
}

impl MemoryIndex {
    fn build(entries: &[MemoryEntry]) -> Self {
        let mut index = Self::default();
        for (position, entry) in entries.iter().enumerate() {
            index.by_id.insert(entry.id.clone(), position);
            for tag in &entry.tags {
                index
                    .by_tag
                    .entry(tag.clone())
                    .or_default()
                    .insert(entry.id.clone());
            }
            match entry.status {
                MemoryStatus::Active => {
                    index.active.insert(entry.id.clone());
                }
                MemoryStatus::Superseded => {
                    index.superseded.insert(entry.id.clone());
                }
            }
        }
        index
    }

    fn position(&self, id: &str) -> Option<usize> {
        self.by_id.get(id).copied()
    }
}

/// A decrypted memory file plus its rebuilt index.
pub struct MemoryFile {
    payload: MemoriesPayload,
    index: MemoryIndex,
}

impl MemoryFile {
    fn from_payload(payload: MemoriesPayload) -> Self {
        let index = MemoryIndex::build(&payload.entries);
        Self { payload, index }
    }

    fn empty() -> Self {
        Self::from_payload(MemoriesPayload::empty())
    }

    /// All entries, active first then superseded, each newest-first.
    pub fn entries(&self) -> Vec<MemoryEntry> {
        let mut entries: Vec<_> = self.payload.entries.to_vec();
        entries.sort_by(|a, b| {
            status_rank(a.status)
                .cmp(&status_rank(b.status))
                .then(b.updated_at_ms.cmp(&a.updated_at_ms))
        });
        entries
    }

    /// Counts per status, for the UI's badges.
    pub fn counts(&self) -> (u64, u64) {
        (
            self.index.active.len() as u64,
            self.index.superseded.len() as u64,
        )
    }

    fn find(&self, id: &str) -> Option<&MemoryEntry> {
        self.index
            .position(id)
            .map(|position| &self.payload.entries[position])
    }

    /// Rebuild the index after a mutation. Single authority for index
    /// maintenance — ops never patch the index by hand.
    fn reindex(&mut self) {
        self.index = MemoryIndex::build(&self.payload.entries);
    }

    fn entry_count(&self) -> usize {
        self.payload.entries.len()
    }

    /// Add a fresh entry. `supersedes` links the new entry as the
    /// replacement for an existing ACTIVE entry and marks the old one
    /// superseded in the same write.
    fn add_entry(
        &mut self,
        text: String,
        tags: Vec<String>,
        supersedes: Option<&str>,
    ) -> Result<MemoryEntry, String> {
        if self.entry_count() >= MEMORY_ENTRIES_MAX {
            return Err("Jerry's memory is full — forget something and try again.".to_string());
        }
        let now = now_ms();
        let entry = MemoryEntry {
            id: Uuid::new_v4().to_string(),
            text,
            tags,
            created_at_ms: now,
            updated_at_ms: now,
            status: MemoryStatus::Active,
            superseded_by: None,
            embedding: None,
        };
        self.payload.entries.push(entry.clone());
        if let Some(old_id) = supersedes {
            self.mark_superseded(old_id, &entry.id)?;
        }
        self.reindex();
        Ok(entry)
    }

    /// Mark an active entry as superseded by `by_id`.
    fn mark_superseded(&mut self, old_id: &str, by_id: &str) -> Result<(), String> {
        let Some(position) = self.index.position(old_id) else {
            return Err("That memory could not be found.".to_string());
        };
        let entry = &mut self.payload.entries[position];
        if entry.status != MemoryStatus::Active {
            return Err("That memory was already replaced.".to_string());
        }
        entry.status = MemoryStatus::Superseded;
        entry.superseded_by = Some(by_id.to_string());
        entry.updated_at_ms = now_ms();
        Ok(())
    }
}

fn status_rank(status: MemoryStatus) -> u8 {
    match status {
        MemoryStatus::Active => 0,
        MemoryStatus::Superseded => 1,
    }
}

/// Normalize a tag list: trim, collapse inner whitespace, drop empties,
/// lowercase for stable matching, dedupe keeping first occurrence, cap at
/// [`TAGS_MAX`] tags of [`TAG_MAX`] chars.
pub fn normalize_tags(tags: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in tags {
        let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            continue;
        }
        let trimmed: String = collapsed.chars().take(TAG_MAX).collect();
        let lowered = trimmed.to_lowercase();
        if seen.insert(lowered.clone()) {
            out.push(lowered);
            if out.len() == TAGS_MAX {
                break;
            }
        }
    }
    out
}

/// Validate and normalize raw text; the stored form is trimmed.
pub fn normalize_text(text: &str) -> Result<String, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("A memory can't be empty.".to_string());
    }
    if trimmed.chars().count() > MEMORY_TEXT_MAX {
        return Err(format!(
            "That memory is too long — keep it under {MEMORY_TEXT_MAX} characters."
        ));
    }
    Ok(trimmed.to_string())
}

/// A case- and whitespace-insensitive comparison key for duplicate detection.
fn duplicate_key(text: &str) -> String {
    token_runs(text).join(" ")
}

/// Split text into lowercase alphanumeric runs — the unit both recall
/// scoring and duplicate keys reason over.
fn token_runs(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .collect()
}

/// Lexical relevance score of `entry` against the tokenized query.
/// Deterministic; the seam for a future cosine term.
fn score_entry(entry: &MemoryEntry, query_tokens: &[String]) -> f32 {
    if query_tokens.is_empty() {
        return 0.0;
    }
    let text_tokens = token_runs(&entry.text);
    let mut score = 0.0_f32;
    for token in query_tokens {
        let hits = text_tokens.iter().filter(|t| *t == token).count();
        score += (hits as f32).min(3.0);
        if entry
            .tags
            .iter()
            .any(|tag| tag == token || tag.split(' ').any(|part| part == token))
        {
            score += 2.0;
        }
    }
    score
}

/// Tokenize a recall query: lowercase alphanumeric runs, stop-words dropped.
fn tokenize(query: &str) -> Vec<String> {
    const STOP_WORDS: &[&str] = &[
        "the", "a", "an", "to", "of", "and", "or", "is", "are", "was", "were", "be", "been", "i",
        "me", "my", "you", "your", "it", "its", "that", "this", "for", "with", "on", "in", "at",
        "by", "from", "as", "do", "does", "did", "about", "what", "who",
    ];
    query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty() && !STOP_WORDS.contains(token))
        .map(str::to_string)
        .collect()
}

/// The memory store. Stateless — every operation decrypts, mutates, and
/// re-seals `memories.jr`. Callers hold the app's memory lock.
pub struct MemoryStore {
    data_dir: PathBuf,
}

impl MemoryStore {
    /// Bind to a data directory (the app's data dir root).
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    /// Where the file lives — public for tests and diagnostics.
    pub fn path(&self) -> PathBuf {
        self.data_dir.join(MEMORIES_FILE)
    }

    /// Load and decrypt the store, or an empty store when the file does
    /// not exist yet. Crypto and corruption errors are plain language.
    pub fn load(&self, master: &[u8; 32]) -> Result<MemoryFile, String> {
        let path = self.path();
        if !path.exists() {
            return Ok(MemoryFile::empty());
        }
        let bytes = fs::read(&path)
            .map_err(|error| format!("Jerry's memories couldn't be read: {error}"))?;
        let (_uuid, plain) =
            decrypt_envelope(&MasterKey::new(*master), &bytes).map_err(map_crypto_error)?;
        let payload: MemoriesPayload = serde_json::from_slice(&plain)
            .map_err(|_| "Jerry's memory file is damaged.".to_string())?;
        if payload.version != PAYLOAD_VERSION {
            return Err("Jerry's memory file came from a newer version of Jerry.".to_string());
        }
        Ok(MemoryFile::from_payload(payload))
    }

    /// Seal and atomically replace the store file.
    fn save(&self, master: &[u8; 32], file: &MemoryFile) -> Result<(), String> {
        let mut payload = file.payload.clone();
        payload.updated_at_ms = now_ms();
        let payload_bytes = serde_json::to_vec(&payload)
            .map_err(|error| format!("Jerry couldn't prepare his memories: {error}"))?;
        // A fresh random UUID v4 header on every write — see module docs.
        let uuid = Uuid::new_v4();
        let sealed = encrypt_envelope(&MasterKey::new(*master), &uuid, &payload_bytes)
            .map_err(|error| format!("Jerry couldn't save his memories: {error}"))?;
        write_atomic_private(&self.path(), &sealed)
    }

    /// Refuse a new entry whose text duplicates an existing ACTIVE memory.
    fn ensure_not_duplicate(
        entries: &[MemoryEntry],
        text: &str,
        except: Option<&str>,
    ) -> Result<(), String> {
        let key = duplicate_key(text);
        for entry in entries {
            if entry.status != MemoryStatus::Active {
                continue;
            }
            if Some(entry.id.as_str()) == except {
                continue;
            }
            if duplicate_key(&entry.text) == key {
                return Err("Jerry already remembers that.".to_string());
            }
        }
        Ok(())
    }

    /// Add a memory. Refuses empty/oversized text and duplicates of an
    /// existing active memory. `supersedes` marks the replaced memory
    /// superseded in the same write.
    pub fn add(
        &self,
        master: &[u8; 32],
        text: &str,
        tags: &[String],
        supersedes: Option<&str>,
    ) -> Result<MemoryEntry, String> {
        let text = normalize_text(text)?;
        let tags = normalize_tags(tags);
        let mut file = self.load(master)?;
        Self::ensure_not_duplicate(&file.payload.entries, &text, None)?;
        if let Some(old_id) = supersedes {
            // Fail before pushing the new entry if the target is unusable.
            match file.find(old_id) {
                Some(entry) if entry.status == MemoryStatus::Active => {}
                Some(_) => return Err("That memory was already replaced.".to_string()),
                None => return Err("That memory could not be found.".to_string()),
            }
        }
        let entry = file.add_entry(text, tags, supersedes)?;
        self.save(master, &file)?;
        Ok(entry)
    }

    /// Rewrite a memory's text and/or tags. The memory keeps its id,
    /// creation time and status; `updated_at_ms` moves to now.
    pub fn update(
        &self,
        master: &[u8; 32],
        id: &str,
        text: &str,
        tags: &[String],
    ) -> Result<MemoryEntry, String> {
        let text = normalize_text(text)?;
        let tags = normalize_tags(tags);
        let mut file = self.load(master)?;
        Self::ensure_not_duplicate(&file.payload.entries, &text, Some(id))?;
        let Some(position) = file.index.position(id) else {
            return Err("That memory could not be found.".to_string());
        };
        let entry = &mut file.payload.entries[position];
        if entry.status != MemoryStatus::Active {
            return Err(
                "That memory was already replaced — edit the newer one instead.".to_string(),
            );
        }
        entry.text = text;
        entry.tags = tags;
        entry.updated_at_ms = now_ms();
        let updated = entry.clone();
        file.reindex();
        self.save(master, &file)?;
        Ok(updated)
    }

    /// Hard-forget a memory. Removing a superseded entry is allowed too —
    /// it is the one way the audit trail shrinks besides `purge`.
    pub fn delete(&self, master: &[u8; 32], id: &str) -> Result<(), String> {
        let mut file = self.load(master)?;
        let Some(position) = file.index.position(id) else {
            return Err("That memory is already gone.".to_string());
        };
        file.payload.entries.remove(position);
        // A replacement may point at the removed entry; its pointer stays
        // informative only while the target exists — clear it.
        for entry in &mut file.payload.entries {
            if entry.superseded_by.as_deref() == Some(id) {
                entry.superseded_by = None;
            }
        }
        file.reindex();
        self.save(master, &file)
    }

    /// Supersede `old_id` with a new memory. The old entry becomes
    /// `superseded`, linked to the new one; the new entry is returned.
    pub fn supersede(
        &self,
        master: &[u8; 32],
        old_id: &str,
        new_text: &str,
        new_tags: &[String],
    ) -> Result<MemoryEntry, String> {
        self.add(master, new_text, new_tags, Some(old_id))
    }

    /// Everything, active first then superseded (each newest-first).
    pub fn list(&self, master: &[u8; 32]) -> Result<MemoryList, String> {
        let file = self.load(master)?;
        let (active, superseded) = file.counts();
        Ok(MemoryList {
            entries: file.entries(),
            active,
            superseded,
        })
    }

    /// Recall. Only ACTIVE memories are returned, ranked by the lexical
    /// score (see module docs); ties break toward the freshest memory.
    pub fn search(
        &self,
        master: &[u8; 32],
        query: &str,
        limit: usize,
    ) -> Result<Vec<MemoryHit>, String> {
        let limit = limit.clamp(1, 20);
        let tokens = tokenize(query);
        let file = self.load(master)?;
        let mut hits: Vec<MemoryHit> = file
            .payload
            .entries
            .iter()
            .filter(|entry| entry.status == MemoryStatus::Active)
            .map(|entry| MemoryHit {
                score: score_entry(entry, &tokens),
                entry: entry.clone(),
            })
            .filter(|hit| hit.score >= MIN_RECALL_SCORE)
            .collect();
        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.entry.updated_at_ms.cmp(&a.entry.updated_at_ms))
        });
        hits.truncate(limit);
        Ok(hits)
    }

    /// Drop every superseded entry. Returns how many were forgotten.
    pub fn purge_superseded(&self, master: &[u8; 32]) -> Result<u64, String> {
        let mut file = self.load(master)?;
        let before = file.payload.entries.len();
        file.payload
            .entries
            .retain(|entry| entry.status == MemoryStatus::Active);
        let purged = (before - file.payload.entries.len()) as u64;
        if purged > 0 {
            file.reindex();
            self.save(master, &file)?;
        }
        Ok(purged)
    }

    /// The context block for the chat prompt: up to `limit` recalled
    /// memories, plain language, one per line, each capped so a huge memory
    /// can't crowd out the conversation. `None` when nothing is relevant.
    pub fn recall_for_prompt(
        &self,
        master: &[u8; 32],
        query: &str,
        limit: usize,
    ) -> Result<Option<String>, String> {
        let hits = self.search(master, query, limit)?;
        if hits.is_empty() {
            return Ok(None);
        }
        const MAX_MEMORY_CHARS_IN_PROMPT: usize = 300;
        let mut block = String::from("Things Jerry remembers about the user:\n");
        for hit in &hits {
            let mut text: String = hit
                .entry
                .text
                .chars()
                .take(MAX_MEMORY_CHARS_IN_PROMPT)
                .collect();
            if hit.entry.text.chars().count() > MAX_MEMORY_CHARS_IN_PROMPT {
                text.push('…');
            }
            block.push_str("- ");
            block.push_str(&text);
            block.push('\n');
        }
        Ok(Some(block))
    }
}

/// Crypto errors carry precise causes; map them to plain language.
fn map_crypto_error(error: CryptoError) -> String {
    match error {
        CryptoError::LegacyFormat => {
            "Jerry's memory file was created with an older version of Jerry and can't be opened."
                .to_string()
        }
        CryptoError::Aead(_) | CryptoError::WrongPasscode => {
            "Jerry's memories can't be unlocked with this passcode.".to_string()
        }
        other => format!("Jerry's memories couldn't be opened: {other}"),
    }
}

/// Write `contents` to `path` via a temp file + rename, chmod 600.
fn write_atomic_private(path: &Path, contents: &[u8]) -> Result<(), String> {
    let tmp = path.with_file_name(format!(
        ".{}.tmp-{}-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("memories.jr"),
        std::process::id(),
        Uuid::new_v4()
    ));
    fs::write(&tmp, contents).map_err(|error| format!("Couldn't save to disk: {error}"))?;
    restrict(&tmp, 0o600);
    fs::rename(&tmp, path).map_err(|error| format!("Couldn't save memories: {error}"))?;
    restrict(path, 0o600);
    Ok(())
}

#[cfg(unix)]
fn restrict(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn restrict(_path: &Path, _mode: u32) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{setup_passcode, verify_passcode};

    fn temp_store(tag: &str) -> (PathBuf, [u8; 32]) {
        let dir = std::env::temp_dir().join(format!("jerry-memory-test-{tag}-{}", now_ms()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        setup_passcode(&dir, "1234").expect("sentinel");
        let master = verify_passcode(&dir, "1234").expect("verify").to_bytes();
        (dir, master)
    }

    fn add_sample(store: &MemoryStore, master: &[u8; 32]) {
        store
            .add(master, "The user's name is Parvaans.", &[], None)
            .expect("add 1");
        store
            .add(
                master,
                "Prefers dark mode and short answers.",
                &["preferences".into()],
                None,
            )
            .expect("add 2");
        store
            .add(
                master,
                "Works on the Jerry project in Rust.",
                &["projects".into(), "rust".into()],
                None,
            )
            .expect("add 3");
    }

    #[test]
    fn round_trip_through_disk_and_wrong_key_fails() {
        let (dir, master) = temp_store("roundtrip");
        let store = MemoryStore::new(dir.clone());
        add_sample(&store, &master);

        // Raw bytes on disk: Keystone magic, no plaintext.
        let raw = fs::read(store.path()).expect("read raw");
        assert_eq!(&raw[..4], b"JKST");
        assert_eq!(raw[4], 1);
        for needle in [
            b"Parvaans".as_slice(),
            b"dark mode".as_slice(),
            b"Jerry project".as_slice(),
        ] {
            assert!(
                !raw.windows(needle.len()).any(|w| w == needle),
                "plaintext leaked to disk"
            );
        }

        // A fresh store instance (new process simulation) reads it back.
        let reopened = MemoryStore::new(dir.clone());
        let list = reopened.list(&master).expect("list");
        assert_eq!(list.active, 3);
        assert_eq!(list.superseded, 0);
        assert_eq!(list.entries.len(), 3);
        assert_eq!(list.entries[0].status, MemoryStatus::Active);

        // A wrong master key cannot open it.
        let wrong = [0xABu8; 32];
        let error = reopened.list(&wrong).expect_err("wrong key must fail");
        assert_eq!(
            error,
            "Jerry's memories can't be unlocked with this passcode."
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tampered_file_and_legacy_file_fail_plainly() {
        let (dir, master) = temp_store("tamper");
        let store = MemoryStore::new(dir.clone());
        store
            .add(&master, "A secret worth keeping.", &[], None)
            .expect("add");
        let path = store.path();

        let mut raw = fs::read(&path).expect("read");
        let len = raw.len();
        raw[len / 2] ^= 0xFF; // inside the ciphertext
        fs::write(&path, &raw).expect("write tampered");
        let error = store.list(&master).expect_err("tampered file must fail");
        assert_eq!(
            error,
            "Jerry's memories can't be unlocked with this passcode."
        );

        fs::write(&path, b"NOT_JKST_LEGACY").expect("write legacy");
        let error = store.list(&master).expect_err("legacy file must fail");
        assert_eq!(
            error,
            "Jerry's memory file was created with an older version of Jerry and can't be opened."
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn damaged_payload_fails_plainly() {
        let (dir, master) = temp_store("damaged");
        let store = MemoryStore::new(dir.clone());
        // Seal garbage JSON as if it were a payload.
        let uuid = Uuid::new_v4();
        let sealed = encrypt_envelope(&MasterKey::new(master), &uuid, b"{not json").expect("seal");
        fs::write(store.path(), &sealed).expect("write");
        let error = store.list(&master).expect_err("damaged payload must fail");
        assert_eq!(error, "Jerry's memory file is damaged.");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_validates_text_and_rejects_duplicates() {
        let (dir, master) = temp_store("add");
        let store = MemoryStore::new(dir.clone());

        assert_eq!(
            store.add(&master, "   ", &[], None).unwrap_err(),
            "A memory can't be empty."
        );
        let long = "x".repeat(MEMORY_TEXT_MAX + 1);
        assert!(store
            .add(&master, &long, &[], None)
            .unwrap_err()
            .contains("too long"));

        store
            .add(&master, "The user likes tea.", &[], None)
            .expect("add");
        // Exact duplicate, different case/whitespace — refused.
        assert_eq!(
            store
                .add(&master, "The  user   likes TEA.", &[], None)
                .unwrap_err(),
            "Jerry already remembers that."
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_rewrites_text_and_tags_keeping_identity() {
        let (dir, master) = temp_store("update");
        let store = MemoryStore::new(dir.clone());
        let entry = store
            .add(&master, "Prefers tea.", &["drinks".into()], None)
            .expect("add");

        let updated = store
            .update(
                &master,
                &entry.id,
                "Prefers coffee now.",
                &["drinks".into(), "Updated Tag".into()],
            )
            .expect("update");
        assert_eq!(updated.id, entry.id);
        assert_eq!(updated.text, "Prefers coffee now.");
        assert_eq!(updated.tags, vec!["drinks", "updated tag"]);
        assert!(updated.updated_at_ms >= entry.updated_at_ms);

        // Update to duplicate of another memory is refused.
        let other = store
            .add(&master, "Works in Rust.", &[], None)
            .expect("add other");
        assert_eq!(
            store
                .update(&master, &other.id, "prefers COFFEE now.", &[])
                .unwrap_err(),
            "Jerry already remembers that."
        );
        // Unknown id.
        assert_eq!(
            store
                .update(&master, "no-such-id", "text", &[])
                .unwrap_err(),
            "That memory could not be found."
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn supersede_marks_old_and_links_both() {
        let (dir, master) = temp_store("supersede");
        let store = MemoryStore::new(dir.clone());
        let old = store
            .add(&master, "Lives in London.", &["location".into()], None)
            .expect("add");

        let new = store
            .supersede(&master, &old.id, "Lives in Berlin.", &["location".into()])
            .expect("supersede");
        assert_eq!(new.status, MemoryStatus::Active);

        let loaded = store.list(&master).expect("list");
        assert_eq!(loaded.active, 1);
        assert_eq!(loaded.superseded, 1);
        // Active first.
        assert_eq!(loaded.entries[0].id, new.id);
        let replaced = loaded
            .entries
            .iter()
            .find(|e| e.id == old.id)
            .expect("old present");
        assert_eq!(replaced.status, MemoryStatus::Superseded);
        assert_eq!(replaced.superseded_by.as_deref(), Some(new.id.as_str()));

        // Superseding again fails plainly.
        assert_eq!(
            store
                .supersede(&master, &old.id, "Lives in Paris.", &[])
                .unwrap_err(),
            "That memory was already replaced."
        );
        // Superseding an unknown id fails plainly.
        assert_eq!(
            store
                .supersede(&master, "nope", "Lives in Oslo.", &[])
                .unwrap_err(),
            "That memory could not be found."
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_removes_entries_and_clears_back_pointers() {
        let (dir, master) = temp_store("delete");
        let store = MemoryStore::new(dir.clone());
        let old = store
            .add(&master, "Drinks tea.", &[], None)
            .expect("add old");
        let new = store
            .supersede(&master, &old.id, "Drinks coffee.", &[])
            .expect("supersede");

        store.delete(&master, &old.id).expect("delete superseded");
        let loaded = store.load(&master).expect("load");
        let replacement = loaded.find(&new.id).expect("replacement kept");
        assert_eq!(
            replacement.superseded_by, None,
            "back pointer must not dangle"
        );

        assert_eq!(
            store.delete(&master, &old.id).unwrap_err(),
            "That memory is already gone."
        );
        store.delete(&master, &new.id).expect("delete active");
        assert_eq!(store.list(&master).expect("list").entries.len(), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_rejects_superseded_entries() {
        let (dir, master) = temp_store("updatesuperseded");
        let store = MemoryStore::new(dir.clone());
        let old = store.add(&master, "Uses VS Code.", &[], None).expect("add");
        let _new = store
            .supersede(&master, &old.id, "Uses Zed.", &[])
            .expect("supersede");
        assert_eq!(
            store
                .update(&master, &old.id, "Uses Emacs.", &[])
                .unwrap_err(),
            "That memory was already replaced — edit the newer one instead."
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_ranks_active_entries_only() {
        let (dir, master) = temp_store("search");
        let store = MemoryStore::new(dir.clone());
        store
            .add(&master, "The user's name is Parvaans.", &[], None)
            .expect("a");
        store
            .add(
                &master,
                "Parvaans prefers dark mode everywhere.",
                &["preferences".into()],
                None,
            )
            .expect("b");
        store
            .add(
                &master,
                "Rust is the user's favourite language.",
                &["rust".into()],
                None,
            )
            .expect("c");

        let hits = store
            .search(&master, "parvaans preferences", 10)
            .expect("search");
        assert!(!hits.is_empty());
        // The preferences memory (text hits + tag boost) outranks the plain one.
        assert_eq!(hits[0].entry.text, "Parvaans prefers dark mode everywhere.");
        // Active-only: supersede the a memory and it disappears from recall.
        let a = hits
            .iter()
            .find(|h| h.entry.text.contains("name is"))
            .map(|h| h.entry.id.clone())
            .unwrap();
        store
            .supersede(&master, &a, "The user's name is Parv.", &[])
            .expect("supersede");
        let hits = store.search(&master, "parvaans", 10).expect("search again");
        assert!(hits.iter().all(|h| h.entry.status == MemoryStatus::Active));

        // Limit respected; clamped to 1..=20.
        let hits = store.search(&master, "parvaans", 1).expect("limit 1");
        assert_eq!(hits.len(), 1);
        // Irrelevant query → nothing.
        assert!(store
            .search(&master, "zzzqqq xyzzy", 10)
            .expect("search none")
            .is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recall_for_prompt_formats_and_caps() {
        let (dir, master) = temp_store("recall");
        let store = MemoryStore::new(dir.clone());
        assert!(store
            .recall_for_prompt(&master, "anything", 3)
            .expect("empty")
            .is_none());

        let long = format!("The user likes {}.", "very ".repeat(200));
        store.add(&master, &long, &[], None).expect("add long");
        store
            .add(&master, "The user likes dark mode.", &[], None)
            .expect("add short");

        let block = store
            .recall_for_prompt(&master, "user likes", 3)
            .expect("recall")
            .expect("some");
        assert!(block.starts_with("Things Jerry remembers about the user:\n"));
        assert!(block.contains("- The user likes dark mode.\n"));
        assert!(block.contains('…'), "long memories are ellipsized");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn purge_superseded_hard_deletes_only_audit_trail() {
        let (dir, master) = temp_store("purge");
        let store = MemoryStore::new(dir.clone());
        let a = store
            .add(&master, "Lives in London.", &[], None)
            .expect("a");
        let b = store.add(&master, "Has a cat.", &[], None).expect("b");
        store
            .supersede(&master, &a.id, "Lives in Berlin.", &[])
            .expect("supersede a");
        store
            .supersede(&master, &b.id, "Has a dog.", &[])
            .expect("supersede b");

        assert_eq!(store.purge_superseded(&master).expect("purge"), 2);
        assert_eq!(store.purge_superseded(&master).expect("purge again"), 0);
        let list = store.list(&master).expect("list");
        assert_eq!(list.active, 2);
        assert_eq!(list.superseded, 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn index_is_consistent_after_every_operation() {
        let (dir, master) = temp_store("index");
        let store = MemoryStore::new(dir.clone());
        let first = store
            .add(&master, "Fact one.", &["alpha".into()], None)
            .expect("add 1");
        let second = store
            .add(&master, "Fact two.", &["beta".into(), "alpha".into()], None)
            .expect("add 2");
        store
            .supersede(&master, &first.id, "Fact one, revised.", &["alpha".into()])
            .expect("supersede");
        store.delete(&master, &second.id).expect("delete");

        let file = store.load(&master).expect("load");
        for (position, entry) in file.payload.entries.iter().enumerate() {
            assert_eq!(file.index.by_id.get(&entry.id), Some(&position));
            for tag in &entry.tags {
                assert!(file
                    .index
                    .by_tag
                    .get(tag)
                    .map(|set| set.contains(&entry.id))
                    .unwrap_or(false));
            }
            match entry.status {
                MemoryStatus::Active => assert!(file.index.active.contains(&entry.id)),
                MemoryStatus::Superseded => assert!(file.index.superseded.contains(&entry.id)),
            }
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn embedding_blocks_round_trip_untouched() {
        let (dir, master) = temp_store("embedding");
        // Hand-build a payload carrying a reserved embedding block.
        let block = EmbeddingBlock {
            model: "test-embed-v1".into(),
            dim: 3,
            vector: vec![0.1, 0.2, 0.3],
        };
        let entry = MemoryEntry {
            id: Uuid::new_v4().to_string(),
            text: "Has an embedding for later.".into(),
            tags: vec![],
            created_at_ms: now_ms(),
            updated_at_ms: now_ms(),
            status: MemoryStatus::Active,
            superseded_by: None,
            embedding: Some(block.clone()),
        };
        let file = MemoryFile::from_payload(MemoriesPayload {
            version: PAYLOAD_VERSION,
            created_at_ms: now_ms(),
            updated_at_ms: now_ms(),
            entries: vec![entry],
        });
        let store = MemoryStore::new(dir.clone());
        store.save(&master, &file).expect("save");
        let reloaded = store.load(&master).expect("load");
        assert_eq!(reloaded.payload.entries[0].embedding, Some(block));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_is_atomic_and_private() {
        let (dir, master) = temp_store("atomic");
        let store = MemoryStore::new(dir.clone());
        store
            .add(&master, "Written atomically.", &[], None)
            .expect("add");
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "atomic rename must not leave temp files"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.path())
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "memories.jr must be private");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tags_are_normalized_and_deduped() {
        assert_eq!(
            normalize_tags(&[
                "  Rust  Language ".to_string(),
                "rust language".to_string(), // dupes after lowercase + whitespace collapse
                "".to_string(),
                "   ".to_string(),
                "Work".to_string(),
            ]),
            vec!["rust language", "work"]
        );
        let many: Vec<String> = (0..30).map(|i| format!("tag{i}")).collect();
        assert_eq!(normalize_tags(&many).len(), TAGS_MAX);
        let long: String = "t".repeat(TAG_MAX * 3);
        assert_eq!(normalize_tags(&[long])[0].len(), TAG_MAX);
    }

    #[test]
    fn fresh_uuid_header_per_write() {
        let (dir, master) = temp_store("uuid");
        let store = MemoryStore::new(dir.clone());
        store.add(&master, "One.", &[], None).expect("add 1");
        let first = fs::read(store.path()).expect("read 1");
        store.add(&master, "Two.", &[], None).expect("add 2");
        let second = fs::read(store.path()).expect("read 2");
        assert_eq!(&first[..4], b"JKST");
        assert_eq!(&second[..4], b"JKST");
        assert_ne!(
            &first[5..21],
            &second[5..21],
            "each write carries a fresh random UUID v4 header"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_store_lists_nothing() {
        let (dir, master) = temp_store("empty");
        let store = MemoryStore::new(dir.clone());
        let list = store.list(&master).expect("list");
        assert_eq!(list.entries.len(), 0);
        assert_eq!(list.active, 0);
        assert_eq!(list.superseded, 0);
        let _ = fs::remove_dir_all(&dir);
    }
}
