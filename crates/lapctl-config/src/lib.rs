//! Configuration schema, profile/host overlay merging, rich YAML diagnostics, and JSON Schema export.

pub mod error;
pub mod loader;
pub mod schema;

pub use error::{ConfigError, ConfigResult, YamlDiagnostic};
pub use loader::{LoadOptions, LoadedConfig, load_config, parse_yaml};
pub use schema::{
    AppConfig, AppInstallConfig, AppsFile, DotfileConfig, DotfilesFile, FileMode, IncludesConfig,
    PackageConfig, PackagesFile, PlistConfig, PostInstallHookConfig, ProfileOverlay, ProfileSpec,
    RootConfig, RustToolchainConfig, SecretFileConfig, SecretsFile, ShellKind, ToolchainsConfig,
    export_json_schema,
};
