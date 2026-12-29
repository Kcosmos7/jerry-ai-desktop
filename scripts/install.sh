#!/usr/bin/env bash
# install.sh — one-line installer for Jerry AI Desktop on Arch-based systems.
#
# Adds the Jerry pacman repository to /etc/pacman.conf, then installs
# jerry-ai-desktop-bin with a full system upgrade. Safe to re-run: the
# repository block is only added once, and an existing backup is never
# clobbered.
#
# Served at:
#   https://kcosmos7.github.io/jerry-ai-desktop/install.sh
#
# Usage:
#   curl -fsSL https://kcosmos7.github.io/jerry-ai-desktop/install.sh | bash
#   bash install.sh [--yes] [--launch]
#
# Flags:
#   --yes     Skip the confirmation prompt (for non-interactive use).
#   --launch  Launch Jerry in the background after installing.

set -euo pipefail

REPO_URL="https://kcosmos7.github.io/jerry-ai-desktop/repo"
DB_URL="${REPO_URL}/jerry-ai.db"
PACMAN_CONF="/etc/pacman.conf"
BACKUP="${PACMAN_CONF}.bak.jerry"
PKG="jerry-ai-desktop-bin"

usage() {
  cat <<'USAGE'
Jerry AI Desktop installer (Arch Linux and derivatives, e.g. CachyOS).

Usage: bash install.sh [--yes] [--launch]

  --yes     Skip the confirmation prompt (non-interactive).
  --launch  Launch Jerry in the background after installing.

What it does:
  1. Adds the [jerry-ai] repository block to /etc/pacman.conf
     (backed up to /etc/pacman.conf.bak.jerry first, once).
  2. Runs a full system upgrade and installs jerry-ai-desktop-bin.

It will NOT run if the repository is unreachable, and it never modifies
pacman.conf unless the repository check passes.
USAGE
}

# --- Parse flags -----------------------------------------------------------
ASSUME_YES=0
LAUNCH=0
for arg in "$@"; do
  case "$arg" in
    --yes|-y)     ASSUME_YES=1 ;;
    --launch)     LAUNCH=1 ;;
    --help|-h)    usage; exit 0 ;;
    *)
      echo "error: unknown option: $arg" >&2
      echo "Run 'bash install.sh --help' for usage." >&2
      exit 1
      ;;
  esac
done

# --- sudo handling ---------------------------------------------------------
# Use sudo when not already root; fail clearly if sudo is unavailable.
if [ "$(id -u)" -ne 0 ]; then
  if ! command -v sudo >/dev/null 2>&1; then
    echo "error: root is required to edit ${PACMAN_CONF} and run pacman." >&2
    echo "       'sudo' was not found. Re-run as root, or install sudo first." >&2
    exit 1
  fi
  SUDO="sudo"
else
  SUDO=""
fi

# --- Detect an Arch-based system ------------------------------------------
if [ ! -f "$PACMAN_CONF" ]; then
  echo "error: ${PACMAN_CONF} not found — this does not look like an Arch-based system." >&2
  echo "       The Jerry pacman repository applies to Arch Linux and derivatives" >&2
  echo "       (CachyOS, EndeavourOS, Manjaro, ...). On other distributions use the" >&2
  echo "       .deb / .AppImage from the GitHub releases page instead." >&2
  exit 1
fi

# --- Reachability check (before touching anything) -------------------------
if ! command -v curl >/dev/null 2>&1; then
  echo "error: 'curl' is required to reach the repository. Install it and re-run." >&2
  exit 1
fi
if ! curl -fsS "$DB_URL" >/dev/null 2>&1; then
  echo "repo unreachable: $DB_URL" >&2
  echo "       Nothing was changed. Check your connection and try again later." >&2
  exit 1
fi

# --- Announce what we will do ---------------------------------------------
echo "Jerry AI Desktop installer"
echo "  Repository : $REPO_URL"
echo "  Package    : $PKG"
echo
echo "This will:"
echo "  1. Add the [jerry-ai] repository block to $PACMAN_CONF (backed up first)."
echo "  2. Run a full system upgrade and install $PKG."
echo

# --- Confirmation (skipped with --yes) -------------------------------------
if [ "$ASSUME_YES" -ne 1 ]; then
  printf 'Proceed? [y/N] '
  reply=""
  # When piped via `curl | bash`, stdin is the script itself, so the reply
  # must come from the controlling terminal (/dev/tty) instead. The `( :
  # </dev/tty )` probe only opens /dev/tty when it is actually usable, so
  # a machine with no tty does not get a noisy redirect error.
  if [ -t 0 ]; then
    read -r reply 2>/dev/null || reply=""
  elif ( : </dev/tty ) 2>/dev/null; then
    read -r reply < /dev/tty 2>/dev/null || reply=""
  fi
  echo
  case "$reply" in
    [yY]|[yY][eE][sS]) ;;
    *)
      echo "Aborted — no changes were made. Re-run with --yes to install without prompting."
      exit 0
      ;;
  esac
fi

# --- Idempotent pacman.conf edit ------------------------------------------
if grep -q '^\[jerry-ai\]' "$PACMAN_CONF"; then
  echo "[jerry-ai] repository is already present in $PACMAN_CONF — skipping the edit."
else
  # Back up once; never clobber an existing backup.
  if [ ! -e "$BACKUP" ]; then
    $SUDO cp "$PACMAN_CONF" "$BACKUP"
    echo "Backed up ${PACMAN_CONF} -> ${BACKUP}"
  else
    echo "Backup ${BACKUP} already exists — leaving it untouched."
  fi
  # The leading blank line keeps the block separated even if the file does
  # not end in a newline.
  $SUDO tee -a "$PACMAN_CONF" >/dev/null <<EOF

# Jerry AI Desktop (added by install.sh)
[jerry-ai]
Server = ${REPO_URL}
SigLevel = Optional
EOF
  echo "Added the [jerry-ai] repository to $PACMAN_CONF"
fi

# --- Install ---------------------------------------------------------------
PACMAN_OPTS=(-Syu --needed "$PKG")
if [ "$ASSUME_YES" -eq 1 ]; then
  PACMAN_OPTS+=(--noconfirm)
fi
echo
echo "Running: ${SUDO:+$SUDO }pacman ${PACMAN_OPTS[*]}"
# shellcheck disable=SC2086  # $SUDO is intentionally unquoted ("sudo" or empty)
$SUDO pacman "${PACMAN_OPTS[@]}"

# --- Verify ----------------------------------------------------------------
if ! pacman -Qi "$PKG" >/dev/null 2>&1; then
  echo "error: '$PKG' was installed but 'pacman -Qi $PKG' cannot find it." >&2
  exit 1
fi
echo
echo "✅ Jerry AI Desktop installed successfully."
echo "Launch Jerry from your app menu or run \`jerry\`."

# --- Optional launch -------------------------------------------------------
if [ "$LAUNCH" -eq 1 ]; then
  echo "Launching Jerry in the background..."
  nohup jerry >/dev/null 2>&1 &
fi

# --- Uninstall hint --------------------------------------------------------
echo
echo "To uninstall later:"
echo "  ${SUDO:+$SUDO }pacman -Rns $PKG"
echo "  then remove the [jerry-ai] block from $PACMAN_CONF (or restore ${BACKUP})."
