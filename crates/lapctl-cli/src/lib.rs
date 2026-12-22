//! `lapctl` command-line interface, output rendering, and orchestration.

pub mod assemble;
pub mod commands;
pub mod output;
pub mod upgrade;

use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand, ValueEnum};
use lapctl_config::{FileMode, ShellKind};
use lapctl_core::{CommandRunner, Ctx, Fs, LocalFs, Platform, SystemCommandRunner};
use tracing_subscriber::EnvFilter;

/// Exit code indicating clean success with no pending changes or drift.
pub const EXIT_OK: i32 = 0;
/// Exit code indicating an error or failed resource.
pub const EXIT_ERROR: i32 = 1;
/// Exit code indicating pending changes, drift, missing secrets, or doctor problems.
pub const EXIT_CHANGES_OR_DRIFT: i32 = 2;

/// Reproducible developer laptop provisioning from a git repository.
#[derive(Debug, Parser)]
#[command(
    name = "lapctl",
    version,
    about = "Turn a git repository into a reproducible macOS or Linux dev machine.",
    after_help = "Examples:\n  lapctl plan\n  lapctl apply\n  lapctl status\n  lapctl secrets check\n  lapctl fingerprint --json"
)]
pub struct Cli {
    /// Path to the config git repository (defaults to `~/devbox` or `$LAPCTL_REPO`).
    #[arg(long, global = true, env = "LAPCTL_REPO")]
    pub repo: Option<PathBuf>,

    /// Profile to activate (for example `base`, `work`, or `personal`).
    #[arg(long, global = true, env = "LAPCTL_PROFILE")]
    pub profile: Option<String>,

    /// Emit versioned machine-readable JSON on stdout.
    #[arg(long, global = true)]
    pub json: bool,

    /// Increase log detail (-v info, -vv debug).
    #[arg(short = 'v', long = "verbose", action = clap::ArgAction::Count, global = true)]
    pub verbose: u8,

    /// Use ASCII symbols instead of Unicode arrows.
    #[arg(long, global = true)]
    pub ascii: bool,

    /// Disable ANSI color output.
    #[arg(long, global = true)]
    pub no_color: bool,

    /// Subcommand to run.
    #[command(subcommand)]
    pub command: Option<Commands>,
}

