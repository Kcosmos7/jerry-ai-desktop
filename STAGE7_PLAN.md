# Stage 7 Implementation Plan — GitHub Release Infrastructure

## Overview
Build a complete, maintainable GitHub-based release pipeline for Jerry AI Desktop targeting Arch Linux via a pacman repository hosted on GitHub Releases, with deferred GPG signing and a lightweight update check in the app.

---

## Architecture Decisions (locked from user answers)

| Decision | Choice | Rationale |
|----------|--------|-----------|
| Package signing | Deferred GPG | Works without keys for local/CI test builds; signing enabled by adding GitHub secrets later; no hardcoded key IDs |
| Pacman repo hosting | GitHub Releases | Packages + repo database (`.db.tar.zst`, `.files.tar.zst`) attached to each release; simple, no Pages config needed |
| Update check | JSON (GitHub Pages) → API fallback | Primary: static `version.json` on Pages (no rate limits); Fallback: GitHub Releases API |

---

## Prerequisites (to be provided by user before production release)

- [ ] GPG signing key pair (public key committed to repo; private key → GitHub secret `GPG_PRIVATE_KEY`)
- [ ] GPG key passphrase → GitHub secret `GPG_PASSPHRASE`
- [ ] GitHub repository: `Kcosmos7/jerry-ai-desktop` (already in tauri.conf.json)
- [ ] GitHub Pages enabled on the repo (for `version.json` fallback)
- [ ] `gh` CLI authenticated for manual steps if needed

---

## Stage Breakdown

### 7a — Repository Infrastructure & CI Foundation ✅
**Goal**: Reliable CI that runs tests, builds Tauri, and validates artifacts on every push/PR.

- [x] Update `.github/workflows/release.yml`:
  - Split into `ci.yml` (push/PR) and `release.yml` (tag push only)
  - Add `frontend` job: `node --check`, basic lint (no bundler)
  - Add `rust-test` job: `cargo test` (unit + ignored if secrets present)
  - Add `tauri-build` job: matrix builds (linux x86_64, macOS arm64/x64, Windows)
  - Artifact retention: 7 days for CI, permanent for releases
- [x] Ensure version sync: `tauri.conf.json` version = `Cargo.toml` version (enforced in CI)
- [x] Add `workflow_dispatch` with `version` input for manual releases

Commit: b2d9379

### 7b — Arch Packaging Infrastructure ✅
**Goal**: Reproducible, standards-compliant Arch package built in CI.

- [x] Create `packaging/arch/PKGBUILD.template`:
  - Dynamic `pkgver`, `pkgrel`, `sha512sums` from build outputs
  - Proper `depends` (verified against Arch repos: `libsoup3` not `libsoup`, plus `webkit2gtk-4.1`, `gtk3`)
  - `license=('AGPL-3.0-only')`, `install=jerry.install` for post-install hooks
  - `source` URL pattern matches GitHub Releases download
  - No `check()` (tests run in CI before packaging)
  - `options=('!strip' '!debug')` for pre-built binaries
- [x] Create `packaging/arch/build-package.sh`:
  - Inputs: Tauri bundle tarball path, version
  - Outputs: `.pkg.tar.zst`, `.pkg.tar.zst.sig` (if signing enabled)
  - Runs in clean chroot (archlinux/archlinux:base-devel container)
  - Verifies `data/` structure in tarball
- [x] Create `packaging/arch/jerry.install`:
  - `post_install`: update icon cache, desktop database, mime database
  - `post_upgrade`: same
  - `pre_remove`: none needed
  - `post_remove`: cleanup caches
- [x] CI job `arch-package` in release.yml (linux only)

Commits: 11f0381

### 7c — Release Automation ✅
**Goal**: Tag push → validated, signed packages → GitHub Release + pacman repo database.

- [x] `.github/workflows/release.yml`:
  - Needs: `ci-validation` (tests pass), `tauri-bundles`, `arch-package`
  - `arch-validate-sign`: `pacman -Qip`, conditional GPG signing via secrets
  - `repo-db`: `repo-add --sign --verify` generates `.db.tar.zst`, `.files.tar.zst` + sigs
  - `version-json`: generates `version.json` with version, date, notes_url, asset URLs
  - `publish-release`: `softprops/action-gh-release` creates release with all assets, deploys `version.json` to `gh-pages` via `peaceiris/actions-gh-pages`
  - Release body includes installation instructions for Arch (pacman repo) and other platforms
  - Manual `workflow_dispatch` with version input for manual releases

