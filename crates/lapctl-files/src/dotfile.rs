//! Managed dotfile and app config file resource supporting `link`, `render`, and `copy` modes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use lapctl_config::{DotfileConfig, FileMode};
use lapctl_core::{
    ActionKind, ApplyOutcome, CoreError, CoreResult, Ctx, ObservedResource, PlannedAction,
    Resource, ResourceId, ResourceKind, sha256_bytes, sha256_file,
};
use lapctl_state::backup_file;

use crate::diff::{count_changed_lines, unified_diff};

/// Resource managing a single dotfile or app config file.
#[derive(Debug, Clone)]
pub struct DotfileResource {
    id: ResourceId,
    kind: ResourceKind,
    config: DotfileConfig,
    variables: BTreeMap<String, String>,
    last_written_hash: Option<String>,
    deny_paths: Vec<PathBuf>,
    dependencies: Vec<ResourceId>,
}

impl DotfileResource {
    /// Create a [`DotfileResource`] for either a regular dotfile or an app config file.
    pub fn new(
        config: DotfileConfig,
        kind: ResourceKind,
        variables: BTreeMap<String, String>,
        last_written_hash: Option<String>,
        deny_paths: Vec<PathBuf>,
        dependencies: Vec<ResourceId>,
    ) -> Self {
        let id = ResourceId::file(&config.path);
        Self {
            id,
            kind,
            config,
            variables,
            last_written_hash,
            deny_paths,
            dependencies,
        }
    }

    /// Borrow the underlying [`DotfileConfig`].
    pub fn config(&self) -> &DotfileConfig {
        &self.config
    }

    fn desired_bytes(&self, ctx: &Ctx) -> CoreResult<Vec<u8>> {
        let src_path = ctx.repo_dir.join(&self.config.source);
        match self.config.mode {
            FileMode::Link | FileMode::Copy => ctx.fs.read(&src_path),
            FileMode::Render => {
                let template = ctx.fs.read_to_string(&src_path)?;
                let mut env = minijinja::Environment::new();
                env.add_template(&self.config.source, &template)
                    .map_err(|e| {
                        CoreError::InvalidConfig(format!(
                            "template error in `{}`: {e}",
                            self.config.source
                        ))
                    })?;
                let tmpl = env.get_template(&self.config.source).map_err(|e| {
                    CoreError::InvalidConfig(format!(
                        "template error in `{}`: {e}",
                        self.config.source
                    ))
                })?;
                let mut rendered = tmpl.render(&self.variables).map_err(|e| {
                    CoreError::InvalidConfig(format!(
                        "failed to render `{}`: {e}",
                        self.config.source
                    ))
                })?;
                if template.ends_with('\n') && !rendered.ends_with('\n') {
                    rendered.push('\n');
                }
                Ok(rendered.into_bytes())
            }
        }
    }

    fn check_not_denied(&self, dest: &Path) -> CoreResult<()> {
        for denied in &self.deny_paths {
            if dest == denied {
                return Err(CoreError::SecretPolicyViolation(format!(
                    "path `{}` is on the secret deny-list and cannot be managed as a dotfile",
                    self.config.path
                )));
            }
        }
        Ok(())
    }

    fn desired_permissions(&self) -> CoreResult<Option<u32>> {
        match &self.config.permissions {
            Some(raw) => {
                let trimmed = raw.trim().trim_start_matches("0o");
                u32::from_str_radix(trimmed, 8).map(Some).map_err(|_| {
                    CoreError::InvalidConfig(format!(
                        "invalid octal permissions `{raw}` on `{}`",
                        self.config.path
                    ))
                })
            }
            None => Ok(None),
        }
    }
}

impl Resource for DotfileResource {
    fn id(&self) -> &ResourceId {
        &self.id
    }

    fn kind(&self) -> ResourceKind {
        self.kind
    }

    fn dependencies(&self) -> Vec<ResourceId> {
        self.dependencies.clone()
    }

