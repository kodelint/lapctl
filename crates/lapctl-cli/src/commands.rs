//! Implementation of all `lapctl` CLI subcommands.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, bail};
use clap::CommandFactory;
use clap_complete::Shell;
use lapctl_config::{
    FileMode, LoadOptions, LoadedConfig, ShellKind, export_json_schema, load_config,
};
use lapctl_core::{
    ActionKind, ApplyEvent, CommandSpec, Engine, Installer, InstallerKind, MachineFingerprint,
    ObservedPackage, ResourceId, ResourceKind, ResourceResult, diff_fingerprints,
};
use lapctl_files::capture_path;
use lapctl_installers::{default_installers, default_installers_with_fetcher};
use lapctl_lock::{Lockfile, UpgradeMode, missing_or_stale_packages, resolve_lockfile};
use lapctl_secrets::{
    SecretStore, build_deny_list, install_pre_commit_hook, parse_secrets_str, scan_repo,
    scan_staged_files, update_gitignore_for_secrets,
};
use lapctl_state::StateFile;
use secrecy::SecretString;
use serde::Serialize;
use time::OffsetDateTime;

use crate::assemble::{assemble_resources, filter_plan};
use crate::output::{
    DoctorCheck, RenderStyle, write_apply_report, write_apply_result_line, write_apply_summary,
    write_doctor, write_fingerprint, write_plan,
};
use crate::{
    Cli, EXIT_CHANGES_OR_DRIFT, EXIT_ERROR, EXIT_OK, RuntimeDeps, SecretsCommands, build_ctx,
    resolve_repo_dir,
};

pub(crate) fn load_repo_config(cli: &Cli, deps: &RuntimeDeps) -> anyhow::Result<LoadedConfig> {
    let repo = resolve_repo_dir(cli, deps.fs.as_ref());
    let hostname = std::env::var("HOSTNAME").ok();
    let cfg = load_config(
        &repo,
        deps.fs.as_ref(),
        &LoadOptions {
            profile: cli.profile.clone(),
            hostname,
        },
    )?;
    Ok(cfg)
}

fn load_github_token(cfg: &LoadedConfig, deps: &RuntimeDeps) -> Option<SecretString> {
    let path = deps.fs.expand_tilde(&cfg.secrets.secrets_file);
    SecretStore::load(deps.fs.as_ref(), &path)
        .ok()
        .and_then(|s| s.get("GITHUB_TOKEN"))
}

pub(crate) fn build_installers(
    cfg: &LoadedConfig,
    deps: &RuntimeDeps,
) -> BTreeMap<InstallerKind, Arc<dyn Installer>> {
    if let Some(fetcher) = &deps.http_fetcher {
        return default_installers_with_fetcher(
            Arc::clone(&deps.runner),
            cfg.toolchains.go.clone(),
            Arc::clone(fetcher),
        );
    }
    let token = load_github_token(cfg, deps);
    default_installers(Arc::clone(&deps.runner), cfg.toolchains.go.clone(), token)
}

/// `lapctl init`
pub fn cmd_init(
    cli: &Cli,
    deps: &RuntimeDeps,
    yes: bool,
    shells_arg: Option<&[crate::CliShell]>,
    out: &mut dyn Write,
) -> anyhow::Result<i32> {
    let mut repo_dir = resolve_repo_dir(cli, deps.fs.as_ref());
    let mut profile = cli.profile.clone().unwrap_or_else(|| "base".to_string());
    let mut shells: Vec<ShellKind> = shells_arg.map_or_else(
        || vec![ShellKind::Zsh, ShellKind::Bash],
        |s| s.iter().copied().map(ShellKind::from).collect(),
    );

    if !yes && deps.stdin_is_tty && deps.stdout_is_tty {
        let input_repo: String = dialoguer::Input::new()
            .with_prompt("Config repository path")
            .default(repo_dir.display().to_string())
            .interact_text()?;
        repo_dir = deps.fs.expand_tilde(&input_repo);

        let profiles = ["base", "work", "personal"];
        let selected = dialoguer::Select::new()
            .with_prompt("Default profile for this laptop")
            .items(profiles)
            .default(0)
            .interact()?;
        profile = profiles[selected].to_string();

        let shell_choices = ["zsh", "bash"];
        let chosen = dialoguer::MultiSelect::new()
            .with_prompt("Shells to hook for secrets")
            .items(shell_choices)
            .defaults(&[true, true])
            .interact()?;
        shells = chosen
            .into_iter()
            .map(|i| {
                if i == 0 {
                    ShellKind::Zsh
                } else {
                    ShellKind::Bash
                }
            })
            .collect();
        if shells.is_empty() {
            shells.push(ShellKind::Zsh);
        }
    }

    deps.fs.create_dir_all(&repo_dir)?;
    deps.fs.create_dir_all(&repo_dir.join("files"))?;
    deps.fs.create_dir_all(&repo_dir.join("apps"))?;

    let lapctl_yaml = format!(
        "version: 1\ndefault_profile: {profile}\nvariables:\n  profile: {profile}\nprofiles:\n  base:\n    variables: {{}}\n  work:\n    extends: [base]\n    variables: {{}}\n  personal:\n    extends: [base]\n    variables: {{}}\n"
    );
    write_if_missing(deps, &repo_dir.join("lapctl.yaml"), &lapctl_yaml)?;
    write_if_missing(
        deps,
        &repo_dir.join("packages.yaml"),
        "toolchains: {}\npackages: []\n",
    )?;
    write_if_missing(deps, &repo_dir.join("dotfiles.yaml"), "dotfiles: []\n")?;
    write_if_missing(deps, &repo_dir.join("apps.yaml"), "apps: []\n")?;

    let shell_list: Vec<&str> = shells.iter().map(|s| s.as_str()).collect();
    let secrets_yaml = format!(
        "secrets_file: ~/.config/lapctl/secrets.env\nshells: [{}]\nrequired: []\nsecret_files: []\n",
        shell_list.join(", ")
    );
    write_if_missing(deps, &repo_dir.join("secrets.yaml"), &secrets_yaml)?;

    update_gitignore_for_secrets(&repo_dir, deps.fs.as_ref())?;
    if deps.fs.is_dir(&repo_dir.join(".git")) {
        install_pre_commit_hook(&repo_dir, deps.fs.as_ref())?;
    }

    if cli.json {
        #[derive(Serialize)]
        struct InitJson {
            schema_version: u32,
            repo: String,
            profile: String,
        }
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&InitJson {
                schema_version: 1,
                repo: repo_dir.display().to_string(),
                profile,
            })?
        )?;
    } else {
        writeln!(
            out,
            "Initialized lapctl repository at {} (profile: {}).",
            repo_dir.display(),
            profile
        )?;
        writeln!(
            out,
            "Next: edit packages.yaml and run `lapctl plan` or `lapctl apply`."
        )?;
    }
    Ok(EXIT_OK)
}

