//! Direct URL and GitHub release installer with SHA256 verification, caching, archive extraction,
//! macOS `.dmg`/`.pkg` handling, and quarantine removal.

use std::collections::BTreeMap;
use std::io::{Cursor, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use flate2::read::GzDecoder;
use lapctl_core::{
    CommandSpec, CoreError, CoreResult, Ctx, Installer, InstallerKind, LockedPackage,
    ObservedPackage, PackageSpec, Platform, ResourceId, sha256_bytes, sha256_file,
};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use xz2::read::XzDecoder;

/// Blocking HTTP client abstraction so `UrlInstaller` tests stay completely offline.
pub trait HttpFetcher: Send + Sync {
    /// Fetch raw bytes from a URL, following redirects and retrying transient failures.
    fn get_bytes(&self, url: &str) -> CoreResult<Vec<u8>>;
}

/// Real blocking HTTP fetcher backed by `ureq` + `rustls`.
pub struct UreqFetcher {
    github_token: Option<SecretString>,
    max_retries: usize,
}

impl std::fmt::Debug for UreqFetcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UreqFetcher")
            .field("max_retries", &self.max_retries)
            .field("has_github_token", &self.github_token.is_some())
            .finish()
    }
}

impl UreqFetcher {
    /// Create a [`UreqFetcher`] with an optional GitHub API token.
    pub fn new(github_token: Option<SecretString>) -> Self {
        Self {
            github_token,
            max_retries: 3,
        }
    }
}

impl HttpFetcher for UreqFetcher {
    fn get_bytes(&self, url: &str) -> CoreResult<Vec<u8>> {
        let tls = ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build();
        let agent: ureq::Agent = ureq::Agent::config_builder().tls_config(tls).build().into();

        let mut last_err = String::new();
        for attempt in 0..self.max_retries {
            let mut req = agent.get(url).header("User-Agent", "lapctl/0.1");
            if url.contains("api.github.com") {
                req = req.header("Accept", "application/vnd.github+json");
                if let Some(token) = &self.github_token {
                    req = req.header(
                        "Authorization",
                        &format!("Bearer {}", token.expose_secret()),
                    );
                }
            }
            match req.call() {
                Ok(mut resp) => {
                    let content_len = resp
                        .headers()
                        .get("content-length")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse::<u64>().ok());

                    if let Some(total) = content_len
                        && total >= 1_048_576
                        && std::io::stderr().is_terminal()
                    {
                        let pb = indicatif::ProgressBar::new(total);
                        if let Ok(style) = indicatif::ProgressStyle::with_template(
                            "  downloading [{bar:28}] {bytes}/{total_bytes} ({bytes_per_sec})",
                        ) {
                            pb.set_style(style.progress_chars("=> "));
                        }
                        let mut reader = resp.body_mut().as_reader();
                        let mut bytes = Vec::with_capacity(usize::try_from(total).unwrap_or(0));
                        let mut chunk = vec![0u8; 32 * 1024];
                        loop {
                            let n = reader
                                .read(&mut chunk)
                                .map_err(|e| CoreError::Network(format!("reading {url}: {e}")))?;
                            if n == 0 {
                                break;
                            }
                            bytes.extend_from_slice(&chunk[..n]);
                            pb.inc(n as u64);
                        }
                        pb.finish_and_clear();
                        return Ok(bytes);
                    }

                    let bytes = resp
                        .body_mut()
                        .with_config()
                        .limit(512 * 1024 * 1024)
                        .read_to_vec()
                        .map_err(|e| CoreError::Network(format!("reading {url}: {e}")))?;
                    return Ok(bytes);
                }
                Err(err) => {
                    last_err = err.to_string();
                    if attempt + 1 < self.max_retries {
                        let backoff_ms = 250u64 * (1u64 << attempt);
                        std::thread::sleep(Duration::from_millis(backoff_ms));
                    }
                }
            }
        }
        Err(CoreError::Network(format!(
            "failed to download {url} after {} attempts: {last_err}",
            self.max_retries
        )))
    }
}

/// Offline fake [`HttpFetcher`] for unit and integration tests.
#[derive(Debug, Default)]
pub struct FakeHttpFetcher {
    responses: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl FakeHttpFetcher {
    /// Create an empty [`FakeHttpFetcher`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a static byte payload for an exact URL.
    pub fn register(&self, url: impl Into<String>, body: impl Into<Vec<u8>>) {
        if let Ok(mut guard) = self.responses.lock() {
            guard.insert(url.into(), body.into());
        }
    }
}

impl HttpFetcher for FakeHttpFetcher {
    fn get_bytes(&self, url: &str) -> CoreResult<Vec<u8>> {
        self.responses
            .lock()
            .ok()
            .and_then(|map| map.get(url).cloned())
            .ok_or_else(|| CoreError::Network(format!("no fake HTTP response for {url}")))
    }
}

/// Direct URL and GitHub release installer.
pub struct UrlInstaller {
    fetcher: Arc<dyn HttpFetcher>,
    applications_dir: PathBuf,
}

impl std::fmt::Debug for UrlInstaller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UrlInstaller")
            .field("applications_dir", &self.applications_dir)
            .finish_non_exhaustive()
    }
}

impl UrlInstaller {
    /// Create a [`UrlInstaller`] backed by the provided [`HttpFetcher`].
    pub fn new(fetcher: Arc<dyn HttpFetcher>) -> Self {
        Self {
            fetcher,
            applications_dir: PathBuf::from("/Applications"),
        }
    }

    /// Create a [`UrlInstaller`] with a custom macOS Applications directory (used in tests).
    pub fn with_applications_dir(
        fetcher: Arc<dyn HttpFetcher>,
        applications_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            fetcher,
            applications_dir: applications_dir.into(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
}

/// Expand `{version}`, `{os}`, `{arch}`, `{rust_arch}`, and `{short_arch}` placeholders.
pub fn expand_template(template: &str, version: &str, platform: &Platform) -> String {
    let arch = if template.contains("apple-darwin")
        || template.contains("linux-gnu")
        || template.contains("linux-musl")
        || template.contains("unknown-linux")
    {
        platform.rust_arch()
    } else {
        platform.short_arch()
    };
    template
        .replace("{version}", version)
        .replace("{os}", platform.os_name())
        .replace("{arch}", arch)
        .replace("{rust_arch}", platform.rust_arch())
        .replace("{short_arch}", platform.short_arch())
}

/// Supported archive and package formats inferred from a download URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactFormat {
    /// Raw executable binary.
    RawBinary,
    /// Gzip-compressed tar archive (`.tar.gz` or `.tgz`).
    TarGz,
    /// XZ-compressed tar archive (`.tar.xz`).
    TarXz,
    /// Zip archive (`.zip`).
    Zip,
    /// macOS disk image (`.dmg`).
    Dmg,
    /// macOS installer package (`.pkg`, requires `sudo`).
    Pkg,
    /// Debian/Ubuntu package (`.deb`, requires `sudo`).
    Deb,
    /// Linux portable executable image (`.AppImage`).
    AppImage,
}

/// Detect the artifact format from its download URL or filename.
pub fn detect_format(url: &str) -> ArtifactFormat {
    let clean = url.split('?').next().unwrap_or(url);
    let lower = clean.to_ascii_lowercase();
    let ext = Path::new(clean)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);

