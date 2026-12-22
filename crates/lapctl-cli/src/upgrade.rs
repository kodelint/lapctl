//! Implementation of `lapctl upgrade [--only ...] [--skip ...] [--check] [--yes]`.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::Arc;

use anyhow::bail;
use globset::{Glob, GlobMatcher};
use lapctl_core::{
    ApplyOutcome, ApplyReport, CommandSpec, Ctx, Installer, InstallerKind, ObservedPackage,
    PackageSpec, ResourceId, ResourceKind, ResourceResult,
};
use lapctl_lock::Lockfile;
use lapctl_state::StateFile;
use serde::Serialize;

use crate::commands::{build_installers, load_repo_config, warn_duplicate_packages};
use crate::output::{RenderStyle, write_apply_report, write_apply_result_line};
use crate::{Cli, EXIT_CHANGES_OR_DRIFT, EXIT_ERROR, EXIT_OK, RuntimeDeps, build_ctx};

/// Options for `lapctl upgrade`.
#[derive(Debug, Clone, Copy)]
pub struct UpgradeOptions<'a> {
    /// Only check upstream for newer versions without changing `lapctl.lock` or installing.
    pub check: bool,
    /// Skip interactive confirmation prompt.
    pub yes: bool,
    /// Limit to matching resource IDs, installer names (`brew`, `apt`, `cargo`, `go`, `uv`, `url`), or globs.
    pub only: &'a [String],
    /// Exclude matching resource IDs, installer names, or globs.
    pub skip: &'a [String],
}

/// Single package with a newer version available upstream.
#[derive(Debug, Clone, Serialize)]
pub struct UpgradeCandidate {
    /// Resource identifier (`pkg:<installer>:<name>`).
    pub id: ResourceId,
    /// Installer backend.
    pub installer: InstallerKind,
    /// Currently installed version (or short git SHA for git-based Cargo crates).
    pub installed: Option<String>,
    /// Version currently recorded in `lapctl.lock`.
    pub locked: Option<String>,
    /// Latest available upstream version (or short git SHA).
    pub latest: String,
    /// True when `packages.yaml` or `apps.yaml` pins an explicit version instead of floating.
    pub pinned: bool,
}

/// `lapctl upgrade`
pub fn cmd_upgrade(
    cli: &Cli,
    deps: &RuntimeDeps,
    opts: UpgradeOptions<'_>,
    style: RenderStyle,
    out: &mut dyn Write,
    err_out: &mut dyn Write,
) -> anyhow::Result<i32> {
    let cfg = load_repo_config(cli, deps)?;
    warn_duplicate_packages(&cfg, &deps.platform, err_out, cli.json);

    let applicable: Vec<&PackageSpec> = cfg
        .packages
        .iter()
        .filter(|spec| spec.applies_to(&deps.platform))
        .collect();
    let selected: Vec<&PackageSpec> = filter_package_specs(&applicable, opts.only, opts.skip);
    if selected.is_empty() {
        return write_up_to_date(cli, out, 0);
    }

    let ctx = build_ctx(cli, deps, opts.check, false, false);
    let lock_path = ctx.repo_dir.join("lapctl.lock");
    let mut lock = Lockfile::load_optional(deps.fs.as_ref(), &lock_path)?;
    let mut state = StateFile::load(deps.fs.as_ref(), &ctx.state_file())?;
    let installers = build_installers(&cfg, deps);
    let show_spinner = deps.stdout_is_tty && !cli.json;

    maybe_update_brew(&selected, deps, show_spinner);
    maybe_update_apt(&selected, deps, opts.check, show_spinner);

    let (observed_map, latest_map) =
        fetch_observed_and_latest(&selected, &installers, &ctx, show_spinner);

    let candidates = build_candidates(&selected, &observed_map, &lock, &ctx.platform, &latest_map);

    if opts.check {
        return render_check_output(cli, out, style, selected.len(), &candidates);
    }

    let actionable: Vec<&UpgradeCandidate> = candidates.iter().filter(|c| !c.pinned).collect();
    let pinned_count = candidates.len() - actionable.len();

    if actionable.is_empty() {
        return finish_no_actionable_upgrades(
            cli,
            out,
            style,
            selected.len(),
            &candidates,
            pinned_count,
        );
    }

    if !cli.json {
        write_upgrade_list(err_out, style, &candidates, selected.len(), false)?;
    }

    if !opts.yes && !confirm_upgrade(deps, actionable.len(), pinned_count, out)? {
        return Ok(EXIT_OK);
    }

    let spec_by_id: BTreeMap<ResourceId, &PackageSpec> =
        selected.iter().map(|s| (s.resource_id(), *s)).collect();

    let (report, updated_lock) = execute_upgrades(
        &actionable,
        &spec_by_id,
        &observed_map,
        &installers,
        &ctx,
        &mut lock,
        &mut state,
        cli.json,
        show_spinner,
        style,
        out,
    );

    if updated_lock {
        lock.save(deps.fs.as_ref(), &lock_path)?;
        state.save(deps.fs.as_ref(), &ctx.state_file())?;
    }

    if cli.json {
        write_apply_report(out, &report, &style, true)?;
    } else {
        writeln!(
            out,
            "\nUpgrade complete: {} succeeded, {} skipped, {} failed.",
            report.succeeded(),
            report.skipped(),
            report.failed()
        )?;
    }

    if report.has_failures() {
        Ok(EXIT_ERROR)
    } else {
        Ok(EXIT_OK)
    }
}

