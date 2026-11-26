//! Managed shell loader block and secret-check resources.

use lapctl_config::{SecretFileConfig, ShellKind};
use lapctl_core::{
    ActionKind, ApplyOutcome, CoreResult, Ctx, ObservedResource, PlannedAction, Resource,
    ResourceId, ResourceKind, sha256_bytes,
};

use crate::parser::SecretStore;

/// Opening marker for the managed shell secrets loader block.
pub const MARKER_START: &str = "# >>> lapctl secrets (managed, do not edit) >>>";
/// Closing marker for the managed shell secrets loader block.
pub const MARKER_END: &str = "# <<< lapctl secrets <<<";

/// Render the idempotent shell loader snippet for `shell`.
pub fn render_shell_block(shell: ShellKind) -> String {
    let name = shell.as_str();
    format!(
        "{MARKER_START}\nif command -v lapctl >/dev/null 2>&1; then\n  eval \"$(lapctl secrets env --shell {name})\"\nfi\n{MARKER_END}\n"
    )
}

/// Insert or update the managed secrets loader block inside an rc file's content.
pub fn upsert_shell_block(existing: &str, shell: ShellKind) -> String {
    let block = render_shell_block(shell);
    if let Some(start) = existing.find(MARKER_START)
        && let Some(end_rel) = existing[start..].find(MARKER_END)
    {
        let end = start + end_rel + MARKER_END.len();
        let after = existing[end..]
            .strip_prefix('\n')
            .unwrap_or(&existing[end..]);
        let mut out = String::with_capacity(existing.len() + block.len());
        out.push_str(&existing[..start]);
        out.push_str(&block);
        out.push_str(after);
        return out;
    }

    let mut out = existing.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(&block);
    out
}

/// Resource managing the shell rc loader hook for `zsh` or `bash`.
#[derive(Debug, Clone)]
pub struct ShellHookResource {
    id: ResourceId,
    shell: ShellKind,
    dependencies: Vec<ResourceId>,
}

impl ShellHookResource {
    /// Construct a [`ShellHookResource`] for `shell`.
    pub fn new(shell: ShellKind, dependencies: Vec<ResourceId>) -> Self {
        Self {
            id: ResourceId::shell_hook(shell.as_str()),
            shell,
            dependencies,
        }
    }

    /// Return the rc file paths managed for this shell (on macOS bash updates both `.bashrc` and `.bash_profile`).
    pub fn target_paths(&self, is_macos: bool) -> Vec<&'static str> {
        match self.shell {
            ShellKind::Zsh => vec!["~/.zshrc"],
            ShellKind::Bash if is_macos => vec!["~/.bashrc", "~/.bash_profile"],
            ShellKind::Bash => vec!["~/.bashrc"],
        }
    }
}

impl Resource for ShellHookResource {
    fn id(&self) -> &ResourceId {
        &self.id
    }

    fn kind(&self) -> ResourceKind {
        ResourceKind::ShellHook
    }

    fn dependencies(&self) -> Vec<ResourceId> {
        self.dependencies.clone()
    }

    fn observe(&self, ctx: &Ctx) -> CoreResult<ObservedResource> {
        let block = render_shell_block(self.shell);
        let paths = self.target_paths(ctx.platform.is_macos());
        let mut all_present = true;
        for raw in &paths {
            let p = ctx.fs.expand_tilde(raw);
            let content = ctx.fs.read_to_string(&p).unwrap_or_default();
            if !content.contains(&block) {
                all_present = false;
                break;
            }
        }

        if all_present {
            let mut obs = ObservedResource::present(self.id.clone(), ResourceKind::ShellHook);
            obs.content_hash = Some(sha256_bytes(block.as_bytes()));
            Ok(obs)
        } else {
            Ok(ObservedResource::missing(
                self.id.clone(),
                ResourceKind::ShellHook,
            ))
        }
    }

    fn plan(&self, observed: &ObservedResource, ctx: &Ctx) -> CoreResult<Option<PlannedAction>> {
        if observed.exists {
            return Ok(None);
        }
        let targets = self.target_paths(ctx.platform.is_macos()).join(", ");
        Ok(Some(PlannedAction {
            id: self.id.clone(),
            kind: ResourceKind::ShellHook,
            action: ActionKind::Update,
            summary: format!("ensure secrets loader block in {targets}"),
            detail: None,
            remediation: None,
            destructive: false,
            needs_sudo: false,
            dependencies: self.dependencies.clone(),
        }))
    }

