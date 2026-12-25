use std::{fs, path::Path, time::Instant};

use anyhow::{Result, bail};
use policy_kernel::{
    constants::{KIND_RUNBOOK, KIND_STABLE_FACT, KIND_TASK_EXPERIENCE, TASKS_DIR},
    path::relative_path,
};
use serde::Serialize;

use crate::{
    cli::ReviewArgs,
    config::{Config, require_workspace},
    events::{EventLog, emit_command_invocation},
    manifest::read_manifest,
    search::{Fields, SearchResult, ensure_index, open_index, search_index},
    source::{Chunk, extract_lifecycle, extract_urls, parse_markdown_chunks},
    util::print_output,
};

#[derive(Debug, Serialize)]
pub(crate) struct ReviewOutput {
    workspace: String,
    task: String,
    task_path: String,
    sources: Vec<String>,
    promotion_candidates: Vec<PromotionCandidate>,
    warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct PromotionCandidate {
    heading_path: String,
    line_start: u64,
    line_end: u64,
    reason: String,
    suggested_kind: String,
    existing_related_knowledge: Vec<SearchResult>,
}

pub(crate) fn review_command(
    root: &Path,
    config: &Config,
    args: ReviewArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let started = Instant::now();
    ensure_index(root, config)?;
    let workspace = require_workspace(config, &args.workspace)?;
    let workspace_root = root.join(&workspace.path);
    let task_path = workspace_root
        .join(TASKS_DIR)
        .join(&args.task)
        .join("task.md");
    let relative_task_path = relative_path(&workspace_root, &task_path)?;
    let candidates = promotion_candidates(root, config, &workspace.name, &args.task)?;

    let content = fs::read_to_string(&task_path)?;
    let sources = extract_urls(&content);
    let mut warnings = vec![
        "Review is advisory. Do not promote a task observation to memory until it is reusable, confirmed, and traceable to an authority."
            .to_owned(),
    ];
    if sources.is_empty() {
        warnings.push(
            "No external URLs were found in task.md; if a candidate is promoted, add a traceable source or explicitly mark it pending verification."
                .to_owned(),
        );
    }
    if candidates.is_empty() {
        warnings.push(
            "No section matched the conservative promotion heuristic. This does not imply the task has no reusable conclusions."
                .to_owned(),
        );
    }
    let output = ReviewOutput {
        workspace: workspace.name.clone(),
        task: args.task,
        task_path: relative_task_path,
        sources,
        promotion_candidates: candidates,
        warnings,
    };
    let manifest = read_manifest(&root.join(&config.manifest_path))?;
    emit_command_invocation(
        event_log,
        "review",
        started,
        &manifest,
        Some(output.workspace.clone()),
        Some(output.promotion_candidates.len()),
    )?;
    print_output(&output)
}

/// Extract promotion candidates for a task; shared by `review` and
/// `finish-task` so both report the same heuristic.
pub(crate) fn promotion_candidates(
    root: &Path,
    config: &Config,
    workspace_name: &str,
    task: &str,
) -> Result<Vec<PromotionCandidate>> {
    let workspace = require_workspace(config, workspace_name)?;
    let workspace_root = root.join(&workspace.path);
    let task_path = workspace_root.join(TASKS_DIR).join(task).join("task.md");
    if !task_path.is_file() {
        bail!("task record does not exist: {}", task_path.display());
    }
    let relative_task_path = relative_path(&workspace_root, &task_path)?;
    let chunks = parse_markdown_chunks(
        &workspace.name,
        KIND_TASK_EXPERIENCE,
        &relative_task_path,
        &task_path,
    )?;
    let index = open_index(root, config)?;
    let fields = Fields::from_schema(&index.schema())?;
    let mut candidates = Vec::new();
    for chunk in chunks {
        if !is_promotion_candidate(&chunk) {
            continue;
        }
        let query = format!("{} {}", chunk.title, chunk.entities.join(" "));
        let related = search_index(
            &index,
            &fields,
            &query,
            Some(&workspace.name),
            &[KIND_STABLE_FACT.to_owned(), KIND_RUNBOOK.to_owned()],
            &chunk.entities,
            chunk.environment.first().map(String::as_str),
            3,
            None,
        )?;
        let reason = promotion_reason(&chunk);
        let suggested_kind = suggest_kind(&chunk);
        candidates.push(PromotionCandidate {
            heading_path: chunk.heading_path,
            line_start: chunk.line_start,
            line_end: chunk.line_end,
            reason,
            suggested_kind,
            existing_related_knowledge: related,
        });
    }
    Ok(candidates)
}

pub(crate) fn is_promotion_candidate(chunk: &Chunk) -> bool {
    let body = chunk.body.to_lowercase();
    let confirmed = [
        "已确认",
        "结论",
        "根因",
        "规范",
        "必须",
        "禁止",
        "标准",
        "注意事项",
    ]
    .iter()
    .any(|term| body.contains(term));
    let has_evidence =
        !chunk.source_urls.is_empty() || body.contains("来源") || body.contains("证据");
    confirmed && (has_evidence || chunk.body.chars().count() > 180)
}

pub(crate) fn promotion_reason(chunk: &Chunk) -> String {
    if chunk.source_urls.is_empty() {
        "section contains confirmed/standard language and enough task detail to review; add or verify an authority before promotion".to_owned()
    } else {
        "section contains confirmed/standard language and an external source reference; review whether it is reusable beyond this task".to_owned()
    }
}

pub(crate) fn suggest_kind(chunk: &Chunk) -> String {
    if extract_lifecycle(&chunk.body).iter().any(|value| {
        matches!(
            value.as_str(),
            "创建" | "初始化" | "迁移" | "验收" | "排查" | "恢复"
        )
    }) {
        KIND_RUNBOOK.to_owned()
    } else {
        KIND_STABLE_FACT.to_owned()
    }
}
