//! Secret deny-list, repository scanner (`lapctl scan`), and git pre-commit hook installer.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use lapctl_config::SecretsFile;
use lapctl_core::{CommandRunner, CommandSpec, CoreResult, Fs};
use regex::Regex;
use serde::{Deserialize, Serialize};

/// Single finding reported by `lapctl scan` (never contains secret values).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanFinding {
    /// Repository-relative file path.
    pub path: String,
    /// 1-based line number (`0` for filename-level violations).
    pub line: usize,
    /// Rule identifier describing why the file was flagged.
    pub rule: String,
}

/// Build the expanded secret deny-list from `secrets.yaml` plus built-in sensitive paths.
pub fn build_deny_list(secrets: &SecretsFile, fs: &dyn Fs) -> Vec<PathBuf> {
    let mut paths = vec![fs.expand_tilde(&secrets.secrets_file)];
    for sf in &secrets.secret_files {
        paths.push(fs.expand_tilde(&sf.path));
    }
    for default_sensitive in [
        "~/.config/lapctl/secrets.env",
        "~/.aws/credentials",
        "~/.ssh/id_rsa",
        "~/.ssh/id_ed25519",
    ] {
        let p = fs.expand_tilde(default_sensitive);
        if !paths.contains(&p) {
            paths.push(p);
        }
    }
    paths
}

struct SecretPattern {
    rule: &'static str,
    regex: Regex,
}

fn secret_patterns() -> &'static [SecretPattern] {
    static PATTERNS: OnceLock<Vec<SecretPattern>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        let specs = [
            ("aws_access_key", r"\bAKIA[0-9A-Z]{16}\b"),
            ("github_token", r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b"),
            ("github_pat", r"\bgithub_pat_[A-Za-z0-9_]{20,}\b"),
            ("anthropic_key", r"\bsk-ant-[A-Za-z0-9_-]{16,}\b"),
            ("openai_key", r"\bsk-(?:proj-)?[A-Za-z0-9_-]{20,}\b"),
            ("private_key_pem", r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----"),
            ("lapctl_canary", r"\bLAPCTL_CANARY_[A-Za-z0-9_]+\b"),
            (
                "hardcoded_secret_assignment",
                r#"(?i)\b(?:ANTHROPIC_API_KEY|OPENAI_API_KEY|GITHUB_TOKEN|NPM_TOKEN|AWS_SECRET_ACCESS_KEY)\s*[:=]\s*['"]?[A-Za-z0-9_./+=-]{8,}['"]?"#,
            ),
        ];
        specs
            .into_iter()
            .filter_map(|(rule, pat)| Regex::new(pat).ok().map(|regex| SecretPattern { rule, regex }))
            .collect()
    })
}

fn is_denied_filename(path: &Path) -> bool {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let lower = name.to_ascii_lowercase();
    lower == "secrets.env"
        || lower == ".env"
        || lower.starts_with(".env.")
        || lower == "id_rsa"
        || lower == "id_ed25519"
        || lower == "credentials"
        || std::path::Path::new(&lower)
            .extension()
            .is_some_and(|e| e == "pem" || e == "key")
}

/// Scan a specific list of files inside `repo_dir` for leaked secrets.
pub fn scan_files(repo_dir: &Path, files: &[PathBuf], fs: &dyn Fs) -> CoreResult<Vec<ScanFinding>> {
    let mut findings = Vec::new();
    let patterns = secret_patterns();

    for file in files {
        if !fs.is_file(file) {
            continue;
        }
        let rel = file
            .strip_prefix(repo_dir)
            .unwrap_or(file)
            .display()
            .to_string();

        if is_denied_filename(file) {
            findings.push(ScanFinding {
                path: rel.clone(),
                line: 0,
                rule: "denied_secret_filename".into(),
            });
        }

        let Ok(content) = fs.read_to_string(file) else {
            continue;
        };

        for (idx, line) in content.lines().enumerate() {
            // Allow env-var references like `${NPM_TOKEN}` in tracked configs.
            if line.contains("${") {
                continue;
            }
            for pat in patterns {
                if pat.regex.is_match(line) {
                    findings.push(ScanFinding {
                        path: rel.clone(),
                        line: idx + 1,
                        rule: pat.rule.to_string(),
                    });
                }
            }
        }
    }

    findings.sort_by(|a, b| (&a.path, a.line, &a.rule).cmp(&(&b.path, b.line, &b.rule)));
    Ok(findings)
}

/// Recursively scan all files inside `repo_dir` (skipping `.git` and `target`).
pub fn scan_repo(repo_dir: &Path, fs: &dyn Fs) -> CoreResult<Vec<ScanFinding>> {
    let mut files = Vec::new();
    collect_files(repo_dir, fs, &mut files)?;
    scan_files(repo_dir, &files, fs)
}

