//! Python CLI tool installer backed by `uv tool install` and `uv tool list`.

use lapctl_core::{
    CommandSpec, CoreError, CoreResult, Ctx, Installer, InstallerKind, LockedPackage,
    ObservedPackage, PackageSpec, Platform, ResourceId,
};

/// Package installer backed by `uv`.
#[derive(Debug, Default)]
pub struct UvInstaller;

impl UvInstaller {
    /// Create a new [`UvInstaller`].
    pub fn new() -> Self {
        Self
    }
}

/// Parse `uv tool list` stdout into [`ObservedPackage`] entries.
pub fn parse_uv_tool_list(raw: &str) -> Vec<ObservedPackage> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.starts_with("No tools") {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(name) = parts.next() else { continue };
        let Some(raw_ver) = parts.next() else {
            continue;
        };
        let version = raw_ver.strip_prefix('v').unwrap_or(raw_ver).to_string();
        out.push(ObservedPackage {
            id: ResourceId::pkg(InstallerKind::Uv, name),
            name: name.to_string(),
            installer: InstallerKind::Uv,
            version: Some(version),
            sha256: None,
            path: None,
            cask: false,
            module: None,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// Build the `uv tool install` command for a locked package.
pub fn build_install_command(pkg: &LockedPackage) -> CommandSpec {
    let target = format!("{}=={}", pkg.name, pkg.version);
    let mut cmd = CommandSpec::new("uv").args(["tool", "install", &target]);
    if let Some(py) = &pkg.python {
        cmd = cmd.args(["--python", py]);
    }
    cmd
}

impl Installer for UvInstaller {
    fn kind(&self) -> InstallerKind {
        InstallerKind::Uv
    }

    fn preflight(&self, ctx: &Ctx) -> CoreResult<()> {
        if ctx.runner.which("uv").is_none() {
            return Err(CoreError::PreflightFailed {
                component: "uv".into(),
                reason: "uv not found on PATH; install uv first".into(),
            });
        }
        Ok(())
    }

    fn resolve(&self, spec: &PackageSpec, platform: &Platform) -> CoreResult<LockedPackage> {
        let version = match spec.version.as_deref() {
            Some("latest") | None => {
                return Err(CoreError::InvalidConfig(format!(
                    "uv package `{}` must pin an explicit version",
                    spec.name
                )));
            }
            Some(v) => v.to_string(),
        };

        Ok(LockedPackage {
            id: spec.resource_id(),
            name: spec.name.clone(),
            installer: InstallerKind::Uv,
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
            python: spec.python.clone(),
            bin: spec.bin.clone(),
            needs_sudo: false,
        })
    }

    fn observe(&self, ctx: &Ctx) -> CoreResult<Vec<ObservedPackage>> {
        if ctx.runner.which("uv").is_none() {
            return Ok(Vec::new());
        }
        let cmd = CommandSpec::new("uv").args(["tool", "list"]);
        let out = ctx.runner.run(&cmd)?;
        if !out.success() {
            return Err(CoreError::CommandFailed {
                program: cmd.program,
                code: out.status_code,
                stderr: out.stderr_str(),
            });
        }
        Ok(parse_uv_tool_list(&out.stdout_str()))
    }

    fn install(&self, pkg: &LockedPackage, ctx: &Ctx) -> CoreResult<()> {
        let cmd = build_install_command(pkg);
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
        let cmd = CommandSpec::new("uv").args(["tool", "uninstall", &pkg.name]);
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
    use std::sync::Arc;

    use lapctl_core::{CommandOutput, FakeCommandRunner, LocalFs};

    use super::*;

    #[test]
    fn parses_uv_tool_list_and_builds_install_command() {
        let fixture = include_str!("../../../tests/fixtures/uv_tool_list.txt");
        let observed = parse_uv_tool_list(fixture);
        assert_eq!(observed.len(), 2);
        let ruff = observed.iter().find(|p| p.name == "ruff").unwrap();
        assert_eq!(ruff.version.as_deref(), Some("0.8.4"));

        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FakeCommandRunner::new().with_binary("uv", "/opt/homebrew/bin/uv"));
        runner.on_exact("uv", &["tool", "list"], CommandOutput::ok(fixture));
        runner.on_prefix("uv", &["tool", "install"], CommandOutput::ok(""));

        let ctx = Ctx::new(
            tmp.path(),
            Arc::clone(&runner) as _,
            Arc::new(LocalFs::new(tmp.path())),
        );
        let installer = UvInstaller::new();
        assert_eq!(installer.observe(&ctx).unwrap().len(), 2);

        let pkg = LockedPackage {
            id: ResourceId::pkg(InstallerKind::Uv, "ruff"),
            name: "ruff".into(),
            installer: InstallerKind::Uv,
            version: "0.8.4".into(),
            platform: Platform::AARCH64_APPLE_DARWIN.into(),
            url: None,
            sha256: None,
            cask: false,
            tap: None,
            features: vec![],
            git: None,
            branch: None,
            module: None,
            python: Some("3.13.1".into()),
            bin: None,
            needs_sudo: false,
        };
        installer.install(&pkg, &ctx).unwrap();

        let recorded = runner.recorded();
        assert_eq!(
            recorded[1].args,
            vec!["tool", "install", "ruff==0.8.4", "--python", "3.13.1"]
        );
    }
}