Commit: b2d9379 (release.yml)

### 7d — Jerry Update Integration ✅
**Goal**: App checks for updates at startup, notifies user, respects pacman ownership.

- [x] Add Rust Tauri command `check_update`:
  - HTTP GET `https://Kcosmos7.github.io/jerry-ai-desktop/version.json` (primary, GitHub Pages)
  - On failure: GET `https://api.github.com/repos/Kcosmos7/jerry-ai-desktop/releases/latest` (fallback)
  - Parse version, compare with `CARGO_PKG_VERSION`
  - Return: `{update_available, current_version, latest_version, notes_url, download_url, is_arch_package}`
  - Simple semver comparison (split by '.' and compare numerically)
- [x] Add `UpdateChecker` in `web/app.js`:
  - Runs once at startup (after unlock, in `enterApp`)
  - Non-blocking, caches result for session (`updateCheckDone` flag)
  - Shows subtle banner at top of main content: "Jerry vX.Y.Z available — update via pacman" (if Arch)
  - "Release notes" button opens browser via `open_external_link`
  - Dismiss button removes banner
  - Uses motion tokens for animation (`--t-theme`)
- [x] Respects `hasTauri` check — only runs in native app, not browser preview
- [x] CSS for banner uses tokens (--accent-soft, --ink, --active, --hover, --t-theme, --ease-out)

Commits: pending (lib.rs + app.js + styles.css)

### 7e — GitHub Pages Deployment (for version.json) ✅
**Goal**: Serve `version.json` from Pages for zero-rate-limit update checks.

- [x] Implemented in `release.yml` publish-release job:
  - Uses `peaceiris/actions-gh-pages@v3` to deploy `version.json` to `gh-pages` branch
  - URL: `https://Kcosmos7.github.io/jerry-ai-desktop/version.json`
  - Runs after successful release publish

### 7f — Security Hardening ✅
- [x] Least-privilege permissions at job level (CI jobs: `contents: read`; release jobs: minimal required)
- [x] GPG secrets never echoed — imported via `printf '%s' "$GPG_PRIVATE_KEY" | gpg --import`
- [x] Passphrase via env var, never logged
- [x] All third-party actions pinned to full commit SHAs with version comments
- [x] Fork PR protection: signing jobs conditional on `github.repository == 'Kcosmos7/jerry-ai-desktop'`
- [x] Key management documented in `docs/key-management.md` (generation, rotation, recovery, verification)
- [x] Repository database signing conditional on GPG key availability

Commits: pending

### 7g — Documentation
- [ ] `RELEASE.md`: maintainer guide (tag push, manual dispatch, troubleshooting)
- [ ] `packaging/arch/README.md`: PKGBUILD anatomy, build locally, test install
- [ ] `docs/installation.md`: Arch (pacman repo), manual tarball, other distros
- [ ] `docs/repository-setup.md`: enable Pages, add GPG secrets, first release
- [ ] Update `AGENTS.md` with verified release commands

---

## Execution Order

```
7a (CI foundation) → 7b (Arch packaging) → 7c (Release automation)
                                                    ↓
                        7d (Update check) ← 7e (Pages deploy)
                                                    ↓
                                            7f (Security) → 7g (Docs)
```

Each stage: implement → test locally → commit → CI verify → user review → next stage.

---

## Acceptance Criteria (per user requirements)

- [ ] `git tag vX.Y.Z && git push --follow-tags` triggers full pipeline
- [ ] Rust tests + frontend checks pass before packaging
- [ ] Arch package builds in clean chroot, passes `namcap`/`pacman -Qip`
- [ ] Package signed iff GPG secrets present; unsigned builds work locally
- [ ] GitHub Release contains: Tauri bundles (all platforms) + `.pkg.tar.zst` + `.sig` + repo DB + `version.json`
- [ ] Pacman repo database (`jerry-ai.db.tar.zst`) includes new package, signed
- [ ] Jerry at startup checks `version.json` → GitHub API, shows non-blocking update notice
- [ ] Arch users directed to `pacman -Syu jerry-ai-desktop-bin`
- [ ] No private keys in repo; secrets only in GitHub Actions
- [ ] All docs created and accurate