    if lower.ends_with(".tar.gz") || ext.as_deref() == Some("tgz") {
        ArtifactFormat::TarGz
    } else if lower.ends_with(".tar.xz") {
        ArtifactFormat::TarXz
    } else if ext.as_deref() == Some("zip") {
        ArtifactFormat::Zip
    } else if ext.as_deref() == Some("dmg") {
        ArtifactFormat::Dmg
    } else if ext.as_deref() == Some("pkg") {
        ArtifactFormat::Pkg
    } else if ext.as_deref() == Some("deb") {
        ArtifactFormat::Deb
    } else if ext.as_deref() == Some("appimage") {
        ArtifactFormat::AppImage
    } else {
        ArtifactFormat::RawBinary
    }
}

/// Extract a single named binary from a `.tar.gz`, `.tar.xz`, or `.zip` archive in memory.
pub fn extract_binary_from_archive(
    format: ArtifactFormat,
    archive_bytes: &[u8],
    bin_name: &str,
) -> CoreResult<Vec<u8>> {
    match format {
        ArtifactFormat::RawBinary | ArtifactFormat::AppImage => Ok(archive_bytes.to_vec()),
        ArtifactFormat::TarGz => {
            let decoder = GzDecoder::new(Cursor::new(archive_bytes));
            extract_from_tar(tar::Archive::new(decoder), bin_name)
        }
        ArtifactFormat::TarXz => {
            let decoder = XzDecoder::new(Cursor::new(archive_bytes));
            extract_from_tar(tar::Archive::new(decoder), bin_name)
        }
        ArtifactFormat::Zip => extract_from_zip(archive_bytes, bin_name),
        ArtifactFormat::Dmg | ArtifactFormat::Pkg => Err(CoreError::Archive(
            "dmg and pkg artifacts are handled by macOS installer tools".into(),
        )),
        ArtifactFormat::Deb => Err(CoreError::Archive(
            "deb artifacts are handled by apt-get".into(),
        )),
    }
}

fn extract_from_tar<R: Read>(mut archive: tar::Archive<R>, bin_name: &str) -> CoreResult<Vec<u8>> {
    let entries = archive
        .entries()
        .map_err(|e| CoreError::Archive(format!("failed to read tar archive: {e}")))?;

    let mut fallback: Option<Vec<u8>> = None;
    let mut file_count = 0usize;

    for entry in entries {
        let mut entry =
            entry.map_err(|e| CoreError::Archive(format!("failed to read tar entry: {e}")))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        file_count += 1;
        let path = entry
            .path()
            .map_err(|e| CoreError::Archive(format!("invalid tar path: {e}")))?;
        let matches = path.file_name().and_then(|s| s.to_str()) == Some(bin_name);
        if matches {
            let mut buf = Vec::new();
            entry
                .read_to_end(&mut buf)
                .map_err(|e| CoreError::Archive(format!("failed reading `{bin_name}`: {e}")))?;
            return Ok(buf);
        }
        if file_count == 1 {
            let mut buf = Vec::new();
            if entry.read_to_end(&mut buf).is_ok() {
                fallback = Some(buf);
            }
        } else {
            fallback = None;
        }
    }

    fallback.ok_or_else(|| {
        CoreError::Archive(format!(
            "binary `{bin_name}` not found in tar archive (set `bin:` in packages.yaml)"
        ))
    })
}

fn extract_from_zip(bytes: &[u8], bin_name: &str) -> CoreResult<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| CoreError::Archive(format!("failed to open zip archive: {e}")))?;

    let mut single_file_idx: Option<usize> = None;
    let mut file_count = 0usize;

    for i in 0..zip.len() {
        let file = zip
            .by_index(i)
            .map_err(|e| CoreError::Archive(format!("failed reading zip index {i}: {e}")))?;
        if file.is_dir() {
            continue;
        }
        file_count += 1;
        let entry_name = file
            .name()
            .map_err(|e| CoreError::Archive(format!("invalid zip entry name: {e}")))?;
        let name = Path::new(entry_name.as_ref())
            .file_name()
            .and_then(|s| s.to_str());
        let is_match = name == Some(bin_name);
        if is_match {
            drop(file);
            let mut target = zip
                .by_index(i)
                .map_err(|e| CoreError::Archive(format!("failed opening `{bin_name}`: {e}")))?;
            let mut buf = Vec::new();
            target
                .read_to_end(&mut buf)
                .map_err(|e| CoreError::Archive(format!("failed extracting `{bin_name}`: {e}")))?;
            return Ok(buf);
        }
        if file_count == 1 {
            single_file_idx = Some(i);
        } else {
            single_file_idx = None;
        }
    }

    if let Some(i) = single_file_idx {
        let mut target = zip
            .by_index(i)
            .map_err(|e| CoreError::Archive(format!("failed opening zip entry: {e}")))?;
        let mut buf = Vec::new();
        target
            .read_to_end(&mut buf)
            .map_err(|e| CoreError::Archive(format!("failed extracting zip entry: {e}")))?;
        return Ok(buf);
    }

    Err(CoreError::Archive(format!(
        "binary `{bin_name}` not found in zip archive"
    )))
}

fn read_app_bundle_version(ctx: &Ctx, info_plist: &Path) -> Option<String> {
    let bytes = ctx.fs.read(info_plist).ok()?;
    let val = plist::Value::from_reader(Cursor::new(bytes)).ok()?;
    let dict = val.as_dictionary()?;
    dict.get("CFBundleShortVersionString")
        .and_then(plist::Value::as_string)
        .map(ToString::to_string)
}

fn verify_sha256(id: &str, bytes: &[u8], expected: &str) -> CoreResult<()> {
    let actual = sha256_bytes(bytes);
    if actual != expected.to_ascii_lowercase() {
        return Err(CoreError::ChecksumMismatch {
            id: id.to_string(),
            expected: expected.to_string(),
            actual,
        });
    }
    Ok(())
}

