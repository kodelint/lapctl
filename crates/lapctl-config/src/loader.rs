//! Configuration loader, YAML error formatter, and profile/host overlay merger.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use lapctl_core::{Fs, InstallerKind, PackageSpec, Platform};
use miette::NamedSource;
use serde::de::DeserializeOwned;

use crate::error::{ConfigError, ConfigResult, YamlDiagnostic, did_you_mean, line_col_to_span};
use crate::schema::{
    AppConfig, AppsFile, DotfileConfig, DotfilesFile, PackageConfig, PackagesFile,
    PostInstallHookConfig, ProfileOverlay, ProfileSpec, RootConfig, SecretsFile, ToolchainsConfig,
};

/// Options controlling how a repository configuration is loaded.
#[derive(Debug, Clone, Default)]
pub struct LoadOptions {
    /// Explicit profile override (falls back to `root.default_profile`).
    pub profile: Option<String>,
    /// Hostname for optional host overlays (if `None`, no host overlay is applied).
    pub hostname: Option<String>,
}

/// Fully merged, validated configuration for one laptop profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedConfig {
    /// Root path of the config repository.
    pub repo_dir: PathBuf,
    /// Active profile name.
    pub profile: String,
    /// Active hostname used for host overlay lookup, if any.
    pub hostname: Option<String>,
    /// Merged template variables.
    pub variables: BTreeMap<String, String>,
    /// Merged language toolchains.
    pub toolchains: ToolchainsConfig,
    /// Merged package specs (including packages declared inside `apps.yaml`).
    pub packages: Vec<PackageSpec>,
    /// Merged regular dotfiles.
    pub dotfiles: Vec<DotfileConfig>,
    /// Merged apps.
    pub apps: Vec<AppConfig>,
    /// Merged post-install hooks.
    pub hooks: Vec<PostInstallHookConfig>,
    /// Merged secrets requirements.
    pub secrets: SecretsFile,
}

impl LoadedConfig {
    /// Return package names declared under more than one installer (for example both `cargo` and `brew`).
    pub fn duplicate_package_names(&self) -> Vec<(String, Vec<InstallerKind>)> {
        collect_duplicate_package_names(self.packages.iter())
    }

    /// Return package names declared under more than one installer that apply to `platform`.
    pub fn duplicate_package_names_for(
        &self,
        platform: &Platform,
    ) -> Vec<(String, Vec<InstallerKind>)> {
        collect_duplicate_package_names(self.packages.iter().filter(|pkg| pkg.applies_to(platform)))
    }
}

fn collect_duplicate_package_names<'a>(
    packages: impl Iterator<Item = &'a PackageSpec>,
) -> Vec<(String, Vec<InstallerKind>)> {
    let mut by_name: BTreeMap<&'a str, Vec<InstallerKind>> = BTreeMap::new();
    for pkg in packages {
        let entry = by_name.entry(pkg.name.as_str()).or_default();
        if !entry.contains(&pkg.installer) {
            entry.push(pkg.installer);
        }
    }
    by_name
        .into_iter()
        .filter(|(_, kinds)| kinds.len() > 1)
        .map(|(name, kinds)| (name.to_string(), kinds))
        .collect()
}

/// Parse a YAML file with strict schema checking and rich `miette` diagnostics.
pub fn parse_yaml<T: DeserializeOwned>(filename: &str, content: &str) -> ConfigResult<T> {
    if content.trim().is_empty() {
        return serde_saphyr::from_str("{}")
            .map_err(|err| format_yaml_error(filename, content, &err));
    }
    serde_saphyr::from_str(content).map_err(|err| format_yaml_error(filename, content, &err))
}

