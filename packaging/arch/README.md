# Arch Linux Packaging — jerry-ai-desktop-bin

This document describes the packaging architecture, build process, and verification for the Jerry AI Desktop Arch package.

---

## Package Overview

| Field | Value |
|-------|-------|
| **Package name** | `jerry-ai-desktop-bin` |
| **Upstream** | [Jerry AI Desktop](https://github.com/Kcosmos7/jerry-ai-desktop) |
| **License** | AGPL-3.0-only |
| **Architecture** | `x86_64` |
| **Build style** | Binary package (pre-built Tauri bundle) |

### Why `-bin` suffix?

The package uses Tauri's pre-built binary bundle (`.tar.gz`) rather than building from source. This is standard for Electron/Tauri apps where the build requires a full desktop environment and takes significant time.

---

## PKGBUILD Architecture

### Template File: `PKGBUILD.template`

The template is processed by `build-package.sh` at CI time:

```bash
# Placeholders replaced at build time:
__VERSION__      → pkgver (e.g., 1.2.3)
__SHA512SUM__    → sha512sum of the .tar.gz bundle
__GPG_KEY_ID__   → GPG key ID (commented out if no key)
```

### Key PKGBUILD Decisions

| Setting | Value | Rationale |
|---------|-------|-----------|
| `depends` | `webkit2gtk-4.1`, `gtk3`, `libsoup3`, `cairo`, `pango`, `gdk-pixbuf2`, `glib2`, `librsvg`, `hicolor-icon-theme`, `desktop-file-utils`, `xdg-utils` | Verified against `ldd jerry` and Arch repos; `libsoup3` (not `libsoup`) |
| `optdepends` | `libva`, `libva-mesa-driver`, `libva-intel-driver` | Optional hardware video acceleration |
| `options` | `!strip`, `!debug` | Pre-built binary; stripping breaks Tauri |
| `source` | `Jerry_${pkgver}_x86_64.tar.gz::https://github.com/.../releases/download/v${pkgver}/...` | Downloads from GitHub Releases |
| `validpgpkeys` | Conditional | Only set if GPG key available |
| `package()` | `cp -a "$srcdir/data/." "$pkgdir/"` | Tauri tar.gz extracts to `data/` with full `/usr` hierarchy |

### Generated Files (in release artifacts)

| File | Purpose |
|------|---------|
| `PKGBUILD` | Processed template with version, sha512sum, GPG key |
| `.SRCINFO` | `makepkg --printsrcinfo` output for AUR |

---

## Build Requirements

### Local Build

```bash
# Prerequisites
sudo pacman -S base-devel docker git

# Clone repo
git clone https://github.com/Kcosmos7/jerry-ai-desktop
cd jerry-ai-desktop

# Build (requires Tauri bundle tarball)
./packaging/arch/build-package.sh path/to/Jerry_X.Y.Z_x86_64.tar.gz X.Y.Z
```

### Build Output

```
jerry-ai-desktop-bin-X.Y.Z-1-x86_64.pkg.tar.zst
jerry-ai-desktop-bin-X.Y.Z-1-x86_64.pkg.tar.zst.sig  # if GPG key configured
```

---

## Clean Chroot Build (CI)

The CI uses Docker with `archlinux/archlinux:base-devel`:

```bash
docker run --rm \
  -v "$WORKDIR:/build" \
  -w /build \
  archlinux/archlinux:base-devel \
  bash -c "
    pacman -Sy --noconfirm base-devel git 2>/dev/null
    useradd -m builder 2>/dev/null || true
    chown -R builder:builder /build
    sudo -u builder makepkg --syncdeps --rmdeps --cleanbuild --noconfirm
  "
```

### Why Docker chroot?

- Isolated from host system
- Reproducible builds
- No contamination from installed packages
- Matches Arch's official build process

### Alternative: `archlinux/archlinux:base-devel` with `makechrootpkg`

For local development, consider `devtools`:

```bash
sudo pacman -S devtools
mkdir -p /var/lib/archbuild/extra-x86_64
mkarchroot /var/lib/archbuild/extra-x86_64/root base-devel
makechrootpkg -r /var/lib/archbuild/extra-x86_64
```

---

## Package Verification

### 1. Metadata Check

```bash
pacman -Qip jerry-ai-desktop-bin-1.2.3-1-x86_64.pkg.tar.zst
```

Expected output includes:
```
Name            : jerry-ai-desktop-bin
Version         : 1.2.3-1
Architecture    : x86_64
Licenses        : AGPL-3.0-only
Depends On      : cairo, desktop-file-utils, gdk-pixbuf2, glib2, hicolor-icon-theme, librsvg, libsoup3, pango, webkit2gtk-4.1, gtk3, xdg-utils
```

### 2. Static Analysis (namcap)

```bash
namcap jerry-ai-desktop-bin-1.2.3-1-x86_64.pkg.tar.zst
```

Common warnings (acceptable):
- `dependency webkit2gtk-4.1 detected and not included` — false positive, it's in `depends`
- `binary references libwebkit2gtk-4.1.so` — expected

### 3. Signature Verification (only when signing is configured)

> No signing key exists yet, so v0.1.0 ships without `.sig` files — skip this step until
> `GPG_PRIVATE_KEY`/`GPG_PASSPHRASE` are configured.

```bash
# Verify package signature
gpg --verify jerry-ai-desktop-bin-1.2.3-1-x86_64.pkg.tar.zst.sig

# Verify repo database signatures
gpg --verify jerry-ai.db.tar.zst.sig
gpg --verify jerry-ai.files.tar.zst.sig
```

### 4. Install Test

```bash
sudo pacman -U jerry-ai-desktop-bin-1.2.3-1-x86_64.pkg.tar.zst

# Verify installation
jerry --version
# or launch from application menu
```

### 5. File List Verification

```bash
pacman -Ql jerry-ai-desktop-bin | head -20
```

Expected:
```
jerry-ai-desktop-bin /usr/
jerry-ai-desktop-bin /usr/bin/
jerry-ai-desktop-bin /usr/bin/jerry
jerry-ai-desktop-bin /usr/share/
jerry-ai-desktop-bin /usr/share/applications/
jerry-ai-desktop-bin /usr/share/applications/jerry.desktop
jerry-ai-desktop-bin /usr/share/icons/
jerry-ai-desktop-bin /usr/share/icons/hicolor/
...
jerry-ai-desktop-bin /usr/share/licenses/jerry-ai-desktop-bin/LICENSE
jerry-ai-desktop-bin /usr/lib/Jerry/
jerry-ai-desktop-bin /usr/lib/Jerry/gstreamer-1.0/libgsttauriasset.so
```

---

## Repository Signing

### Repository Database

The pacman repository consists of:

| File | Description |
|------|-------------|
| `jerry-ai.db.tar.zst` | Package database |
| `jerry-ai.db.tar.zst.sig` | Database signature — **only when a release key is configured** |
| `jerry-ai.files.tar.zst` | File list database |
| `jerry-ai.files.tar.zst.sig` | File list signature — **only when a release key is configured** |
| `jerry-ai-desktop-bin-*.pkg.tar.zst` | Package files |
| `jerry-ai-desktop-bin-*.pkg.tar.zst.sig` | Package signature — **only when a release key is configured** |

> **Signature status (v0.1.0):** no signing key exists yet, so releases ship without any
> `.sig` files. The tables above name them because the pipeline produces them automatically
> the moment `GPG_PRIVATE_KEY` and `GPG_PASSPHRASE` are configured.

### Adding to pacman.conf

```ini
[jerry-ai]
Server = https://kcosmos7.github.io/jerry-ai-desktop/repo
SigLevel = Optional
```

> **Note**: The `Server` is the **stable GitHub Pages URL** — the release workflow republishes the repo database and packages there on every tag, so one entry serves all versions (`pacman -Syu` picks up each new release). `$repo`/version-specific GitHub Releases URLs do not work: Releases does not serve the bare `jerry-ai.db` file pacman fetches.
>
> **`SigLevel = Optional` is scoped to unsigned releases** — it is what lets pacman accept a repository that has no signature to check (pacman.conf(5): with `Optional`, "absence of a signature is not an error"), which is the case through v0.1.0 (no key exists yet). Verified against the live repo: `pacman -Sy` syncs it and `pacman -Si jerry-ai-desktop-bin` resolves with no key imported. Once a signing key is created and published, replace it with `SigLevel = Required` and import the key for strict checking; each release's notes say which state applies.

### Importing the Signing Key (once a key exists)

> **Not needed yet:** there is no `jerry-ai-desktop.pub` in the repository because no signing
> key has been created. These steps start working the day one is — the public half is
> committed to the repo root and published with each release.

```bash
# Download public key (available once a key has been created)
wget https://github.com/Kcosmos7/jerry-ai-desktop/raw/main/jerry-ai-desktop.pub

# Import to pacman keyring
sudo pacman-key --add jerry-ai-desktop.pub
sudo pacman-key --lsign-key <KEY_ID>

# Refresh
sudo pacman -Sy
```

### Verifying Repository

```bash
# After adding repo, verify
pacman -Sy
pacman -Si jerry-ai-desktop-bin
```

---

## CI Integration

The package is built in `.github/workflows/release.yml`:

1. **Job `tauri-bundles`** (linux) → produces `Jerry_X.Y.Z_x86_64.tar.gz`
2. **Job `arch-package`** → downloads tarball, runs `build-package.sh` in Docker
3. **Job `arch-validate-sign`** → `pacman -Qip`, signs with GPG if secrets present
4. **Job `repo-db`** → `repo-add --sign` generates signed DB
5. **Job `publish-release`** → uploads all to GitHub Release

### Local CI Simulation

```bash
# Build Tauri bundle first
cd src-tauri
cargo tauri build --bundles tar.gz  # or use tauri-action locally

# Then build package
cd ../packaging/arch
./build-package.sh ../../src-tauri/target/release/bundle/pacman/Jerry_X.Y.Z_x86_64.tar.gz X.Y.Z
```

---

## Troubleshooting

| Issue | Solution |
|-------|----------|
| `makepkg` fails with permission error | Ensure `useradd -m builder` and `chown -R builder:builder /build` |
| `sha512sum` mismatch | Recalculate: `sha512sum Jerry_X.Y.Z_x86_64.tar.gz` |
| GPG sign fails | Check `GPG_PRIVATE_KEY` and `GPG_PASSPHRASE` secrets; ensure key not expired |
| `libsoup3` not found | Verify Arch mirror is up to date: `pacman -Sy` |
| `webkit2gtk-4.1` missing | Enable `extra` repo in `/etc/pacman.conf` |
| Binary won't run | Check `ldd /usr/bin/jerry` for missing libraries |

---

## Related Documentation

- [Release Guide](RELEASE.md) — Full release lifecycle
- [Key Management](docs/key-management.md) — GPG key lifecycle
- [Repository Setup](docs/repository-setup.md) — GitHub configuration
- [Installation Guide](docs/installation.md) — User-facing instructions