fn maybe_update_brew(selected: &[&PackageSpec], deps: &RuntimeDeps, show_spinner: bool) {
    let has_brew = selected.iter().any(|s| s.installer == InstallerKind::Brew);
    if !has_brew || deps.runner.which("brew").is_none() {
        return;
    }
    let spinner = if show_spinner {
        let pb = indicatif::ProgressBar::new_spinner();
        pb.set_message("Updating Homebrew index...");
        pb.enable_steady_tick(std::time::Duration::from_millis(80));
        Some(pb)
    } else {
        None
    };
    let _ = deps.runner.run(&CommandSpec::new("brew").arg("update"));
    if let Some(pb) = spinner {
        pb.finish_and_clear();
    }
}

fn maybe_update_apt(
    selected: &[&PackageSpec],
    deps: &RuntimeDeps,
    check_only: bool,
    show_spinner: bool,
) {
    let has_apt = selected.iter().any(|s| s.installer == InstallerKind::Apt);
    if check_only || !has_apt || deps.runner.which("apt-get").is_none() {
        return;
    }
    let spinner = if show_spinner {
        let pb = indicatif::ProgressBar::new_spinner();
        pb.set_message("Updating APT package lists...");
        pb.enable_steady_tick(std::time::Duration::from_millis(80));
        Some(pb)
    } else {
        None
    };
    let _ = deps.runner.run(
        &CommandSpec::new("sudo")
            .args(["apt-get", "update", "-qq"])
            .env("DEBIAN_FRONTEND", "noninteractive"),
    );
    if let Some(pb) = spinner {
        pb.finish_and_clear();
    }
}

fn fetch_observed_and_latest(
    selected: &[&PackageSpec],
    installers: &BTreeMap<InstallerKind, Arc<dyn Installer>>,
    ctx: &Ctx,
    show_spinner: bool,
) -> (
    BTreeMap<ResourceId, ObservedPackage>,
    BTreeMap<ResourceId, String>,
) {
    let spinner = if show_spinner {
        let pb = indicatif::ProgressBar::new_spinner();
        pb.set_message(format!(
            "Checking {} package(s) for updates...",
            selected.len()
        ));
        pb.enable_steady_tick(std::time::Duration::from_millis(80));
        Some(pb)
    } else {
        None
    };

    let mut by_kind: BTreeMap<InstallerKind, Vec<&PackageSpec>> = BTreeMap::new();
    for spec in selected {
        by_kind.entry(spec.installer).or_default().push(*spec);
    }

    let (observed_map, latest_map) = std::thread::scope(|scope| {
        let mut obs_handles = Vec::new();
        let mut lat_handles = Vec::new();

        for (kind, specs) in &by_kind {
            let Some(installer) = installers.get(kind) else {
                continue;
            };
            let inst_obs = Arc::clone(installer);
            obs_handles.push(scope.spawn(move || inst_obs.observe(ctx).unwrap_or_default()));

            let inst_lat = Arc::clone(installer);
            let platform = ctx.platform.clone();
            lat_handles.push(scope.spawn(move || {
                inst_lat
                    .latest_versions_batch(specs, &platform)
                    .unwrap_or_default()
            }));
        }

        let mut observed = BTreeMap::new();
        for h in obs_handles {
            if let Ok(list) = h.join() {
                for pkg in list {
                    observed.insert(pkg.id.clone(), pkg);
                }
            }
        }

        let mut latest = BTreeMap::new();
        for h in lat_handles {
            if let Ok(map) = h.join() {
                latest.extend(map);
            }
        }
        (observed, latest)
    });

    if let Some(pb) = spinner {
        pb.finish_and_clear();
    }

    (observed_map, latest_map)
}

