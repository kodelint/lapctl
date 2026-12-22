//! Serde + JSON Schema definitions for all `lapctl` YAML configuration files.

use std::collections::BTreeMap;

use lapctl_core::{InstallerKind, PackageSpec};
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};

/// Root configuration file (`lapctl.yaml`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RootConfig {
    /// Schema format version (currently `1`).
    #[serde(default = "default_schema_version")]
    pub version: u32,
    /// Default profile applied when `--profile` is not passed.
    #[serde(default = "default_profile_name")]
    pub default_profile: String,
    /// Paths to split YAML files relative to the repository root.
    #[serde(default)]
    pub includes: IncludesConfig,
    /// Global template variables available in `render` dotfiles.
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
    /// Named profiles (`base`, `work`, `personal`, etc.).
    #[serde(default)]
    pub profiles: BTreeMap<String, ProfileSpec>,
    /// Optional per-hostname overlays (discouraged because they create host exceptions).
    #[serde(default)]
    pub hosts: BTreeMap<String, ProfileOverlay>,
}

fn default_schema_version() -> u32 {
    1
}

fn default_profile_name() -> String {
    "base".to_string()
}

/// Included sub-config file paths relative to the repository root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IncludesConfig {
    /// Packages and toolchains YAML file.
    #[serde(default = "default_packages_path")]
    pub packages: String,
    /// Regular dotfiles YAML file.
    #[serde(default = "default_dotfiles_path")]
    pub dotfiles: String,
    /// Applications and plists YAML file.
    #[serde(default = "default_apps_path")]
    pub apps: String,
    /// Secret requirements YAML file.
    #[serde(default = "default_secrets_path")]
    pub secrets: String,
}

impl Default for IncludesConfig {
    fn default() -> Self {
        Self {
            packages: default_packages_path(),
            dotfiles: default_dotfiles_path(),
            apps: default_apps_path(),
            secrets: default_secrets_path(),
        }
    }
}

fn default_packages_path() -> String {
    "packages.yaml".to_string()
}

fn default_dotfiles_path() -> String {
    "dotfiles.yaml".to_string()
}

fn default_apps_path() -> String {
    "apps.yaml".to_string()
}

fn default_secrets_path() -> String {
    "secrets.yaml".to_string()
}

/// Profile definition supporting either a shorthand list of included YAML files or an inline overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ProfileSpec {
    /// Shorthand list of YAML overlay files or parent profile names.
    Files(Vec<String>),
    /// Inline structured overlay.
    Overlay(Box<ProfileOverlay>),
}

/// Overlay that extends the base configuration for a profile or host.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProfileOverlay {
    /// Optional parent profiles merged before this overlay.
    #[serde(default)]
    pub extends: Vec<String>,
    /// Extra YAML files to merge for this overlay.
    #[serde(default)]
    pub includes: Vec<String>,
    /// Variables overriding root variables.
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
    /// Toolchain overrides.
    #[serde(default)]
    pub toolchains: ToolchainsConfig,
    /// Additional or overridden packages.
    #[serde(default)]
    pub packages: Vec<PackageConfig>,
    /// Additional or overridden dotfiles.
    #[serde(default)]
    pub dotfiles: Vec<DotfileConfig>,
    /// Additional or overridden apps.
    #[serde(default)]
    pub apps: Vec<AppConfig>,
    /// Additional post-install hooks.
    #[serde(default)]
    pub hooks: Vec<PostInstallHookConfig>,
    /// Extra required secret key names.
    #[serde(default)]
    pub required_secrets: Vec<String>,
    /// Extra required secret files.
    #[serde(default)]
    pub secret_files: Vec<SecretFileConfig>,
}

/// Contents of `packages.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackagesFile {
    /// Language toolchains installed before packages that depend on them.
    #[serde(default)]
    pub toolchains: ToolchainsConfig,
    /// Declared packages across all installers.
    #[serde(default)]
    pub packages: Vec<PackageConfig>,
    /// Guarded post-install hooks.
    #[serde(default)]
    pub hooks: Vec<PostInstallHookConfig>,
}