    fn observe(&self, ctx: &Ctx) -> CoreResult<ObservedResource> {
        let dest = ctx.fs.expand_tilde(&self.config.path);
        if !ctx.fs.exists(&dest) {
            return Ok(ObservedResource::missing(self.id.clone(), self.kind));
        }

        let mut obs = ObservedResource::present(self.id.clone(), self.kind);
        obs.mode = ctx.fs.permissions(&dest).ok();

        if ctx.fs.is_symlink(&dest) {
            obs.details.insert("is_symlink".into(), "true".into());
            if let Ok(target) = ctx.fs.read_link(&dest) {
                obs.details
                    .insert("symlink_target".into(), target.display().to_string());
            }
        }
        if ctx.fs.is_file(&dest) {
            obs.content_hash = sha256_file(ctx.fs.as_ref(), &dest).ok();
        }
        Ok(obs)
    }

    fn plan(&self, observed: &ObservedResource, ctx: &Ctx) -> CoreResult<Option<PlannedAction>> {
        let dest = ctx.fs.expand_tilde(&self.config.path);
        self.check_not_denied(&dest)?;
        let src_path = ctx.repo_dir.join(&self.config.source);

        match self.config.mode {
            FileMode::Link => {
                let desired_target = src_path.display().to_string();
                if !observed.exists {
                    return Ok(Some(PlannedAction {
                        id: self.id.clone(),
                        kind: self.kind,
                        action: ActionKind::Install,
                        summary: format!("link -> {}", self.config.source),
                        detail: None,
                        remediation: None,
                        destructive: false,
                        needs_sudo: false,
                        dependencies: self.dependencies.clone(),
                    }));
                }

                let is_symlink = observed
                    .details
                    .get("is_symlink")
                    .is_some_and(|v| v == "true");
                let current_target = observed.details.get("symlink_target").map(String::as_str);

                if is_symlink && current_target == Some(desired_target.as_str()) {
                    return Ok(None);
                }

                let same_content = !is_symlink
                    && observed.content_hash.is_some()
                    && sha256_file(ctx.fs.as_ref(), &src_path).ok() == observed.content_hash;

                Ok(Some(PlannedAction {
                    id: self.id.clone(),
                    kind: self.kind,
                    action: ActionKind::Update,
                    summary: format!("relink -> {}", self.config.source),
                    detail: None,
                    remediation: None,
                    destructive: !is_symlink && !same_content,
                    needs_sudo: false,
                    dependencies: self.dependencies.clone(),
                }))
            }
            FileMode::Render | FileMode::Copy => {
                let desired = self.desired_bytes(ctx)?;
                let desired_hash = sha256_bytes(&desired);
                let mode_label = match self.config.mode {
                    FileMode::Render => "render",
                    FileMode::Copy => "copy",
                    FileMode::Link => "link",
                };

                if !observed.exists {
                    return Ok(Some(PlannedAction {
                        id: self.id.clone(),
                        kind: self.kind,
                        action: ActionKind::Install,
                        summary: format!("{mode_label} from {}", self.config.source),
                        detail: None,
                        remediation: None,
                        destructive: false,
                        needs_sudo: false,
                        dependencies: self.dependencies.clone(),
                    }));
                }

                if observed.content_hash.as_deref() == Some(desired_hash.as_str()) {
                    return Ok(None);
                }

                let current_text = ctx.fs.read_to_string(&dest).unwrap_or_default();
                let desired_text = String::from_utf8_lossy(&desired);
                let diff = unified_diff(&current_text, &desired_text, Some(24));
                let changed = count_changed_lines(&current_text, &desired_text);

                // Check whether the user edited the destination file locally.
                let edited_locally = match self.last_written_hash.as_deref() {
                    Some(last) => observed.content_hash.as_deref() != Some(last),
                    None => true,
                };

                if edited_locally && !ctx.force {
                    return Ok(Some(PlannedAction {
                        id: self.id.clone(),
                        kind: self.kind,
                        action: ActionKind::NeedsAttention,
                        summary: "edited locally".into(),
                        detail: Some(diff),
                        remediation: Some("lapctl status to resolve".into()),
                        destructive: false,
                        needs_sudo: false,
                        dependencies: self.dependencies.clone(),
                    }));
                }

                Ok(Some(PlannedAction {
                    id: self.id.clone(),
                    kind: self.kind,
                    action: ActionKind::Update,
                    summary: format!("{mode_label}, {changed} lines changed"),
                    detail: Some(diff),
                    remediation: None,
                    destructive: edited_locally && ctx.force,
                    needs_sudo: false,
                    dependencies: self.dependencies.clone(),
                }))
            }
        }
    }

