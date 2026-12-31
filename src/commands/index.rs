use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{Context, Result};
use policy_kernel::path::relative_path;

use crate::{
    cli::IndexArgs,
    config::{Config, domain_for_path},
    events::{EventLog, emit_command_invocation},
    manifest::{INDEX_VERSION, Manifest, SourceEntry, read_manifest, write_manifest},
    search::{
        Fields, SectionUpdate, all_documents, build_index, open_index, schema_fingerprint,
        update_index,
    },
    source::{
        Chunk, collect_sources, external_authorities_from_chunks, parse_source, section_hashes,
        source_hashes,
    },
    util::{content_hash, epoch_seconds},
    vocab::{DictionariesFingerprint, Vocab},
};

pub(crate) struct IndexOutcome {
    pub(crate) status: &'static str,
    pub(crate) sources: usize,
    pub(crate) chunks: usize,
    /// Number of source files re-indexed by an incremental (`updated`) pass.
    pub(crate) changed: usize,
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
        "updated" => println!(
            "updated {} chunks in {} source(s); {} sources total",
            outcome.chunks, outcome.changed, outcome.sources
        ),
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

/// Whether every source still has the same whole-file hash as the manifest.
pub(crate) fn same_sources(
    recorded: &BTreeMap<String, SourceEntry>,
    current: &BTreeMap<String, SourceEntry>,
) -> bool {
    recorded.len() == current.len()
        && current.iter().all(|(path, entry)| {
            recorded
                .get(path)
                .is_some_and(|old| old.sha256 == entry.sha256)
        })
}

/// Parse one source file and return its chunks (including the derived
/// `external_authority` copies and dictionary entity terms).
fn parse_chunks(root: &Path, config: &Config, source: &Path, vocab: &Vocab) -> Result<Vec<Chunk>> {
    let domain = domain_for_path(root, config, source)?;
    let relative = relative_path(root.join(&domain.path), source)?;
    let mut file_chunks = parse_source(&domain.name, &relative, source)?;
    file_chunks.extend(external_authorities_from_chunks(&file_chunks));
    if !vocab.entities.is_empty() {
        for chunk in &mut file_chunks {
            chunk.entity_terms =
                vocab.entity_terms_in(&format!("{} {}", chunk.heading_path, chunk.body));
        }
    }
    Ok(file_chunks)
}

/// Apply an incremental index update: diff the manifest against the current
/// source hashes to find changed/removed files, then re-parse only the changed
/// files. Within a changed file the diff is at section granularity: sections
/// whose body hash matches the manifest keep their documents, and only
/// sections that are new or changed (plus any section whose indexed document
/// is missing) are added.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn apply_incremental(
    root: &Path,
    config: &Config,
    sources: &[PathBuf],
    vocab: &Vocab,
    existing_manifest: &Manifest,
    source_hashes: &BTreeMap<String, SourceEntry>,
    schema: String,
    dictionaries: DictionariesFingerprint,
) -> Result<IndexOutcome> {
    // Manifest keys are workspace-relative (`domain/memory/a.md`); the documents
    // produced by `parse_source` carry domain-relative paths (`memory/a.md`).
    // `document_path` translates a manifest key, `document_prefix` the
    // domain-relative paths stored in manifest section maps.
    let document_path = |source: &Path| -> Result<(String, String)> {
        let domain = domain_for_path(root, config, source)?;
        let prefix = domain.path.trim_end_matches('/').to_owned();
        let relative = relative_path(root.join(&domain.path), source)?;
        Ok((format!("{prefix}/{relative}"), relative))
    };
    let mut changed_paths = BTreeSet::new();
    let mut removed_paths = Vec::new();
    for (path, entry) in source_hashes {
        if existing_manifest
            .sources
            .get(path)
            .is_none_or(|old| old.sha256 != entry.sha256)
        {
            changed_paths.insert(path.clone());
        }
    }
    for path in existing_manifest.sources.keys() {
        if !source_hashes.contains_key(path) {
            removed_paths.push(path.clone());
        }
    }
    let index = open_index(root, config)?;
    // The manifest already records which sections were indexed, so the diff
    // does not have to fetch every document from the index. The index is only
    // scanned when its document count disagrees with the manifest, which means
    // the two are out of sync and the index cannot be trusted for the diff.
    let manifest_docs: usize = existing_manifest
        .sources
        .values()
        .map(|entry| entry.sections.len())
        .sum();
    let indexed_docs = usize::try_from(index.reader()?.searcher().num_docs()).unwrap_or_default();
    let existing_sections = if indexed_docs == manifest_docs {
        manifest_sections(existing_manifest)
    } else {
        indexed_sections(&index)?
    };
    let mut update = SectionUpdate::default();
    let mut manifest_sources = source_hashes.clone();
    let mut added_chunks = 0usize;
    // Removed files: their manifest section map lists every document path.
    for path in &removed_paths {
        let Some((domain_path, _)) = path.split_once('/') else {
            continue;
        };
        if !config
            .domain
            .iter()
            .any(|domain| domain.path.trim_end_matches('/') == domain_path)
        {
            continue;
        }
        if let Some(entry) = existing_manifest.sources.get(path) {
            for heading in entry.sections.keys() {
                update
                    .deleted
                    .push((document_prefix(path), heading.clone()));
            }
        }
    }
    for source in sources {
        let (manifest_key, document_prefix) = document_path(source)?;
        if !changed_paths.contains(&manifest_key) {
            continue;
        }
        let chunks = parse_chunks(root, config, source, vocab)?;
        let old_sections = existing_manifest
            .sources
            .get(&manifest_key)
            .map_or_else(BTreeMap::new, |entry| entry.sections.clone());
        let mut new_sections = BTreeMap::new();
        let mut kept = BTreeSet::new();
        for chunk in chunks {
            let hash = content_hash(&chunk.body);
            let heading = chunk.heading_path.clone();
            let unchanged = old_sections.get(&heading) == Some(&hash)
                && existing_sections.get(&(document_prefix.clone(), heading.clone()))
                    == Some(&hash);
            if unchanged {
                kept.insert(heading.clone());
            } else {
                update.chunks.push(chunk);
                added_chunks += 1;
            }
            // Duplicate heading paths (e.g. navigation rows share one heading)
            // collapse to the last hash, mirroring the document set.
            new_sections.insert(heading, hash);
        }
        for heading in old_sections.keys() {
            if !kept.contains(heading) {
                update
                    .deleted
                    .push((document_prefix.clone(), heading.clone()));
            }
        }
        if let Some(entry) = manifest_sources.get_mut(&manifest_key) {
            entry.sections = new_sections;
        }
    }
    update_index(&index, &update)?;
    let manifest = Manifest {
        index_version: INDEX_VERSION,
        indexed_at_epoch_secs: epoch_seconds(),
        sources: manifest_sources,
        dictionaries: Some(dictionaries),
        schema: Some(schema),
    };
    let manifest_path = root.join(&config.manifest_path);
    write_manifest(&manifest_path, &manifest)?;
    Ok(IndexOutcome {
        status: "updated",
        sources: sources.len(),
        chunks: added_chunks,
        changed: changed_paths.len() + removed_paths.len(),
    })
}

