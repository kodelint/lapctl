#!/bin/sh
# Bootstrap a fresh macOS or Linux (Ubuntu/Debian, etc.) machine for lapctl.
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/kodelint/lapctl/main/scripts/bootstrap.sh | sh
# Optional environment variables:
#   LAPCTL_VERSION   Release tag to install (default: latest)
#   LAPCTL_REPO_URL  Git URL of your config repo to clone into ~/devbox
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

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    die "neither sha256sum nor shasum found on PATH"
  fi
}

OS="$(uname -s)"
ARCH="$(uname -m)"

case "${OS}:${ARCH}" in
  Darwin:arm64)
    TRIPLE="aarch64-apple-darwin"
    ;;
  Linux:x86_64|Linux:amd64)
    TRIPLE="x86_64-unknown-linux-gnu"
    ;;
  Linux:aarch64|Linux:arm64)
    TRIPLE="aarch64-unknown-linux-gnu"
    ;;
  *)
    die "unsupported platform ${OS}/${ARCH} (supported: macOS arm64, Linux x86_64, Linux aarch64)"
    ;;
esac

# 1. Platform prerequisites
if [ "$OS" = "Darwin" ]; then
  if ! xcode-select -p >/dev/null 2>&1; then
    log "Installing Xcode Command Line Tools..."
    xcode-select --install || true
    die "Finish the Xcode Command Line Tools prompt, then re-run this script."
  fi

  if ! command -v brew >/dev/null 2>&1; then
    log "Installing Homebrew..."
    /bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"
    if [ -x /opt/homebrew/bin/brew ]; then
      eval "$(/opt/homebrew/bin/brew shellenv)"
    fi
  fi
elif [ "$OS" = "Linux" ]; then
  MISSING_PKGS=""
  for bin_pkg in curl:curl tar:tar git:git; do
    BIN="${bin_pkg%%:*}"
    PKG="${bin_pkg#*:}"
    if ! command -v "$BIN" >/dev/null 2>&1; then
      MISSING_PKGS="${MISSING_PKGS} ${PKG}"
    fi
  done
  if [ -n "$MISSING_PKGS" ]; then
    if command -v apt-get >/dev/null 2>&1; then
      log "Installing missing prerequisites via apt-get:${MISSING_PKGS}"
      SUDO=""
      if [ "$(id -u)" -ne 0 ] && command -v sudo >/dev/null 2>&1; then
        SUDO="sudo"
      fi
      $SUDO apt-get update -qq
      # shellcheck disable=SC2086
      DEBIAN_FRONTEND=noninteractive $SUDO apt-get install -y --no-install-recommends $MISSING_PKGS ca-certificates
    else
      die "missing required commands:${MISSING_PKGS}; install them with your package manager and re-run"
    fi
  fi
fi

# 2. Download prebuilt lapctl binary with SHA256 verification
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
ACTUAL_SHA="$(sha256_of "${TMP_DIR}/${ARCHIVE}")"
if [ "$EXPECTED_SHA" != "$ACTUAL_SHA" ]; then
  die "Checksum mismatch: expected ${EXPECTED_SHA}, got ${ACTUAL_SHA}"
fi

tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "${TMP_DIR}"
install -m 0755 "${TMP_DIR}/lapctl" "${INSTALL_DIR}/lapctl"
if [ "$OS" = "Darwin" ]; then
  xattr -d com.apple.quarantine "${INSTALL_DIR}/lapctl" >/dev/null 2>&1 || true
fi

export PATH="${INSTALL_DIR}:${PATH}"
log "Installed lapctl to ${INSTALL_DIR}/lapctl"
case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *) log "Add ${INSTALL_DIR} to your PATH in ~/.bashrc or ~/.zshrc." ;;
esac

# 3. Clone config repo if requested
if [ -n "${LAPCTL_REPO_URL:-}" ] && [ ! -d "$TARGET_REPO" ]; then
  log "Cloning ${LAPCTL_REPO_URL} into ${TARGET_REPO}..."
  git clone "$LAPCTL_REPO_URL" "$TARGET_REPO"
fi

# 4. Run doctor and plan
log "Running lapctl doctor..."
lapctl doctor --repo "$TARGET_REPO" || true

if [ -d "$TARGET_REPO" ]; then
  log "Running lapctl plan..."
  lapctl plan --repo "$TARGET_REPO" || true
  log "Review the plan above, then run: lapctl apply --repo ${TARGET_REPO}"
else
  log "Next: clone your config repo to ${TARGET_REPO} or run: lapctl init --repo ${TARGET_REPO}"
fi