/// Top-level `lapctl` subcommands.
#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Create a config repository skeleton, pick a profile, and install the pre-commit hook.
    #[command(
        after_help = "Examples:\n  lapctl init --repo ~/devbox\n  lapctl init --repo ~/devbox --profile work --yes"
    )]
    Init {
        /// Skip interactive prompts and accept defaults.
        #[arg(long)]
        yes: bool,
        /// Shells to configure for the secrets loader hook.
        #[arg(long, value_delimiter = ',')]
        shells: Option<Vec<CliShell>>,
    },

    /// Resolve package specs into `lapctl.lock` (optional for day-to-day use; mainly for upgrades and troubleshooting).
    #[command(
        after_help = "Examples:\n  lapctl lock\n  lapctl lock --upgrade\n  lapctl lock --upgrade pkg:url:starship"
    )]
    Lock {
        /// Re-resolve all packages or a single resource ID.
        #[arg(long, num_args = 0..=1, default_missing_value = "*")]
        upgrade: Option<String>,
    },

    /// Compare desired config against the live machine and show pending actions.
    #[command(
        after_help = "Examples:\n  lapctl plan\n  lapctl plan --only dotfiles,apps\n  lapctl plan --only 'pkg:brew:*'\n  lapctl plan --locked --strict"
    )]
    Plan {
        /// Limit output to resource IDs, groups (`dotfiles,apps,packages,toolchains,secrets,hooks`), or globs (`'file:*'`).
        #[arg(long = "only", value_delimiter = ',')]
        only: Vec<String>,
        /// Exclude resource IDs, groups, or globs (`'pkg:brew:*'`).
        #[arg(long = "skip", value_delimiter = ',')]
        skip: Vec<String>,
        /// Fail if any package is missing from `lapctl.lock` instead of auto-resolving.
        #[arg(long)]
        locked: bool,
        /// Fail on Homebrew version drift instead of warning.
        #[arg(long)]
        strict: bool,
        /// Show full unified diffs instead of trimming long diffs.
        #[arg(long)]
        full: bool,
    },

    /// Preview the plan, ask for confirmation, update `lapctl.lock` if needed, and execute actions.
    #[command(
        after_help = "Examples:\n  lapctl apply\n  lapctl apply --yes\n  lapctl apply --only dotfiles,apps\n  lapctl apply --only file:~/.zshrc --force"
    )]
    Apply {
        /// Skip confirmation prompts.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Overwrite locally edited files after backing them up.
        #[arg(long)]
        force: bool,
        /// Limit execution to resource IDs, groups (`dotfiles,apps,packages,toolchains,secrets,hooks`), or globs (`'file:*'`).
        #[arg(long = "only", value_delimiter = ',')]
        only: Vec<String>,
        /// Exclude resource IDs, groups, or globs (`'pkg:brew:*'`).
        #[arg(long = "skip", value_delimiter = ',')]
        skip: Vec<String>,
        /// Fail if any package is missing from `lapctl.lock` instead of auto-resolving.
        #[arg(long)]
        locked: bool,
        /// Fail on Homebrew version drift instead of warning.
        #[arg(long)]
        strict: bool,
    },

    /// Check upstream registries for new versions and upgrade selected packages.
    #[command(
        after_help = "Examples:\n  lapctl upgrade --check\n  lapctl upgrade --only cargo --check\n  lapctl upgrade --only brew\n  lapctl upgrade --skip 'pkg:brew:*' --yes"
    )]
    Upgrade {
        /// Check for newer releases without modifying `lapctl.lock` or installing anything.
        #[arg(long)]
        check: bool,
        /// Skip confirmation prompts.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Limit to resource IDs, installer names (`brew,cargo,go,uv,url`), or globs (`'pkg:cargo:*'`).
        #[arg(long = "only", value_delimiter = ',')]
        only: Vec<String>,
        /// Exclude resource IDs, installer names, or globs (`'pkg:brew:*'`).
        #[arg(long = "skip", value_delimiter = ',')]
        skip: Vec<String>,
    },

    /// Report drift against `lapctl.lock` and resolve locally edited files.
    #[command(
        after_help = "Examples:\n  lapctl status\n  lapctl status --unmanaged\n  lapctl status --json"
    )]
    Status {
        /// List packages installed outside `lapctl` across brew, cargo, uv, and go.
        #[arg(long)]
        unmanaged: bool,
        /// Do not start interactive drift prompts.
        #[arg(long)]
        non_interactive: bool,
    },

    /// Adopt an existing dotfile or app config into the repository.
    #[command(
        after_help = "Examples:\n  lapctl capture ghostty\n  lapctl capture ~/.config/starship.toml --mode link"
    )]
    Capture {
        /// App shortcut (`ghostty`, `zed`, `starship`, `git`, `zsh`) or file path.
        target: String,
        /// Delivery mode recorded in `dotfiles.yaml`.
        #[arg(long, default_value = "link")]
        mode: CliFileMode,
    },

    /// Manage the local mode-0600 secrets file and shell loader (values never reach git).
    #[command(subcommand)]
    Secrets(SecretsCommands),

    /// Remove `lapctl`-owned resources that are no longer declared in config.
    #[command(after_help = "Examples:\n  lapctl prune\n  lapctl prune --yes")]
    Prune {
        /// Skip interactive confirmation prompt.
        #[arg(long, short = 'y')]
        yes: bool,
    },

    /// Print the deterministic machine fingerprint or diff against another laptop's JSON file.
    #[command(
        after_help = "Examples:\n  lapctl fingerprint\n  lapctl fingerprint --json > laptop-a.json\n  lapctl fingerprint --diff laptop-a.json"
    )]
    Fingerprint {
        /// Path to another machine's `lapctl fingerprint --json` output.
        #[arg(long)]
        diff: Option<PathBuf>,
    },

    /// Check host prerequisites (Xcode CLT, Homebrew, toolchains, disk space, network).
    #[command(after_help = "Examples:\n  lapctl doctor\n  lapctl doctor --json")]
    Doctor,

    /// Scan the repository or staged files for leaked secrets.
    #[command(after_help = "Examples:\n  lapctl scan\n  lapctl scan --staged")]
    Scan {
        /// Scan only git-staged files (used by the pre-commit hook).
        #[arg(long)]
        staged: bool,
    },

    /// Generate shell completions for zsh or bash.
    #[command(after_help = "Examples:\n  lapctl completions zsh\n  lapctl completions bash")]
    Completions {
        /// Target shell.
        shell: CliShell,
    },

    /// Export the JSON Schema for `lapctl` YAML configuration files.
    Schema,
}

