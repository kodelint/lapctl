#!/bin/sh
# Bootstrap a fresh Apple Silicon macOS laptop for lapctl.
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/kodelint/lapctl/main/scripts/bootstrap.sh | sh
# Optional environment variables:
#   LAPCTL_VERSION   Release tag to install (default: latest)
#   LAPCTL_REPO_URL  Git URL of your laptop config repo to clone into ~/devbox
#   LAPCTL_REPO      Target path for the config repo (default: ~/devbox)
#   LAPCTL_PROFILE   Profile name to check (default: base)

set -eu

REPO_SLUG="${LAPCTL_GITHUB_REPO:-kodelint/lapctl}"
INSTALL_DIR="${HOME}/.local/bin"
TARGET_REPO="${LAPCTL_REPO:-${HOME}/devbox}"
VERSION="${LAPCTL_VERSION:-latest}"

log() {
  printf '[lapctl-bootstrap] %s\n' "$1"
}

die() {
  printf '[lapctl-bootstrap] error: %s\n' "$1" >&2
  exit 1
}

if [ "$(uname -s)" != "Darwin" ]; then
  die "lapctl v1 supports macOS only"
fi

ARCH="$(uname -m)"
if [ "$ARCH" != "arm64" ]; then
  die "lapctl v1 ships prebuilt binaries for Apple Silicon (arm64); detected ${ARCH}"
fi
TRIPLE="aarch64-apple-darwin"

# 1. Xcode Command Line Tools
if ! xcode-select -p >/dev/null 2>&1; then
  log "Installing Xcode Command Line Tools..."
  xcode-select --install || true
  die "Finish the Xcode Command Line Tools prompt, then re-run this script."
fi

# 2. Homebrew
if ! command -v brew >/dev/null 2>&1; then
  log "Installing Homebrew..."
  /bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"
  if [ -x /opt/homebrew/bin/brew ]; then
    eval "$(/opt/homebrew/bin/brew shellenv)"
  fi
fi

# 3. Download prebuilt lapctl binary with SHA256 verification
mkdir -p "$INSTALL_DIR"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

if [ "$VERSION" = "latest" ]; then
  BASE_URL="https://github.com/${REPO_SLUG}/releases/latest/download"
else
  BASE_URL="https://github.com/${REPO_SLUG}/releases/download/${VERSION}"
fi

ARCHIVE="lapctl-${TRIPLE}.tar.gz"
SHA_FILE="${ARCHIVE}.sha256"

log "Downloading ${ARCHIVE}..."
curl -fsSL --retry 3 "${BASE_URL}/${ARCHIVE}" -o "${TMP_DIR}/${ARCHIVE}"
curl -fsSL --retry 3 "${BASE_URL}/${SHA_FILE}" -o "${TMP_DIR}/${SHA_FILE}"

log "Verifying SHA256 checksum..."
EXPECTED_SHA="$(awk '{print $1}' "${TMP_DIR}/${SHA_FILE}")"
ACTUAL_SHA="$(shasum -a 256 "${TMP_DIR}/${ARCHIVE}" | awk '{print $1}')"
if [ "$EXPECTED_SHA" != "$ACTUAL_SHA" ]; then
  die "Checksum mismatch: expected ${EXPECTED_SHA}, got ${ACTUAL_SHA}"
fi

tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "${TMP_DIR}"
install -m 0755 "${TMP_DIR}/lapctl" "${INSTALL_DIR}/lapctl"
xattr -d com.apple.quarantine "${INSTALL_DIR}/lapctl" >/dev/null 2>&1 || true

export PATH="${INSTALL_DIR}:${PATH}"
log "Installed lapctl to ${INSTALL_DIR}/lapctl"

# 4. Clone config repo if requested
if [ -n "${LAPCTL_REPO_URL:-}" ] && [ ! -d "$TARGET_REPO" ]; then
  log "Cloning ${LAPCTL_REPO_URL} into ${TARGET_REPO}..."
  git clone "$LAPCTL_REPO_URL" "$TARGET_REPO"
fi

# 5. Run doctor and plan
log "Running lapctl doctor..."
lapctl doctor --repo "$TARGET_REPO" || true

if [ -d "$TARGET_REPO" ]; then
  log "Running lapctl plan..."
  lapctl plan --repo "$TARGET_REPO" || true
  log "Review the plan above, then run: lapctl apply --repo ${TARGET_REPO}"
else
  log "Next: clone your config repo to ${TARGET_REPO} or run: lapctl init --repo ${TARGET_REPO}"
fi
