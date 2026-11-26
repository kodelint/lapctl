# CLI UX Verification Scenarios

Every CLI UX rule from the `lapctl` specification is mapped below to automated snapshot or integration coverage.

| Rule # | Requirement | Automated Coverage |
| --- | --- | --- |
| 1 | Fast parallel `observe` (<2s) and spinner on slow TTY runs | `Engine::observe_all` (`std::thread::scope`) + `BatchObserver`; spinner in `cmd_plan` when TTY |
| 2 | One-line no-op: `Nothing to do. This laptop matches lapctl.lock.` + exit 0 | `release_gate_idempotency` in `crates/lapctl-cli/tests/integration.rs` |
| 3 | Actionable errors with YAML file:line:col carets, "did you mean", friendly panic hook | `binary_init_secrets_scan_schema_completions_and_config_error` in `cli_binary.rs`, `rejects_unknown_installer_with_did_you_mean` in `lapctl-config` |
| 4 | Apply shows per-action status, summary, and logs to `~/.local/state/lapctl/logs/` | `release_gate_idempotency` + log file check in `release_gate_no_secret_leaks_and_fast_secrets_env` |
| 5 | Coloured unified diffs for dotfile/app changes, trimmed with `--full`, never diff secrets | `dotfile::tests::render_mode_detects_local_drift_and_backs_up_on_force` + `output::write_plan` |
| 6 | Interactive drift resolution in `lapctl status` | `cmd_status` TTY menu (`Keep mine`, `Take repo version`, `Show diff`, `Skip`) |
| 7 | Resource IDs work with `--only` and `--skip` everywhere | `ux_rules_non_tty_apply_only_skip_doctor_unmanaged_prune_init` in `integration.rs` |
| 8 | Safe confirmations (`y/N`, typed confirmation for destructive actions, non-TTY requires `--yes`) | `ux_rules_non_tty_apply_only_skip_doctor_unmanaged_prune_init` in `integration.rs` |
| 9 | Scriptable `--json` with `schema_version`, stdout/stderr split, exit codes `0`/`1`/`2`, `NO_COLOR` | `ux_plan_snapshots_plain_color_and_json` (`plan_json.snap`, `plan_plain_ascii.snap`, `plan_color_tty.snap`) |
| 10 | No-args shows 5 daily commands, `--help` has examples, `completions zsh\|bash` | `no_args_overview.snap` + `binary_init_secrets_scan_schema_completions_and_config_error` |
| 11 | Guided `init` (<=3 questions) and `doctor` checklist with exact fix commands | `ux_rules_non_tty_apply_only_skip_doctor_unmanaged_prune_init` + `cmd_doctor` |
| 12 | Consistent flags, `--ascii` fallback, no emoji | `plan_plain_ascii.snap` + `plan_color_tty.snap` |