fn format_yaml_error(filename: &str, content: &str, err: &serde_saphyr::Error) -> ConfigError {
    let raw = err.to_string();
    let (line, col) = extract_line_col(&raw);

    if raw.contains("unknown variant")
        && raw.contains("cargo")
        && raw.contains("brew")
        && let Some(bad) = extract_backticked_after(&raw, "unknown variant ")
    {
        let suggestion = did_you_mean(bad, InstallerKind::ALL);
        let label = match suggestion {
            Some(s) => format!("did you mean `{s}`?"),
            None => "invalid installer".to_string(),
        };
        return ConfigError::Yaml(Box::new(YamlDiagnostic {
            message: format!("unknown installer `{bad}`"),
            src: NamedSource::new(filename, content.to_string()),
            span: line_col_to_span(content, line, col, Some(bad)),
            label,
            help: Some(format!(
                "valid installers are {}",
                InstallerKind::ALL.join(", ")
            )),
        }));
    }

    if raw.contains("unknown field")
        && let Some(bad) = extract_backticked_after(&raw, "unknown field ")
    {
        let expected = extract_expected_list(&raw);
        let suggestion = did_you_mean(bad, &expected);
        let label = match suggestion {
            Some(s) => format!("did you mean `{s}`?"),
            None => "unknown key".to_string(),
        };
        let help = if expected.is_empty() {
            Some("remove the unknown key or check the JSON Schema".to_string())
        } else {
            Some(format!("valid keys here are {}", expected.join(", ")))
        };
        return ConfigError::Yaml(Box::new(YamlDiagnostic {
            message: format!("unknown field `{bad}`"),
            src: NamedSource::new(filename, content.to_string()),
            span: line_col_to_span(content, line, col, Some(bad)),
            label,
            help,
        }));
    }

    ConfigError::Yaml(Box::new(YamlDiagnostic {
        message: clean_yaml_message(&raw),
        src: NamedSource::new(filename, content.to_string()),
        span: line_col_to_span(content, line, col, None),
        label: "invalid YAML here".to_string(),
        help: Some(format!(
            "check `{filename}` around line {line}, column {col}"
        )),
    }))
}

fn clean_yaml_message(raw: &str) -> String {
    raw.lines().next().unwrap_or(raw).trim().to_string()
}

fn extract_line_col(msg: &str) -> (usize, usize) {
    let lower = msg.to_ascii_lowercase();
    if let Some(pos) = lower.find("line ") {
        let rest = &lower[pos + 5..];
        let line = parse_leading_usize(rest).unwrap_or(1);
        let col = rest
            .find("col")
            .and_then(|c| {
                let after = &rest[c..];
                after
                    .find(|ch: char| ch.is_ascii_digit())
                    .and_then(|d| parse_leading_usize(&after[d..]))
            })
            .unwrap_or(1);
        return (line, col);
    }
    (1, 1)
}

fn parse_leading_usize(s: &str) -> Option<usize> {
    let digits: String = s.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

fn extract_backticked_after<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let idx = text.find(prefix)?;
    let rest = &text[idx + prefix.len()..];
    let start = rest.find('`')? + 1;
    let end = rest[start..].find('`')?;
    Some(&rest[start..start + end])
}

fn extract_expected_list(text: &str) -> Vec<&str> {
    let Some(idx) = text.find("expected") else {
        return Vec::new();
    };
    let rest = &text[idx..];
    let mut out = Vec::new();
    let mut slice = rest;
    while let Some(s) = slice.find('`') {
        let after = &slice[s + 1..];
        let Some(e) = after.find('`') else { break };
        out.push(&after[..e]);
        slice = &after[e + 1..];
    }
    if out.is_empty()
        && let Some(of_idx) = rest.find("one of ")
    {
        let items = rest[of_idx + 7..].lines().next().unwrap_or("");
        for item in items.split(',') {
            let trimmed = item.trim().trim_matches('`');
            if !trimmed.is_empty() {
                out.push(trimmed);
            }
        }
    }
    out
}

/// Load and merge the full `lapctl` configuration from a repository directory using [`Fs`].
pub fn load_config(repo_dir: &Path, fs: &dyn Fs, opts: &LoadOptions) -> ConfigResult<LoadedConfig> {
    let root_path = repo_dir.join("lapctl.yaml");
    let root: RootConfig = if fs.exists(&root_path) {
        let content = read_text(fs, &root_path)?;
        parse_yaml("lapctl.yaml", &content)?
    } else {
        RootConfig::default()
    };

    let profile = opts
        .profile
        .clone()
        .unwrap_or_else(|| root.default_profile.clone());

    if !root.profiles.is_empty() && !root.profiles.contains_key(&profile) && profile != "base" {
        let mut valid: Vec<&str> = root.profiles.keys().map(String::as_str).collect();
        valid.sort_unstable();
        return Err(ConfigError::UnknownProfile {
            profile,
            help: format!("valid profiles are {}", valid.join(", ")),
        });
    }

    let mut acc = MergeState {
        variables: root.variables.clone(),
        ..MergeState::default()
    };

    load_base_includes(repo_dir, fs, &root, &mut acc)?;

    let mut visited = BTreeSet::new();
    apply_profile_recursive(repo_dir, fs, &root, &profile, &mut visited, &mut acc)?;

    if let Some(host) = &opts.hostname
        && let Some(host_overlay) = root.hosts.get(host)
    {
        apply_overlay(repo_dir, fs, host_overlay, &mut acc)?;
    }

    acc.finalize(repo_dir, profile, opts.hostname.clone())
}