fn write_if_missing(deps: &RuntimeDeps, path: &Path, content: &str) -> anyhow::Result<()> {
    if !deps.fs.exists(path) {
        deps.fs.write(path, content.as_bytes())?;
    }
    Ok(())
}

/// Warn on stderr when the same package name is declared under multiple installers for `platform`.
pub(crate) fn warn_duplicate_packages(
    cfg: &LoadedConfig,
    platform: &lapctl_core::Platform,
    err_out: &mut dyn Write,
    as_json: bool,
) {
    if as_json {
        return;
    }
    for (name, kinds) in cfg.duplicate_package_names_for(platform) {
        let joined: Vec<&str> = kinds.iter().map(|k| k.as_str()).collect();
        let _ = writeln!(
            err_out,
            "warning: package `{name}` is declared under multiple installers ({}); consider removing the duplicate.",
            joined.join(", ")
        );
    }
}

/// Load `lapctl.lock` and resolve missing or stale packages unless `locked_only` is set.
fn prepare_lockfile(
    cfg: &LoadedConfig,
    lock_path: &Path,
    deps: &RuntimeDeps,
    installers: &BTreeMap<InstallerKind, Arc<dyn Installer>>,
    locked_only: bool,
    show_spinner: bool,
) -> anyhow::Result<(Lockfile, Vec<ResourceId>)> {
    let existing = Lockfile::load_optional(deps.fs.as_ref(), lock_path)?;
    if cfg.packages.is_empty() {
        return Ok((existing, Vec::new()));
    }

    let missing = missing_or_stale_packages(cfg, &existing, &deps.platform);
    if missing.is_empty() {
        return Ok((existing, Vec::new()));
    }

    if locked_only {
        let list: Vec<String> = missing.iter().map(ToString::to_string).collect();
        bail!(
            "{} package(s) missing or stale in `lapctl.lock` on platform `{}`:\n  {}\nrun `lapctl lock` or omit `--locked`",
            list.len(),
            deps.platform.triple(),
            list.join("\n  ")
        );
    }

    let spinner = if show_spinner {
        let pb = indicatif::ProgressBar::new_spinner();
        pb.set_message(format!(
            "Resolving {} package(s) for {}...",
            missing.len(),
            deps.platform.triple()
        ));
        pb.enable_steady_tick(std::time::Duration::from_millis(80));
        Some(pb)
    } else {
        None
    };

    let resolved = resolve_lockfile(
        cfg,
        Some(&existing),
        &deps.platform,
        installers,
        &UpgradeMode::KeepExisting,
    );
    if let Some(pb) = spinner {
        pb.finish_and_clear();
    }
    Ok((resolved?, missing))
}

/// `lapctl lock`
pub fn cmd_lock(
    cli: &Cli,
    deps: &RuntimeDeps,
    upgrade: Option<&str>,
    out: &mut dyn Write,
    err_out: &mut dyn Write,
) -> anyhow::Result<i32> {
    let cfg = load_repo_config(cli, deps)?;
    warn_duplicate_packages(&cfg, &deps.platform, err_out, cli.json);
    let repo_dir = resolve_repo_dir(cli, deps.fs.as_ref());
    let lock_path = repo_dir.join("lapctl.lock");
    let existing = if deps.fs.exists(&lock_path) {
        Some(Lockfile::load(deps.fs.as_ref(), &lock_path)?)
    } else {
        None
    };

    let mode = match upgrade {
        None => UpgradeMode::KeepExisting,
        Some("*") => UpgradeMode::All,
        Some(id) => UpgradeMode::Only(ResourceId::new(id)),
    };

    // Only `lapctl lock --upgrade` triggers index updates.
    if matches!(mode, UpgradeMode::All) {
        if cfg
            .packages
            .iter()
            .any(|p| p.installer == InstallerKind::Brew && p.applies_to(&deps.platform))
            && deps.runner.which("brew").is_some()
        {
            let _ = writeln!(err_out, "Updating Homebrew formulas...");
            let _ = deps.runner.run(&CommandSpec::new("brew").arg("update"));
        }
        if cfg
            .packages
            .iter()
            .any(|p| p.installer == InstallerKind::Apt && p.applies_to(&deps.platform))
            && deps.runner.which("apt-get").is_some()
        {
            let _ = writeln!(err_out, "Updating APT package lists...");
            let _ = deps.runner.run(
                &CommandSpec::new("sudo")
                    .args(["apt-get", "update", "-qq"])
                    .env("DEBIAN_FRONTEND", "noninteractive"),
            );
        }
    }

    let installers = build_installers(&cfg, deps);
    let mut lock = resolve_lockfile(&cfg, existing.as_ref(), &deps.platform, &installers, &mode)?;
    lock.save(deps.fs.as_ref(), &lock_path)?;

    if cli.json {
        #[derive(Serialize)]
        struct LockJson {
            schema_version: u32,
            path: String,
            packages: usize,
            toolchains: usize,
        }
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&LockJson {
                schema_version: 1,
                path: lock_path.display().to_string(),
                packages: lock.package.len(),
                toolchains: lock.toolchain.len(),
            })?
        )?;
    } else {
        writeln!(
            out,
            "Locked {} packages and {} toolchains into {}.",
            lock.package.len(),
            lock.toolchain.len(),
            lock_path.display()
        )?;
    }
    Ok(EXIT_OK)
}

/// `lapctl plan`
#[allow(clippy::too_many_arguments)]
pub fn cmd_plan(
    cli: &Cli,
    deps: &RuntimeDeps,
    only: &[String],
    skip: &[String],
    locked: bool,
    strict: bool,
    full: bool,
    style: &RenderStyle,
    out: &mut dyn Write,
    err_out: &mut dyn Write,
) -> anyhow::Result<i32> {
    let cfg = load_repo_config(cli, deps)?;
    warn_duplicate_packages(&cfg, &deps.platform, err_out, cli.json);
    let ctx = build_ctx(cli, deps, true, strict, false);
    let lock_path = ctx.repo_dir.join("lapctl.lock");
    let state = StateFile::load(deps.fs.as_ref(), &ctx.state_file())?;
    let installers = build_installers(&cfg, deps);
    let show_spinner = deps.stdout_is_tty && !cli.json;

    let (lock, auto_resolved) =
        prepare_lockfile(&cfg, &lock_path, deps, &installers, locked, show_spinner)?;
    if !auto_resolved.is_empty() && !cli.json {
        writeln!(
            err_out,
            "Note: resolved {} package(s) not yet in lapctl.lock (preview only; `lapctl apply` will update lapctl.lock).",
            auto_resolved.len()
        )?;
    }

    let require_lock = cfg.packages.iter().any(|p| p.applies_to(&deps.platform));
    let resources = assemble_resources(&cfg, &lock, &state, &installers, &ctx, require_lock)?;

    let spinner = if show_spinner {
        let pb = indicatif::ProgressBar::new_spinner();
        pb.set_message(format!("Observing {} resources...", resources.len()));
        pb.enable_steady_tick(std::time::Duration::from_millis(80));
        Some(pb)
    } else {
        None
    };

    let raw_plan = Engine::plan(&resources, &ctx)?;
    if let Some(pb) = spinner {
        pb.finish_and_clear();
    }
    let plan = filter_plan(&raw_plan, only, skip);

    write_plan(out, &plan, style, cli.json, full)?;

    if plan.is_empty() {
        Ok(EXIT_OK)
    } else {
        Ok(EXIT_CHANGES_OR_DRIFT)
    }
}

