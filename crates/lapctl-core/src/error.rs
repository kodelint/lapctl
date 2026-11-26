//! Core error types shared across `lapctl` crates.

use std::path::PathBuf;
use thiserror::Error;

/// Convenience result alias using [`CoreError`].
pub type CoreResult<T> = Result<T, CoreError>;

/// Errors produced by core contracts, installers, filesystem operations, and the engine.
#[derive(Debug, Error)]
pub enum CoreError {
    /// Filesystem I/O failure.
    #[error("filesystem error at {path}: {source}")]
    Io {
        /// Path that failed.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// External command exited with a non-zero status.
    #[error("command `{program}` failed with exit code {code}: {stderr}")]
    CommandFailed {
        /// Executable name.
        program: String,
        /// Process exit code.
        code: i32,
        /// Captured standard error.
        stderr: String,
    },

    /// Required executable was not found on PATH.
    #[error("command `{program}` not found on PATH")]
    CommandNotFound {
        /// Executable name.
        program: String,
    },

    /// Resource dependency graph contains a cycle.
    #[error("dependency cycle detected involving resource `{resource}`")]
    DependencyCycle {
        /// One resource ID participating in the cycle.
        resource: String,
    },

    /// Downloaded or installed artifact failed SHA256 verification.
    #[error("checksum mismatch for {id}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        /// Resource ID or artifact name.
        id: String,
        /// Expected hex SHA256 digest.
        expected: String,
        /// Observed hex SHA256 digest.
        actual: String,
    },

    /// A resource declared in config has no matching entry in `lapctl.lock`.
    #[error("missing lock entry for `{id}` on platform `{platform}`; run `lapctl lock`")]
    MissingLockEntry {
        /// Resource ID.
        id: String,
        /// Target platform triple.
        platform: String,
    },

    /// Preflight check for an installer or resource failed.
    #[error("preflight failed for {component}: {reason}")]
    PreflightFailed {
        /// Tool or installer name.
        component: String,
        /// Human-readable reason and fix hint.
        reason: String,
    },

    /// A managed file was modified locally outside `lapctl`.
    #[error("local drift detected for `{id}`: {reason}")]
    DriftDetected {
        /// Resource ID.
        id: String,
        /// Details of the drift.
        reason: String,
    },

    /// Action violated a secret safety rule (deny-list, TTY check, or permissions).
    #[error("secret policy violation: {0}")]
    SecretPolicyViolation(String),

    /// Configuration or input data is invalid.
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    /// Requested platform is not supported.
    #[error("unsupported platform: {0}")]
    UnsupportedPlatform(String),

    /// Network or remote resolution error.
    #[error("network error: {0}")]
    Network(String),

    /// Archive extraction error.
    #[error("archive error: {0}")]
    Archive(String),

    /// Generic error for cases outside the variants above.
    #[error("{0}")]
    Other(String),
}
