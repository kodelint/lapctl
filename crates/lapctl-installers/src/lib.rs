//! Package installer backends (`cargo`, `brew`, `uv`, `go`, `url`), language toolchains,
//! guarded post-install hooks, and batched `Resource` adapters.

pub mod brew;
pub mod cargo;
pub mod go;
pub mod hooks;
pub mod resource;
pub mod toolchains;
pub mod url;
pub mod uv;

use std::collections::BTreeMap;
use std::sync::Arc;

use lapctl_core::{CommandRunner, Installer, InstallerKind};
use secrecy::SecretString;

pub use brew::BrewInstaller;
pub use cargo::CargoInstaller;
pub use go::GoInstaller;
pub use hooks::PostInstallHookResource;
pub use resource::{BatchObserver, PackageResource};
pub use toolchains::{GoToolchainResource, PythonToolchainResource, RustToolchainResource};
pub use url::{FakeHttpFetcher, HttpFetcher, UreqFetcher, UrlInstaller};
pub use uv::UvInstaller;

/// Build the default registry containing all five v1 installers.
pub fn default_installers(
    runner: Arc<dyn CommandRunner>,
    go_toolchain: Option<String>,
    github_token: Option<SecretString>,
) -> BTreeMap<InstallerKind, Arc<dyn Installer>> {
    let mut map: BTreeMap<InstallerKind, Arc<dyn Installer>> = BTreeMap::new();
    map.insert(InstallerKind::Cargo, Arc::new(CargoInstaller::new()));
    map.insert(
        InstallerKind::Brew,
        Arc::new(BrewInstaller::with_runner(runner)),
    );
    map.insert(InstallerKind::Uv, Arc::new(UvInstaller::new()));
    map.insert(
        InstallerKind::Go,
        Arc::new(GoInstaller::with_toolchain(go_toolchain)),
    );
    map.insert(
        InstallerKind::Url,
        Arc::new(UrlInstaller::new(Arc::new(UreqFetcher::new(github_token)))),
    );
    map
}