/// Subcommands under `lapctl secrets`.
#[derive(Debug, Subcommand)]
pub enum SecretsCommands {
    /// Print safely quoted shell `export` lines for `eval "$(lapctl secrets env --shell zsh)"`.
    Env {
        /// Target shell.
        #[arg(long, default_value = "zsh")]
        shell: CliShell,
        /// Allow printing values to an interactive terminal.
        #[arg(long)]
        unsafe_print: bool,
    },

    /// Set a secret key using a hidden prompt (or stdin when piped).
    Set {
        /// Environment variable name matching `[A-Za-z_][A-Za-z0-9_]*`.
        key: String,
    },

    /// Remove a secret key from the local secrets file.
    Unset {
        /// Environment variable name to remove.
        key: String,
    },

    /// Merge an existing secrets file into the local secrets file and enforce mode 0600.
    Import {
        /// Path to the file to import.
        file: PathBuf,
    },

    /// List required and set secret key names (never values).
    List,

    /// Verify secrets file permissions (0600), required keys, and required secret files.
    Check,
}

/// CLI enum wrapper for shells.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliShell {
    /// Zsh shell.
    Zsh,
    /// Bash shell.
    Bash,
}

impl From<CliShell> for ShellKind {
    fn from(value: CliShell) -> Self {
        match value {
            CliShell::Zsh => Self::Zsh,
            CliShell::Bash => Self::Bash,
        }
    }
}

/// CLI enum wrapper for dotfile delivery modes.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliFileMode {
    /// Symlink into the repository.
    Link,
    /// Render a `MiniJinja` template.
    Render,
    /// Copy file verbatim.
    Copy,
}

impl From<CliFileMode> for FileMode {
    fn from(value: CliFileMode) -> Self {
        match value {
            CliFileMode::Link => Self::Link,
            CliFileMode::Render => Self::Render,
            CliFileMode::Copy => Self::Copy,
        }
    }
}

/// Runtime options injected into CLI command handlers (supports offline tests).
pub struct RuntimeDeps {
    /// Command runner backend.
    pub runner: Arc<dyn CommandRunner>,
    /// Filesystem backend rooted at active `HOME`.
    pub fs: Arc<dyn Fs>,
    /// Optional HTTP fetcher override (defaults to `UreqFetcher` when `None`).
    pub http_fetcher: Option<Arc<dyn lapctl_installers::HttpFetcher>>,
    /// Target platform triple.
    pub platform: Platform,
    /// Whether stdout is attached to an interactive terminal.
    pub stdout_is_tty: bool,
    /// Whether stdin is attached to an interactive terminal.
    pub stdin_is_tty: bool,
}

impl RuntimeDeps {
    /// Build production runtime dependencies backed by the real host OS.
    pub fn host() -> anyhow::Result<Self> {
        let fs = Arc::new(LocalFs::from_env()?);
        Ok(Self {
            runner: Arc::new(SystemCommandRunner),
            fs,
            http_fetcher: None,
            platform: Platform::current(),
            stdout_is_tty: std::io::stdout().is_terminal(),
            stdin_is_tty: std::io::stdin().is_terminal(),
        })
    }
}

/// Install a friendly panic hook that records details to a log file instead of showing a raw trace.
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let log_path = std::env::var_os("HOME")
            .map_or_else(|| PathBuf::from("."), PathBuf::from)
            .join(".local/state/lapctl/logs/crash.log");
        if let Some(parent) = log_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let msg = format!("lapctl crashed: {info}\n");
        let _ = std::fs::write(&log_path, msg);
        eprintln!(
            "error: lapctl hit an unexpected internal error. Details were saved to {}. Please open a bug report.",
            log_path.display()
        );
    }));
}

/// Configure tracing output on stderr based on `-v` flags.
pub fn init_tracing(verbose: u8) {
    let level = match verbose {
        0 => "warn",
        1 => "info",
        _ => "debug",
    };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(level));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .without_time()
        .try_init();
}