#[derive(Default)]
struct MergeState {
    variables: BTreeMap<String, String>,
    toolchains: ToolchainsConfig,
    pkg_map: BTreeMap<String, PackageConfig>,
    dotfile_map: BTreeMap<String, DotfileConfig>,
    app_map: BTreeMap<String, AppConfig>,
    hook_map: BTreeMap<String, PostInstallHookConfig>,
    secrets: SecretsFile,
}

impl MergeState {
    fn finalize(
        mut self,
        repo_dir: &Path,
        profile: String,
        hostname: Option<String>,
    ) -> ConfigResult<LoadedConfig> {
        let apps: Vec<AppConfig> = self.app_map.into_values().collect();
        for app in &apps {
            if let Some(inst) = &app.install {
                let mut pkg = inst.to_package_config(&app.name);
                if pkg.os.is_empty() && !app.os.is_empty() {
                    pkg.os.clone_from(&app.os);
                }
                self.pkg_map
                    .entry(format!("{}:{}", pkg.installer, pkg.name))
                    .or_insert(pkg);
            }
            for hook in &app.hooks {
                let mut h = hook.clone();
                if h.os.is_empty() && !app.os.is_empty() {
                    h.os.clone_from(&app.os);
                }
                self.hook_map.entry(h.name.clone()).or_insert(h);
            }
        }

        let default_python = self.toolchains.python.as_deref();
        let packages: Vec<PackageSpec> = self
            .pkg_map
            .into_values()
            .map(|p| p.to_spec(default_python))
            .collect();
        let dotfiles: Vec<DotfileConfig> = self.dotfile_map.into_values().collect();
        let hooks: Vec<PostInstallHookConfig> = self.hook_map.into_values().collect();

        validate_loaded(&packages, &hooks)?;

        Ok(LoadedConfig {
            repo_dir: repo_dir.to_path_buf(),
            profile,
            hostname,
            variables: self.variables,
            toolchains: self.toolchains,
            packages,
            dotfiles,
            apps,
            hooks,
            secrets: self.secrets,
        })
    }
}

fn load_base_includes(
    repo_dir: &Path,
    fs: &dyn Fs,
    root: &RootConfig,
    acc: &mut MergeState,
) -> ConfigResult<()> {
    let packages_path = repo_dir.join(&root.includes.packages);
    if fs.exists(&packages_path) {
        let content = read_text(fs, &packages_path)?;
        let file: PackagesFile = parse_yaml(&root.includes.packages, &content)?;
        merge_toolchains(&mut acc.toolchains, &file.toolchains);
        for pkg in file.packages {
            acc.pkg_map
                .insert(format!("{}:{}", pkg.installer, pkg.name), pkg);
        }
        for hook in file.hooks {
            acc.hook_map.insert(hook.name.clone(), hook);
        }
    }

    let dotfiles_path = repo_dir.join(&root.includes.dotfiles);
    if fs.exists(&dotfiles_path) {
        let content = read_text(fs, &dotfiles_path)?;
        let file: DotfilesFile = parse_yaml(&root.includes.dotfiles, &content)?;
        for df in file.dotfiles {
            acc.dotfile_map.insert(df.path.clone(), df);
        }
    }

    let apps_path = repo_dir.join(&root.includes.apps);
    if fs.exists(&apps_path) {
        let content = read_text(fs, &apps_path)?;
        let file: AppsFile = parse_yaml(&root.includes.apps, &content)?;
        for app in file.apps {
            acc.app_map.insert(app.name.clone(), app);
        }
    }

    let secrets_path = repo_dir.join(&root.includes.secrets);
    if fs.exists(&secrets_path) {
        let content = read_text(fs, &secrets_path)?;
        acc.secrets = parse_yaml(&root.includes.secrets, &content)?;
    }

    Ok(())
}