/// Declared language toolchains.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolchainsConfig {
    /// Rust toolchain installed via `rustup`.
    #[serde(default)]
    pub rust: Option<RustToolchainConfig>,
    /// Pinned Go toolchain version (used via `GOTOOLCHAIN`).
    #[serde(default)]
    pub go: Option<String>,
    /// Pinned Python version installed via `uv python install`.
    #[serde(default)]
    pub python: Option<String>,
}

/// Rust toolchain specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RustToolchainConfig {
    /// Exact rustup toolchain channel (for example `"1.91.0"`).
    pub channel: String,
    /// Rustup components to install (for example `rustfmt`, `clippy`).
    #[serde(default)]
    pub components: Vec<String>,
}

/// Single package entry in `packages.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackageConfig {
    /// Package or binary name.
    pub name: String,
    /// Installer backend (`cargo`, `brew`, `apt`, `uv`, `go`, `url`).
    pub installer: InstallerKind,
    /// Version spec (`"14.1.1"`, `"latest"`, or omitted for `brew`).
    #[serde(default)]
    pub version: Option<String>,
    /// Install as a Homebrew cask when true.
    #[serde(default)]
    pub cask: bool,
    /// Optional Homebrew tap (`owner/repo`).
    #[serde(default)]
    pub tap: Option<String>,
    /// Cargo feature flags.
    #[serde(default)]
    pub features: Vec<String>,
    /// Optional Git URL for Cargo packages.
    #[serde(default)]
    pub git: Option<String>,
    /// Optional Git branch for Cargo packages.
    #[serde(default)]
    pub branch: Option<String>,
    /// Go module path for `go install`.
    #[serde(default)]
    pub module: Option<String>,
    /// Python version override for `uv`.
    #[serde(default)]
    pub python: Option<String>,
    /// Download URL template (`{version}`, `{os}`, `{arch}`).
    #[serde(default)]
    pub url: Option<String>,
    /// GitHub `owner/repo` release shortcut.
    #[serde(default)]
    pub github: Option<String>,
    /// Asset filename pattern for GitHub releases.
    #[serde(default)]
    pub asset: Option<String>,
    /// Binary filename to extract from an archive.
    #[serde(default)]
    pub bin: Option<String>,
    /// Optional explicit SHA256 pin.
    #[serde(default)]
    pub sha256: Option<String>,
    /// Optional OS or target-triple filter (for example `[macos]` or `[linux]`).
    #[serde(default)]
    pub os: Vec<String>,
}

impl PackageConfig {
    /// Convert this config entry into a core [`PackageSpec`].
    pub fn to_spec(&self, default_python: Option<&str>) -> PackageSpec {
        PackageSpec {
            name: self.name.clone(),
            installer: self.installer,
            version: self.version.clone(),
            cask: self.cask,
            tap: self.tap.clone(),
            features: self.features.clone(),
            git: self.git.clone(),
            branch: self.branch.clone(),
            module: self.module.clone(),
            python: self
                .python
                .clone()
                .or_else(|| default_python.map(ToString::to_string)),
            url: self.url.clone(),
            github: self.github.clone(),
            asset: self.asset.clone(),
            bin: self.bin.clone(),
            sha256: self.sha256.clone(),
            os: self.os.clone(),
        }
    }
}

/// Idempotent post-install hook guarded by `creates` or `unless`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PostInstallHookConfig {
    /// Stable hook name (becomes resource ID `hook:<name>`).
    pub name: String,
    /// Shell command to execute when the guard indicates the hook has not run yet.
    pub command: String,
    /// Path whose existence marks this hook as already satisfied.
    #[serde(default)]
    pub creates: Option<String>,
    /// Shell check command that exits 0 when this hook is already satisfied.
    #[serde(default)]
    pub unless: Option<String>,
    /// Resource IDs that must complete before this hook runs.
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Optional OS or target-triple filter (for example `[macos]` or `[linux]`).
    #[serde(default)]
    pub os: Vec<String>,
}

