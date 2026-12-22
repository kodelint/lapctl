//! Assemble all managed [`Resource`] instances from config, lockfile, state, and installers.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use globset::{Glob, GlobMatcher};
use lapctl_config::LoadedConfig;
use lapctl_core::{
    CoreError, CoreResult, Ctx, Installer, InstallerKind, Plan, PlannedAction, Resource,
    ResourceId, ResourceKind,
};
use lapctl_files::{DotfileResource, PlistResource};
use lapctl_installers::{
    BatchObserver, GoToolchainResource, PackageResource, PostInstallHookResource,
    PythonToolchainResource, RustToolchainResource,
};
use lapctl_lock::Lockfile;
use lapctl_secrets::{SecretFileResource, SecretKeyResource, ShellHookResource, build_deny_list};
use lapctl_state::StateFile;

/// Build the full list of resources managed for the active profile and platform.
pub fn assemble_resources(
    config: &LoadedConfig,
    lock: &Lockfile,
    state: &StateFile,
    installers: &BTreeMap<InstallerKind, Arc<dyn Installer>>,
    ctx: &Ctx,
    require_lock: bool,
) -> CoreResult<Vec<Box<dyn Resource>>> {
    let mut resources: Vec<Box<dyn Resource>> = Vec::new();
    let deny_paths = build_deny_list(&config.secrets, ctx.fs.as_ref());

    push_toolchains_and_packages(config, lock, installers, ctx, require_lock, &mut resources)?;

    // 3. Regular dotfiles (with profile, platform, and hostname injected into template variables).
    let mut vars = config.variables.clone();
    vars.insert("profile".into(), config.profile.clone());
    vars.entry("os".into())
        .or_insert_with(|| ctx.platform.os_name().to_string());
    vars.entry("arch".into())
        .or_insert_with(|| ctx.platform.short_arch().to_string());
    if let Some(host) = &config.hostname {
        vars.insert("hostname".into(), host.clone());
    }

    let mut dotfile_paths = BTreeSet::new();
    for df in &config.dotfiles {
        if !ctx.platform.matches_os_filter(&df.os) {
            continue;
        }
        dotfile_paths.insert(df.path.clone());
        let id = ResourceId::file(&df.path);
        let last_hash = state.last_written_hash(&id).map(ToString::to_string);
        resources.push(Box::new(DotfileResource::new(
            df.clone(),
            ResourceKind::Dotfile,
            vars.clone(),
            last_hash,
            deny_paths.clone(),
            Vec::new(),
        )));
    }

    // 4. App config files and macOS plists (depend on their app's package when present).
    push_app_resources(
        config,
        state,
        ctx,
        &vars,
        &deny_paths,
        &dotfile_paths,
        &mut resources,
    );

    // 5. Secrets shell hooks, required secret keys, and required secret files.
    for shell in &config.secrets.shells {
        // Ensure shell hook runs after dotfile `~/.zshrc` or `~/.bashrc` if tracked.
        let mut deps = Vec::new();
        let rc = match shell {
            lapctl_config::ShellKind::Zsh => "~/.zshrc",
            lapctl_config::ShellKind::Bash => "~/.bashrc",
        };
        if dotfile_paths.contains(rc) {
            deps.push(ResourceId::file(rc));
        }
        resources.push(Box::new(ShellHookResource::new(*shell, deps)));
    }
    for key in &config.secrets.required {
        resources.push(Box::new(SecretKeyResource::new(
            key,
            &config.secrets.secrets_file,
        )));
    }
    for sf in &config.secrets.secret_files {
        if !ctx.platform.matches_os_filter(&sf.os) {
            continue;
        }
        resources.push(Box::new(SecretFileResource::new(sf.clone())));
    }

    // 6. Guarded post-install hooks.
    for hook in &config.hooks {
        if !ctx.platform.matches_os_filter(&hook.os) {
            continue;
        }
        let deps: Vec<ResourceId> = hook
            .depends_on
            .iter()
            .map(|d| ResourceId::new(d.clone()))
            .collect();
        resources.push(Box::new(PostInstallHookResource::new(
            &hook.name,
            &hook.command,
            hook.creates.clone(),
            hook.unless.clone(),
            deps,
        )));
    }

    Ok(resources)
}

