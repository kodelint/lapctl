//! Pluggable package installer trait and lock/observation data types.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ctx::Ctx;
use crate::error::{CoreError, CoreResult};
use crate::platform::Platform;
use crate::resource::ResourceId;

/// Supported package manager backends.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum InstallerKind {
    /// Rust crates installed via `cargo install`.
    Cargo,
    /// Homebrew formulae and casks.
    Brew,
    /// Debian/Ubuntu packages installed via `apt-get`.
    Apt,
    /// Python CLI tools installed via `uv tool install`.
    Uv,
    /// Go binaries installed via `go install`.
    Go,
    /// Direct download from a URL or GitHub release.
    Url,
}

impl InstallerKind {
    /// Return all supported installer names.
    pub const ALL: &'static [&'static str] = &["cargo", "brew", "apt", "uv", "go", "url"];

    /// Return the lowercase string name of this installer.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cargo => "cargo",
            Self::Brew => "brew",
            Self::Apt => "apt",
            Self::Uv => "uv",
            Self::Go => "go",
            Self::Url => "url",
        }
    }
}

impl fmt::Display for InstallerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for InstallerKind {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "cargo" => Ok(Self::Cargo),
            "brew" => Ok(Self::Brew),
            "apt" => Ok(Self::Apt),
            "uv" => Ok(Self::Uv),
            "go" => Ok(Self::Go),
            "url" => Ok(Self::Url),
            other => Err(CoreError::InvalidConfig(format!(
                "unknown installer `{other}`; valid installers are cargo, brew, apt, uv, go, url"
            ))),
        }
    }
}

/// Desired package specification parsed from YAML config before locking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageSpec {
    /// Package or binary name.
    pub name: String,
    /// Installer backend to use.
    pub installer: InstallerKind,
    /// Version constraint or `latest` (optional for `brew`).
    pub version: Option<String>,
    /// True when installing a Homebrew cask.
    pub cask: bool,
    /// Optional Homebrew tap (`owner/repo`).
    pub tap: Option<String>,
    /// Optional Cargo feature list.
    pub features: Vec<String>,
    /// Optional Git repository URL for Cargo packages.
    pub git: Option<String>,
    /// Optional Git branch for Cargo packages installed from `git`.
    pub branch: Option<String>,
    /// Go module path for `go install`.
    pub module: Option<String>,
    /// Python version pin for `uv tool install`.
    pub python: Option<String>,
    /// Templated download URL for `url` installer.
    pub url: Option<String>,
    /// GitHub `owner/repo` release shortcut for `url` installer.
    pub github: Option<String>,
    /// Release asset filename template for `url` installer.
    pub asset: Option<String>,
    /// Target binary name inside an archive for `url` installer.
    pub bin: Option<String>,
    /// Optional pre-pinned SHA256 hex digest.
    pub sha256: Option<String>,
    /// Optional OS or target-triple filter (for example `["macos"]` or `["linux"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub os: Vec<String>,
}

impl PackageSpec {
    /// Return the stable [`ResourceId`] for this package.
    pub fn resource_id(&self) -> ResourceId {
        ResourceId::pkg(self.installer, &self.name)
    }

    /// Return true if this package applies to `platform`.
    ///
    /// Respects explicit `os:` filters and automatically skips platform-exclusive installers
    /// (`apt` on non-Linux, Homebrew casks on non-macOS) so one config repo can target both OSes.
    pub fn applies_to(&self, platform: &Platform) -> bool {
        if !platform.matches_os_filter(&self.os) {
            return false;
        }
        if self.installer == InstallerKind::Apt && !platform.is_linux() {
            return false;
        }
        if self.installer == InstallerKind::Brew && self.cask && !platform.is_macos() {
            return false;
        }
        true
    }
}

