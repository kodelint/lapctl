//! SHA256 hashing and cross-machine fingerprint calculation and diffing.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::CoreResult;
use crate::fs::Fs;
use crate::resource::{ObservedResource, ResourceId, ResourceKind};

/// Compute the lowercase hex SHA256 digest of a byte slice.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Compute the lowercase hex SHA256 digest of a file through [`Fs`].
pub fn sha256_file(fs: &dyn Fs, path: &Path) -> CoreResult<String> {
    let bytes = fs.read(path)?;
    Ok(sha256_bytes(&bytes))
}

/// Single resource contribution to a machine fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FingerprintEntry {
    /// Stable resource identifier.
    pub id: ResourceId,
    /// Resource category.
    pub kind: ResourceKind,
    /// Observed version string, if any.
    pub version: Option<String>,
    /// Observed content hash, if any (secrets contribute only a presence/mode marker).
    pub content_hash: Option<String>,
}

/// Deterministic machine fingerprint across all managed resources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineFingerprint {
    /// Schema version for `--json` stability.
    pub schema_version: u32,
    /// Overall SHA256 hash over sorted entries.
    pub hash: String,
    /// Sorted per-resource entries included in the hash.
    pub entries: Vec<FingerprintEntry>,
}

impl MachineFingerprint {
    /// Build a deterministic fingerprint from a slice of observed resources.
    ///
    /// Secrets never contribute raw values, only `"present:<mode>"` or `"missing"`.
    pub fn from_observed(observed: &[ObservedResource]) -> Self {
        let mut entries: Vec<FingerprintEntry> = observed
            .iter()
            .map(|obs| {
                let content_hash = match obs.kind {
                    ResourceKind::Secret | ResourceKind::SecretFile => {
                        if obs.exists {
                            let mode = obs.mode.unwrap_or(0o600);
                            Some(format!("present:{mode:04o}"))
                        } else {
                            Some("missing".to_string())
                        }
                    }
                    _ => obs.content_hash.clone(),
                };
                FingerprintEntry {
                    id: obs.id.clone(),
                    kind: obs.kind,
                    version: obs.version.clone(),
                    content_hash,
                }
            })
            .collect();

        entries.sort_by(|a, b| a.id.cmp(&b.id));

        let mut hasher = Sha256::new();
        for entry in &entries {
            hasher.update(entry.id.as_str().as_bytes());
            hasher.update(b"\0");
            if let Some(ver) = &entry.version {
                hasher.update(ver.as_bytes());
            }
            hasher.update(b"\0");
            if let Some(hash) = &entry.content_hash {
                hasher.update(hash.as_bytes());
            }
            hasher.update(b"\n");
        }

        Self {
            schema_version: 1,
            hash: hex::encode(hasher.finalize()),
            entries,
        }
    }
}

/// Classification of a difference between two machine fingerprints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FingerprintDiffKind {
    /// Resource exists only on this machine.
    OnlyLocal,
    /// Resource exists only on the remote machine.
    OnlyRemote,
    /// Resource exists on both machines with a different version or hash.
    Changed,
}

/// Difference for a single resource between two laptops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FingerprintDiff {
    /// Resource identifier.
    pub id: ResourceId,
    /// Difference kind.
    pub kind: FingerprintDiffKind,
    /// Local entry if present.
    pub local: Option<FingerprintEntry>,
    /// Remote entry if present.
    pub remote: Option<FingerprintEntry>,
}

/// Compare two machine fingerprints and return the sorted list of differing resources.
pub fn diff_fingerprints(
    local: &MachineFingerprint,
    remote: &MachineFingerprint,
) -> Vec<FingerprintDiff> {
    let local_map: BTreeMap<&ResourceId, &FingerprintEntry> =
        local.entries.iter().map(|e| (&e.id, e)).collect();
    let remote_map: BTreeMap<&ResourceId, &FingerprintEntry> =
        remote.entries.iter().map(|e| (&e.id, e)).collect();

    let mut all_ids: Vec<&ResourceId> =
        local_map.keys().chain(remote_map.keys()).copied().collect();
    all_ids.sort();
    all_ids.dedup();

    let mut diffs = Vec::new();
    for id in all_ids {
        match (local_map.get(id), remote_map.get(id)) {
            (Some(l), Some(r)) if l != r => diffs.push(FingerprintDiff {
                id: id.clone(),
                kind: FingerprintDiffKind::Changed,
                local: Some((*l).clone()),
                remote: Some((*r).clone()),
            }),
            (Some(l), None) => diffs.push(FingerprintDiff {
                id: id.clone(),
                kind: FingerprintDiffKind::OnlyLocal,
                local: Some((*l).clone()),
                remote: None,
            }),
            (None, Some(r)) => diffs.push(FingerprintDiff {
                id: id.clone(),
                kind: FingerprintDiffKind::OnlyRemote,
                local: None,
                remote: Some((*r).clone()),
            }),
            _ => {}
        }
    }
    diffs
}