fn build_candidates(
    selected: &[&PackageSpec],
    observed: &BTreeMap<ResourceId, ObservedPackage>,
    lock: &Lockfile,
    platform: &lapctl_core::Platform,
    latest: &BTreeMap<ResourceId, String>,
) -> Vec<UpgradeCandidate> {
    let mut out = Vec::new();
    for spec in selected {
        let id = spec.resource_id();
        let Some(latest_ver) = latest.get(&id) else {
            continue;
        };

        let is_git_cargo = spec.installer == InstallerKind::Cargo && spec.git.is_some();
        let installed = observed.get(&id).and_then(|o| {
            if is_git_cargo {
                o.sha256
                    .as_deref()
                    .map(|s| s.chars().take(8).collect::<String>())
                    .or_else(|| o.version.clone())
            } else {
                o.version.clone()
            }
        });
        let locked_entry = lock.find_package(&id, platform);
        let locked = locked_entry.and_then(|l| {
            if is_git_cargo {
                l.sha256
                    .as_deref()
                    .map(|s| s.chars().take(8).collect::<String>())
                    .or_else(|| Some(l.version.clone()))
            } else {
                Some(l.version.clone())
            }
        });

        if installed.as_deref() == Some(latest_ver.as_str()) {
            continue;
        }

        let pinned = !is_git_cargo && spec.version.as_deref().is_some_and(|v| v != "latest");
        out.push(UpgradeCandidate {
            id,
            installer: spec.installer,
            installed,
            locked,
            latest: latest_ver.clone(),
            pinned,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

#[allow(clippy::too_many_arguments)]
fn execute_upgrades(
    actionable: &[&UpgradeCandidate],
    spec_by_id: &BTreeMap<ResourceId, &PackageSpec>,
    observed: &BTreeMap<ResourceId, ObservedPackage>,
    installers: &BTreeMap<InstallerKind, Arc<dyn Installer>>,
    ctx: &Ctx,
    lock: &mut Lockfile,
    state: &mut StateFile,
    as_json: bool,
    show_spinner: bool,
    style: RenderStyle,
    out: &mut dyn Write,
) -> (ApplyReport, bool) {
    let mut report = ApplyReport::default();
    let mut any_updated = false;
    let total = actionable.len();

    for (idx, candidate) in actionable.iter().enumerate() {
        let pos = idx + 1;
        // URL upgrades draw their own MB/s download bar on stderr; avoid overlapping spinners.
        let spinner = if show_spinner && candidate.installer != InstallerKind::Url {
            let pb = indicatif::ProgressBar::new_spinner();
            pb.set_message(format!(
                "[{pos}/{total}] upgrading {} -> {}...",
                candidate.id, candidate.latest
            ));
            pb.enable_steady_tick(std::time::Duration::from_millis(80));
            Some(pb)
        } else {
            None
        };

        let result = run_single_upgrade(candidate, spec_by_id, observed, installers, ctx);

        if let Some(pb) = spinner {
            pb.finish_and_clear();
            let _ = std::io::stderr().flush();
        }

        let res_entry = match result {
            Ok((locked, outcome)) => {
                lock.upsert_package(locked);
                state.record_apply(&outcome, ResourceKind::Package, BTreeMap::new());
                any_updated = true;
                ResourceResult::Applied(outcome)
            }
            Err(err) => ResourceResult::Failed {
                id: candidate.id.clone(),
                error: err.to_string(),
            },
        };

        if !as_json {
            let _ = write_apply_result_line(out, &res_entry, &style);
            let _ = out.flush();
        }
        report.results.push(res_entry);
    }

    (report, any_updated)
}

fn run_single_upgrade(
    candidate: &UpgradeCandidate,
    spec_by_id: &BTreeMap<ResourceId, &PackageSpec>,
    observed: &BTreeMap<ResourceId, ObservedPackage>,
    installers: &BTreeMap<InstallerKind, Arc<dyn Installer>>,
    ctx: &Ctx,
) -> anyhow::Result<(lapctl_core::LockedPackage, ApplyOutcome)> {
    let spec = *spec_by_id
        .get(&candidate.id)
        .ok_or_else(|| anyhow::anyhow!("missing package spec for `{}`", candidate.id))?;
    let installer = installers
        .get(&spec.installer)
        .ok_or_else(|| anyhow::anyhow!("no installer registered for `{}`", spec.installer))?;

    installer.preflight(ctx)?;
    let locked = installer.resolve(spec, &ctx.platform)?;

    let already_installed = observed.contains_key(&candidate.id);
    if already_installed {
        installer.upgrade(&locked, ctx)?;
    } else {
        installer.install(&locked, ctx)?;
    }

    let from = candidate.installed.as_deref().unwrap_or("none");
    let outcome = ApplyOutcome {
        id: locked.id.clone(),
        changed: true,
        version: Some(locked.version.clone()),
        content_hash: locked.sha256.clone(),
        backup_path: None,
        message: format!("{from} -> {}", candidate.latest),
    };
    Ok((locked, outcome))
}

fn write_up_to_date(cli: &Cli, out: &mut dyn Write, checked: usize) -> anyhow::Result<i32> {
    if cli.json {
        #[derive(Serialize)]
        struct Envelope {
            schema_version: u32,
            checked_count: usize,
            outdated: Vec<UpgradeCandidate>,
        }
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&Envelope {
                schema_version: 1,
                checked_count: checked,
                outdated: Vec::new(),
            })?
        )?;
    } else {
        writeln!(out, "All {checked} checked package(s) are up to date.")?;
    }
    Ok(EXIT_OK)
}

fn render_check_output(
    cli: &Cli,
    out: &mut dyn Write,
    style: RenderStyle,
    checked: usize,
    candidates: &[UpgradeCandidate],
) -> anyhow::Result<i32> {
    if cli.json {
        #[derive(Serialize)]
        struct Envelope<'a> {
            schema_version: u32,
            checked_count: usize,
            outdated: &'a [UpgradeCandidate],
        }
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&Envelope {
                schema_version: 1,
                checked_count: checked,
                outdated: candidates,
            })?
        )?;
        return Ok(if candidates.is_empty() {
            EXIT_OK
        } else {
            EXIT_CHANGES_OR_DRIFT
        });
    }

    if candidates.is_empty() {
        writeln!(out, "All {checked} checked package(s) are up to date.")?;
        return Ok(EXIT_OK);
    }

    write_upgrade_list(out, style, candidates, checked, true)?;
    Ok(EXIT_CHANGES_OR_DRIFT)
}

