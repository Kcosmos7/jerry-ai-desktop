# Repository Setup — Maintainer Guide

> **Status (v0.1.0):** the signing steps in this document (GPG key, `GPG_PRIVATE_KEY` /
> `GPG_PASSPHRASE` secrets, `jerry-ai-desktop.pub` in the repo) have **not** been done — no
> key exists yet. Releases are therefore unsigned, install docs tell users so, and
> `SigLevel = Optional` is what makes the repository installable (pacman.conf(5): with
> `Optional`, absence of a signature is not an error). When you create
> and back up a key, walk this document end to end: it is the procedure for exactly that.

This document describes the GitHub repository configuration required for the Jerry AI Desktop release pipeline.

---

## Repository Settings

### General

| Setting | Value | Notes |
|---------|-------|-------|
| Repository name | `jerry-ai-desktop` | |
| Visibility | Public | Required for GitHub Pages |
| Default branch | `main` | Protected |
| Allow merge commits | ✅ | |
| Allow squash merging | ✅ | |
| Allow rebase merging | ❌ | |
| Auto-delete head branches | ✅ | |

### Branch Protection (main)

```bash
# Via GitHub UI: Settings → Branches → Add rule
# Branch name pattern: main
# Require:
#   - Pull request reviews: 1
#   - Status checks: ci-validation, rust-test, frontend, tauri-build, version-check
#   - Require branches to be up to date
#   - Include administrators
```

---

## GitHub Pages Configuration

Required for the update check endpoint (`version.json`).

### Setup

1. **Settings → Pages**
2. **Source**: Deploy from a branch
3. **Branch**: `gh-pages` / `/` (root)
4. **Save**

The `release.yml` workflow deploys `version.json` **and** the pacman
repository directory (`repo/`) to `gh-pages` via
`peaceiris/actions-gh-pages`, so one Pages site serves both the update
check and installs:

| Path on Pages | Purpose |
|---------------|---------|
| `version.json` | In-app update check (fetched by `check_update`) |
| `repo/` | Pacman repository: `jerry-ai.db(.tar.zst[.sig])`, `jerry-ai.files(.tar.zst[.sig])`, and every `.pkg.tar.zst` + `.sig` |

### Verify

After first successful release:
```
https://kcosmos7.github.io/jerry-ai-desktop/version.json
https://kcosmos7.github.io/jerry-ai-desktop/repo/jerry-ai.db
```

`version.json` should return:
```json
{
  "version": "1.2.3",
  "date": "2026-12-21T12:00:00Z",
  "notes_url": "https://github.com/Kcosmos7/jerry-ai-desktop/releases/tag/v1.2.3",
  "assets": {
    "arch": "https://kcosmos7.github.io/jerry-ai-desktop/repo/jerry-ai-desktop-bin-1.2.3-1-x86_64.pkg.tar.zst",
    "arch_sig": "https://kcosmos7.github.io/jerry-ai-desktop/repo/jerry-ai-desktop-bin-1.2.3-1-x86_64.pkg.tar.zst.sig"
  }
}
```

The `repo/` URL is what users put in `/etc/pacman.conf` — it is
**stable across releases** (no version segment), so `pacman -Syu`
picks up every new release without editing the config again. See
`docs/installation.md` for the exact block, including
`SigLevel = Optional`.

---

## GitHub Actions Secrets

Required for the release pipeline.

### Required Secrets (for signed releases)

| Secret Name | Value | How to Generate |
|-------------|-------|-----------------|
| `GPG_PRIVATE_KEY` | Full ASCII-armored private key | `gpg --armor --export-secret-keys <KEY_ID>` |
| `GPG_PASSPHRASE` | Key passphrase | From key generation |

### Adding Secrets

1. **Settings → Secrets and variables → Actions → New repository secret**
2. Add each secret exactly as named above
3. **Never** commit these to the repository

### Optional Secrets

| Secret | Purpose | Required |
|--------|---------|----------|
| `GPG_PRIVATE_KEY` | Package/repo signing | For signed releases only |
| `GPG_PASSPHRASE` | Key passphrase | For signed releases only |

> **Without these secrets**: CI still runs, packages build, but artifacts are **unsigned** with warnings. Releases publish successfully.

---

## GPG Signing Key Setup

### 1. Generate Dedicated Key

```bash
# On a secure, offline machine if possible
gpg --full-generate-key
# (9) ECC and ECC
# (1) Curve 25519
# Key expires: 2y
# Real name: Jerry AI Desktop Release Key
# Email: releases@jerry-ai.example
# Passphrase: <strong, unique>
```

### 2. Export Public Key

```bash
KEY_ID=$(gpg --list-keys --with-colons | awk -F: '/^pub:/ {print $5; exit}')
gpg --armor --export "$KEY_ID" > jerry-ai-desktop.pub
```

### 3. Export Private Key (for GitHub Secrets)

```bash
gpg --armor --export-secret-keys "$KEY_ID" > jerry-ai-desktop.sec
# Copy contents to GPG_PRIVATE_KEY secret
```

### 4. Add Public Key to Repo

```bash
cp jerry-ai-desktop.pub /path/to/repo/
git add jerry-ai-desktop.pub
git commit -m "docs: add GPG public key for package verification"
git push
```

### 5. Add Private Key to GitHub Secrets

Copy contents of `jerry-ai-desktop.sec` to `GPG_PRIVATE_KEY` secret.
Add passphrase to `GPG_PASSPHRASE` secret.

---

## Workflow Files Overview

### `.github/workflows/ci.yml`

Runs on: push to `main`/`release/**`, PR to `main`

