//! Go binary installer (`GOBIN=~/.local/bin go install <module>@<version>`) observing embedded
//! build info via `go version -m`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use lapctl_core::{
    CommandSpec, CoreError, CoreResult, Ctx, Installer, InstallerKind, LockedPackage,
    ObservedPackage, PackageSpec, Platform, ResourceId,
};
use serde::Deserialize;

use crate::url::{HttpFetcher, UreqFetcher};

/// Package installer backed by `go install` with pinned `GOTOOLCHAIN`.
pub struct GoInstaller {
    toolchain: Option<String>,
    fetcher: Arc<dyn HttpFetcher>,
}

impl std::fmt::Debug for GoInstaller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoInstaller")
            .field("toolchain", &self.toolchain)
            .finish_non_exhaustive()
    }
}

impl Default for GoInstaller {
    fn default() -> Self {
        Self::new()
    }
}

impl GoInstaller {
    /// Create a [`GoInstaller`] without an explicit `GOTOOLCHAIN` override.
    pub fn new() -> Self {
        Self {
            toolchain: None,
            fetcher: Arc::new(UreqFetcher::new(None)),
        }
    }

    /// Create a [`GoInstaller`] pinned to a specific Go toolchain version (for example `"1.25.4"`).
    pub fn with_toolchain(toolchain: Option<String>) -> Self {
        Self {
            toolchain,
            fetcher: Arc::new(UreqFetcher::new(None)),
        }
    }

    /// Create a [`GoInstaller`] with explicit toolchain and HTTP fetcher.
    pub fn with_deps(toolchain: Option<String>, fetcher: Arc<dyn HttpFetcher>) -> Self {
        Self { toolchain, fetcher }
    }
}

#[derive(Debug, Deserialize)]
struct GoProxyLatest {
    #[serde(rename = "Version")]
    version: String,
}

/// Escape uppercase letters per Go module proxy protocol (`A` -> `!a`).
fn escape_go_module_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for ch in path.chars() {
        if ch.is_ascii_uppercase() {
            out.push('!');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

/// Parsed module metadata extracted from `go version -m <binary>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoBinaryMeta {
    /// Package build path (`path` line).
    pub path: Option<String>,
    /// Module path (`mod` line).
    pub module: Option<String>,
    /// Module version (`mod` line).
    pub version: Option<String>,
}

/// Parse `go version -m <binary>` stdout.
pub fn parse_go_version_m(raw: &str) -> Option<GoBinaryMeta> {
    let mut path = None;
    let mut module = None;
    let mut version = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() >= 2 && parts[0] == "path" {
            path = Some(parts[1].to_string());
        } else if parts.len() >= 3 && parts[0] == "mod" {
            module = Some(parts[1].to_string());
            version = Some(parts[2].to_string());
        }
    }

    if module.is_some() || path.is_some() {
        Some(GoBinaryMeta {
            path,
            module,
            version,
        })
    } else {
        None
    }
}

/// Build the `go install` command with `GOBIN` and optional `GOTOOLCHAIN`.
pub fn build_install_command(
    pkg: &LockedPackage,
    gobin: &Path,
    toolchain: Option<&str>,
) -> CoreResult<CommandSpec> {
    let module = pkg.module.as_deref().ok_or_else(|| {
        CoreError::InvalidConfig(format!("go package `{}` is missing `module`", pkg.name))
    })?;
    let target = format!("{module}@{}", pkg.version);
    let mut cmd = CommandSpec::new("go")
        .args(["install", &target])
        .env("GOBIN", gobin.display().to_string());
    if let Some(tc) = toolchain {
        let tc_val = if tc.starts_with("go") {
            tc.to_string()
        } else {
            format!("go{tc}")
        };
        cmd = cmd.env("GOTOOLCHAIN", tc_val);
    }
    Ok(cmd)
}

impl Installer for GoInstaller {
    fn kind(&self) -> InstallerKind {
        InstallerKind::Go
    }

    fn preflight(&self, ctx: &Ctx) -> CoreResult<()> {
        if ctx.runner.which("go").is_none() {
            return Err(CoreError::PreflightFailed {
                component: "go".into(),
                reason: "go not found on PATH; install the Go toolchain first".into(),
            });
        }
        Ok(())
    }

