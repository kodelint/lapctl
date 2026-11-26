//! Local machine state (`state.json`), resource ownership tracking, and file backups.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use lapctl_core::{ApplyOutcome, CoreError, CoreResult, Fs, ResourceId, ResourceKind};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// Current schema version for `state.json`.
pub const STATE_SCHEMA_VERSION: u32 = 1;

/// Uncommitted per-machine ownership and last-written hash store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateFile {
    /// Schema version.
    pub schema_version: u32,
    /// Per-resource records keyed by stable [`ResourceId`].
    pub resources: BTreeMap<ResourceId, ResourceRecord>,
}

impl Default for StateFile {
    fn default() -> Self {
        Self {
            schema_version: STATE_SCHEMA_VERSION,
            resources: BTreeMap::new(),
        }
    }
}

/// Ownership and history record for a single managed resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceRecord {
    /// Stable resource identifier.
    pub id: ResourceId,
    /// Resource category.
    pub kind: ResourceKind,
    /// True when `lapctl` installed or created this resource and is allowed to prune it.
    pub owned: bool,
    /// Installed version at last apply, if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// UTC RFC 3339 timestamp of the last apply.
    pub installed_at: String,
    /// SHA256 hash of the content `lapctl` last wrote (used to detect local edits).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_written_hash: Option<String>,
    /// Backup path created when replacing an existing file, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<PathBuf>,
    /// Non-secret metadata (for example target path or installer kind).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

impl StateFile {
    /// Load `state.json` via [`Fs`], returning an empty state if the file does not exist.
    pub fn load(fs: &dyn Fs, path: &Path) -> CoreResult<Self> {
        if !fs.exists(path) {
            return Ok(Self::default());
        }
        let raw = fs.read_to_string(path)?;
        serde_json::from_str(&raw).map_err(|e| {
            CoreError::Other(format!(
                "failed to parse state file {}: {e}",
                path.display()
            ))
        })
    }

    /// Persist `state.json` atomically via a temporary sibling file and rename.
    pub fn save(&self, fs: &dyn Fs, path: &Path) -> CoreResult<()> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| CoreError::Other(format!("failed to serialize state: {e}")))?;
        let tmp = path.with_extension("json.tmp");
        fs.write(&tmp, format!("{json}\n").as_bytes())?;
        fs.rename(&tmp, path)
    }

    /// Record a successful [`ApplyOutcome`] as owned by `lapctl`.
    pub fn record_apply(
        &mut self,
        outcome: &ApplyOutcome,
        kind: ResourceKind,
        metadata: BTreeMap<String, String>,
    ) {
        let now = OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into());
        let entry = self
            .resources
            .entry(outcome.id.clone())
            .or_insert_with(|| ResourceRecord {
                id: outcome.id.clone(),
                kind,
                owned: true,
                version: None,
                installed_at: now.clone(),
                last_written_hash: None,
                backup_path: None,
                metadata: BTreeMap::new(),
            });

        entry.kind = kind;
        entry.owned = true;
        entry.installed_at = now;
        if outcome.version.is_some() {
            entry.version.clone_from(&outcome.version);
        }
        if outcome.content_hash.is_some() {
            entry.last_written_hash.clone_from(&outcome.content_hash);
        }
        if outcome.backup_path.is_some() {
            entry.backup_path.clone_from(&outcome.backup_path);
        }
        for (k, v) in metadata {
            entry.metadata.insert(k, v);
        }
    }

    /// Look up the last-written SHA256 hash for a resource.
    pub fn last_written_hash(&self, id: &ResourceId) -> Option<&str> {
        self.resources
            .get(id)
            .and_then(|r| r.last_written_hash.as_deref())
    }

    /// Remove a resource entry after `lapctl prune` uninstalls it.
    pub fn remove(&mut self, id: &ResourceId) -> Option<ResourceRecord> {
        self.resources.remove(id)
    }

    /// Return owned resources present in state that are no longer declared in active config.
    pub fn owned_orphans(&self, active_ids: &BTreeSet<ResourceId>) -> Vec<&ResourceRecord> {
        self.resources
            .values()
            .filter(|rec| rec.owned && !active_ids.contains(&rec.id))
            .collect()
    }
}

/// Copy an existing file into `<backups_dir>/<timestamp>/...` before overwriting it.
///
/// Refuses to back up any path present in `deny_paths` so secret files never reach backups.
pub fn backup_file(
    fs: &dyn Fs,
    backups_dir: &Path,
    source_path: &Path,
    deny_paths: &[PathBuf],
) -> CoreResult<PathBuf> {
    for denied in deny_paths {
        if paths_match(source_path, denied) {
            return Err(CoreError::SecretPolicyViolation(format!(
                "refusing to back up secret path `{}`",
                source_path.display()
            )));
        }
    }

    let now = OffsetDateTime::now_utc();
    let timestamp = format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}{:03}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        now.millisecond()
    );
    let rel = source_path
        .strip_prefix(fs.home_dir())
        .or_else(|_| source_path.strip_prefix("/"))
        .unwrap_or(source_path);
    let dest = backups_dir.join(timestamp).join(rel);
    fs.copy_file(source_path, &dest)?;
    Ok(dest)
}

fn paths_match(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use lapctl_core::LocalFs;

    use super::*;

    #[test]
    fn round_trips_state_and_finds_orphans() {
        let tmp = tempfile::tempdir().unwrap();
        let fs = LocalFs::new(tmp.path());
        let state_path = tmp.path().join(".local/state/lapctl/state.json");

        let mut state = StateFile::load(&fs, &state_path).unwrap();
        assert!(state.resources.is_empty());

        let outcome = ApplyOutcome {
            id: ResourceId::file("~/.zshrc"),
            changed: true,
            version: None,
            content_hash: Some("abc123".into()),
            backup_path: None,
            message: "linked".into(),
        };
        state.record_apply(&outcome, ResourceKind::Dotfile, BTreeMap::new());
        state.save(&fs, &state_path).unwrap();

        let reloaded = StateFile::load(&fs, &state_path).unwrap();
        assert_eq!(
            reloaded.last_written_hash(&ResourceId::file("~/.zshrc")),
            Some("abc123")
        );

        let active = BTreeSet::new();
        let orphans = reloaded.owned_orphans(&active);
        assert_eq!(orphans.len(), 1);
        assert_eq!(orphans[0].id.as_str(), "file:~/.zshrc");
    }

    #[test]
    fn backup_refuses_denied_secret_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let fs = LocalFs::new(tmp.path());
        let secret = tmp.path().join(".config/lapctl/secrets.env");
        fs.write(&secret, b"TOKEN=LAPCTL_CANARY_9f2c\n").unwrap();

        let err = backup_file(
            &fs,
            &tmp.path().join("backups"),
            &secret,
            std::slice::from_ref(&secret),
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::SecretPolicyViolation(_)));
    }
}
