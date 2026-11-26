# lapctl Tasks

Status values: `todo`, `in_progress`, `blocked`, `done`.

## M0: Contracts, Schema, and CI

| Task | Workstream | Status | Notes |
| --- | --- | --- | --- |
| Select maintained YAML crate and write ADR | M0 | done | Selected `serde-saphyr` in `docs/adr/0001-yaml-crate-selection.md` |
| Set up Cargo workspace and shared lints | M0 | done | Edition 2024, clippy pedantic, deny `unsafe_code` |
| Define `lapctl-core` traits and types | M0 | done | `Resource`, `Action`, `Installer`, `SecretProvider`, `CommandRunner`, `Fs`, `Engine`, errors |
| Implement `lapctl-config` schema and JSON Schema export | M0 | done | Profiles, host overlays, `miette` diagnostics, strict `deny_unknown_fields` |
| Scaffold remaining workspace crates | M0 | done | `lapctl-lock`, `lapctl-state`, `lapctl-installers`, `lapctl-files`, `lapctl-secrets`, `lapctl-cli` |
| Add CI workflow | M0 | done | `.github/workflows/ci.yml` and `deny.toml` |

## M1: Engine and Installers

| Task | Workstream | Status | Notes |
| --- | --- | --- | --- |
| Implement `cargo`, `uv`, and `go` installers with fixture tests | WS-A | done | Batched observation via `BatchObserver`, toolchain resources, and fixture tests |
| Implement `brew` and `url` installers with fixture tests | WS-B | done | Archives (`.tar.gz`, `.tar.xz`, `.zip`), GitHub releases, SHA256 cache, quarantine strip, dmg/pkg |
| Implement dotfiles `link`, `render`, and `copy` with drift detection | WS-C | done | `MiniJinja` render, unified diffs, last-written hashes, deny-list safe backups |
| Implement lock, state, planner, and executor | WS-D | done | Platform-keyed TOML lockfile, atomic JSON state, dependency-ordered engine |

## M2: Apps, Secrets, and CLI

| Task | Workstream | Status | Notes |
| --- | --- | --- | --- |
| Implement secrets file parser, shell loader hook, deny-list, and `scan` | WS-E | done | `secrecy`/`zeroize`, pre-commit hook, TTY guard, safe POSIX quoting |
| Implement macOS plist import/export and `capture` | WS-C | done | `defaults import/export`, `ignore_keys`, secret deny-list enforcement |
| Wire full CLI commands and UX standards | WS-D | done | `clap`, `miette`, `similar`, `dialoguer`, `clap_complete`, `insta` snapshots |
| Integration test suite and secret-leak release gate | M2 | done | Idempotency, two-machine fingerprint, and canary secret-leak tests passing |

## M3: Hardening

| Task | Workstream | Status | Notes |
| --- | --- | --- | --- |
| Implement `doctor`, `fingerprint --diff`, and `status --unmanaged` | M3 | done | Covers Xcode CLT, Homebrew, git, cargo, uv, go, disk space, network, repo |
| Implement post-install hooks with `creates`/`unless` guards | M3 | done | `PostInstallHookResource` in `lapctl-installers` |
| Write `scripts/bootstrap.sh` and release workflow for static binaries | M3 | done | `scripts/bootstrap.sh` (SHA256 verified) and `.github/workflows/release.yml` |
| Verify all CLI UX rules against `tests/ux-scenarios.md` | M3 | done | Mapped all 12 rules to `insta` snapshots and integration tests |
| End-to-end macOS VM tests | M3 | done | Scripted in `tests/e2e/run-tart-e2e.sh` (requires Tart macOS VM runner to execute) |
| Write `README.md` | M3 | done | Bootstrap one-liner, quickstart, config reference, exit codes, static `docs/schema.json` |

## M4: Dogfood

| Task | Workstream | Status | Notes |
| --- | --- | --- | --- |
| Migrate host laptop with `capture` and validate on wiped VM | M4 | todo | Owner: Roy |
