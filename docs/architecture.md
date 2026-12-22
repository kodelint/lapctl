# Architecture

`lapctl` follows a Terraform-style state loop: read config, inspect the live machine, compute a minimal ordered plan, show it, and apply only what drifted. Everything is built around trait boundaries so the full test suite runs offline without mutating the host.

## Execution flow

```text
  YAML config (~/devbox)          Live machine (~, brew, apt, cargo, /Applications)
            |                                         |
            v                                         v
     [lapctl-config]                         [Resource::observe]
   merge profiles & vars                     (parallel scoped threads,
            |                                 batched per package mgr)
            v                                         |
      [lapctl-lock]                                   |
   auto-resolve missing                               |
    or check --locked                                 |
            |                                         |
            +--------------------+--------------------+
                                 v
                         [Engine::plan]
                    topological sort (petgraph)
                     + --only / --skip filter
                                 |
                                 v
                       Render plan + confirm
                  (y/N, or type `overwrite` if destructive)
                                 |
                                 v
                     [Engine::apply_with_progress]
                  stream [ok]/[skip]/[fail] per resource
                                 |
                                 v
                  Save lapctl.lock, state.json, logs
```

Observation runs in parallel using `std::thread::scope`. Package managers are expensive to call one package at a time, so `BatchObserver` wraps each installer's `observe()` inside a `OnceLock`. Whether you have 5 Brew packages or 60, `brew info --json=v2 --installed` runs once per invocation.

Applying runs sequentially in topological order (toolchains first, then packages, then app configs and hooks). A failure in one resource is recorded and isolated; independent resources still run.

## Workspace crates

The repo is an 8-crate Cargo workspace with `unsafe_code = "deny"` and `clippy::pedantic` enabled across all crates.

