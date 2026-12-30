//! `status`: build provenance, workspace layout, and index freshness.
//!
//! Read-only report that lets an agent or operator confirm which binary and
//! source tree produced the index before reproducing behaviour.

use std::{collections::BTreeMap, fs, path::Path, time::Instant};

use anyhow::Result;
use policy_kernel::constants::MEMORY_DIR;
use serde::Serialize;

use crate::{
    cli::StatusArgs,
    commands::index::same_sources,
    config::{Config, enabled_domains},
    events::{EventLog, emit_command_invocation},
    manifest::{INDEX_VERSION, Manifest, SourceEntry, manifest_fingerprint, read_manifest},
    search::{open_index, schema_fingerprint},
    source::{collect_sources, source_hashes},
    util::{
        VERSION, build_time, datetime_from_epoch, git_dirty, git_sha, print_output,
        value_fingerprint, version_line,
    },
    vocab::Vocab,
};

#[derive(Debug, Serialize)]
pub(crate) struct StatusOutput {
    version: String,
    version_line: String,
    git_sha: String,
    git_dirty: bool,
    build_time: String,
    workspace_root: String,
    config_path: String,
    index: IndexStatus,
    vocab: VocabStatus,
    event_log: EventLogStatus,
    domains: Vec<DomainStatus>,
    notes: Vec<String>,
}

#[derive(Debug, Serialize)]
struct IndexStatus {
    index_dir: String,
    fingerprint: String,
    indexed_at: String,
    index_version: u32,
    sources: usize,
    chunks: u64,
    current: bool,
}

#[derive(Debug, Serialize)]
struct VocabStatus {
    entities: usize,
    synonyms: usize,
    fingerprint: String,
}

#[derive(Debug, Serialize)]
struct EventLogStatus {
    path: String,
    exists: bool,
    size_bytes: u64,
}

#[derive(Debug, Serialize)]
struct DomainStatus {
    name: String,
    path: String,
    enabled: bool,
    memory_files: usize,
}

pub(crate) fn status_command(
    root: &Path,
    config: &Config,
    _args: &StatusArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let started = Instant::now();
    let manifest_path = root.join(&config.manifest_path);
    let manifest = read_manifest(&manifest_path)?;
    let vocab = Vocab::load(root)?;
    let source_hashes = source_hashes(root, &collect_sources(root, config)?)?;
    let index_status = index_status(config, &manifest, &vocab, &source_hashes, root);
    let vocab_status = vocab_status(&vocab, &manifest);
    let event_log_status = event_log_status(event_log);
    let domains = enabled_domains(config)
        .map(|domain| DomainStatus {
            name: domain.name.clone(),
            path: domain.path.clone(),
            enabled: domain.enabled,
            memory_files: count_memory_files(&root.join(&domain.path)),
        })
        .collect::<Vec<_>>();

    let mut notes = Vec::new();
    if git_dirty() {
        notes.push(
            "Binary was built from a dirty working tree; behaviour may not match the last commit."
                .to_owned(),
        );
    }
    if event_log.is_none() {
        notes.push(
            "Event logging is disabled for this invocation; feedback coverage is unavailable."
                .to_owned(),
        );
    }
    if !index_status.current {
        notes.push(format!(
            "Index is missing or stale; rebuild with `memroute --root {} index`.",
            root.display()
        ));
    }

    let output = StatusOutput {
        version: VERSION.to_owned(),
        version_line: version_line(),
        git_sha: git_sha().to_owned(),
        git_dirty: git_dirty(),
        build_time: build_time(),
        workspace_root: root.display().to_string(),
        config_path: root.join(crate::config::CONFIG_FILE).display().to_string(),
        index: index_status,
        vocab: vocab_status,
        event_log: event_log_status,
        domains,
        notes,
    };
    emit_command_invocation(
        event_log,
        "status",
        started,
        &manifest,
        None,
        Some(output.domains.len()),
    )?;
    print_output(&output)
}

/// Index freshness and document count; `current` mirrors the rebuild
/// condition used by `index`.
fn index_status(
    config: &Config,
    manifest: &Manifest,
    vocab: &Vocab,
    source_hashes: &BTreeMap<String, SourceEntry>,
    root: &Path,
) -> IndexStatus {
    let index_dir = root.join(&config.index_dir);
    let dictionaries = vocab.fingerprint();
    let schema = schema_fingerprint();
    let current = manifest.index_version == INDEX_VERSION
        && manifest.schema.as_deref() == Some(schema.as_str())
        && same_sources(&manifest.sources, source_hashes)
        && manifest.dictionaries.as_ref() == Some(&dictionaries)
        && index_dir.join("meta.json").is_file()
        && !root.join(".memroute/index.building").exists();
    let chunks = open_index(root, config)
        .ok()
        .and_then(|index| {
            let reader = index.reader().ok()?;
            Some(reader.searcher().num_docs())
        })
        .unwrap_or(0);
    IndexStatus {
        index_dir: config.index_dir.clone(),
        fingerprint: manifest_fingerprint(manifest),
        indexed_at: datetime_from_epoch(manifest.indexed_at_epoch_secs),
        index_version: manifest.index_version,
        sources: manifest.sources.len(),
        chunks,
        current,
    }
}

fn vocab_status(vocab: &Vocab, manifest: &Manifest) -> VocabStatus {
    let fingerprint = manifest.dictionaries.as_ref().map_or_else(
        || value_fingerprint(""),
        |dictionaries| value_fingerprint(&serde_json::to_string(dictionaries).unwrap_or_default()),
    );
    VocabStatus {
        entities: vocab.entities.len(),
        synonyms: vocab.synonyms.len(),
        fingerprint,
    }
}

fn event_log_status(event_log: Option<&EventLog>) -> EventLogStatus {
    event_log.map_or_else(
        || EventLogStatus {
            path: Path::new(crate::config::EVENT_LOG_PATH)
                .display()
                .to_string(),
            exists: false,
            size_bytes: 0,
        },
        |event_log| EventLogStatus {
            path: event_log.path.display().to_string(),
            exists: event_log.path.exists(),
            size_bytes: fs::metadata(&event_log.path).map_or(0, |meta| meta.len()),
        },
    )
}

fn count_memory_files(domain_root: &Path) -> usize {
    let memory_dir = domain_root.join(MEMORY_DIR);
    if !memory_dir.is_dir() {
        return 0;
    }
    walkdir::WalkDir::new(memory_dir)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_type().is_file() && entry.path().extension().is_some_and(|ext| ext == "md")
        })
        .count()
}
