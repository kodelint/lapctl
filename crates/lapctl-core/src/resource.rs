//! Core resource, plan, action, and execution report contracts.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ctx::Ctx;
use crate::error::CoreResult;
use crate::installer::InstallerKind;

/// Stable identifier for a managed resource (for example `pkg:cargo:ripgrep` or `file:~/.zshrc`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ResourceId(String);

impl ResourceId {
    /// Construct a resource ID from a raw string.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Build a toolchain resource ID (`toolchain:<name>`).
    pub fn toolchain(name: &str) -> Self {
        Self(format!("toolchain:{name}"))
    }

    /// Build a package resource ID (`pkg:<installer>:<name>`).
    pub fn pkg(installer: InstallerKind, name: &str) -> Self {
        Self(format!("pkg:{installer}:{name}"))
    }

    /// Build a file resource ID (`file:<path>`).
    pub fn file(path: &str) -> Self {
        Self(format!("file:{path}"))
    }

    /// Build a macOS plist resource ID (`plist:<domain>`).
    pub fn plist(domain: &str) -> Self {
        Self(format!("plist:{domain}"))
    }

    /// Build an app resource ID (`app:<name>`).
    pub fn app(name: &str) -> Self {
        Self(format!("app:{name}"))
    }

    /// Build a required secret key ID (`secret:<KEY>`).
    pub fn secret(key: &str) -> Self {
        Self(format!("secret:{key}"))
    }

    /// Build a required secret file ID (`secret_file:<path>`).
    pub fn secret_file(path: &str) -> Self {
        Self(format!("secret_file:{path}"))
    }

    /// Build a shell loader hook ID (`shell_hook:<shell>`).
    pub fn shell_hook(shell: &str) -> Self {
        Self(format!("shell_hook:{shell}"))
    }

    /// Build a post-install hook ID (`hook:<name>`).
    pub fn hook(name: &str) -> Self {
        Self(format!("hook:{name}"))
    }

    /// Borrow the underlying identifier string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ResourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for ResourceId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for ResourceId {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

/// High-level category of a managed resource, used for grouping plan output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    /// Language toolchain (`rust`, `go`, `python`).
    Toolchain,
    /// Package installed through an installer backend.
    Package,
    /// Managed dotfile.
    Dotfile,
    /// Managed desktop or CLI application config file.
    AppConfig,
    /// Managed macOS preferences plist domain.
    Plist,
    /// Application grouping resource.
    App,
    /// Required secret key check.
    Secret,
    /// Required unmanaged secret file check.
    SecretFile,
    /// Managed shell rc loader block.
    ShellHook,
    /// Guarded post-install hook.
    PostInstallHook,
}

impl ResourceKind {
    /// Human-readable group heading used in `lapctl plan`.
    pub fn group_heading(self) -> &'static str {
        match self {
            Self::Toolchain => "Toolchains",
            Self::Package => "Packages",
            Self::Dotfile => "Dotfiles",
            Self::AppConfig | Self::Plist | Self::App => "Apps",
            Self::Secret | Self::SecretFile | Self::ShellHook => "Secrets",
            Self::PostInstallHook => "Hooks",
        }
    }
}

impl fmt::Display for ResourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Toolchain => "toolchain",
            Self::Package => "package",
            Self::Dotfile => "dotfile",
            Self::AppConfig => "app_config",
            Self::Plist => "plist",
            Self::App => "app",
            Self::Secret => "secret",
            Self::SecretFile => "secret_file",
            Self::ShellHook => "shell_hook",
            Self::PostInstallHook => "post_install_hook",
        };
        f.write_str(label)
    }
}