/// Parse CLI args from `std::env::args` and execute with host dependencies.
pub fn run_cli() -> i32 {
    // Zero-overhead fast path for shell startup (`eval "$(lapctl secrets env --shell zsh)"`).
    let raw_args: Vec<String> = std::env::args().collect();
    if let Some(code) = try_fast_secrets_env(&raw_args) {
        return code;
    }

    let cli = Cli::parse_from(raw_args);
    init_tracing(cli.verbose);

    let deps = match RuntimeDeps::host() {
        Ok(d) => d,
        Err(err) => {
            eprintln!("error: {err}");
            return EXIT_ERROR;
        }
    };

    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    execute(&cli, &deps, &mut stdout, &mut stderr)
}

fn try_fast_secrets_env(args: &[String]) -> Option<i32> {
    // Matches: `lapctl secrets env [--shell zsh|bash] [--unsafe-print]` with no `--repo` flag.
    if args.get(1).map(String::as_str) != Some("secrets")
        || args.get(2).map(String::as_str) != Some("env")
    {
        return None;
    }
    if std::env::var_os("LAPCTL_REPO").is_some()
        || args
            .iter()
            .any(|a| a == "--repo" || a.starts_with("--repo="))
    {
        return None;
    }

    let mut shell = ShellKind::Zsh;
    let mut unsafe_print = false;
    let mut i = 3;
    while i < args.len() {
        match args[i].as_str() {
            "--shell" => {
                match args.get(i + 1).map(String::as_str) {
                    Some("zsh") => shell = ShellKind::Zsh,
                    Some("bash") => shell = ShellKind::Bash,
                    _ => return None,
                }
                i += 2;
            }
            "--unsafe-print" => {
                unsafe_print = true;
                i += 1;
            }
            _ => return None,
        }
    }

    if std::io::stdout().is_terminal() && !unsafe_print {
        eprintln!(
            "error: refusing to print secret values to an interactive terminal; run inside `eval \"$(lapctl secrets env --shell {})\"` or pass `--unsafe-print`",
            shell.as_str()
        );
        return Some(EXIT_ERROR);
    }

    let Ok(fs) = LocalFs::from_env() else {
        eprintln!("error: HOME is not set");
        return Some(EXIT_ERROR);
    };
    let raw_secrets_path = fast_read_secrets_file_path(&fs)
        .unwrap_or_else(|| "~/.config/lapctl/secrets.env".to_string());
    let path = fs.expand_tilde(&raw_secrets_path);
    if !fs.exists(&path) {
        return Some(EXIT_OK);
    }
    match lapctl_secrets::SecretStore::load(&fs, &path) {
        Ok(store) => {
            let rendered = store.render_shell_exports(shell);
            if let Err(err) = std::io::Write::write_all(&mut std::io::stdout(), rendered.as_bytes())
            {
                eprintln!("error: {err}");
                return Some(EXIT_ERROR);
            }
            Some(EXIT_OK)
        }
        Err(err) => {
            eprintln!("error: {err}");
            Some(EXIT_ERROR)
        }
    }
}

