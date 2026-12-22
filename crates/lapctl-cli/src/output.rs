//! Terminal-aware formatting for plans, summaries, diffs, doctor checklists, and JSON schemas.

use std::collections::BTreeMap;
use std::io::Write;

use lapctl_core::{
    ActionKind, ApplyReport, FingerprintDiff, FingerprintDiffKind, MachineFingerprint, Plan,
    PlannedAction, ResourceResult,
};
use owo_colors::OwoColorize;
use serde::Serialize;

use crate::Cli;

/// Controls color and symbol style based on TTY, `NO_COLOR`, `--no-color`, and `--ascii`.
#[derive(Debug, Clone, Copy)]
pub struct RenderStyle {
    /// Emit ANSI escape codes when true.
    pub color: bool,
    /// Use Unicode arrow `→` instead of ASCII `->` when true.
    pub unicode: bool,
}

impl RenderStyle {
    /// Derive terminal rendering settings from CLI flags, environment, and TTY detection.
    pub fn from_cli(cli: &Cli, stdout_is_tty: bool) -> Self {
        let env_no_color = std::env::var_os("NO_COLOR").is_some();
        let color = stdout_is_tty && !cli.no_color && !env_no_color && !cli.json;
        let unicode = !cli.ascii;
        Self { color, unicode }
    }

    /// Return the arrow separator respecting `--ascii`.
    pub fn arrow(self) -> &'static str {
        if self.unicode { "→" } else { "->" }
    }
}

/// Write the concise 5-command overview shown when `lapctl` runs with no arguments.
pub fn write_quick_overview(w: &mut dyn Write, style: &RenderStyle) -> std::io::Result<()> {
    let title = if style.color {
        "lapctl".bold().to_string()
    } else {
        "lapctl".to_string()
    };
    writeln!(
        w,
        "{title}: reproducible macOS & Linux setup from a git repo.\n"
    )?;
    writeln!(w, "Common commands:")?;
    writeln!(w, "  lapctl plan       Preview changes against lapctl.lock")?;
    writeln!(w, "  lapctl apply      Apply planned changes with backups")?;
    writeln!(w, "  lapctl status     Check drift and resolve local edits")?;
    writeln!(w, "  lapctl lock       Resolve versions into lapctl.lock")?;
    writeln!(
        w,
        "  lapctl secrets    Manage local secrets and shell hook\n"
    )?;
    writeln!(w, "Run `lapctl --help` for all commands and options.")
}

/// Versioned JSON envelope for `lapctl plan --json`.
#[derive(Debug, Serialize)]
pub struct PlanJson<'a> {
    /// Schema version (`1`).
    pub schema_version: u32,
    /// Number of observed resources.
    pub observed_count: usize,
    /// Observation duration in milliseconds.
    pub duration_ms: u64,
    /// Action counts summary.
    pub counts: lapctl_core::PlanCounts,
    /// Ordered planned actions.
    pub actions: &'a [PlannedAction],
}

/// Render a [`Plan`] to `w` in either JSON or grouped Terraform-style human format.
pub fn write_plan(
    w: &mut dyn Write,
    plan: &Plan,
    style: &RenderStyle,
    as_json: bool,
    show_full_diffs: bool,
) -> std::io::Result<()> {
    if as_json {
        let payload = PlanJson {
            schema_version: 1,
            observed_count: plan.observed_count,
            duration_ms: plan.duration_ms,
            counts: plan.counts(),
            actions: &plan.actions,
        };
        let rendered = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into());
        return writeln!(w, "{rendered}");
    }

    if plan.is_empty() {
        let msg = "Nothing to do. This laptop matches lapctl.lock.";
        if style.color {
            return writeln!(w, "{}", msg.green());
        }
        return writeln!(w, "{msg}");
    }

    let secs = f64::from(u32::try_from(plan.duration_ms).unwrap_or(u32::MAX)) / 1000.0;
    writeln!(
        w,
        "Observing {} resources... done ({secs:.1}s)\n",
        plan.observed_count
    )?;

    // Group actions by display heading in deterministic section order.
    let order = [
        "Toolchains",
        "Packages",
        "Dotfiles",
        "Apps",
        "Secrets",
        "Hooks",
    ];
    let mut grouped: BTreeMap<&'static str, Vec<&PlannedAction>> = BTreeMap::new();
    for action in &plan.actions {
        grouped
            .entry(action.kind.group_heading())
            .or_default()
            .push(action);
    }

    let max_id_len = plan
        .actions
        .iter()
        .map(|a| a.id.as_str().len())
        .max()
        .unwrap_or(20)
        .clamp(20, 42);

    for heading in order {
        let Some(items) = grouped.get(heading) else {
            continue;
        };
        write_plan_group(w, heading, items, max_id_len, *style, show_full_diffs)?;
    }

    let c = plan.counts();
    writeln!(w)?;
    writeln!(
        w,
        "Plan: {} to install, {} to change, {} to remove, {} need you.",
        c.to_install, c.to_change, c.to_remove, c.needs_attention
    )?;
    if c.warnings > 0 {
        writeln!(
            w,
            "Warnings: {} (pass --strict to treat as errors).",
            c.warnings
        )?;
    }
    if plan.has_executable_actions() {
        writeln!(w, "Run lapctl apply to execute.")?;
    }
    Ok(())
}

