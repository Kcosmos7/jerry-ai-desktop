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

# Tauri tar.gz for pacman extracts to a 'data/' directory at root
# (verified from existing bundle). Verify this structure.
if [ ! -d "$WORKDIR/data/usr/bin" ]; then
  echo "❌ Expected data/usr/bin not found in extracted tarball"
  echo "Contents:"
  find "$WORKDIR" -type f | head -30
  exit 1
fi
echo "📁 Verified data/ structure in tarball"

# Hand makepkg the source file instead of letting it look one up. The
# PKGBUILD lists `Jerry_${pkgver}_x86_64.tar.gz` as a bare filename and
# this package is built before the release that would host it exists, so
# there is nothing to download — with the file present and its sha512
# matching, makepkg verifies it in place and never touches the network.
cp "$TARBALL" "$WORKDIR/Jerry_${VERSION}_x86_64.tar.gz"
echo "📎 Placed source tarball for makepkg: Jerry_${VERSION}_x86_64.tar.gz"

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
ORIGINAL_DIR="$(pwd)"
cd "$WORKDIR"

# The archive builds without a single system write: the base-devel image
# already carries makepkg, and this package has no makedepends (the
# package() function just copies a prebuilt tarball). Run makepkg as the
# same UID/GIDs as the caller so files created inside the container come
# out with our ownership and cleanup succeeds. --nodeps skips dependency
# resolution entirely: runtime deps (webkit2gtk etc.) are install-time
# metadata, not build inputs, and the container has no database to
# resolve them against. No --syncdeps/--rmdeps, no builder user, no
# chown -- the previous setup made makepkg try to install the package's
# runtime dependencies via sudo, which is impossible in a password-less
# container (and, via chown to a uid that doesn't exist here, broke the
# outer cleanup trap with "rm: cannot remove ...").
docker run --rm \
  --user "$(id -u):$(id -g)" \
  -v "$WORKDIR:/build" \
  -w /build \
  archlinux/archlinux:base-devel \
  makepkg --nodeps --cleanbuild --noconfirm

# Find the built package
BUILT_PKG=$(find "$WORKDIR" -name '*.pkg.tar.zst' -type f | head -1)
if [ -z "$BUILT_PKG" ] || [ ! -f "$BUILT_PKG" ]; then
  echo "❌ Package build failed — no .pkg.tar.zst produced"
  exit 1
fi

# Copy the built package out of the workdir back to the caller's
# working directory. Everything after this section uses relative
# paths, so the caller's cwd must be restored first.
cp "$BUILT_PKG" "$ORIGINAL_DIR/$FINAL_PKG"
cd "$ORIGINAL_DIR"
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
    --detach-sign "./$FINAL_PKG"
  # No --armor: an armored detached signature lands next to the package
  # as `<name>.asc`, but pacman (and the `*.pkg.tar.zst.sig` globs in
  # the release workflow) expect `<name>.sig`.
  echo "✅ Signed: ${FINAL_PKG}.sig"
fi

echo "📦 Done. Output: $FINAL_PKG"
ls -lh "./$FINAL_PKG"*