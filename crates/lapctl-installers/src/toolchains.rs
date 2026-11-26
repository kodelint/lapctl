//! Language toolchain resources (`toolchain:rust`, `toolchain:go`, `toolchain:python`).

use lapctl_core::{
    ActionKind, ApplyOutcome, CommandSpec, CoreError, CoreResult, Ctx, ObservedResource,
    PlannedAction, Resource, ResourceId, ResourceKind,
};

/// Rust toolchain resource managed via `rustup`.
#[derive(Debug, Clone)]
pub struct RustToolchainResource {
    id: ResourceId,
    channel: String,
    components: Vec<String>,
}

impl RustToolchainResource {
    /// Create a Rust toolchain resource targeting `channel` and `components`.
    pub fn new(channel: impl Into<String>, components: Vec<String>) -> Self {
        Self {
            id: ResourceId::toolchain("rust"),
            channel: channel.into(),
            components,
        }
    }
}

impl Resource for RustToolchainResource {
    fn id(&self) -> &ResourceId {
        &self.id
    }

    fn kind(&self) -> ResourceKind {
        ResourceKind::Toolchain
    }

    fn observe(&self, ctx: &Ctx) -> CoreResult<ObservedResource> {
        if ctx.runner.which("rustup").is_none() {
            return Ok(ObservedResource::missing(
                self.id.clone(),
                ResourceKind::Toolchain,
            ));
        }

        let out = ctx
            .runner
            .run(&CommandSpec::new("rustup").args(["toolchain", "list"]))?;
        if !out.success() {
            return Ok(ObservedResource::missing(
                self.id.clone(),
                ResourceKind::Toolchain,
            ));
        }
        let installed = out
            .stdout_str()
            .lines()
            .any(|line| line.starts_with(&self.channel));

        if !installed {
            return Ok(ObservedResource::missing(
                self.id.clone(),
                ResourceKind::Toolchain,
            ));
        }

        let mut obs = ObservedResource::present(self.id.clone(), ResourceKind::Toolchain);
        obs.version = Some(self.channel.clone());

        if !self.components.is_empty() {
            let comp_out = ctx.runner.run(&CommandSpec::new("rustup").args([
                "component",
                "list",
                "--installed",
                "--toolchain",
                &self.channel,
            ]))?;
            if comp_out.success() {
                let text = comp_out.stdout_str();
                let missing: Vec<&str> = self
                    .components
                    .iter()
                    .map(String::as_str)
                    .filter(|c| !text.lines().any(|line| line.starts_with(c)))
                    .collect();
                if !missing.is_empty() {
                    obs.details
                        .insert("missing_components".into(), missing.join(","));
                }
            }
        }
        Ok(obs)
    }

    fn plan(&self, observed: &ObservedResource, _ctx: &Ctx) -> CoreResult<Option<PlannedAction>> {
        if !observed.exists {
            return Ok(Some(PlannedAction {
                id: self.id.clone(),
                kind: ResourceKind::Toolchain,
                action: ActionKind::Install,
                summary: format!("rust {}", self.channel),
                detail: None,
                remediation: None,
                destructive: false,
                needs_sudo: false,
                dependencies: Vec::new(),
            }));
        }
        if let Some(missing) = observed.details.get("missing_components") {
            return Ok(Some(PlannedAction {
                id: self.id.clone(),
                kind: ResourceKind::Toolchain,
                action: ActionKind::Update,
                summary: format!("add components: {missing}"),
                detail: None,
                remediation: None,
                destructive: false,
                needs_sudo: false,
                dependencies: Vec::new(),
            }));
        }
        Ok(None)
    }

    fn apply(&self, _action: &PlannedAction, ctx: &Ctx) -> CoreResult<ApplyOutcome> {
        let mut cmd = CommandSpec::new("rustup").args(["toolchain", "install", &self.channel]);
        for comp in &self.components {
            cmd = cmd.args(["--component", comp]);
        }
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
            version: Some(self.channel.clone()),
            content_hash: None,
            backup_path: None,
            message: format!("installed rust {}", self.channel),
        })
    }

    fn remove(&self, ctx: &Ctx) -> CoreResult<()> {
        let cmd = CommandSpec::new("rustup").args(["toolchain", "uninstall", &self.channel]);
        let out = ctx.runner.run(&cmd)?;
        if !out.success() {
            return Err(CoreError::CommandFailed {
                program: cmd.program,
                code: out.status_code,
                stderr: out.stderr_str(),
            });
        }
        Ok(())
    }
}

/// Go toolchain resource pinned via `GOTOOLCHAIN`.
#[derive(Debug, Clone)]
pub struct GoToolchainResource {
    id: ResourceId,
    version: String,
}

impl GoToolchainResource {
    /// Create a Go toolchain resource targeting `version` (for example `"1.25.4"`).
    pub fn new(version: impl Into<String>) -> Self {
        Self {
            id: ResourceId::toolchain("go"),
            version: version.into(),
        }
    }
}

impl Resource for GoToolchainResource {
    fn id(&self) -> &ResourceId {
        &self.id
    }

    fn kind(&self) -> ResourceKind {
        ResourceKind::Toolchain
    }