Jobs:
- `frontend` — JS/CSS syntax, token compliance
- `rust-test` — fmt, clippy, unit tests, live tests (tags only)
- `tauri-build` — Matrix builds (Linux/macOS/Windows)
- `version-check` — tauri.conf.json == Cargo.toml

### `.github/workflows/release.yml`

Runs on: tag push `v*`, manual dispatch

Jobs (in order):
1. `ci-validation` — Reuses `ci.yml`
2. `tauri-bundles` — All platform bundles
3. `arch-package` — Arch `.pkg.tar.zst` (Docker chroot)
4. `arch-validate-sign` — Verify + GPG sign
5. `repo-db` — Signed pacman repo database
6. `version-json` — Update check endpoint
7. `publish-release` — GitHub Release + Pages deploy

---

## Required Permissions

| Workflow | Job | Permissions |
|----------|-----|-------------|
| CI | all | `contents: read` |
| Release | ci-validation | inherits CI |
| Release | tauri-bundles | `contents: read` |
| Release | arch-package | `contents: read` |
| Release | arch-validate-sign | `contents: read` |
| Release | repo-db | `contents: read` |
| Release | version-json | `contents: read` |
| Release | publish-release | `contents: write`, `pages: write`, `id-token: write` |

---

## Action Versions (Pinned)

All actions pinned to commit SHAs in workflows:

| Action | SHA | Version |
|--------|-----|---------|
| `actions/checkout` | `11bd71901bbe5b1630ceea73d27597364c9af683` | v4.2.2 |
| `actions/setup-node` | `49933ea5288caeca8642d1e84afbd3f7d6820020` | v4.4.0 |
| `dtolnay/rust-toolchain` | `39008827e6b4319a349e9a42dfc90579dd25f1ca` | stable |
| `swatinem/rust-cache` | `d1527c8f67ef9af357290475d4af4b0fab8f12e0` | v2.9.3 |
| `tauri-apps/tauri-action` | `1deb371b0cd8bd54025b384f1cd735e725c4060f` | v1.0.0 |
| `actions/upload-artifact` | `6f51ac03b9356f520e9adb1b1b7802705f340c2b` | v4.5.0 |
| `actions/download-artifact` | `d3f86a106a0bac45b974a628896c90dbdf5c8093` | v4 |
| `softprops/action-gh-release` | `23833f9b88143b5c03a806841fc0cf309b898ad3` | v3.x |
| `peaceiris/actions-gh-pages` | `373f7f263a76c20808c831209c920827a82a2847` | v3 |

---

## Testing the Pipeline

### Dry Run (without publishing)

```bash
# Trigger manual dispatch with a test version
gh workflow run release.yml -f version=0.0.0-test
```

### Verify Artifacts

After workflow completes:
1. Check **Actions → Release** for green checkmarks
2. Go to **Releases** — draft or published release exists
3. Verify assets: `.tar.gz`, `.deb`, `.AppImage`, `.dmg`, `.msi`, `.pkg.tar.zst`, `.db.tar.zst`
4. Check `gh-pages` branch has `version.json` **and** the `repo/` directory (`repo/jerry-ai.db`, `repo/*.pkg.tar.zst`)
5. `curl -sI https://kcosmos7.github.io/jerry-ai-desktop/repo/jerry-ai.db` returns `200`

---

## Troubleshooting

| Issue | Solution |
|-------|----------|
| `tauri-action` fails on macOS | Ensure `targets` in rust-toolchain step includes both archs |
| Docker not available in `arch-package` | GitHub-hosted runners have Docker pre-installed |
| GPG import fails | Check `GPG_PRIVATE_KEY` secret has no extra newlines; use `printf '%s' "$KEY"` |
| `repo-add` fails | Ensure at least one `.pkg.tar.zst` exists in `repo/` |
| Pages deploy fails | Verify Pages enabled, `gh-pages` branch exists, `peaceiris` action has `pages: write` |
| Version mismatch | Run `version-check` job locally: compare `tauri.conf.json` and `Cargo.toml` |

---

## First Release Checklist

- [ ] Repository created and pushed
- [ ] Branch protection enabled on `main`
- [ ] GitHub Pages enabled (`gh-pages` branch)
- [ ] GPG key generated and exported
- [ ] `GPG_PRIVATE_KEY` and `GPG_PASSPHRASE` added to secrets
- [ ] Public key committed to repo (`jerry-ai-desktop.pub`)
- [ ] `ci.yml` and `release.yml` in `.github/workflows/`
- [ ] Version synced in `tauri.conf.json` and `Cargo.toml`
- [ ] Test CI run passes (`git push origin main`)
- [ ] Tag and push first release: `git tag v0.1.0 && git push --follow-tags`
- [ ] Verify release artifacts, `version.json` endpoint, and the stable pacman repo (`https://kcosmos7.github.io/jerry-ai-desktop/repo/jerry-ai.db`)
- [ ] From a clean Arch machine/vm: add the repo to `pacman.conf` (see `docs/installation.md`), `pacman -Syu jerry-ai-desktop-bin` installs, `jerry` launches

---

## Maintenance

### Updating Action Versions

1. Check for updates: `dependabot` or manual
2. Get new commit SHA from action's repo tags
3. Update workflow files with new SHA and version comment
4. Test with a push to `main`

### Rotating GPG Key

See [Key Management](key-management.md#key-rotation-procedure).

---

## Related Documentation

- [Release Guide](RELEASE.md) — Release lifecycle
- [Arch Packaging](packaging/arch/README.md) — Package details
- [Key Management](docs/key-management.md) — GPG key lifecycle
- [Installation Guide](docs/installation.md) — User instructions