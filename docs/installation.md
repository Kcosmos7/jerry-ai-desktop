# Installation Guide — Jerry AI Desktop

This guide covers all supported installation methods for Jerry AI Desktop.

---

## Supported Platforms

| Platform | Status | Method |
|----------|--------|--------|
| Arch Linux | ✅ Primary | Pacman repository (recommended), AUR, manual package |
| Other Linux (Debian/Ubuntu/Fedora) | ✅ Supported | `.deb`, `.AppImage`, manual tarball |
| macOS (Apple Silicon and Intel) | ✅ Supported | `.dmg` — one universal build for both |
| Windows 10/11 | ✅ Supported | `.exe` (NSIS installer), `.msi` |

> **Signature status (v0.1.0):** this release is **unsigned** — no signing key exists yet, so
> packages and the repository database carry no `.sig` files. The install steps below do not
> ask you to import a key, because there is nothing to import. Each release's notes state
> whether that release is signed.

---

## Arch Linux (Recommended)

Jerry's pacman repository works on **Arch Linux and all its derivatives — CachyOS, EndeavourOS
and Manjaro included** — so CachyOS users are supported out of the box. Set it up once and every
future release arrives with the usual `pacman -Syu`.

### Fast path: one-line installer

```bash
curl -fsSL https://kcosmos7.github.io/jerry-ai-desktop/install.sh | bash
```

The installer checks that the repository is reachable, backs up `/etc/pacman.conf` (once, to
`/etc/pacman.conf.bak.jerry`), adds the `[jerry-ai]` block, and runs a full system upgrade to
install Jerry. It is idempotent — safe to re-run.

Prefer to read it before running? Download and inspect it first:

```bash
curl -fsSLO https://kcosmos7.github.io/jerry-ai-desktop/install.sh
less install.sh
bash install.sh
```

Useful flags: `--yes` skips the confirmation prompt; `--launch` starts Jerry right after install.

### Manual setup (pacman repository)

**Prerequisites**: Arch-based system with `pacman` 6.0+

```bash
# 1. Back up your current pacman configuration
sudo cp /etc/pacman.conf /etc/pacman.conf.bak

# 2. Add the Jerry repository
sudo tee -a /etc/pacman.conf <<'EOF'
# Jerry AI Desktop
[jerry-ai]
Server = https://kcosmos7.github.io/jerry-ai-desktop/repo
SigLevel = Optional
EOF

# 3. Install (a FULL system upgrade — see the warning below)
sudo pacman -Syu jerry-ai-desktop-bin

# 4. Launch
jerry
# or find "Jerry" in your application menu
```

> **⚠️ Never run `pacman -Sy jerry-ai-desktop-bin`.** `-Sy` on its own refreshes the package
> databases but installs Jerry against your *outdated* system libraries — a partial upgrade,
> which is a well-supported way to break Arch. Always use `-Syu` (full upgrade), as shown above.

> **Unsigned caveat (v0.1.0):** no signing key exists yet, so the package and the repository
> database carry no `.sig` files. The `SigLevel = Optional` line above is what lets pacman accept
> a repository with no signature to check — there is no key to import. Once a signing key is
> published, switch that line to `SigLevel = Required` and import the key; each release's notes
> state which applies.
>
> **Note**: The repository URL is **stable** — it never changes between releases, so this is a
> one-time setup. Every future release is picked up by the usual `pacman -Syu`.

After installing, **Jerry appears in your desktop launcher automatically** — the package ships
the `.desktop` file and icons, so there is nothing else to do.

### Direct package download

```bash
# Download the package
VERSION=1.2.3
wget https://github.com/Kcosmos7/jerry-ai-desktop/releases/download/v$VERSION/jerry-ai-desktop-bin-$VERSION-1-x86_64.pkg.tar.zst

# v0.1.0 ships unsigned, so there is no .sig file to fetch. Once a
# signing key exists, download it too and check before installing:
#   wget https://github.com/Kcosmos7/jerry-ai-desktop/releases/download/v$VERSION/jerry-ai-desktop-bin-$VERSION-1-x86_64.pkg.tar.zst.sig
#   gpg --verify jerry-ai-desktop-bin-$VERSION-1-x86_64.pkg.tar.zst.sig

# Install
sudo pacman -U jerry-ai-desktop-bin-$VERSION-1-x86_64.pkg.tar.zst
```

### AUR (Not Yet Published)

> **Status**: The AUR package `jerry-ai-desktop-bin` is **not yet published**. The name is reserved but requires an AUR account and manual push.

When available:
```bash
# With yay
yay -S jerry-ai-desktop-bin

# With paru
paru -S jerry-ai-desktop-bin

# Manual
git clone https://aur.archlinux.org/jerry-ai-desktop-bin.git
cd jerry-ai-desktop-bin
makepkg -si
```

---

