use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    time::Instant,
};

use anyhow::{Result, bail};
use policy_kernel::{
    constants::{
        KIND_EXTERNAL_AUTHORITY, KIND_PLAN, KIND_STABLE_FACT, KIND_TASK_EXPERIENCE, MEMORY_PREFIX,
        PLANS_PREFIX, REFERENCE_PREFIX, TASKS_PREFIX,
    },
    heading::{markdown_headings, markdown_sections},
};
use serde::Serialize;

use crate::{
    cli::ListArgs,
    config::{Config, require_domain, resolve_domain, split_domain_path},
    dependency::resolve_target,
    events::{EventLog, emit_command_invocation},
    manifest::read_manifest,
    search::{Fields, SearchResult, all_documents, ensure_index, open_index, search_scoped},
    section::section_body,
    util::{content_hash, print_output},
    vocab::Vocab,
};

#[derive(Debug, Serialize)]
pub(crate) struct ListOutput {
    mode: String,
    domain: String,
    count: usize,
    entries: Vec<ListEntry>,
}

#[derive(Debug, Serialize)]
pub(crate) struct ListEntry {
    path: String,
    title: String,
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line_start: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line_end: Option<u64>,
    /// Body hash of the section this entry points at - the value `--expected-hash` takes.
    #[serde(skip_serializing_if = "Option::is_none")]
    section_hash: Option<String>,
    /// Whole-file hash; only present for document-level entries.
    #[serde(skip_serializing_if = "Option::is_none")]
    file_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    verified_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    canonical_ref: Option<String>,
}

#[allow(clippy::too_many_lines)]
pub(crate) fn list_command(
    root: &Path,
    config: &Config,
    args: &ListArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let started = Instant::now();
    ensure_index(root, config)?;
    let vocab = Vocab::load(root)?;
    let domain = resolve_domain(root, config, args.domain.name())?;
    let domain_root = root.join(&domain.path);
    let index = open_index(root, config)?;
    let fields = Fields::from_schema(&index.schema())?;

    let (mode, entries) = if let Some(target) = args.target.as_deref() {
        let (domain_name, relative, heading) = parse_list_target(config, &domain.name, target)?;
        let target_domain = require_domain(config, &domain_name)?;
        let target_root = root.join(&target_domain.path);
        let mut target_spec = relative.clone();
        if !heading.is_empty() {
            target_spec.push('#');
            target_spec.push_str(&heading);
        }
        let resolved = resolve_target(&target_root, &target_spec);
        if args.detail && heading.is_empty() && resolved.exists {
            // File-level target + `--detail`: expand every level-2 section so
            // each entry carries its line range and body content_hash (the
            // same hash `--expected-hash` and audit fingerprints use). A
            // heading-qualified target keeps the single-section behavior.
            let content = resolved.body.unwrap_or_default();
            let lines = content.lines().collect::<Vec<_>>();
            let entries = markdown_sections(&lines)
                .into_iter()
                .filter(|section| section.level == 2)
                .map(|section| ListEntry {
                    path: relative.clone(),
                    title: section.heading_path.clone(),
                    kind: kind_of_path(&target_spec),
                    status: None,
                    line_start: Some(section.line as u64),
                    line_end: Some(section.line_end as u64),
                    section_hash: Some(content_hash(&section_body(&content, &section))),
                    file_hash: None,
                    verified_at: None,
                    canonical_ref: None,
                })
                .collect::<Vec<_>>();
            ("sections", entries)
        } else {
            let mut entry = ListEntry {
                path: relative,
                title: resolved
                    .heading_path
                    .clone()
                    .unwrap_or_else(|| heading.clone()),
                kind: kind_of_path(&target_spec),
                status: None,
                line_start: resolved.line_start,
                line_end: resolved.line_end,
                // A file-level target hashes the whole file; a heading-qualified target
                // hashes the resolved section body.
                section_hash: if heading.is_empty() {
                    None
                } else {
                    resolved.body.as_ref().map(|body| content_hash(body))
                },
                file_hash: if heading.is_empty() {
                    resolved.body.as_ref().map(|body| content_hash(body))
                } else {
                    None
                },
                verified_at: None,
                canonical_ref: None,
            };
            if !resolved.exists || (resolved.heading_requested && !resolved.heading_found) {
                entry.status = Some("BROKEN".to_owned());
            }
            ("target", vec![entry])
        }
    } else {
        let kinds = args
            .kinds
            .iter()
            .map(|kind| kind.as_str().to_owned())
            .collect::<Vec<_>>();
        let chunks = if let Some(keyword) = args.keyword.as_deref().filter(|k| !k.trim().is_empty())
        {
            search_scoped(
                &index,
                &fields,
                keyword,
                std::slice::from_ref(&domain.name),
                &kinds,
                &[],
                None,
                args.limit.saturating_mul(4),
                Some(&vocab),
            )?
        } else {
            all_documents(&index, &fields)?
                .into_iter()
                .filter(|chunk| {
                    chunk.domain == domain.name && (kinds.is_empty() || kinds.contains(&chunk.kind))
                })
                .take(args.limit.saturating_mul(8))
                .collect()
        };
        if args.detail {
            (
                "sections",
                chunks
                    .into_iter()
                    .take(args.limit)
                    .map(|chunk| ListEntry {
                        path: chunk.path.clone(),
                        title: chunk.heading_path.clone(),
                        kind: chunk.kind.clone(),
                        status: None,
                        line_start: Some(chunk.line_start),
                        line_end: Some(chunk.line_end),
                        section_hash: Some(chunk.content_hash.clone()),
                        file_hash: None,
                        verified_at: chunk.verified_at.clone(),
                        canonical_ref: chunk.canonical_ref,
                    })
                    .collect(),
            )
        } else {
            let mut grouped: BTreeMap<String, Vec<SearchResult>> = BTreeMap::new();
            for chunk in chunks {
                grouped.entry(chunk.path.clone()).or_default().push(chunk);
            }
            let mut entries = Vec::new();
            for (path, group) in grouped.into_iter().take(args.limit) {
                let kind = group
                    .iter()
                    .map(|chunk| chunk.kind.clone())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
                    .join(",");
                let verified_at = group.iter().find_map(|chunk| chunk.verified_at.clone());
                let canonical_ref = group.iter().find_map(|chunk| chunk.canonical_ref.clone());
                let file_hash = fs::read_to_string(domain_root.join(&path))
                    .ok()
                    .map(|content| content_hash(&content));
                entries.push(ListEntry {
                    path: path.clone(),
                    title: document_title(&domain_root, &path),
                    kind,
                    status: None,
                    line_start: None,
                    line_end: None,
                    section_hash: None,
                    file_hash,
                    verified_at,
                    canonical_ref,
                });
            }
            ("docs", entries)
        }
    };

    if args.paths_only {
        let mut paths = entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect::<Vec<_>>();
        paths.sort();
        paths.dedup();
        for path in paths {
            println!("{path}");
        }
        return Ok(());
    }
    let count = entries.len();
    let output = ListOutput {
        mode: mode.to_owned(),
        domain: domain.name.clone(),
        count,
        entries,
    };
    let manifest = read_manifest(&root.join(&config.manifest_path))?;
    emit_command_invocation(
        event_log,
        "list",
        started,
        &manifest,
        Some(domain.name.clone()),
        Some(output.count),
    )?;
    print_output(&output)
}