fn apply_profile_recursive(
    repo_dir: &Path,
    fs: &dyn Fs,
    root: &RootConfig,
    name: &str,
    visited: &mut BTreeSet<String>,
    acc: &mut MergeState,
) -> ConfigResult<()> {
    if !visited.insert(name.to_string()) {
        return Ok(());
    }
    let Some(spec) = root.profiles.get(name) else {
        return Ok(());
    };

    match spec {
        ProfileSpec::Files(entries) => {
            for entry in entries {
                if root.profiles.contains_key(entry) {
                    apply_profile_recursive(repo_dir, fs, root, entry, visited, acc)?;
                } else {
                    let path = repo_dir.join(entry);
                    if fs.exists(&path) {
                        let content = read_text(fs, &path)?;
                        let overlay: ProfileOverlay = parse_yaml(entry, &content)?;
                        apply_overlay(repo_dir, fs, &overlay, acc)?;
                    }
                }
            }
        }
        ProfileSpec::Overlay(overlay) => {
            for parent in &overlay.extends {
                apply_profile_recursive(repo_dir, fs, root, parent, visited, acc)?;
            }
            apply_overlay(repo_dir, fs, overlay, acc)?;
        }
    }
    Ok(())
}

fn apply_overlay(
    repo_dir: &Path,
    fs: &dyn Fs,
    overlay: &ProfileOverlay,
    acc: &mut MergeState,
) -> ConfigResult<()> {
    for inc in &overlay.includes {
        let path = repo_dir.join(inc);
        if fs.exists(&path) {
            let content = read_text(fs, &path)?;
            let nested: ProfileOverlay = parse_yaml(inc, &content)?;
            apply_overlay(repo_dir, fs, &nested, acc)?;
        }
    }
    for (k, v) in &overlay.variables {
        acc.variables.insert(k.clone(), v.clone());
    }
    merge_toolchains(&mut acc.toolchains, &overlay.toolchains);
    for pkg in &overlay.packages {
        acc.pkg_map
            .insert(format!("{}:{}", pkg.installer, pkg.name), pkg.clone());
    }
    for df in &overlay.dotfiles {
        acc.dotfile_map.insert(df.path.clone(), df.clone());
    }
    for app in &overlay.apps {
        acc.app_map.insert(app.name.clone(), app.clone());
    }
    for hook in &overlay.hooks {
        acc.hook_map.insert(hook.name.clone(), hook.clone());
    }
    for req in &overlay.required_secrets {
        if !acc.secrets.required.contains(req) {
            acc.secrets.required.push(req.clone());
        }
    }
    for sf in &overlay.secret_files {
        if !acc.secrets.secret_files.iter().any(|e| e.path == sf.path) {
            acc.secrets.secret_files.push(sf.clone());
        }
    }
    Ok(())
}

fn merge_toolchains(dst: &mut ToolchainsConfig, src: &ToolchainsConfig) {
    if let Some(rust) = &src.rust {
        dst.rust = Some(rust.clone());
    }
    if let Some(go) = &src.go {
        dst.go = Some(go.clone());
    }
    if let Some(py) = &src.python {
        dst.python = Some(py.clone());
    }
}

fn validate_loaded(packages: &[PackageSpec], hooks: &[PostInstallHookConfig]) -> ConfigResult<()> {
    for pkg in packages {
        match pkg.installer {
            InstallerKind::Go if pkg.module.is_none() => {
                return Err(ConfigError::Semantic {
                    message: format!(
                        "go package `{}` is missing required `module` field",
                        pkg.name
                    ),
                    help: Some(
                        "add `module: github.com/owner/repo/cmd/tool` to the package entry"
                            .to_string(),
                    ),
                });
            }
            InstallerKind::Url if pkg.url.is_none() && pkg.github.is_none() => {
                return Err(ConfigError::Semantic {
                    message: format!(
                        "url package `{}` requires either `url` or `github`",
                        pkg.name
                    ),
                    help: Some(
                        "set `url: https://...` or `github: owner/repo` on this package"
                            .to_string(),
                    ),
                });
            }
            _ => {}
        }
    }

    for hook in hooks {
        if hook.creates.is_none() && hook.unless.is_none() {
            return Err(ConfigError::Semantic {
                message: format!(
                    "post-install hook `{}` must declare `creates` or `unless`",
                    hook.name
                ),
                help: Some(
                    "add `creates: ~/.path` or `unless: <check command>` so the hook stays idempotent"
                        .to_string(),
                ),
            });
        }
    }

    Ok(())
}

