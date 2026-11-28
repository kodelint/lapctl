//! Core contracts, traits, dependency graph, and execution engine for `lapctl`.
//!
//! All other crates in the workspace depend on these types. Changes after M0
//! require an ADR in `docs/adr/`.

pub mod command;
pub mod ctx;
pub mod engine;
pub mod error;
pub mod fs;
pub mod hash;
pub mod installer;
pub mod platform;
pub mod resource;
pub mod secrets;

pub use command::{
    CommandOutput, CommandRunner, CommandSpec, FakeCommandRunner, SystemCommandRunner,
};
pub use ctx::Ctx;
pub use engine::{ApplyEvent, DependencyGraph, Engine};
pub use error::{CoreError, CoreResult};
pub use fs::{Fs, LocalFs};
pub use hash::{
    FingerprintDiff, FingerprintDiffKind, FingerprintEntry, MachineFingerprint, diff_fingerprints,
    sha256_bytes, sha256_file,
};
pub use installer::{Installer, InstallerKind, LockedPackage, ObservedPackage, PackageSpec};
pub use platform::Platform;
pub use resource::{
    ActionKind, ApplyOutcome, ApplyReport, ObservedResource, Plan, PlanCounts, PlannedAction,
    Resource, ResourceId, ResourceKind, ResourceResult,
};
pub use secrets::SecretProvider;