fn strip_quarantine(ctx: &Ctx, dest: &Path) {
    if ctx.platform.is_macos() {
        let cmd = CommandSpec::new("xattr").args([
            "-dr",
            "com.apple.quarantine",
            &dest.display().to_string(),
        ]);
        let _ = ctx.runner.run(&cmd);
    }
}

/// Inspect a `.zip` archive in memory and return the `.app` bundle name if it packages a macOS app.
pub fn detect_app_bundle_in_zip(
    archive_bytes: &[u8],
    bin_name: &str,
) -> CoreResult<Option<String>> {
    let mut zip = zip::ZipArchive::new(Cursor::new(archive_bytes))
        .map_err(|e| CoreError::Archive(format!("failed to open zip archive: {e}")))?;

    let target_app_lower =
        format!("{}.app", bin_name.trim_end_matches(".app")).to_ascii_lowercase();
    let mut found_apps: Vec<String> = Vec::new();

    for i in 0..zip.len() {
        let file = zip
            .by_index(i)
            .map_err(|e| CoreError::Archive(format!("failed reading zip index {i}: {e}")))?;
        let entry_name = file
            .name()
            .map_err(|e| CoreError::Archive(format!("invalid zip entry name: {e}")))?;
        let first_component = entry_name.split('/').next().unwrap_or("");
        if Path::new(first_component)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("app"))
        {
            if first_component.to_ascii_lowercase() == target_app_lower {
                return Ok(Some(first_component.to_string()));
            }
            if !found_apps.iter().any(|a| a == first_component) {
                found_apps.push(first_component.to_string());
            }
        }
    }

    if found_apps.len() == 1 {
        Ok(found_apps.into_iter().next())
    } else {
        Ok(None)
    }
}

fn choose_app_backup_path(ctx: &Ctx, apps_dir: &Path, app_name: &str) -> PathBuf {
    let default = apps_dir.join(format!(".{app_name}.lapctl-old"));
    if !ctx.fs.exists(&default) || ctx.fs.remove_dir_all(&default).is_ok() {
        return default;
    }
    let pid = std::process::id();
    for attempt in 0..16u32 {
        let candidate = apps_dir.join(format!(".{app_name}.lapctl-old-{pid}-{attempt}"));
        if !ctx.fs.exists(&candidate) {
            return candidate;
        }
    }
    default
}

/// Atomically install or upgrade a macOS `.app` bundle into `<apps_dir>/<app_name>`.
///
/// Moves any existing bundle aside before copying with `ditto` so upgrades never nest
/// `<App>.app/<App>.app` and a failed copy restores the previous version cleanly.
fn replace_app_bundle(
    ctx: &Ctx,
    apps_dir: &Path,
    staged_app: &Path,
    app_name: &str,
) -> CoreResult<PathBuf> {
    let app_dest = apps_dir.join(app_name);
    let backup_dest = choose_app_backup_path(ctx, apps_dir, app_name);
    let had_existing = ctx.fs.exists(&app_dest);

    if had_existing {
        ctx.fs.rename(&app_dest, &backup_dest)?;
    }

    let copy_cmd = CommandSpec::new("ditto").args([
        &staged_app.display().to_string(),
        &app_dest.display().to_string(),
    ]);
    let copy_res = ctx.runner.run(&copy_cmd);

    match copy_res {
        Ok(out) if out.success() => {
            if had_existing {
                let _ = ctx.fs.remove_dir_all(&backup_dest);
            }
            strip_quarantine(ctx, &app_dest);
            Ok(app_dest)
        }
        Ok(out) => {
            if had_existing {
                let _ = ctx.fs.rename(&backup_dest, &app_dest);
            }
            Err(CoreError::CommandFailed {
                program: copy_cmd.program,
                code: out.status_code,
                stderr: out.stderr_str(),
            })
        }
        Err(err) => {
            if had_existing {
                let _ = ctx.fs.rename(&backup_dest, &app_dest);
            }
            Err(err)
        }
    }
}

fn find_app_in_dir(ctx: &Ctx, dir: &Path, preferred_name: &str) -> String {
    let preferred = if Path::new(preferred_name)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("app"))
    {
        preferred_name.to_string()
    } else {
        format!("{preferred_name}.app")
    };

    if let Ok(entries) = ctx.fs.read_dir(dir) {
        let mut apps = Vec::new();
        for entry in entries {
            if let Some(name) = entry.file_name().and_then(|s| s.to_str())
                && Path::new(name)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("app"))
            {
                if name.eq_ignore_ascii_case(&preferred) {
                    return name.to_string();
                }
                apps.push(name.to_string());
            }
        }
        if apps.len() == 1 {
            return apps.remove(0);
        }
    }
    preferred
}

fn install_app_from_zip(
    ctx: &Ctx,
    apps_dir: &Path,
    pkg: &LockedPackage,
    app_name: &str,
    cached_path: &Path,
    expected_sha: &str,
) -> CoreResult<(PathBuf, String)> {
    let stage = ctx.cache_dir.join(format!("zip-stage-{}", pkg.name));
    if ctx.fs.exists(&stage) {
        let _ = ctx.fs.remove_dir_all(&stage);
    }
    ctx.fs.create_dir_all(&stage)?;

    let extract_cmd = CommandSpec::new("ditto").args([
        "-xk",
        &cached_path.display().to_string(),
        &stage.display().to_string(),
    ]);
    let extract_out = ctx.runner.run(&extract_cmd)?;
    if !extract_out.success() {
        let _ = ctx.fs.remove_dir_all(&stage);
        return Err(CoreError::CommandFailed {
            program: extract_cmd.program,
            code: extract_out.status_code,
            stderr: extract_out.stderr_str(),
        });
    }

    let resolved_name = find_app_in_dir(ctx, &stage, app_name);
    let result = replace_app_bundle(ctx, apps_dir, &stage.join(&resolved_name), &resolved_name);
    let _ = ctx.fs.remove_dir_all(&stage);
    let app_dest = result?;
    Ok((app_dest, expected_sha.to_string()))
}

/// Write a sidecar metadata file beside `~/.cache/lapctl/downloads` or inside `~/.local/state/lapctl/url-receipts`
/// so archive-extracted binaries can be matched against the locked artifact SHA256 deterministically.
fn receipt_path(ctx: &Ctx, name: &str) -> PathBuf {
    ctx.state_dir
        .join("url-receipts")
        .join(format!("{name}.json"))
}

