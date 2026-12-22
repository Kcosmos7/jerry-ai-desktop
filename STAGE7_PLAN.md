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

### 7a — Repository Infrastructure & CI Foundation
**Goal**: Reliable CI that runs tests, builds Tauri, and validates artifacts on every push/PR.

- [ ] Update `.github/workflows/release.yml`:
  - Split into `ci.yml` (push/PR) and `release.yml` (tag push only)
  - Add `frontend` job: `node --check`, basic lint (no bundler)
  - Add `rust-test` job: `cargo test` (unit + ignored if secrets present)
  - Add `tauri-build` job: matrix builds (linux x86_64, macOS arm64/x64, Windows)
  - Artifact retention: 7 days for CI, permanent for releases
- [ ] Ensure version sync: `tauri.conf.json` version = `Cargo.toml` version (enforced in CI)
- [ ] Add `workflow_dispatch` with `version` input for manual releases

### 7b — Arch Packaging Infrastructure
**Goal**: Reproducible, standards-compliant Arch package built in CI.

- [ ] Create `packaging/arch/PKGBUILD.template`:
  - Dynamic `pkgver`, `pkgrel`, `sha512sums` from build outputs
  - Proper `depends` (verified against Arch repos: `libsoup3` not `libsoup`)
  - `license=('AGPL-3.0-only')`, `install=jerry.install` for post-install hooks
  - `source` URL pattern matches GitHub Releases download
  - No `check()` (tests run in CI before packaging)
- [ ] Create `packaging/arch/build-package.sh`:
  - Inputs: Tauri bundle tarball path, version
  - Outputs: `.pkg.tar.zst`, `.pkg.tar.zst.sig` (if signing enabled)
  - Runs in clean chroot (archlinux/archlinux:base-devel container)
- [ ] Create `packaging/arch/jerry.install`:
  - `post_install`: update icon cache, desktop database
  - `post_upgrade`: same
  - `pre_remove`: none needed
- [ ] Add CI job `arch-package` (linux only) that:
  - Downloads linux Tauri bundle (tar.gz)
  - Runs `build-package.sh`
  - Uploads package + sig as CI artifacts

### 7c — Release Automation
**Goal**: Tag push → validated, signed packages → GitHub Release + pacman repo database.

- [ ] Update `.github/workflows/release.yml`:
  - Needs: `ci` (tests pass), `arch-package` (package built)
  - `validate-package` step: `pacman -Qip`, `namcap` (optional), verify binary runs
  - `sign-package` step (conditional):
    - If `GPG_PRIVATE_KEY` secret exists → import, sign `.pkg.tar.zst` → `.sig`
    - Else → skip signing, emit warning, mark release as "unsigned"
  - `generate-repo-db` step:
    - Download all `.pkg.tar.zst` + `.sig` from this release
    - `repo-add --sign --verify jerry-ai.db.tar.zst *.pkg.tar.zst`
    - Upload `jerry-ai.db.tar.zst`, `jerry-ai.files.tar.zst` (and `.sig`s) as release assets
  - `generate-version-json` step:
    - Create `version.json`: `{version, date, notes_url, assets: {arch: url, sig: url}}`
    - Upload as release asset (also deployed to Pages in 7e)
  - Release body: auto-generated from conventional commits or CHANGELOG.md

### 7d — Jerry Update Integration
**Goal**: App checks for updates at startup, notifies user, respects pacman ownership.

- [ ] Add Rust Tauri command `check_update`:
  - HTTP GET `https://<pages-url>/version.json` (primary)
  - On failure: GET `https://api.github.com/repos/Kcosmos7/jerry-ai-desktop/releases/latest`
  - Parse version, compare with `tauri.conf.json` version
  - Return: `{update_available, current, latest, notes_url, download_url, is_arch_package}`
- [ ] Add `UpdateChecker` module in `web/app.js`:
  - Runs once at startup (after unlock)
  - Non-blocking, caches result for session
  - Shows toast/banner: "Jerry vX.Y.Z available — update via pacman" (if Arch)
  - "View release notes" link opens browser
- [ ] Respect `TAURI_UPDATE_DISABLED` env var / config flag to opt out

### 7e — GitHub Pages Deployment (for version.json)
**Goal**: Serve `version.json` from Pages for zero-rate-limit update checks.

- [ ] Add `.github/workflows/pages.yml`:
  - On release publish: extract `version.json` from release assets
  - Deploy to `gh-pages` branch (or `docs/` folder)
  - URL: `https://Kcosmos7.github.io/jerry-ai-desktop/version.json`

### 7f — Security Hardening
- [ ] Least-privilege permissions in all workflows (`contents: read`, `actions: read`, etc.)
- [ ] No secrets in logs: `set +x` around signing, mask outputs
- [ ] Pin action versions to full SHA (not `@v1`)
- [ ] Document key rotation: revoke old, generate new, update secrets, re-sign repo DB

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