fn read_text(fs: &dyn Fs, path: &Path) -> ConfigResult<String> {
    fs.read_to_string(path).map_err(|err| ConfigError::Io {
        path: path.display().to_string(),
        source: std::io::Error::other(err.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use lapctl_core::LocalFs;

    use super::*;
    use crate::schema::{FileMode, export_json_schema};

    #[test]
    fn loads_split_config_and_merges_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let fs = LocalFs::new(tmp.path());
        let repo = tmp.path().join("devbox");

        fs.write(
            &repo.join("lapctl.yaml"),
            br"
default_profile: base
variables:
  email: me@personal.test
profiles:
  base:
    variables:
      editor: zed
  work:
    extends: [base]
    variables:
      email: me@work.test
    required_secrets: [WORK_TOKEN]
",
        )
        .unwrap();

        fs.write(
            &repo.join("packages.yaml"),
            br#"
toolchains:
  rust: { channel: "1.91.0", components: [rustfmt, clippy] }
  go: "1.25.4"
  python: "3.13.1"

packages:
  - { name: ripgrep, installer: cargo, version: "14.1.1" }
  - { name: jq, installer: brew }
  - { name: ruff, installer: uv, version: "0.8.4" }
  - { name: golangci-lint, installer: go, module: github.com/golangci/golangci-lint/v2/cmd/golangci-lint, version: v2.6.0 }
  - name: starship
    installer: url
    github: starship/starship
    version: latest
    asset: "starship-{arch}-apple-darwin.tar.gz"
    bin: starship
"#,
        )
        .unwrap();

        fs.write(
            &repo.join("dotfiles.yaml"),
            br"
dotfiles:
  - { path: ~/.zshrc, source: files/zsh/.zshrc }
  - { path: ~/.gitconfig, source: files/git/.gitconfig.tmpl, mode: render }
",
        )
        .unwrap();

        fs.write(
            &repo.join("apps.yaml"),
            br"
apps:
  - name: ghostty
    install: { installer: brew, cask: true }
    files:
      - { path: ~/.config/ghostty/config, source: apps/ghostty/config }
",
        )
        .unwrap();

        fs.write(
            &repo.join("secrets.yaml"),
            br#"
secrets_file: ~/.config/lapctl/secrets.env
shells: [zsh, bash]
required: [GITHUB_TOKEN]
secret_files:
  - { path: ~/.aws/credentials, mode: "0600" }
"#,
        )
        .unwrap();

        let loaded = load_config(
            &repo,
            &fs,
            &LoadOptions {
                profile: Some("work".into()),
                hostname: None,
            },
        )
        .unwrap();

        assert_eq!(loaded.profile, "work");
        assert_eq!(loaded.variables["email"], "me@work.test");
        assert_eq!(loaded.variables["editor"], "zed");
        assert_eq!(loaded.packages.len(), 6);
        assert_eq!(loaded.dotfiles.len(), 2);
        assert_eq!(loaded.dotfiles[0].mode, FileMode::Render);
        assert_eq!(loaded.dotfiles[1].mode, FileMode::Link);
        assert!(
            loaded
                .secrets
                .required
                .contains(&"GITHUB_TOKEN".to_string())
        );
        assert!(loaded.secrets.required.contains(&"WORK_TOKEN".to_string()));
    }

    #[test]
    fn rejects_unknown_installer_with_did_you_mean() {
        let yaml = r#"
packages:
  - { name: ripgrep, installer: crago, version: "14.1.1" }
"#;
        let err = parse_yaml::<PackagesFile>("packages.yaml", yaml).unwrap_err();
        match err {
            ConfigError::Yaml(diag) => {
                assert_eq!(diag.message, "unknown installer `crago`");
                assert_eq!(diag.label, "did you mean `cargo`?");
                assert!(diag.help.unwrap().contains("cargo, brew, apt, uv, go, url"));
            }
            other => panic!("expected Yaml error, got {other:?}"),
        }
    }

    #[test]
    fn rejects_unknown_fields_strictly() {
        let yaml = r"
packages:
  - { name: ripgrep, installer: cargo, bogus_key: true }
";
        let err = parse_yaml::<PackagesFile>("packages.yaml", yaml).unwrap_err();
        assert!(err.to_string().contains("unknown field `bogus_key`"));
    }

    #[test]
    fn exports_valid_json_schema() {
        let schema = export_json_schema();
        assert!(schema.is_object());
        assert!(schema.get("properties").is_some());
    }
}