## Other Linux Distributions

### Debian / Ubuntu / Linux Mint

```bash
# Download .deb
VERSION=1.2.3
wget https://github.com/Kcosmos7/jerry-ai-desktop/releases/download/v$VERSION/Jerry_${VERSION}_amd64.deb

# Install
sudo apt install ./Jerry_${VERSION}_amd64.deb

# Launch
jerry
```

### Fedora / RHEL / CentOS

```bash
# Download .AppImage (x86_64)
VERSION=1.2.3
wget https://github.com/Kcosmos7/jerry-ai-desktop/releases/download/v$VERSION/Jerry_${VERSION}_amd64.AppImage

# Make executable and run
chmod +x Jerry_${VERSION}_amd64.AppImage
./Jerry_${VERSION}_amd64.AppImage

# Or install via AppImage integration
sudo mv Jerry_${VERSION}_amd64.AppImage /usr/local/bin/jerry
```

### Generic Linux (Tarball)

```bash
# Download and extract
VERSION=1.2.3
wget https://github.com/Kcosmos7/jerry-ai-desktop/releases/download/v$VERSION/Jerry_${VERSION}_x86_64.tar.gz
tar -xzf Jerry_${VERSION}_x86_64.tar.gz

# Run
./jerry

# Optional: install system-wide
sudo cp -r data/usr/* /usr/
sudo gtk-update-icon-cache -f /usr/share/icons/hicolor
sudo update-desktop-database /usr/share/applications
```

---

## macOS

### Apple Silicon and Intel (one universal build)

The `.dmg` is a universal binary — the same file runs on both kinds of Mac.

```bash
# Download the universal .dmg
VERSION=1.2.3
wget https://github.com/Kcosmos7/jerry-ai-desktop/releases/download/v$VERSION/Jerry_${VERSION}_universal.dmg

# Install
hdiutil attach Jerry_${VERSION}_universal.dmg
cp -r /Volumes/Jerry/Jerry.app /Applications/
hdiutil detach /Volumes/Jerry
```

### Gatekeeper Bypass (if needed)

```bash
# If macOS blocks the app:
xattr -dr com.apple.quarantine /Applications/Jerry.app
```

---

## Windows

### MSI Installer (Recommended)

```powershell
# Download
$VERSION = "1.2.3"
Invoke-WebRequest "https://github.com/Kcosmos7/jerry-ai-desktop/releases/download/v$VERSION/Jerry_${VERSION}_x64.msi" -OutFile "Jerry.msi"

# Install (run as Administrator)
msiexec /i Jerry.msi /qn

# Launch from Start Menu
```

### NSIS Installer (Alternative)

```powershell
# Download
$VERSION = "1.2.3"
Invoke-WebRequest "https://github.com/Kcosmos7/jerry-ai-desktop/releases/download/v$VERSION/Jerry_${VERSION}_x64-setup.exe" -OutFile "Jerry-setup.exe"

# Install by double-clicking, or silently:
.\Jerry-setup.exe /S
```

---

## First Launch

### 1. Create Passcode

On first launch, Jerry shows a passcode creation screen:

- Enter a passcode (minimum 4 characters)
- Confirm the passcode
- **Remember this passcode** — it encrypts all your conversations

### 2. Model Setup Wizard

After passcode creation, the model wizard appears:

- **LFM3-VL (required)**: Reasoning model, ~1.1 GB download
- Click "Download" or "Choose file" if you already have the `.gguf`
- Wait for download to complete
- Click "Finish setup"

> **Tip**: The download shows file size and available disk space. Cancel anytime — no partial files remain.

### 3. Welcome Screen

After setup, you'll see the Welcome conversation with an intro message. You're ready to chat!

---

## Updating Jerry

### Arch Linux (Pacman Repository)

```bash
# Standard system update
sudo pacman -Syu jerry-ai-desktop-bin

# Or full system update
sudo pacman -Syu
```

### Arch Linux (Manual Package)

```bash
# Download new version and install
sudo pacman -U jerry-ai-desktop-bin-NEW_VERSION-1-x86_64.pkg.tar.zst
```

### Other Linux (AppImage)

```bash
# Replace the AppImage file
wget https://github.com/Kcosmos7/jerry-ai-desktop/releases/download/vNEW_VERSION/Jerry_NEW_VERSION_amd64.AppImage
chmod +x Jerry_NEW_VERSION_amd64.AppImage
# Replace your existing AppImage
```

### Other Linux (Deb)

```bash
wget https://github.com/Kcosmos7/jerry-ai-desktop/releases/download/vNEW_VERSION/Jerry_NEW_VERSION_amd64.deb
sudo apt install ./Jerry_NEW_VERSION_amd64.deb
```

### macOS

