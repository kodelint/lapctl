//! Debian/Ubuntu `apt` package backend (`dpkg-query`, `apt-cache policy`, `sudo apt-get`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use lapctl_core::{
    CommandRunner, CommandSpec, CoreError, CoreResult, Ctx, Installer, InstallerKind,
    LockedPackage, ObservedPackage, PackageSpec, Platform, ResourceId, SystemCommandRunner,
};

/// Installer backend for Debian/Ubuntu `apt` packages.
pub struct AptInstaller {
    runner: Arc<dyn CommandRunner>,
    write_lock: Mutex<()>,
}

impl std::fmt::Debug for AptInstaller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AptInstaller").finish_non_exhaustive()
    }
}

impl Default for AptInstaller {
    fn default() -> Self {
        Self::new()
    }
}

impl AptInstaller {
    /// Construct an [`AptInstaller`] backed by [`SystemCommandRunner`].
    pub fn new() -> Self {
        Self::with_runner(Arc::new(SystemCommandRunner))
    }

    /// Construct an [`AptInstaller`] with a custom [`CommandRunner`] (for offline tests).
    pub fn with_runner(runner: Arc<dyn CommandRunner>) -> Self {
        Self {
            runner,
            write_lock: Mutex::new(()),
        }
    }

    fn policy_versions(&self, names: &[&str]) -> CoreResult<BTreeMap<String, PolicyInfo>> {
        if names.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut cmd = CommandSpec::new("apt-cache").arg("policy");
        for name in names {
            cmd = cmd.arg(*name);
        }
        let out = self.runner.run(&cmd)?;
        if !out.success() {
            return Err(CoreError::CommandFailed {
                program: cmd.program,
                code: out.status_code,
                stderr: out.stderr_str(),
            });
        }
        Ok(parse_apt_cache_policy(&out.stdout_str()))
    }
}

/// Parsed `apt-cache policy` status for one package.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PolicyInfo {
    /// Currently installed version if present (`None` for `(none)`).
    pub installed: Option<String>,
    /// Candidate version available from configured repositories (`None` for `(none)`).
    pub candidate: Option<String>,
}

