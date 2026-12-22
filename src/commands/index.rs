use std::{fs, path::Path, time::Instant};

use anyhow::{Context, Result};
use policy_kernel::path::relative_path;

use crate::{
    cli::IndexArgs,
    config::{Config, workspace_for_path},
    events::{EventLog, emit_command_invocation},
    manifest::{INDEX_VERSION, Manifest, read_manifest, write_manifest},
    search::build_index,
    source::{collect_sources, external_authorities_from_chunks, parse_source, source_hashes},
    util::epoch_seconds,
    vocab::Vocab,
};

pub(crate) struct IndexOutcome {
    pub(crate) status: &'static str,
    pub(crate) sources: usize,
    pub(crate) chunks: usize,
}

pub(crate) fn index_command(
    root: &Path,
    config: &Config,
    args: IndexArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let started = Instant::now();
    let outcome = rebuild_index(root, config, args.force)?;
    match outcome.status {
        "current" => println!("index is current: {} sources", outcome.sources),
        _ => println!(
            "indexed {} chunks from {} sources",
            outcome.chunks, outcome.sources
        ),
    }
    let manifest = read_manifest(&root.join(&config.manifest_path))?;
    emit_command_invocation(
        event_log,
        "index",
        started,
        &manifest,
        None,
        Some(outcome.sources),
    )
}

/// Rebuild the index when sources or dictionary fingerprints changed; returns the
/// outcome so vocabulary mutations can refresh the index without duplicate events.
pub(crate) fn rebuild_index(root: &Path, config: &Config, force: bool) -> Result<IndexOutcome> {
    let sources = collect_sources(root, config)?;
    let source_hashes = source_hashes(root, &sources)?;
    let vocab = Vocab::load(root)?;
    let dictionaries = vocab.fingerprint();
    let manifest_path = root.join(&config.manifest_path);
    let existing_manifest = read_manifest(&manifest_path)?;
    let index_path = root.join(&config.index_dir);

    if !force
        && existing_manifest.index_version == INDEX_VERSION
        && existing_manifest.sources == source_hashes
        && existing_manifest.dictionaries.as_ref() == Some(&dictionaries)
        && index_path.join("meta.json").is_file()
        && !root.join(".memroute/index.building").exists()
    {
        return Ok(IndexOutcome {
            status: "current",
            sources: sources.len(),
            chunks: 0,
        });
    }

    let mut chunks = Vec::new();
    for source in &sources {
        let workspace = workspace_for_path(root, config, source)?;
        let relative = relative_path(root.join(&workspace.path), source)?;
        let mut file_chunks = parse_source(&workspace.name, &relative, source)?;
        file_chunks.extend(external_authorities_from_chunks(&file_chunks));
        chunks.extend(file_chunks);
    }
    if !vocab.entities.is_empty() {
        for chunk in &mut chunks {
            chunk.entity_terms =
                vocab.entity_terms_in(&format!("{} {}", chunk.heading_path, chunk.body));
        }
    }

    let temp_index_path = root.join(".memroute/index.building");
    if temp_index_path.exists() {
        fs::remove_dir_all(&temp_index_path).with_context(|| {
            format!("remove stale temporary index {}", temp_index_path.display())
        })?;
    }
    fs::create_dir_all(&temp_index_path)
        .with_context(|| format!("create temporary index {}", temp_index_path.display()))?;

    build_index(&temp_index_path, &chunks)?;
    let parent = index_path
        .parent()
        .context("index directory must have a parent")?;
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    if index_path.exists() {
        fs::remove_dir_all(&index_path)
            .with_context(|| format!("remove old index {}", index_path.display()))?;
    }
    fs::rename(&temp_index_path, &index_path).with_context(|| {
        format!(
            "atomically install index {} -> {}",
            temp_index_path.display(),
            index_path.display()
        )
    })?;

    let manifest = Manifest {
        index_version: INDEX_VERSION,
        indexed_at_epoch_secs: epoch_seconds(),
        sources: source_hashes,
        dictionaries: Some(dictionaries),
    };
    write_manifest(&manifest_path, &manifest)?;
    Ok(IndexOutcome {
        status: "rebuilt",
        sources: sources.len(),
        chunks: chunks.len(),
    })
}

/// Rebuild the index unless the global `--no-index` switch is set.
///
/// Write commands use this so batch workflows can skip the per-write rebuild and
/// run `memroute index` once afterwards. The returned status is `None` when the
/// rebuild was skipped; callers report `index_status: "skipped"` in that case.
pub(crate) fn maybe_rebuild_index(
    root: &Path,
    config: &Config,
) -> Result<Option<IndexOutcome>> {
    if crate::util::NO_INDEX.load(std::sync::atomic::Ordering::Relaxed) {
        return Ok(None);
    }
    Ok(Some(rebuild_index(root, config, false)?))
}