```bash
# Download the new universal .dmg, install over existing (preserves data)
hdiutil attach Jerry_NEW_VERSION_universal.dmg
cp -r /Volumes/Jerry/Jerry.app /Applications/
hdiutil detach /Volumes/Jerry
```

### Windows

```powershell
# MSI: re-run installer (upgrades in place)
msiexec /i Jerry_NEW_VERSION.msi /qn

# NSIS: run the new -setup.exe; it upgrades the existing install
```

### In-App Update Notification

Jerry checks for updates on startup. If a new version is available:

- A banner appears at the top: "Jerry X.Y.Z available"
- Click "Release notes" to view changes
- Arch users see: "update via `pacman -Syu jerry-ai-desktop-bin`"

---

## Uninstalling

### Arch Linux

```bash
# Remove the package and any dependencies it pulled in
sudo pacman -Rns jerry-ai-desktop-bin

# Remove the [jerry-ai] repository block you added
sudo editor /etc/pacman.conf        # delete the "# Jerry AI Desktop" / "[jerry-ai]" lines
# ...or, if you used install.sh, restore the backup:
# sudo cp /etc/pacman.conf.bak.jerry /etc/pacman.conf

# Remove configuration and data (optional)
rm -rf ~/.local/share/com.jerryai.jerry
```

### Debian/Ubuntu

```bash
sudo apt remove jerry-ai-desktop
# Data remains in ~/.local/share/com.jerryai.jerry
```

### Fedora / AppImage

```bash
# AppImage: just delete the file
rm Jerry.AppImage
# Data remains in ~/.local/share/com.jerryai.jerry
```

### macOS

```bash
# Remove app
rm -rf /Applications/Jerry.app

# Remove data (optional)
rm -rf ~/Library/Application\ Support/com.jerryai.jerry
```

### Windows

```powershell
# MSI: uninstall via Settings or
msiexec /x Jerry.msi /qn

# NSIS: uninstall via Settings → Apps → Jerry
```

### Data Directory Locations

| Platform | Data Directory |
|----------|----------------|
| Linux | `~/.local/share/com.jerryai.jerry/` |
| macOS | `~/Library/Application Support/com.jerryai.jerry/` |
| Windows | `%APPDATA%\com.jerryai.jerry\` |

> **Warning**: Deleting the data directory permanently removes all conversations and model configurations. Your passcode cannot recover them.

---

## Dependencies & Requirements

### Runtime Dependencies (Auto-installed by package managers)

| Dependency | Purpose |
|------------|---------|
| `webkit2gtk-4.1` | WebView engine (Linux) |
| `gtk3` | GUI toolkit (Linux) |
| `libsoup3` | HTTP client (Linux) |
| `cairo`, `pango`, `gdk-pixbuf2` | Graphics/text rendering (Linux) |
| `librsvg` | SVG icons (Linux) |
| `hicolor-icon-theme` | Icon theme (Linux) |
| `desktop-file-utils`, `xdg-utils` | Desktop integration (Linux) |

### Optional (Hardware Acceleration)

| Package | Purpose |
|---------|---------|
| `libva` | Video acceleration API |
| `libva-mesa-driver` | Mesa VA driver (AMD/Intel) |
| `libva-intel-driver` | Intel VA driver |

### System Requirements

| Resource | Minimum | Recommended |
|----------|---------|-------------|
| RAM | 4 GB | 8 GB+ (for larger models) |
| Disk | 2 GB | 5 GB+ (models + conversations) |
| CPU | x86_64 / ARM64 | Any modern CPU |
| GPU | Optional | For faster inference |

---

## Verification Checklist

After installation, verify:

- [ ] `jerry --version` shows correct version
- [ ] App launches without errors
- [ ] Passcode screen appears (first run) or unlock works
- [ ] Model wizard downloads LFM3-VL successfully
- [ ] Chat sends/receives messages
- [ ] Settings (gear icon) opens General settings
- [ ] Performance sidebar (chart icon) shows stats after first reply

---

## Troubleshooting

| Issue | Solution |
|-------|----------|
| "Model not set up" | Complete the wizard or download model from Model menu |
| "Passcode incorrect" | Re-enter; if forgotten, delete data dir and restart |
| App won't start (Linux) | Check `ldd /usr/bin/jerry` for missing libs; install `webkit2gtk-4.1` |
| Download fails | Check disk space; try "Open in browser" fallback |
| macOS: "App is damaged" | Run `xattr -dr com.apple.quarantine /Applications/Jerry.app` |
| Windows: Missing DLL | Install [Visual C++ Redistributable](https://aka.ms/vs/17/release/vc_redist.x64.exe) |

---

## Related Documentation

- [Arch Packaging](packaging/arch/README.md) — Package internals
- [Repository Setup](docs/repository-setup.md) — For maintainers
- [Release Guide](RELEASE.md) — Release process
- [Key Management](docs/key-management.md) — GPG verification