/// Domain-relative document paths that changed in a file that was removed.
fn document_prefix(manifest_key: &str) -> String {
    manifest_key
        .split_once('/')
        .map_or_else(|| manifest_key.to_owned(), |(_, rest)| rest.to_owned())
}

/// The sections the manifest recorded as indexed, keyed by
/// `(domain-relative path, heading path)`.
fn manifest_sections(manifest: &Manifest) -> BTreeMap<(String, String), String> {
    let mut sections = BTreeMap::new();
    for (manifest_key, entry) in &manifest.sources {
        let Some((_domain, relative)) = manifest_key.split_once('/') else {
            continue;
        };
        for (heading, hash) in &entry.sections {
            sections.insert((relative.to_owned(), heading.clone()), hash.clone());
        }
    }
    sections
}

/// `(document path, heading path) -> body hash` for every document currently in
/// the index. Used to tell whether an unchanged section still has documents.
fn indexed_sections(index: &tantivy::Index) -> Result<BTreeMap<(String, String), String>> {
    let documents = all_documents(index, &Fields::from_schema(&index.schema())?)?;
    Ok(documents
        .into_iter()
        .map(|document| {
            (
                (document.path, document.heading_path),
                document.content_hash,
            )
        })
        .collect())
}

/// Rebuild or incrementally update the index when sources or dictionary
/// fingerprints changed; returns the outcome so vocabulary mutations can
/// refresh the index without duplicate events.
pub(crate) fn rebuild_index(root: &Path, config: &Config, force: bool) -> Result<IndexOutcome> {
    let sources = collect_sources(root, config)?;
    let source_hashes = source_hashes(root, &sources)?;
    let vocab = Vocab::load(root)?;
    let dictionaries = vocab.fingerprint();
    let manifest_path = root.join(&config.manifest_path);
    let existing_manifest = read_manifest(&manifest_path)?;
    let index_path = root.join(&config.index_dir);
    let schema = schema_fingerprint();

    let index_present =
        index_path.join("meta.json").is_file() && !root.join(".memroute/index.building").exists();
    let schema_matches = existing_manifest.schema.as_deref() == Some(schema.as_str());
    let version_matches = existing_manifest.index_version == INDEX_VERSION;

    if !force
        && version_matches
        && schema_matches
        && same_sources(&existing_manifest.sources, &source_hashes)
        && existing_manifest.dictionaries.as_ref() == Some(&dictionaries)
        && index_present
    {
        // The graph is derived from the sources, so it only needs a rebuild
        // when a source changed (handled below) or when the file is missing.
        if !root.join(&config.links_path).is_file() {
            refresh_links(root, config, &sources)?;
        }
        return Ok(IndexOutcome {
            status: "current",
            sources: sources.len(),
            chunks: 0,
            changed: 0,
        });
    }

    // Incremental update needs a usable index whose chunking and schema are
    // unchanged. A dictionary change alters `entity_terms` on every chunk, so
    // it also falls back to a full rebuild (the diff would miss those terms).
    let incremental = !force
        && version_matches
        && schema_matches
        && index_present
        && existing_manifest.dictionaries.as_ref() == Some(&dictionaries);

    if incremental {
        let outcome = apply_incremental(
            root,
            config,
            &sources,
            &vocab,
            &existing_manifest,
            &source_hashes,
            schema,
            dictionaries,
        )?;
        refresh_links(root, config, &sources)?;
        return Ok(outcome);
    }

    let mut chunks = Vec::new();
    let mut manifest_sources = source_hashes;
    for source in &sources {
        let file_chunks = parse_chunks(root, config, source, &vocab)?;
        let key = relative_path(root, source)?;
        if let Some(entry) = manifest_sources.get_mut(&key) {
            entry.sections = section_hashes(&file_chunks);
        }
        chunks.extend(file_chunks);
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
        sources: manifest_sources,
        dictionaries: Some(dictionaries),
        schema: Some(schema),
    };
    write_manifest(&manifest_path, &manifest)?;
    refresh_links(root, config, &sources)?;
    Ok(IndexOutcome {
        status: "rebuilt",
        sources: sources.len(),
        chunks: chunks.len(),
        changed: sources.len(),
    })
}

