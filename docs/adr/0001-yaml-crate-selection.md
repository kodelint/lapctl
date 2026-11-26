# ADR 0001: Select `serde-saphyr` as the YAML Crate

- **Date:** 2026-11-26
- **Status:** Accepted

## Context

`serde_yaml` is archived and unmaintained. `lapctl` needs a maintained YAML parser that integrates with `serde`, rejects unknown fields strictly, and provides line and column locations for `miette` diagnostics.

## Options Considered

1. **`serde-saphyr` (2.2.0):** Pure Rust, `#![forbid(unsafe_code)]`, built on the actively maintained `saphyr` YAML 1.2 parser, supports `serde`, actively updated (November 2026), over 23M downloads on crates.io, and reports source locations on parse errors.
2. **`serde_yml` (0.0.13):** Fork of `serde_yaml` still on 0.0.x with libyaml bindings and less active maintenance.
3. **`serde_yaml_ng` (0.10.0):** Fork of `serde_yaml` with no releases since May 2024.

## Decision

Use `serde-saphyr` (`2.2`) across the workspace.

## Consequences

- Pure Rust YAML parsing with no C `libyaml` dependency.
- Compatible with `#![deny(unsafe_code)]` workspace-wide.
- Parse errors carry line and column information that `lapctl-config` maps into `miette` diagnostics.
