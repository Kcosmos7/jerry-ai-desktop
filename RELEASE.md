# Release Guide — Jerry AI Desktop

This document describes the complete release lifecycle for Jerry AI Desktop, from version bump to published artifacts.

---

## Versioning

Jerry follows **Semantic Versioning** (MAJOR.MINOR.PATCH):

- **MAJOR**: Breaking changes to user experience, config format, or encryption
- **MINOR**: New features, settings, models, or significant UI changes
- **PATCH**: Bug fixes, security patches, documentation, CI improvements

### Version Sources (must stay in sync)

| File | Key | Example |
|------|-----|---------|
| `src-tauri/tauri.conf.json` | `"version"` | `"0.1.0"` |
| `src-tauri/Cargo.toml` | `version =` | `"0.1.0"` |

**CI enforces sync** — the `version-check` job fails if they differ.

---

## Release Workflow

### 1. Prepare the Release

```bash
# Ensure main is up to date
git checkout main
git pull

# Update version in both files
# Edit src-tauri/tauri.conf.json and src-tauri/Cargo.toml
# Both must have the same version (e.g., 1.2.3)

# Verify locally
cargo test --locked
node --check web/app.js

# Commit version bump
git add src-tauri/tauri.conf.json src-tauri/Cargo.toml
git commit -m "chore: release v1.2.3"
```

### 2. Tag and Push

```bash
# Create annotated tag (required for release workflow)
git tag -a v1.2.3 -m "Jerry v1.2.3"
git push origin main --follow-tags
```

### 3. What Happens Automatically

The `release.yml` workflow triggers on `v*` tag push:

| Stage | Job | Description |
|-------|-----|-------------|
| 1 | `ci-validation` | Re-runs CI validation (tests, lint, version check — the Tauri build jobs are skipped here; the bundles are built in stage 2) |
| 2 | `tauri-bundles` | Builds `.deb`, `.AppImage`, `.pacman tar.gz`, `.msi`, `.exe` for Linux + Windows (required) |
| 2b | `tauri-bundle-macos` | Builds the universal `.dmg` — **best effort**, `continue-on-error`, never gates anything |
| 3 | `arch-package` | Builds Arch `.pkg.tar.zst` in clean docker chroot |
| 4 | `arch-validate-sign` | Validates package (`pacman -Qip`), signs if GPG secrets present |
| 5 | `repo-db` | Generates `jerry-ai.db.tar.zst` + `jerry-ai.files.tar.zst` via `packaging/arch/make-repo.sh` (signed when GPG secrets present) |
| 6 | `version-json` | Creates `version.json` for update checks (asset URLs point at the stable Pages repo) |
| 7 | `publish-release` | Creates GitHub Release with all required assets, deploys `version.json` **and** the `repo/` pacman directory to GitHub Pages |
| 8 | `attach-macos-dmg` | After publish: attaches the universal `.dmg` if the mac build produced one — best effort, never gates publish |

> **macOS is best effort for v0.1.0.** The `macos-latest` runner pool is
> capacity-constrained and can cancel a job with zero steps after ~15 min.
> The DMG is attached when the macOS runner is available; its absence does
> not affect Linux/Arch installs or updates (`pacman -Syu` keeps working).
> Linux, Windows and the Arch package are required and gate the publish.

### 4. Monitor the Release

- GitHub Actions: **Actions → Release**
- Expected duration: 15–25 minutes
- On failure: check job logs; common issues below

---

## GPG Signing

### Prerequisites (configured once)

| Secret | Value | Required |
|--------|-------|----------|
| `GPG_PRIVATE_KEY` | ASCII-armored private key (`gpg --armor --export-secret-keys`) | For signed releases |
| `GPG_PASSPHRASE` | Key passphrase | For signed releases |

### Behavior

| Condition | Package Signing | Repo DB Signing |
|-----------|-----------------|-----------------|
| Secrets present + main repo | ✅ `.pkg.tar.zst.sig` | ✅ `.db.tar.zst.sig`, `.files.tar.zst.sig` |
| Secrets missing | ⚠️ Warning, unsigned | ⚠️ Warning, unsigned |
| Fork PR | ❌ Skipped | ❌ Skipped |

### Verify Locally (only when signing is configured)

> No key exists yet, so v0.1.0 produces no `.sig` files and these commands have nothing to
> check. They start working the moment `GPG_PRIVATE_KEY`/`GPG_PASSPHRASE` are set.

```bash
# Verify package
gpg --verify jerry-ai-desktop-bin-1.2.3-1-x86_64.pkg.tar.zst.sig

# Verify repo database
gpg --verify jerry-ai.db.tar.zst.sig
gpg --verify jerry-ai.files.tar.zst.sig
```

---

## Release Artifacts

Published to GitHub Release `v1.2.3`:

