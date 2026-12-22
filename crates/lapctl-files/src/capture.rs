//! Onboarding existing dotfiles and app configs into the repository (`lapctl capture`).

use std::path::{Path, PathBuf};

use lapctl_config::{DotfileConfig, DotfilesFile, FileMode, parse_yaml};
use lapctl_core::{CoreError, CoreResult, Fs};

/// Outcome of capturing an existing file into the config repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureResult {
    /// Original home-relative path (for example `~/.zshrc`).
    pub target_path: String,
    /// Repo-relative source path where the file was stored.
    pub repo_source: String,
    /// Mode recorded in `dotfiles.yaml`.
    pub mode: FileMode,
}

/// Known shortcut targets for `lapctl capture <app>`.
pub fn known_app_config_path(name: &str) -> Option<&'static str> {
    match name {
        "ghostty" => Some("~/.config/ghostty/config"),
        "zed" => Some("~/.config/zed/settings.json"),
        "starship" => Some("~/.config/starship.toml"),
        "git" => Some("~/.gitconfig"),
        "zsh" => Some("~/.zshrc"),
        _ => None,
    }
}

/// Adopt an existing file or known app config into `repo_dir`.
///
/// Refuses any path on `deny_paths`, copies the file into `repo_dir/files/...`,
/// registers it in `dotfiles.yaml`, and replaces the original with a symlink in `link` mode.
pub fn capture_path(
    repo_dir: &Path,
    target_or_app: &str,
    mode: FileMode,
    deny_paths: &[PathBuf],
    fs: &dyn Fs,
) -> CoreResult<CaptureResult> {
    let raw_target = known_app_config_path(target_or_app).unwrap_or(target_or_app);
    let expanded = fs.expand_tilde(raw_target);

    for denied in deny_paths {
        if expanded == *denied {
            return Err(CoreError::SecretPolicyViolation(format!(
                "refusing to capture `{raw_target}` because it is on the secret deny-list"
            )));
        }
    }

    if !fs.exists(&expanded) {
        return Err(CoreError::InvalidConfig(format!(
            "cannot capture `{raw_target}`: file does not exist at {}",
            expanded.display()
        )));
    }
    if fs.is_dir(&expanded) {
        return Err(CoreError::InvalidConfig(format!(
            "refusing to capture whole directory `{raw_target}`; capture individual config files instead"
        )));
    }

    let rel_under_home = expanded.strip_prefix(fs.home_dir()).unwrap_or(&expanded);
    let rel_str = rel_under_home
        .to_string_lossy()
        .trim_start_matches('/')
        .to_string();
    let repo_source = if known_app_config_path(target_or_app).is_some()
        && !matches!(target_or_app, "git" | "zsh")
    {
        format!(
            "apps/{target_or_app}/{}",
            expanded
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("config")
        )
    } else {
        format!("files/{rel_str}")
    };

    let dest_in_repo = repo_dir.join(&repo_source);
    let bytes = fs.read(&expanded)?;
    fs.write(&dest_in_repo, &bytes)?;

    // Update dotfiles.yaml cleanly.
    let dotfiles_yaml = repo_dir.join("dotfiles.yaml");
    let mut file: DotfilesFile = if fs.exists(&dotfiles_yaml) {
        let raw = fs.read_to_string(&dotfiles_yaml)?;
        parse_yaml("dotfiles.yaml", &raw).map_err(|e| CoreError::InvalidConfig(e.to_string()))?
    } else {
        DotfilesFile::default()
    };

    let normalized_target = if raw_target.starts_with("~/") {
        raw_target.to_string()
    } else if let Ok(rel) = expanded.strip_prefix(fs.home_dir()) {
        format!("~/{}", rel.display())
    } else {
        raw_target.to_string()
    };

    let entry = DotfileConfig {
        path: normalized_target.clone(),
        source: repo_source.clone(),
        mode,
        permissions: None,
        os: Vec::new(),
    };

    if let Some(existing) = file
        .dotfiles
        .iter_mut()
        .find(|d| d.path == normalized_target)
    {
        *existing = entry;
    } else {
        file.dotfiles.push(entry);
    }

    let serialized = serde_saphyr::to_string(&file)
        .map_err(|e| CoreError::Other(format!("failed to serialize dotfiles.yaml: {e}")))?;
    fs.write(&dotfiles_yaml, serialized.as_bytes())?;

    // In link mode, replace the original file with a symlink into the repo.
    if mode == FileMode::Link {
        fs.remove_file(&expanded)?;
        fs.symlink(&dest_in_repo, &expanded)?;
    }

    Ok(CaptureResult {
        target_path: normalized_target,
        repo_source,
        mode,
    })
}

#[cfg(test)]
mod tests {
    use lapctl_core::LocalFs;

    use super::*;

    #[test]
    fn captures_app_config_and_replaces_with_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let fs = LocalFs::new(tmp.path());
        let repo = tmp.path().join("repo");
        fs.create_dir_all(&repo).unwrap();

        let ghostty_cfg = fs.expand_tilde("~/.config/ghostty/config");
        fs.write(&ghostty_cfg, b"font-size = 14\n").unwrap();

        let result = capture_path(&repo, "ghostty", FileMode::Link, &[], &fs).unwrap();
        assert_eq!(result.target_path, "~/.config/ghostty/config");
        assert_eq!(result.repo_source, "apps/ghostty/config");
        assert!(fs.exists(&repo.join("apps/ghostty/config")));
        assert!(fs.is_symlink(&ghostty_cfg));
        assert!(fs.exists(&repo.join("dotfiles.yaml")));
    }

    #[test]
    fn capture_refuses_secret_deny_list_path() {
        let tmp = tempfile::tempdir().unwrap();
        let fs = LocalFs::new(tmp.path());
        let repo = tmp.path().join("repo");
        let aws = fs.expand_tilde("~/.aws/credentials");
        fs.write(&aws, b"aws_secret_access_key=LAPCTL_CANARY_9f2c\n")
            .unwrap();

        let err =
            capture_path(&repo, "~/.aws/credentials", FileMode::Link, &[aws], &fs).unwrap_err();
        assert!(matches!(err, CoreError::SecretPolicyViolation(_)));
    }
}
