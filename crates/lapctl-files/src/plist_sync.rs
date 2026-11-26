//! macOS preferences plist management via `defaults export` and `defaults import`.

use std::io::Cursor;

use globset::{Glob, GlobSet, GlobSetBuilder};
use lapctl_config::PlistConfig;
use lapctl_core::{
    ActionKind, ApplyOutcome, CommandSpec, CoreError, CoreResult, Ctx, ObservedResource,
    PlannedAction, Resource, ResourceId, ResourceKind, sha256_bytes,
};

use crate::diff::{count_changed_lines, unified_diff};

/// Normalize an XML plist by stripping keys matching `ignore_keys` globs and writing canonical XML.
pub fn normalize_plist_xml(raw_xml: &[u8], ignore_keys: &[String]) -> CoreResult<String> {
    let mut val = plist::Value::from_reader(Cursor::new(raw_xml))
        .map_err(|e| CoreError::InvalidConfig(format!("failed to parse plist XML: {e}")))?;

    let matcher = build_globset(ignore_keys)?;
    if let Some(dict) = val.as_dictionary_mut() {
        strip_ignored_keys(dict, &matcher);
    }

    let mut out = Vec::new();
    val.to_writer_xml(&mut out)
        .map_err(|e| CoreError::Other(format!("failed to serialize normalized plist XML: {e}")))?;

    String::from_utf8(out).map_err(|e| CoreError::Other(format!("non-UTF-8 plist output: {e}")))
}

fn build_globset(patterns: &[String]) -> CoreResult<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        let glob = Glob::new(pat).map_err(|e| {
            CoreError::InvalidConfig(format!("invalid ignore_keys glob `{pat}`: {e}"))
        })?;
        builder.add(glob);
    }
    builder
        .build()
        .map_err(|e| CoreError::InvalidConfig(format!("failed to compile ignore_keys globs: {e}")))
}

fn strip_ignored_keys(dict: &mut plist::Dictionary, matcher: &GlobSet) {
    let keys_to_remove: Vec<String> = dict
        .keys()
        .filter(|k| matcher.is_match(k))
        .cloned()
        .collect();
    for k in keys_to_remove {
        dict.remove(&k);
    }
    for value in dict.values_mut() {
        if let Some(nested) = value.as_dictionary_mut() {
            strip_ignored_keys(nested, matcher);
        }
    }
}

/// Resource managing a macOS `defaults` preference domain as normalized XML.
#[derive(Debug, Clone)]
pub struct PlistResource {
    id: ResourceId,
    config: PlistConfig,
    process_name: Option<String>,
    dependencies: Vec<ResourceId>,
}

impl PlistResource {
    /// Construct a [`PlistResource`] for a macOS domain.
    pub fn new(
        config: PlistConfig,
        process_name: Option<String>,
        dependencies: Vec<ResourceId>,
    ) -> Self {
        let id = ResourceId::plist(&config.domain);
        Self {
            id,
            config,
            process_name,
            dependencies,
        }
    }

    fn is_app_running(&self, ctx: &Ctx) -> bool {
        let Some(proc_name) = &self.process_name else {
            return false;
        };
        let cmd = CommandSpec::new("pgrep").args(["-x", proc_name]);
        ctx.runner.run(&cmd).is_ok_and(|o| o.success())
    }
}

impl Resource for PlistResource {
    fn id(&self) -> &ResourceId {
        &self.id
    }

    fn kind(&self) -> ResourceKind {
        ResourceKind::Plist
    }

    fn dependencies(&self) -> Vec<ResourceId> {
        self.dependencies.clone()
    }

    fn observe(&self, ctx: &Ctx) -> CoreResult<ObservedResource> {
        if ctx.runner.which("defaults").is_none() {
            return Ok(ObservedResource::missing(
                self.id.clone(),
                ResourceKind::Plist,
            ));
        }

        let cmd = CommandSpec::new("defaults").args(["export", &self.config.domain, "-"]);
        let out = ctx.runner.run(&cmd)?;
        if !out.success() || out.stdout.is_empty() {
            return Ok(ObservedResource::missing(
                self.id.clone(),
                ResourceKind::Plist,
            ));
        }

        let normalized = normalize_plist_xml(&out.stdout, &self.config.ignore_keys)?;
        let mut obs = ObservedResource::present(self.id.clone(), ResourceKind::Plist);
        obs.content_hash = Some(sha256_bytes(normalized.as_bytes()));
        obs.details.insert("normalized_xml".into(), normalized);
        if self.is_app_running(ctx) {
            obs.details.insert("app_running".into(), "true".into());
        }
        Ok(obs)
    }

