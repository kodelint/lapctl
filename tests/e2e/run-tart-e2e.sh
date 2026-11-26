#!/bin/sh
# End-to-end macOS VM verification harness using Tart on Apple Silicon.
# Requires: tart (https://tart.run) and a base macOS image (default: ghcr.io/cirruslabs/macos-sequoia-base:latest).
#
# Verifies all three v1 release gates on two clean macOS VMs:
#   1. Fresh `lapctl apply` succeeds and second `lapctl apply` is a 0-action no-op (`plan` exits 0).
#   2. Two independent VMs built from the same config + lockfile produce identical `lapctl fingerprint`.
#   3. Canary secret value never leaks into repo, lock, state, logs, or backups.

set -eu

BASE_IMAGE="${TART_BASE_IMAGE:-ghcr.io/cirruslabs/macos-sequoia-base:latest}"
VM_A="lapctl-e2e-a-$$"
VM_B="lapctl-e2e-b-$$"
BIN_PATH="${LAPCTL_BIN:-target/release/lapctl}"

cleanup() {
  tart stop "$VM_A" >/dev/null 2>&1 || true
  tart stop "$VM_B" >/dev/null 2>&1 || true
  tart delete "$VM_A" >/dev/null 2>&1 || true
  tart delete "$VM_B" >/dev/null 2>&1 || true
}
trap cleanup EXIT

if ! command -v tart >/dev/null 2>&1; then
  echo "error: tart is not installed (install with: brew install cirruslabs/cli/tart)" >&2
  exit 1
fi

if [ ! -x "$BIN_PATH" ]; then
  echo "Building release binary..."
  cargo build --release -p lapctl-cli
fi

echo "Cloning clean VMs from ${BASE_IMAGE}..."
tart clone "$BASE_IMAGE" "$VM_A"
tart clone "$BASE_IMAGE" "$VM_B"

run_vm_suite() {
  vm="$1"
  fp_out="$2"
  tart run --no-graphics "$vm" &
  sleep 15
  ip="$(tart ip "$vm")"
  scp -o StrictHostKeyChecking=no "$BIN_PATH" "admin@${ip}:/tmp/lapctl"
  ssh -o StrictHostKeyChecking=no "admin@${ip}" '
    set -eu
    mkdir -p ~/.local/bin ~/devbox/files/zsh
    mv /tmp/lapctl ~/.local/bin/lapctl
    chmod 0755 ~/.local/bin/lapctl
    export PATH="$HOME/.local/bin:$PATH"
    lapctl init --repo ~/devbox --yes
    printf "export EDITOR=zed\n" > ~/devbox/files/zsh/.zshrc
    printf "dotfiles:\n  - { path: ~/.zshrc, source: files/zsh/.zshrc }\n" > ~/devbox/dotfiles.yaml
    printf "GITHUB_TOKEN=LAPCTL_CANARY_9f2c\n" > /tmp/in.env
    lapctl secrets import /tmp/in.env --repo ~/devbox
    rm -f /tmp/in.env
    lapctl apply --repo ~/devbox --yes
    lapctl plan --repo ~/devbox
    if grep -rn "LAPCTL_CANARY_9f2c" ~/devbox ~/.local/state/lapctl 2>/dev/null; then
      echo "FAIL: canary leaked" >&2
      exit 1
    fi
    lapctl fingerprint --repo ~/devbox --json
  ' > "$fp_out"
  tart stop "$vm"
}

FP_A="$(mktemp)"
FP_B="$(mktemp)"
run_vm_suite "$VM_A" "$FP_A"
run_vm_suite "$VM_B" "$FP_B"

HASH_A="$(jq -r .hash "$FP_A")"
HASH_B="$(jq -r .hash "$FP_B")"
echo "VM A fingerprint: ${HASH_A}"
echo "VM B fingerprint: ${HASH_B}"
if [ "$HASH_A" != "$HASH_B" ]; then
  echo "FAIL: fingerprints do not match" >&2
  exit 1
fi
echo "PASS: idempotency, two-VM fingerprint, and secret-leak checks succeeded."