fn finish_no_actionable_upgrades(
    cli: &Cli,
    out: &mut dyn Write,
    style: RenderStyle,
    checked: usize,
    candidates: &[UpgradeCandidate],
    pinned_count: usize,
) -> anyhow::Result<i32> {
    if cli.json {
        write_apply_report(out, &ApplyReport::default(), &style, true)?;
        return Ok(EXIT_OK);
    }
    if pinned_count == 0 {
        writeln!(out, "All {checked} checked package(s) are up to date.")?;
    } else {
        write_upgrade_list(out, style, candidates, checked, false)?;
        writeln!(
            out,
            "Nothing to upgrade automatically ({pinned_count} pinned in config)."
        )?;
    }
    Ok(EXIT_OK)
}

fn write_upgrade_list(
    w: &mut dyn Write,
    style: RenderStyle,
    candidates: &[UpgradeCandidate],
    checked: usize,
    check_only: bool,
) -> std::io::Result<()> {
    let arrow = style.arrow();
    let max_id = candidates
        .iter()
        .map(|c| c.id.as_str().len())
        .max()
        .unwrap_or(20)
        .clamp(20, 42);

    writeln!(
        w,
        "Updates available ({} of {checked} checked):",
        candidates.len()
    )?;
    for c in candidates {
        let from = c
            .installed
            .as_deref()
            .or(c.locked.as_deref())
            .unwrap_or("none");
        let pin_tag = if c.pinned { "  (pinned in config)" } else { "" };
        writeln!(
            w,
            "  ^ {:<width$}  {from} {arrow} {}{pin_tag}",
            c.id.as_str(),
            c.latest,
            width = max_id
        )?;
    }

    let has_unpinned = candidates.iter().any(|c| !c.pinned);
    let has_pinned = candidates.iter().any(|c| c.pinned);
    writeln!(w)?;
    if check_only && has_unpinned {
        writeln!(w, "Run `lapctl upgrade` to install unpinned updates.")?;
    }
    if has_pinned {
        writeln!(
            w,
            "Note: pinned packages keep their explicit `version:` from config; remove `version:` to float on lapctl.lock."
        )?;
    }
    Ok(())
}

