//! Cargo crate installer (`cargo install --locked`) observing `~/.cargo/.crates2.json`.

use std::collections::BTreeMap;

use lapctl_core::{
    CommandSpec, CoreError, CoreResult, Ctx, Installer, InstallerKind, LockedPackage,
    ObservedPackage, PackageSpec, Platform, ResourceId,
};
use serde::Deserialize;

/// Package installer backed by `cargo install` and `~/.cargo/.crates2.json`.
#[derive(Debug, Default)]
pub struct CargoInstaller;

impl CargoInstaller {
    /// Create a new [`CargoInstaller`].
    pub fn new() -> Self {
        Self
    }
}

#[derive(Debug, Deserialize)]
struct Crates2File {
    #[serde(default)]
    installs: BTreeMap<String, serde_json::Value>,
}

/// Parse `~/.cargo/.crates2.json` into a list of [`ObservedPackage`]s.
pub fn parse_crates2_json(raw: &str) -> CoreResult<Vec<ObservedPackage>> {
    let parsed: Crates2File = serde_json::from_str(raw)
        .map_err(|e| CoreError::Other(format!("failed to parse .crates2.json: {e}")))?;

    let mut out = Vec::new();
    for key in parsed.installs.keys() {
        // Entry key format: `<name> <version> (<source>)`
        let mut parts = key.split_whitespace();
        let Some(name) = parts.next() else {
            continue;
        };
        let Some(version) = parts.next() else {
            continue;
        };
        out.push(ObservedPackage {
            id: ResourceId::pkg(InstallerKind::Cargo, name),
            name: name.to_string(),
            installer: InstallerKind::Cargo,
            version: Some(version.to_string()),
            sha256: None,
            path: None,
            cask: false,
            module: None,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// Build the `cargo install` command for a [`LockedPackage`].
pub fn build_install_command(pkg: &LockedPackage) -> CommandSpec {
    let mut cmd = CommandSpec::new("cargo").arg("install").arg(&pkg.name);
    if let Some(git) = &pkg.git {
        cmd = cmd.arg("--git").arg(git);
        if let Some(branch) = &pkg.branch {
            cmd = cmd.arg("--branch").arg(branch);
        }
    } else {
        cmd = cmd.arg("--version").arg(&pkg.version);
    }
    cmd = cmd.arg("--locked");
    if !pkg.features.is_empty() {
        cmd = cmd.arg("--features").arg(pkg.features.join(","));
    }
    cmd
}

impl Installer for CargoInstaller {
    fn kind(&self) -> InstallerKind {
        InstallerKind::Cargo
    }

    fn preflight(&self, ctx: &Ctx) -> CoreResult<()> {
        if ctx.runner.which("cargo").is_none() {
            return Err(CoreError::PreflightFailed {
                component: "cargo".into(),
                reason: "cargo not found on PATH; install rustup first".into(),
            });
        }
        Ok(())
    }

    fn resolve(&self, spec: &PackageSpec, platform: &Platform) -> CoreResult<LockedPackage> {
        let version = match spec.version.as_deref() {
            Some("latest") | None => {
                if spec.git.is_some() {
                    "git".to_string()
                } else {
                    return Err(CoreError::InvalidConfig(format!(
                        "cargo package `{}` must pin an explicit version (or provide `git`)",
                        spec.name
                    )));
                }
            }
            Some(v) => v.to_string(),
        };

        Ok(LockedPackage {
            id: spec.resource_id(),
            name: spec.name.clone(),
            installer: InstallerKind::Cargo,
            version,
            platform: platform.triple().to_string(),
            url: None,
            sha256: None,
            cask: false,
            tap: None,
            features: spec.features.clone(),
            git: spec.git.clone(),
            branch: spec.branch.clone(),
            module: None,
            python: None,
            bin: spec.bin.clone(),
            needs_sudo: false,
        })
    }

    fn observe(&self, ctx: &Ctx) -> CoreResult<Vec<ObservedPackage>> {
        let crates_path = ctx.fs.expand_tilde("~/.cargo/.crates2.json");
        if !ctx.fs.exists(&crates_path) {
            return Ok(Vec::new());
        }
        let raw = ctx.fs.read_to_string(&crates_path)?;
        parse_crates2_json(&raw)
    }

    fn install(&self, pkg: &LockedPackage, ctx: &Ctx) -> CoreResult<()> {
        let spec = build_install_command(pkg);
        let out = ctx.runner.run(&spec)?;
        if !out.success() {
            return Err(CoreError::CommandFailed {
                program: spec.program,
                code: out.status_code,
                stderr: out.stderr_str(),
            });
        }
        Ok(())
    }

    fn uninstall(&self, pkg: &ObservedPackage, ctx: &Ctx) -> CoreResult<()> {
        let spec = CommandSpec::new("cargo").arg("uninstall").arg(&pkg.name);
        let out = ctx.runner.run(&spec)?;
        if !out.success() {
            return Err(CoreError::CommandFailed {
                program: spec.program,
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

    use lapctl_core::{CommandOutput, FakeCommandRunner, Fs, LocalFs};

    use super::*;

    #[test]
    fn parses_crates2_fixture() {
        let raw = include_str!("../../../tests/fixtures/crates2.json");
        let observed = parse_crates2_json(raw).unwrap();
        assert_eq!(observed.len(), 3);
        let rg = observed.iter().find(|p| p.name == "ripgrep").unwrap();
        assert_eq!(rg.version.as_deref(), Some("14.1.1"));
        assert_eq!(rg.id.as_str(), "pkg:cargo:ripgrep");
    }

    #[test]
    fn builds_locked_install_command_with_features_and_runs_via_fake_runner() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FakeCommandRunner::new().with_binary("cargo", "/usr/bin/cargo"));
        runner.on_prefix("cargo", &["install"], CommandOutput::ok(""));
        let fs = Arc::new(LocalFs::new(tmp.path()));
        fs.write(
            &tmp.path().join(".cargo/.crates2.json"),
            include_bytes!("../../../tests/fixtures/crates2.json"),
        )
        .unwrap();

        let ctx = Ctx::new(tmp.path(), Arc::clone(&runner) as _, fs);
        let installer = CargoInstaller::new();
        installer.preflight(&ctx).unwrap();
        assert_eq!(installer.observe(&ctx).unwrap().len(), 3);

        let pkg = LockedPackage {
            id: ResourceId::pkg(InstallerKind::Cargo, "ripgrep"),
            name: "ripgrep".into(),
            installer: InstallerKind::Cargo,
            version: "14.1.1".into(),
            platform: Platform::AARCH64_APPLE_DARWIN.into(),
            url: None,
            sha256: None,
            cask: false,
            tap: None,
            features: vec!["pcre2".into()],
            git: None,
            branch: None,
            module: None,
            python: None,
            bin: None,
            needs_sudo: false,
        };
        installer.install(&pkg, &ctx).unwrap();

        let recorded = runner.recorded();
        assert_eq!(recorded.len(), 1);
        assert_eq!(
            recorded[0].args,
            vec![
                "install",
                "ripgrep",
                "--version",
                "14.1.1",
                "--locked",
                "--features",
                "pcre2"
            ]
        );
    }

    #[test]
    fn builds_git_branch_install_command() {
        let pkg = LockedPackage {
            id: ResourceId::pkg(InstallerKind::Cargo, "starship"),
            name: "starship".into(),
            installer: InstallerKind::Cargo,
            version: "1.27.0".into(),
            platform: Platform::AARCH64_APPLE_DARWIN.into(),
            url: None,
            sha256: None,
            cask: false,
            tap: None,
            features: vec![],
            git: Some("https://github.com/kodelint/starship".into()),
            branch: Some("enable_git_user".into()),
            module: None,
            python: None,
            bin: None,
            needs_sudo: false,
        };
        let cmd = build_install_command(&pkg);
        assert_eq!(
            cmd.args,
            vec![
                "install",
                "starship",
                "--git",
                "https://github.com/kodelint/starship",
                "--branch",
                "enable_git_user",
                "--locked",
            ]
        );
    }
}