/// Parse `apt-cache policy <pkg...>` output into a map of package name to [`PolicyInfo`].
pub fn parse_apt_cache_policy(stdout: &str) -> BTreeMap<String, PolicyInfo> {
    let mut result: BTreeMap<String, PolicyInfo> = BTreeMap::new();
    let mut current: Option<String> = None;

    for line in stdout.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if !line.starts_with([' ', '\t'])
            && let Some(name) = line.trim_end().strip_suffix(':')
        {
            let clean = name.trim().to_string();
            result.entry(clean.clone()).or_default();
            current = Some(clean);
            continue;
        }
        let Some(pkg) = current.as_deref() else {
            continue;
        };
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Installed:") {
            let val = rest.trim();
            if !val.is_empty() && val != "(none)" {
                result.entry(pkg.to_string()).or_default().installed = Some(val.to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix("Candidate:") {
            let val = rest.trim();
            if !val.is_empty() && val != "(none)" {
                result.entry(pkg.to_string()).or_default().candidate = Some(val.to_string());
            }
        }
    }

    result
}

/// Parse `dpkg-query -W -f=${Status}\t${Package}\t${Version}\n` output into installed packages.
pub fn parse_dpkg_query(stdout: &str) -> Vec<ObservedPackage> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let mut parts = line.splitn(3, '\t');
        let Some(status) = parts.next() else { continue };
        let Some(name) = parts.next() else { continue };
        let Some(version) = parts.next() else {
            continue;
        };
        if status.trim() != "install ok installed" {
            continue;
        }
        let clean_name = name.trim();
        let clean_ver = version.trim();
        if clean_name.is_empty() {
            continue;
        }
        out.push(ObservedPackage {
            id: ResourceId::pkg(InstallerKind::Apt, clean_name),
            name: clean_name.to_string(),
            installer: InstallerKind::Apt,
            version: (!clean_ver.is_empty()).then(|| clean_ver.to_string()),
            sha256: None,
            path: None,
            cask: false,
            module: None,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// Observe only manually installed `apt` packages (`apt-mark showmanual`), used by
/// `lapctl status --unmanaged` to avoid listing transitive OS dependencies.
pub fn observe_manual(ctx: &Ctx) -> CoreResult<Vec<ObservedPackage>> {
    if ctx.runner.which("dpkg-query").is_none() || ctx.runner.which("apt-mark").is_none() {
        return Ok(Vec::new());
    }
    let mark_cmd = CommandSpec::new("apt-mark").arg("showmanual");
    let mark_out = ctx.runner.run(&mark_cmd)?;
    if !mark_out.success() {
        return Err(CoreError::CommandFailed {
            program: mark_cmd.program,
            code: mark_out.status_code,
            stderr: mark_out.stderr_str(),
        });
    }
    let manual: BTreeSet<String> = mark_out
        .stdout_str()
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();

    let all = observe_installed(ctx)?;
    Ok(all
        .into_iter()
        .filter(|p| manual.contains(&p.name))
        .collect())
}

fn observe_installed(ctx: &Ctx) -> CoreResult<Vec<ObservedPackage>> {
    if ctx.runner.which("dpkg-query").is_none() {
        return Ok(Vec::new());
    }
    let cmd = CommandSpec::new("dpkg-query").args(["-W", "-f=${Status}\t${Package}\t${Version}\n"]);
    let out = ctx.runner.run(&cmd)?;
    if !out.success() {
        return Err(CoreError::CommandFailed {
            program: cmd.program,
            code: out.status_code,
            stderr: out.stderr_str(),
        });
    }
    Ok(parse_dpkg_query(&out.stdout_str()))
}

impl Installer for AptInstaller {
    fn kind(&self) -> InstallerKind {
        InstallerKind::Apt
    }

    fn preflight(&self, ctx: &Ctx) -> CoreResult<()> {
        if ctx.runner.which("apt-get").is_none() {
            return Err(CoreError::PreflightFailed {
                component: "apt".into(),
                reason: "`apt-get` not found on PATH; the `apt` installer requires a Debian/Ubuntu-based Linux system".into(),
            });
        }
        if ctx.runner.which("dpkg-query").is_none() {
            return Err(CoreError::PreflightFailed {
                component: "apt".into(),
                reason: "`dpkg-query` not found on PATH; install `dpkg` on a Debian/Ubuntu-based Linux system".into(),
            });
        }
        Ok(())
    }

    fn resolve(&self, spec: &PackageSpec, platform: &Platform) -> CoreResult<LockedPackage> {
        let mut batch = self.resolve_batch(&[spec], platform)?;
        batch.pop().ok_or_else(|| {
            CoreError::Other(format!("failed to resolve apt package `{}`", spec.name))
        })
    }

    fn resolve_batch(
        &self,
        specs: &[&PackageSpec],
        platform: &Platform,
    ) -> CoreResult<Vec<LockedPackage>> {
        if specs.is_empty() {
            return Ok(Vec::new());
        }

        let need_lookup: Vec<&str> = specs
            .iter()
            .filter(|s| matches!(s.version.as_deref(), None | Some("latest")))
            .map(|s| s.name.as_str())
            .collect();

        let policy = if need_lookup.is_empty() {
            BTreeMap::new()
        } else {
            self.policy_versions(&need_lookup)?
        };

        let mut resolved = Vec::with_capacity(specs.len());
        for spec in specs {
            let version = match spec.version.as_deref() {
                Some(v) if v != "latest" => v.to_string(),
                _ => policy
                    .get(&spec.name)
                    .and_then(|p| p.candidate.as_ref().or(p.installed.as_ref()))
                    .cloned()
                    .ok_or_else(|| {
                        CoreError::Other(format!(
                            "apt package `{}` has no installation candidate (run `sudo apt-get update`)",
                            spec.name
                        ))
                    })?,
            };

            resolved.push(LockedPackage {
                id: spec.resource_id(),
                name: spec.name.clone(),
                installer: InstallerKind::Apt,
                version,
                platform: platform.triple().to_string(),
                url: None,
                sha256: None,
                cask: false,
                tap: None,
                features: Vec::new(),
                git: None,
                branch: None,
                module: None,
                python: None,
                bin: None,
                needs_sudo: true,
            });
        }
        Ok(resolved)
    }

    fn latest_version(
        &self,
        spec: &PackageSpec,
        platform: &Platform,
    ) -> CoreResult<Option<String>> {
        let mut map = self.latest_versions_batch(&[spec], platform)?;
        Ok(map.remove(&spec.resource_id()))
    }

    fn latest_versions_batch(
        &self,
        specs: &[&PackageSpec],
        _platform: &Platform,
    ) -> CoreResult<BTreeMap<ResourceId, String>> {
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        let policy = self.policy_versions(&names)?;
        let mut out = BTreeMap::new();
        for spec in specs {
            if let Some(candidate) = policy.get(&spec.name).and_then(|p| p.candidate.as_ref()) {
                out.insert(spec.resource_id(), candidate.clone());
            }
        }
        Ok(out)
    }

    fn observe(&self, ctx: &Ctx) -> CoreResult<Vec<ObservedPackage>> {
        observe_installed(ctx)
    }

    fn install(&self, pkg: &LockedPackage, ctx: &Ctx) -> CoreResult<()> {
        let _guard = self.write_lock.lock().ok();
        let cmd = CommandSpec::new("sudo")
            .args(["apt-get", "install", "-y", &pkg.name])
            .env("DEBIAN_FRONTEND", "noninteractive");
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

    fn upgrade(&self, pkg: &LockedPackage, ctx: &Ctx) -> CoreResult<()> {
        let _guard = self.write_lock.lock().ok();
        let cmd = CommandSpec::new("sudo")
            .args(["apt-get", "install", "-y", "--only-upgrade", &pkg.name])
            .env("DEBIAN_FRONTEND", "noninteractive");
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

    fn uninstall(&self, pkg: &ObservedPackage, ctx: &Ctx) -> CoreResult<()> {
        let _guard = self.write_lock.lock().ok();
        let cmd = CommandSpec::new("sudo")
            .args(["apt-get", "remove", "-y", &pkg.name])
            .env("DEBIAN_FRONTEND", "noninteractive");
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

    const SAMPLE_DPKG: &str = "\
install ok installed\tripgrep\t14.1.0-1
deinstall ok config-files\toldpkg\t1.0.0-1
install ok installed\tjq\t1.7.1-3build1
";

    const SAMPLE_POLICY: &str = "\
ripgrep:
  Installed: 14.1.0-1
  Candidate: 14.1.1-1
  Version table:
     14.1.1-1 500
        500 http://archive.ubuntu.com/ubuntu noble/universe amd64 Packages
jq:
  Installed: (none)
  Candidate: 1.7.1-3build1
";

    fn spec(name: &str) -> PackageSpec {
        PackageSpec {
            name: name.into(),
            installer: InstallerKind::Apt,
            version: None,
            cask: false,
            tap: None,
            features: vec![],
            git: None,
            branch: None,
            module: None,
            python: None,
            url: None,
            github: None,
            asset: None,
            bin: None,
            sha256: None,
            os: vec![],
        }
    }

    #[test]
    fn parses_dpkg_query_and_filters_uninstalled() {
        let pkgs = parse_dpkg_query(SAMPLE_DPKG);
        assert_eq!(pkgs.len(), 2);
        assert_eq!(pkgs[0].name, "jq");
        assert_eq!(pkgs[0].version.as_deref(), Some("1.7.1-3build1"));
        assert_eq!(pkgs[1].name, "ripgrep");
        assert_eq!(pkgs[1].version.as_deref(), Some("14.1.0-1"));
    }

    #[test]
    fn resolves_batch_and_latest_versions_from_apt_cache_policy() {
        let runner = Arc::new(FakeCommandRunner::new());
        runner.on_exact(
            "apt-cache",
            &["policy", "ripgrep", "jq"],
            CommandOutput::ok(SAMPLE_POLICY),
        );

        let inst = AptInstaller::with_runner(runner);
        let platform = Platform::new(Platform::X86_64_UNKNOWN_LINUX_GNU);
        let s1 = spec("ripgrep");
        let s2 = spec("jq");

        let locked = inst.resolve_batch(&[&s1, &s2], &platform).unwrap();
        assert_eq!(locked.len(), 2);
        assert_eq!(locked[0].version, "14.1.1-1");
        assert!(locked[0].needs_sudo);
        assert_eq!(locked[1].version, "1.7.1-3build1");

        let latest = inst.latest_versions_batch(&[&s1, &s2], &platform).unwrap();
        assert_eq!(
            latest
                .get(&ResourceId::pkg(InstallerKind::Apt, "ripgrep"))
                .map(String::as_str),
            Some("14.1.1-1")
        );
        assert_eq!(
            latest
                .get(&ResourceId::pkg(InstallerKind::Apt, "jq"))
                .map(String::as_str),
            Some("1.7.1-3build1")
        );
    }

    #[test]
    fn observe_manual_install_upgrade_and_uninstall() {
        let tmp = tempfile::tempdir().unwrap();
        let fs = Arc::new(LocalFs::new(tmp.path()));
        let runner = Arc::new(
            FakeCommandRunner::new()
                .with_binary("apt-get", "/usr/bin/apt-get")
                .with_binary("dpkg-query", "/usr/bin/dpkg-query")
                .with_binary("apt-mark", "/usr/bin/apt-mark"),
        );
        runner.on_exact(
            "dpkg-query",
            &["-W", "-f=${Status}\t${Package}\t${Version}\n"],
            CommandOutput::ok(SAMPLE_DPKG),
        );
        runner.on_exact("apt-mark", &["showmanual"], CommandOutput::ok("ripgrep\n"));
        runner.on_exact(
            "sudo",
            &["apt-get", "install", "-y", "jq"],
            CommandOutput::ok(""),
        );
        runner.on_exact(
            "sudo",
            &["apt-get", "install", "-y", "--only-upgrade", "ripgrep"],
            CommandOutput::ok(""),
        );
        runner.on_exact(
            "sudo",
            &["apt-get", "remove", "-y", "jq"],
            CommandOutput::ok(""),
        );

        let mut ctx = Ctx::new(tmp.path(), Arc::clone(&runner) as _, fs);
        ctx.platform = Platform::new(Platform::X86_64_UNKNOWN_LINUX_GNU);

        let inst = AptInstaller::with_runner(Arc::clone(&runner) as _);
        inst.preflight(&ctx).unwrap();

        let manual = observe_manual(&ctx).unwrap();
        assert_eq!(manual.len(), 1);
        assert_eq!(manual[0].name, "ripgrep");

        let locked_jq = LockedPackage {
            id: ResourceId::pkg(InstallerKind::Apt, "jq"),
            name: "jq".into(),
            installer: InstallerKind::Apt,
            version: "1.7.1-3build1".into(),
            platform: Platform::X86_64_UNKNOWN_LINUX_GNU.into(),
            url: None,
            sha256: None,
            cask: false,
            tap: None,
            features: vec![],
            git: None,
            branch: None,
            module: None,
            python: None,
            bin: None,
            needs_sudo: true,
        };
        inst.install(&locked_jq, &ctx).unwrap();

        let locked_rg = LockedPackage {
            id: ResourceId::pkg(InstallerKind::Apt, "ripgrep"),
            name: "ripgrep".into(),
            ..locked_jq.clone()
        };
        inst.upgrade(&locked_rg, &ctx).unwrap();

        let obs_jq = ObservedPackage {
            id: ResourceId::pkg(InstallerKind::Apt, "jq"),
            name: "jq".into(),
            installer: InstallerKind::Apt,
            version: Some("1.7.1-3build1".into()),
            sha256: None,
            path: None,
            cask: false,
            module: None,
        };
        inst.uninstall(&obs_jq, &ctx).unwrap();
    }
}