/// Options for `lapctl apply`.
#[derive(Debug, Clone, Copy)]
#[allow(clippy::struct_excessive_bools)]
pub struct ApplyOptions<'a> {
    /// Skip confirmation prompts.
    pub yes: bool,
    /// Overwrite locally edited files after backing them up.
    pub force: bool,
    /// Limit execution to matching resource IDs, groups, or globs.
    pub only: &'a [String],
    /// Exclude matching resource IDs, groups, or globs.
    pub skip: &'a [String],
    /// Require all packages to be locked in `lapctl.lock`.
    pub locked: bool,
    /// Fail on Homebrew version drift instead of warning.
    pub strict: bool,
}

/// `lapctl apply`
pub fn cmd_apply(
    cli: &Cli,
    deps: &RuntimeDeps,
    opts: ApplyOptions<'_>,
    style: RenderStyle,
    out: &mut dyn Write,
    err_out: &mut dyn Write,
) -> anyhow::Result<i32> {
    let cfg = load_repo_config(cli, deps)?;
    warn_duplicate_packages(&cfg, &deps.platform, err_out, cli.json);
    let ctx = build_ctx(cli, deps, false, opts.strict, opts.force);
    let lock_path = ctx.repo_dir.join("lapctl.lock");
    let mut state = StateFile::load(deps.fs.as_ref(), &ctx.state_file())?;
    let installers = build_installers(&cfg, deps);
    let show_spinner = deps.stdout_is_tty && !cli.json;

    let (mut lock, auto_resolved) = prepare_lockfile(
        &cfg,
        &lock_path,
        deps,
        &installers,
        opts.locked,
        show_spinner,
    )?;

    let require_lock = cfg.packages.iter().any(|p| p.applies_to(&deps.platform));
    let resources = assemble_resources(&cfg, &lock, &state, &installers, &ctx, require_lock)?;

    let spinner = if show_spinner {
        let pb = indicatif::ProgressBar::new_spinner();
        pb.set_message(format!("Observing {} resources...", resources.len()));
        pb.enable_steady_tick(std::time::Duration::from_millis(80));
        Some(pb)
    } else {
        None
    };

    let raw_plan = Engine::plan(&resources, &ctx)?;
    if let Some(pb) = spinner {
        pb.finish_and_clear();
    }
    let plan = filter_plan(&raw_plan, opts.only, opts.skip);

    if !plan.has_executable_actions() {
        return finish_noop_apply(
            cli,
            deps,
            opts.yes,
            &plan,
            &mut lock,
            &lock_path,
            &auto_resolved,
            style,
            out,
        );
    }

    if !cli.json {
        write_plan(err_out, &plan, &style, false, false)?;
        if !auto_resolved.is_empty() {
            writeln!(
                err_out,
                "Note: applying will also update lapctl.lock with {} resolved package(s).",
                auto_resolved.len()
            )?;
        }
    }

    if !opts.yes && !confirm_apply(deps, &plan, out)? {
        return Ok(EXIT_OK);
    }

    if !auto_resolved.is_empty() {
        lock.save(deps.fs.as_ref(), &lock_path)?;
    }

    let kind_by_id: BTreeMap<ResourceId, ResourceKind> = resources
        .iter()
        .map(|r| (r.id().clone(), r.kind()))
        .collect();

    let report =
        run_apply_with_streaming(&resources, &plan, &ctx, cli.json, show_spinner, style, out);
    persist_apply_artifacts(cli, deps, &cfg, &ctx, &mut state, &kind_by_id, &report)?;
    if cli.json {
        write_apply_report(out, &report, &style, true)?;
    } else {
        write_apply_summary(out, &report)?;
    }

    if report.has_failures() {
        Ok(EXIT_ERROR)
    } else {
        Ok(EXIT_OK)
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_noop_apply(
    cli: &Cli,
    deps: &RuntimeDeps,
    yes: bool,
    plan: &lapctl_core::Plan,
    lock: &mut Lockfile,
    lock_path: &Path,
    auto_resolved: &[ResourceId],
    style: RenderStyle,
    out: &mut dyn Write,
) -> anyhow::Result<i32> {
    if !auto_resolved.is_empty() {
        if !yes && !confirm_apply(deps, plan, out)? {
            return Ok(EXIT_OK);
        }
        lock.save(deps.fs.as_ref(), lock_path)?;
        if cli.json {
            write_apply_report(out, &lapctl_core::ApplyReport::default(), &style, true)?;
        } else {
            writeln!(
                out,
                "Updated lapctl.lock with {} resolved package(s). Nothing else to do.",
                auto_resolved.len()
            )?;
        }
        return Ok(EXIT_OK);
    }
    if plan.is_empty() {
        if cli.json {
            write_apply_report(out, &lapctl_core::ApplyReport::default(), &style, true)?;
        } else {
            writeln!(out, "Nothing to do. This laptop matches lapctl.lock.")?;
        }
        return Ok(EXIT_OK);
    }
    write_plan(out, plan, &style, cli.json, false)?;
    Ok(EXIT_OK)
}

fn run_apply_with_streaming(
    resources: &[Box<dyn lapctl_core::Resource>],
    plan: &lapctl_core::Plan,
    ctx: &lapctl_core::Ctx,
    as_json: bool,
    show_spinner: bool,
    style: RenderStyle,
    out: &mut dyn Write,
) -> lapctl_core::ApplyReport {
    let mut active_spinner: Option<indicatif::ProgressBar> = None;
    Engine::apply_with_progress(resources, plan, ctx, |event| match event {
        ApplyEvent::Starting {
            index,
            total,
            action,
        } => {
            if show_spinner && action.action.is_executable() {
                let pb = indicatif::ProgressBar::new_spinner();
                pb.set_message(format!("[{index}/{total}] {}...", action.id));
                pb.enable_steady_tick(std::time::Duration::from_millis(80));
                active_spinner = Some(pb);
            }
        }
        ApplyEvent::Finished { result, .. } => {
            if let Some(pb) = active_spinner.take() {
                pb.finish_and_clear();
                let _ = std::io::stderr().flush();
            }
            if !as_json {
                let _ = write_apply_result_line(out, result, &style);
                let _ = out.flush();
            }
        }
    })
}

fn confirm_apply(
    deps: &RuntimeDeps,
    plan: &lapctl_core::Plan,
    out: &mut dyn Write,
) -> anyhow::Result<bool> {
    if !deps.stdin_is_tty || !deps.stdout_is_tty {
        bail!("refusing to prompt without an interactive TTY; pass `--yes` to apply");
    }
    let has_destructive = plan.actions.iter().any(|a| a.destructive);
    if has_destructive {
        let typed: String = dialoguer::Input::new()
            .with_prompt("Destructive overwrite planned. Type `overwrite` to confirm")
            .interact_text()?;
        if typed.trim() != "overwrite" {
            writeln!(out, "Aborted. No changes were made.")?;
            return Ok(false);
        }
    } else {
        let confirmed = dialoguer::Confirm::new()
            .with_prompt("Execute this plan?")
            .default(false)
            .interact()?;
        if !confirmed {
            writeln!(out, "Aborted. No changes were made.")?;
            return Ok(false);
        }
    }
    Ok(true)
}

fn persist_apply_artifacts(
    cli: &Cli,
    deps: &RuntimeDeps,
    cfg: &LoadedConfig,
    ctx: &lapctl_core::Ctx,
    state: &mut StateFile,
    kind_by_id: &BTreeMap<ResourceId, ResourceKind>,
    report: &lapctl_core::ApplyReport,
) -> anyhow::Result<()> {
    for res in &report.results {
        if let ResourceResult::Applied(outcome) = res
            && outcome.changed
        {
            let kind = kind_by_id
                .get(&outcome.id)
                .copied()
                .unwrap_or(ResourceKind::Package);
            state.record_apply(outcome, kind, BTreeMap::new());
        }
    }
    state.save(deps.fs.as_ref(), &ctx.state_file())?;

    let log_dir = ctx.state_dir.join("logs");
    let now = OffsetDateTime::now_utc();
    let ts = format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    );
    let log_path = log_dir.join(format!("{ts}.log"));
    let mut log_buf = Vec::new();
    let plain_style = RenderStyle {
        color: false,
        unicode: false,
    };
    let _ = write_apply_report(&mut log_buf, report, &plain_style, false);
    let _ = deps.fs.write(&log_path, &log_buf);

    let comp_dir = ctx.fs.expand_tilde("~/.local/share/lapctl/completions");
    for shell in &cfg.secrets.shells {
        let mut buf = Vec::new();
        if cmd_completions(cli, deps, *shell, &mut buf).is_ok() {
            let file_name = match shell {
                ShellKind::Zsh => "_lapctl",
                ShellKind::Bash => "lapctl.bash",
            };
            let _ = deps.fs.write(&comp_dir.join(file_name), &buf);
        }
    }
    Ok(())
}

/// `lapctl status`
pub fn cmd_status(
    cli: &Cli,
    deps: &RuntimeDeps,
    unmanaged: bool,
    non_interactive: bool,
    style: &RenderStyle,
    out: &mut dyn Write,
) -> anyhow::Result<i32> {
    let cfg = load_repo_config(cli, deps)?;
    let ctx = build_ctx(cli, deps, true, false, false);
    let installers = build_installers(&cfg, deps);

    if unmanaged {
        return cmd_status_unmanaged(cli, &cfg, &ctx, &installers, out);
    }

    let lock_path = ctx.repo_dir.join("lapctl.lock");
    let lock = Lockfile::load_optional(deps.fs.as_ref(), &lock_path)?;
    let state = StateFile::load(deps.fs.as_ref(), &ctx.state_file())?;
    let require_lock = cfg.packages.iter().any(|p| p.applies_to(&deps.platform));
    let resources = assemble_resources(&cfg, &lock, &state, &installers, &ctx, require_lock)?;
    let plan = Engine::plan(&resources, &ctx)?;

    // Interactive drift resolution for locally edited files when running on a TTY.
    if !cli.json && !non_interactive && deps.stdin_is_tty && deps.stdout_is_tty {
        let drifted: Vec<_> = plan
            .actions
            .iter()
            .filter(|a| {
                a.action == ActionKind::NeedsAttention
                    && matches!(a.kind, ResourceKind::Dotfile | ResourceKind::AppConfig)
            })
            .collect();

        for item in drifted {
            let path = item
                .id
                .as_str()
                .strip_prefix("file:")
                .unwrap_or(item.id.as_str());
            let choice = dialoguer::Select::new()
                .with_prompt(format!("Drift detected in `{path}`"))
                .items([
                    "Keep mine (capture into repo)",
                    "Take repo version (overwrite with backup)",
                    "Show diff",
                    "Skip",
                ])
                .default(3)
                .interact()?;
            match choice {
                0 => {
                    let deny = build_deny_list(&cfg.secrets, deps.fs.as_ref());
                    let res =
                        capture_path(&ctx.repo_dir, path, FileMode::Copy, &deny, deps.fs.as_ref())?;
                    writeln!(
                        out,
                        "Captured {} into {}.",
                        res.target_path, res.repo_source
                    )?;
                }
                1 => {
                    writeln!(
                        out,
                        "Run `lapctl apply --only {} --force` to overwrite with backup.",
                        item.id
                    )?;
                }
                2 => {
                    if let Some(diff) = &item.detail {
                        writeln!(out, "{diff}")?;
                    }
                }
                _ => {}
            }
        }
    }

    write_plan(out, &plan, style, cli.json, false)?;
    if !cli.json {
        write_repo_git_status(&ctx, out)?;
    }
    if plan.is_empty() {
        Ok(EXIT_OK)
    } else {
        Ok(EXIT_CHANGES_OR_DRIFT)
    }
}

fn write_repo_git_status(ctx: &lapctl_core::Ctx, out: &mut dyn Write) -> std::io::Result<()> {
    if ctx.runner.which("git").is_none() || !ctx.fs.is_dir(&ctx.repo_dir.join(".git")) {
        return Ok(());
    }
    let Ok(output) = ctx.runner.run(
        &CommandSpec::new("git")
            .args(["status", "--porcelain"])
            .current_dir(&ctx.repo_dir),
    ) else {
        return Ok(());
    };
    if !output.success() {
        return Ok(());
    }
    let stdout = output.stdout_str();
    let changed: Vec<&str> = stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.get(3..).unwrap_or(line).trim())
        .collect();
    if changed.is_empty() {
        return Ok(());
    }
    let preview: Vec<&str> = changed.iter().copied().take(3).collect();
    let more = if changed.len() > 3 {
        format!(", +{} more", changed.len() - 3)
    } else {
        String::new()
    };
    writeln!(
        out,
        "Repo {}: {} uncommitted change(s) ({}{more}).",
        ctx.repo_dir.display(),
        changed.len(),
        preview.join(", ")
    )
}

