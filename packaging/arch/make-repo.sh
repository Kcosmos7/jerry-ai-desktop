#!/usr/bin/env bash
# make-repo.sh — turn the Arch packages sitting in a directory into a
# pacman repository that GitHub Pages can actually serve.
#
# Usage: make-repo.sh <repo-dir>
# Env:   GPG_PRIVATE_KEY / GPG_PASSPHRASE — optional; sign the databases
#        when both are set (CI passes them; locally you can just export
#        GPG_PRIVATE_KEY="$(cat key.asc)" GPG_PASSPHRASE=...).
#
# Why this exists: `repo-add` is a pacman tool (not on Ubuntu runners, so
# CI runs this script inside an Arch container), and it leaves the short
# names (`jerry-ai.db`, `jerry-ai.files`) as SYMLINKS. GitHub Pages
# serves a git branch, where a symlink is stored as its target string —
# pacman fetches `/jerry-ai.db` (verified against pacman 7.1) and would
# receive link text instead of a database. So the short names are
# published as real copies.

set -euo pipefail

DIR="${1:?usage: make-repo.sh <repo-dir>}"
cd "$DIR"

shopt -s nullglob
PKGS=(*.pkg.tar.zst)
if [ ${#PKGS[@]} -eq 0 ]; then
  echo "❌ no .pkg.tar.zst files in $DIR" >&2
  exit 1
fi
echo "📦 packages: ${PKGS[*]}"

SIGN_KEY=""
if [ -n "${GPG_PRIVATE_KEY:-}" ]; then
  printf '%s' "$GPG_PRIVATE_KEY" | gpg --import --batch --yes
  SIGN_KEY=$(gpg --list-keys --with-colons | awk -F: '/^pub:/ {print $5; exit}')
  if [ -z "$SIGN_KEY" ]; then
    echo "❌ GPG_PRIVATE_KEY was set but no public key landed in the keyring" >&2
    exit 1
  fi
  echo "🔏 will sign databases with key $SIGN_KEY"
else
  echo "⚠️  no GPG_PRIVATE_KEY — databases will be unsigned"
fi

# One call writes both the .db and the .files database.
repo-add jerry-ai.db.tar.zst "${PKGS[@]}"

# Sign here rather than with `repo-add --sign`: that option runs
# `gpg --detach-sign --use-agent`, which needs an interactive pinentry
# for a passphrase-protected key — there is no terminal in CI. Signing
# explicitly with loopback pinentry works headlessly (same invocation
# the workflow uses for the package itself). No `--armor`: an armored
# detached signature is written as `<file>.asc`, while pacman and the
# workflow's `*.sig` globs expect `<file>.sig`.
if [ -n "$SIGN_KEY" ]; then
  for db in jerry-ai.db.tar.zst jerry-ai.files.tar.zst; do
    gpg --batch --yes --pinentry-mode loopback \
      --passphrase "${GPG_PASSPHRASE:-}" \
      --local-user "$SIGN_KEY" \
      --detach-sign "$db"
  done
fi

# Replace repo-add's symlinks with real files (see header). The symlink
# must be removed first: `cp` refuses to overwrite "the same file" when
# the destination already points at the source.
rm -f jerry-ai.db jerry-ai.files jerry-ai.db.sig jerry-ai.files.sig
cp -f jerry-ai.db.tar.zst jerry-ai.db
cp -f jerry-ai.files.tar.zst jerry-ai.files
if [ -f jerry-ai.db.tar.zst.sig ]; then
  cp -f jerry-ai.db.tar.zst.sig jerry-ai.db.sig
fi
if [ -f jerry-ai.files.tar.zst.sig ]; then
  cp -f jerry-ai.files.tar.zst.sig jerry-ai.files.sig
fi

echo "✅ repository contents:"
ls -la