#[derive(Debug, serde::Serialize, Deserialize)]
struct UrlReceipt {
    version: String,
    artifact_sha256: String,
    binary_sha256: String,
    dest_path: PathBuf,
}

fn install_dmg(
    ctx: &Ctx,
    apps_dir: &Path,
    pkg: &LockedPackage,
    bin_name: &str,
    cached_path: &Path,
    expected_sha: &str,
) -> CoreResult<(PathBuf, String)> {
    let mount = ctx.cache_dir.join(format!("mnt-{}", pkg.name));
    ctx.fs.create_dir_all(&mount)?;
    let attach = CommandSpec::new("hdiutil").args([
        "attach",
        "-nobrowse",
        "-quiet",
        "-mountpoint",
        &mount.display().to_string(),
        &cached_path.display().to_string(),
    ]);
    let out = ctx.runner.run(&attach)?;
    if !out.success() {
        return Err(CoreError::CommandFailed {
            program: attach.program,
            code: out.status_code,
            stderr: out.stderr_str(),
        });
    }

    let app_name = find_app_in_dir(ctx, &mount, bin_name);
    let install_res = replace_app_bundle(ctx, apps_dir, &mount.join(&app_name), &app_name);
    let detach =
        CommandSpec::new("hdiutil").args(["detach", "-quiet", &mount.display().to_string()]);
    let _ = ctx.runner.run(&detach);

    let app_dest = install_res?;
    Ok((app_dest, expected_sha.to_string()))
}

fn install_pkg(ctx: &Ctx, cached_path: &Path, expected_sha: &str) -> CoreResult<(PathBuf, String)> {
    if !ctx.platform.is_macos() {
        return Err(CoreError::InvalidConfig(format!(
            "cannot install macOS `.pkg` artifact on `{}`",
            ctx.platform
        )));
    }
    let cmd = CommandSpec::new("sudo").args([
        "installer",
        "-pkg",
        &cached_path.display().to_string(),
        "-target",
        "/",
    ]);
    let out = ctx.runner.run(&cmd)?;
    if !out.success() {
        return Err(CoreError::CommandFailed {
            program: cmd.program,
            code: out.status_code,
            stderr: out.stderr_str(),
        });
    }
    Ok((cached_path.to_path_buf(), expected_sha.to_string()))
}

fn install_deb(
    ctx: &Ctx,
    pkg: &LockedPackage,
    artifact_bytes: &[u8],
    expected_sha: &str,
) -> CoreResult<(PathBuf, String)> {
    if !ctx.platform.is_linux() {
        return Err(CoreError::InvalidConfig(format!(
            "cannot install Linux `.deb` artifact on `{}`",
            ctx.platform
        )));
    }
    let deb_path = ctx
        .downloads_cache_dir()
        .join(format!("{}-{expected_sha}.deb", pkg.name));
    ctx.fs.write(&deb_path, artifact_bytes)?;
    let cmd = CommandSpec::new("sudo")
        .args(["apt-get", "install", "-y", &deb_path.display().to_string()])
        .env("DEBIAN_FRONTEND", "noninteractive");
    let out = ctx.runner.run(&cmd)?;
    if !out.success() {
        return Err(CoreError::CommandFailed {
            program: cmd.program,
            code: out.status_code,
            stderr: out.stderr_str(),
        });
    }
    Ok((deb_path, expected_sha.to_string()))
}

impl Installer for UrlInstaller {
    fn kind(&self) -> InstallerKind {
        InstallerKind::Url
    }

    fn preflight(&self, _ctx: &Ctx) -> CoreResult<()> {
        Ok(())
    }

    fn resolve(&self, spec: &PackageSpec, platform: &Platform) -> CoreResult<LockedPackage> {
        let (version, resolved_url) = if let Some(repo) = &spec.github {
            let api_url = match spec.version.as_deref() {
                None | Some("latest") => {
                    format!("https://api.github.com/repos/{repo}/releases/latest")
                }
                Some(v) => {
                    let tag = if v.starts_with('v') {
                        v.to_string()
                    } else {
                        format!("v{v}")
                    };
                    format!("https://api.github.com/repos/{repo}/releases/tags/{tag}")
                }
            };
            let body = self.fetcher.get_bytes(&api_url)?;
            let release: GithubRelease = serde_json::from_slice(&body).map_err(|e| {
                CoreError::Network(format!("invalid GitHub release JSON from {api_url}: {e}"))
            })?;
            let clean_ver = release
                .tag_name
                .strip_prefix('v')
                .unwrap_or(&release.tag_name)
                .to_string();
            let asset_pattern = spec.asset.as_deref().ok_or_else(|| {
                CoreError::InvalidConfig(format!(
                    "url package `{}` using `github:` must specify `asset:`",
                    spec.name
                ))
            })?;
            let expected_asset = expand_template(asset_pattern, &clean_ver, platform);
            let asset = release
                .assets
                .into_iter()
                .find(|a| a.name == expected_asset)
                .ok_or_else(|| {
                    CoreError::Network(format!(
                        "release `{}` of `{repo}` has no asset named `{expected_asset}`",
                        release.tag_name
                    ))
                })?;
            (clean_ver, asset.browser_download_url)
        } else if let Some(url_tmpl) = &spec.url {
            let ver = spec.version.clone().ok_or_else(|| {
                CoreError::InvalidConfig(format!(
                    "url package `{}` using `url:` must specify `version`",
                    spec.name
                ))
            })?;
            let expanded = expand_template(url_tmpl, &ver, platform);
            (ver, expanded)
        } else {
            return Err(CoreError::InvalidConfig(format!(
                "url package `{}` requires `url` or `github`",
                spec.name
            )));
        };

        let format = detect_format(&resolved_url);
        if matches!(format, ArtifactFormat::Dmg | ArtifactFormat::Pkg) && !platform.is_macos() {
            return Err(CoreError::InvalidConfig(format!(
                "url package `{}` resolves to macOS-only artifact `{resolved_url}` on `{platform}`; add `os: [macos]` or a Linux asset",
                spec.name
            )));
        }
        if format == ArtifactFormat::Deb && !platform.is_linux() {
            return Err(CoreError::InvalidConfig(format!(
                "url package `{}` resolves to Linux `.deb` artifact `{resolved_url}` on `{platform}`; add `os: [linux]`",
                spec.name
            )));
        }

        let sha256 = if let Some(pinned) = &spec.sha256 {
            pinned.to_ascii_lowercase()
        } else {
            let bytes = self.fetcher.get_bytes(&resolved_url)?;
            sha256_bytes(&bytes)
        };

        let needs_sudo = matches!(format, ArtifactFormat::Pkg | ArtifactFormat::Deb);

        Ok(LockedPackage {
            id: spec.resource_id(),
            name: spec.name.clone(),
            installer: InstallerKind::Url,
            version,
            platform: platform.triple().to_string(),
            url: Some(resolved_url),
            sha256: Some(sha256),
            cask: false,
            tap: None,
            features: Vec::new(),
            git: None,
            branch: None,
            module: None,
            python: None,
            bin: spec.bin.clone(),
            needs_sudo,
        })
    }

