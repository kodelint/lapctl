//! Target platform identification and URL template variables.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Target operating system and CPU architecture.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Platform {
    /// Rust-style target triple, such as `aarch64-apple-darwin`.
    triple: String,
}

impl Platform {
    /// Apple Silicon macOS target triple.
    pub const AARCH64_APPLE_DARWIN: &'static str = "aarch64-apple-darwin";
    /// Intel macOS target triple.
    pub const X86_64_APPLE_DARWIN: &'static str = "x86_64-apple-darwin";

    /// Create a platform from a target triple.
    pub fn new(triple: impl Into<String>) -> Self {
        Self {
            triple: triple.into(),
        }
    }

    /// Detect the current host platform at compile time.
    pub fn current() -> Self {
        let arch = std::env::consts::ARCH;
        let os = std::env::consts::OS;
        let triple = match (arch, os) {
            ("aarch64", "macos") => Self::AARCH64_APPLE_DARWIN.to_string(),
            ("x86_64", "macos") => Self::X86_64_APPLE_DARWIN.to_string(),
            _ => format!("{arch}-unknown-{os}"),
        };
        Self { triple }
    }

    /// Return the target triple string.
    pub fn triple(&self) -> &str {
        &self.triple
    }

    /// Return the short OS name used in download URLs (`darwin` or `linux`).
    pub fn os_name(&self) -> &str {
        if self.triple.contains("darwin") {
            "darwin"
        } else if self.triple.contains("linux") {
            "linux"
        } else {
            "unknown"
        }
    }

    /// Return the Rust architecture string (`aarch64` or `x86_64`).
    pub fn rust_arch(&self) -> &str {
        if self.triple.starts_with("aarch64") {
            "aarch64"
        } else if self.triple.starts_with("x86_64") {
            "x86_64"
        } else {
            "unknown"
        }
    }

    /// Return the Go/Kubernetes style architecture string (`arm64` or `amd64`).
    pub fn short_arch(&self) -> &str {
        if self.triple.starts_with("aarch64") {
            "arm64"
        } else if self.triple.starts_with("x86_64") {
            "amd64"
        } else {
            "unknown"
        }
    }

    /// Return true if this platform is macOS.
    pub fn is_macos(&self) -> bool {
        self.triple.contains("darwin")
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.triple)
    }
}