/// Execute a parsed [`Cli`] command with injected dependencies and output writers.
pub fn execute(
    cli: &Cli,
    deps: &RuntimeDeps,
    out: &mut dyn std::io::Write,
    err_out: &mut dyn std::io::Write,
) -> i32 {
    let style = output::RenderStyle::from_cli(cli, deps.stdout_is_tty);

    let Some(cmd) = &cli.command else {
        let _ = output::write_quick_overview(out, &style);
        return EXIT_OK;
    };

    let res = match cmd {
        Commands::Init { yes, shells } => {
            commands::cmd_init(cli, deps, *yes, shells.as_deref(), out)
        }
        Commands::Lock { upgrade } => {
            commands::cmd_lock(cli, deps, upgrade.as_deref(), out, err_out)
        }
        Commands::Plan {
            only,
            skip,
            locked,
            strict,
            full,
        } => commands::cmd_plan(
            cli, deps, only, skip, *locked, *strict, *full, &style, out, err_out,
        ),
        Commands::Apply {
            yes,
            force,
            only,
            skip,
            locked,
            strict,
        } => commands::cmd_apply(
            cli,
            deps,
            commands::ApplyOptions {
                yes: *yes,
                force: *force,
                only,
                skip,
                locked: *locked,
                strict: *strict,
            },
            style,
            out,
            err_out,
        ),
        Commands::Upgrade {
            check,
            yes,
            only,
            skip,
        } => upgrade::cmd_upgrade(
            cli,
            deps,
            upgrade::UpgradeOptions {
                check: *check,
                yes: *yes,
                only,
                skip,
            },
            style,
            out,
            err_out,
        ),
        Commands::Status {
            unmanaged,
            non_interactive,
        } => commands::cmd_status(cli, deps, *unmanaged, *non_interactive, &style, out),
        Commands::Capture { target, mode } => {
            commands::cmd_capture(cli, deps, target, (*mode).into(), out)
        }
        Commands::Secrets(sub) => commands::cmd_secrets(cli, deps, sub, &style, out),
        Commands::Prune { yes } => commands::cmd_prune(cli, deps, *yes, &style, out),
        Commands::Fingerprint { diff } => {
            commands::cmd_fingerprint(cli, deps, diff.as_deref(), &style, out)
        }
        Commands::Doctor => commands::cmd_doctor(cli, deps, &style, out),
        Commands::Scan { staged } => commands::cmd_scan(cli, deps, *staged, out),
        Commands::Completions { shell } => {
            commands::cmd_completions(cli, deps, (*shell).into(), out)
        }
        Commands::Schema => commands::cmd_schema(out),
    };

    match res {
        Ok(code) => code,
        Err(err) => {
            if let Some(cfg_err) = err.downcast_ref::<lapctl_config::ConfigError>() {
                let report = miette::Report::new_boxed(Box::new(render_miette_clone(cfg_err)));
                let _ = writeln!(err_out, "{report:?}");
            } else {
                let _ = writeln!(err_out, "error: {err}");
            }
            EXIT_ERROR
        }
    }
}

fn render_miette_clone(err: &lapctl_config::ConfigError) -> lapctl_config::ConfigError {
    match err {
        lapctl_config::ConfigError::Yaml(d) => {
            lapctl_config::ConfigError::Yaml(Box::new(lapctl_config::YamlDiagnostic {
                message: d.message.clone(),
                src: miette::NamedSource::new(d.src.name(), d.src.inner().clone()),
                span: d.span,
                label: d.label.clone(),
                help: d.help.clone(),
            }))
        }
        lapctl_config::ConfigError::Io { path, source } => lapctl_config::ConfigError::Io {
            path: path.clone(),
            source: std::io::Error::other(source.to_string()),
        },
        lapctl_config::ConfigError::UnknownProfile { profile, help } => {
            lapctl_config::ConfigError::UnknownProfile {
                profile: profile.clone(),
                help: help.clone(),
            }
        }
        lapctl_config::ConfigError::Semantic { message, help } => {
            lapctl_config::ConfigError::Semantic {
                message: message.clone(),
                help: help.clone(),
            }
        }
    }
}

/// Lightweight single-line lookup of `secrets_file:` from `~/devbox/secrets.yaml` for the fast path.
fn fast_read_secrets_file_path(fs: &dyn Fs) -> Option<String> {
    let secrets_yaml = fs.expand_tilde("~/devbox/secrets.yaml");
    let content = fs.read_to_string(&secrets_yaml).ok()?;
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("secrets_file:") {
            let val = rest.trim().trim_matches(['"', '\'']);
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

/// Resolve the active repository directory (`--repo` or `~/devbox`).
pub fn resolve_repo_dir(cli: &Cli, fs: &dyn Fs) -> PathBuf {
    cli.repo
        .clone()
        .unwrap_or_else(|| fs.expand_tilde("~/devbox"))
}

/// Build an execution [`Ctx`] for the active repo and runtime dependencies.
pub fn build_ctx(cli: &Cli, deps: &RuntimeDeps, dry_run: bool, strict: bool, force: bool) -> Ctx {
    let repo_dir = resolve_repo_dir(cli, deps.fs.as_ref());
    let mut ctx = Ctx::new(repo_dir, Arc::clone(&deps.runner), Arc::clone(&deps.fs));
    ctx.platform = deps.platform.clone();
    ctx.dry_run = dry_run;
    ctx.strict = strict;
    ctx.force = force;
    ctx
}
