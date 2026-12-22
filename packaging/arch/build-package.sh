#!/usr/bin/env bash
# build-package.sh — Build Arch package from Tauri tar.gz bundle
# Usage: ./build-package.sh <path-to-tarball> <version>
# Outputs: <pkgname>-<version>-1-x86_64.pkg.tar.zst (+ .sig if signing)

set -euo pipefail

TARBALL="${1:-}"
VERSION="${2:-}"

if [ -z "$TARBALL" ] || [ -z "$VERSION" ]; then
  echo "Usage: $0 <tarball-path> <version>"
  exit 1
fi

if [ ! -f "$TARBALL" ]; then
  echo "❌ Tarball not found: $TARBALL"
  exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORKDIR="$(mktemp -d)"
trap 'rm -rf "$WORKDIR"' EXIT

PKGNAME="jerry-ai-desktop-bin"
FINAL_PKG="${PKGNAME}-${VERSION}-1-x86_64.pkg.tar.zst"

echo "📦 Building $PKGNAME $VERSION"
echo "   Source: $TARBALL"
echo "   Workdir: $WORKDIR"

# Extract Tauri bundle
echo "📂 Extracting Tauri bundle..."
tar -xzf "$TARBALL" -C "$WORKDIR"
# Tauri creates a directory like "Jerry_0.1.0_x86_64"
EXTRACT_DIR=$(find "$WORKDIR" -maxdepth 1 -type d -name "Jerry_*" | head -1)
if [ -z "$EXTRACT_DIR" ] || [ ! -d "$EXTRACT_DIR" ]; then
  echo "❌ Expected Jerry_* directory not found in tarball"
  find "$WORKDIR" -type f
  exit 1
fi

# Copy packaging files
cp "$SCRIPT_DIR/PKGBUILD.template" "$WORKDIR/PKGBUILD"
cp "$SCRIPT_DIR/jerry.install" "$WORKDIR/jerry.install"

# Calculate sha512sum of the tarball
echo "🔐 Calculating sha512sum..."
SHA512=$(sha512sum "$TARBALL" | cut -d' ' -f1)

# Process PKGBUILD template
sed -i "s/__VERSION__/$VERSION/g" "$WORKDIR/PKGBUILD"
sed -i "s/__SHA512SUM__/$SHA512/g" "$WORKDIR/PKGBUILD"

# GPG key ID placeholder — replaced at sign time if key available
# For now, comment out the validpgpkeys line if no key
if [ -z "${GPG_KEY_ID:-}" ]; then
  sed -i "s/^validpgpkeys=.*/# validpgpkeys=('__GPG_KEY_ID__')/" "$WORKDIR/PKGBUILD"
else
  sed -i "s/__GPG_KEY_ID__/$GPG_KEY_ID/g" "$WORKDIR/PKGBUILD"
fi

# Build package in clean chroot using docker
echo "🏗️  Building package in clean chroot..."
cd "$WORKDIR"

# Use archlinux/archlinux:base-devel with makepkg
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

# Find the built package
BUILT_PKG=$(find "$WORKDIR" -name '*.pkg.tar.zst' -type f | head -1)
if [ -z "$BUILT_PKG" ] || [ ! -f "$BUILT_PKG" ]; then
  echo "❌ Package build failed — no .pkg.tar.zst produced"
  exit 1
fi

# Copy to current directory
cp "$BUILT_PKG" "./$FINAL_PKG"
echo "✅ Package built: $FINAL_PKG"

# Verify package
echo "🔍 Verifying package..."
pacman -Qip "./$FINAL_PKG" || true

# Sign if GPG key available
if [ -n "${GPG_PRIVATE_KEY:-}" ] && [ -n "${GPG_PASSPHRASE:-}" ]; then
  echo "🔏 Signing package..."
  echo "$GPG_PRIVATE_KEY" | gpg --import --batch --yes
  gpg --batch --yes --pinentry-mode loopback \
    --passphrase "$GPG_PASSPHRASE" \
    --detach-sign --armor "./$FINAL_PKG"
  echo "✅ Signed: ${FINAL_PKG}.sig"
fi

echo "📦 Done. Output: $FINAL_PKG"
ls -lh "./$FINAL_PKG"*