pub(crate) fn parse_list_target(
    config: &Config,
    default_domain: &str,
    target: &str,
) -> Result<(String, String, String)> {
    let (domain, rest) = split_domain_path(config, target);
    let domain_name = domain.unwrap_or_else(|| default_domain.to_owned());
    let (path, heading) = rest.split_once('#').unwrap_or((rest.as_str(), ""));
    if path.trim().is_empty() {
        bail!("list target must include a path: {target}");
    }
    Ok((domain_name, path.to_owned(), heading.to_owned()))
}

pub(crate) fn kind_of_path(path: &str) -> String {
    if path.starts_with(TASKS_PREFIX) {
        KIND_TASK_EXPERIENCE
    } else if path.starts_with(PLANS_PREFIX) {
        KIND_PLAN
    } else if path.starts_with(REFERENCE_PREFIX) {
        KIND_EXTERNAL_AUTHORITY
    } else if path.starts_with(MEMORY_PREFIX) {
        KIND_STABLE_FACT
    } else {
        ""
    }
    .to_owned()
}

pub(crate) fn document_title(domain_root: &Path, path: &str) -> String {
    let Ok(content) = fs::read_to_string(domain_root.join(path)) else {
        return Path::new(path)
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or(path)
            .to_owned();
    };
    markdown_headings(&content.lines().collect::<Vec<_>>())
        .into_iter()
        .find(|heading| heading.level == 1)
        .map_or_else(
            || {
                Path::new(path)
                    .file_stem()
                    .and_then(|value| value.to_str())
                    .unwrap_or(path)
                    .to_owned()
            },
            |heading| heading.title,
        )
}
