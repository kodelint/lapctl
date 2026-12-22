//! Cargo crate installer (`cargo install --locked`) observing `~/.cargo/.crates2.json`.

use std::collections::BTreeMap;
use std::sync::Arc;

use lapctl_core::{
    CommandRunner, CommandSpec, CoreError, CoreResult, Ctx, Installer, InstallerKind,
    LockedPackage, ObservedPackage, PackageSpec, Platform, ResourceId, SystemCommandRunner,
};
use serde::Deserialize;

use crate::url::{HttpFetcher, UreqFetcher};

/// Package installer backed by `cargo install` and `~/.cargo/.crates2.json`.
pub struct CargoInstaller {
    runner: Arc<dyn CommandRunner>,
    fetcher: Arc<dyn HttpFetcher>,
}

impl std::fmt::Debug for CargoInstaller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CargoInstaller").finish_non_exhaustive()
    }
}

impl Default for CargoInstaller {
    fn default() -> Self {
        Self::new()
    }
}

impl CargoInstaller {
    /// Create a new [`CargoInstaller`] backed by host `git` and `ureq`.
    pub fn new() -> Self {
        Self {
            runner: Arc::new(SystemCommandRunner),
            fetcher: Arc::new(UreqFetcher::new(None)),
        }
    }

    /// Create a [`CargoInstaller`] with explicit command runner and HTTP fetcher.
    pub fn with_deps(runner: Arc<dyn CommandRunner>, fetcher: Arc<dyn HttpFetcher>) -> Self {
        Self { runner, fetcher }
    }
}

#[derive(Debug, Deserialize)]
struct SparseIndexEntry {
    vers: String,
    #[serde(default)]
    yanked: bool,
}

/// Build the official Cargo sparse index URL for `name` (`https://index.crates.io/...`).
pub fn crates_sparse_index_url(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let prefix = match lower.len() {
        1 => "1".to_string(),
        2 => "2".to_string(),
        3 => format!("3/{}", &lower[..1]),
        _ => format!("{}/{}", &lower[..2], &lower[2..4]),
    };
    format!("https://index.crates.io/{prefix}/{lower}")
}

fn parse_stable_semver_tuple(ver: &str) -> Option<(u64, u64, u64)> {
    // Reject pre-release or build-metadata versions when selecting latest stable.
    if ver.contains('-') || ver.contains('+') {
        return None;
    }
    let mut parts = ver.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Parse NDJSON lines from `index.crates.io` and return the highest non-yanked stable version.
pub fn parse_sparse_index_latest(raw: &str) -> Option<String> {
    let mut best_stable: Option<((u64, u64, u64), String)> = None;
    let mut last_non_yanked: Option<String> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<SparseIndexEntry>(trimmed) else {
            continue;
        };
        if entry.yanked {
            continue;
        }
        if let Some(tuple) = parse_stable_semver_tuple(&entry.vers)
            && best_stable.as_ref().is_none_or(|(best, _)| tuple > *best)
        {
            best_stable = Some((tuple, entry.vers.clone()));
        }
        last_non_yanked = Some(entry.vers);
    }

    best_stable.map(|(_, v)| v).or(last_non_yanked)
}

#[derive(Debug, Deserialize)]
struct CratesIoResponse {
    #[serde(rename = "crate")]
    krate: CratesIoCrate,
}

#[derive(Debug, Deserialize)]
struct CratesIoCrate {
    #[serde(default)]
    max_stable_version: Option<String>,
    #[serde(default)]
    max_version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Crates2File {
    #[serde(default)]
    installs: BTreeMap<String, serde_json::Value>,
}

/// Extract a git commit SHA from a `.crates2.json` source tag like `(git+https://...#397e025c...)`.
fn extract_crates2_git_sha(source: &str) -> Option<String> {
    let trimmed = source.trim_matches(|c| c == '(' || c == ')');
    if !trimmed.starts_with("git+") {
        return None;
    }
    let (_, sha) = trimmed.rsplit_once('#')?;
    let clean = sha.trim();
    if clean.is_empty() {
        None
    } else {
        Some(clean.to_string())
    }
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
        let git_sha = parts.next().and_then(extract_crates2_git_sha);
        out.push(ObservedPackage {
            id: ResourceId::pkg(InstallerKind::Cargo, name),
            name: name.to_string(),
            installer: InstallerKind::Cargo,
            version: Some(version.to_string()),
            sha256: git_sha,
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
                    self.latest_version(spec, platform)?.ok_or_else(|| {
                        CoreError::Network(format!(
                            "could not resolve latest crates.io version for `{}`",
                            spec.name
                        ))
                    })?
                }
            }
            Some(v) => v.to_string(),
        };

        let sha256 = if spec.git.is_some() {
            self.latest_version(spec, platform).ok().flatten()
        } else {
            None
        };