/// Scan only git-staged files inside `repo_dir` (used by the pre-commit hook).
pub fn scan_staged_files(
    repo_dir: &Path,
    runner: &dyn CommandRunner,
    fs: &dyn Fs,
) -> CoreResult<Vec<ScanFinding>> {
    let cmd = CommandSpec::new("git")
        .args(["diff", "--cached", "--name-only", "--diff-filter=ACMR"])
        .current_dir(repo_dir);
    let out = runner.run(&cmd)?;
    if !out.success() {
        return scan_repo(repo_dir, fs);
    }
    let files: Vec<PathBuf> = out
        .stdout_str()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|rel| repo_dir.join(rel.trim()))
        .collect();
    scan_files(repo_dir, &files, fs)
}

fn collect_files(dir: &Path, fs: &dyn Fs, out: &mut Vec<PathBuf>) -> CoreResult<()> {
    if !fs.is_dir(dir) {
        return Ok(());
    }
    for entry in fs.read_dir(dir)? {
        let name = entry.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if matches!(name, ".git" | "target") {
            continue;
        }
        if fs.is_dir(&entry) {
            collect_files(&entry, fs, out)?;
        } else if fs.is_file(&entry) {
            out.push(entry);
        }
    }
    Ok(())
}

/// Install a git pre-commit hook running `lapctl scan --staged`.
pub fn install_pre_commit_hook(repo_dir: &Path, fs: &dyn Fs) -> CoreResult<PathBuf> {
    let hook_path = repo_dir.join(".git/hooks/pre-commit");
    let script = "#!/bin/sh\n# Managed by lapctl init\nset -e\nif command -v lapctl >/dev/null 2>&1; then\n  lapctl scan --staged --repo \"$(git rev-parse --show-toplevel)\"\nfi\n";
    fs.write(&hook_path, script.as_bytes())?;
    fs.set_permissions(&hook_path, 0o755)?;
    Ok(hook_path)
}

/// Ensure `.gitignore` covers secret files and local state.
pub fn update_gitignore_for_secrets(repo_dir: &Path, fs: &dyn Fs) -> CoreResult<()> {
    let gitignore = repo_dir.join(".gitignore");
    let mut content = if fs.exists(&gitignore) {
        fs.read_to_string(&gitignore)?
    } else {
        String::new()
    };

    let entries = [
        "secrets.env",
        ".env",
        ".env.*",
        "*.pem",
        "*.key",
        "state.json",
    ];
    for entry in entries {
        if !content.lines().any(|l| l.trim() == entry) {
            if !content.is_empty() && !content.ends_with('\n') {
                content.push('\n');
            }
            content.push_str(entry);
            content.push('\n');
        }
    }
    fs.write(&gitignore, content.as_bytes())
}

#[cfg(test)]
mod tests {
    use lapctl_core::LocalFs;

    use super::*;

    #[test]
    fn detects_canary_and_allows_env_placeholder_references() {
        let tmp = tempfile::tempdir().unwrap();
        let fs = LocalFs::new(tmp.path());
        let repo = tmp.path().join("repo");

        fs.write(
            &repo.join("files/.npmrc"),
            b"//registry.npmjs.org/:_authToken=${NPM_TOKEN}\n",
        )
        .unwrap();
        fs.write(
            &repo.join("files/leaked.txt"),
            b"export GITHUB_TOKEN=LAPCTL_CANARY_9f2c\n",
        )
        .unwrap();

        let findings = scan_repo(&repo, &fs).unwrap();
        assert!(!findings.is_empty(), "expected canary secret to be flagged");
        assert!(findings.iter().all(|f| f.path == "files/leaked.txt"));
        assert!(
            findings
                .iter()
                .all(|f| !f.rule.contains("LAPCTL_CANARY_9f2c"))
        );
    }

    #[test]
    fn installs_executable_pre_commit_hook_and_gitignore() {
        let tmp = tempfile::tempdir().unwrap();
        let fs = LocalFs::new(tmp.path());
        let repo = tmp.path().join("repo");
        fs.create_dir_all(&repo.join(".git/hooks")).unwrap();

        let hook = install_pre_commit_hook(&repo, &fs).unwrap();
        assert_eq!(fs.permissions(&hook).unwrap(), 0o755);
        update_gitignore_for_secrets(&repo, &fs).unwrap();
        let gi = fs.read_to_string(&repo.join(".gitignore")).unwrap();
        assert!(gi.contains("secrets.env"));
    }
}
