//! Homebrew installer (`brew install` / `brew install --cask`) observing via one batched
//! `brew info --json=v2 --installed` call.

use std::sync::{Arc, Mutex};

use lapctl_core::{
    CommandRunner, CommandSpec, CoreError, CoreResult, Ctx, Installer, InstallerKind,
    LockedPackage, ObservedPackage, PackageSpec, Platform, ResourceId, SystemCommandRunner,
};
use serde::Deserialize;

/// Package installer backed by Homebrew.
///
/// Serializes mutating `brew` operations internally because Homebrew holds a global lock.
pub struct BrewInstaller {
    runner: Arc<dyn CommandRunner>,
    write_lock: Mutex<()>,
}

impl std::fmt::Debug for BrewInstaller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrewInstaller").finish_non_exhaustive()
    }
}

impl Default for BrewInstaller {
    fn default() -> Self {
        Self::new()
    }
}

impl BrewInstaller {
    /// Create a [`BrewInstaller`] using [`SystemCommandRunner`] for `resolve`.
    pub fn new() -> Self {
        Self::with_runner(Arc::new(SystemCommandRunner))
    }

    /// Create a [`BrewInstaller`] with an injected [`CommandRunner`] for offline resolution tests.
    pub fn with_runner(runner: Arc<dyn CommandRunner>) -> Self {
        Self {
            runner,
            write_lock: Mutex::new(()),
        }
    }
}

#[derive(Debug, Deserialize)]
struct BrewInfoV2 {
    #[serde(default)]
    formulae: Vec<BrewFormula>,
    #[serde(default)]
    casks: Vec<BrewCask>,
}

#[derive(Debug, Deserialize)]
struct BrewFormula {
    name: String,
    #[serde(default)]
    versions: BrewFormulaVersions,
    #[serde(default)]
    installed: Vec<BrewFormulaInstalled>,
}