/// Rebuild the derived link graph from the dependency declarations and path
/// mentions of every source file.
///
/// The graph is written on every index run because a dependency declaration or
/// a path mention can appear in any file, so an incremental update can change
/// the citation count of a file it did not touch.
fn refresh_links(root: &Path, config: &Config, sources: &[PathBuf]) -> Result<()> {
    let graph = crate::links::build(root, config, sources);
    crate::links::write(&root.join(&config.links_path), &graph)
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
    use std::path::PathBuf;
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

    /// Write a minimal workspace with one enabled domain and one memory file.
    fn workspace() -> (TempDir, PathBuf, Config) {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("ws");
        fs::create_dir_all(root.join("domain/memory")).unwrap();
        fs::write(
            root.join("memroute.toml"),
            "[[domain]]\nname = \"domain\"\npath = \"domain\"\nenabled = true\n",
        )
        .unwrap();
        fs::write(
            root.join("domain/memory/a.md"),
            "# A\n\n## 事实\n\nalpha body\n",
        )
        .unwrap();
        let config = crate::config::load_config(&root).unwrap();
        (temp, root, config)
    }

    #[test]
    fn unchanged_sources_skip_rebuild() {
        let (_temp, root, config) = workspace();
        let first = rebuild_index(&root, &config, false).unwrap();
        assert_eq!(first.status, "rebuilt");
        let second = rebuild_index(&root, &config, false).unwrap();
        assert_eq!(second.status, "current");
        assert_eq!(second.changed, 0);
    }

    #[test]
    fn changed_source_takes_incremental_path() {
        let (_temp, root, config) = workspace();
        rebuild_index(&root, &config, false).unwrap();

        fs::write(
            root.join("domain/memory/a.md"),
            "# A\n\n## 事实\n\nbeta body\n",
        )
        .unwrap();
        let outcome = rebuild_index(&root, &config, false).unwrap();
        assert_eq!(outcome.status, "updated");
        assert_eq!(outcome.changed, 1);

        // A second call with no further changes is current again.
        let again = rebuild_index(&root, &config, false).unwrap();
        assert_eq!(again.status, "current");
    }

    #[test]
    fn section_level_diff_only_reindexes_changed_sections() {
        let (_temp, root, config) = workspace();
        let write = |body: &str| {
            fs::write(root.join("domain/memory/a.md"), body).unwrap();
        };
        let indexed = |root: &Path, config: &Config| {
            let index = open_index(root, config).unwrap();
            all_documents(&index, &Fields::from_schema(&index.schema()).unwrap()).unwrap()
        };
        write("# A\n\n## 事实\n\nalpha body\n\n## 决策记录\n\nold decision\n");
        rebuild_index(&root, &config, false).unwrap();

        // Edit only the first section: the untouched decision section keeps
        // its document, the changed section is replaced in place.
        write("# A\n\n## 事实\n\nalpha body extended\n\n## 决策记录\n\nold decision\n");
        let outcome = rebuild_index(&root, &config, false).unwrap();
        assert_eq!(outcome.status, "updated");
        assert_eq!(outcome.changed, 1);
        let manifest = read_manifest(&root.join(&config.manifest_path)).unwrap();
        let entry = &manifest.sources["domain/memory/a.md"];
        assert!(entry.bytes > 0);
        assert!(entry.sections.contains_key("A > 事实"));
        assert!(entry.sections.contains_key("A > 决策记录"));
        let documents = indexed(&root, &config);
        assert!(documents.iter().any(|document| {
            document.heading_path == "A > 事实"
                && document
                    .excerpt
                    .as_deref()
                    .unwrap_or_default()
                    .contains("extended")
        }));
        assert_eq!(
            documents
                .iter()
                .filter(|document| document.heading_path == "A > 决策记录")
                .count(),
            1
        );

        // Inserting text above a section shifts its line range; the old
        // document must be dropped so no orphan remains.
        write("# A\n\n## 事实\n\nline one\nline two\n\n## 决策记录\n\nold decision\n");
        let shifted = rebuild_index(&root, &config, false).unwrap();
        assert_eq!(shifted.status, "updated");
        let documents = indexed(&root, &config);
        assert_eq!(
            documents
                .iter()
                .filter(|document| document.heading_path == "A > 决策记录")
                .count(),
            1
        );
        assert!(documents.iter().all(|document| {
            !document
                .excerpt
                .as_deref()
                .unwrap_or_default()
                .contains("extended")
        }));
    }

    #[test]
    fn legacy_manifest_version_falls_back_to_full_rebuild() {
        let (_temp, root, config) = workspace();
        rebuild_index(&root, &config, false).unwrap();
        let manifest_path = root.join(&config.manifest_path);
        let mut manifest = read_manifest(&manifest_path).unwrap();
        // Simulate a manifest written by an older binary (plain string hashes,
        // previous index version): it must not be trusted as current.
        manifest.index_version = INDEX_VERSION - 1;
        write_manifest(&manifest_path, &manifest).unwrap();
        let outcome = rebuild_index(&root, &config, false).unwrap();
        assert_eq!(outcome.status, "rebuilt");
        let reloaded = read_manifest(&manifest_path).unwrap();
        assert_eq!(reloaded.index_version, INDEX_VERSION);
        assert!(!reloaded.sources["domain/memory/a.md"].sections.is_empty());
    }

    #[test]
    fn removed_source_is_dropped_incrementally() {
        let (_temp, root, config) = workspace();
        rebuild_index(&root, &config, false).unwrap();

        fs::write(
            root.join("domain/memory/b.md"),
            "# B\n\n## 事实\n\ngamma body\n",
        )
        .unwrap();
        let added = rebuild_index(&root, &config, false).unwrap();
        assert_eq!(added.status, "updated");
        assert_eq!(added.changed, 1);

        fs::remove_file(root.join("domain/memory/b.md")).unwrap();
        let removed = rebuild_index(&root, &config, false).unwrap();
        assert_eq!(removed.status, "updated");
        assert_eq!(removed.changed, 1);

        // The index no longer holds b.md's chunks.
        let index = crate::search::open_index(&root, &config).unwrap();
        let fields = crate::search::Fields::from_schema(&index.schema()).unwrap();
        let docs = crate::search::all_documents(&index, &fields).unwrap();
        assert!(docs.iter().all(|doc| doc.path != "memory/b.md"));
        assert!(docs.iter().any(|doc| doc.path == "memory/a.md"));
    }

    #[test]
    fn schema_mismatch_falls_back_to_full_rebuild() {
        let (_temp, root, config) = workspace();
        rebuild_index(&root, &config, false).unwrap();

        // Simulate a manifest written by an older binary without a schema
        // fingerprint: the next pass must rebuild, not report current.
        let manifest_path = root.join(&config.manifest_path);
        let mut manifest = read_manifest(&manifest_path).unwrap();
        manifest.schema = None;
        write_manifest(&manifest_path, &manifest).unwrap();

        let outcome = rebuild_index(&root, &config, false).unwrap();
        assert_eq!(outcome.status, "rebuilt");
        assert_eq!(
            read_manifest(&manifest_path).unwrap().schema.as_deref(),
            Some(schema_fingerprint().as_str())
        );
    }

    #[test]
    fn force_always_rebuilds() {
        let (_temp, root, config) = workspace();
        rebuild_index(&root, &config, false).unwrap();
        let forced = rebuild_index(&root, &config, true).unwrap();
        assert_eq!(forced.status, "rebuilt");
    }

    #[test]
    fn stale_building_helper_tolerates_missing_path() {
        let temp = TempDir::new().unwrap();
        // Absence is a no-op; rebuild_index only calls this when it exists.
        remove_stale_building(&temp.path().join("missing")).unwrap();
    }
}
