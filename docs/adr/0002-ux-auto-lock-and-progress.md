# ADR 0002: Streaming Apply Progress and Optional Auto-Lock Workflow

- **Date:** 2026-11-27
- **Status:** Accepted

## Context

Dogfooding `lapctl` on a real developer Mac surfaced two core workflow friction points:

1. Requiring a separate manual `lapctl lock` before every `lapctl plan` or `lapctl apply` adds unnecessary ceremony during day-to-day edits. Users expect `plan` and `apply` to work directly after editing YAML, while still keeping `lapctl.lock` committed and deterministic (similar to Cargo and `uv`).
2. `Engine::apply` executes every resource before returning an `ApplyReport`, leaving the terminal silent during long `cargo install` or `.dmg` downloads.

## Decision

1. Add a backwards-compatible `Engine::apply_with_progress` method in `lapctl-core` that invokes a progress callback before and after each resource executes (`ApplyEvent::Starting` / `ApplyEvent::Finished`). Existing `Engine::apply` delegates to it.
2. Add an optional `Installer::resolve_batch` default method in `lapctl-core` (defaulting to calling `resolve` per item) so `BrewInstaller` can batch `brew info --json=v2` into one process per run instead of one process per package.
3. Make `lapctl plan` and `lapctl apply` automatically resolve missing or version-changed entries against `lapctl.lock` by default:
   - `plan` resolves missing entries in memory without mutating `lapctl.lock` and notes that `apply` will update the lockfile.
   - `apply` runs `plan` first, shows the full plan, asks confirmation, then writes the updated `lapctl.lock` and executes with live progress.
   - Passing `--locked` enforces strict lockfile checking and lists all missing lock entries at once.
   - `lapctl lock` remains available for explicit upgrades (`--upgrade`) and troubleshooting.

## Consequences

- Existing callers of `Engine::apply` and `Installer` remain source-compatible.
- Day-to-day usage simplifies to editing YAML, running `plan`, and running `apply`.
- Identical-laptop reproducibility is preserved because `apply` keeps `lapctl.lock` updated and `--locked` enforces zero drift in CI.