#[derive(Debug, Default, Deserialize)]
struct BrewFormulaVersions {
    #[serde(default)]
    stable: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BrewFormulaInstalled {
    version: String,
    #[serde(default)]
    installed_on_request: bool,
}

#[derive(Debug, Deserialize)]
struct BrewCask {
    token: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    installed: Option<String>,
}

/// Parse `brew info --json=v2 --installed` output into [`ObservedPackage`] entries.
pub fn parse_brew_info_json(raw: &str) -> CoreResult<Vec<ObservedPackage>> {
    parse_brew_info_json_filtered(raw, false)
}

/// Parse `brew info --json=v2 --installed` output, optionally keeping only user-requested formulae.
///
/// Casks are always included because Homebrew does not install casks as transitive dependencies.
pub fn parse_brew_info_json_filtered(
    raw: &str,
    only_on_request: bool,
) -> CoreResult<Vec<ObservedPackage>> {
    let parsed: BrewInfoV2 = serde_json::from_str(raw)
        .map_err(|e| CoreError::Other(format!("failed to parse brew json output: {e}")))?;

    let mut out = Vec::new();
    for f in parsed.formulae {
        if only_on_request
            && !f.installed.is_empty()
            && !f.installed.iter().any(|i| i.installed_on_request)
        {
            continue;
        }
        let ver = f
            .installed
            .first()
            .map(|i| i.version.clone())
            .or(f.versions.stable);
        out.push(ObservedPackage {
            id: ResourceId::pkg(InstallerKind::Brew, &f.name),
            name: f.name,
            installer: InstallerKind::Brew,
            version: ver,
            sha256: None,
            path: None,
            cask: false,
            module: None,
        });
    }
    for c in parsed.casks {
        let ver = c.installed.or(c.version);
        out.push(ObservedPackage {
            id: ResourceId::pkg(InstallerKind::Brew, &c.token),
            name: c.token,
            installer: InstallerKind::Brew,
            version: ver,
            sha256: None,
            path: None,
            cask: true,
            module: None,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// Observe only user-requested Homebrew formulae and casks (filters out transitive dependencies).
pub fn observe_on_request(ctx: &Ctx) -> CoreResult<Vec<ObservedPackage>> {
    if ctx.runner.which("brew").is_none() {
        return Ok(Vec::new());
    }
    let cmd = brew_cmd(&["info", "--json=v2", "--installed"]);
    let out = ctx.runner.run(&cmd)?;
    if !out.success() {
        return Err(CoreError::CommandFailed {
            program: cmd.program,
            code: out.status_code,
            stderr: out.stderr_str(),
        });
    }
    parse_brew_info_json_filtered(&out.stdout_str(), true)
}

/// Build a `brew` command with `HOMEBREW_NO_AUTO_UPDATE=1` set.
pub fn brew_cmd(args: &[&str]) -> CommandSpec {
    CommandSpec::new("brew")
        .args(args.iter().copied())
        .env("HOMEBREW_NO_AUTO_UPDATE", "1")
}

fn locked_brew(spec: &PackageSpec, version: String, platform: &Platform) -> LockedPackage {
    LockedPackage {
        id: spec.resource_id(),
        name: spec.name.clone(),
        installer: InstallerKind::Brew,
        version,
        platform: platform.triple().to_string(),
        url: None,
        sha256: None,
        cask: spec.cask,
        tap: spec.tap.clone(),
        features: Vec::new(),
        git: None,
        branch: None,
        module: None,
        python: None,
        bin: None,
        needs_sudo: false,
    }
}

impl Installer for BrewInstaller {
    fn kind(&self) -> InstallerKind {
        InstallerKind::Brew
    }

    fn preflight(&self, ctx: &Ctx) -> CoreResult<()> {
        if ctx.runner.which("brew").is_none() {
            return Err(CoreError::PreflightFailed {
                component: "brew".into(),
                reason: "Homebrew not found on PATH; run scripts/bootstrap.sh or install Homebrew"
                    .into(),
            });
        }
        Ok(())
    }

    fn resolve(&self, spec: &PackageSpec, platform: &Platform) -> CoreResult<LockedPackage> {
        let version = if let Some(v) = spec.version.as_deref().filter(|v| *v != "latest") {
            v.to_string()
        } else {
            let mut cmd = CommandSpec::new("brew")
                .args(["info", "--json=v2"])
                .env("HOMEBREW_NO_AUTO_UPDATE", "1");
            if spec.cask {
                cmd = cmd.arg("--cask");
            }
            cmd = cmd.arg(&spec.name);

            let out = self.runner.run(&cmd)?;
            if !out.success() {
                return Err(CoreError::CommandFailed {
                    program: cmd.program,
                    code: out.status_code,
                    stderr: out.stderr_str(),
                });
            }
            let parsed = parse_brew_info_json(&out.stdout_str())?;
            parsed
                .into_iter()
                .find(|p| p.name == spec.name)
                .and_then(|p| p.version)
                .unwrap_or_else(|| "unknown".to_string())
        };

        Ok(LockedPackage {
            id: spec.resource_id(),
            name: spec.name.clone(),
            installer: InstallerKind::Brew,
            version,
            platform: platform.triple().to_string(),
            url: None,
            sha256: None,
            cask: spec.cask,
            tap: spec.tap.clone(),
            features: Vec::new(),
            git: None,
            branch: None,
            module: None,
            python: None,
            bin: None,
            needs_sudo: false,
        })
    }

    fn resolve_batch(
        &self,
        specs: &[&PackageSpec],
        platform: &Platform,
    ) -> CoreResult<Vec<LockedPackage>> {
        let mut versions: std::collections::BTreeMap<(bool, String), String> =
            std::collections::BTreeMap::new();

        let formulae: Vec<&str> = specs
            .iter()
            .filter(|s| !s.cask && matches!(s.version.as_deref(), None | Some("latest")))
            .map(|s| s.name.as_str())
            .collect();
        let casks: Vec<&str> = specs
            .iter()
            .filter(|s| s.cask && matches!(s.version.as_deref(), None | Some("latest")))
            .map(|s| s.name.as_str())
            .collect();

        if !formulae.is_empty() {
            let mut cmd = CommandSpec::new("brew")
                .args(["info", "--json=v2", "--formula"])
                .env("HOMEBREW_NO_AUTO_UPDATE", "1");
            for name in &formulae {
                cmd = cmd.arg(*name);
            }
            if let Ok(out) = self.runner.run(&cmd)
                && out.success()
                && let Ok(parsed) = parse_brew_info_json(&out.stdout_str())
            {
                for item in parsed {
                    if let Some(ver) = item.version {
                        versions.insert((false, item.name), ver);
                    }
                }
            }
        }

        if !casks.is_empty() {
            let mut cmd = CommandSpec::new("brew")
                .args(["info", "--json=v2", "--cask"])
                .env("HOMEBREW_NO_AUTO_UPDATE", "1");
            for name in &casks {
                cmd = cmd.arg(*name);
            }
            if let Ok(out) = self.runner.run(&cmd)
                && out.success()
                && let Ok(parsed) = parse_brew_info_json(&out.stdout_str())
            {
                for item in parsed {
                    if let Some(ver) = item.version {
                        versions.insert((true, item.name), ver);
                    }
                }
            }
        }

        let mut resolved = Vec::with_capacity(specs.len());
        for spec in specs {
            if let Some(ver) = spec.version.as_deref().filter(|v| *v != "latest") {
                resolved.push(locked_brew(spec, ver.to_string(), platform));
            } else if let Some(ver) = versions.get(&(spec.cask, spec.name.clone())) {
                resolved.push(locked_brew(spec, ver.clone(), platform));
            } else {
                // Fallback to per-package resolve (handles tapped full names or partial failures).
                resolved.push(self.resolve(spec, platform)?);
            }
        }
        Ok(resolved)
    }

    fn latest_version(
        &self,
        spec: &PackageSpec,
        _platform: &Platform,
    ) -> CoreResult<Option<String>> {
        if self.runner.which("brew").is_none() {
            return Ok(None);
        }
        let mut cmd = CommandSpec::new("brew")
            .args(["info", "--json=v2"])
            .env("HOMEBREW_NO_AUTO_UPDATE", "1");
        if spec.cask {
            cmd = cmd.arg("--cask");
        } else {
            cmd = cmd.arg("--formula");
        }
        cmd = cmd.arg(&spec.name);
        let out = self.runner.run(&cmd)?;
        if !out.success() {
            return Ok(None);
        }
        let parsed = parse_brew_info_json(&out.stdout_str())?;
        Ok(parsed
            .into_iter()
            .find(|p| p.name == spec.name)
            .and_then(|p| p.version))
    }

    fn latest_versions_batch(
        &self,
        specs: &[&PackageSpec],
        _platform: &Platform,
    ) -> CoreResult<std::collections::BTreeMap<ResourceId, String>> {
        let mut out_map = std::collections::BTreeMap::new();
        if self.runner.which("brew").is_none() || specs.is_empty() {
            return Ok(out_map);
        }

        let mut by_key: std::collections::BTreeMap<(bool, String), String> =
            std::collections::BTreeMap::new();
        let formulae: Vec<&str> = specs
            .iter()
            .filter(|s| !s.cask)
            .map(|s| s.name.as_str())
            .collect();
        let casks: Vec<&str> = specs
            .iter()
            .filter(|s| s.cask)
            .map(|s| s.name.as_str())
            .collect();

        for (is_cask, names) in [(false, formulae), (true, casks)] {
            if names.is_empty() {
                continue;
            }
            let flag = if is_cask { "--cask" } else { "--formula" };
            let mut cmd = CommandSpec::new("brew")
                .args(["info", "--json=v2", flag])
                .env("HOMEBREW_NO_AUTO_UPDATE", "1");
            for name in &names {
                cmd = cmd.arg(*name);
            }
            if let Ok(out) = self.runner.run(&cmd)
                && out.success()
                && let Ok(parsed) = parse_brew_info_json(&out.stdout_str())
            {
                for item in parsed {
                    if let Some(ver) = item.version {
                        by_key.insert((is_cask, item.name), ver);
                    }
                }
            }
        }

        for spec in specs {
            if let Some(ver) = by_key.get(&(spec.cask, spec.name.clone())) {
                out_map.insert(spec.resource_id(), ver.clone());
            }
        }
        Ok(out_map)
    }

    fn observe(&self, ctx: &Ctx) -> CoreResult<Vec<ObservedPackage>> {
        if ctx.runner.which("brew").is_none() {
            return Ok(Vec::new());
        }
        let cmd = brew_cmd(&["info", "--json=v2", "--installed"]);
        let out = ctx.runner.run(&cmd)?;
        if !out.success() {
            return Err(CoreError::CommandFailed {
                program: cmd.program,
                code: out.status_code,
                stderr: out.stderr_str(),
            });
        }
        parse_brew_info_json(&out.stdout_str())
    }

    fn install(&self, pkg: &LockedPackage, ctx: &Ctx) -> CoreResult<()> {
        let _guard = self.write_lock.lock();
        if let Some(tap) = &pkg.tap {
            let tap_cmd = brew_cmd(&["tap", tap]);
            let tap_out = ctx.runner.run(&tap_cmd)?;
            if !tap_out.success() {
                return Err(CoreError::CommandFailed {
                    program: tap_cmd.program,
                    code: tap_out.status_code,
                    stderr: tap_out.stderr_str(),
                });
            }
        }

        let cmd = if pkg.cask {
            if ctx.force {
                brew_cmd(&["install", "--cask", "--force", &pkg.name])
            } else {
                brew_cmd(&["install", "--cask", &pkg.name])
            }
        } else {
            brew_cmd(&["install", &pkg.name])
        };
        let out = ctx.runner.run(&cmd)?;
        if out.success() {
            return Ok(());
        }

        let stderr = out.stderr_str();
        // When a cask app already exists in /Applications outside Homebrew, safely try `--adopt` first.
        if pkg.cask && !ctx.force && stderr.contains("already an App at") {
            let adopt_cmd = brew_cmd(&["install", "--cask", "--adopt", &pkg.name]);
            let adopt_out = ctx.runner.run(&adopt_cmd)?;
            if adopt_out.success() {
                return Ok(());
            }
            return Err(CoreError::Other(format!(
                "cask `{}` already exists in /Applications outside Homebrew and differs from the cask version; run `lapctl apply --only {} --force` to let Homebrew replace it, or remove it from config",
                pkg.name, pkg.id
            )));
        }

        Err(CoreError::CommandFailed {
            program: cmd.program,
            code: out.status_code,
            stderr,
        })
    }

    fn upgrade(&self, pkg: &LockedPackage, ctx: &Ctx) -> CoreResult<()> {
        let guard = self.write_lock.lock();
        let cmd = if pkg.cask {
            brew_cmd(&["upgrade", "--cask", &pkg.name])
        } else {
            brew_cmd(&["upgrade", &pkg.name])
        };
        let out = ctx.runner.run(&cmd)?;
        if out.success() {
            return Ok(());
        }
        let stderr = out.stderr_str();
        if stderr.contains("already installed") {
            return Ok(());
        }
        if stderr.contains("not installed") {
            drop(guard);
            return self.install(pkg, ctx);
        }
        Err(CoreError::CommandFailed {
            program: cmd.program,
            code: out.status_code,
            stderr,
        })
    }

    fn uninstall(&self, pkg: &ObservedPackage, ctx: &Ctx) -> CoreResult<()> {
        let _guard = self.write_lock.lock();
        let cmd = if pkg.cask {
            brew_cmd(&["uninstall", "--cask", &pkg.name])
        } else {
            brew_cmd(&["uninstall", &pkg.name])
        };
        let out = ctx.runner.run(&cmd)?;
        if !out.success() {
            return Err(CoreError::CommandFailed {
                program: cmd.program,
                code: out.status_code,
                stderr: out.stderr_str(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use lapctl_core::{CommandOutput, FakeCommandRunner, LocalFs};

    use super::*;

    #[test]
    fn parses_brew_info_fixture_and_installs_with_no_auto_update() {
        let fixture = include_str!("../../../tests/fixtures/brew_info_v2.json");
        let observed = parse_brew_info_json(fixture).unwrap();
        assert_eq!(observed.len(), 3);
        let ghostty = observed.iter().find(|p| p.name == "ghostty").unwrap();
        assert!(ghostty.cask);
        assert_eq!(ghostty.version.as_deref(), Some("1.2.3"));

        let tmp = tempfile::tempdir().unwrap();
        let runner =
            Arc::new(FakeCommandRunner::new().with_binary("brew", "/opt/homebrew/bin/brew"));
        runner.on_exact(
            "brew",
            &["info", "--json=v2", "--installed"],
            CommandOutput::ok(fixture),
        );
        runner.on_prefix("brew", &["tap"], CommandOutput::ok(""));
        runner.on_prefix("brew", &["install"], CommandOutput::ok(""));

        let ctx = Ctx::new(
            tmp.path(),
            Arc::clone(&runner) as _,
            Arc::new(LocalFs::new(tmp.path())),
        );
        let installer = BrewInstaller::with_runner(Arc::clone(&runner) as _);
        assert_eq!(installer.observe(&ctx).unwrap().len(), 3);

        let pkg = LockedPackage {
            id: ResourceId::pkg(InstallerKind::Brew, "ghostty"),
            name: "ghostty".into(),
            installer: InstallerKind::Brew,
            version: "1.2.3".into(),
            platform: Platform::AARCH64_APPLE_DARWIN.into(),
            url: None,
            sha256: None,
            cask: true,
            tap: Some("custom/tap".into()),
            features: vec![],
            git: None,
            branch: None,
            module: None,
            python: None,
            bin: None,
            needs_sudo: false,
        };
        installer.install(&pkg, &ctx).unwrap();

        let recorded = runner.recorded();
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[1].args, vec!["tap", "custom/tap"]);
        assert_eq!(recorded[2].args, vec!["install", "--cask", "ghostty"]);
        assert_eq!(
            recorded[2]
                .env
                .get("HOMEBREW_NO_AUTO_UPDATE")
                .map(String::as_str),
            Some("1")
        );
    }

    #[test]
    fn observe_on_request_filters_transitive_dependencies() {
        let raw = r#"{
            "formulae": [
                {"name": "jq", "installed": [{"version": "1.8.1", "installed_on_request": true}]},
                {"name": "oniguruma", "installed": [{"version": "6.9.10", "installed_on_request": false}]}
            ],
            "casks": [
                {"token": "warp", "installed": "0.2026.11"}
            ]
        }"#;
        let filtered = parse_brew_info_json_filtered(raw, true).unwrap();
        let names: Vec<&str> = filtered.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["jq", "warp"]);
    }

    #[test]
    fn cask_already_in_applications_retries_adopt_and_suggests_force() {
        let tmp = tempfile::tempdir().unwrap();
        let runner =
            Arc::new(FakeCommandRunner::new().with_binary("brew", "/opt/homebrew/bin/brew"));
        runner.on_exact(
            "brew",
            &["install", "--cask", "warp"],
            CommandOutput::err(
                1,
                "Error: warp: It seems there is already an App at '/Applications/Warp.app'.",
            ),
        );
        runner.on_exact(
            "brew",
            &["install", "--cask", "--adopt", "warp"],
            CommandOutput::ok(""),
        );

        let pkg = LockedPackage {
            id: ResourceId::pkg(InstallerKind::Brew, "warp"),
            name: "warp".into(),
            installer: InstallerKind::Brew,
            version: "0.2026.11".into(),
            platform: Platform::AARCH64_APPLE_DARWIN.into(),
            url: None,
            sha256: None,
            cask: true,
            tap: None,
            features: vec![],
            git: None,
            branch: None,
            module: None,
            python: None,
            bin: None,
            needs_sudo: false,
        };

        let ctx = Ctx::new(
            tmp.path(),
            Arc::clone(&runner) as _,
            Arc::new(LocalFs::new(tmp.path())),
        );
        let installer = BrewInstaller::with_runner(Arc::clone(&runner) as _);
        installer.install(&pkg, &ctx).unwrap();

        // When --adopt also fails (different version), return actionable --force hint.
        runner.on_exact(
            "brew",
            &["install", "--cask", "--adopt", "warp"],
            CommandOutput::err(1, "Error: artifact differs"),
        );
        let err = installer.install(&pkg, &ctx).unwrap_err().to_string();
        assert!(err.contains("lapctl apply --only pkg:brew:warp --force"));

        // With ctx.force = true, passes --force directly.
        runner.on_exact(
            "brew",
            &["install", "--cask", "--force", "warp"],
            CommandOutput::ok(""),
        );
        let mut force_ctx = ctx;
        force_ctx.force = true;
        installer.install(&pkg, &force_ctx).unwrap();
    }

    #[test]
    fn resolve_batch_fetches_multiple_formulae_and_casks_in_two_calls() {
        let runner =
            Arc::new(FakeCommandRunner::new().with_binary("brew", "/opt/homebrew/bin/brew"));
        runner.on_exact(
            "brew",
            &["info", "--json=v2", "--formula", "jq", "fd"],
            CommandOutput::ok(
                r#"{"formulae":[
                    {"name":"jq","versions":{"stable":"1.8.1"},"installed":[]},
                    {"name":"fd","versions":{"stable":"10.2.0"},"installed":[]}
                ],"casks":[]}"#,
            ),
        );
        runner.on_exact(
            "brew",
            &["info", "--json=v2", "--cask", "ghostty", "warp"],
            CommandOutput::ok(
                r#"{"formulae":[],"casks":[
                    {"token":"ghostty","version":"1.2.3","installed":null},
                    {"token":"warp","version":"0.2026.11","installed":null}
                ]}"#,
            ),
        );

        let brew_spec = |name: &str, cask: bool| PackageSpec {
            name: name.into(),
            installer: InstallerKind::Brew,
            version: None,
            cask,
            tap: None,
            features: Vec::new(),
            git: None,
            branch: None,
            module: None,
            python: None,
            url: None,
            github: None,
            asset: None,
            bin: None,
            sha256: None,
            os: Vec::new(),
        };
        let specs = [
            brew_spec("jq", false),
            brew_spec("fd", false),
            brew_spec("ghostty", true),
            brew_spec("warp", true),
        ];
        let spec_refs: Vec<&PackageSpec> = specs.iter().collect();
        let installer = BrewInstaller::with_runner(Arc::clone(&runner) as _);
        let platform = Platform::new(Platform::AARCH64_APPLE_DARWIN);
        let locked = installer.resolve_batch(&spec_refs, &platform).unwrap();

        assert_eq!(locked.len(), 4);
        assert_eq!(locked[0].version, "1.8.1");
        assert_eq!(locked[1].version, "10.2.0");
        assert_eq!(locked[2].version, "1.2.3");
        assert_eq!(locked[3].version, "0.2026.11");
        // Exactly 2 brew invocations (1 for all formulae, 1 for all casks).
        assert_eq!(runner.recorded().len(), 2);
    }
}