    fn resolve(&self, spec: &PackageSpec, platform: &Platform) -> CoreResult<LockedPackage> {
        let module = spec.module.clone().ok_or_else(|| {
            CoreError::InvalidConfig(format!("go package `{}` requires `module`", spec.name))
        })?;
        let version = match spec.version.as_deref() {
            Some("latest") | None => self.latest_version(spec, platform)?.ok_or_else(|| {
                CoreError::Network(format!(
                    "could not resolve latest Go module version for `{module}`"
                ))
            })?,
            Some(v) => v.to_string(),
        };

        Ok(LockedPackage {
            id: spec.resource_id(),
            name: spec.name.clone(),
            installer: InstallerKind::Go,
            version,
            platform: platform.triple().to_string(),
            url: None,
            sha256: None,
            cask: false,
            tap: None,
            features: Vec::new(),
            git: None,
            branch: None,
            module: Some(module),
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
        let Some(module) = spec.module.as_deref() else {
            return Ok(None);
        };
        // Walk up sub-packages (for example `.../cmd/tool`) until the module root responds.
        let mut candidate = module.trim_end_matches('/');
        loop {
            let escaped = escape_go_module_path(candidate);
            let url = format!("https://proxy.golang.org/{escaped}/@latest");
            if let Ok(bytes) = self.fetcher.get_bytes(&url)
                && let Ok(parsed) = serde_json::from_slice::<GoProxyLatest>(&bytes)
                && !parsed.version.is_empty()
            {
                return Ok(Some(parsed.version));
            }
            match candidate.rsplit_once('/') {
                Some((parent, _)) if parent.contains('/') => candidate = parent,
                _ => return Ok(None),
            }
        }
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
        if ctx.runner.which("go").is_none() {
            return Ok(Vec::new());
        }
        let gobin = ctx.fs.expand_tilde("~/.local/bin");
        if !ctx.fs.is_dir(&gobin) {
            return Ok(Vec::new());
        }

        let mut out = Vec::new();
        for entry in ctx.fs.read_dir(&gobin)? {
            if !ctx.fs.is_file(&entry) {
                continue;
            }
            let Some(name) = entry.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let cmd = CommandSpec::new("go").args(["version", "-m", &entry.display().to_string()]);
            if let Ok(output) = ctx.runner.run(&cmd)
                && output.success()
                && let Some(meta) = parse_go_version_m(&output.stdout_str())
            {
                out.push(ObservedPackage {
                    id: ResourceId::pkg(InstallerKind::Go, name),
                    name: name.to_string(),
                    installer: InstallerKind::Go,
                    version: meta.version,
                    sha256: None,
                    path: Some(entry),
                    cask: false,
                    module: meta.path.or(meta.module),
                });
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    fn install(&self, pkg: &LockedPackage, ctx: &Ctx) -> CoreResult<()> {
        let gobin = ctx.fs.expand_tilde("~/.local/bin");
        ctx.fs.create_dir_all(&gobin)?;
        let cmd = build_install_command(pkg, &gobin, self.toolchain.as_deref())?;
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
        let path = pkg
            .path
            .clone()
            .unwrap_or_else(|| ctx.fs.expand_tilde(&format!("~/.local/bin/{}", pkg.name)));
        if ctx.fs.exists(&path) {
            ctx.fs.remove_file(&path)?;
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
    fn parses_go_version_m_fixture_and_installs_with_gotoolchain() {
        let fixture = include_str!("../../../tests/fixtures/go_version_m.txt");
        let meta = parse_go_version_m(fixture).unwrap();
        assert_eq!(meta.version.as_deref(), Some("v2.6.0"));
        assert_eq!(
            meta.path.as_deref(),
            Some("github.com/golangci/golangci-lint/v2/cmd/golangci-lint")
        );

        let tmp = tempfile::tempdir().unwrap();
        let fs = Arc::new(LocalFs::new(tmp.path()));
        let bin_path = tmp.path().join(".local/bin/golangci-lint");
        fs.write(&bin_path, b"fake-go-bin").unwrap();

        let runner = Arc::new(FakeCommandRunner::new().with_binary("go", "/usr/local/go/bin/go"));
        runner.on_prefix("go", &["version", "-m"], CommandOutput::ok(fixture));
        runner.on_prefix("go", &["install"], CommandOutput::ok(""));

        let ctx = Ctx::new(tmp.path(), Arc::clone(&runner) as _, fs);
        let installer = GoInstaller::with_toolchain(Some("1.25.4".into()));
        let observed = installer.observe(&ctx).unwrap();
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0].version.as_deref(), Some("v2.6.0"));

        let pkg = LockedPackage {
            id: ResourceId::pkg(InstallerKind::Go, "golangci-lint"),
            name: "golangci-lint".into(),
            installer: InstallerKind::Go,
            version: "v2.6.0".into(),
            platform: Platform::AARCH64_APPLE_DARWIN.into(),
            url: None,
            sha256: None,
            cask: false,
            tap: None,
            features: vec![],
            git: None,
            branch: None,
            module: Some("github.com/golangci/golangci-lint/v2/cmd/golangci-lint".into()),
            python: None,
            bin: None,
            needs_sudo: false,
        };
        installer.install(&pkg, &ctx).unwrap();

        let recorded = runner.recorded();
        let install_cmd = recorded.last().unwrap();
        assert_eq!(
            install_cmd.args,
            vec![
                "install",
                "github.com/golangci/golangci-lint/v2/cmd/golangci-lint@v2.6.0"
            ]
        );
        assert_eq!(
            install_cmd.env.get("GOTOOLCHAIN").map(String::as_str),
            Some("go1.25.4")
        );
    }

    #[test]
    fn latest_version_walks_up_subpackage_and_escapes_uppercase() {
        let fetcher = Arc::new(crate::FakeHttpFetcher::new());
        fetcher.register(
            "https://proxy.golang.org/github.com/!example/tool/@latest",
            br#"{"Version":"v1.4.0"}"#.to_vec(),
        );
        let installer = GoInstaller::with_deps(None, fetcher);
        let spec = PackageSpec {
            name: "tool".into(),
            installer: InstallerKind::Go,
            version: None,
            cask: false,
            tap: None,
            features: vec![],
            git: None,
            branch: None,
            module: Some("github.com/Example/tool/cmd/tool".into()),
            python: None,
            url: None,
            github: None,
            asset: None,
            bin: None,
            sha256: None,
            os: vec![],
        };
        let platform = Platform::new(Platform::AARCH64_APPLE_DARWIN);
        assert_eq!(
            installer.latest_version(&spec, &platform).unwrap(),
            Some("v1.4.0".into())
        );
    }
}
