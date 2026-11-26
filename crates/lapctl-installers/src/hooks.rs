//! Guarded post-install hooks (`creates` or `unless`) for idempotent post-install steps.

use lapctl_core::{
    ActionKind, ApplyOutcome, CommandSpec, CoreError, CoreResult, Ctx, ObservedResource,
    PlannedAction, Resource, ResourceId, ResourceKind,
};

/// Post-install hook guarded by either a `creates` path or an `unless` check command.
#[derive(Debug, Clone)]
pub struct PostInstallHookResource {
    id: ResourceId,
    command: String,
    creates: Option<String>,
    unless: Option<String>,
    dependencies: Vec<ResourceId>,
}

impl PostInstallHookResource {
    /// Construct a new guarded post-install hook resource.
    pub fn new(
        name: &str,
        command: impl Into<String>,
        creates: Option<String>,
        unless: Option<String>,
        dependencies: Vec<ResourceId>,
    ) -> Self {
        Self {
            id: ResourceId::hook(name),
            command: command.into(),
            creates,
            unless,
            dependencies,
        }
    }
}

impl Resource for PostInstallHookResource {
    fn id(&self) -> &ResourceId {
        &self.id
    }

    fn kind(&self) -> ResourceKind {
        ResourceKind::PostInstallHook
    }

    fn dependencies(&self) -> Vec<ResourceId> {
        self.dependencies.clone()
    }

    fn observe(&self, ctx: &Ctx) -> CoreResult<ObservedResource> {
        let satisfied_by_creates = self.creates.as_deref().is_some_and(|raw| {
            let expanded = ctx.fs.expand_tilde(raw);
            ctx.fs.exists(&expanded)
        });

        let satisfied_by_unless = self.unless.as_deref().is_some_and(|check| {
            let cmd = CommandSpec::new("sh").args(["-c", check]);
            ctx.runner.run(&cmd).is_ok_and(|out| out.success())
        });

        if satisfied_by_creates || satisfied_by_unless {
            Ok(ObservedResource::present(
                self.id.clone(),
                ResourceKind::PostInstallHook,
            ))
        } else {
            Ok(ObservedResource::missing(
                self.id.clone(),
                ResourceKind::PostInstallHook,
            ))
        }
    }

    fn plan(&self, observed: &ObservedResource, _ctx: &Ctx) -> CoreResult<Option<PlannedAction>> {
        if observed.exists {
            return Ok(None);
        }
        Ok(Some(PlannedAction {
            id: self.id.clone(),
            kind: ResourceKind::PostInstallHook,
            action: ActionKind::Install,
            summary: format!("run `{}`", self.command),
            detail: None,
            remediation: None,
            destructive: false,
            needs_sudo: false,
            dependencies: self.dependencies.clone(),
        }))
    }

    fn apply(&self, _action: &PlannedAction, ctx: &Ctx) -> CoreResult<ApplyOutcome> {
        let cmd = CommandSpec::new("sh").args(["-c", &self.command]);
        let out = ctx.runner.run(&cmd)?;
        if !out.success() {
            return Err(CoreError::CommandFailed {
                program: cmd.program,
                code: out.status_code,
                stderr: out.stderr_str(),
            });
        }
        Ok(ApplyOutcome {
            id: self.id.clone(),
            changed: true,
            version: None,
            content_hash: None,
            backup_path: None,
            message: format!("ran hook {}", self.id),
        })
    }

    fn remove(&self, _ctx: &Ctx) -> CoreResult<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use lapctl_core::{CommandOutput, FakeCommandRunner, Fs, LocalFs};

    use super::*;

    #[test]
    fn creates_guard_makes_hook_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let fs = Arc::new(LocalFs::new(tmp.path()));
        let runner = Arc::new(FakeCommandRunner::new());
        runner.on_exact("sh", &["-c", "bat cache --build"], CommandOutput::ok(""));

        let ctx = Ctx::new(tmp.path(), Arc::clone(&runner) as _, Arc::clone(&fs) as _);
        let hook = PostInstallHookResource::new(
            "bat-cache",
            "bat cache --build",
            Some("~/.cache/bat/themes.bin".into()),
            None,
            vec![],
        );

        let obs1 = hook.observe(&ctx).unwrap();
        assert!(!obs1.exists);
        let action = hook.plan(&obs1, &ctx).unwrap().unwrap();
        hook.apply(&action, &ctx).unwrap();

        fs.write(&fs.expand_tilde("~/.cache/bat/themes.bin"), b"ok")
            .unwrap();
        let obs2 = hook.observe(&ctx).unwrap();
        assert!(obs2.exists);
        assert!(hook.plan(&obs2, &ctx).unwrap().is_none());
    }
}
