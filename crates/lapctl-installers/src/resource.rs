//! Batched installer observation cache and [`PackageResource`] adapter for `lapctl-core`.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use lapctl_core::{
    ActionKind, ApplyOutcome, CoreResult, Ctx, Installer, InstallerKind, LockedPackage,
    ObservedPackage, ObservedResource, PlannedAction, Resource, ResourceId, ResourceKind,
};

type ObserveSlot = Arc<OnceLock<Result<Vec<ObservedPackage>, String>>>;

/// Caches one batched [`Installer::observe`] call per [`InstallerKind`] for the lifetime of a run.
///
/// This guarantees each package manager is probed at most once even when dozens of packages share it.
#[derive(Default)]
pub struct BatchObserver {
    slots: BTreeMap<InstallerKind, ObserveSlot>,
}

impl std::fmt::Debug for BatchObserver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BatchObserver").finish_non_exhaustive()
    }
}

impl BatchObserver {
    /// Create a fresh [`BatchObserver`] with slots for every installer kind.
    pub fn new() -> Self {
        let mut slots = BTreeMap::new();
        for kind in [
            InstallerKind::Cargo,
            InstallerKind::Brew,
            InstallerKind::Apt,
            InstallerKind::Uv,
            InstallerKind::Go,
            InstallerKind::Url,
        ] {
            slots.insert(kind, Arc::new(OnceLock::new()));
        }
        Self { slots }
    }

    /// Observe (or reuse cached observation for) all packages managed by `installer`.
    pub fn observe(
        &self,
        installer: &dyn Installer,
        ctx: &Ctx,
    ) -> CoreResult<Vec<ObservedPackage>> {
        let Some(slot) = self.slots.get(&installer.kind()) else {
            return installer.observe(ctx);
        };
        let result = slot.get_or_init(|| installer.observe(ctx).map_err(|e| e.to_string()));
        match result {
            Ok(list) => Ok(list.clone()),
            Err(msg) => Err(lapctl_core::CoreError::Other(msg.clone())),
        }
    }
}

/// Resource wrapper adapting a [`LockedPackage`] and [`Installer`] to [`Resource`].
pub struct PackageResource {
    locked: LockedPackage,
    installer: Arc<dyn Installer>,
    batch: Arc<BatchObserver>,
    dependencies: Vec<ResourceId>,
}

impl std::fmt::Debug for PackageResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackageResource")
            .field("id", &self.locked.id)
            .finish_non_exhaustive()
    }
}

impl PackageResource {
    /// Construct a [`PackageResource`] with automatic toolchain dependencies.
    pub fn new(
        locked: LockedPackage,
        installer: Arc<dyn Installer>,
        batch: Arc<BatchObserver>,
        available_toolchains: &[ResourceId],
    ) -> Self {
        let mut dependencies = Vec::new();
        let needed_tc = match locked.installer {
            InstallerKind::Cargo => Some(ResourceId::toolchain("rust")),
            InstallerKind::Go => Some(ResourceId::toolchain("go")),
            InstallerKind::Uv => Some(ResourceId::toolchain("python")),
            InstallerKind::Brew | InstallerKind::Apt | InstallerKind::Url => None,
        };
        if let Some(tc) = needed_tc
            && available_toolchains.contains(&tc)
        {
            dependencies.push(tc);
        }
        Self {
            locked,
            installer,
            batch,
            dependencies,
        }
    }

    fn plan_git_cargo(&self, observed: &ObservedResource) -> Option<PlannedAction> {
        let locked_sha = self.locked.sha256.as_deref()?;
        if observed
            .content_hash
            .as_deref()
            .is_some_and(|obs| obs.starts_with(locked_sha))
        {
            return None;
        }
        let from = observed
            .content_hash
            .as_deref()
            .map(|s| &s[..s.len().min(8)])
            .or(observed.version.as_deref())
            .unwrap_or("unknown");
        Some(PlannedAction {
            id: self.locked.id.clone(),
            kind: ResourceKind::Package,
            action: ActionKind::Update,
            summary: format!("{from} -> {locked_sha}"),
            detail: None,
            remediation: None,
            destructive: false,
            needs_sudo: self.locked.needs_sudo,
            dependencies: self.dependencies.clone(),
        })
    }
}

impl Resource for PackageResource {
    fn id(&self) -> &ResourceId {
        &self.locked.id
    }

    fn kind(&self) -> ResourceKind {
        ResourceKind::Package
    }

    fn dependencies(&self) -> Vec<ResourceId> {
        self.dependencies.clone()
    }

    fn observe(&self, ctx: &Ctx) -> CoreResult<ObservedResource> {
        let all = self.batch.observe(self.installer.as_ref(), ctx)?;
        let found = all.into_iter().find(|p| p.id == self.locked.id);
        match found {
            Some(pkg) => {
                let mut obs =
                    ObservedResource::present(self.locked.id.clone(), ResourceKind::Package);
                obs.version = pkg.version;
                obs.content_hash = pkg.sha256;
                if let Some(path) = pkg.path {
                    obs.details
                        .insert("path".into(), path.display().to_string());
                }
                if pkg.cask {
                    obs.details.insert("cask".into(), "true".into());
                }
                Ok(obs)
            }
            None => Ok(ObservedResource::missing(
                self.locked.id.clone(),
                ResourceKind::Package,
            )),
        }
    }