    fn apply(&self, _action: &PlannedAction, ctx: &Ctx) -> CoreResult<ApplyOutcome> {
        let paths = self.target_paths(ctx.platform.is_macos());
        for raw in &paths {
            let p = ctx.fs.expand_tilde(raw);
            let existing = if ctx.fs.exists(&p) {
                ctx.fs.read_to_string(&p)?
            } else {
                String::new()
            };
            let updated = upsert_shell_block(&existing, self.shell);
            ctx.fs.write(&p, updated.as_bytes())?;
        }

        let block = render_shell_block(self.shell);
        Ok(ApplyOutcome {
            id: self.id.clone(),
            changed: true,
            version: None,
            content_hash: Some(sha256_bytes(block.as_bytes())),
            backup_path: None,
            message: format!("updated shell hook for {}", self.shell.as_str()),
        })
    }

    fn remove(&self, _ctx: &Ctx) -> CoreResult<()> {
        Ok(())
    }
}

/// Resource checking that a required secret key exists in the local mode-`0600` secrets file.
///
/// Never reads or stores secret values in observations, plans, or state.
#[derive(Debug, Clone)]
pub struct SecretKeyResource {
    id: ResourceId,
    key: String,
    secrets_file: String,
}

impl SecretKeyResource {
    /// Construct a [`SecretKeyResource`] for `key` inside `secrets_file`.
    pub fn new(key: impl Into<String>, secrets_file: impl Into<String>) -> Self {
        let key = key.into();
        let id = ResourceId::secret(&key);
        Self {
            id,
            key,
            secrets_file: secrets_file.into(),
        }
    }
}

impl Resource for SecretKeyResource {
    fn id(&self) -> &ResourceId {
        &self.id
    }

    fn kind(&self) -> ResourceKind {
        ResourceKind::Secret
    }

    fn observe(&self, ctx: &Ctx) -> CoreResult<ObservedResource> {
        let path = ctx.fs.expand_tilde(&self.secrets_file);
        if !ctx.fs.exists(&path) {
            return Ok(ObservedResource::missing(
                self.id.clone(),
                ResourceKind::Secret,
            ));
        }

        let mode = ctx.fs.permissions(&path).ok();
        let store = SecretStore::load(ctx.fs.as_ref(), &path)?;
        if !store.contains(&self.key) {
            let mut obs = ObservedResource::missing(self.id.clone(), ResourceKind::Secret);
            obs.mode = mode;
            return Ok(obs);
        }

        let mut obs = ObservedResource::present(self.id.clone(), ResourceKind::Secret);
        obs.mode = mode;
        Ok(obs)
    }

    fn plan(&self, observed: &ObservedResource, _ctx: &Ctx) -> CoreResult<Option<PlannedAction>> {
        if !observed.exists {
            return Ok(Some(PlannedAction {
                id: self.id.clone(),
                kind: ResourceKind::Secret,
                action: ActionKind::NeedsAttention,
                summary: "missing".into(),
                detail: None,
                remediation: Some(format!("lapctl secrets set {}", self.key)),
                destructive: false,
                needs_sudo: false,
                dependencies: Vec::new(),
            }));
        }

        if let Some(mode) = observed.mode
            && mode != 0o600
        {
            return Ok(Some(PlannedAction {
                id: self.id.clone(),
                kind: ResourceKind::Secret,
                action: ActionKind::NeedsAttention,
                summary: format!("secrets file has mode {mode:04o}, expected 0600"),
                detail: None,
                remediation: Some(format!("chmod 0600 {}", self.secrets_file)),
                destructive: false,
                needs_sudo: false,
                dependencies: Vec::new(),
            }));
        }

        Ok(None)
    }

    fn apply(&self, _action: &PlannedAction, _ctx: &Ctx) -> CoreResult<ApplyOutcome> {
        Ok(ApplyOutcome {
            id: self.id.clone(),
            changed: false,
            version: None,
            content_hash: None,
            backup_path: None,
            message: "secret values must be set via `lapctl secrets set`".into(),
        })
    }

