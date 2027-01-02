//! Keystone v1 — Jerry's at-rest conversation encryption.
//!
//! Five-role key architecture: one master key (Argon2id from passcode) expanded
//! via HKDF-SHA256 into five purpose-specific roles. Each role governs one
//! stage of the encryption pipeline. No custom cipher constructions — only
//! standard, audited primitives: Argon2id, XChaCha20-Poly1305, HKDF-SHA256.
//!
//! FILE FORMAT — .jr v1
//! ======================
//! All fields little-endian unless noted.
//!   Offset  Size   Field
//!   ------  ----   -----
//!   0       4      magic: b"JKST" (ASCII)
//!   4       1      version: 0x01
//!   5       16     conv_uuid (UUID v4, raw bytes)
//!   21      24     nonce (random per write, XChaCha20-Poly1305)
//!   45      N      ciphertext (encrypted padded JSON)
//!   45+N    16     Poly1305 tag
//!   AAD = bytes [0..21] (magic + version + conv_uuid).
//!   (Bound as AEAD associated data by the envelope variant only; the
//!   conversation path documents it but does not yet pass it.)
//!
//! ENVELOPE VARIANT (`encrypt_envelope` / `decrypt_envelope`)
//! ==========================================================
//! Byte-identical layout, the same five roles (Role 2, with the file's own
//! random UUID v4 mixed into the HKDF info), the same Role 4 padding —
//! but the 21-byte header IS passed as the AEAD associated data, so the
//! magic/version/uuid are cryptographically bound to the ciphertext rather
//! than checked after the fact. Used by memories.jr.
//! (The conversation path predates the AAD binding and is untouched.)
//!
//! PLAINTEXT FORMAT (before encryption)
//! ====================================
//!   JSON || padding || padding_len_le_u32
//!   padding = random bytes (0..4096 from Role 4)
//!
//! SENTINEL FILE
//! =============
//!   Path: ~/.local/share/com.jerryai.jerry/.sentinel
//!   Contents:
//!     0   4    magic: b"KSEN"
//!     4   1    version: 0x02 (0x01 legacy: read + upgraded on unlock)
//!     5   32   install_salt (random, generated once at passcode setup)
//!     37  16   nonce
//!     53  16   tag
//!     69  ...  ciphertext of known plaintext b"jerry-sentinel-v1"
//!   Argon2id params appended: m_cost (u32), t_cost (u32), p_cost (u32)
//!
//! SENTINEL KEY (Keystone v1.1)
//! ============================
//! The sentinel is encrypted with a dedicated HKDF info string
//! ("jerry-keystone-v1:sentinel-key") instead of overloading Role 1 (Suite),
//! which exists to future-proof the cipher-suite selector. Files written by
//! Jerry <= 0.1.0 carry version 0x01 and are sealed with the legacy Role 1
//! key; the verifier accepts both, and transparently rewrites a legacy
//! sentinel to 0x02 on the next successful unlock (best effort — unlock
//! never fails over to this).
//!
//! HKDF INFO STRINGS (exact, versioned)
//! ====================================
//!   "jerry-keystone-v1:suite"              → Role 1 (suite version tag)
//!   "jerry-keystone-v1:conv-key" || uuid   → Role 2 (per-file AEAD key)
//!   "jerry-keystone-v1:padding-policy"     → Role 3 (padding bucket size selector)
//!   "jerry-keystone-v1:padding-volume"     → Role 4 (padding byte count 0..4096)
//!   "jerry-keystone-v1:kdf-cost"           → Role 5 (Argon2id cost calibration)
//!   "jerry-keystone-v1:sentinel-key"       → sentinel seal key (Keystone v1.1)

use std::io::{Read, Write};

use argon2::{
    password_hash::{rand_core::OsRng, PasswordHasher, SaltString},
    Algorithm, Argon2, Params, Version,
};
use chacha20poly1305::{
    aead::{Aead, AeadCore, KeyInit, OsRng as AeadOsRng},
    XChaCha20Poly1305, XNonce,
};
use hkdf::Hkdf;
use sha2::Sha256;
use uuid::Uuid;
use zeroize::{Zeroize, ZeroizeOnDrop};

// use crate::store::SENTINEL_FILE_NAME; // defined locally

/// Sentinel file name.
const SENTINEL_FILE_NAME: &str = ".sentinel";

/// Known plaintext for sentinel verification.
const SENTINEL_PLAINTEXT: &[u8] = b"jerry-sentinel-v1";

/// Sentinel format written by this build. 0x01 (the legacy format, sealed
/// with the Role 1 Suite key) is still accepted and transparently upgraded
/// to 0x02 on the next successful unlock.
const SENTINEL_VERSION: u8 = 0x02;
const SENTINEL_VERSION_LEGACY: u8 = 0x01;

/// The seal key for a sentinel of the given version.
fn sentinel_key(master: &MasterKey, version: u8) -> Result<[u8; 32], CryptoError> {
    match version {
        SENTINEL_VERSION => Ok(derive_role(master, Role::SentinelKey, None)),
        SENTINEL_VERSION_LEGACY => Ok(derive_role(master, Role::Suite, None)),
        other => Err(CryptoError::InvalidFormat(format!(
            "Unsupported sentinel version: {other}"
        ))),
    }
}

/// File format magic bytes.
const JKST_MAGIC: &[u8; 4] = b"JKST";
const KSEN_MAGIC: &[u8; 4] = b"KSEN";

/// Current file format version.
const FORMAT_VERSION: u8 = 0x01;

/// Header size: magic(4) + version(1) + uuid(16) = 21 bytes.
const HEADER_SIZE: usize = 21;

/// Nonce size for XChaCha20-Poly1305.
const NONCE_SIZE: usize = 24;

/// Tag size for Poly1305.
const TAG_SIZE: usize = 16;

/// Maximum padding bytes (Role 4 volume).
const MAX_PADDING: usize = 4096;

/// Argon2id calibration targets (milliseconds).
const CALIBRATE_MIN_MS: u64 = 300;
const CALIBRATE_MAX_MS: u64 = 600;

/// Initial Argon2id parameters for calibration.
const INIT_M_COST: u32 = 64 * 1024; // 64 MiB in KiB
const INIT_T_COST: u32 = 3;
const INIT_P_COST: u32 = 1;

/// Minimum/maximum memory cost for calibration (KiB).
const MIN_M_COST: u32 = 16 * 1024; // 16 MiB
const MAX_M_COST: u32 = 128 * 1024; // 128 MiB

/// Maximum time cost for calibration.
const MAX_T_COST: u32 = 10;

