//! Dotfile delivery (`link`, `render`, `copy`), local drift detection, macOS plist sync,
//! and `lapctl capture`.

pub mod capture;
pub mod diff;
pub mod dotfile;
pub mod plist_sync;

pub use capture::{CaptureResult, capture_path};
pub use diff::{count_changed_lines, unified_diff};
pub use dotfile::DotfileResource;
pub use plist_sync::{PlistResource, normalize_plist_xml};
