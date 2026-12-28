# GPG Signing Key Management

> **Status (v0.1.0):** no signing key exists yet, so nothing below has been run. This is the
> procedure to follow when you create one — generate the key, back it up, put the private half
> in the `GPG_PRIVATE_KEY` / `GPG_PASSPHRASE` secrets and commit the public half as
> `jerry-ai-desktop.pub`. Until then releases ship unsigned and the release notes say so.

This document describes how to generate, store, rotate, and recover the GPG signing key used for Jerry AI Desktop's Arch packages and pacman repository database.

---

## Key Generation

### 1. Create a dedicated signing key

```bash
# Generate an Ed25519 key (modern, compact, secure)
gpg --full-generate-key
# Select: (9) ECC and ECC
# Select: (1) Curve 25519
# Key expires: 2y (or your preference)
# Real name: Jerry AI Desktop Release Key
# Email: releases@jerry-ai.example  # or your contact
# Passphrase: <strong, unique passphrase>
```

### 2. Export the public key

```bash
# Get the key ID (long format)
gpg --list-keys --with-colons | awk -F: '/^pub:/ {print $5}'

# Export public key (ASCII armored)
gpg --armor --export <KEY_ID> > jerry-ai-desktop.pub
```

### 3. Export the private key (for GitHub Secrets)

```bash
# Export private key (ASCII armored)
gpg --armor --export-secret-keys <KEY_ID> > jerry-ai-desktop.sec
```

---

## GitHub Secrets Configuration

Add the following secrets to the repository (Settings → Secrets and variables → Actions):

| Secret Name | Value | Notes |
|-------------|-------|-------|
| `GPG_PRIVATE_KEY` | Contents of `jerry-ai-desktop.sec` (full ASCII-armored private key) | **Never** commit this file |
| `GPG_PASSPHRASE` | The passphrase used during key generation | Use a password manager |

**Important**: These secrets are only accessible to workflows running on the `Kcosmos7/jerry-ai-desktop` repository. Fork PRs **cannot** access them.

---

## Key Rotation Procedure

### When to rotate

- Key expiration approaching (recommended: 2 years)
- Suspected compromise
- Team member with access leaves
- Annual security review

### Rotation steps

1. **Generate new key** (follow Key Generation steps above)
2. **Update GitHub Secrets**:
   - Replace `GPG_PRIVATE_KEY` with new private key
   - Replace `GPG_PASSPHRASE` with new passphrase
3. **Re-sign repository database**:
   - The next release will automatically use the new key
   - Old packages signed with previous key remain valid
4. **Communicate**:
   - Update any documentation referencing the key fingerprint
   - Notify users if they have the old public key pinned

### Revoking old key (if compromised)

```bash
# Generate revocation certificate
gpg --gen-revoke <OLD_KEY_ID> > revoke.asc

# Import and publish revocation
gpg --import revoke.asc
gpg --keyserver keys.openpgp.org --send-keys <OLD_KEY_ID>
```

---

## Recovery Procedure

### If GitHub Secrets are lost but local key exists

1. Re-export private key: `gpg --armor --export-secret-keys <KEY_ID>`
2. Re-add to GitHub Secrets
3. Next release works normally

### If private key is lost entirely

1. **Revoke the old key** (see above)
2. **Generate new key** (follow Key Generation)
3. **Update GitHub Secrets** with new key
4. **Re-sign all packages** in the repository:
   - This requires access to all historical `.pkg.tar.zst` files
   - Re-run `repo-add --sign` with new key
4. **Force-push** updated repo database to GitHub Releases
5. **Notify users** to update their pacman keyring

### If both GitHub Secrets and local key are lost

This is a catastrophic scenario. Recovery requires:
1. Revoke old key (if possible)
2. Generate new key
4. Rebuild all packages from source (source tarballs are in GitHub Releases)
5. Re-create repository database
6. Force-push to GitHub Releases
7. Users must re-add the repository with new key

**Prevention**: Store encrypted backup of private key in secure offline location (e.g., password manager with emergency access, hardware security module, or printed QR code in safe).

---

## Verification

### Verify a package signature

```bash
# Download package and signature
wget https://github.com/Kcosmos7/jerry-ai-desktop/releases/download/vX.Y.Z/jerry-ai-desktop-bin-X.Y.Z-1-x86_64.pkg.tar.zst
wget https://github.com/Kcosmos7/jerry-ai-desktop/releases/download/vX.Y.Z/jerry-ai-desktop-bin-X.Y.Z-1-x86_64.pkg.tar.zst.sig

# Verify
gpg --verify jerry-ai-desktop-bin-*.pkg.tar.zst.sig
```

Expected output:
```
gpg: Signature made <date>
gpg:                using EDDSA key <KEY_ID>
gpg: Good signature from "Jerry AI Desktop Release Key <releases@jerry-ai.example>"
```

### Verify repository database signature

```bash
wget https://github.com/Kcosmos7/jerry-ai-desktop/releases/download/vX.Y.Z/jerry-ai.db.tar.zst
wget https://github.com/Kcosmos7/jerry-ai-desktop/releases/download/vX.Y.Z/jerry-ai.db.tar.zst.sig

gpg --verify jerry-ai.db.tar.zst.sig
```

---

## Workflow Security Notes

### Fork PR Protection

- All jobs with `GPG_PRIVATE_KEY` / `GPG_PASSPHRASE` have condition:
  ```yaml
  if: github.repository == 'Kcosmos7/jerry-ai-desktop'
  ```
- Fork PRs run CI (tests, builds) but **cannot** access signing secrets
- Release workflow only triggers on tag push to main repo, not forks

### Secret Masking

- GPG key imported via `printf '%s' "$GPG_PRIVATE_KEY" | gpg --import` (no `echo` in logs)
- Passphrase passed via environment variable, never echoed
- GitHub Actions automatically masks secret values in logs

### Action Pinning

All third-party actions pinned to immutable commit SHAs:

| Action | SHA | Version |
|--------|-----|---------|
| actions/checkout | 11bd71901bbe5b1630ceea73d27597364c9af683 | v4.2.2 |
| actions/setup-node | 49933ea5288caeca8642d1e84afbd3f7d6820020 | v4.4.0 |
| dtolnay/rust-toolchain | 39008827e6b4319a349e9a42dfc90579dd25f1ca | stable |
| swatinem/rust-cache | d1527c8f67ef9af357290475d4af4b0fab8f12e0 | v2.9.3 |
| tauri-apps/tauri-action | 1deb371b0cd8bd54025b384f1cd735e725c4060f | v1.0.0 |
| actions/upload-artifact | 6f51ac03b9356f520e9adb1b1b7802705f340c2b | v4.5.0 |
| actions/download-artifact | d3f86a106a0bac45b974a628896c90dbdf5c8093 | v4 |
| softprops/action-gh-release | 23833f9b88143b5c03a806841fc0cf309b898ad3 | v3.x |
| peaceiris/actions-gh-pages | 373f7f263a76c20808c831209c920827a82a2847 | v3 |

---

## Emergency Contacts

- Repository owner: Kcosmos7
- Security issues: [GitHub Security Advisories](https://github.com/Kcosmos7/jerry-ai-desktop/security/advisories)

---

## Changelog

| Date | Change |
|------|--------|
| 2026-12-21 | Initial version |