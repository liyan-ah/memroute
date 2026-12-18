use std::{collections::BTreeMap, fs, path::Path};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::util::value_fingerprint;
use crate::vocab::DictionariesFingerprint;

pub(crate) const INDEX_VERSION: u32 = 6;

#[derive(Debug, Serialize, Deserialize, Default)]
pub(crate) struct Manifest {
    pub(crate) index_version: u32,
    pub(crate) indexed_at_epoch_secs: u64,
    pub(crate) sources: BTreeMap<String, String>,
    /// Fingerprints of the entity/synonym dictionaries used for token protection
    /// and query expansion. Missing in pre-dictionary manifests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) dictionaries: Option<DictionariesFingerprint>,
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
    serde_json::from_str(&raw).context("parse manifest")
}

pub(crate) fn write_manifest(path: &Path, manifest: &Manifest) -> Result<()> {
    let parent = path.parent().context("manifest must have parent")?;
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let raw = serde_json::to_string_pretty(manifest)?;
    fs::write(path, format!("{raw}\n")).with_context(|| format!("write {}", path.display()))
}