    fn observe(&self, ctx: &Ctx) -> CoreResult<ObservedResource> {
        if ctx.runner.which("go").is_none() {
            return Ok(ObservedResource::missing(
                self.id.clone(),
                ResourceKind::Toolchain,
            ));
        }
        let tc = format!("go{}", self.version);
        let out = ctx
            .runner
            .run(&CommandSpec::new("go").arg("version").env("GOTOOLCHAIN", tc))?;
        if !out.success() {
            return Ok(ObservedResource::missing(
                self.id.clone(),
                ResourceKind::Toolchain,
            ));
        }
        let stdout = out.stdout_str();
        let observed_ver = stdout
            .split_whitespace()
            .nth(2)
            .and_then(|s| s.strip_prefix("go"))
            .map(ToString::to_string);

        let mut obs = ObservedResource::present(self.id.clone(), ResourceKind::Toolchain);
        obs.version = observed_ver;
        Ok(obs)
    }

    fn plan(&self, observed: &ObservedResource, _ctx: &Ctx) -> CoreResult<Option<PlannedAction>> {
        if !observed.exists {
            return Ok(Some(PlannedAction {
                id: self.id.clone(),
                kind: ResourceKind::Toolchain,
                action: ActionKind::Install,
                summary: format!("go {}", self.version),
                detail: None,
                remediation: None,
                destructive: false,
                needs_sudo: false,
                dependencies: Vec::new(),
            }));
        }
        if observed.version.as_deref() != Some(self.version.as_str()) {
            let from = observed.version.as_deref().unwrap_or("unknown");
            return Ok(Some(PlannedAction {
                id: self.id.clone(),
                kind: ResourceKind::Toolchain,
                action: ActionKind::Update,
                summary: format!("{from} -> {}", self.version),
                detail: None,
                remediation: None,
                destructive: false,
                needs_sudo: false,
                dependencies: Vec::new(),
            }));
        }
        Ok(None)
    }

    fn apply(&self, _action: &PlannedAction, ctx: &Ctx) -> CoreResult<ApplyOutcome> {
        let tc = format!("go{}", self.version);
        let cmd = CommandSpec::new("go").arg("version").env("GOTOOLCHAIN", tc);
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
            version: Some(self.version.clone()),
            content_hash: None,
            backup_path: None,
            message: format!("prepared go {}", self.version),
        })
    }

    fn remove(&self, _ctx: &Ctx) -> CoreResult<()> {
        Ok(())
    }
}

/// Python interpreter toolchain managed via `uv python install`.
#[derive(Debug, Clone)]
pub struct PythonToolchainResource {
    id: ResourceId,
    version: String,
}

impl PythonToolchainResource {
    /// Create a Python toolchain resource targeting `version` (for example `"3.13.1"`).
    pub fn new(version: impl Into<String>) -> Self {
        Self {
            id: ResourceId::toolchain("python"),
            version: version.into(),
        }
    }
}

impl Resource for PythonToolchainResource {
    fn id(&self) -> &ResourceId {
        &self.id
    }

    fn kind(&self) -> ResourceKind {
        ResourceKind::Toolchain
    }

    fn observe(&self, ctx: &Ctx) -> CoreResult<ObservedResource> {
        if ctx.runner.which("uv").is_none() {
            return Ok(ObservedResource::missing(
                self.id.clone(),
                ResourceKind::Toolchain,
            ));
        }
        let out =
            ctx.runner
                .run(&CommandSpec::new("uv").args(["python", "list", "--only-installed"]))?;
        if !out.success() {
            return Ok(ObservedResource::missing(
                self.id.clone(),
                ResourceKind::Toolchain,
            ));
        }
        let installed = out
            .stdout_str()
            .lines()
            .any(|line| line.contains(&self.version));
        if installed {
            let mut obs = ObservedResource::present(self.id.clone(), ResourceKind::Toolchain);
            obs.version = Some(self.version.clone());
            Ok(obs)
        } else {
            Ok(ObservedResource::missing(
                self.id.clone(),
                ResourceKind::Toolchain,
            ))
        }
    }

    fn plan(&self, observed: &ObservedResource, _ctx: &Ctx) -> CoreResult<Option<PlannedAction>> {
        if observed.exists {
            return Ok(None);
        }
        Ok(Some(PlannedAction {
            id: self.id.clone(),
            kind: ResourceKind::Toolchain,
            action: ActionKind::Install,
            summary: format!("python {}", self.version),
            detail: None,
            remediation: None,
            destructive: false,
            needs_sudo: false,
            dependencies: Vec::new(),
        }))
    }

    fn apply(&self, _action: &PlannedAction, ctx: &Ctx) -> CoreResult<ApplyOutcome> {
        let cmd = CommandSpec::new("uv").args(["python", "install", &self.version]);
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
            version: Some(self.version.clone()),
            content_hash: None,
            backup_path: None,
            message: format!("installed python {}", self.version),
        })
    }

    fn remove(&self, ctx: &Ctx) -> CoreResult<()> {
        let cmd = CommandSpec::new("uv").args(["python", "uninstall", &self.version]);
        let out = ctx.runner.run(&cmd)?;
        if !out.success() {
            return Err(CoreError::CommandFailed {
                program: cmd.program,
                code: out.status_code,
                stderr: out.stderr_str(),
            });
        }
        Ok(())
    }
}