/// Crypto errors.
#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Hex decode error: {0}")]
    Hex(#[from] hex::FromHexError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Argon2 error: {0}")]
    Argon2(String),
    #[error("AEAD error: {0}")]
    Aead(String),
    #[error("UUID error: {0}")]
    Uuid(#[from] uuid::Error),
    #[error("Random error: {0}")]
    Random(#[from] getrandom::Error),
    #[error("Invalid key length: {0}")]
    InvalidKeyLength(#[from] sha2::digest::InvalidLength),
    #[error("Invalid format: {0}")]
    InvalidFormat(String),
    #[error("Wrong passcode")]
    WrongPasscode,
    #[error("Legacy format (pre-Keystone) — cannot decrypt")]
    LegacyFormat,
    #[error("Sentinel already exists")]
    SentinelExists,
    #[error("Sentinel not found")]
    SentinelNotFound,
}

/// Master key derived from passcode — zeroized on drop.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct MasterKey {
    bytes: [u8; 32],
}

impl MasterKey {
    /// Create a new master key from raw bytes.
    pub fn new(bytes: [u8; 32]) -> Self {
        Self { bytes }
    }

    /// Get the raw bytes for HKDF expansion.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.bytes
    }

    /// Copy the raw bytes (for returning from functions that need ownership).
    pub fn to_bytes(&self) -> [u8; 32] {
        self.bytes
    }
}

/// Key roles for HKDF expansion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Suite,
    ConvKey,
    /// Reserved by the Keystone v1 five-role architecture: a dedicated
    /// key for padding policy, derived only once padding policy becomes
    /// configurable. Kept so the role labels — and therefore every key
    /// ever derived from it — stay stable.
    #[allow(dead_code)]
    PaddingPolicy,
    PaddingVolume,
    /// Reserved alongside `PaddingPolicy` for the KDF cost parameters.
    #[allow(dead_code)]
    KdfCost,
    /// Keystone v1.1: dedicated seal key for the sentinel file, replacing
    /// the overloaded Role 1 (Suite) for that one job. Same HKDF-SHA256
    /// expansion, own info string — the five-role pipeline is unchanged.
    SentinelKey,
}

/// Sentinel file contents (Argon2id params + encrypted known plaintext).
/// The file itself is written and read as raw bytes by `create_sentinel`
/// and `verify_passcode`; this layout struct is kept for documentation.
#[derive(Zeroize, ZeroizeOnDrop)]
#[allow(dead_code)]
struct Sentinel {
    install_salt: [u8; 32],
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
}

/// Expand master key into a role-specific 32-byte key via HKDF-SHA256.
fn derive_role(master: &MasterKey, role: Role, uuid: Option<&Uuid>) -> [u8; 32] {
    let info = match role {
        Role::Suite => b"jerry-keystone-v1:suite".to_vec(),
        Role::ConvKey => {
            let mut info = b"jerry-keystone-v1:conv-key".to_vec();
            if let Some(uuid) = uuid {
                info.extend_from_slice(uuid.as_bytes());
            }
            info
        }
        Role::PaddingPolicy => b"jerry-keystone-v1:padding-policy".to_vec(),
        Role::PaddingVolume => b"jerry-keystone-v1:padding-volume".to_vec(),
        Role::KdfCost => b"jerry-keystone-v1:kdf-cost".to_vec(),
        Role::SentinelKey => b"jerry-keystone-v1:sentinel-key".to_vec(),
    };

    let hk = Hkdf::<Sha256>::new(None, master.as_bytes());
    let mut okm = [0u8; 32];
    hk.expand(&info, &mut okm).expect("HKDF expand cannot fail");
    okm
}

/// Generate random bytes from OS CSPRNG.
fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    getrandom::getrandom(&mut bytes).expect("OS RNG failure");
    bytes
}

/// Calibrate Argon2id parameters at first run to ~400ms.
fn calibrate_argon2() -> Result<(u32, u32, u32), CryptoError> {
    let mut m_cost = INIT_M_COST;
    let mut t_cost = INIT_T_COST;
    let p_cost = INIT_P_COST;

    let params = Params::new(m_cost, t_cost, p_cost, Some(32))
        .map_err(|e| CryptoError::Argon2(e.to_string()))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let salt = SaltString::generate(&mut OsRng);

    // Measure a single derivation.
    let start = std::time::Instant::now();
    let _ = argon2
        .hash_password(b"calibration", &salt)
        .map_err(|e| CryptoError::Argon2(e.to_string()))?;
    let mut elapsed_ms = start.elapsed().as_millis() as u64;

    // Adjust parameters to hit target range.
    if elapsed_ms < CALIBRATE_MIN_MS {
        // Increase time cost until we hit minimum or max.
        while elapsed_ms < CALIBRATE_MIN_MS && t_cost < MAX_T_COST {
            t_cost += 1;
            let params = Params::new(m_cost, t_cost, p_cost, Some(32))
                .map_err(|e| CryptoError::Argon2(e.to_string()))?;
            let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
            let start = std::time::Instant::now();
            let _ = argon2
                .hash_password(b"calibration", &salt)
                .map_err(|e| CryptoError::Argon2(e.to_string()))?;
            let new_elapsed = start.elapsed().as_millis() as u64;
            if new_elapsed <= elapsed_ms {
                break; // No improvement
            }
            elapsed_ms = new_elapsed;
        }
    } else if elapsed_ms > CALIBRATE_MAX_MS {
        // Decrease memory cost until we hit maximum or min.
        while elapsed_ms > CALIBRATE_MAX_MS && m_cost > MIN_M_COST {
            m_cost = m_cost.saturating_sub(8 * 1024); // 8 MiB steps
            let params = Params::new(m_cost, t_cost, p_cost, Some(32))
                .map_err(|e| CryptoError::Argon2(e.to_string()))?;
            let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
            let start = std::time::Instant::now();
            let _ = argon2
                .hash_password(b"calibration", &salt)
                .map_err(|e| CryptoError::Argon2(e.to_string()))?;
            elapsed_ms = start.elapsed().as_millis() as u64;
        }
    }

    // Calibration only ever lowers m_cost from INIT_M_COST; clamp anyway
    // so a calibrated value can never leave the documented bounds.
    let m_cost = m_cost.clamp(MIN_M_COST, MAX_M_COST);

    Ok((m_cost, t_cost, p_cost))
}