    fn remove(&self, _ctx: &Ctx) -> CoreResult<()> {
        Ok(())
    }
}

/// Resource verifying that an unmanaged secret file exists with the expected mode.
#[derive(Debug, Clone)]
pub struct SecretFileResource {
    id: ResourceId,
    config: SecretFileConfig,
}

impl SecretFileResource {
    /// Construct a [`SecretFileResource`] from config.
    pub fn new(config: SecretFileConfig) -> Self {
        let id = ResourceId::secret_file(&config.path);
        Self { id, config }
    }

    fn expected_mode(&self) -> u32 {
        let trimmed = self.config.mode.trim().trim_start_matches("0o");
        u32::from_str_radix(trimmed, 8).unwrap_or(0o600)
    }
}

impl Resource for SecretFileResource {
    fn id(&self) -> &ResourceId {
        &self.id
    }

    fn kind(&self) -> ResourceKind {
        ResourceKind::SecretFile
    }

    fn observe(&self, ctx: &Ctx) -> CoreResult<ObservedResource> {
        let path = ctx.fs.expand_tilde(&self.config.path);
        if !ctx.fs.exists(&path) {
            return Ok(ObservedResource::missing(
                self.id.clone(),
                ResourceKind::SecretFile,
            ));
        }
        let mut obs = ObservedResource::present(self.id.clone(), ResourceKind::SecretFile);
        obs.mode = ctx.fs.permissions(&path).ok();
        Ok(obs)
    }

    fn plan(&self, observed: &ObservedResource, _ctx: &Ctx) -> CoreResult<Option<PlannedAction>> {
        let expected = self.expected_mode();
        if !observed.exists {
            return Ok(Some(PlannedAction {
                id: self.id.clone(),
                kind: ResourceKind::SecretFile,
                action: ActionKind::NeedsAttention,
                summary: format!("missing secret file {}", self.config.path),
                detail: None,
                remediation: Some(format!(
                    "copy {} onto this machine and run `chmod {expected:04o} {}`",
                    self.config.path, self.config.path
                )),
                destructive: false,
                needs_sudo: false,
                dependencies: Vec::new(),
            }));
        }

        if let Some(mode) = observed.mode
            && mode != expected
        {
            return Ok(Some(PlannedAction {
                id: self.id.clone(),
                kind: ResourceKind::SecretFile,
                action: ActionKind::NeedsAttention,
                summary: format!("mode {mode:04o}, expected {expected:04o}"),
                detail: None,
                remediation: Some(format!("chmod {expected:04o} {}", self.config.path)),
                destructive: false,
                needs_sudo: false,
                dependencies: Vec::new(),
            }));
        }

        Ok(None)
    }

    fn apply(&self, _action: &PlannedAction, _ctx: &Ctx) -> CoreResult<ApplyOutcome> {
        Ok(ApplyOutcome {
            id: self.id.clone(),
            changed: false,
            version: None,
            content_hash: None,
            backup_path: None,
            message: "secret files are verified only, never managed in git".into(),
        })
    }

    fn remove(&self, _ctx: &Ctx) -> CoreResult<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use lapctl_core::{FakeCommandRunner, Fs, LocalFs, Platform};

    use super::*;

    #[test]
    fn shell_hook_is_idempotent_and_updates_bash_profile_on_macos() {
        let tmp = tempfile::tempdir().unwrap();
        let fs = Arc::new(LocalFs::new(tmp.path()));
        let mut ctx = Ctx::new(
            tmp.path(),
            Arc::new(FakeCommandRunner::new()),
            Arc::clone(&fs) as _,
        );
        ctx.platform = Platform::new(Platform::AARCH64_APPLE_DARWIN);

        let hook = ShellHookResource::new(ShellKind::Bash, vec![]);
        let obs1 = hook.observe(&ctx).unwrap();
        assert!(!obs1.exists);
        let act1 = hook.plan(&obs1, &ctx).unwrap().unwrap();
        hook.apply(&act1, &ctx).unwrap();

        assert!(fs.exists(&fs.expand_tilde("~/.bashrc")));
        assert!(fs.exists(&fs.expand_tilde("~/.bash_profile")));

        let obs2 = hook.observe(&ctx).unwrap();
        assert!(obs2.exists);
        assert!(hook.plan(&obs2, &ctx).unwrap().is_none());
    }
}
