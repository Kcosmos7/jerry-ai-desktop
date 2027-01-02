# Keystone v1.1 — Jerry's At-Rest Encryption Protocol

**Version:** 1.1  
**Status:** Implemented (Jerry 0.1.0)  
**Author:** Original five-role architecture concept by project author; cipher core built from standard primitives by design.

---

## Overview

Keystone v1 replaces the previous proprietary "Triple Weave" cipher with a protocol built entirely from standard, audited cryptographic primitives:

- **Argon2id** — passcode → master key derivation
- **XChaCha20-Poly1305** — authenticated encryption (AEAD)
- **HKDF-SHA256** — master key expansion into five purpose-specific roles (plus a dedicated sentinel seal key in v1.1)
- **OS CSPRNG** (`getrandom`) — all nonces, salts, padding bytes

No custom cipher constructions. No unaudited primitives. The five-role key architecture (the project's original design decision) is preserved but each role is mapped to a legitimate cryptographic home.

---

## Five-Role Key Architecture

One 256-bit master key (derived from the user's passcode via Argon2id) is expanded via HKDF-SHA256 into five purpose-specific roles. Roles do not overlap; each governs one stage of the encryption pipeline.

| Role | HKDF `info` String | Purpose | Output |
|------|-------------------|---------|--------|
| 1 — Suite/Version Selector | `jerry-keystone-v1:suite` | Cipher-suite version tag (currently always `v1`). Future-proofs cipher migration. | 1 byte (first byte of 32-byte OKM) |
| 2 — Per-Conversation Key | `jerry-keystone-v1:conv-key` \|\| `conv_uuid` | The actual XChaCha20-Poly1305 key for this conversation. One compromised `.jr` does not expose other conversations. | 32 bytes |
| 3 — Padding Policy Selector | `jerry-keystone-v1:padding-policy` | Selects padding bucket size (currently fixed 4 KiB buckets). Lives **outside** the AEAD envelope (plaintext padding, not ciphertext). | 32 bytes |
| 4 — Padding Volume | `jerry-keystone-v1:padding-volume` | How much decoy padding to add (currently random 0..4096 bytes appended to plaintext **before** encryption, so it's authenticated). | 4 bytes (first 4 bytes of OKM, interpreted as `u32` mod 4097) |
| 5 — KDF Work Factor / Calibration | `jerry-keystone-v1:kdf-cost` | Argon2id cost parameters, calibrated at first run to ~400 ms. Metadata-bearing, not directly key material. | 32 bytes |

All HKDF operations use SHA-256. Each role produces 32 bytes of output keying material (OKM); Roles 1 and 4 truncate as noted.

**Sentinel seal key (Keystone v1.1).** The sentinel is no longer encrypted with Role 1. A sixth HKDF info string — `jerry-keystone-v1:sentinel-key` — derives a dedicated 32-byte seal key used only for the sentinel. Role 1 (Suite) remains reserved for the cipher-suite selector and is unused elsewhere. The five-role architecture is unchanged; the sentinel key is a sentinel concern, not a pipeline role.

---

## File Format — `.jr` v1

All fields little-endian unless noted.

| Offset | Size | Field |
|--------|------|-------|
| 0      | 4    | magic: `b"JKST"` (ASCII) |
| 4      | 1    | version: `0x01` |
| 5      | 16   | `conv_uuid` (UUID v4, raw 16 bytes) |
| 21     | 24   | nonce (random per write, XChaCha20-Poly1305) |
| 45     | N    | ciphertext (encrypted padded JSON) |
| 45+N   | 16   | Poly1305 tag |

**AAD (Associated Data)** = bytes `[0..21]` — magic + version + `conv_uuid`.  
This binds the header so tampering with `uuid`/version is detected.

### Plaintext Format (before encryption)

```
JSON_bytes || padding || padding_len_le_u32
```

- `padding` = random bytes of length from Role 4 (0..4096)
- `padding_len_le_u32` = 4-byte little-endian length of the padding, so decryption can strip it exactly.

The padding is **authenticated** (inside the AEAD envelope) and serves as decoy traffic to obscure exact plaintext length.

---

## Sentinel File

**Path:** `~/.local/share/com.jerryai.jerry/.sentinel`

### Contents (binary)

| Offset | Size | Field |
|--------|------|-------|
| 0      | 4    | magic: `b"KSEN"` |
| 4      | 1    | version: `0x02` (`0x01` legacy — see Verification) |
| 5      | 1    | salt_str_len (1 byte, max 255) |
| 6      | L    | install_salt_str (UTF-8, the `SaltString` from `argon2::password_hash`) |
| 6+L    | 24   | nonce (random, XChaCha20-Poly1305) |
| 30+L   | 16   | tag (Poly1305) |
| 46+L   | ...  | ciphertext of known plaintext `b"jerry-sentinel-v1"` |
| ...    | 12   | Argon2id params: `m_cost` (u32), `t_cost` (u32), `p_cost` (u32), little-endian |

The Argon2id parameters used at setup are appended after the ciphertext+tag. This lets the KDF cost travel with the file across machines.

The sentinel is written via a temp file + rename with `0600` permissions, so a crash mid-write never leaves a half-written sentinel.

### Verification

1. Read sentinel, parse `install_salt_str`, `nonce`, `tag`, `ciphertext`, and Argon2id params.
2. Derive master key from passcode using the stored Argon2id params and `install_salt_str`.
3. Derive the seal key **matching the stored version byte**: `0x02` → HKDF info `jerry-keystone-v1:sentinel-key`; `0x01` (legacy, Jerry ≤ 0.1.0) → the legacy Role 1 (Suite) key. Decrypt the sentinel ciphertext with nonce+tag.
4. Verify decrypted plaintext equals `b"jerry-sentinel-v1"`.
5. Tag mismatch = wrong passcode. No password hash is stored anywhere.
6. On a successful unlock of a legacy (`0x01`) sentinel, Jerry transparently rewrites the file as `0x02` (same salt, params and passcode; fresh nonce) via temp file + rename. Best effort: any failure leaves the valid legacy file untouched, and unlock never fails because of this step.

---

## Argon2id Calibration (First Run Only)

At passcode setup (`setup_passcode`):

1. Start with `m_cost = 64 MiB` (65536 KiB), `t_cost = 3`, `p_cost = 1`.
2. Measure wall time for a single `hash_password` derivation.
3. If time < 300 ms: increase `t_cost` until ≥ 300 ms or `t_cost = 10`.
4. If time > 600 ms: decrease `m_cost` in 8 MiB steps until ≤ 600 ms or `m_cost = 16 MiB`.
5. Store final `(m_cost, t_cost, p_cost)` in the sentinel file.

On unlock: read parameters from sentinel, derive with those exact parameters. **Do NOT re-calibrate.**

---

## HKDF Info Strings (Exact, Versioned)

All strings are ASCII, no terminating nulls.

```
"jerry-keystone-v1:suite"                    → Role 1
"jerry-keystone-v1:conv-key" || conv_uuid    → Role 2
"jerry-keystone-v1:padding-policy"           → Role 3
"jerry-keystone-v1:padding-volume"           → Role 4
"jerry-keystone-v1:kdf-cost"                 → Role 5
"jerry-keystone-v1:sentinel-key"             → sentinel seal key (Keystone v1.1)
```

The `conv_uuid` in Role 2 is the raw 16-byte UUID (not string). This binds the per-conversation key to that specific conversation UUID.

---

## Threat Model

### What Keystone v1 Protects Against

1. **Offline disk theft** — `.jr` files and sentinel are encrypted; passcode required.
2. **Cross-conversation compromise** — Role 2 derives unique key per conversation UUID.
3. **Plaintext length leakage** — Role 4 adds random 0..4096 bytes padding (authenticated).
4. **Parameter tampering** — AAD binds header; sentinel stores KDF params with ciphertext.
5. **Weak passcode brute-force** — Argon2id calibrated to ~400 ms per guess.

### What Keystone v1 Does NOT Protect Against (Caveats)

1. **Weak passcode** — If the user chooses a guessable passcode, offline brute-force is possible (mitigated by Argon2id cost).
2. **Compromised OS / hardware** — If the machine is rooted or has a hardware keylogger, the passcode and master key in memory are exposed.
3. **Passcode holder coercion** — Anyone with the passcode can decrypt everything.
4. **File presence / metadata** — The existence of `.jr` files and their sizes/timestamps are not hidden (no deniable encryption).

---

## Migration Path

The file format includes a version byte (currently `0x01`). Future cipher suites (Keystone v2, v3, etc.) will:

1. Increment the version byte.
2. Use Role 1 (Suite selector) to signal the new cipher suite.
3. Keep the same header structure (magic + version + uuid + nonce) so parsers can detect version and dispatch to the correct decryptor.
4. Old versions remain decryptable by keeping the old code paths (or a migration tool).

**Legacy Triple Weave files (pre-Keystone)** lack the `JKST` magic and are detected on load. Jerry logs a one-time warning that legacy conversations can no longer be decrypted. No migration is attempted; legacy files are not deleted.

---

## Implementation Files

| File | Purpose |
|------|---------|
| `src-tauri/src/crypto.rs` | Keystone v1 implementation: `setup_passcode`, `verify_passcode`, `encrypt_conversation`, `decrypt_conversation`, `derive_role_key`, calibration, sentinel I/O, tests. |
| `src-tauri/src/store.rs` | Conversation storage: calls new crypto API; detects legacy files (missing `JKST` magic) and warns once. |
| `src-tauri/Cargo.toml` | Dependencies: `argon2`, `chacha20poly1305`, `hkdf`, `sha2`, `zeroize`, `getrandom`, `uuid`, `tempfile` (tests). |

---

## Test Coverage (22 tests in `crypto.rs`)

1. `roundtrip_encrypt_decrypt_small` — 100 bytes encrypt/decrypt.
2. `roundtrip_encrypt_decrypt_large` — 100 KiB.
3. `wrong_passcode_fails` — `verify_passcode` returns `WrongPasscode` for wrong passcode.
4. `tamper_header_fails` — flip byte in conv_uuid/version → decrypt fails.
5. `tamper_ciphertext_fails` — flip byte in ciphertext → decrypt fails.
6. `tamper_tag_fails` — flip byte in tag → decrypt fails.
7. `different_uuid_different_ciphertext` — same plaintext + same master key, different UUID → different ciphertext (Role 2 separation).
8. `padding_is_stripped` — plaintext lengths 0..4096+ all roundtrip cleanly.
9. `sentinel_wrong_passcode` — setup then verify with wrong passcode fails.
10. `sentinel_re_setup_fails` — setup twice returns `SentinelExists`.
11. `sentinel_params_persisted` — calibration params readable back.
12. `role_separation` — Role 2 for UUID A ≠ Role 2 for UUID B.
13. `legacy_file_detected` — data without `JKST` magic returns `LegacyFormat` error.
14. `envelope_roundtrip_and_header_binding` — envelope (AAD-bound) round trip; header tampering fails AEAD; bad version refused before decrypt.
15. `envelope_and_conversation_ciphertexts_are_not_interchangeable` — the two variants never cross-decrypt.
16. `legacy_sentinel_unlocks_and_is_upgraded_in_place` — a v1 sentinel unlocks and is rewritten as v2; the upgraded file unlocks.
17. `legacy_sentinel_wrong_passcode_fails_without_touching_the_file` — a failed unlock leaves the legacy sentinel byte-identical.
18. `new_sentinel_is_written_as_current_version` — `setup_passcode` writes 0x02; stored params read back.
19. `sentinel_with_unknown_version_is_rejected` — version 0x7F is refused.
20. `strip_padding_rejects_hostile_lengths` — `u32::MAX` trailer, `MAX_PADDING+1` trailer, exact boundary (empty JSON legal), one-past, truncated trailers.
21. `envelope_truncation_never_panics_and_always_errors` — every prefix of both variants errors; never a panic.
22. `envelope_byte_flips_never_panic_and_always_error` — every single-byte flip of both variants errors; never a panic.

All tests run under `cargo test` with no external dependencies.

---

## Verification Commands

```bash
cd src-tauri
cargo build          # clean build
cargo test --lib     # unit tests (crypto.rs: 22)
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
node --check web/app.js  # frontend JS syntax check
```

---

## Changelog

- **v1.1 (2027-01-02)** — Sentinel seal key separated from Role 1: new HKDF info `jerry-keystone-v1:sentinel-key`; new sentinels write version `0x02`; legacy `0x01` files still unlock and are transparently rewritten to `0x02` on the next successful unlock (best effort; the legacy file stays valid if the rewrite fails). Padding-strip bounds checks rewritten defensively (explicit `split_last_chunk` flow, no slicing before checks). New edge-case coverage: hostile padding lengths, full truncation sweeps and single-byte-flip sweeps over both decrypt variants. Sentinel writes are atomic (temp file + rename, `0600`). The five-role architecture, conversation/envelope envelope formats, and on-disk layouts are unchanged.
- **v1.0 (2026-12-22)** — Initial Keystone v1 implementation. Replaces Triple Weave. Legacy `.jr` files unreadable by design.