/// Build the sentinel file bytes for a given version. Shared by first-time
/// creation and the legacy-format upgrade so both paths seal identically.
fn build_sentinel(
    master: &MasterKey,
    version: u8,
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
    install_salt_str: &str,
) -> Result<Vec<u8>, CryptoError> {
    let nonce = XNonce::from(random_bytes::<NONCE_SIZE>());
    let key = sentinel_key(master, version)?;
    let cipher =
        XChaCha20Poly1305::new_from_slice(&key).map_err(|e| CryptoError::Aead(e.to_string()))?;

    let ciphertext = cipher
        .encrypt(&nonce, SENTINEL_PLAINTEXT)
        .map_err(|e| CryptoError::Aead(e.to_string()))?;

    // magic(4) + version(1) + salt_str_len(1) + salt_str + nonce(24) + tag(16) + ciphertext + params(12)
    let salt_bytes = install_salt_str.as_bytes();
    if salt_bytes.len() > 255 {
        return Err(CryptoError::InvalidFormat("Salt string too long".into()));
    }

    let mut out =
        Vec::with_capacity(4 + 1 + 1 + salt_bytes.len() + NONCE_SIZE + ciphertext.len() + 12);
    out.extend_from_slice(KSEN_MAGIC);
    out.push(version);
    out.push(salt_bytes.len() as u8);
    out.extend_from_slice(salt_bytes);
    out.extend_from_slice(nonce.as_ref());
    out.extend_from_slice(&ciphertext[ciphertext.len() - TAG_SIZE..]); // tag
    out.extend_from_slice(&ciphertext[..ciphertext.len() - TAG_SIZE]); // ciphertext
    out.extend_from_slice(&m_cost.to_le_bytes());
    out.extend_from_slice(&t_cost.to_le_bytes());
    out.extend_from_slice(&p_cost.to_le_bytes());

    Ok(out)
}

/// Write the sentinel with restrictive permissions via a temp file + rename.
fn write_sentinel_atomic(data_dir: &std::path::Path, bytes: &[u8]) -> Result<(), CryptoError> {
    let sentinel_path = data_dir.join(SENTINEL_FILE_NAME);
    let tmp_path = data_dir.join(format!(".sentinel.tmp-{}", std::process::id()));

    {
        let mut file = std::fs::File::create(&tmp_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
    }

    if let Err(e) = std::fs::rename(&tmp_path, &sentinel_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e.into());
    }
    Ok(())
}

/// Create the sentinel file at passcode setup.
fn create_sentinel(
    data_dir: &std::path::Path,
    master: &MasterKey,
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
    install_salt_str: &str,
) -> Result<(), CryptoError> {
    let sentinel_path = data_dir.join(SENTINEL_FILE_NAME);
    if sentinel_path.exists() {
        return Err(CryptoError::SentinelExists);
    }

    let bytes = build_sentinel(
        master,
        SENTINEL_VERSION,
        m_cost,
        t_cost,
        p_cost,
        install_salt_str,
    )?;
    write_sentinel_atomic(data_dir, &bytes)
}

/// Best-effort: rewrite a legacy (0x01) sentinel as 0x02 in place. Called
/// after a successful unlock; any failure is ignored — the legacy file
/// remains fully usable.
fn upgrade_sentinel_inplace(
    data_dir: &std::path::Path,
    master: &MasterKey,
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
    install_salt_str: &str,
) {
    let bytes = match build_sentinel(
        master,
        SENTINEL_VERSION,
        m_cost,
        t_cost,
        p_cost,
        install_salt_str,
    ) {
        Ok(b) => b,
        Err(_) => return,
    };
    let _ = write_sentinel_atomic(data_dir, &bytes);
}

/// Read and verify sentinel file, returning Argon2id params and install_salt.
/// Test-only: production verification reads the sentinel inline inside
/// `verify_passcode`; tests use this to assert the stored params persist.
#[cfg(test)]
fn read_sentinel(
    data_dir: &std::path::Path,
    master: &MasterKey,
) -> Result<(u32, u32, u32, String), CryptoError> {
    let sentinel_path = data_dir.join(SENTINEL_FILE_NAME);
    let mut file = std::fs::File::open(&sentinel_path)?;

    // Read magic + version.
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)?;
    if &magic != KSEN_MAGIC {
        return Err(CryptoError::InvalidFormat("Invalid sentinel magic".into()));
    }
    let mut version = [0u8; 1];
    file.read_exact(&mut version)?;
    if version[0] != SENTINEL_VERSION && version[0] != SENTINEL_VERSION_LEGACY {
        return Err(CryptoError::InvalidFormat(
            "Unsupported sentinel version".into(),
        ));
    }

    // Read salt string length (1 byte) and salt string.
    let mut salt_len = [0u8; 1];
    file.read_exact(&mut salt_len)?;
    let salt_len = salt_len[0] as usize;
    let mut salt_bytes = vec![0u8; salt_len];
    file.read_exact(&mut salt_bytes)?;
    let install_salt_str = String::from_utf8(salt_bytes)
        .map_err(|_| CryptoError::InvalidFormat("Invalid salt string encoding".into()))?;

    // Read nonce (24 bytes).
    let mut nonce_bytes = [0u8; NONCE_SIZE];
    file.read_exact(&mut nonce_bytes)?;
    let nonce = XNonce::from(nonce_bytes);

    // Read tag (16 bytes).
    let mut tag = [0u8; TAG_SIZE];
    file.read_exact(&mut tag)?;

    // Read ciphertext (rest of file minus 12 bytes for params).
    let mut ciphertext_with_tag = Vec::new();
    file.read_to_end(&mut ciphertext_with_tag)?;
    if ciphertext_with_tag.len() < 12 {
        return Err(CryptoError::InvalidFormat("Sentinel file truncated".into()));
    }
    let params_bytes = &ciphertext_with_tag[ciphertext_with_tag.len() - 12..];
    let ciphertext = &ciphertext_with_tag[..ciphertext_with_tag.len() - 12];

    // Reconstruct full ciphertext with tag for decryption.
    let mut full_ciphertext = Vec::with_capacity(ciphertext.len() + TAG_SIZE);
    full_ciphertext.extend_from_slice(ciphertext);
    full_ciphertext.extend_from_slice(&tag);

    // Decrypt with the key matching the stored version.
    let key = sentinel_key(master, version[0])?;
    let cipher =
        XChaCha20Poly1305::new_from_slice(&key).map_err(|e| CryptoError::Aead(e.to_string()))?;
    let plaintext = cipher
        .decrypt(&nonce, full_ciphertext.as_ref())
        .map_err(|e| CryptoError::Aead(e.to_string()))?;

    if plaintext != SENTINEL_PLAINTEXT {
        return Err(CryptoError::WrongPasscode);
    }

    // Parse Argon2id params.
    let m_cost = u32::from_le_bytes([
        params_bytes[0],
        params_bytes[1],
        params_bytes[2],
        params_bytes[3],
    ]);
    let t_cost = u32::from_le_bytes([
        params_bytes[4],
        params_bytes[5],
        params_bytes[6],
        params_bytes[7],
    ]);
    let p_cost = u32::from_le_bytes([
        params_bytes[8],
        params_bytes[9],
        params_bytes[10],
        params_bytes[11],
    ]);

    Ok((m_cost, t_cost, p_cost, install_salt_str))
}