    fn latest_version(
        &self,
        spec: &PackageSpec,
        _platform: &Platform,
    ) -> CoreResult<Option<String>> {
        let Some(repo) = &spec.github else {
            return Ok(None);
        };
        let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
        let body = self.fetcher.get_bytes(&api_url)?;
        let release: GithubRelease = serde_json::from_slice(&body).map_err(|e| {
            CoreError::Network(format!("invalid GitHub release JSON from {api_url}: {e}"))
        })?;
        let clean_ver = release
            .tag_name
            .strip_prefix('v')
            .unwrap_or(&release.tag_name)
            .to_string();
        Ok(Some(clean_ver))
    }

    fn latest_versions_batch(
        &self,
        specs: &[&PackageSpec],
        platform: &Platform,
    ) -> CoreResult<BTreeMap<ResourceId, String>> {
        let results: Vec<(ResourceId, Option<String>)> = std::thread::scope(|scope| {
            let handles: Vec<_> = specs
                .iter()
                .map(|spec| {
                    scope.spawn(move || {
                        let ver = self.latest_version(spec, platform).ok().flatten();
                        (spec.resource_id(), ver)
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        Ok(results
            .into_iter()
            .filter_map(|(id, ver)| ver.map(|v| (id, v)))
            .collect())
    }

    fn observe(&self, ctx: &Ctx) -> CoreResult<Vec<ObservedPackage>> {
        let mut out = Vec::new();
        let receipts_dir = ctx.state_dir.join("url-receipts");
        if ctx.fs.is_dir(&receipts_dir) {
            for entry in ctx.fs.read_dir(&receipts_dir)? {
                let Some(stem) = entry.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if let Ok(raw) = ctx.fs.read_to_string(&entry)
                    && let Ok(receipt) = serde_json::from_str::<UrlReceipt>(&raw)
                    && ctx.fs.exists(&receipt.dest_path)
                {
                    let live_hash = if ctx.fs.is_file(&receipt.dest_path) {
                        sha256_file(ctx.fs.as_ref(), &receipt.dest_path).ok()
                    } else {
                        Some(receipt.binary_sha256.clone())
                    };
                    let verified_artifact_sha =
                        if live_hash.as_deref() == Some(receipt.binary_sha256.as_str()) {
                            Some(receipt.artifact_sha256)
                        } else {
                            live_hash
                        };
                    out.push(ObservedPackage {
                        id: ResourceId::pkg(InstallerKind::Url, stem),
                        name: stem.to_string(),
                        installer: InstallerKind::Url,
                        version: Some(receipt.version),
                        sha256: verified_artifact_sha,
                        path: Some(receipt.dest_path),
                        cask: false,
                        module: None,
                    });
                }
            }
        }

        // Also detect raw binaries placed directly in ~/.local/bin without a receipt.
        let bin_dir = ctx.fs.expand_tilde("~/.local/bin");
        if ctx.fs.is_dir(&bin_dir) {
            for entry in ctx.fs.read_dir(&bin_dir)? {
                if !ctx.fs.is_file(&entry) {
                    continue;
                }
                let Some(name) = entry.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                let id = ResourceId::pkg(InstallerKind::Url, name);
                if out.iter().any(|p| p.id == id) {
                    continue;
                }
                let hash = sha256_file(ctx.fs.as_ref(), &entry).ok();
                out.push(ObservedPackage {
                    id,
                    name: name.to_string(),
                    installer: InstallerKind::Url,
                    version: None,
                    sha256: hash,
                    path: Some(entry),
                    cask: false,
                    module: None,
                });
            }
        }

        // Also detect pre-existing macOS `.app` bundles in `/Applications` via Info.plist version
        // so migrating an existing Mac does not needlessly re-download matching `.dmg`/`.zip` apps.
        if ctx.platform.is_macos() && ctx.fs.is_dir(&self.applications_dir) {
            for entry in ctx.fs.read_dir(&self.applications_dir)? {
                let Some(file_name) = entry.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if !Path::new(file_name)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("app"))
                {
                    continue;
                }
                let stem = file_name
                    .strip_suffix(".app")
                    .or_else(|| file_name.strip_suffix(".APP"))
                    .unwrap_or(file_name);
                let lower_name = stem.to_ascii_lowercase();
                let id = ResourceId::pkg(InstallerKind::Url, &lower_name);
                if out.iter().any(|p| p.id == id) {
                    continue;
                }
                let info_plist = entry.join("Contents/Info.plist");
                let version = read_app_bundle_version(ctx, &info_plist);
                if version.is_some() {
                    out.push(ObservedPackage {
                        id,
                        name: lower_name,
                        installer: InstallerKind::Url,
                        version,
                        sha256: None,
                        path: Some(entry),
                        cask: false,
                        module: None,
                    });
                }
            }
        }

        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    fn install(&self, pkg: &LockedPackage, ctx: &Ctx) -> CoreResult<()> {
        let url = pkg
            .url
            .as_deref()
            .ok_or_else(|| CoreError::MissingLockEntry {
                id: pkg.id.to_string(),
                platform: pkg.platform.clone(),
            })?;
        let expected_sha = pkg.sha256.as_deref().ok_or_else(|| {
            CoreError::InvalidConfig(format!("locked url package `{}` is missing sha256", pkg.id))
        })?;

        let cache_dir = ctx.downloads_cache_dir();
        ctx.fs.create_dir_all(&cache_dir)?;
        let cached_path = cache_dir.join(expected_sha);

        let artifact_bytes = if ctx.fs.exists(&cached_path) {
            ctx.fs.read(&cached_path)?
        } else {
            let downloaded = self.fetcher.get_bytes(url)?;
            verify_sha256(pkg.id.as_str(), &downloaded, expected_sha)?;
            ctx.fs.write(&cached_path, &downloaded)?;
            downloaded
        };

        // Always verify SHA256 before extracting anything (even from cache).
        verify_sha256(pkg.id.as_str(), &artifact_bytes, expected_sha)?;

        let format = detect_format(url);
        let bin_name = pkg.bin.as_deref().unwrap_or(&pkg.name);

        let (dest_path, binary_sha256) = match format {
            ArtifactFormat::RawBinary
            | ArtifactFormat::AppImage
            | ArtifactFormat::TarGz
            | ArtifactFormat::TarXz => {
                let binary = extract_binary_from_archive(format, &artifact_bytes, bin_name)?;
                let dest = ctx.fs.expand_tilde(&format!("~/.local/bin/{bin_name}"));
                ctx.fs.write(&dest, &binary)?;
                ctx.fs.set_permissions(&dest, 0o755)?;
                strip_quarantine(ctx, &dest);
                (dest, sha256_bytes(&binary))
            }
            ArtifactFormat::Zip => {
                if ctx.platform.is_macos()
                    && let Some(app_name) = detect_app_bundle_in_zip(&artifact_bytes, bin_name)?
                {
                    install_app_from_zip(
                        ctx,
                        &self.applications_dir,
                        pkg,
                        &app_name,
                        &cached_path,
                        expected_sha,
                    )?
                } else {
                    let binary = extract_binary_from_archive(format, &artifact_bytes, bin_name)?;
                    let dest = ctx.fs.expand_tilde(&format!("~/.local/bin/{bin_name}"));
                    ctx.fs.write(&dest, &binary)?;
                    ctx.fs.set_permissions(&dest, 0o755)?;
                    strip_quarantine(ctx, &dest);
                    (dest, sha256_bytes(&binary))
                }
            }
            ArtifactFormat::Dmg => {
                if !ctx.platform.is_macos() {
                    return Err(CoreError::InvalidConfig(format!(
                        "cannot install macOS `.dmg` artifact on `{}`",
                        ctx.platform
                    )));
                }
                install_dmg(
                    ctx,
                    &self.applications_dir,
                    pkg,
                    bin_name,
                    &cached_path,
                    expected_sha,
                )?
            }
            ArtifactFormat::Pkg => install_pkg(ctx, &cached_path, expected_sha)?,
            ArtifactFormat::Deb => install_deb(ctx, pkg, &artifact_bytes, expected_sha)?,
        };

        let receipt = UrlReceipt {
            version: pkg.version.clone(),
            artifact_sha256: expected_sha.to_string(),
            binary_sha256,
            dest_path,
        };
        let receipt_json = serde_json::to_string_pretty(&receipt)
            .map_err(|e| CoreError::Other(format!("failed to serialize url receipt: {e}")))?;
        ctx.fs
            .write(&receipt_path(ctx, &pkg.name), receipt_json.as_bytes())?;

        Ok(())
    }

    fn uninstall(&self, pkg: &ObservedPackage, ctx: &Ctx) -> CoreResult<()> {
        if let Some(path) = &pkg.path
            && ctx.fs.exists(path)
        {
            if ctx.fs.is_dir(path) {
                ctx.fs.remove_dir_all(path)?;
            } else {
                ctx.fs.remove_file(path)?;
            }
        }
        let rp = receipt_path(ctx, &pkg.name);
        if ctx.fs.exists(&rp) {
            ctx.fs.remove_file(&rp)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use lapctl_core::{CommandOutput, FakeCommandRunner, Fs, LocalFs};

    use super::*;

    fn make_tar_gz(bin_name: &str, payload: &[u8]) -> Vec<u8> {
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut builder = tar::Builder::new(&mut gz);
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, bin_name, payload).unwrap();
            builder.finish().unwrap();
        }
        gz.finish().unwrap()
    }

    #[test]
    fn resolves_github_release_verifies_sha_extracts_tar_gz_and_strips_quarantine() {
        let archive = make_tar_gz("starship", b"#!/bin/sh\necho starship\n");
        let archive_sha = sha256_bytes(&archive);

        let fetcher = Arc::new(FakeHttpFetcher::new());
        fetcher.register(
            "https://api.github.com/repos/starship/starship/releases/latest",
            include_bytes!("../../../tests/fixtures/github_release_starship.json").to_vec(),
        );
        fetcher.register(
            "https://github.com/starship/starship/releases/download/v1.24.1/starship-aarch64-apple-darwin.tar.gz",
            archive,
        );

        let tmp = tempfile::tempdir().unwrap();
        let installer = UrlInstaller::with_applications_dir(
            Arc::clone(&fetcher) as _,
            tmp.path().join("Applications"),
        );
        let spec = PackageSpec {
            name: "starship".into(),
            installer: InstallerKind::Url,
            version: Some("latest".into()),
            cask: false,
            tap: None,
            features: vec![],
            git: None,
            branch: None,
            module: None,
            python: None,
            url: None,
            github: Some("starship/starship".into()),
            asset: Some("starship-{arch}-apple-darwin.tar.gz".into()),
            bin: Some("starship".into()),
            sha256: None,
            os: vec![],
        };

        let platform = Platform::new(Platform::AARCH64_APPLE_DARWIN);
        let locked = installer.resolve(&spec, &platform).unwrap();
        assert_eq!(locked.version, "1.24.1");
        assert_eq!(locked.sha256.as_deref(), Some(archive_sha.as_str()));

        let runner = Arc::new(FakeCommandRunner::new());
        runner.on_prefix("xattr", &["-dr"], CommandOutput::ok(""));
        let fs = Arc::new(LocalFs::new(tmp.path()));
        let mut ctx = Ctx::new(tmp.path(), Arc::clone(&runner) as _, Arc::clone(&fs) as _);
        ctx.platform = platform;

        installer.install(&locked, &ctx).unwrap();

        let dest = fs.expand_tilde("~/.local/bin/starship");
        assert!(fs.exists(&dest));
        assert_eq!(fs.permissions(&dest).unwrap(), 0o755);

        // Quarantine attribute stripped after verification.
        assert!(runner.recorded().iter().any(|c| c.program == "xattr"));

        // Observe returns matching artifact hash.
        let observed = installer.observe(&ctx).unwrap();
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0].sha256.as_deref(), Some(archive_sha.as_str()));
    }

    #[test]
    fn checksum_mismatch_is_a_hard_failure_before_extraction() {
        let archive = make_tar_gz("tool", b"evil-binary");
        let fetcher = Arc::new(FakeHttpFetcher::new());
        fetcher.register("https://example.test/tool.tar.gz", archive);

        let tmp = tempfile::tempdir().unwrap();
        let fs = Arc::new(LocalFs::new(tmp.path()));
        let mut ctx = Ctx::new(
            tmp.path(),
            Arc::new(FakeCommandRunner::new()),
            Arc::clone(&fs) as _,
        );
        ctx.platform = Platform::new(Platform::AARCH64_APPLE_DARWIN);
        let installer = UrlInstaller::new(fetcher);

        let locked = LockedPackage {
            id: ResourceId::pkg(InstallerKind::Url, "tool"),
            name: "tool".into(),
            installer: InstallerKind::Url,
            version: "1.0.0".into(),
            platform: Platform::AARCH64_APPLE_DARWIN.into(),
            url: Some("https://example.test/tool.tar.gz".into()),
            sha256: Some("0".repeat(64)),
            cask: false,
            tap: None,
            features: vec![],
            git: None,
            branch: None,
            module: None,
            python: None,
            bin: Some("tool".into()),
            needs_sudo: false,
        };

        let err = installer.install(&locked, &ctx).unwrap_err();
        assert!(matches!(err, CoreError::ChecksumMismatch { .. }));
        assert!(!fs.exists(&fs.expand_tilde("~/.local/bin/tool")));
    }

    fn make_app_zip(app_name: &str) -> Vec<u8> {
        use std::io::Write;
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            let opts = zip::write::SimpleFileOptions::default();
            writer
                .start_file(format!("{app_name}/Contents/Info.plist"), opts)
                .unwrap();
            writer.write_all(b"<plist/>").unwrap();
            writer.finish().unwrap();
        }
        cursor.into_inner()
    }

    #[test]
    fn detects_and_installs_app_bundle_from_zip_via_ditto() {
        let zip_bytes = make_app_zip("Herdr.app");
        let zip_sha = sha256_bytes(&zip_bytes);
        assert_eq!(
            detect_app_bundle_in_zip(&zip_bytes, "Herdr").unwrap(),
            Some("Herdr.app".to_string())
        );

        let fetcher = Arc::new(FakeHttpFetcher::new());
        fetcher.register("https://example.test/Herdr-0.1.12.zip", zip_bytes);

        let tmp = tempfile::tempdir().unwrap();
        let apps_dir = tmp.path().join("Applications");
        let fs = Arc::new(LocalFs::new(tmp.path()));
        // Simulate an existing older Herdr.app bundle to test safe atomic upgrade swap.
        fs.write(&apps_dir.join("Herdr.app/Contents/Info.plist"), b"old")
            .unwrap();

        let runner = Arc::new(FakeCommandRunner::new());
        runner.on_prefix("ditto", &[], CommandOutput::ok(""));
        runner.on_prefix("xattr", &["-dr"], CommandOutput::ok(""));

        let mut ctx = Ctx::new(tmp.path(), Arc::clone(&runner) as _, Arc::clone(&fs) as _);
        ctx.platform = Platform::new(Platform::AARCH64_APPLE_DARWIN);

        let locked = LockedPackage {
            id: ResourceId::pkg(InstallerKind::Url, "herdr"),
            name: "herdr".into(),
            installer: InstallerKind::Url,
            version: "0.1.12".into(),
            platform: Platform::AARCH64_APPLE_DARWIN.into(),
            url: Some("https://example.test/Herdr-0.1.12.zip".into()),
            sha256: Some(zip_sha),
            cask: false,
            tap: None,
            features: vec![],
            git: None,
            branch: None,
            module: None,
            python: None,
            bin: Some("Herdr".into()),
            needs_sudo: false,
        };

        let installer = UrlInstaller::with_applications_dir(fetcher, &apps_dir);
        installer.install(&locked, &ctx).unwrap();

        let expected_dest = apps_dir.join("Herdr.app").display().to_string();
        let cmds = runner.recorded();
        assert!(
            cmds.iter()
                .any(|c| c.program == "ditto" && c.args[0] == "-xk")
        );
        assert!(cmds.iter().any(|c| {
            c.program == "ditto"
                && c.args.last().map(String::as_str) == Some(expected_dest.as_str())
        }));
        assert!(
            cmds.iter()
                .any(|c| c.program == "xattr" && c.args[0] == "-dr")
        );
        assert!(!fs.exists(&apps_dir.join(".Herdr.app.lapctl-old")));
    }

    #[test]
    fn install_dmg_uses_ditto_and_detaches() {
        let dmg_bytes = b"fake-dmg-payload".to_vec();
        let dmg_sha = sha256_bytes(&dmg_bytes);

        let fetcher = Arc::new(FakeHttpFetcher::new());
        fetcher.register("https://example.test/TestApp.dmg", dmg_bytes);

        let tmp = tempfile::tempdir().unwrap();
        let apps_dir = tmp.path().join("Applications");
        let runner = Arc::new(FakeCommandRunner::new());
        runner.on_prefix("hdiutil", &["attach"], CommandOutput::ok(""));
        runner.on_prefix("hdiutil", &["detach"], CommandOutput::ok(""));
        runner.on_prefix("ditto", &[], CommandOutput::ok(""));
        runner.on_prefix("xattr", &["-dr"], CommandOutput::ok(""));

        let fs = Arc::new(LocalFs::new(tmp.path()));
        let mut ctx = Ctx::new(tmp.path(), Arc::clone(&runner) as _, fs);
        ctx.platform = Platform::new(Platform::AARCH64_APPLE_DARWIN);

        let locked = LockedPackage {
            id: ResourceId::pkg(InstallerKind::Url, "testapp"),
            name: "testapp".into(),
            installer: InstallerKind::Url,
            version: "1.0.0".into(),
            platform: Platform::AARCH64_APPLE_DARWIN.into(),
            url: Some("https://example.test/TestApp.dmg".into()),
            sha256: Some(dmg_sha),
            cask: false,
            tap: None,
            features: vec![],
            git: None,
            branch: None,
            module: None,
            python: None,
            bin: Some("TestApp".into()),
            needs_sudo: false,
        };

        let installer = UrlInstaller::with_applications_dir(fetcher, &apps_dir);
        installer.install(&locked, &ctx).unwrap();

        let cmds = runner.recorded();
        assert!(
            cmds.iter()
                .any(|c| c.program == "hdiutil" && c.args[0] == "attach")
        );
        assert!(cmds.iter().any(|c| c.program == "ditto"));
        assert!(
            cmds.iter()
                .any(|c| c.program == "hdiutil" && c.args[0] == "detach")
        );
        assert!(
            cmds.iter()
                .any(|c| c.program == "xattr" && c.args[0] == "-dr")
        );
    }

    #[test]
    fn observe_detects_preexisting_app_bundle_version_from_info_plist() {
        let tmp = tempfile::tempdir().unwrap();
        let apps_dir = tmp.path().join("Applications");
        let fs = Arc::new(LocalFs::new(tmp.path()));

        let plist_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleShortVersionString</key>
  <string>0.1.12</string>
</dict>
</plist>"#;
        fs.write(&apps_dir.join("Herdr.app/Contents/Info.plist"), plist_xml)
            .unwrap();

        let mut ctx = Ctx::new(
            tmp.path(),
            Arc::new(FakeCommandRunner::new()),
            Arc::clone(&fs) as _,
        );
        ctx.platform = Platform::new(Platform::AARCH64_APPLE_DARWIN);
        let installer = Arc::new(UrlInstaller::with_applications_dir(
            Arc::new(FakeHttpFetcher::new()),
            &apps_dir,
        ));
        let observed = installer.observe(&ctx).unwrap();
        let app = observed.iter().find(|p| p.name == "herdr").unwrap();
        assert_eq!(app.version.as_deref(), Some("0.1.12"));
        assert!(app.sha256.is_none());

        // Matching version via Info.plist should plan as up-to-date even without a receipt.
        let locked_same = LockedPackage {
            id: ResourceId::pkg(InstallerKind::Url, "herdr"),
            name: "herdr".into(),
            installer: InstallerKind::Url,
            version: "0.1.12".into(),
            platform: Platform::AARCH64_APPLE_DARWIN.into(),
            url: Some("https://example.test/Herdr.zip".into()),
            sha256: Some("a".repeat(64)),
            cask: false,
            tap: None,
            features: vec![],
            git: None,
            branch: None,
            module: None,
            python: None,
            bin: Some("Herdr".into()),
            needs_sudo: false,
        };
        let batch = Arc::new(crate::BatchObserver::new());
        let res_same =
            crate::PackageResource::new(locked_same.clone(), installer.clone(), batch.clone(), &[]);
        let obs = lapctl_core::Resource::observe(&res_same, &ctx).unwrap();
        assert!(
            lapctl_core::Resource::plan(&res_same, &obs, &ctx)
                .unwrap()
                .is_none()
        );

        // Newer version in lock should plan an Update.
        let mut locked_newer = locked_same;
        locked_newer.version = "0.2.0".into();
        let res_newer = crate::PackageResource::new(locked_newer, installer, batch, &[]);
        let obs_newer = lapctl_core::Resource::observe(&res_newer, &ctx).unwrap();
        let action = lapctl_core::Resource::plan(&res_newer, &obs_newer, &ctx)
            .unwrap()
            .unwrap();
        assert_eq!(action.action, lapctl_core::ActionKind::Update);
    }

    #[test]
    fn linux_deb_appimage_templates_and_no_quarantine() {
        let linux = Platform::new(Platform::X86_64_UNKNOWN_LINUX_GNU);
        assert_eq!(
            expand_template("starship-{arch}-unknown-linux-gnu.tar.gz", "1.0.0", &linux),
            "starship-x86_64-unknown-linux-gnu.tar.gz"
        );
        assert_eq!(
            expand_template("tool_{os}_{arch}.tar.gz", "1.0.0", &linux),
            "tool_linux_amd64.tar.gz"
        );
        assert_eq!(
            detect_format("https://example.test/app_1.0_amd64.deb"),
            ArtifactFormat::Deb
        );
        assert_eq!(
            detect_format("https://example.test/App-1.0.AppImage"),
            ArtifactFormat::AppImage
        );

        let tmp = tempfile::tempdir().unwrap();
        let fs = Arc::new(LocalFs::new(tmp.path()));
        let runner = Arc::new(FakeCommandRunner::new());
        let deb_bytes = b"fake-deb-payload".to_vec();
        let deb_sha = sha256_bytes(&deb_bytes);
        let appimage_bytes = b"#!/bin/sh\necho hi\n".to_vec();
        let appimage_sha = sha256_bytes(&appimage_bytes);

        let fetcher = Arc::new(FakeHttpFetcher::new());
        fetcher.register("https://example.test/demo_1.0_amd64.deb", deb_bytes);
        fetcher.register("https://example.test/Demo.AppImage", appimage_bytes);

        let mut ctx = Ctx::new(tmp.path(), Arc::clone(&runner) as _, Arc::clone(&fs) as _);
        ctx.platform = linux.clone();
        let installer = UrlInstaller::new(fetcher);

        // .deb resolves with needs_sudo=true and installs via `sudo apt-get install -y <path>.deb`.
        let deb_spec = PackageSpec {
            name: "demo".into(),
            installer: InstallerKind::Url,
            version: Some("1.0".into()),
            cask: false,
            tap: None,
            features: vec![],
            git: None,
            branch: None,
            module: None,
            python: None,
            url: Some("https://example.test/demo_1.0_amd64.deb".into()),
            github: None,
            asset: None,
            bin: None,
            sha256: None,
            os: vec![],
        };
        let locked_deb = installer.resolve(&deb_spec, &linux).unwrap();
        assert!(locked_deb.needs_sudo);
        assert_eq!(locked_deb.sha256.as_deref(), Some(deb_sha.as_str()));

        let deb_cache_path = ctx
            .downloads_cache_dir()
            .join(format!("demo-{deb_sha}.deb"))
            .display()
            .to_string();
        runner.on_exact(
            "sudo",
            &["apt-get", "install", "-y", &deb_cache_path],
            CommandOutput::ok(""),
        );
        installer.install(&locked_deb, &ctx).unwrap();

        // .AppImage installs executable into ~/.local/bin without running xattr.
        let app_spec = PackageSpec {
            name: "demo-app".into(),
            url: Some("https://example.test/Demo.AppImage".into()),
            bin: Some("demo-app".into()),
            ..deb_spec.clone()
        };
        let locked_app = installer.resolve(&app_spec, &linux).unwrap();
        assert!(!locked_app.needs_sudo);
        assert_eq!(locked_app.sha256.as_deref(), Some(appimage_sha.as_str()));
        installer.install(&locked_app, &ctx).unwrap();
        assert!(fs.exists(&fs.expand_tilde("~/.local/bin/demo-app")));
        assert!(!runner.recorded().iter().any(|c| c.program == "xattr"));

        // .dmg fails cleanly on Linux.
        let dmg_spec = PackageSpec {
            name: "maconly".into(),
            url: Some("https://example.test/MacOnly.dmg".into()),
            ..deb_spec
        };
        assert!(installer.resolve(&dmg_spec, &linux).is_err());
    }
}
