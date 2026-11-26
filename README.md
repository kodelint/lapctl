# lapctl

`lapctl` is a single Rust binary that turns a git repository into a reproducible macOS (Apple Silicon) developer laptop.

Run it on a fresh Mac to install toolchains, packages, dotfiles, app configs, and shell hooks. Run it again and it changes nothing.

## Bootstrap a Fresh Mac

```sh
curl -fsSL https://raw.githubusercontent.com/kodelint/lapctl/main/scripts/bootstrap.sh | sh
```

The bootstrap script installs Xcode Command Line Tools and Homebrew if missing, downloads the prebuilt `lapctl` binary with SHA256 verification, optionally clones your config repo (`LAPCTL_REPO_URL`), and runs `lapctl doctor` and `lapctl plan`.

## Five-Minute Quickstart

1. Initialize a config repository:

```sh
lapctl init --repo ~/devbox
```

2. Edit `packages.yaml`, `dotfiles.yaml`, `apps.yaml`, and `secrets.yaml` inside `~/devbox`, or adopt existing config files:

```sh
lapctl capture ghostty
lapctl capture ~/.zshrc
```

3. Resolve versions and SHA256 checksums into `lapctl.lock`:

```sh
lapctl lock --repo ~/devbox
```

4. Preview changes without mutating your laptop:

```sh
lapctl plan --repo ~/devbox
```

5. Apply the plan:

```sh
lapctl apply --repo ~/devbox
```

6. Verify two laptops match:

```sh
lapctl fingerprint --repo ~/devbox --json > laptop-a.json
# On the second laptop:
lapctl fingerprint --repo ~/devbox --diff laptop-a.json
```

## Repository Layout

```text
~/devbox/
  lapctl.yaml       # Root config: default_profile, profiles, host overlays, variables
  packages.yaml     # Toolchains, packages (cargo, brew, uv, go, url), post-install hooks
  dotfiles.yaml     # Managed dotfiles (link, render, copy)
  apps.yaml         # App installs, config files, and macOS XML plists
  secrets.yaml      # Required secret key names and unmanaged secret file paths (no values)
  lapctl.lock       # Committed lockfile written only by `lapctl lock`
  files/            # Dotfile sources and MiniJinja templates
  apps/             # App configuration files and XML plists
```

Uncommitted machine state lives outside the repo:

- `~/.local/state/lapctl/state.json` (ownership and last-written hashes)
- `~/.local/state/lapctl/backups/<timestamp>/` (backups taken before overwriting files)
- `~/.local/state/lapctl/logs/<timestamp>.log` (apply logs)
- `~/.cache/lapctl/downloads/<sha256>` (cached URL artifacts)
- `~/.config/lapctl/secrets.env` (mode `0600` local secrets, never committed)

## Configuration Reference

Export the full JSON Schema for editor validation and autocomplete:

```sh
lapctl schema > docs/schema.json
```

### `packages.yaml`

```yaml
toolchains:
  rust: { channel: "1.91.0", components: [rustfmt, clippy, rust-analyzer] }
  go: "1.25.4"
  python: "3.13.1"

packages:
  - { name: ripgrep, installer: cargo, version: "14.1.1" }
  - { name: ruff, installer: uv, version: "0.8.4" }
  - { name: golangci-lint, installer: go, module: github.com/golangci/golangci-lint/v2/cmd/golangci-lint, version: v2.6.0 }
  - { name: jq, installer: brew }
  - { name: ghostty, installer: brew, cask: true }
  - name: starship
    installer: url
    github: starship/starship
    version: latest
    asset: "starship-{arch}-apple-darwin.tar.gz"
    bin: starship

hooks:
  - name: bat-cache
    command: "bat cache --build"
    creates: ~/.cache/bat/themes.bin
    depends_on: [pkg:brew:bat]
```

### `dotfiles.yaml` and `apps.yaml`

- `link` (default): symlink into the repository.
- `render`: render a `MiniJinja` template using profile variables.
- `copy`: write a plain file and track its last-written SHA256 hash.

### `secrets.yaml`

```yaml
secrets_file: ~/.config/lapctl/secrets.env
shells: [zsh, bash]
required: [GITHUB_TOKEN, ANTHROPIC_API_KEY, NPM_TOKEN]
secret_files:
  - { path: ~/.aws/credentials, mode: "0600" }
```

Manage secrets locally (values are never printed except by piped `secrets env`):

```sh
lapctl secrets import /Volumes/USB/secrets.env
lapctl secrets set GITHUB_TOKEN
lapctl secrets list
lapctl secrets check
```

## Exit Codes

| Code | Meaning |
| --- | --- |
| `0` | Success, no changes pending, no drift, healthy doctor, or clean scan |
| `1` | Error, failed resource during apply, or secret found by `lapctl scan` |
| `2` | Changes pending (`plan`), drift (`status` / `fingerprint --diff`), missing secret (`secrets check`), or failed prerequisite (`doctor`) |

## Development

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

All unit, snapshot, property, and integration tests run offline against a fake `CommandRunner` and temporary `HOME` directories without mutating the host machine.