/// Setup passcode: create sentinel with calibrated Argon2id params.
pub fn setup_passcode(data_dir: &std::path::Path, passcode: &str) -> Result<(), CryptoError> {
    // Calibrate Argon2id.
    let (m_cost, t_cost, p_cost) = calibrate_argon2()?;

    // Derive master key with calibrated params.
    let params = Params::new(m_cost, t_cost, p_cost, Some(32))
        .map_err(|e| CryptoError::Argon2(e.to_string()))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);

    // Generate install salt.
    let install_salt = SaltString::generate(&mut OsRng);

    // Derive master key.
    let mut master_bytes = [0u8; 32];
    argon2
        .hash_password_into(
            passcode.as_bytes(),
            install_salt.as_str().as_bytes(),
            &mut master_bytes,
        )
        .map_err(|e| CryptoError::Argon2(e.to_string()))?;
    let master = MasterKey::new(master_bytes);

    // Create sentinel.
    create_sentinel(
        data_dir,
        &master,
        m_cost,
        t_cost,
        p_cost,
        install_salt.as_str(),
    )?;

    Ok(())
}

/// Verify passcode: read sentinel, derive with stored params, verify tag.
pub fn verify_passcode(
    data_dir: &std::path::Path,
    passcode: &str,
) -> Result<MasterKey, CryptoError> {
    // Read sentinel header to get params, install_salt_str, and verify tag.
    let sentinel_path = data_dir.join(SENTINEL_FILE_NAME);
    if !sentinel_path.exists() {
        return Err(CryptoError::SentinelNotFound);
    }

    let mut file = std::fs::File::open(&sentinel_path)?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)?;
    if &magic != KSEN_MAGIC {
        return Err(CryptoError::InvalidFormat("Invalid sentinel magic".into()));
    }
    let mut version = [0u8; 1];
    file.read_exact(&mut version)?;
    if version[0] != SENTINEL_VERSION && version[0] != SENTINEL_VERSION_LEGACY {
        return Err(CryptoError::InvalidFormat(
            "Unsupported sentinel version".into(),
        ));
    }
    let sentinel_version = version[0];

    // Read salt string length (1 byte) and salt string.
    let mut salt_len = [0u8; 1];
    file.read_exact(&mut salt_len)?;
    let salt_len = salt_len[0] as usize;
    let mut salt_bytes = vec![0u8; salt_len];
    file.read_exact(&mut salt_bytes)?;
    let install_salt_str = String::from_utf8(salt_bytes)
        .map_err(|_| CryptoError::InvalidFormat("Invalid salt string encoding".into()))?;

    // Read nonce (24 bytes) and tag (16 bytes) only to advance the
    // reader to the trailing params: the tag check below re-reads the
    // whole file (see "Re-read the full file for verification").
    let mut nonce_bytes = [0u8; NONCE_SIZE];
    file.read_exact(&mut nonce_bytes)?;
    let mut tag = [0u8; TAG_SIZE];
    file.read_exact(&mut tag)?;

    // Read ciphertext (rest of file minus 12 bytes for params).
    let mut ciphertext_with_tag = Vec::new();
    file.read_to_end(&mut ciphertext_with_tag)?;
    if ciphertext_with_tag.len() < 12 {
        return Err(CryptoError::InvalidFormat("Sentinel file truncated".into()));
    }
    let params_bytes = &ciphertext_with_tag[ciphertext_with_tag.len() - 12..];

    // Parse Argon2id params.
    let m_cost = u32::from_le_bytes([
        params_bytes[0],
        params_bytes[1],
        params_bytes[2],
        params_bytes[3],
    ]);
    let t_cost = u32::from_le_bytes([
        params_bytes[4],
        params_bytes[5],
        params_bytes[6],
        params_bytes[7],
    ]);
    let p_cost = u32::from_le_bytes([
        params_bytes[8],
        params_bytes[9],
        params_bytes[10],
        params_bytes[11],
    ]);

    // Derive master key with these params.
    let params = Params::new(m_cost, t_cost, p_cost, Some(32))
        .map_err(|e| CryptoError::Argon2(e.to_string()))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);

    // Use the install_salt from the sentinel file.
    let salt_str = SaltString::from_b64(&install_salt_str)
        .map_err(|_| CryptoError::InvalidFormat("Invalid install salt format".into()))?;

    let mut master_bytes = [0u8; 32];
    argon2
        .hash_password_into(
            passcode.as_bytes(),
            salt_str.as_str().as_bytes(),
            &mut master_bytes,
        )
        .map_err(|e| CryptoError::Argon2(e.to_string()))?;
    let master = MasterKey::new(master_bytes);

    // Now fully verify the sentinel with this master key, using
    // the key that matches the stored sentinel version.
    let seal_key = sentinel_key(&master, sentinel_version)?;
    let cipher = XChaCha20Poly1305::new_from_slice(&seal_key)
        .map_err(|e| CryptoError::Aead(e.to_string()))?;

    // Re-read the full file for verification.
    let mut file = std::fs::File::open(&sentinel_path)?;
    let mut full_data = Vec::new();
    file.read_to_end(&mut full_data)?;

    // Parse new format: magic(4) + version(1) + salt_len(1) + salt_str + nonce(24) + tag(16) + ciphertext + params(12)
    if full_data.len() < 4 + 1 + 1 + 24 + 16 + 12 {
        return Err(CryptoError::InvalidFormat("Sentinel file too short".into()));
    }
    let salt_len = full_data[5] as usize;
    let header_size = 4 + 1 + 1 + salt_len; // magic + version + salt_len + salt_str
    if full_data.len() < header_size + 24 + 16 + 12 {
        return Err(CryptoError::InvalidFormat("Sentinel file too short".into()));
    }
    let nonce = XNonce::from_slice(&full_data[header_size..header_size + 24]);
    let tag = &full_data[header_size + 24..header_size + 24 + 16];
    let ciphertext = &full_data[header_size + 24 + 16..full_data.len() - 12];

    // Reconstruct for decryption.
    let mut full_ciphertext = Vec::with_capacity(ciphertext.len() + TAG_SIZE);
    full_ciphertext.extend_from_slice(ciphertext);
    full_ciphertext.extend_from_slice(tag);

    let plaintext = cipher
        .decrypt(nonce, full_ciphertext.as_ref())
        .map_err(|_| CryptoError::WrongPasscode)?;

    if plaintext != SENTINEL_PLAINTEXT {
        return Err(CryptoError::WrongPasscode);
    }

    // Transparently upgrade a legacy sentinel to the current format.
    // Best effort: the legacy file stays valid if this fails.
    if sentinel_version == SENTINEL_VERSION_LEGACY {
        upgrade_sentinel_inplace(data_dir, &master, m_cost, t_cost, p_cost, &install_salt_str);
    }

    Ok(master)
}