fn cmd_status_unmanaged(
    cli: &Cli,
    cfg: &LoadedConfig,
    ctx: &lapctl_core::Ctx,
    installers: &BTreeMap<InstallerKind, Arc<dyn Installer>>,
    out: &mut dyn Write,
) -> anyhow::Result<i32> {
    #[derive(Serialize)]
    struct Envelope {
        schema_version: u32,
        unmanaged: Vec<ObservedPackage>,
    }

    let managed_ids: BTreeSet<ResourceId> = cfg
        .packages
        .iter()
        .map(lapctl_core::PackageSpec::resource_id)
        .collect();
    let mut observed_by_kind: BTreeMap<InstallerKind, Vec<ObservedPackage>> = BTreeMap::new();
    for (&kind, installer) in installers {
        if kind == InstallerKind::Apt && !ctx.platform.is_linux() {
            continue;
        }
        let observed = match kind {
            InstallerKind::Brew => lapctl_installers::brew::observe_on_request(ctx),
            InstallerKind::Apt => lapctl_installers::apt::observe_manual(ctx),
            _ => installer.observe(ctx),
        };
        if let Ok(list) = observed {
            observed_by_kind.insert(kind, list);
        }
    }

    let managed_other_bins: BTreeSet<String> = observed_by_kind
        .iter()
        .filter(|(k, _)| matches!(k, InstallerKind::Go | InstallerKind::Uv))
        .flat_map(|(_, list)| list.iter().map(|p| p.name.clone()))
        .collect();

    let mut extras: Vec<ObservedPackage> = Vec::new();
    for (kind, list) in observed_by_kind {
        for pkg in list {
            if managed_ids.contains(&pkg.id) {
                continue;
            }
            if kind == InstallerKind::Url
                && should_ignore_unmanaged_url(&pkg, &managed_other_bins, ctx)
            {
                continue;
            }
            extras.push(pkg);
        }
    }
    extras.sort_by(|a, b| a.id.cmp(&b.id));

    if cli.json {
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&Envelope {
                schema_version: 1,
                unmanaged: extras,
            })?
        )?;
        return Ok(EXIT_OK);
    }

    if extras.is_empty() {
        writeln!(out, "No unmanaged packages found.")?;
        return Ok(EXIT_OK);
    }
    writeln!(out, "Unmanaged packages ({}):", extras.len())?;
    for pkg in &extras {
        let ver = pkg.version.as_deref().unwrap_or("unknown");
        writeln!(out, "  ? {:<34} {ver}", pkg.id)?;
    }
    Ok(EXIT_CHANGES_OR_DRIFT)
}

