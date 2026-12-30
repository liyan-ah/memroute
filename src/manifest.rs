use std::{collections::BTreeMap, fs, path::Path};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::util::value_fingerprint;
use crate::vocab::DictionariesFingerprint;

pub(crate) const INDEX_VERSION: u32 = 8;

/// What the manifest records for one indexed source file.
///
/// `sha256` is the whole-file hash (quick "did anything change" test),
/// `bytes` lets a reader see the size that was indexed, and `sections` maps
/// each indexed section's heading path to the hash of its chunk body so an
/// incremental update can replace only the sections that moved.
///
/// `sections` is keyed by the chunk's heading path; the value is the same
/// `sha256:<hex>` body hash `SearchResult::content_hash` exposes, so a section
/// that did not change keeps its documents untouched.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SourceEntry {
    pub(crate) sha256: String,
    #[serde(default)]
    pub(crate) bytes: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) sections: BTreeMap<String, String>,
}

#[derive(Debug, Serialize, Deserialize, Default)]
pub(crate) struct Manifest {
    pub(crate) index_version: u32,
    pub(crate) indexed_at_epoch_secs: u64,
    pub(crate) sources: BTreeMap<String, SourceEntry>,
    /// Fingerprints of the entity/synonym dictionaries used for token protection
    /// and query expansion. Missing in pre-dictionary manifests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) dictionaries: Option<DictionariesFingerprint>,
    /// Fingerprint of the Tantivy schema (fields, options, tokenizers, and the
    /// `INDEX_VERSION`) that built the index. A mismatch with the running
    /// binary forces a full rebuild instead of reporting the index as current.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) schema: Option<String>,
}

pub(crate) fn manifest_fingerprint(manifest: &Manifest) -> String {
    let encoded = serde_json::to_vec(manifest).unwrap_or_default();
    value_fingerprint(&String::from_utf8_lossy(&encoded))
}

pub(crate) fn read_manifest(path: &Path) -> Result<Manifest> {
    if !path.is_file() {
        return Ok(Manifest::default());
    }
    let raw =
        fs::read_to_string(path).with_context(|| format!("read manifest {}", path.display()))?;
    parse_manifest(&raw).context("parse manifest")
}

/// Parse a manifest, tolerating the pre-`SourceEntry` layout where `sources`
/// was a plain `path -> sha256` map. Such a manifest is reported as an
/// outdated one (version 0, no section hashes) so the next `index` run falls
/// back to a full rebuild instead of failing every command that reads it.
fn parse_manifest(raw: &str) -> Result<Manifest> {
    if let Ok(manifest) = serde_json::from_str::<Manifest>(raw) {
        return Ok(manifest);
    }
    let value: serde_json::Value = serde_json::from_str(raw)?;
    let legacy_sources = value
        .get("sources")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|sources| sources.values().all(serde_json::Value::is_string));
    if !legacy_sources {
        bail!("unsupported manifest layout");
    }
    Ok(Manifest {
        index_version: 0,
        indexed_at_epoch_secs: value
            .get("indexed_at_epoch_secs")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_default(),
        sources: BTreeMap::new(),
        dictionaries: value
            .get("dictionaries")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?,
        schema: value
            .get("schema")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
    })
}

pub(crate) fn write_manifest(path: &Path, manifest: &Manifest) -> Result<()> {
    let parent = path.parent().context("manifest must have parent")?;
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let raw = serde_json::to_string_pretty(manifest)?;
    fs::write(path, format!("{raw}\n")).with_context(|| format!("write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_string_sources_parse_as_outdated_manifest() {
        let legacy = r#"{"index_version":7,"indexed_at_epoch_secs":5,"sources":{"domain/memory/a.md":"abc"},"schema":"s"}"#;
        let manifest = parse_manifest(legacy).unwrap();
        assert_eq!(manifest.index_version, 0);
        assert!(manifest.sources.is_empty());
        assert_eq!(manifest.indexed_at_epoch_secs, 5);
        assert_eq!(manifest.schema.as_deref(), Some("s"));
    }

    #[test]
    fn malformed_manifests_are_rejected() {
        assert!(parse_manifest("{").is_err());
        assert!(parse_manifest(r#"{"sources":[]}"#).is_err());
    }
}