    fn apply(&self, _action: &PlannedAction, ctx: &Ctx) -> CoreResult<ApplyOutcome> {
        let dest = ctx.fs.expand_tilde(&self.config.path);
        self.check_not_denied(&dest)?;
        let src_path = ctx.repo_dir.join(&self.config.source);

        let mut backup_path = None;
        if ctx.fs.exists(&dest) && !ctx.fs.is_symlink(&dest) {
            backup_path = Some(backup_file(
                ctx.fs.as_ref(),
                &ctx.backups_dir(),
                &dest,
                &self.deny_paths,
            )?);
        }

        let content_hash = match self.config.mode {
            FileMode::Link => {
                if ctx.fs.exists(&dest) {
                    ctx.fs.remove_file(&dest)?;
                }
                ctx.fs.symlink(&src_path, &dest)?;
                sha256_file(ctx.fs.as_ref(), &src_path)?
            }
            FileMode::Render | FileMode::Copy => {
                let desired = self.desired_bytes(ctx)?;
                let hash = sha256_bytes(&desired);
                if ctx.fs.is_symlink(&dest) {
                    ctx.fs.remove_file(&dest)?;
                }
                ctx.fs.write(&dest, &desired)?;
                if let Some(mode) = self.desired_permissions()? {
                    ctx.fs.set_permissions(&dest, mode)?;
                }
                hash
            }
        };

        Ok(ApplyOutcome {
            id: self.id.clone(),
            changed: true,
            version: None,
            content_hash: Some(content_hash),
            backup_path,
            message: format!("updated {}", self.config.path),
        })
    }