fn should_ignore_unmanaged_url(
    pkg: &ObservedPackage,
    managed_other_bins: &BTreeSet<String>,
    ctx: &lapctl_core::Ctx,
) -> bool {
    // Go and uv binaries live in `~/.local/bin` and are already reported as `pkg:go:*` / `pkg:uv:*`.
    if managed_other_bins.contains(&pkg.name) {
        return true;
    }
    let Some(path) = &pkg.path else {
        return false;
    };
    // Skip macOS `.app` bundles in `/Applications` unless declared in config.
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("app"))
    {
        return true;
    }
    // Skip symlinks managed by `uv` (`~/.local/share/uv/...` tool shims and Python versions).
    if let Ok(target) = ctx.fs.read_link(path) {
        let target_str = target.to_string_lossy();
        if target_str.contains("/.local/share/uv/") || target_str.contains("/uv/tools/") {
            return true;
        }
    }
    // Skip `uv` wrapper scripts whose shebang points into `~/.local/share/uv/`.
    if let Ok(bytes) = ctx.fs.read(path)
        && bytes.starts_with(b"#!")
    {
        let first_line = bytes.split(|&b| b == b'\n').next().unwrap_or(&[]);
        let shebang = String::from_utf8_lossy(first_line);
        if shebang.contains("/.local/share/uv/") || shebang.contains("/uv/tools/") {
            return true;
        }
    }
    false
}

/// `lapctl capture`
pub fn cmd_capture(
    cli: &Cli,
    deps: &RuntimeDeps,
    target: &str,
    mode: FileMode,
    out: &mut dyn Write,
) -> anyhow::Result<i32> {
    let repo = resolve_repo_dir(cli, deps.fs.as_ref());
    let deny = load_repo_config(cli, deps).map_or_else(
        |_| build_deny_list(&lapctl_config::SecretsFile::default(), deps.fs.as_ref()),
        |cfg| build_deny_list(&cfg.secrets, deps.fs.as_ref()),
    );

    let res = capture_path(&repo, target, mode, &deny, deps.fs.as_ref())?;
    if cli.json {
        #[derive(Serialize)]
        struct CaptureJson {
            schema_version: u32,
            target: String,
            source: String,
            mode: FileMode,
        }
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&CaptureJson {
                schema_version: 1,
                target: res.target_path,
                source: res.repo_source,
                mode: res.mode,
            })?
        )?;
    } else {
        writeln!(
            out,
            "Captured {} into {} (mode: {:?}).",
            res.target_path, res.repo_source, res.mode
        )?;
    }
    Ok(EXIT_OK)
}

/// Fast-path handler for `lapctl secrets env`.
pub fn cmd_secrets_env(
    cli: &Cli,
    deps: &RuntimeDeps,
    shell: ShellKind,
    unsafe_print: bool,
    out: &mut dyn Write,
) -> anyhow::Result<i32> {
    if deps.stdout_is_tty && !unsafe_print {
        bail!(
            "refusing to print secret values to an interactive terminal; run inside `eval \"$(lapctl secrets env --shell {})\"` or pass `--unsafe-print`",
            shell.as_str()
        );
    }

    let secrets_path_raw = load_repo_config(cli, deps).map_or_else(
        |_| "~/.config/lapctl/secrets.env".to_string(),
        |c| c.secrets.secrets_file,
    );
    let path = deps.fs.expand_tilde(&secrets_path_raw);
    if !deps.fs.exists(&path) {
        return Ok(EXIT_OK);
    }

    let store = SecretStore::load(deps.fs.as_ref(), &path)?;
    let rendered = store.render_shell_exports(shell);
    out.write_all(rendered.as_bytes())?;
    Ok(EXIT_OK)
}