fn push_app_resources(
    config: &LoadedConfig,
    state: &StateFile,
    ctx: &Ctx,
    vars: &BTreeMap<String, String>,
    deny_paths: &[std::path::PathBuf],
    dotfile_paths: &BTreeSet<String>,
    resources: &mut Vec<Box<dyn Resource>>,
) {
    for app in &config.apps {
        if !ctx.platform.matches_os_filter(&app.os) {
            continue;
        }
        let app_pkg_dep: Vec<ResourceId> = app
            .install
            .as_ref()
            .and_then(|inst| {
                let mut pkg = inst.to_package_config(&app.name);
                if pkg.os.is_empty() && !app.os.is_empty() {
                    pkg.os.clone_from(&app.os);
                }
                let spec = pkg.to_spec(config.toolchains.python.as_deref());
                spec.applies_to(&ctx.platform)
                    .then(|| vec![ResourceId::pkg(pkg.installer, &pkg.name)])
            })
            .unwrap_or_default();

        for file_cfg in &app.files {
            if !ctx.platform.matches_os_filter(&file_cfg.os)
                || dotfile_paths.contains(&file_cfg.path)
            {
                continue;
            }
            let id = ResourceId::file(&file_cfg.path);
            let last_hash = state.last_written_hash(&id).map(ToString::to_string);
            resources.push(Box::new(DotfileResource::new(
                file_cfg.clone(),
                ResourceKind::AppConfig,
                vars.clone(),
                last_hash,
                deny_paths.to_vec(),
                app_pkg_dep.clone(),
            )));
        }

        if ctx.platform.is_macos() {
            for plist_cfg in &app.plist {
                resources.push(Box::new(PlistResource::new(
                    plist_cfg.clone(),
                    app.process_name.clone(),
                    app_pkg_dep.clone(),
                )));
            }
        }
    }
}

fn push_toolchains_and_packages(
    config: &LoadedConfig,
    lock: &Lockfile,
    installers: &BTreeMap<InstallerKind, Arc<dyn Installer>>,
    ctx: &Ctx,
    require_lock: bool,
    resources: &mut Vec<Box<dyn Resource>>,
) -> CoreResult<()> {
    let mut available_toolchains: Vec<ResourceId> = Vec::new();

    if let Some(rust) = &config.toolchains.rust {
        let tc = lock
            .find_toolchain(&ResourceId::toolchain("rust"))
            .map_or_else(|| rust.channel.clone(), |l| l.version.clone());
        let comps = lock
            .find_toolchain(&ResourceId::toolchain("rust"))
            .filter(|l| !l.components.is_empty())
            .map_or_else(|| rust.components.clone(), |l| l.components.clone());
        available_toolchains.push(ResourceId::toolchain("rust"));
        resources.push(Box::new(RustToolchainResource::new(tc, comps)));
    }
    if let Some(go) = &config.toolchains.go {
        let ver = lock
            .find_toolchain(&ResourceId::toolchain("go"))
            .map_or_else(|| go.clone(), |l| l.version.clone());
        available_toolchains.push(ResourceId::toolchain("go"));
        resources.push(Box::new(GoToolchainResource::new(ver)));
    }
    if let Some(py) = &config.toolchains.python {
        let ver = lock
            .find_toolchain(&ResourceId::toolchain("python"))
            .map_or_else(|| py.clone(), |l| l.version.clone());
        available_toolchains.push(ResourceId::toolchain("python"));
        resources.push(Box::new(PythonToolchainResource::new(ver)));
    }

    let batch = Arc::new(BatchObserver::new());
    let mut missing: Vec<String> = Vec::new();
    let mut matched: Vec<(&lapctl_core::PackageSpec, lapctl_core::LockedPackage)> = Vec::new();
    for spec in &config.packages {
        if !spec.applies_to(&ctx.platform) {
            continue;
        }
        let id = spec.resource_id();
        match lock.find_package(&id, &ctx.platform) {
            Some(l) => matched.push((spec, l.clone())),
            None if require_lock => missing.push(id.to_string()),
            None => {}
        }
    }

    if !missing.is_empty() {
        missing.sort();
        if missing.len() == 1 {
            return Err(CoreError::MissingLockEntry {
                id: missing.remove(0),
                platform: ctx.platform.triple().to_string(),
            });
        }
        return Err(CoreError::Other(format!(
            "{} packages missing from `lapctl.lock` on platform `{}`:\n  {}\nrun `lapctl lock` or omit `--locked`",
            missing.len(),
            ctx.platform.triple(),
            missing.join("\n  ")
        )));
    }

    for (spec, locked) in matched {
        let installer = installers.get(&spec.installer).ok_or_else(|| {
            CoreError::Other(format!("no installer registered for `{}`", spec.installer))
        })?;
        resources.push(Box::new(PackageResource::new(
            locked,
            Arc::clone(installer),
            Arc::clone(&batch),
            &available_toolchains,
        )));
    }

    Ok(())
}