fn write_plan_group(
    w: &mut dyn Write,
    heading: &str,
    items: &[&PlannedAction],
    max_id_len: usize,
    style: RenderStyle,
    show_full_diffs: bool,
) -> std::io::Result<()> {
    let arrow = style.arrow();
    if style.color {
        writeln!(w, "{}", heading.bold())?;
    } else {
        writeln!(w, "{heading}")?;
    }

    for item in items {
        let sym = color_symbol(item.action, item.destructive, style.color);
        let id_padded = format!("{:<width$}", item.id.as_str(), width = max_id_len);
        let summary = item.summary.replace("->", arrow);
        let sudo_tag = if item.needs_sudo { " [sudo]" } else { "" };

        if let Some(rem) = &item.remediation {
            writeln!(w, "  {sym} {id_padded}  {summary}{sudo_tag} {arrow} {rem}")?;
        } else {
            writeln!(w, "  {sym} {id_padded}  {summary}{sudo_tag}")?;
        }

        if let Some(detail) = &item.detail
            && !detail.is_empty()
        {
            let lines: Vec<&str> = detail.lines().collect();
            let limit = if show_full_diffs { lines.len() } else { 12 };
            for line in lines.iter().take(limit) {
                write_diff_line(w, line, style.color)?;
            }
            if lines.len() > limit {
                writeln!(
                    w,
                    "      ... ({} more lines; pass --full to see all)",
                    lines.len() - limit
                )?;
            }
        }
    }
    Ok(())
}

fn color_symbol(action: ActionKind, destructive: bool, color: bool) -> String {
    let sym = action.symbol();
    if !color {
        return sym.to_string();
    }
    if destructive || action == ActionKind::Remove {
        return sym.red().bold().to_string();
    }
    match action {
        ActionKind::Install => sym.green().bold().to_string(),
        ActionKind::Update => sym.yellow().bold().to_string(),
        ActionKind::Remove => sym.red().bold().to_string(),
        ActionKind::NeedsAttention | ActionKind::Warn => sym.magenta().bold().to_string(),
    }
}

fn write_diff_line(w: &mut dyn Write, line: &str, color: bool) -> std::io::Result<()> {
    if !color {
        return writeln!(w, "      {line}");
    }
    if line.starts_with('+') {
        writeln!(w, "      {}", line.green())
    } else if line.starts_with('-') {
        writeln!(w, "      {}", line.red())
    } else {
        writeln!(w, "      {}", line.dimmed())
    }
}

/// Write one formatted line for a completed or skipped resource during `lapctl apply`.
pub fn write_apply_result_line(
    w: &mut dyn Write,
    res: &ResourceResult,
    style: &RenderStyle,
) -> std::io::Result<()> {
    match res {
        ResourceResult::Applied(outcome) => {
            let tag = if style.color {
                "ok".green().to_string()
            } else {
                "ok".to_string()
            };
            if let Some(bak) = &outcome.backup_path {
                writeln!(
                    w,
                    "  [{tag}] {} ({}, backup: {})",
                    outcome.id,
                    outcome.message,
                    bak.display()
                )
            } else {
                writeln!(w, "  [{tag}] {} ({})", outcome.id, outcome.message)
            }
        }
        ResourceResult::Skipped { id, reason } => {
            let tag = if style.color {
                "skip".yellow().to_string()
            } else {
                "skip".to_string()
            };
            writeln!(w, "  [{tag}] {id} ({reason})")
        }
        ResourceResult::Failed { id, error } => {
            let tag = if style.color {
                "fail".red().bold().to_string()
            } else {
                "fail".to_string()
            };
            writeln!(w, "  [{tag}] {id}: {error}")
        }
    }
}

