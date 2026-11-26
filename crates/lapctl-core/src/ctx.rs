//! Execution context passed to installers, resources, and the engine.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use secrecy::SecretString;

use crate::command::CommandRunner;
use crate::fs::Fs;
use crate::platform::Platform;

/// Shared execution context holding platform info, paths, and side-effect abstractions.
#[derive(Clone)]
pub struct Ctx {
    /// Root path of the user's configuration git repository.
    pub repo_dir: PathBuf,
    /// Directory storing uncommitted local state, logs, and backups (`~/.local/state/lapctl`).
    pub state_dir: PathBuf,
    /// Directory storing cached downloads (`~/.cache/lapctl`).
    pub cache_dir: PathBuf,
    /// Target platform triple.
    pub platform: Platform,
    /// Command execution backend.
    pub runner: Arc<dyn CommandRunner>,
    /// Filesystem abstraction rooted at the active `HOME`.
    pub fs: Arc<dyn Fs>,
    /// True when executing in dry-run (`plan`) mode.
    pub dry_run: bool,
    /// Treat Homebrew version drift as a hard failure when true.
    pub strict: bool,
    /// Overwrite locally modified files after creating a backup when true.
    pub force: bool,
    /// Optional GitHub API token provided by the secrets layer (redacted in `Debug`).
    pub github_token: Option<SecretString>,
}

impl Ctx {
    /// Construct a context with standard state and cache paths derived from `fs.home_dir()`.
    pub fn new(
        repo_dir: impl Into<PathBuf>,
        runner: Arc<dyn CommandRunner>,
        fs: Arc<dyn Fs>,
    ) -> Self {
        let home = fs.home_dir().to_path_buf();
        Self {
            repo_dir: repo_dir.into(),
            state_dir: home.join(".local/state/lapctl"),
            cache_dir: home.join(".cache/lapctl"),
            platform: Platform::current(),
            runner,
            fs,
            dry_run: false,
            strict: false,
            force: false,
            github_token: None,
        }
    }

    /// Return the path to `state.json`.
    pub fn state_file(&self) -> PathBuf {
        self.state_dir.join("state.json")
    }

    /// Return the directory where file backups are stored.
    pub fn backups_dir(&self) -> PathBuf {
        self.state_dir.join("backups")
    }

    /// Return the directory where downloaded artifacts are cached by SHA256.
    pub fn downloads_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("downloads")
    }
}

impl fmt::Debug for Ctx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ctx")
            .field("repo_dir", &self.repo_dir)
            .field("state_dir", &self.state_dir)
            .field("cache_dir", &self.cache_dir)
            .field("platform", &self.platform)
            .field("dry_run", &self.dry_run)
            .field("strict", &self.strict)
            .field("force", &self.force)
            .field(
                "github_token",
                &self.github_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish_non_exhaustive()
    }
}
