# ADR 0004: Linux Support (Ubuntu / Debian and Shared Config Repos)

## Status

Accepted

## Context

`lapctl` started as a macOS Apple Silicon tool, even though its core crates (`lapctl-core`, `lapctl-config`, `lapctl-lock`, `lapctl-state`, `lapctl-files`, `lapctl-secrets`) already compiled and passed tests on Linux. Running `lapctl` on Ubuntu or Debian machines had four gaps:

1. `Platform::current()` emitted `x86_64-unknown-linux` instead of the standard Rust triple `x86_64-unknown-linux-gnu` / `aarch64-unknown-linux-gnu`.
2. There was no Debian/Ubuntu `apt` backend.
3. Users sharing one config repository across a Mac and a Linux machine had no way to filter entries by OS (`os: [macos]` / `os: [linux]`), and macOS-only resources (Homebrew casks, plists, `.dmg`/`.pkg` URLs) would fail on Linux.
4. `lapctl doctor`, `scripts/bootstrap.sh`, and release builds only handled macOS.

## Decision

1. **First-class Linux targets**: `Platform` defines `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`, exposes `is_linux()`, and provides `matches_os_filter(&[String])` supporting `"macos"`, `"darwin"`, `"linux"`, or an exact target triple.
2. **APT backend (`installer: apt`)**:
   - Batched observation via one `dpkg-query -W -f=${Status}\t${Package}\t${Version}\n` call.
   - Unmanaged inspection via `apt-mark showmanual` intersected with `dpkg-query`, so `lapctl status --unmanaged` ignores base OS transitive dependencies.
   - Batched resolution and update checks via `apt-cache policy <names...>`.
   - Non-interactive installs, upgrades, and removals via `sudo apt-get` with `DEBIAN_FRONTEND=noninteractive` (`needs_sudo: true`).
   - Like Homebrew, rolling archive version drift produces a `Warn` unless `--strict` is set.
3. **Shared cross-platform config repos**:
   - Optional `os:` list on packages, apps, app installs, dotfiles, post-install hooks, and secret files.
   - Automatic platform skipping via `PackageSpec::applies_to(&platform)` (`apt` skipped on non-Linux, Homebrew `cask: true` skipped on non-macOS, plists skipped on non-macOS).
   - `lapctl.lock` preserves entries for other platforms so one lockfile holds macOS and Linux pins side by side.
   - `os` and `arch` template variables are injected into rendered dotfiles.
4. **Linux URL artifacts**: `UrlInstaller` supports `.deb` (via `sudo apt-get install -y <path>.deb`), `.AppImage` (installed to `~/.local/bin/<bin>` with mode `0755`), and `linux-gnu` / `linux-musl` Rust architecture templates, while skipping macOS `xattr` and `/Applications` scans on Linux.
5. **Cross-platform bootstrap and releases**: `scripts/bootstrap.sh` handles macOS (`arm64`) and Linux (`x86_64`, `aarch64`), and `.github/workflows/release.yml` publishes tarballs and `.sha256` files for all three targets.

## Consequences

- One `~/devbox` repo can provision both a MacBook and an Ubuntu workstation or VM without splitting repos.
- Non-Debian Linux distros can still use `cargo`, `go`, `uv`, `url`, dotfiles, templates, hooks, and secrets even without `apt`.
