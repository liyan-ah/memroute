use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::VOCAB_DIR;
use crate::util::value_fingerprint;

#[derive(Debug, Serialize, Deserialize, Default, Clone, PartialEq, Eq)]
pub(crate) struct DictionariesFingerprint {
    entities: String,
    synonyms: String,
}

/// Agent-maintained entity and synonym dictionaries. They are edited only through
/// the `vocab` CLI, used only by memroute, and never returned as knowledge evidence.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub(crate) struct Vocab {
    #[serde(default)]
    pub(crate) entities: Vec<String>,
    /// `[a, b]` is a symmetric pair; `[a, b, "one"]` is directional `a -> b`.
    #[serde(default)]
    pub(crate) synonyms: Vec<Vec<String>>,
}

impl Vocab {
    fn path(root: &Path) -> PathBuf {
        root.join(VOCAB_DIR).join("dictionaries.json")
    }

    pub(crate) fn load(root: &Path) -> Result<Self> {
        let path = Self::path(root);
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("read dictionaries {}", path.display()))?;
        let mut vocab: Self = serde_json::from_str(&raw).context("parse dictionaries")?;
        vocab.normalize();
        Ok(vocab)
    }

    pub(crate) fn save(&self, root: &Path) -> Result<()> {
        let path = Self::path(root);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        }
        let mut normalized = self.clone();
        normalized.normalize();
        fs::write(&path, serde_json::to_string_pretty(&normalized)?)
            .with_context(|| format!("write dictionaries {}", path.display()))
    }

    pub(crate) fn normalize(&mut self) {
        self.entities = self
            .entities
            .iter()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.entities
            .sort_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
        self.synonyms = self
            .synonyms
            .iter()
            .filter_map(|pair| {
                let values = pair
                    .iter()
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty())
                    .collect::<Vec<_>>();
                match values.len() {
                    2 => Some(values),
                    3 if values[2] == "one" => Some(values),
                    _ => None,
                }
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
    }

    pub(crate) fn fingerprint(&self) -> DictionariesFingerprint {
        DictionariesFingerprint {
            entities: value_fingerprint(&serde_json::to_string(&self.entities).unwrap_or_default()),
            synonyms: value_fingerprint(&serde_json::to_string(&self.synonyms).unwrap_or_default()),
        }
    }

    /// Entity terms present in `text`, longest match first; shorter terms contained
    /// in a longer matched term are dropped so `catalog-v3` does not shadow
    /// `catalog-v3-5`.
    pub(crate) fn entity_terms_in(&self, text: &str) -> Vec<String> {
        let lower = text.to_lowercase();
        let mut matched = self
            .entities
            .iter()
            .filter(|term| !term.is_empty() && lower.contains(term.to_lowercase().as_str()))
            .collect::<Vec<_>>();
        matched.sort_by_key(|term| std::cmp::Reverse(term.len()));
        let mut kept: Vec<String> = Vec::new();
        for term in matched {
            let term_lower = term.to_lowercase();
            if kept
                .iter()
                .any(|kept| kept.to_lowercase().contains(term_lower.as_str()))
            {
                continue;
            }
            kept.push(term.clone());
        }
        kept
    }

    pub(crate) fn synonyms_for(&self, term: &str) -> Vec<String> {
        let key = term.to_lowercase();
        let mut partners = BTreeSet::new();
        for pair in &self.synonyms {
            match pair.len() {
                2 => {
                    if pair[0].to_lowercase() == key {
                        partners.insert(pair[1].clone());
                    }
                    if pair[1].to_lowercase() == key {
                        partners.insert(pair[0].clone());
                    }
                }
                3 if pair[2] == "one" && pair[0].to_lowercase() == key => {
                    partners.insert(pair[1].clone());
                }
                _ => {}
            }
        }
        partners.into_iter().collect()
    }
}