fn confirm_upgrade(
    deps: &RuntimeDeps,
    actionable_count: usize,
    pinned_count: usize,
    out: &mut dyn Write,
) -> anyhow::Result<bool> {
    if !deps.stdin_is_tty || !deps.stdout_is_tty {
        bail!("refusing to prompt without an interactive TTY; pass `--yes` to upgrade");
    }
    let prompt = if pinned_count > 0 {
        format!("Upgrade {actionable_count} package(s) ({pinned_count} pinned in config)?")
    } else {
        format!("Upgrade {actionable_count} package(s)?")
    };
    let confirmed = dialoguer::Confirm::new()
        .with_prompt(prompt)
        .default(false)
        .interact()?;
    if !confirmed {
        writeln!(out, "Aborted. No changes were made.")?;
        return Ok(false);
    }
    Ok(true)
}

enum SpecRule {
    AllPackages,
    Installer(InstallerKind),
    Glob(GlobMatcher),
    Exact(String),
}

impl SpecRule {
    fn parse(raw: &str) -> Self {
        match raw.to_ascii_lowercase().as_str() {
            "pkg" | "package" | "packages" => Self::AllPackages,
            "brew" => Self::Installer(InstallerKind::Brew),
            "apt" => Self::Installer(InstallerKind::Apt),
            "cargo" => Self::Installer(InstallerKind::Cargo),
            "go" => Self::Installer(InstallerKind::Go),
            "uv" => Self::Installer(InstallerKind::Uv),
            "url" => Self::Installer(InstallerKind::Url),
            _ => {
                if (raw.contains('*') || raw.contains('?') || raw.contains('['))
                    && let Ok(glob) = Glob::new(raw)
                {
                    return Self::Glob(glob.compile_matcher());
                }
                Self::Exact(raw.to_string())
            }
        }
    }

    fn matches(&self, spec: &PackageSpec) -> bool {
        let id = spec.resource_id();
        match self {
            Self::AllPackages => true,
            Self::Installer(kind) => spec.installer == *kind,
            Self::Glob(matcher) => matcher.is_match(id.as_str()),
            Self::Exact(raw) => id.as_str() == raw || spec.name == *raw,
        }
    }
}

/// Filter package specs by exact IDs, package names, installer names, or globs.
pub fn filter_package_specs<'a>(
    specs: &[&'a PackageSpec],
    only: &[String],
    skip: &[String],
) -> Vec<&'a PackageSpec> {
    let only_rules: Vec<SpecRule> = only
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(SpecRule::parse)
        .collect();
    let skip_rules: Vec<SpecRule> = skip
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(SpecRule::parse)
        .collect();

    specs
        .iter()
        .copied()
        .filter(|spec| {
            let keep = only_rules.is_empty() || only_rules.iter().any(|r| r.matches(spec));
            let excluded = skip_rules.iter().any(|r| r.matches(spec));
            keep && !excluded
        })
        .collect()
}
