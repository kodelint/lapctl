# lapctl

[![CI](https://github.com/kodelint/lapctl/actions/workflows/ci.yml/badge.svg)](https://github.com/kodelint/lapctl/actions/workflows/ci.yml)
[![Release Workflow](https://github.com/kodelint/lapctl/actions/workflows/release.yml/badge.svg)](https://github.com/kodelint/lapctl/actions/workflows/release.yml)
[![Nightly E2E](https://github.com/kodelint/lapctl/actions/workflows/e2e-nightly.yml/badge.svg)](https://github.com/kodelint/lapctl/actions/workflows/e2e-nightly.yml)
[![Release](https://img.shields.io/github/v/release/kodelint/lapctl?display_name=tag)](https://github.com/kodelint/lapctl/releases)
[![Rust 1.89+](https://img.shields.io/badge/rust-1.89%2B-orange.svg)](https://www.rust-lang.org)
[![Platforms: macOS & Linux](https://img.shields.io/badge/platform-macOS%20%26%20Linux-black.svg)](https://github.com/kodelint/lapctl)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

<p align="center">
  <img src="assets/lapctl.png" alt="lapctl - Reproducible macOS and Linux dev machines from git" width="760" />
</p>

One Rust binary that builds a macOS or Linux dev machine from a git repo.

Declare your toolchains, packages, dotfiles, app configs, and secrets requirements in YAML. Run `lapctl apply` on a new Mac or Ubuntu box and it installs everything, backs up anything it touches, and locks exact versions. Run it again and it does nothing.

## Install

On a fresh macOS (Apple Silicon) or Linux (`x86_64` / `aarch64`) machine:

```sh
curl -fsSL https://raw.githubusercontent.com/kodelint/lapctl/main/scripts/bootstrap.sh | sh
```

That script installs baseline prerequisites (Xcode Command Line Tools and Homebrew on macOS, or `curl`/`git`/`tar` via `apt-get` on Ubuntu/Debian), downloads the release binary with SHA256 verification, optionally clones your config repo (`LAPCTL_REPO_URL`), and runs `lapctl doctor` and `lapctl plan`.

Or build from source (needs Rust 1.89+):

```sh
cargo build --release -p lapctl-cli
install -m 0755 target/release/lapctl ~/.local/bin/lapctl
```

## Day-to-day workflow

Most days you only need `plan`, `apply`, and `upgrade`. You don't have to run `lapctl lock` manually; `plan` previews new packages in memory, and `apply` writes `lapctl.lock` right after you confirm.

```sh
# 1. Start a config repo (once)
lapctl init --repo ~/devbox

# 2. Pull existing configs into the repo
lapctl capture ghostty
lapctl capture ~/.zshrc

# 3. Preview what would change (read-only)
lapctl plan --repo ~/devbox
lapctl plan --only dotfiles,apps
lapctl plan --skip 'pkg:brew:*'

# 4. Review the plan, confirm, update lapctl.lock, and apply
lapctl apply --repo ~/devbox

# 5. Check for newer upstream releases across brew, apt, cargo, go, uv, and GitHub
lapctl upgrade --check
lapctl upgrade --only cargo,go

# 6. Compare two machines
lapctl fingerprint --json > laptop-a.json
lapctl fingerprint --diff laptop-a.json
```

Pass `--locked` to `plan` or `apply` in CI if you want missing lock entries to fail hard. `lapctl lock` stays around for `--upgrade` and troubleshooting.

## Config layout

Your config lives in a normal git repo (default `~/devbox`, or `$LAPCTL_REPO`):

```text
~/devbox/
  lapctl.yaml     # Default profile, profile inheritance, variables, extra includes
  packages.yaml   # Toolchains (rust, go, python), packages, post-install hooks
  dotfiles.yaml   # Dotfiles (link, render, or copy)
  apps.yaml       # Desktop/CLI apps, their configs, and macOS XML plists
  secrets.yaml    # Required env var names and secret file paths (never values)
  lapctl.lock     # Pinned versions, URLs, commit SHAs, and SHA256 checksums
  files/          # Dotfile sources and MiniJinja templates
  apps/           # App configs, plists, and optional profile overlays
```

Machine-local state stays outside the repo:

- `~/.local/state/lapctl/state.json` (tracks ownership and last-written file hashes)
- `~/.local/state/lapctl/backups/<timestamp>/` (backups taken before overwriting any file)
- `~/.local/state/lapctl/logs/<timestamp>.log` (apply logs)
- `~/.cache/lapctl/downloads/<sha256>` (cached URL downloads)
- `~/.config/lapctl/secrets.env` (mode `0600` local secrets, never committed)

## Writing config

### Packages (`packages.yaml`)

Leave `version:` out to let `lapctl.lock` manage the pin and allow `lapctl upgrade` to bump it. Add `version: "x.y.z"` on any entry you want frozen. Use `os: [macos]` or `os: [linux]` when sharing one repo across both operating systems (`apt` packages are automatically skipped on macOS, and Homebrew casks and plists are skipped on Linux).

```yaml
toolchains:
  rust: { channel: "1.99.1", components: [rustfmt, clippy, rust-analyzer] }
  go: "1.26.4"
  python: "3.14.6"

packages:
  - { name: bat, installer: cargo }
  - { name: starship, installer: cargo, git: "https://github.com/kodelint/starship", branch: enable_git_user }
  - { name: gopls, installer: go, module: golang.org/x/tools/gopls }
  - { name: ruff, installer: uv }
  - { name: helix, installer: brew, os: [macos] }
  - { name: ripgrep, installer: apt, os: [linux] }
  - { name: warp, installer: brew, cask: true }
  - name: jaq
    installer: url
    github: 01mf02/jaq
    asset: "jaq-{arch}-apple-darwin"
    bin: jaq
    os: [macos]

hooks:
  - name: helix-lldb-dap-symlink
    command: 'mkdir -p "$HOME/.local/bin" && ln -sf "$(xcrun --find lldb-dap)" "$HOME/.local/bin/lldb-dap"'
    creates: ~/.local/bin/lldb-dap
    os: [macos]
```

### Dotfiles (`dotfiles.yaml` and `apps.yaml`)

Three delivery modes:

- `link` (default): symlink into the repo.
- `render`: render a MiniJinja template with profile and platform variables (`{{ email }}`, `{{ profile }}`, `{{ os }}`, `{{ arch }}`).
- `copy`: write a plain file and track its SHA256 hash in `state.json` (handy for apps like Zed that replace symlinks on save).

### Secrets (`secrets.yaml`)

Secret values never touch git. `secrets.yaml` only lists key names and file paths that must exist with mode `0600`:

```yaml
secrets_file: ~/.config/lapctl/secrets.env
shells: [zsh, bash]
required: [GITHUB_TOKEN, ANTHROPIC_API_KEY]
secret_files:
  - { path: ~/.aws/credentials, mode: "0600" }
```

Manage them locally:

```sh
lapctl secrets set GITHUB_TOKEN
lapctl secrets import /Volumes/USB/secrets.env
lapctl secrets list
lapctl secrets check
```

Your shell loads them on startup via `eval "$(lapctl secrets env --shell zsh)"`. That command takes a fast path that skips YAML parsing and finishes in a few milliseconds. `lapctl init` also installs a git pre-commit hook running `lapctl scan --staged` so secrets don't slip into a commit.

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Clean run: nothing pending, no drift, healthy doctor, or clean scan |
| `1` | Hard error, failed resource during apply/upgrade, or secret found by `scan` |
| `2` | Changes pending (`plan`), updates available (`upgrade --check`), drift (`status` / `fingerprint --diff`), missing secret (`secrets check`), or failed check (`doctor`) |

## Docs

- [Architecture overview](docs/architecture.md)
- [Architecture Decision Records](docs/adr/README.md)
- [Config JSON Schema](docs/schema.json) (regenerated with `lapctl schema`)

## Development

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo audit
```

Every test runs offline against a fake `CommandRunner`, fake `HttpFetcher`, and temporary `HOME` directory. Running `cargo test` never touches your machine.