/// Pad, seal, and package a plaintext payload. `bind_header` selects
/// between the conversation encryption (header checked after the fact)
/// and the envelope variant (header passed as AEAD associated data).
fn seal_envelope(
    master: &MasterKey,
    uuid: &Uuid,
    json: &[u8],
    bind_header: bool,
) -> Result<Vec<u8>, CryptoError> {
    // Derive the per-file AEAD key (Role 2, uuid mixed into the HKDF info).
    let conv_key = derive_role(master, Role::ConvKey, Some(uuid));
    let cipher = XChaCha20Poly1305::new_from_slice(&conv_key)?;

    // Generate random nonce.
    let nonce = XChaCha20Poly1305::generate_nonce(&mut AeadOsRng);

    // Determine padding volume (Role 4): random 0..4096.
    let volume_key = derive_role(master, Role::PaddingVolume, Some(uuid));
    let volume = u32::from_le_bytes([volume_key[0], volume_key[1], volume_key[2], volume_key[3]])
        as usize
        % (MAX_PADDING + 1);

    // Generate padding.
    let mut padding = vec![0u8; volume];
    getrandom::getrandom(&mut padding)?;

    // Build plaintext: JSON || padding || padding_len_le_u32
    let mut plaintext = Vec::with_capacity(json.len() + volume + 4);
    plaintext.extend_from_slice(json);
    plaintext.extend_from_slice(&padding);
    plaintext.extend_from_slice(&(volume as u32).to_le_bytes());

    // Build the 21-byte header first: it is the AEAD associated data for
    // the envelope variant (and AAD only — conversation output is
    // byte-identical to before this refactor).
    let mut header = Vec::with_capacity(HEADER_SIZE);
    header.extend_from_slice(JKST_MAGIC);
    header.push(FORMAT_VERSION);
    header.extend_from_slice(uuid.as_bytes());

    // Encrypt.
    let ciphertext = if bind_header {
        cipher
            .encrypt(
                &nonce,
                chacha20poly1305::aead::Payload {
                    msg: plaintext.as_ref(),
                    aad: header.as_ref(),
                },
            )
            .map_err(|e| CryptoError::Aead(e.to_string()))?
    } else {
        cipher
            .encrypt(&nonce, plaintext.as_ref())
            .map_err(|e| CryptoError::Aead(e.to_string()))?
    };

    // File format: magic + version + uuid + nonce + ciphertext || tag
    let mut output = Vec::with_capacity(HEADER_SIZE + NONCE_SIZE + ciphertext.len());
    output.extend_from_slice(&header);
    output.extend_from_slice(nonce.as_ref());
    output.extend_from_slice(&ciphertext);

    Ok(output)
}

/// Encrypt a conversation payload.
pub fn encrypt_conversation(
    master: &MasterKey,
    uuid: &Uuid,
    json: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    seal_envelope(master, uuid, json, false)
}

/// Encrypt a payload with Keystone v1's envelope variant: identical bytes
/// on disk, but the header is bound as AEAD associated data. Used by
/// memories.jr; the conversation path stays on `encrypt_conversation`.
pub fn encrypt_envelope(
    master: &MasterKey,
    uuid: &Uuid,
    json: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    seal_envelope(master, uuid, json, true)
}

/// The split of an envelope into its parts, after the common checks.
type EnvelopeParts<'a> = (Uuid, &'a [u8], &'a [u8], &'a [u8]);

/// Split an envelope into (uuid, header, nonce, ciphertext) after the
/// common checks. `expected` pins the uuid for conversation files
/// (the file name and header must agree); the envelope variant passes
/// `None` and takes the uuid from the header itself.
fn split_envelope<'a>(
    data: &'a [u8],
    expected: Option<&Uuid>,
    too_short: &str,
) -> Result<EnvelopeParts<'a>, CryptoError> {
    // Check for legacy format (no JKST magic).
    if data.len() < 4 || &data[0..4] != JKST_MAGIC {
        return Err(CryptoError::LegacyFormat);
    }

    if data.len() < HEADER_SIZE + NONCE_SIZE + TAG_SIZE {
        return Err(CryptoError::InvalidFormat(too_short.into()));
    }

    // Parse header.
    let version = data[4];
    if version != FORMAT_VERSION {
        return Err(CryptoError::InvalidFormat(format!(
            "Unsupported version: {}",
            version
        )));
    }

    let file_uuid = Uuid::from_slice(&data[5..21])?;
    if let Some(expected) = expected {
        if file_uuid != *expected {
            return Err(CryptoError::InvalidFormat("UUID mismatch".into()));
        }
    }

    let header = &data[..HEADER_SIZE];
    let nonce = &data[HEADER_SIZE..HEADER_SIZE + NONCE_SIZE];
    let ciphertext = &data[HEADER_SIZE + NONCE_SIZE..];

    Ok((file_uuid, header, nonce, ciphertext))
}

/// Strip the padding from a successfully opened plaintext.
///
/// Bounds are checked strictly BEFORE any slicing: the 4-byte trailer must
/// exist, the decoded length must not exceed what the buffer can hold, and
/// it must respect the padding maximum. All arithmetic happens on usize
/// with explicit checks, so a hostile or corrupt length can never wrap.
fn strip_padding(plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let Some((without_len, len_bytes)) = plaintext.split_last_chunk::<4>() else {
        return Err(CryptoError::InvalidFormat(
            "Decrypted plaintext too short".into(),
        ));
    };
    let padding_len = u32::from_le_bytes(*len_bytes) as usize;

    if padding_len > MAX_PADDING {
        return Err(CryptoError::InvalidFormat(
            "Padding length exceeds maximum".into(),
        ));
    }
    if padding_len > without_len.len() {
        return Err(CryptoError::InvalidFormat("Invalid padding length".into()));
    }

    let json_len = without_len.len() - padding_len;
    Ok(without_len[..json_len].to_vec())
}

