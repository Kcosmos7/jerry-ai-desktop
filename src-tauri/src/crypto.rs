//! Triple Weave — Jerry's proprietary at-rest conversation cipher.
//!
//! Three stacked layers, each keyed from the passcode-derived master key:
//!   1. Keystream chain    — a SHA-256 counter stream XORed over the bytes.
//!   2. Substitution weave — a 256-byte S-box generated per conversation.
//!   3. Sliding shift      — a position-dependent byte rotation.
//!
//! The layer order, subkey labels, and derivation chain are intentionally
//! undocumented outside this file. The master key is derived from the user's
//! passcode at unlock time and kept in memory only.

use sha2::{Digest, Sha256};

/// Plaintext prefix used to confirm that a conversation decrypted correctly.
pub const CANARY_CONVERSATION: &[u8] = b"JERRY-CONV-OK";
/// Plaintext prefix used to verify a passcode against the config file.
pub const CANARY_CONFIG: &[u8] = b"JERRY-CONFIG-OK";

const KDF_ITERATIONS: u32 = 120_000;

/// Derive the 32-byte master key from the user's passcode and the install salt.
pub fn derive_master_key(passcode: &str, salt: &[u8]) -> [u8; 32] {
    let mut key = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(passcode.as_bytes(), salt, KDF_ITERATIONS, &mut key);
    key
}

fn expand(master: &[u8; 32], context: &[u8], label: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(master);
    hasher.update(context);
    hasher.update(label);
    hasher.finalize().into()
}

fn keystream(master: &[u8; 32], context: &[u8], len: usize) -> Vec<u8> {
    let stream_key = expand(master, context, b"stream");
    let mut out = Vec::with_capacity(len + 32);
    let mut counter: u64 = 0;
    while out.len() < len {
        let mut hasher = Sha256::new();
        hasher.update(stream_key);
        hasher.update(counter.to_le_bytes());
        out.extend_from_slice(&hasher.finalize());
        counter += 1;
    }
    out.truncate(len);
    out
}

/// Small deterministic byte stream used only to shuffle the substitution box.
struct ByteRng {
    key: [u8; 32],
    counter: u64,
    buffer: Vec<u8>,
    position: usize,
}

impl ByteRng {
    fn new(key: [u8; 32]) -> Self {
        Self {
            key,
            counter: 0,
            buffer: Vec::new(),
            position: 0,
        }
    }

    fn next_byte(&mut self) -> u8 {
        if self.position >= self.buffer.len() {
            let mut hasher = Sha256::new();
            hasher.update(self.key);
            hasher.update(b"rng");
            hasher.update(self.counter.to_le_bytes());
            self.buffer = hasher.finalize().to_vec();
            self.position = 0;
            self.counter += 1;
        }
        let byte = self.buffer[self.position];
        self.position += 1;
        byte
    }

    fn next_u64(&mut self) -> u64 {
        let mut bytes = [0u8; 8];
        for slot in bytes.iter_mut() {
            *slot = self.next_byte();
        }
        u64::from_le_bytes(bytes)
    }
}

fn substitution_box(master: &[u8; 32], context: &[u8]) -> [u8; 256] {
    let mut permutation = [0u8; 256];
    for (index, slot) in permutation.iter_mut().enumerate() {
        *slot = index as u8;
    }
    let mut rng = ByteRng::new(expand(master, context, b"sbox"));
    for index in (1..256).rev() {
        let swap_with = (rng.next_u64() % (index as u64 + 1)) as usize;
        permutation.swap(index, swap_with);
    }
    permutation
}

fn sliding_key(master: &[u8; 32], context: &[u8]) -> u64 {
    let bytes = expand(master, context, b"slide");
    let mut first = [0u8; 8];
    first.copy_from_slice(&bytes[..8]);
    u64::from_le_bytes(first) | 1
}

fn shift_at(index: usize, slide: u64) -> u8 {
    ((index as u64).wrapping_mul(slide) % 256) as u8
}

/// Encrypt `plaintext` with the Triple Weave layers for the given context
/// (a conversation id, or the literal `b"config"` for the passcode canary).
pub fn weave_encrypt(master: &[u8; 32], context: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let stream = keystream(master, context, plaintext.len());
    let sbox = substitution_box(master, context);
    let slide = sliding_key(master, context);

    let mut out = Vec::with_capacity(plaintext.len());
    for (index, &byte) in plaintext.iter().enumerate() {
        let mixed = byte ^ stream[index];
        let substituted = sbox[mixed as usize];
        out.push(substituted.wrapping_add(shift_at(index, slide)));
    }
    out
}

/// Reverse [`weave_encrypt`]. Returns bytes unconditionally; callers verify
/// the canary prefix to detect a wrong key.
pub fn weave_decrypt(master: &[u8; 32], context: &[u8], ciphertext: &[u8]) -> Vec<u8> {
    let stream = keystream(master, context, ciphertext.len());
    let sbox = substitution_box(master, context);
    let mut inverse = [0u8; 256];
    for (index, &value) in sbox.iter().enumerate() {
        inverse[value as usize] = index as u8;
    }
    let slide = sliding_key(master, context);

    let mut out = Vec::with_capacity(ciphertext.len());
    for (index, &byte) in ciphertext.iter().enumerate() {
        let unshifted = byte.wrapping_sub(shift_at(index, slide));
        let restored = inverse[unshifted as usize];
        out.push(restored ^ stream[index]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> [u8; 32] {
        derive_master_key("correct horse battery staple", b"0123456789abcdef")
    }

    #[test]
    fn round_trips() {
        let master = key();
        let plaintext = "Hello Jerry — this lives only on this computer.".as_bytes();
        let encrypted = weave_encrypt(&master, b"conv-1", plaintext);
        assert_ne!(encrypted, plaintext);
        let decrypted = weave_decrypt(&master, b"conv-1", &encrypted);
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn contexts_are_isolated() {
        let master = key();
        let plaintext = b"same words";
        let a = weave_encrypt(&master, b"conv-a", plaintext);
        let b = weave_encrypt(&master, b"conv-b", plaintext);
        assert_ne!(a, b);
    }

    #[test]
    fn wrong_key_does_not_decode() {
        let master = key();
        let wrong = derive_master_key("wrong passcode", b"0123456789abcdef");
        let encrypted = weave_encrypt(&master, b"conv-1", CANARY_CONVERSATION);
        let decoded = weave_decrypt(&wrong, b"conv-1", &encrypted);
        assert_ne!(decoded, CANARY_CONVERSATION);
    }

    #[test]
    fn encryption_is_deterministic_for_same_inputs() {
        let master = key();
        let first = weave_encrypt(&master, b"conv", b"steady");
        let second = weave_encrypt(&master, b"conv", b"steady");
        assert_eq!(first, second);
    }
}