/// Write the final tally line after all resources finish applying.
pub fn write_apply_summary(w: &mut dyn Write, report: &ApplyReport) -> std::io::Result<()> {
    writeln!(
        w,
        "\nApply complete: {} succeeded, {} skipped, {} failed.",
        report.succeeded(),
        report.skipped(),
        report.failed()
    )
}

/// Write a concise summary of an [`ApplyReport`].
pub fn write_apply_report(
    w: &mut dyn Write,
    report: &ApplyReport,
    style: &RenderStyle,
    as_json: bool,
) -> std::io::Result<()> {
    if as_json {
        #[derive(Serialize)]
        struct Envelope<'a> {
            schema_version: u32,
            succeeded: usize,
            skipped: usize,
            failed: usize,
            results: &'a [ResourceResult],
        }
        let payload = Envelope {
            schema_version: 1,
            succeeded: report.succeeded(),
            skipped: report.skipped(),
            failed: report.failed(),
            results: &report.results,
        };
        let rendered = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into());
        return writeln!(w, "{rendered}");
    }

    for res in &report.results {
        write_apply_result_line(w, res, style)?;
    }

    write_apply_summary(w, report)
}

/// Single check entry in `lapctl doctor`.
#[derive(Debug, Clone, Serialize)]
pub struct DoctorCheck {
    /// Prerequisite name.
    pub name: String,
    /// Whether the check passed.
    pub ok: bool,
    /// Observed detail (version or status).
    pub detail: String,
    /// Exact command that fixes a failed item.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

/// Render `lapctl doctor` results.
pub fn write_doctor(
    w: &mut dyn Write,
    checks: &[DoctorCheck],
    style: &RenderStyle,
    as_json: bool,
) -> std::io::Result<()> {
    if as_json {
        #[derive(Serialize)]
        struct Envelope<'a> {
            schema_version: u32,
            healthy: bool,
            checks: &'a [DoctorCheck],
        }
        let payload = Envelope {
            schema_version: 1,
            healthy: checks.iter().all(|c| c.ok),
            checks,
        };
        let rendered = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into());
        return writeln!(w, "{rendered}");
    }

    for check in checks {
        let status = if check.ok {
            if style.color {
                "[ok]".green().to_string()
            } else {
                "[ok]".to_string()
            }
        } else if style.color {
            "[fail]".red().bold().to_string()
        } else {
            "[fail]".to_string()
        };
        writeln!(w, "{status} {:<24} {}", check.name, check.detail)?;
        if let Some(fix) = &check.fix {
            writeln!(w, "       fix: {fix}")?;
        }
    }
    Ok(())
}

/// Render `lapctl fingerprint` or `lapctl fingerprint --diff`.
pub fn write_fingerprint(
    w: &mut dyn Write,
    fp: &MachineFingerprint,
    diffs: Option<&[FingerprintDiff]>,
    style: &RenderStyle,
    as_json: bool,
) -> std::io::Result<()> {
    if let Some(diff_list) = diffs {
        if as_json {
            #[derive(Serialize)]
            struct Envelope<'a> {
                schema_version: u32,
                identical: bool,
                local_hash: &'a str,
                diffs: &'a [FingerprintDiff],
            }
            let payload = Envelope {
                schema_version: 1,
                identical: diff_list.is_empty(),
                local_hash: &fp.hash,
                diffs: diff_list,
            };
            let rendered = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into());
            return writeln!(w, "{rendered}");
        }

        if diff_list.is_empty() {
            return writeln!(w, "Identical ({}).", fp.hash);
        }

        writeln!(w, "Fingerprints differ ({} resources):", diff_list.len())?;
        let arrow = style.arrow();
        for d in diff_list {
            let label = match d.kind {
                FingerprintDiffKind::OnlyLocal => "only local",
                FingerprintDiffKind::OnlyRemote => "only remote",
                FingerprintDiffKind::Changed => "changed",
            };
            let lv = d
                .local
                .as_ref()
                .and_then(|e| e.version.as_deref().or(e.content_hash.as_deref()))
                .unwrap_or("none");
            let rv = d
                .remote
                .as_ref()
                .and_then(|e| e.version.as_deref().or(e.content_hash.as_deref()))
                .unwrap_or("none");
            writeln!(w, "  ! {:<36} {label} ({lv} {arrow} {rv})", d.id)?;
        }
        return Ok(());
    }

    if as_json {
        let rendered = serde_json::to_string_pretty(fp).unwrap_or_else(|_| "{}".into());
        writeln!(w, "{rendered}")
    } else {
        writeln!(w, "{}", fp.hash)
    }
}
