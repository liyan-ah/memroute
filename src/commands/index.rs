use std::{fs, path::Path, time::Instant};

use anyhow::{Context, Result};
use policy_kernel::path::relative_path;

use crate::{
    cli::IndexArgs,
    config::{Config, domain_for_path},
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
        let domain = domain_for_path(root, config, source)?;
        let relative = relative_path(root.join(&domain.path), source)?;
        let mut file_chunks = parse_source(&domain.name, &relative, source)?;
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
        remove_stale_building(&temp_index_path)?;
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

/// Remove a temporary index directory left behind by an interrupted rebuild.
///
/// Removal is attempted by renaming the directory aside first: a transient lock
/// or a permission quirk on the tree cannot block new writes, and the renamed
/// copy is then removed best-effort. Only when the rename itself fails do we
/// fall back to a direct recursive delete, whose error is surfaced because the
/// rebuild cannot proceed without a clean staging directory.
fn remove_stale_building(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let file_name = path.file_name().map_or_else(
        || "index.building".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    let mut backup = path.with_file_name(format!("{file_name}.stale.{}", epoch_seconds()));
    let mut attempt = 0;
    while backup.exists() {
        attempt += 1;
        backup = path.with_file_name(format!("{file_name}.stale.{}.{}", epoch_seconds(), attempt));
    }
    if fs::rename(path, &backup).is_ok() {
        let _ = fs::remove_dir_all(&backup);
        return Ok(());
    }
    fs::remove_dir_all(path)
        .with_context(|| format!("remove stale temporary index {}", path.display()))?;
    Ok(())
}

/// Rebuild the index unless the global `--no-index` switch is set.
///
/// Write commands use this so batch workflows can skip the per-write rebuild and
/// run `memroute index` once afterwards. The returned status is `None` when the
/// rebuild was skipped; callers report `index_status: "skipped"` in that case.
pub(crate) fn maybe_rebuild_index(root: &Path, config: &Config) -> Result<Option<IndexOutcome>> {
    if crate::util::NO_INDEX.load(std::sync::atomic::Ordering::Relaxed) {
        return Ok(None);
    }
    Ok(Some(rebuild_index(root, config, false)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn stale_building_is_removed_and_leaves_no_backup() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("index.building");
        fs::create_dir_all(path.join("sub")).unwrap();
        fs::write(path.join("sub").join("meta.json"), "{}").unwrap();
        remove_stale_building(&path).unwrap();
        assert!(!path.exists());
        let leftovers = fs::read_dir(temp.path())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains("stale"))
            .count();
        assert_eq!(leftovers, 0, "renamed backup should be removed");
    }

    #[test]
    fn stale_building_helper_tolerates_missing_path() {
        let temp = TempDir::new().unwrap();
        // Absence is a no-op; rebuild_index only calls this when it exists.
        remove_stale_building(&temp.path().join("missing")).unwrap();
    }
}