/// Contents of `dotfiles.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DotfilesFile {
    /// Managed regular dotfiles.
    #[serde(default)]
    pub dotfiles: Vec<DotfileConfig>,
}

/// Delivery mode for dotfiles and app configuration files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FileMode {
    /// Create a symlink pointing into the config repository (default).
    #[default]
    Link,
    /// Render a `MiniJinja` template with profile variables and write a real file.
    Render,
    /// Copy the file verbatim and track its SHA256 hash.
    Copy,
}

/// Single dotfile or app config file entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DotfileConfig {
    /// Destination path on the laptop (for example `~/.zshrc`).
    pub path: String,
    /// Source path relative to the repository root (for example `files/zsh/.zshrc`).
    pub source: String,
    /// Delivery mode (`link`, `render`, or `copy`).
    #[serde(default)]
    pub mode: FileMode,
    /// Optional octal permission string (for example `"0644"`).
    #[serde(default)]
    pub permissions: Option<String>,
    /// Optional OS or target-triple filter (for example `[macos]` or `[linux]`).
    #[serde(default)]
    pub os: Vec<String>,
}

/// Contents of `apps.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppsFile {
    /// Managed CLI and desktop applications.
    #[serde(default)]
    pub apps: Vec<AppConfig>,
}

/// Single application entry combining optional package installation, config files, and plists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    /// Application name.
    pub name: String,
    /// Optional package installation details.
    #[serde(default)]
    pub install: Option<AppInstallConfig>,
    /// Managed configuration files for this app.
    #[serde(default)]
    pub files: Vec<DotfileConfig>,
    /// Managed macOS preference plist domains.
    #[serde(default)]
    pub plist: Vec<PlistConfig>,
    /// Optional macOS process name to check before modifying app state.
    #[serde(default)]
    pub process_name: Option<String>,
    /// App-specific guarded post-install hooks.
    #[serde(default)]
    pub hooks: Vec<PostInstallHookConfig>,
    /// Optional OS or target-triple filter (for example `[macos]` or `[linux]`).
    #[serde(default)]
    pub os: Vec<String>,
}

/// Installation details embedded inside an [`AppConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppInstallConfig {
    /// Installer backend.
    pub installer: InstallerKind,
    /// Optional package name override (defaults to `app.name`).
    #[serde(default)]
    pub package: Option<String>,
    /// Optional version constraint.
    #[serde(default)]
    pub version: Option<String>,
    /// Install as a Homebrew cask.
    #[serde(default)]
    pub cask: bool,
    /// Optional Homebrew tap.
    #[serde(default)]
    pub tap: Option<String>,
    /// Optional Cargo features.
    #[serde(default)]
    pub features: Vec<String>,
    /// Optional Git URL for Cargo.
    #[serde(default)]
    pub git: Option<String>,
    /// Optional Git branch for Cargo.
    #[serde(default)]
    pub branch: Option<String>,
    /// Optional Go module path.
    #[serde(default)]
    pub module: Option<String>,
    /// Optional Python pin for `uv`.
    #[serde(default)]
    pub python: Option<String>,
    /// Optional URL template.
    #[serde(default)]
    pub url: Option<String>,
    /// Optional GitHub `owner/repo`.
    #[serde(default)]
    pub github: Option<String>,
    /// Optional asset pattern.
    #[serde(default)]
    pub asset: Option<String>,
    /// Optional binary name.
    #[serde(default)]
    pub bin: Option<String>,
    /// Optional SHA256 pin.
    #[serde(default)]
    pub sha256: Option<String>,
    /// Optional OS or target-triple filter (for example `[macos]` or `[linux]`).
    #[serde(default)]
    pub os: Vec<String>,
}

