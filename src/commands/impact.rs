use std::{path::Path, time::Instant};

use anyhow::Result;
use policy_kernel::{constants::KIND_ROUTE, path::normalize_reference_path};
use serde::Serialize;

use crate::{
    cli::ImpactArgs,
    config::{Config, split_workspace_path},
    events::{EventLog, emit_command_invocation},
    manifest::read_manifest,
    search::{Fields, SearchResult, ensure_index, open_index, search_exact_path, search_scoped},
    util::print_output,
};

pub(crate) const MAX_TOPICS: usize = 16;

#[derive(Debug, Serialize)]
pub(crate) struct ImpactOutput {
    requested_path: String,
    affected_chunks: Vec<SearchResult>,
    related_navigation: Vec<SearchResult>,
    notes: Vec<String>,
}

pub(crate) fn impact_command(
    root: &Path,
    config: &Config,
    args: ImpactArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let started = Instant::now();
    ensure_index(root, config)?;
    let index = open_index(root, config)?;
    let fields = Fields::from_schema(&index.schema())?;
    let requested = normalize_reference_path(&args.path);
    let (workspace_filter, path_filter) = split_workspace_path(config, &requested);
    let affected_chunks = search_exact_path(
        &index,
        &fields,
        workspace_filter.as_deref(),
        &path_filter,
        MAX_TOPICS,
    )?;

    let name_terms = Path::new(&path_filter)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or(&path_filter)
        .replace(['-', '_', '.'], " ");
    let related_navigation = search_scoped(
        &index,
        &fields,
        &name_terms,
        &workspace_filter.clone().into_iter().collect::<Vec<_>>(),
        &[KIND_ROUTE.to_owned()],
        &[],
        None,
        MAX_TOPICS,
        None,
    )?;

    let mut notes = vec![
        "Impact output identifies indexed chunks and likely route entries only; verify source links and semantic relevance before changing navigation."
            .to_owned(),
    ];
    if affected_chunks.is_empty() {
        notes.push(
            "No indexed chunk has this exact path. Run `memroute index` after adding a source, or check the workspace prefix."
                .to_owned(),
        );
    }
    let output = ImpactOutput {
        requested_path: args.path,
        affected_chunks,
        related_navigation,
        notes,
    };
    let manifest = read_manifest(&root.join(&config.manifest_path))?;
    emit_command_invocation(
        event_log,
        "impact",
        started,
        &manifest,
        workspace_filter,
        Some(output.affected_chunks.len()),
    )?;
    print_output(&output)
}