    fn remove(&self, ctx: &Ctx) -> CoreResult<()> {
        let dest = ctx.fs.expand_tilde(&self.config.path);
        self.check_not_denied(&dest)?;
        if ctx.fs.exists(&dest) {
            ctx.fs.remove_file(&dest)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use lapctl_core::{FakeCommandRunner, Fs, LocalFs};

    use super::*;

    #[test]
    fn link_mode_creates_symlink_and_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let fs = Arc::new(LocalFs::new(tmp.path()));
        let repo = tmp.path().join("repo");
        fs.write(&repo.join("files/zsh/.zshrc"), b"export PATH=$PATH\n")
            .unwrap();

        let ctx = Ctx::new(
            &repo,
            Arc::new(FakeCommandRunner::new()),
            Arc::clone(&fs) as _,
        );
        let res = DotfileResource::new(
            DotfileConfig {
                path: "~/.zshrc".into(),
                source: "files/zsh/.zshrc".into(),
                mode: FileMode::Link,
                permissions: None,
                os: Vec::new(),
            },
            ResourceKind::Dotfile,
            BTreeMap::new(),
            None,
            vec![],
            vec![],
        );

        let obs1 = res.observe(&ctx).unwrap();
        let act1 = res.plan(&obs1, &ctx).unwrap().unwrap();
        assert_eq!(act1.action, ActionKind::Install);
        res.apply(&act1, &ctx).unwrap();

        assert!(fs.is_symlink(&fs.expand_tilde("~/.zshrc")));
        let obs2 = res.observe(&ctx).unwrap();
        assert!(res.plan(&obs2, &ctx).unwrap().is_none());
    }

    #[test]
    fn render_mode_detects_local_drift_and_backs_up_on_force() {
        let tmp = tempfile::tempdir().unwrap();
        let fs = Arc::new(LocalFs::new(tmp.path()));
        let repo = tmp.path().join("repo");
        fs.write(
            &repo.join("files/git/.gitconfig.tmpl"),
            b"[user]\n  email = {{ email }}\n",
        )
        .unwrap();

        let mut vars = BTreeMap::new();
        vars.insert("email".into(), "dev@example.test".into());

        let mut ctx = Ctx::new(
            &repo,
            Arc::new(FakeCommandRunner::new()),
            Arc::clone(&fs) as _,
        );
        let cfg = DotfileConfig {
            path: "~/.gitconfig".into(),
            source: "files/git/.gitconfig.tmpl".into(),
            mode: FileMode::Render,
            permissions: None,
            os: Vec::new(),
        };

        let res1 = DotfileResource::new(
            cfg.clone(),
            ResourceKind::Dotfile,
            vars.clone(),
            None,
            vec![],
            vec![],
        );
        let act1 = res1
            .plan(&res1.observe(&ctx).unwrap(), &ctx)
            .unwrap()
            .unwrap();
        let outcome1 = res1.apply(&act1, &ctx).unwrap();
        assert_eq!(
            fs.read_to_string(&fs.expand_tilde("~/.gitconfig")).unwrap(),
            "[user]\n  email = dev@example.test\n"
        );

        // User edits the rendered file locally.
        fs.write(
            &fs.expand_tilde("~/.gitconfig"),
            b"[user]\n  email = hand-edited@example.test\n",
        )
        .unwrap();

        let res2 = DotfileResource::new(
            cfg.clone(),
            ResourceKind::Dotfile,
            vars.clone(),
            outcome1.content_hash.clone(),
            vec![],
            vec![],
        );
        let drift_action = res2
            .plan(&res2.observe(&ctx).unwrap(), &ctx)
            .unwrap()
            .unwrap();
        assert_eq!(drift_action.action, ActionKind::NeedsAttention);
        assert!(
            drift_action
                .detail
                .unwrap()
                .contains("hand-edited@example.test")
        );

        // With --force, plan turns into destructive Update and apply backs up the local edit.
        ctx.force = true;
        let force_action = res2
            .plan(&res2.observe(&ctx).unwrap(), &ctx)
            .unwrap()
            .unwrap();
        assert_eq!(force_action.action, ActionKind::Update);
        assert!(force_action.destructive);
        let outcome2 = res2.apply(&force_action, &ctx).unwrap();
        assert!(outcome2.backup_path.is_some());
        assert!(fs.exists(outcome2.backup_path.as_ref().unwrap()));
    }

    #[test]
    fn link_mode_identical_plain_file_is_non_destructive() {
        let tmp = tempfile::tempdir().unwrap();
        let fs = Arc::new(LocalFs::new(tmp.path()));
        let repo = tmp.path().join("repo");
        fs.write(&repo.join("files/zsh/.zshrc"), b"export EDITOR=hx\n")
            .unwrap();
        // Existing plain file with identical content.
        fs.write(&fs.expand_tilde("~/.zshrc"), b"export EDITOR=hx\n")
            .unwrap();

        let ctx = Ctx::new(
            &repo,
            Arc::new(FakeCommandRunner::new()),
            Arc::clone(&fs) as _,
        );
        let res = DotfileResource::new(
            DotfileConfig {
                path: "~/.zshrc".into(),
                source: "files/zsh/.zshrc".into(),
                mode: FileMode::Link,
                permissions: None,
                os: Vec::new(),
            },
            ResourceKind::Dotfile,
            BTreeMap::new(),
            None,
            vec![],
            vec![],
        );

        let same_act = res
            .plan(&res.observe(&ctx).unwrap(), &ctx)
            .unwrap()
            .unwrap();
        assert_eq!(same_act.action, ActionKind::Update);
        assert!(!same_act.destructive);

        // Differing content must remain destructive so typed confirmation applies.
        fs.write(&fs.expand_tilde("~/.zshrc"), b"export EDITOR=vim\n")
            .unwrap();
        let diff_act = res
            .plan(&res.observe(&ctx).unwrap(), &ctx)
            .unwrap()
            .unwrap();
        assert_eq!(diff_act.action, ActionKind::Update);
        assert!(diff_act.destructive);
    }
}
