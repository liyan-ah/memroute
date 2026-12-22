use std::{fs, path::Path};

use anyhow::{Context, Result, bail};
use policy_kernel::path::is_markdown;
use serde::Serialize;
use walkdir::WalkDir;

use crate::{
    cli::{VocabArgs, VocabCommand, VocabKindArg},
    commands::index::maybe_rebuild_index,
    config::{Config, enabled_workspaces, require_workspace},
    util::print_output,
    vocab::Vocab,
};

#[derive(Debug, Serialize)]
pub(crate) struct VocabOutput {
    kind: String,
    action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    index_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    entities: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    synonyms: Option<Vec<Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dead_entities: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    overlapping_entities: Option<Vec<String>>,
}

#[allow(clippy::too_many_lines)]
pub(crate) fn vocab_command(root: &Path, config: &Config, args: VocabArgs) -> Result<()> {
    match args.command {
        VocabCommand::List { kind } => {
            let vocab = Vocab::load(root)?;
            let output = VocabOutput {
                kind: kind.map_or_default(|value| value.as_str().to_owned()),
                action: "list".to_owned(),
                source: None,
                index_status: None,
                entities: (kind.is_none_or(|value| value == VocabKindArg::Entity))
                    .then(|| vocab.entities.clone()),
                synonyms: (kind.is_none_or(|value| value == VocabKindArg::Synonym))
                    .then(|| vocab.synonyms.clone()),
                dead_entities: None,
                overlapping_entities: None,
            };
            print_output(&output)
        }
        VocabCommand::Add {
            kind,
            source,
            oneway,
            terms,
        } => {
            let mut vocab = Vocab::load(root)?;
            match kind {
                VocabKindArg::Entity => {
                    for term in terms {
                        let term = term.trim().to_owned();
                        if !term.is_empty() && !vocab.entities.contains(&term) {
                            vocab.entities.push(term);
                        }
                    }
                }
                VocabKindArg::Synonym => {
                    if terms.len() < 2 {
                        bail!("synonym add requires two terms: `a b`");
                    }
                    let pair = if oneway {
                        vec![
                            terms[0].trim().to_owned(),
                            terms[1].trim().to_owned(),
                            "one".to_owned(),
                        ]
                    } else {
                        vec![terms[0].trim().to_owned(), terms[1].trim().to_owned()]
                    };
                    if !vocab.synonyms.contains(&pair) {
                        vocab.synonyms.push(pair);
                    }
                }
            }
            vocab.save(root)?;
            let outcome = maybe_rebuild_index(root, config)?;
            let output = VocabOutput {
                kind: kind.as_str().to_owned(),
                action: "add".to_owned(),
                source,
                index_status: Some(
                    outcome
                        .as_ref()
                        .map(|o| o.status)
                        .unwrap_or("skipped")
                        .to_owned(),
                ),
                entities: None,
                synonyms: None,
                dead_entities: None,
                overlapping_entities: None,
            };
            print_output(&output)
        }
        VocabCommand::Remove { kind, terms } => {
            let mut vocab = Vocab::load(root)?;
            match kind {
                VocabKindArg::Entity => {
                    vocab
                        .entities
                        .retain(|term| !terms.contains(&term.to_owned()));
                }
                VocabKindArg::Synonym => {
                    for pair in terms.chunks(2) {
                        if pair.len() == 2 {
                            vocab.synonyms.retain(|existing| {
                                !(existing[0] == pair[0] && existing[1] == pair[1])
                            });
                        }
                    }
                }
            }
            vocab.save(root)?;
let outcome = maybe_rebuild_index(root, config)?;
let output = VocabOutput {
    kind: kind.as_str().to_owned(),
    action: "remove".to_owned(),
    source: None,
    index_status: Some(
        outcome
            .as_ref()
            .map(|o| o.status)
            .unwrap_or("skipped")
            .to_owned(),
    ),
                entities: None,
                synonyms: None,
                dead_entities: None,
                overlapping_entities: None,
            };
            print_output(&output)
        }
        VocabCommand::Stats { workspace } => {
            let vocab = Vocab::load(root)?;
            let mut corpus = String::new();
            let mut roots = Vec::new();
            if let Some(workspace_name) = workspace {
                let workspace = require_workspace(config, &workspace_name)?;
                roots.push(root.join(&workspace.path));
            } else {
                roots
                    .extend(enabled_workspaces(config).map(|workspace| root.join(&workspace.path)));
            }
            for root_dir in roots {
                for entry in WalkDir::new(&root_dir).into_iter().filter_map(Result::ok) {
                    if entry.file_type().is_file()
                        && is_markdown(entry.path())
                        && let Ok(content) = fs::read_to_string(entry.path())
                    {
                        corpus.push_str(&content);
                        corpus.push('\n');
                    }
                }
            }
            let lower = corpus.to_lowercase();
            let dead_entities = vocab
                .entities
                .iter()
                .filter(|term| !lower.contains(term.to_lowercase().as_str()))
                .cloned()
                .collect();
            let overlapping_entities = vocab
                .entities
                .iter()
                .filter(|term| {
                    vocab.entities.iter().any(|other| {
                        other.len() > term.len()
                            && other.to_lowercase().contains(term.to_lowercase().as_str())
                    })
                })
                .cloned()
                .collect();
            let output = VocabOutput {
                kind: "stats".to_owned(),
                action: "stats".to_owned(),
                source: None,
                index_status: None,
                entities: Some(vocab.entities.clone()),
                synonyms: Some(vocab.synonyms),
                dead_entities: Some(dead_entities),
                overlapping_entities: Some(overlapping_entities),
            };
            print_output(&output)
        }
        VocabCommand::Export { path } => {
            let vocab = Vocab::load(root)?;
            fs::write(&path, serde_json::to_string_pretty(&vocab)?)
                .with_context(|| format!("write dictionaries {}", path.display()))?;
            let output = VocabOutput {
                kind: "all".to_owned(),
                action: "export".to_owned(),
                source: None,
                index_status: None,
                entities: Some(vocab.entities),
                synonyms: Some(vocab.synonyms),
                dead_entities: None,
                overlapping_entities: None,
            };
            print_output(&output)
        }
        VocabCommand::Import { path } => {
            let raw = fs::read_to_string(&path)
                .with_context(|| format!("read dictionaries {}", path.display()))?;
            let mut vocab: Vocab = serde_json::from_str(&raw).context("parse dictionaries")?;
            vocab.normalize();
            vocab.save(root)?;
let outcome = maybe_rebuild_index(root, config)?;
let output = VocabOutput {
    kind: "all".to_owned(),
    action: "import".to_owned(),
    source: None,
    index_status: Some(
        outcome
            .as_ref()
            .map(|o| o.status)
            .unwrap_or("skipped")
            .to_owned(),
    ),
                entities: None,
                synonyms: None,
                dead_entities: None,
                overlapping_entities: None,
            };
            print_output(&output)
        }
    }
}
