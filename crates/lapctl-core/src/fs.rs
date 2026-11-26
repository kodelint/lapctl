//! Filesystem abstraction rooted at a configurable `HOME` directory.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{CoreError, CoreResult};

/// Trait abstracting all filesystem access so tests can target a temporary `HOME`.
pub trait Fs: Send + Sync {
    /// Return the configured home directory.
    fn home_dir(&self) -> &Path;

    /// Expand a leading `~` or `~/` using [`Fs::home_dir`].
    fn expand_tilde(&self, raw: &str) -> PathBuf {
        if raw == "~" {
            return self.home_dir().to_path_buf();
        }
        if let Some(rest) = raw.strip_prefix("~/") {
            return self.home_dir().join(rest);
        }
        PathBuf::from(raw)
    }

    /// Return true if a path or symlink exists (does not follow broken symlinks).
    fn exists(&self, path: &Path) -> bool;

    /// Return true if path exists and is a regular file (follows symlinks).
    fn is_file(&self, path: &Path) -> bool;

    /// Return true if path exists and is a directory (follows symlinks).
    fn is_dir(&self, path: &Path) -> bool;

    /// Return true if path is a symbolic link.
    fn is_symlink(&self, path: &Path) -> bool;

    /// Read raw bytes from a file.
    fn read(&self, path: &Path) -> CoreResult<Vec<u8>>;

    /// Read UTF-8 text from a file.
    fn read_to_string(&self, path: &Path) -> CoreResult<String>;

    /// Write raw bytes to a file, creating parent directories if needed.
    fn write(&self, path: &Path, content: &[u8]) -> CoreResult<()>;

    /// Create a directory and all missing parent directories.
    fn create_dir_all(&self, path: &Path) -> CoreResult<()>;

    /// Remove a regular file or symlink.
    fn remove_file(&self, path: &Path) -> CoreResult<()>;

    /// Recursively remove a directory.
    fn remove_dir_all(&self, path: &Path) -> CoreResult<()>;

    /// Copy a file from `from` to `to`.
    fn copy_file(&self, from: &Path, to: &Path) -> CoreResult<()>;

    /// Rename or move a file or directory.
    fn rename(&self, from: &Path, to: &Path) -> CoreResult<()>;

    /// Create a symbolic link at `link` pointing to `target`.
    fn symlink(&self, target: &Path, link: &Path) -> CoreResult<()>;

    /// Read the target path of a symbolic link.
    fn read_link(&self, path: &Path) -> CoreResult<PathBuf>;

    /// Set Unix permission mode bits (for example `0o600` or `0o755`).
    fn set_permissions(&self, path: &Path, mode: u32) -> CoreResult<()>;

    /// Read Unix permission mode bits masked to `0o777`.
    fn permissions(&self, path: &Path) -> CoreResult<u32>;

    /// List direct entries inside a directory.
    fn read_dir(&self, path: &Path) -> CoreResult<Vec<PathBuf>>;
}

/// Real filesystem implementation backed by `std::fs` with a configurable `HOME`.
#[derive(Debug, Clone)]
pub struct LocalFs {
    home_dir: PathBuf,
}

impl LocalFs {
    /// Create a [`LocalFs`] rooted at the given home directory.
    pub fn new(home_dir: impl Into<PathBuf>) -> Self {
        Self {
            home_dir: home_dir.into(),
        }
    }

    /// Create a [`LocalFs`] rooted at the current process `HOME` environment variable.
    pub fn from_env() -> CoreResult<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| CoreError::Other("HOME environment variable is not set".into()))?;
        Ok(Self::new(home))
    }
}

fn map_io(path: &Path, source: std::io::Error) -> CoreError {
    CoreError::Io {
        path: path.to_path_buf(),
        source,
    }
}

impl Fs for LocalFs {
    fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    fn exists(&self, path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok()
    }

    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn is_symlink(&self, path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
    }

    fn read(&self, path: &Path) -> CoreResult<Vec<u8>> {
        fs::read(path).map_err(|e| map_io(path, e))
    }

    fn read_to_string(&self, path: &Path) -> CoreResult<String> {
        fs::read_to_string(path).map_err(|e| map_io(path, e))
    }

    fn write(&self, path: &Path, content: &[u8]) -> CoreResult<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| map_io(parent, e))?;
        }
        fs::write(path, content).map_err(|e| map_io(path, e))
    }

    fn create_dir_all(&self, path: &Path) -> CoreResult<()> {
        fs::create_dir_all(path).map_err(|e| map_io(path, e))
    }

    fn remove_file(&self, path: &Path) -> CoreResult<()> {
        fs::remove_file(path).map_err(|e| map_io(path, e))
    }

    fn remove_dir_all(&self, path: &Path) -> CoreResult<()> {
        fs::remove_dir_all(path).map_err(|e| map_io(path, e))
    }

    fn copy_file(&self, from: &Path, to: &Path) -> CoreResult<()> {
        if let Some(parent) = to.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| map_io(parent, e))?;
        }
        fs::copy(from, to).map_err(|e| map_io(to, e))?;
        Ok(())
    }

    fn rename(&self, from: &Path, to: &Path) -> CoreResult<()> {
        if let Some(parent) = to.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| map_io(parent, e))?;
        }
        fs::rename(from, to).map_err(|e| map_io(to, e))
    }

    fn symlink(&self, target: &Path, link: &Path) -> CoreResult<()> {
        if let Some(parent) = link.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| map_io(parent, e))?;
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).map_err(|e| map_io(link, e))
        }
        #[cfg(not(unix))]
        {
            let _ = (target, link);
            Err(CoreError::UnsupportedPlatform(
                "symlinks require Unix".into(),
            ))
        }
    }

    fn read_link(&self, path: &Path) -> CoreResult<PathBuf> {
        fs::read_link(path).map_err(|e| map_io(path, e))
    }

    fn set_permissions(&self, path: &Path, mode: u32) -> CoreResult<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = fs::Permissions::from_mode(mode);
            fs::set_permissions(path, perms).map_err(|e| map_io(path, e))
        }
        #[cfg(not(unix))]
        {
            let _ = (path, mode);
            Ok(())
        }
    }

    fn permissions(&self, path: &Path) -> CoreResult<u32> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = fs::symlink_metadata(path).map_err(|e| map_io(path, e))?;
            Ok(meta.permissions().mode() & 0o777)
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            Ok(0o644)
        }
    }

    fn read_dir(&self, path: &Path) -> CoreResult<Vec<PathBuf>> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(path).map_err(|e| map_io(path, e))? {
            let entry = entry.map_err(|e| map_io(path, e))?;
            entries.push(entry.path());
        }
        entries.sort();
        Ok(entries)
    }
}