/// Snapshot of a resource's observed state on the live machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedResource {
    /// Stable resource identifier.
    pub id: ResourceId,
    /// Resource category.
    pub kind: ResourceKind,
    /// Whether the resource is currently present on the machine.
    pub exists: bool,
    /// Observed version string, if applicable.
    pub version: Option<String>,
    /// Observed SHA256 content hash, if applicable.
    pub content_hash: Option<String>,
    /// Observed Unix permission bits, if applicable.
    pub mode: Option<u32>,
    /// Additional non-secret metadata gathered during observation.
    pub details: BTreeMap<String, String>,
}

impl ObservedResource {
    /// Construct an observation representing a missing resource.
    pub fn missing(id: ResourceId, kind: ResourceKind) -> Self {
        Self {
            id,
            kind,
            exists: false,
            version: None,
            content_hash: None,
            mode: None,
            details: BTreeMap::new(),
        }
    }

    /// Construct an observation representing an existing resource.
    pub fn present(id: ResourceId, kind: ResourceKind) -> Self {
        Self {
            id,
            kind,
            exists: true,
            version: None,
            content_hash: None,
            mode: None,
            details: BTreeMap::new(),
        }
    }
}

/// Kind of planned operation for a resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    /// Install or create a missing resource (`+`).
    Install,
    /// Upgrade, re-render, relink, or update an existing resource (`~`).
    Update,
    /// Remove an owned resource (`-`).
    Remove,
    /// Drift, missing secret, or manual decision needed (`!`).
    NeedsAttention,
    /// Non-blocking warning (for example brew version drift without `--strict`).
    Warn,
}

impl ActionKind {
    /// Return the single-character ASCII symbol for this action kind.
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Install => "+",
            Self::Update => "~",
            Self::Remove => "-",
            Self::NeedsAttention | Self::Warn => "!",
        }
    }

    /// Return true if `lapctl apply` should execute this action.
    pub fn is_executable(self) -> bool {
        matches!(self, Self::Install | Self::Update | Self::Remove)
    }
}

/// A single planned change produced by comparing desired state against observed state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedAction {
    /// Resource identifier.
    pub id: ResourceId,
    /// Resource category.
    pub kind: ResourceKind,
    /// Type of action.
    pub action: ActionKind,
    /// Short single-line summary shown next to the resource ID.
    pub summary: String,
    /// Optional multi-line detail (for example a unified diff for a dotfile).
    pub detail: Option<String>,
    /// Optional next command the user should run to resolve an issue.
    pub remediation: Option<String>,
    /// True if this action deletes or force-overwrites user data.
    pub destructive: bool,
    /// True if executing this action requires `sudo`.
    pub needs_sudo: bool,
    /// IDs of resources that must execute before this one.
    pub dependencies: Vec<ResourceId>,
}

/// Summary counts for a [`Plan`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanCounts {
    /// Resources to install or create.
    pub to_install: usize,
    /// Resources to update or change.
    pub to_change: usize,
    /// Resources to remove.
    pub to_remove: usize,
    /// Items needing user action (drift, missing secrets).
    pub needs_attention: usize,
    /// Non-blocking warnings.
    pub warnings: usize,
}

/// Complete ordered plan produced by the engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// Actions ordered according to the dependency graph.
    pub actions: Vec<PlannedAction>,
    /// All observed resources from this run.
    pub observed: Vec<ObservedResource>,
    /// Total resources observed.
    pub observed_count: usize,
    /// Observation wall-clock duration in milliseconds.
    pub duration_ms: u64,
}