impl AppInstallConfig {
    /// Convert into a [`PackageConfig`] using `app_name` when `package` is omitted.
    pub fn to_package_config(&self, app_name: &str) -> PackageConfig {
        PackageConfig {
            name: self.package.clone().unwrap_or_else(|| app_name.to_string()),
            installer: self.installer,
            version: self.version.clone(),
            cask: self.cask,
            tap: self.tap.clone(),
            features: self.features.clone(),
            git: self.git.clone(),
            branch: self.branch.clone(),
            module: self.module.clone(),
            python: self.python.clone(),
            url: self.url.clone(),
            github: self.github.clone(),
            asset: self.asset.clone(),
            bin: self.bin.clone(),
            sha256: self.sha256.clone(),
            os: self.os.clone(),
        }
    }
}

/// Managed macOS preferences plist domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlistConfig {
    /// macOS bundle identifier or defaults domain (for example `com.raycast.macos`).
    pub domain: String,
    /// Source XML plist path relative to the repository root.
    pub source: String,
    /// Glob patterns of noisy keys stripped during export and comparison.
    #[serde(default)]
    pub ignore_keys: Vec<String>,
}

/// Supported shells for the managed secrets loader hook.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum ShellKind {
    /// Zsh (`~/.zshrc`).
    Zsh,
    /// Bash (`~/.bashrc` and `~/.bash_profile` on macOS).
    Bash,
}

impl ShellKind {
    /// Return the lowercase shell name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Zsh => "zsh",
            Self::Bash => "bash",
        }
    }
}

/// Contents of `secrets.yaml` (committed; holds names and paths only, never values).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretsFile {
    /// Path to the local mode-`0600` secrets env file on the laptop.
    #[serde(default = "default_secrets_file")]
    pub secrets_file: String,
    /// Shells where `lapctl` installs the managed loader block.
    #[serde(default = "default_shells")]
    pub shells: Vec<ShellKind>,
    /// Required environment variable names.
    #[serde(default)]
    pub required: Vec<String>,
    /// Unmanaged secret files whose presence and mode are verified.
    #[serde(default)]
    pub secret_files: Vec<SecretFileConfig>,
}

impl Default for SecretsFile {
    fn default() -> Self {
        Self {
            secrets_file: default_secrets_file(),
            shells: default_shells(),
            required: Vec::new(),
            secret_files: Vec::new(),
        }
    }
}

fn default_secrets_file() -> String {
    "~/.config/lapctl/secrets.env".to_string()
}

fn default_shells() -> Vec<ShellKind> {
    vec![ShellKind::Zsh, ShellKind::Bash]
}

/// Unmanaged secret file requirement verified by `lapctl secrets check` and `plan`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretFileConfig {
    /// Path to the secret file on the laptop (for example `~/.aws/credentials`).
    pub path: String,
    /// Expected octal mode string (defaults to `"0600"`).
    #[serde(default = "default_secret_mode")]
    pub mode: String,
    /// Optional OS or target-triple filter (for example `[macos]` or `[linux]`).
    #[serde(default)]
    pub os: Vec<String>,
}

fn default_secret_mode() -> String {
    "0600".to_string()
}

/// Combined schema bundle exported for editor validation and documentation.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SchemaBundle {
    /// Schema for `lapctl.yaml`.
    pub root: RootConfig,
    /// Schema for `packages.yaml`.
    pub packages: PackagesFile,
    /// Schema for `dotfiles.yaml`.
    pub dotfiles: DotfilesFile,
    /// Schema for `apps.yaml`.
    pub apps: AppsFile,
    /// Schema for `secrets.yaml`.
    pub secrets: SecretsFile,
}

/// Generate a JSON Schema document describing all `lapctl` configuration files.
pub fn export_json_schema() -> serde_json::Value {
    let schema = schema_for!(SchemaBundle);
    serde_json::to_value(schema).unwrap_or_else(|_| serde_json::json!({}))
}
