# ADR 0003: Unified `lapctl upgrade` With `--check`, `--only`, and `--skip`

## Status
Accepted (2026-12-01)

## Context
Users want one command to check for newer upstream releases across all five package backends (`brew`, `cargo`, `go`, `uv`, `url`) and optionally upgrade selected packages while keeping `lapctl.lock` synchronized.

Previously:
- `lapctl lock --upgrade` only updated `lapctl.lock` for `brew` and floating `url` entries; `brew` upgrades were never executed automatically by `apply`.
- `cargo`, `go`, and `uv` required explicit pinned versions in `packages.yaml` and had no upstream version lookup.

## Decision
1. Extend the `Installer` trait in `lapctl-core` with additive default methods:
   - `latest_version(&self, spec, platform) -> CoreResult<Option<String>>`
   - `latest_versions_batch(&self, specs, platform) -> CoreResult<BTreeMap<ResourceId, String>>`
   - `upgrade(&self, pkg, ctx) -> CoreResult<()>` (defaults to `install`)
2. Share `Arc<dyn HttpFetcher>` (backed by `UreqFetcher` with macOS system CA trust) across `cargo` (crates.io + `git ls-remote`), `go` (`proxy.golang.org`), `uv` (PyPI JSON API), and `url` (GitHub `/releases/latest`), and batch `brew info --json=v2` for Homebrew.
3. Make `version` optional (or `"latest"`) for `cargo`, `go`, and `uv` so `lapctl.lock` can serve as the single version pin while keeping explicit `version:` fields in YAML honored as hard pins.
4. Add `lapctl upgrade [--only ...] [--skip ...] [--check] [--yes] [--json]`:
   - `--check` fetches upstream versions read-only, prints a table of outdated packages (including pinned ones), and exits `2` when updates exist or `0` when up to date.
   - Without `--check`, shows the upgrade plan, asks confirmation (unless `--yes`), upgrades each package with live streaming output, and persists updated `lapctl.lock` entries for every succeeded upgrade.
