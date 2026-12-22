//! Package installer backends (`cargo`, `brew`, `apt`, `uv`, `go`, `url`), language toolchains,
//! guarded post-install hooks, and batched `Resource` adapters.

pub mod apt;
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

pub use apt::AptInstaller;
pub use brew::BrewInstaller;
pub use cargo::CargoInstaller;
pub use go::GoInstaller;
pub use hooks::PostInstallHookResource;
pub use resource::{BatchObserver, PackageResource};
pub use toolchains::{GoToolchainResource, PythonToolchainResource, RustToolchainResource};
pub use url::{FakeHttpFetcher, HttpFetcher, UreqFetcher, UrlInstaller};
pub use uv::UvInstaller;

/// Build the default registry containing all six installers (`cargo`, `brew`, `apt`, `uv`, `go`, `url`).
pub fn default_installers(
    runner: Arc<dyn CommandRunner>,
    go_toolchain: Option<String>,
    github_token: Option<SecretString>,
) -> BTreeMap<InstallerKind, Arc<dyn Installer>> {
    let fetcher: Arc<dyn HttpFetcher> = Arc::new(UreqFetcher::new(github_token));
    default_installers_with_fetcher(runner, go_toolchain, fetcher)
}

/// Build all six installers with an explicit [`HttpFetcher`] (supports offline tests).
pub fn default_installers_with_fetcher(
    runner: Arc<dyn CommandRunner>,
    go_toolchain: Option<String>,
    fetcher: Arc<dyn HttpFetcher>,
) -> BTreeMap<InstallerKind, Arc<dyn Installer>> {
    let mut map: BTreeMap<InstallerKind, Arc<dyn Installer>> = BTreeMap::new();
    map.insert(
        InstallerKind::Cargo,
        Arc::new(CargoInstaller::with_deps(
            Arc::clone(&runner),
            Arc::clone(&fetcher),
        )),
    );
    map.insert(
        InstallerKind::Brew,
        Arc::new(BrewInstaller::with_runner(Arc::clone(&runner))),
    );
    map.insert(
        InstallerKind::Apt,
        Arc::new(AptInstaller::with_runner(runner)),
    );
    map.insert(
        InstallerKind::Uv,
        Arc::new(UvInstaller::with_fetcher(Arc::clone(&fetcher))),
    );
    map.insert(
        InstallerKind::Go,
        Arc::new(GoInstaller::with_deps(go_toolchain, Arc::clone(&fetcher))),
    );
    map.insert(InstallerKind::Url, Arc::new(UrlInstaller::new(fetcher)));
    map
}
