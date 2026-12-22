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
    /// 64-bit x86 Linux (glibc) target triple.
    pub const X86_64_UNKNOWN_LINUX_GNU: &'static str = "x86_64-unknown-linux-gnu";
    /// 64-bit ARM Linux (glibc) target triple.
    pub const AARCH64_UNKNOWN_LINUX_GNU: &'static str = "aarch64-unknown-linux-gnu";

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
            ("x86_64", "linux") => Self::X86_64_UNKNOWN_LINUX_GNU.to_string(),
            ("aarch64", "linux") => Self::AARCH64_UNKNOWN_LINUX_GNU.to_string(),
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

    /// Return true if this platform is Linux.
    pub fn is_linux(&self) -> bool {
        self.triple.contains("linux")
    }

    /// Return true if `os_filter` allows this platform.
    ///
    /// An empty filter matches every platform. Non-empty entries match `"macos"`, `"darwin"`,
    /// `"linux"`, or an exact Rust target triple (for example `"x86_64-unknown-linux-gnu"`).
    pub fn matches_os_filter(&self, os_filter: &[String]) -> bool {
        if os_filter.is_empty() {
            return true;
        }
        os_filter.iter().any(|raw| {
            let entry = raw.trim().to_ascii_lowercase();
            match entry.as_str() {
                "macos" | "darwin" => self.is_macos(),
                "linux" => self.is_linux(),
                other => other == self.triple.to_ascii_lowercase(),
            }
        })
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.triple)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_platform_helpers_and_os_filters() {
        let mac = Platform::new(Platform::AARCH64_APPLE_DARWIN);
        let linux_x64 = Platform::new(Platform::X86_64_UNKNOWN_LINUX_GNU);
        let linux_arm = Platform::new(Platform::AARCH64_UNKNOWN_LINUX_GNU);

        assert!(mac.is_macos());
        assert!(!mac.is_linux());
        assert_eq!(mac.os_name(), "darwin");

        assert!(linux_x64.is_linux());
        assert!(!linux_x64.is_macos());
        assert_eq!(linux_x64.os_name(), "linux");
        assert_eq!(linux_x64.rust_arch(), "x86_64");
        assert_eq!(linux_x64.short_arch(), "amd64");

        assert!(linux_arm.is_linux());
        assert_eq!(linux_arm.rust_arch(), "aarch64");
        assert_eq!(linux_arm.short_arch(), "arm64");

        assert!(mac.matches_os_filter(&[]));
        assert!(linux_x64.matches_os_filter(&[]));
        assert!(mac.matches_os_filter(&["macos".into()]));
        assert!(mac.matches_os_filter(&["darwin".into()]));
        assert!(!mac.matches_os_filter(&["linux".into()]));
        assert!(linux_x64.matches_os_filter(&["linux".into()]));
        assert!(!linux_x64.matches_os_filter(&["macos".into()]));
        assert!(linux_x64.matches_os_filter(&["x86_64-unknown-linux-gnu".into()]));
        assert!(!linux_arm.matches_os_filter(&["x86_64-unknown-linux-gnu".into()]));
    }
}