/// Decrypt an envelope produced by `seal_envelope`.
fn open_envelope(
    master: &MasterKey,
    data: &[u8],
    expected: Option<&Uuid>,
    bind_header: bool,
    too_short: &str,
) -> Result<(Uuid, Vec<u8>), CryptoError> {
    let (file_uuid, header, nonce, ciphertext) = split_envelope(data, expected, too_short)?;

    // Derive the per-file AEAD key (Role 2, uuid mixed into the HKDF info).
    let conv_key = derive_role(master, Role::ConvKey, Some(&file_uuid));
    let cipher = XChaCha20Poly1305::new_from_slice(&conv_key)
        .map_err(|e| CryptoError::Aead(e.to_string()))?;

    let nonce = XNonce::from_slice(nonce);

    // Decrypt.
    let plaintext = if bind_header {
        cipher
            .decrypt(
                nonce,
                chacha20poly1305::aead::Payload {
                    msg: ciphertext,
                    aad: header,
                },
            )
            .map_err(|e| CryptoError::Aead(e.to_string()))?
    } else {
        cipher
            .decrypt(nonce, ciphertext)
            .map_err(|e| CryptoError::Aead(e.to_string()))?
    };

    Ok((file_uuid, strip_padding(&plaintext)?))
}

/// Decrypt a conversation payload.
pub fn decrypt_conversation(
    master: &MasterKey,
    uuid: &Uuid,
    data: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let (_, json) = open_envelope(
        master,
        data,
        Some(uuid),
        false,
        "Conversation file too short",
    )?;
    Ok(json)
}

/// Decrypt a payload produced by `encrypt_envelope`: the uuid is read
/// from the file's own header (the caller does not need to know it), and
/// the header is required to verify the AEAD tag.
pub fn decrypt_envelope(master: &MasterKey, data: &[u8]) -> Result<(Uuid, Vec<u8>), CryptoError> {
    open_envelope(master, data, None, true, "Memories file too short")
}