        Ok(LockedPackage {
            id: spec.resource_id(),
            name: spec.name.clone(),
            installer: InstallerKind::Cargo,
            version,
            platform: platform.triple().to_string(),
            url: None,
            sha256,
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

    fn latest_version(
        &self,
        spec: &PackageSpec,
        _platform: &Platform,
    ) -> CoreResult<Option<String>> {
        if let Some(git_url) = &spec.git {
            if self.runner.which("git").is_none() {
                return Ok(None);
            }
            let git_ref = spec
                .branch
                .as_deref()
                .map_or_else(|| "HEAD".to_string(), |b| format!("refs/heads/{b}"));
            let cmd = CommandSpec::new("git").args(["ls-remote", git_url, &git_ref]);
            let out = self.runner.run(&cmd)?;
            if !out.success() {
                return Ok(None);
            }
            let sha = out
                .stdout_str()
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().next())
                .map(str::trim)
                .filter(|s| s.len() >= 8)
                .map(|s| s[..8].to_string());
            return Ok(sha);
        }

        // Prefer the official Cargo sparse index so suggested versions always match what
        // `cargo install` can resolve (including corporate proxy cooldown filters).
        let index_url = crates_sparse_index_url(&spec.name);
        if let Ok(bytes) = self.fetcher.get_bytes(&index_url)
            && let Ok(raw) = std::str::from_utf8(&bytes)
            && let Some(ver) = parse_sparse_index_latest(raw)
        {
            return Ok(Some(ver));
        }

        let url = format!("https://crates.io/api/v1/crates/{}", spec.name);
        let bytes = self.fetcher.get_bytes(&url)?;
        let parsed: CratesIoResponse = serde_json::from_slice(&bytes).map_err(|e| {
            CoreError::Network(format!("invalid crates.io JSON for {}: {e}", spec.name))
        })?;
        let ver = parsed
            .krate
            .max_stable_version
            .filter(|v| !v.is_empty())
            .or(parsed.krate.max_version);
        Ok(ver)
    }

    fn latest_versions_batch(
        &self,
        specs: &[&PackageSpec],
        platform: &Platform,
    ) -> CoreResult<BTreeMap<ResourceId, String>> {
        let results: Vec<(ResourceId, Option<String>)> = std::thread::scope(|scope| {
            let handles: Vec<_> = specs
                .iter()
                .map(|spec| {
                    scope.spawn(move || {
                        let ver = self.latest_version(spec, platform).ok().flatten();
                        (spec.resource_id(), ver)
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        Ok(results
            .into_iter()
            .filter_map(|(id, ver)| ver.map(|v| (id, v)))
            .collect())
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

    fn upgrade(&self, pkg: &LockedPackage, ctx: &Ctx) -> CoreResult<()> {
        let mut spec = build_install_command(pkg);
        if pkg.git.is_some() {
            spec = spec.arg("--force");
        }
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

    #[test]
    fn latest_version_supports_sparse_index_and_git_ls_remote() {
        assert_eq!(
            crates_sparse_index_url("bat"),
            "https://index.crates.io/3/b/bat"
        );
        assert_eq!(
            crates_sparse_index_url("dprint"),
            "https://index.crates.io/dp/ri/dprint"
        );
        let fetcher = Arc::new(crate::FakeHttpFetcher::new());
        fetcher.register(
            "https://index.crates.io/3/b/bat",
            concat!(
                r#"{"name":"bat","vers":"0.9.0","yanked":false}"#,
                "\n",
                r#"{"name":"bat","vers":"0.27.0","yanked":false}"#,
                "\n",
                r#"{"name":"bat","vers":"0.28.0-rc.1","yanked":false}"#,
                "\n",
                r#"{"name":"bat","vers":"0.28.0","yanked":true}"#,
                "\n"
            )
            .as_bytes()
            .to_vec(),
        );
        let runner = Arc::new(FakeCommandRunner::new().with_binary("git", "/usr/bin/git"));
        runner.on_exact(
            "git",
            &[
                "ls-remote",
                "https://github.com/kodelint/starship",
                "refs/heads/enable_git_user",
            ],
            CommandOutput::ok(
                "397e025c1e49f8ed5ee6ac28eb225556f739060b\trefs/heads/enable_git_user\n",
            ),
        );

        let installer = CargoInstaller::with_deps(runner, fetcher);
        let platform = Platform::new(Platform::AARCH64_APPLE_DARWIN);

        let bat_spec = PackageSpec {
            name: "bat".into(),
            installer: InstallerKind::Cargo,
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
        };
        assert_eq!(
            installer.latest_version(&bat_spec, &platform).unwrap(),
            Some("0.27.0".into())
        );

        let starship_spec = PackageSpec {
            name: "starship".into(),
            git: Some("https://github.com/kodelint/starship".into()),
            branch: Some("enable_git_user".into()),
            ..bat_spec
        };
        assert_eq!(
            installer.latest_version(&starship_spec, &platform).unwrap(),
            Some("397e025c".into())
        );

        let parsed = parse_crates2_json(
            r#"{"installs":{"starship 1.27.0 (git+https://github.com/kodelint/starship?branch=enable_git_user#397e025c1e49f8ed5ee6ac28eb225556f739060b)":{}}}"#,
        )
        .unwrap();
        assert_eq!(
            parsed[0].sha256.as_deref(),
            Some("397e025c1e49f8ed5ee6ac28eb225556f739060b")
        );
    }
}