impl Plan {
    /// Return true if there are no actions, no attention items, and no warnings.
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }

    /// Return true if at least one executable action is planned.
    pub fn has_executable_actions(&self) -> bool {
        self.actions.iter().any(|a| a.action.is_executable())
    }

    /// Return true if at least one item needs user attention.
    pub fn has_attention_items(&self) -> bool {
        self.actions
            .iter()
            .any(|a| a.action == ActionKind::NeedsAttention)
    }

    /// Return counts grouped by action kind.
    pub fn counts(&self) -> PlanCounts {
        let mut counts = PlanCounts::default();
        for action in &self.actions {
            match action.action {
                ActionKind::Install => counts.to_install += 1,
                ActionKind::Update => counts.to_change += 1,
                ActionKind::Remove => counts.to_remove += 1,
                ActionKind::NeedsAttention => counts.needs_attention += 1,
                ActionKind::Warn => counts.warnings += 1,
            }
        }
        counts
    }

    /// Return a filtered copy of this plan matching `--only` and `--skip` resource ID filters.
    pub fn filter(&self, only: &[String], skip: &[String]) -> Self {
        let actions = self
            .actions
            .iter()
            .filter(|a| {
                let id = a.id.as_str();
                let included = only.is_empty() || only.iter().any(|f| f == id);
                let excluded = skip.iter().any(|f| f == id);
                included && !excluded
            })
            .cloned()
            .collect();
        Self {
            actions,
            observed: self.observed.clone(),
            observed_count: self.observed_count,
            duration_ms: self.duration_ms,
        }
    }
}

/// Successful execution outcome for a single resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyOutcome {
    /// Resource identifier.
    pub id: ResourceId,
    /// Whether the machine was modified.
    pub changed: bool,
    /// Installed or applied version, if applicable.
    pub version: Option<String>,
    /// Last-written content SHA256 hash, if applicable.
    pub content_hash: Option<String>,
    /// Backup path created before modifying an existing file, if any.
    pub backup_path: Option<PathBuf>,
    /// Short human-readable completion message.
    pub message: String,
}

/// Per-resource outcome recorded during `lapctl apply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ResourceResult {
    /// Action executed cleanly.
    Applied(ApplyOutcome),
    /// Action was skipped (for example local drift without `--force`).
    Skipped {
        /// Resource identifier.
        id: ResourceId,
        /// Reason the action was skipped.
        reason: String,
    },
    /// Action failed with an error.
    Failed {
        /// Resource identifier.
        id: ResourceId,
        /// Error description.
        error: String,
    },
}

/// Aggregated report returned by [`crate::Engine::apply`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyReport {
    /// Ordered per-resource results.
    pub results: Vec<ResourceResult>,
}

impl ApplyReport {
    /// Count of successfully applied resources.
    pub fn succeeded(&self) -> usize {
        self.results
            .iter()
            .filter(|r| matches!(r, ResourceResult::Applied(_)))
            .count()
    }

    /// Count of skipped resources.
    pub fn skipped(&self) -> usize {
        self.results
            .iter()
            .filter(|r| matches!(r, ResourceResult::Skipped { .. }))
            .count()
    }

    /// Count of failed resources.
    pub fn failed(&self) -> usize {
        self.results
            .iter()
            .filter(|r| matches!(r, ResourceResult::Failed { .. }))
            .count()
    }

    /// Return true if any resource failed.
    pub fn has_failures(&self) -> bool {
        self.failed() > 0
    }
}

/// Unified resource contract implemented by every managed item in `lapctl`.
pub trait Resource: Send + Sync {
    /// Return this resource's stable ID.
    fn id(&self) -> &ResourceId;

    /// Return this resource's category.
    fn kind(&self) -> ResourceKind;

    /// Return IDs of resources that must be applied before this one.
    fn dependencies(&self) -> Vec<ResourceId> {
        Vec::new()
    }

    /// Probe the real machine and return what is currently observed.
    fn observe(&self, ctx: &Ctx) -> CoreResult<ObservedResource>;

    /// Compare desired state with observed state and return an action if change is needed.
    fn plan(&self, observed: &ObservedResource, ctx: &Ctx) -> CoreResult<Option<PlannedAction>>;

    /// Apply a planned action to the machine.
    fn apply(&self, action: &PlannedAction, ctx: &Ctx) -> CoreResult<ApplyOutcome>;

    /// Remove this resource during explicit `lapctl prune`.
    fn remove(&self, ctx: &Ctx) -> CoreResult<()>;
}