    fn plan(&self, observed: &ObservedResource, ctx: &Ctx) -> CoreResult<Option<PlannedAction>> {
        let src_path = ctx.repo_dir.join(&self.config.source);
        let raw_desired = ctx.fs.read(&src_path)?;
        let desired_xml = normalize_plist_xml(&raw_desired, &self.config.ignore_keys)?;
        let desired_hash = sha256_bytes(desired_xml.as_bytes());

        if observed.exists && observed.content_hash.as_deref() == Some(desired_hash.as_str()) {
            return Ok(None);
        }

        if observed
            .details
            .get("app_running")
            .is_some_and(|v| v == "true")
            && !ctx.force
        {
            let app = self.process_name.as_deref().unwrap_or(&self.config.domain);
            return Ok(Some(PlannedAction {
                id: self.id.clone(),
                kind: ResourceKind::Plist,
                action: ActionKind::NeedsAttention,
                summary: format!("{app} is running; quit it before importing plist"),
                detail: None,
                remediation: Some(format!("quit {app} or run `lapctl apply --force`")),
                destructive: false,
                needs_sudo: false,
                dependencies: self.dependencies.clone(),
            }));
        }

        let current_xml = observed
            .details
            .get("normalized_xml")
            .map_or("", String::as_str);
        let diff = unified_diff(current_xml, &desired_xml, Some(24));
        let changed = count_changed_lines(current_xml, &desired_xml);

        let action = if observed.exists {
            ActionKind::Update
        } else {
            ActionKind::Install
        };

        Ok(Some(PlannedAction {
            id: self.id.clone(),
            kind: ResourceKind::Plist,
            action,
            summary: format!("defaults import ({changed} lines changed)"),
            detail: Some(diff),
            remediation: None,
            destructive: false,
            needs_sudo: false,
            dependencies: self.dependencies.clone(),
        }))
    }

    fn apply(&self, _action: &PlannedAction, ctx: &Ctx) -> CoreResult<ApplyOutcome> {
        let src_path = ctx.repo_dir.join(&self.config.source);
        let raw_desired = ctx.fs.read(&src_path)?;
        let desired_xml = normalize_plist_xml(&raw_desired, &self.config.ignore_keys)?;
        let hash = sha256_bytes(desired_xml.as_bytes());

        let cmd = CommandSpec::new("defaults")
            .args(["import", &self.config.domain, "-"])
            .stdin(desired_xml.into_bytes());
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
            content_hash: Some(hash),
            backup_path: None,
            message: format!("imported plist {}", self.config.domain),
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

    const LIVE_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>NSWindow Frame Main</key>
    <string>100 200 800 600</string>
    <key>lastOpenedDate</key>
    <string>2026-11-26</string>
    <key>theme</key>
    <string>dark</string>
</dict>
</plist>"#;

    const REPO_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>theme</key>
    <string>dark</string>
</dict>
</plist>"#;

    #[test]
    fn ignores_noisy_keys_so_equivalent_plists_produce_no_op_plan() {
        let tmp = tempfile::tempdir().unwrap();
        let fs = Arc::new(LocalFs::new(tmp.path()));
        let repo = tmp.path().join("repo");
        fs.write(
            &repo.join("apps/raycast/com.raycast.macos.plist.xml"),
            REPO_PLIST.as_bytes(),
        )
        .unwrap();

        let runner =
            Arc::new(FakeCommandRunner::new().with_binary("defaults", "/usr/bin/defaults"));
        runner.on_exact(
            "defaults",
            &["export", "com.raycast.macos", "-"],
            CommandOutput::ok(LIVE_PLIST),
        );

        let ctx = Ctx::new(&repo, runner, fs);
        let res = PlistResource::new(
            PlistConfig {
                domain: "com.raycast.macos".into(),
                source: "apps/raycast/com.raycast.macos.plist.xml".into(),
                ignore_keys: vec!["NSWindow Frame*".into(), "lastOpened*".into()],
            },
            None,
            vec![],
        );

        let obs = res.observe(&ctx).unwrap();
        assert!(obs.exists);
        assert!(res.plan(&obs, &ctx).unwrap().is_none());
    }
}