/// `lapctl secrets <subcommand>`
pub fn cmd_secrets(
    cli: &Cli,
    deps: &RuntimeDeps,
    sub: &SecretsCommands,
    _style: &RenderStyle,
    out: &mut dyn Write,
) -> anyhow::Result<i32> {
    match sub {
        SecretsCommands::Env {
            shell,
            unsafe_print,
        } => cmd_secrets_env(cli, deps, (*shell).into(), *unsafe_print, out),
        SecretsCommands::Set { key } => {
            let cfg =
                load_repo_config(cli, deps).unwrap_or_else(|_| empty_loaded_config(cli, deps));
            let path = deps.fs.expand_tilde(&cfg.secrets.secrets_file);
            let mut store = SecretStore::load(deps.fs.as_ref(), &path)?;

            let secret = if deps.stdin_is_tty {
                let val = dialoguer::Password::new()
                    .with_prompt(format!("Value for {key}"))
                    .interact()?;
                SecretString::from(val)
            } else {
                let mut buf = String::new();
                std::io::stdin().read_to_string(&mut buf)?;
                let trimmed = buf.trim_end_matches(['\r', '\n']).to_string();
                SecretString::from(trimmed)
            };

            store.set(key.clone(), secret)?;
            store.save(deps.fs.as_ref(), &path)?;
            writeln!(
                out,
                "Set secret `{key}` in {} (mode 0600).",
                cfg.secrets.secrets_file
            )?;
            Ok(EXIT_OK)
        }
        SecretsCommands::Unset { key } => {
            let cfg =
                load_repo_config(cli, deps).unwrap_or_else(|_| empty_loaded_config(cli, deps));
            let path = deps.fs.expand_tilde(&cfg.secrets.secrets_file);
            let mut store = SecretStore::load(deps.fs.as_ref(), &path)?;
            if store.unset(key) {
                store.save(deps.fs.as_ref(), &path)?;
                writeln!(out, "Removed secret `{key}`.")?;
            } else {
                writeln!(out, "Secret `{key}` was not set.")?;
            }
            Ok(EXIT_OK)
        }
        SecretsCommands::Import { file } => {
            let cfg =
                load_repo_config(cli, deps).unwrap_or_else(|_| empty_loaded_config(cli, deps));
            let dest = deps.fs.expand_tilde(&cfg.secrets.secrets_file);
            let src_raw = deps
                .fs
                .read_to_string(file)
                .with_context(|| format!("could not read import file `{}`", file.display()))?;
            let incoming = parse_secrets_str(&src_raw)?;
            let imported_count = incoming.keys().len();
            let mut store = SecretStore::load(deps.fs.as_ref(), &dest)?;
            store.merge(incoming);
            store.save(deps.fs.as_ref(), &dest)?;
            writeln!(
                out,
                "Imported {imported_count} secrets into {} (mode 0600).",
                cfg.secrets.secrets_file
            )?;
            Ok(EXIT_OK)
        }
        SecretsCommands::List => cmd_secrets_list(cli, deps, out),
        SecretsCommands::Check => cmd_secrets_check(cli, deps, out),
    }
}

#[derive(Serialize)]
struct SecretKeyStatus {
    key: String,
    required: bool,
    present: bool,
}

fn cmd_secrets_list(cli: &Cli, deps: &RuntimeDeps, out: &mut dyn Write) -> anyhow::Result<i32> {
    #[derive(Serialize)]
    struct Envelope {
        schema_version: u32,
        secrets: Vec<SecretKeyStatus>,
    }

    let cfg = load_repo_config(cli, deps).unwrap_or_else(|_| empty_loaded_config(cli, deps));
    let path = deps.fs.expand_tilde(&cfg.secrets.secrets_file);
    let store = SecretStore::load(deps.fs.as_ref(), &path)?;
    let mut all_keys: BTreeSet<String> = cfg.secrets.required.iter().cloned().collect();
    for k in store.keys() {
        all_keys.insert(k);
    }

    let items: Vec<SecretKeyStatus> = all_keys
        .into_iter()
        .map(|key| SecretKeyStatus {
            required: cfg.secrets.required.contains(&key),
            present: store.contains(&key),
            key,
        })
        .collect();

    if cli.json {
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&Envelope {
                schema_version: 1,
                secrets: items,
            })?
        )?;
    } else if items.is_empty() {
        writeln!(out, "No secrets configured or set.")?;
    } else {
        for item in &items {
            let status = if item.present { "set" } else { "missing" };
            let req = if item.required { " (required)" } else { "" };
            writeln!(out, "  {:<28} {status}{req}", item.key)?;
        }
    }
    Ok(EXIT_OK)
}

fn cmd_secrets_check(cli: &Cli, deps: &RuntimeDeps, out: &mut dyn Write) -> anyhow::Result<i32> {
    #[derive(Serialize)]
    struct Envelope {
        schema_version: u32,
        ok: bool,
        problems: Vec<String>,
    }

    let cfg = load_repo_config(cli, deps)?;
    let path = deps.fs.expand_tilde(&cfg.secrets.secrets_file);
    let mut problems: Vec<String> = Vec::new();

    if deps.fs.exists(&path) {
        let mode = deps.fs.permissions(&path).unwrap_or(0);
        if mode != 0o600 {
            problems.push(format!(
                "{} has mode {mode:04o}, expected 0600 (fix: chmod 0600 {})",
                cfg.secrets.secrets_file, cfg.secrets.secrets_file
            ));
        }
        let store = SecretStore::load(deps.fs.as_ref(), &path)?;
        for req in &cfg.secrets.required {
            if !store.contains(req) {
                problems.push(format!(
                    "missing required secret `{req}` (fix: lapctl secrets set {req})"
                ));
            }
        }
    } else if !cfg.secrets.required.is_empty() {
        problems.push(format!(
            "secrets file {} does not exist",
            cfg.secrets.secrets_file
        ));
    }

    for sf in &cfg.secrets.secret_files {
        if !deps.platform.matches_os_filter(&sf.os) {
            continue;
        }
        let p = deps.fs.expand_tilde(&sf.path);
        let expected = u32::from_str_radix(sf.mode.trim_start_matches("0o"), 8).unwrap_or(0o600);
        if deps.fs.exists(&p) {
            let actual = deps.fs.permissions(&p).unwrap_or(0);
            if actual != expected {
                problems.push(format!(
                    "{} has mode {actual:04o}, expected {expected:04o}",
                    sf.path
                ));
            }
        } else {
            problems.push(format!("missing secret file {}", sf.path));
        }
    }

    if cli.json {
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&Envelope {
                schema_version: 1,
                ok: problems.is_empty(),
                problems: problems.clone(),
            })?
        )?;
    } else if problems.is_empty() {
        writeln!(out, "All secrets and secret files check out.")?;
    } else {
        for p in &problems {
            writeln!(out, "  ! {p}")?;
        }
    }

    if problems.is_empty() {
        Ok(EXIT_OK)
    } else {
        Ok(EXIT_CHANGES_OR_DRIFT)
    }
}