| Platform | Artifacts |
|----------|-----------|
| Linux x86_64 | `Jerry_1.2.3_x86_64.tar.gz`, `jerry-ai-desktop-bin-1.2.3-1-x86_64.pkg.tar.zst` (+ `.sig` when signed) |
| Linux | `Jerry_1.2.3_amd64.deb`, `Jerry_1.2.3_amd64.AppImage` |
| macOS (Apple Silicon + Intel) | `Jerry_1.2.3_universal.dmg` — one build for both. **Best effort:** DMG attached when the macOS runner is available; absence does not affect Linux/Arch installs or updates |
| Windows | `Jerry_1.2.3_x64-setup.exe` (NSIS), `Jerry_1.2.3_x64.msi` |
| Repo DB | `jerry-ai.db.tar.zst`, `jerry-ai.files.tar.zst` (+ `.sig` when signed) |
| Update check | `version.json` (on GitHub Pages) |
| Pacman repo | `repo/` on GitHub Pages — **stable install URL** `https://kcosmos7.github.io/jerry-ai-desktop/repo` (repo DB + packages; this is what `/etc/pacman.conf` points at) |

> **Signature status (v0.1.0):** no signing key exists yet, so the `.sig` files above are not
> produced and `SigLevel = Optional` is what makes the repository installable (pacman.conf(5):
> with `Optional`, absence of a signature is not an error). Both flip automatically once
> `GPG_PRIVATE_KEY`/`GPG_PASSPHRASE` are configured — then the release notes tell users to
> verify, and `SigLevel = Required` becomes the right setting.

---

## Manual Release Dispatch

For releases without a tag push (e.g., hotfix from a commit):

```bash
# Via GitHub CLI
gh workflow run release.yml -f version=1.2.4

# Or: GitHub UI → Actions → Release → Run workflow → version: 1.2.4
```

> **Note**: The version must already exist in `tauri.conf.json` and `Cargo.toml`.

---

## Rollback & Failed Release Recovery

### Scenario: Release workflow fails after some jobs succeed

1. **Check the failing job logs** in GitHub Actions
2. **Fix the issue** (code, config, secrets)
3. **Re-run the workflow**:
   - If tag already pushed: delete remote tag, fix, re-tag
   - If manual dispatch: re-run with same version

```bash
# Delete remote tag
git push origin --delete v1.2.3
# Delete local tag
git tag -d v1.2.3
# Fix, commit, re-tag
git tag -a v1.2.3 -m "Jerry v1.2.3"
git push origin main --follow-tags
```

### Scenario: Published release has bad artifacts

1. **Delete the GitHub Release** (UI or `gh release delete v1.2.3`)
2. **Delete the tag** (see above)
3. **Fix and re-release**

### Scenario: Need to re-sign with new GPG key

1. Add new `GPG_PRIVATE_KEY` / `GPG_PASSPHRASE` to secrets
2. Delete old release and tag
3. Re-push tag — new artifacts will be signed with new key
4. Old unsigned/signed artifacts are replaced

### Scenario: Repository database corrupted

The repo DB is regenerated from all `.pkg.tar.zst` in the release assets on every release. To fix:
1. Ensure all package `.sig` files are present in the release
2. Re-trigger release (delete tag + re-push, or manual dispatch)

---

## Post-Release Checklist

- [ ] GitHub Release exists with all expected assets
- [ ] `version.json` accessible at `https://kcosmos7.github.io/jerry-ai-desktop/version.json`
- [ ] Pacman repo live: `https://kcosmos7.github.io/jerry-ai-desktop/repo/jerry-ai.db` downloads, and a machine with the repo configured runs `pacman -Syu` to the new version
- [ ] `gpg --verify` passes for package and repo DB — **only when signing is configured**; v0.1.0 has no key, so there are no `.sig` files to verify
- [ ] `pacman -Qip` on package shows correct metadata
- [ ] Update check in app shows new version (test manually)
- [ ] Changelog updated (if `CHANGELOG.md` exists)

---

## Version Bump Quick Reference

```bash
# Patch (bug fix)
VERSION=1.2.4

# Minor (feature)
VERSION=1.3.0

# Major (breaking)
VERSION=2.0.0

# Apply to both files:
sed -i 's/"version": "[^"]*"/"version": "'"$VERSION"'"/' src-tauri/tauri.conf.json
sed -i 's/^version = "[^"]*"/version = "'"$VERSION"'"/' src-tauri/Cargo.toml

# Verify
grep '"version"' src-tauri/tauri.conf.json
grep '^version =' src-tauri/Cargo.toml
```

---

## Related Documentation

- [Arch Packaging](packaging/arch/README.md) — PKGBUILD details, local builds
- [Installation Guide](docs/installation.md) — User-facing install instructions
- [Repository Setup](docs/repository-setup.md) — GitHub config, secrets, Pages
- [Key Management](docs/key-management.md) — GPG key lifecycle
- [Security Verification](AGENTS.md#cicd-security-verification-commands) — CI/CD audit commands