    fn plan(&self, observed: &ObservedResource, ctx: &Ctx) -> CoreResult<Option<PlannedAction>> {
        if !observed.exists {
            return Ok(Some(PlannedAction {
                id: self.locked.id.clone(),
                kind: ResourceKind::Package,
                action: ActionKind::Install,
                summary: self.locked.version.clone(),
                detail: None,
                remediation: None,
                destructive: false,
                needs_sudo: self.locked.needs_sudo,
                dependencies: self.dependencies.clone(),
            }));
        }

        // URL packages compare artifact SHA256 first (strongest guarantee).
        // For pre-existing macOS `.app` bundles without a receipt yet, accept a matching Info.plist version.
        if self.locked.installer == InstallerKind::Url {
            let is_matching_existing_app = observed.content_hash.is_none()
                && observed.version.as_deref() == Some(self.locked.version.as_str())
                && observed.details.get("path").is_some_and(|p| {
                    std::path::Path::new(p)
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("app"))
                });
            if is_matching_existing_app {
                return Ok(None);
            }
            if self.locked.sha256.is_some() && observed.content_hash != self.locked.sha256 {
                let from = observed.version.as_deref().unwrap_or("unknown");
                return Ok(Some(PlannedAction {
                    id: self.locked.id.clone(),
                    kind: ResourceKind::Package,
                    action: ActionKind::Update,
                    summary: format!("{from} -> {}", self.locked.version),
                    detail: None,
                    remediation: None,
                    destructive: false,
                    needs_sudo: self.locked.needs_sudo,
                    dependencies: self.dependencies.clone(),
                }));
            }
            return Ok(None);
        }

        // Compare versions for brew, cargo, uv, go.
        // For git-based Cargo crates, compare the locked commit SHA when available.
        if self.locked.git.is_some() {
            if self.locked.sha256.is_some() {
                return Ok(self.plan_git_cargo(observed));
            }
            if self.locked.version == "git" {
                return Ok(None);
            }
        }
        let obs_ver = observed.version.as_deref().unwrap_or("");
        if !obs_ver.is_empty() && obs_ver != self.locked.version {
            if matches!(
                self.locked.installer,
                InstallerKind::Brew | InstallerKind::Apt
            ) {
                let kind = self.locked.installer;
                if ctx.strict {
                    return Ok(Some(PlannedAction {
                        id: self.locked.id.clone(),
                        kind: ResourceKind::Package,
                        action: ActionKind::NeedsAttention,
                        summary: format!(
                            "{kind} version mismatch: installed {obs_ver}, locked {}",
                            self.locked.version
                        ),
                        detail: None,
                        remediation: Some(format!("lapctl lock --upgrade {}", self.locked.id)),
                        destructive: false,
                        needs_sudo: false,
                        dependencies: self.dependencies.clone(),
                    }));
                }
                return Ok(Some(PlannedAction {
                    id: self.locked.id.clone(),
                    kind: ResourceKind::Package,
                    action: ActionKind::Warn,
                    summary: format!(
                        "{obs_ver} != {} ({kind} drift; use --strict to fail)",
                        self.locked.version
                    ),
                    detail: None,
                    remediation: None,
                    destructive: false,
                    needs_sudo: false,
                    dependencies: self.dependencies.clone(),
                }));
            }

            return Ok(Some(PlannedAction {
                id: self.locked.id.clone(),
                kind: ResourceKind::Package,
                action: ActionKind::Update,
                summary: format!("{obs_ver} -> {}", self.locked.version),
                detail: None,
                remediation: None,
                destructive: false,
                needs_sudo: self.locked.needs_sudo,
                dependencies: self.dependencies.clone(),
            }));
        }

        Ok(None)
    }

    fn apply(&self, action: &PlannedAction, ctx: &Ctx) -> CoreResult<ApplyOutcome> {
        self.installer.preflight(ctx)?;
        if action.action == ActionKind::Update {
            self.installer.upgrade(&self.locked, ctx)?;
        } else {
            self.installer.install(&self.locked, ctx)?;
        }
        Ok(ApplyOutcome {
            id: self.locked.id.clone(),
            changed: true,
            version: Some(self.locked.version.clone()),
            content_hash: self.locked.sha256.clone(),
            backup_path: None,
            message: format!("installed {} {}", self.locked.name, self.locked.version),
        })
    }

    fn remove(&self, ctx: &Ctx) -> CoreResult<()> {
        let obs = ObservedPackage {
            id: self.locked.id.clone(),
            name: self.locked.name.clone(),
            installer: self.locked.installer,
            version: Some(self.locked.version.clone()),
            sha256: self.locked.sha256.clone(),
            path: None,
            cask: self.locked.cask,
            module: self.locked.module.clone(),
        };
        self.installer.uninstall(&obs, ctx)
    }
}