fn empty_loaded_config(cli: &Cli, deps: &RuntimeDeps) -> LoadedConfig {
    LoadedConfig {
        repo_dir: resolve_repo_dir(cli, deps.fs.as_ref()),
        profile: cli.profile.clone().unwrap_or_else(|| "base".into()),
        hostname: None,
        variables: BTreeMap::new(),
        toolchains: lapctl_config::ToolchainsConfig::default(),
        packages: Vec::new(),
        dotfiles: Vec::new(),
        apps: Vec::new(),
        hooks: Vec::new(),
        secrets: lapctl_config::SecretsFile::default(),
    }
}

/// `lapctl prune`
pub fn cmd_prune(
    cli: &Cli,
    deps: &RuntimeDeps,
    yes: bool,
    _style: &RenderStyle,
    out: &mut dyn Write,
) -> anyhow::Result<i32> {
    let cfg = load_repo_config(cli, deps)?;
    let ctx = build_ctx(cli, deps, false, false, false);
    let lock = Lockfile::load_optional(deps.fs.as_ref(), &ctx.repo_dir.join("lapctl.lock"))?;
    let mut state = StateFile::load(deps.fs.as_ref(), &ctx.state_file())?;
    let installers = build_installers(&cfg, deps);
    let resources = assemble_resources(&cfg, &lock, &state, &installers, &ctx, false)?;

    let active_ids: BTreeSet<ResourceId> = resources.iter().map(|r| r.id().clone()).collect();
    let orphans: Vec<_> = state
        .owned_orphans(&active_ids)
        .into_iter()
        .cloned()
        .collect();

    if orphans.is_empty() {
        writeln!(out, "Nothing to prune.")?;
        return Ok(EXIT_OK);
    }

    writeln!(
        out,
        "Resources owned by lapctl to remove ({}):",
        orphans.len()
    )?;
    for o in &orphans {
        writeln!(out, "  - {}", o.id)?;
    }

    if !yes {
        if !deps.stdin_is_tty || !deps.stdout_is_tty {
            bail!("refusing to prune without an interactive TTY; pass `--yes` to confirm");
        }
        let typed: String = dialoguer::Input::new()
            .with_prompt("Type `prune` to permanently remove these resources")
            .interact_text()?;
        if typed.trim() != "prune" {
            writeln!(out, "Aborted. No resources were removed.")?;
            return Ok(EXIT_OK);
        }
    }

    let deny = build_deny_list(&cfg.secrets, deps.fs.as_ref());
    for orphan in &orphans {
        match orphan.kind {
            ResourceKind::Dotfile | ResourceKind::AppConfig => {
                if let Some(raw_path) = orphan.id.as_str().strip_prefix("file:") {
                    let expanded = deps.fs.expand_tilde(raw_path);
                    if !deny.contains(&expanded) && deps.fs.exists(&expanded) {
                        deps.fs.remove_file(&expanded)?;
                    }
                }
            }
            ResourceKind::Package => {
                let parts: Vec<&str> = orphan.id.as_str().splitn(3, ':').collect();
                if parts.len() == 3
                    && let Ok(kind) = parts[1].parse::<InstallerKind>()
                    && let Some(inst) = installers.get(&kind)
                {
                    let obs = ObservedPackage {
                        id: orphan.id.clone(),
                        name: parts[2].to_string(),
                        installer: kind,
                        version: orphan.version.clone(),
                        sha256: None,
                        path: None,
                        cask: orphan.metadata.get("cask").is_some_and(|v| v == "true"),
                        module: None,
                    };
                    inst.uninstall(&obs, &ctx)?;
                }
            }
            _ => {}
        }
        state.remove(&orphan.id);
    }
    state.save(deps.fs.as_ref(), &ctx.state_file())?;
    writeln!(out, "Pruned {} resources.", orphans.len())?;
    Ok(EXIT_OK)
}

/// `lapctl fingerprint`
pub fn cmd_fingerprint(
    cli: &Cli,
    deps: &RuntimeDeps,
    diff_path: Option<&Path>,
    style: &RenderStyle,
    out: &mut dyn Write,
) -> anyhow::Result<i32> {
    let cfg = load_repo_config(cli, deps)?;
    let ctx = build_ctx(cli, deps, true, false, false);
    let lock = Lockfile::load_optional(deps.fs.as_ref(), &ctx.repo_dir.join("lapctl.lock"))?;
    let state = StateFile::load(deps.fs.as_ref(), &ctx.state_file())?;
    let installers = build_installers(&cfg, deps);

    let resources = assemble_resources(&cfg, &lock, &state, &installers, &ctx, false)?;
    let observed = Engine::observe_all(&resources, &ctx)?;
    let local_fp = MachineFingerprint::from_observed(&observed);

    if let Some(other_path) = diff_path {
        let raw = deps
            .fs
            .read_to_string(other_path)
            .with_context(|| format!("could not read fingerprint `{}`", other_path.display()))?;
        let remote_fp: MachineFingerprint = serde_json::from_str(&raw)
            .with_context(|| format!("invalid fingerprint JSON in `{}`", other_path.display()))?;
        let diffs = diff_fingerprints(&local_fp, &remote_fp);
        write_fingerprint(out, &local_fp, Some(&diffs), style, cli.json)?;
        return if diffs.is_empty() {
            Ok(EXIT_OK)
        } else {
            Ok(EXIT_CHANGES_OR_DRIFT)
        };
    }

    write_fingerprint(out, &local_fp, None, style, cli.json)?;
    Ok(EXIT_OK)
}