/// Derive a role key — test-only accessor used by the key-separation test.
#[cfg(test)]
pub fn derive_role_key(master: &MasterKey, role: Role, uuid: Option<&Uuid>) -> [u8; 32] {
    derive_role(master, role, uuid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn roundtrip_encrypt_decrypt_small() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "test-passcode").unwrap();
        let master = verify_passcode(dir.path(), "test-passcode").unwrap();

        let uuid = Uuid::new_v4();
        let json = br#"{"role":"user","content":"hello"}"#;

        let encrypted = encrypt_conversation(&master, &uuid, json).unwrap();
        let decrypted = decrypt_conversation(&master, &uuid, &encrypted).unwrap();

        assert_eq!(decrypted, json);
    }

    #[test]
    fn roundtrip_encrypt_decrypt_large() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "test-passcode").unwrap();
        let master = verify_passcode(dir.path(), "test-passcode").unwrap();

        let uuid = Uuid::new_v4();
        let json = vec![b'x'; 100_000]; // 100 KiB

        let encrypted = encrypt_conversation(&master, &uuid, &json).unwrap();
        let decrypted = decrypt_conversation(&master, &uuid, &encrypted).unwrap();

        assert_eq!(decrypted, json);
    }

    #[test]
    fn wrong_passcode_fails() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "correct-passcode").unwrap();

        let result = verify_passcode(dir.path(), "wrong-passcode");
        assert!(matches!(result, Err(CryptoError::WrongPasscode)));
    }

    #[test]
    fn tamper_header_fails() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "test-passcode").unwrap();
        let master = verify_passcode(dir.path(), "test-passcode").unwrap();

        let uuid = Uuid::new_v4();
        let json = br#"{"test":true}"#;

        let mut encrypted = encrypt_conversation(&master, &uuid, json).unwrap();

        // Flip a byte in the conv_uuid (offset 5).
        encrypted[5] ^= 0xFF;

        let result = decrypt_conversation(&master, &uuid, &encrypted);
        assert!(matches!(result, Err(CryptoError::InvalidFormat(_))));
    }

    #[test]
    fn tamper_ciphertext_fails() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "test-passcode").unwrap();
        let master = verify_passcode(dir.path(), "test-passcode").unwrap();

        let uuid = Uuid::new_v4();
        let json = br#"{"test":true}"#;

        let mut encrypted = encrypt_conversation(&master, &uuid, json).unwrap();

        // Flip a byte in the ciphertext (after header + nonce = 45).
        if encrypted.len() > 45 {
            encrypted[45] ^= 0xFF;
        }

        let result = decrypt_conversation(&master, &uuid, &encrypted);
        assert!(matches!(result, Err(CryptoError::Aead(_))));
    }

    #[test]
    fn tamper_tag_fails() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "test-passcode").unwrap();
        let master = verify_passcode(dir.path(), "test-passcode").unwrap();

        let uuid = Uuid::new_v4();
        let json = br#"{"test":true}"#;

        let mut encrypted = encrypt_conversation(&master, &uuid, json).unwrap();

        // Flip a byte in the tag (last 16 bytes).
        let tag_start = encrypted.len() - TAG_SIZE;
        encrypted[tag_start] ^= 0xFF;

        let result = decrypt_conversation(&master, &uuid, &encrypted);
        assert!(matches!(result, Err(CryptoError::Aead(_))));
    }

    #[test]
    fn different_uuid_different_ciphertext() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "test-passcode").unwrap();
        let master = verify_passcode(dir.path(), "test-passcode").unwrap();

        let uuid_a = Uuid::new_v4();
        let uuid_b = Uuid::new_v4();
        let json = br#"{"same":true}"#;

        let encrypted_a = encrypt_conversation(&master, &uuid_a, json).unwrap();
        let encrypted_b = encrypt_conversation(&master, &uuid_b, json).unwrap();

        // Ciphertexts should differ (Role 2 separation).
        assert_ne!(encrypted_a, encrypted_b);
    }

    #[test]
    fn padding_is_stripped() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "test-passcode").unwrap();
        let master = verify_passcode(dir.path(), "test-passcode").unwrap();

        // Test various plaintext lengths around padding boundaries.
        for len in [0, 1, 10, 100, 1000, 4095, 4096, 4097, 8192, 10000] {
            let uuid = Uuid::new_v4();
            let json = vec![b'x'; len];

            let encrypted = encrypt_conversation(&master, &uuid, &json).unwrap();
            let decrypted = decrypt_conversation(&master, &uuid, &encrypted).unwrap();

            assert_eq!(decrypted, json, "Failed at length {}", len);
        }
    }

    #[test]
    fn sentinel_wrong_passcode() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "correct").unwrap();

        let result = verify_passcode(dir.path(), "wrong");
        assert!(matches!(result, Err(CryptoError::WrongPasscode)));
    }

    #[test]
    fn sentinel_re_setup_fails() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "pass").unwrap();

        let result = setup_passcode(dir.path(), "pass");
        assert!(matches!(result, Err(CryptoError::SentinelExists)));
    }

    #[test]
    fn sentinel_params_persisted() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "test-passcode").unwrap();
        let master = verify_passcode(dir.path(), "test-passcode").unwrap();

        let (m_cost, t_cost, p_cost, _salt) = read_sentinel(dir.path(), &master).unwrap();

        // Params should be within calibrated bounds.
        assert!((MIN_M_COST..=MAX_M_COST).contains(&m_cost));
        assert!((INIT_T_COST..=MAX_T_COST).contains(&t_cost));
        assert_eq!(p_cost, INIT_P_COST);
    }

    #[test]
    fn role_separation() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "test-passcode").unwrap();
        let master = verify_passcode(dir.path(), "test-passcode").unwrap();

        let uuid_a = Uuid::new_v4();
        let uuid_b = Uuid::new_v4();

        let key_a = derive_role_key(&master, Role::ConvKey, Some(&uuid_a));
        let key_b = derive_role_key(&master, Role::ConvKey, Some(&uuid_b));

        assert_ne!(key_a, key_b, "ConvKey for different UUIDs must differ");
    }

    #[test]
    fn envelope_roundtrip_and_header_binding() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "test-passcode").unwrap();
        let master = verify_passcode(dir.path(), "test-passcode").unwrap();

        let uuid = Uuid::new_v4();
        let json = br#"{"entries":[{"id":"abc","text":"hello"}]}"#;

        let encrypted = encrypt_envelope(&master, &uuid, json).unwrap();
        // The file carries its own random uuid in the header, so the
        // decrypt side never needs to be told it out of band.
        let (opened_uuid, decrypted) = decrypt_envelope(&master, &encrypted).unwrap();
        assert_eq!(opened_uuid, uuid);
        assert_eq!(decrypted, json);

        // Tampering with the header (uuid byte) fails AEAD verification,
        // not just the after-the-fact checks — the header is the AAD.
        let mut tampered = encrypted.clone();
        tampered[5] ^= 0xFF;
        assert!(matches!(
            decrypt_envelope(&master, &tampered),
            Err(CryptoError::Aead(_))
        ));

        // Tampering with the version byte is refused before decryption.
        let mut bad_version = encrypted.clone();
        bad_version[4] = 0x7F;
        assert!(matches!(
            decrypt_envelope(&master, &bad_version),
            Err(CryptoError::InvalidFormat(_))
        ));
    }

    #[test]
    fn envelope_and_conversation_ciphertexts_are_not_interchangeable() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "test-passcode").unwrap();
        let master = verify_passcode(dir.path(), "test-passcode").unwrap();

        let uuid = Uuid::new_v4();
        let json = br#"{"same":"bytes"}"#;

        let envelope = encrypt_envelope(&master, &uuid, json).unwrap();
        // A conversation decrypt of envelope bytes must fail (the envelope
        // was sealed with AAD; the conversation open passes none).
        assert!(matches!(
            decrypt_conversation(&master, &uuid, &envelope),
            Err(CryptoError::Aead(_))
        ));

        let conversation = encrypt_conversation(&master, &uuid, json).unwrap();
        // An envelope decrypt of conversation bytes must fail likewise.
        assert!(matches!(
            decrypt_envelope(&master, &conversation),
            Err(CryptoError::Aead(_))
        ));
    }

    #[test]
    fn legacy_file_detected() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "test-passcode").unwrap();
        let master = verify_passcode(dir.path(), "test-passcode").unwrap();

        // Create fake legacy data (no JKST magic).
        let legacy_data = b"NOT_JKST_MAGIC_LEGACY_FORMAT";
        let uuid = Uuid::new_v4();

        let result = decrypt_conversation(&master, &uuid, legacy_data);
        assert!(matches!(result, Err(CryptoError::LegacyFormat)));
    }
    fn write_legacy_sentinel(
        data_dir: &std::path::Path,
        passcode: &str,
        m_cost: u32,
        t_cost: u32,
        p_cost: u32,
    ) {
        // Seals a v1 (0x01) sentinel exactly the way Jerry <= 0.1.0 did:
        // Role 1 (Suite) key, same layout, params appended.
        let install_salt = SaltString::generate(&mut OsRng);
        let params = Params::new(m_cost, t_cost, p_cost, Some(32)).unwrap();
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let mut master_bytes = [0u8; 32];
        argon2
            .hash_password_into(
                passcode.as_bytes(),
                install_salt.as_str().as_bytes(),
                &mut master_bytes,
            )
            .unwrap();
        let master = MasterKey::new(master_bytes);

        let nonce = XNonce::from(random_bytes::<NONCE_SIZE>());
        let suite_key = derive_role(&master, Role::Suite, None);
        let cipher = XChaCha20Poly1305::new_from_slice(&suite_key).unwrap();
        let ciphertext = cipher.encrypt(&nonce, SENTINEL_PLAINTEXT).unwrap();

        let salt_str = install_salt.as_str();
        let salt_bytes = salt_str.as_bytes();
        assert!(salt_bytes.len() <= 255);

        let mut out =
            Vec::with_capacity(4 + 1 + 1 + salt_bytes.len() + NONCE_SIZE + ciphertext.len() + 12);
        out.extend_from_slice(KSEN_MAGIC);
        out.push(SENTINEL_VERSION_LEGACY);
        out.push(salt_bytes.len() as u8);
        out.extend_from_slice(salt_bytes);
        out.extend_from_slice(nonce.as_ref());
        out.extend_from_slice(&ciphertext[ciphertext.len() - TAG_SIZE..]);
        out.extend_from_slice(&ciphertext[..ciphertext.len() - TAG_SIZE]);
        out.extend_from_slice(&m_cost.to_le_bytes());
        out.extend_from_slice(&t_cost.to_le_bytes());
        out.extend_from_slice(&p_cost.to_le_bytes());

        std::fs::write(data_dir.join(SENTINEL_FILE_NAME), &out).unwrap();
    }

    #[test]
    fn legacy_sentinel_unlocks_and_is_upgraded_in_place() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        write_legacy_sentinel(dir.path(), "test-passcode", 8 * 1024, 1, 1);

        let before = std::fs::read(dir.path().join(SENTINEL_FILE_NAME)).unwrap();
        assert_eq!(before[4], SENTINEL_VERSION_LEGACY);

        // Unlock against the legacy file succeeds...
        let _ = verify_passcode(dir.path(), "test-passcode").unwrap();

        // ...and the file has been transparently rewritten to 0x02.
        let after = std::fs::read(dir.path().join(SENTINEL_FILE_NAME)).unwrap();
        assert_eq!(after[4], SENTINEL_VERSION);
        assert_ne!(before, after);

        // The upgraded file unlocks as the current version, and the
        // passcode survives the round trip into real encryption work.
        let master = verify_passcode(dir.path(), "test-passcode").unwrap();
        let uuid = Uuid::new_v4();
        let json = br#"{"after":"upgrade"}"#;
        let enc = encrypt_conversation(&master, &uuid, json).unwrap();
        assert_eq!(decrypt_conversation(&master, &uuid, &enc).unwrap(), json);
    }

    #[test]
    fn legacy_sentinel_wrong_passcode_fails_without_touching_the_file() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        write_legacy_sentinel(dir.path(), "right-passcode", 8 * 1024, 1, 1);
        let before = std::fs::read(dir.path().join(SENTINEL_FILE_NAME)).unwrap();

        assert!(matches!(
            verify_passcode(dir.path(), "wrong-passcode"),
            Err(CryptoError::WrongPasscode)
        ));

        let after = std::fs::read(dir.path().join(SENTINEL_FILE_NAME)).unwrap();
        assert_eq!(
            before, after,
            "a failed unlock must never rewrite the sentinel"
        );
    }

    #[test]
    fn new_sentinel_is_written_as_current_version() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "test-passcode").unwrap();

        let raw = std::fs::read(dir.path().join(SENTINEL_FILE_NAME)).unwrap();
        assert_eq!(raw[4], SENTINEL_VERSION);

        // params round-trip through the test-only reader.
        let master = verify_passcode(dir.path(), "test-passcode").unwrap();
        let (m, t, p, salt) = read_sentinel(dir.path(), &master).unwrap();
        assert!((MIN_M_COST..=MAX_M_COST).contains(&m));
        assert!((1..=MAX_T_COST).contains(&t));
        assert_eq!(p, INIT_P_COST);
        assert!(!salt.is_empty());
    }

    #[test]
    fn sentinel_with_unknown_version_is_rejected() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        write_legacy_sentinel(dir.path(), "test-passcode", 8 * 1024, 1, 1);
        let path = dir.path().join(SENTINEL_FILE_NAME);
        let mut raw = std::fs::read(&path).unwrap();
        raw[4] = 0x7F;
        std::fs::write(&path, &raw).unwrap();

        assert!(matches!(
            verify_passcode(dir.path(), "test-passcode"),
            Err(CryptoError::InvalidFormat(_))
        ));
    }

    #[test]
    fn strip_padding_rejects_hostile_lengths() {
        // u32::MAX trailer.
        let mut buf = vec![b'x'; 8];
        buf.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(strip_padding(&buf).is_err());

        // MAX_PADDING + 1 trailer (beyond the protocol maximum).
        let mut buf = vec![b'p'; MAX_PADDING + 8];
        buf.extend_from_slice(&((MAX_PADDING as u32) + 1).to_le_bytes());
        assert!(strip_padding(&buf).is_err());

        // Exact boundary: padding_len == payload bytes (empty JSON is legal).
        let mut buf = vec![b'p'; MAX_PADDING];
        buf.extend_from_slice(&(MAX_PADDING as u32).to_le_bytes());
        assert_eq!(strip_padding(&buf).unwrap(), Vec::<u8>::new());

        // One past: padding_len == payload + 1 → error.
        let mut buf = vec![b'p'; 4];
        buf.extend_from_slice(&5u32.to_le_bytes());
        assert!(strip_padding(&buf).is_err());

        // Truncated trailers → error, never a panic.
        assert!(strip_padding(&[]).is_err());
        assert!(strip_padding(&[1, 2, 3]).is_err());

        // Payload + padding + trailer round-trip through the parser.
        let mut buf = Vec::new();
        buf.extend_from_slice(&[1, 2]); // 2-byte payload
        buf.extend_from_slice(&[7, 7, 7]); // 3 bytes of padding
        buf.extend_from_slice(&3u32.to_le_bytes());
        assert_eq!(strip_padding(&buf).unwrap(), vec![1, 2]);
    }

    #[test]
    fn envelope_truncation_never_panics_and_always_errors() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "test-passcode").unwrap();
        let master = verify_passcode(dir.path(), "test-passcode").unwrap();

        let uuid = Uuid::new_v4();
        let json = br#"{"role":"user","content":"truncation sweep"}"#;

        let sealed = encrypt_envelope(&master, &uuid, json).unwrap();
        for cut in 0..sealed.len() {
            assert!(
                decrypt_envelope(&master, &sealed[..cut]).is_err(),
                "envelope prefix of {cut} bytes must fail, not open"
            );
        }

        let conv = encrypt_conversation(&master, &uuid, json).unwrap();
        for cut in 0..conv.len() {
            assert!(
                decrypt_conversation(&master, &uuid, &conv[..cut]).is_err(),
                "conversation prefix of {cut} bytes must fail, not open"
            );
        }
    }

    #[test]
    fn envelope_byte_flips_never_panic_and_always_error() {
        let dir = tempdir().unwrap();
        let _ = std::fs::remove_file(dir.path().join(SENTINEL_FILE_NAME));
        setup_passcode(dir.path(), "test-passcode").unwrap();
        let master = verify_passcode(dir.path(), "test-passcode").unwrap();

        let uuid = Uuid::new_v4();
        let json = br#"{"a":1}"#;

        let sealed = encrypt_envelope(&master, &uuid, json).unwrap();
        for i in 0..sealed.len() {
            let mut tampered = sealed.clone();
            tampered[i] ^= 0x01;
            assert!(
                decrypt_envelope(&master, &tampered).is_err(),
                "envelope byte flip at {i} must fail, not open"
            );
        }

        let conv = encrypt_conversation(&master, &uuid, json).unwrap();
        for i in 0..conv.len() {
            let mut tampered = conv.clone();
            tampered[i] ^= 0x01;
            assert!(
                decrypt_conversation(&master, &uuid, &tampered).is_err(),
                "conversation byte flip at {i} must fail, not open"
            );
        }
    }
}