| Crate | Responsibility |
| --- | --- |
| `lapctl-core` | Core traits (`Resource`, `Installer`, `CommandRunner`, `Fs`), `Engine`, DAG topo sort, `Plan`, `ApplyReport`, and `MachineFingerprint`. Knows nothing about YAML, CLI args, or concrete package managers. |
| `lapctl-config` | Strict YAML parsing (`serde-saphyr`), profile inheritance, extra `includes:` overlays, duplicate-installer checks, `miette` diagnostics with "did you mean?" hints, and JSON Schema export. |
| `lapctl-lock` | `lapctl.lock` TOML model, platform-keyed lookups (`aarch64-apple-darwin`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`), stale/missing detection, and batched lock resolution. |
| `lapctl-state` | Local `state.json` tracking ownership and last-written hashes, orphan detection for `lapctl prune`, and timestamped file backups with secret deny-list checks. |
| `lapctl-installers` | Six package backends (`brew`, `apt`, `cargo`, `uv`, `go`, `url`), language toolchains (`rustup`, `go`, `uv python`), guarded hooks (`creates` / `unless`), and `BatchObserver`. |
| `lapctl-files` | Dotfile management (`link`, `render` via MiniJinja, `copy`), `lapctl capture`, and macOS XML plist sync with noisy-key filtering. |
| `lapctl-secrets` | Mode-`0600` local env file parser/writer, shell loader hook (`~/.zshrc`, `~/.bashrc`, `~/.bash_profile`), secret deny-list, and git pre-commit leak scanner. |
| `lapctl-cli` | Clap CLI, subcommands (`init`, `plan`, `apply`, `upgrade`, `status`, `capture`, `secrets`, `prune`, `fingerprint`, `doctor`, `scan`, `lock`, `completions`, `schema`), streaming terminal UI, and JSON output. |

Dependency direction flows strictly downward: `lapctl-cli` wires the leaf crates together; none of the domain crates depend on `lapctl-cli` or on each other unless needed (for example `lapctl-lock` reads `LoadedConfig` from `lapctl-config`).

## Locking and upgrades

Two files separate intent from exact pins:

- **YAML (`packages.yaml`, `apps.yaml`)** says what you want. `version:` is optional on every installer. Omit it to let `lapctl.lock` hold the pin; set `version: "x.y.z"` if you want a package frozen even during upgrades.
- **Lockfile (`lapctl.lock`)** stores exact resolved versions, download URLs, SHA256 digests, and git commit SHAs keyed by `(resource_id, platform)`.

Day to day, you don't run `lapctl lock`:

- `lapctl plan` checks `missing_or_stale_packages()`. If everything is locked, it makes zero network calls. If something is new or changed, it resolves the delta in memory for preview without touching `lapctl.lock`.
- `lapctl apply` runs the same plan, asks for confirmation, writes the updated `lapctl.lock`, and executes.
- Passing `--locked` turns missing or stale entries into a hard error listing every missing package at once.

`lapctl upgrade` queries upstream registries in parallel:

- **Homebrew**: `brew update` + two batched `brew info --json=v2` calls (formulae, casks), upgrades with `brew upgrade` / `brew upgrade --cask`.
- **APT (Debian/Ubuntu)**: `apt-cache policy` in one batched call, `dpkg-query` for installed state, `apt-mark showmanual` for `status --unmanaged`, and non-interactive `sudo apt-get install -y --only-upgrade`.
- **Cargo**: `crates.io` sparse index for registry crates, `git ls-remote` + `.crates2.json` commit SHAs for `git:` crates (with `--force` on upgrade).
- **Go**: `proxy.golang.org/<module>/@latest` (walking up sub-packages like `.../cmd/goimports` to find the module root).
- **uv**: PyPI JSON API, upgrades with `uv tool install <pkg>==<ver> --force`.
- **URL**: GitHub `/releases/latest` metadata for `--check` (no large download until you actually upgrade), SHA256 verification, atomic swap via `ditto` for macOS `.app`/`.dmg` bundles, `sudo apt-get install -y` for `.deb`, and `~/.local/bin` installs for raw binaries, archives, and `.AppImage`.

`lapctl upgrade --check` is read-only. Actual upgrades write `lapctl.lock` only for packages that succeeded.

## Files, drift, and backups

Every file managed by `lapctl-files` records its last-written SHA256 hash in `~/.local/state/lapctl/state.json`.

- If a `copy` or `render` file changes on disk compared to `state.json`, `plan` stops with `NeedsAttention` and shows a unified diff instead of silently clobbering your edit.
- Passing `--force` turns that into a destructive update, backs up the existing file under `~/.local/state/lapctl/backups/<timestamp>/`, and requires typing `overwrite` to confirm.
- Converting an existing plain file into a `link` whose content already matches the repo still creates a backup, but only asks for normal `y/N` confirmation.

## Secrets defense in depth

Secret values never enter git or `lapctl` logs:

1. Values are wrapped in `secrecy::SecretString` and zeroized on drop.
2. `SecretStore::save` enforces `0600` permissions on `~/.config/lapctl/secrets.env` (or your custom `secrets_file`).
3. `build_deny_list` builds a canonical list of secret file paths. Backups, `capture`, and dotfile writes all refuse any path on that list.
4. `lapctl scan --staged` runs as a git pre-commit hook to catch leaked keys and tokens before commit.
5. `lapctl secrets env` refuses to print values to an interactive TTY unless `--unsafe-print` is passed, and takes a direct fast path in `run_cli()` before Clap or YAML loading so shell startup stays under ~10ms.

## URL downloads and corporate proxies

`UreqFetcher` uses `rustls-platform-verifier`, so TLS trusts the system certificate store on both macOS and Linux (including corporate MITM CAs). Downloads of 1 MB or more render a live `MB/s` progress bar on TTY stderr and verify SHA256 before extraction. On macOS, `lapctl` strips `com.apple.quarantine` and swaps `.app` bundles atomically via `ditto`; on Linux, `.deb` packages install via `sudo apt-get install -y` and `.AppImage` / archive binaries land in `~/.local/bin`.

## Offline testing strategy

All side effects sit behind three traits:

- `CommandRunner` (`SystemCommandRunner` in production, `FakeCommandRunner` in tests)
- `Fs` (`LocalFs` rooted at a temp dir in tests)
- `HttpFetcher` (`UreqFetcher` in production, `FakeHttpFetcher` in tests)

`UrlInstaller` also accepts a custom `applications_dir` so `.app` and `.dmg` tests never touch `/Applications`. Integration tests in `crates/lapctl-cli/tests/integration.rs` cover idempotency, two-machine fingerprint parity, canary secret leak scanning, auto-lock, upgrades, and `insta` CLI snapshots without network access or host mutations.

## Automated semantic releases

Pushes to `main` that modify code (`crates/`, `Cargo.toml`, `Cargo.lock`, or `scripts/bootstrap.sh`) run `.github/workflows/release.yml`. Non-code pushes (`docs/`, `README.md`, `.github/`, `LICENSE`) never trigger a release or bump a version.

`scripts/next-version.py` reads Conventional Commits touching code paths since the last `vX.Y.Z` tag:

- `feat!:` or `BREAKING CHANGE:` bumps **major**
- `feat:` bumps **minor**
- `fix:`, `perf:`, or `refactor:` bumps **patch**
- `docs:`, `chore:`, `ci:`, `test:`, `style:`, or `build:` produces no release

When a bump is needed, CI updates `Cargo.toml` and `Cargo.lock`, tags `vX.Y.Z`, runs `fmt` / `clippy` / `test`, builds release archives and `.sha256` files for `aarch64-apple-darwin`, `x86_64-unknown-linux-gnu`, and `aarch64-unknown-linux-gnu`, and publishes one GitHub Release with generated notes.