/// Resolved, checksummed package entry stored in `lapctl.lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedPackage {
    /// Stable resource identifier (`pkg:<installer>:<name>`).
    pub id: ResourceId,
    /// Package or binary name.
    pub name: String,
    /// Installer backend.
    pub installer: InstallerKind,
    /// Resolved exact version string.
    pub version: String,
    /// Target platform triple.
    pub platform: String,
    /// Resolved download URL (used by `url` installer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Resolved SHA256 hex checksum of the artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// True when installing a Homebrew cask.
    #[serde(default)]
    pub cask: bool,
    /// Optional Homebrew tap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tap: Option<String>,
    /// Optional Cargo features.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
    /// Optional Git repository URL for Cargo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<String>,
    /// Optional Git branch for Cargo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Go module path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    /// Python version pin for `uv`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub python: Option<String>,
    /// Target binary name inside an archive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bin: Option<String>,
    /// True if installation requires `sudo` (for example macOS `.pkg`).
    #[serde(default)]
    pub needs_sudo: bool,
}

/// Observed state of a single installed package returned by [`Installer::observe`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedPackage {
    /// Stable resource identifier (`pkg:<installer>:<name>`).
    pub id: ResourceId,
    /// Package or binary name.
    pub name: String,
    /// Installer backend.
    pub installer: InstallerKind,
    /// Installed version if known.
    pub version: Option<String>,
    /// SHA256 hash of the installed binary or artifact if known.
    pub sha256: Option<String>,
    /// Path to the installed binary or app bundle if known.
    pub path: Option<PathBuf>,
    /// True if this entry is a Homebrew cask.
    pub cask: bool,
    /// Go module path if observed via `go version -m`.
    pub module: Option<String>,
}

/// Contract implemented by every package manager backend.
pub trait Installer: Send + Sync {
    /// Return which installer kind this backend implements.
    fn kind(&self) -> InstallerKind;

    /// Check that the underlying tool is installed and usable.
    fn preflight(&self, ctx: &Ctx) -> CoreResult<()>;

    /// Resolve a package spec into an exact, checksummed lock entry.
    ///
    /// Called only by `lapctl lock` or auto-lock resolution.
    fn resolve(&self, spec: &PackageSpec, platform: &Platform) -> CoreResult<LockedPackage>;

    /// Resolve a batch of package specs for the same installer.
    ///
    /// Defaults to calling [`Installer::resolve`] per spec; installers like Homebrew override this
    /// to resolve all packages in a single subprocess call.
    fn resolve_batch(
        &self,
        specs: &[&PackageSpec],
        platform: &Platform,
    ) -> CoreResult<Vec<LockedPackage>> {
        specs.iter().map(|s| self.resolve(s, platform)).collect()
    }

    /// Query upstream for the latest available version of `spec` without downloading large
    /// artifacts (used by `lapctl upgrade --check` and floating version resolution).
    fn latest_version(
        &self,
        spec: &PackageSpec,
        platform: &Platform,
    ) -> CoreResult<Option<String>> {
        let _ = (spec, platform);
        Ok(None)
    }

    /// Batch version of [`Installer::latest_version`] returning a map of `ResourceId -> version`.
    fn latest_versions_batch(
        &self,
        specs: &[&PackageSpec],
        platform: &Platform,
    ) -> CoreResult<std::collections::BTreeMap<ResourceId, String>> {
        let mut out = std::collections::BTreeMap::new();
        for spec in specs {
            if let Some(ver) = self.latest_version(spec, platform)? {
                out.insert(spec.resource_id(), ver);
            }
        }
        Ok(out)
    }

    /// Perform one batched observation of all packages managed by this backend.
    fn observe(&self, ctx: &Ctx) -> CoreResult<Vec<ObservedPackage>>;

    /// Install a locked package.
    fn install(&self, pkg: &LockedPackage, ctx: &Ctx) -> CoreResult<()>;

    /// Upgrade an already-installed package to `pkg` (defaults to [`Installer::install`]).
    fn upgrade(&self, pkg: &LockedPackage, ctx: &Ctx) -> CoreResult<()> {
        self.install(pkg, ctx)
    }

    /// Uninstall an observed package during `lapctl prune`.
    fn uninstall(&self, pkg: &ObservedPackage, ctx: &Ctx) -> CoreResult<()>;
}