/// `lapctl doctor`
pub fn cmd_doctor(
    cli: &Cli,
    deps: &RuntimeDeps,
    style: &RenderStyle,
    out: &mut dyn Write,
) -> anyhow::Result<i32> {
    let mut checks = Vec::new();

    check_platform_tools(deps, &mut checks);

    // 7. Disk space (>= 5 GB free on HOME filesystem).
    let home_str = deps.fs.home_dir().display().to_string();
    let df_out = deps
        .runner
        .run(&CommandSpec::new("df").args(["-Pk", &home_str]));
    let (disk_ok, disk_detail) = match df_out {
        Ok(o) if o.success() => parse_df_avail_gb(&o.stdout_str()).map_or_else(
            || (true, "available".to_string()),
            |gb| (gb >= 5, format!("{gb} GB free")),
        ),
        _ => (false, "unable to check disk space".to_string()),
    };
    checks.push(DoctorCheck {
        name: "Disk space".into(),
        ok: disk_ok,
        detail: disk_detail,
        fix: (!disk_ok).then(|| "free at least 5 GB on your home volume".into()),
    });

    // 8. Network connectivity to GitHub API.
    let net_ok = deps
        .runner
        .run(&CommandSpec::new("curl").args(["-fsSI", "--max-time", "3", "https://api.github.com"]))
        .is_ok_and(|o| o.success());
    checks.push(DoctorCheck {
        name: "Network".into(),
        ok: net_ok,
        detail: if net_ok {
            "github.com reachable".into()
        } else {
            "unable to reach api.github.com".into()
        },
        fix: (!net_ok).then(|| "check internet connection or proxy settings".into()),
    });

    // 9. Config repository exists.
    let repo_dir = resolve_repo_dir(cli, deps.fs.as_ref());
    let repo_ok = deps.fs.is_dir(&repo_dir);
    checks.push(DoctorCheck {
        name: "Config repository".into(),
        ok: repo_ok,
        detail: repo_dir.display().to_string(),
        fix: (!repo_ok).then(|| format!("lapctl init --repo {}", repo_dir.display())),
    });

    write_doctor(out, &checks, style, cli.json)?;
    if checks.iter().all(|c| c.ok) {
        Ok(EXIT_OK)
    } else {
        Ok(EXIT_CHANGES_OR_DRIFT)
    }
}

fn check_platform_tools(deps: &RuntimeDeps, checks: &mut Vec<DoctorCheck>) {
    if deps.platform.is_macos() {
        let xcode_ok = deps
            .runner
            .run(&CommandSpec::new("xcode-select").arg("-p"))
            .is_ok_and(|o| o.success());
        checks.push(DoctorCheck {
            name: "Xcode CLT".into(),
            ok: xcode_ok,
            detail: if xcode_ok {
                "installed".into()
            } else {
                "missing".into()
            },
            fix: (!xcode_ok).then(|| "xcode-select --install".into()),
        });
        checks.push(check_binary(
            deps,
            "Homebrew",
            "brew",
            "/bin/bash -c \"$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)\"",
        ));
        checks.push(check_binary(deps, "Git", "git", "xcode-select --install"));
        checks.push(check_binary(
            deps,
            "Cargo / rustup",
            "cargo",
            "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh",
        ));
        checks.push(check_binary(deps, "uv", "uv", "brew install uv"));
        checks.push(check_binary(deps, "Go", "go", "brew install go"));
        return;
    }

    checks.push(check_binary(
        deps,
        "APT",
        "apt-get",
        "requires a Debian/Ubuntu-based Linux distribution",
    ));
    checks.push(check_binary(
        deps,
        "C compiler",
        "cc",
        "sudo apt-get install -y build-essential",
    ));
    checks.push(check_binary(
        deps,
        "curl",
        "curl",
        "sudo apt-get install -y curl",
    ));
    checks.push(check_binary(
        deps,
        "Git",
        "git",
        "sudo apt-get install -y git",
    ));
    checks.push(check_binary(
        deps,
        "Cargo / rustup",
        "cargo",
        "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh",
    ));
    checks.push(check_binary(
        deps,
        "uv",
        "uv",
        "curl -LsSf https://astral.sh/uv/install.sh | sh",
    ));
    checks.push(check_binary(
        deps,
        "Go",
        "go",
        "sudo apt-get install -y golang-go",
    ));
}

fn check_binary(deps: &RuntimeDeps, name: &str, bin: &str, fix: &str) -> DoctorCheck {
    let ok = deps.runner.which(bin).is_some();
    DoctorCheck {
        name: name.into(),
        ok,
        detail: if ok {
            "found on PATH".into()
        } else {
            "missing".into()
        },
        fix: (!ok).then(|| fix.into()),
    }
}

fn parse_df_avail_gb(stdout: &str) -> Option<u64> {
    let data_line = stdout.lines().nth(1)?;
    let avail_kb: u64 = data_line.split_whitespace().nth(3)?.parse().ok()?;
    Some(avail_kb / (1024 * 1024))
}

/// `lapctl scan`
pub fn cmd_scan(
    cli: &Cli,
    deps: &RuntimeDeps,
    staged: bool,
    out: &mut dyn Write,
) -> anyhow::Result<i32> {
    let repo_dir = resolve_repo_dir(cli, deps.fs.as_ref());
    let findings = if staged {
        scan_staged_files(&repo_dir, deps.runner.as_ref(), deps.fs.as_ref())?
    } else {
        scan_repo(&repo_dir, deps.fs.as_ref())?
    };

    if cli.json {
        #[derive(Serialize)]
        struct Envelope {
            schema_version: u32,
            clean: bool,
            findings: Vec<lapctl_secrets::ScanFinding>,
        }
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&Envelope {
                schema_version: 1,
                clean: findings.is_empty(),
                findings: findings.clone(),
            })?
        )?;
    } else if findings.is_empty() {
        writeln!(out, "Secret scan clean. No secrets found.")?;
    } else {
        writeln!(out, "Found {} potential secret issue(s):", findings.len())?;
        for f in &findings {
            if f.line == 0 {
                writeln!(out, "  ! {} ({})", f.path, f.rule)?;
            } else {
                writeln!(out, "  ! {}:{} ({})", f.path, f.line, f.rule)?;
            }
        }
    }

    if findings.is_empty() {
        Ok(EXIT_OK)
    } else {
        Ok(EXIT_ERROR)
    }
}

/// `lapctl completions`
pub fn cmd_completions(
    cli: &Cli,
    deps: &RuntimeDeps,
    shell: ShellKind,
    out: &mut dyn Write,
) -> anyhow::Result<i32> {
    let mut cmd = Cli::command();
    let target = match shell {
        ShellKind::Zsh => Shell::Zsh,
        ShellKind::Bash => Shell::Bash,
    };
    clap_complete::generate(target, &mut cmd, "lapctl", out);

    // Append resource IDs from the active repo config as a completion helper comment/list.
    if let Ok(cfg) = load_repo_config(cli, deps) {
        let mut ids: Vec<String> = cfg
            .packages
            .iter()
            .map(|p| p.resource_id().to_string())
            .collect();
        for df in &cfg.dotfiles {
            ids.push(ResourceId::file(&df.path).to_string());
        }
        ids.sort();
        if !ids.is_empty() {
            writeln!(out, "\n# lapctl configured resource IDs: {}", ids.join(" "))?;
        }
    }
    Ok(EXIT_OK)
}

/// `lapctl schema`
pub fn cmd_schema(out: &mut dyn Write) -> anyhow::Result<i32> {
    let schema = export_json_schema();
    writeln!(out, "{}", serde_json::to_string_pretty(&schema)?)?;
    Ok(EXIT_OK)
}