/// Filter a [`Plan`] by resource IDs, group aliases (`dotfiles`, `apps`, `packages`, `toolchains`,
/// `secrets`, `hooks`), or glob patterns (`file:*`, `pkg:brew:*`).
pub fn filter_plan(plan: &Plan, only: &[String], skip: &[String]) -> Plan {
    let only_rules = compile_filter_rules(only);
    let skip_rules = compile_filter_rules(skip);

    let actions = plan
        .actions
        .iter()
        .filter(|a| {
            let keep_only = only_rules.is_empty() || only_rules.iter().any(|r| r.matches(a));
            let excluded = skip_rules.iter().any(|r| r.matches(a));
            keep_only && !excluded
        })
        .cloned()
        .collect();

    Plan {
        actions,
        observed_count: plan.observed_count,
        observed: plan.observed.clone(),
        duration_ms: plan.duration_ms,
    }
}

enum FilterRule {
    Group(FilterGroup),
    Glob(GlobMatcher),
    Exact(String),
}

#[derive(Clone, Copy)]
enum FilterGroup {
    Toolchains,
    Packages,
    Dotfiles,
    Apps,
    Secrets,
    Hooks,
}

impl FilterGroup {
    fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "toolchain" | "toolchains" => Some(Self::Toolchains),
            "pkg" | "package" | "packages" => Some(Self::Packages),
            "file" | "files" | "dotfile" | "dotfiles" => Some(Self::Dotfiles),
            "app" | "apps" => Some(Self::Apps),
            "secret" | "secrets" => Some(Self::Secrets),
            "hook" | "hooks" => Some(Self::Hooks),
            _ => None,
        }
    }

    fn matches(self, kind: ResourceKind) -> bool {
        match self {
            Self::Toolchains => kind == ResourceKind::Toolchain,
            Self::Packages => kind == ResourceKind::Package,
            Self::Dotfiles => kind == ResourceKind::Dotfile,
            Self::Apps => matches!(
                kind,
                ResourceKind::AppConfig | ResourceKind::Plist | ResourceKind::App
            ),
            Self::Secrets => matches!(
                kind,
                ResourceKind::Secret | ResourceKind::SecretFile | ResourceKind::ShellHook
            ),
            Self::Hooks => kind == ResourceKind::PostInstallHook,
        }
    }
}

impl FilterRule {
    fn matches(&self, action: &PlannedAction) -> bool {
        match self {
            Self::Group(group) => group.matches(action.kind),
            Self::Glob(matcher) => matcher.is_match(action.id.as_str()),
            Self::Exact(raw) => action.id.as_str() == raw,
        }
    }
}

fn compile_filter_rules(patterns: &[String]) -> Vec<FilterRule> {
    patterns
        .iter()
        .map(|raw| raw.trim())
        .filter(|raw| !raw.is_empty())
        .map(|raw| {
            if let Some(group) = FilterGroup::parse(raw) {
                return FilterRule::Group(group);
            }
            if (raw.contains('*') || raw.contains('?') || raw.contains('['))
                && let Ok(glob) = Glob::new(raw)
            {
                return FilterRule::Glob(glob.compile_matcher());
            }
            FilterRule::Exact(raw.to_string())
        })
        .collect()
}
