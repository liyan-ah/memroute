//! `task-context`, `finish-task`, `prompt`: one-call agent context assembly.
//!
//! All three commands load the same task record (`tasks/<task>/task.md` plus
//! the optional `batch.md`) so an agent sees one consistent view of the goal,
//! declared dependencies, loaded knowledge, and batch progress.

use std::{
    collections::HashSet,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{Context, Result};
use policy_kernel::{constants::AGENTS_FILE, path::relative_path};
use serde::Serialize;

use crate::{
    cli::{FinishTaskArgs, PromptArgs, TaskContextArgs},
    commands::{
        batch::{BatchEntry, BatchView, parse_batches},
        review::{PromotionCandidate, promotion_candidates},
    },
    config::{Config, require_workspace},
    events::{EventLog, LoggedEvent, emit_command_invocation, parse_event_log},
    manifest::read_manifest,
    section::{find_fixed_section, section_body_without_heading},
    template::{batch_path, task_path},
    util::{print_output, value_fingerprint},
};

const GOAL_SECTION: &str = "目标";
const DEPENDENCIES_SECTION: &str = "依赖";
const LOADED_KNOWLEDGE_SECTION: &str = "已加载知识";

#[derive(Debug)]
struct TaskRecord {
    workspace_root: PathBuf,
    workspace: String,
    task: String,
    task_path: String,
    batch_path: Option<String>,
    goal: String,
    dependencies: Vec<String>,
    loaded_knowledge: Vec<String>,
    batch_entries: Vec<BatchEntry>,
}

fn load_task(root: &Path, config: &Config, workspace_name: &str, task: &str) -> Result<TaskRecord> {
    let workspace = require_workspace(config, workspace_name)?;
    let workspace_root = root.join(&workspace.path);
    let task_file = task_path(&workspace_root, task);
    let content = fs::read_to_string(&task_file)
        .with_context(|| format!("read task record {}", task_file.display()))?;
    let task_path = relative_to_workspace(&workspace_root, &task_file)?;
    let batch_file = batch_path(&workspace_root, task);
    let batch_path = batch_file
        .is_file()
        .then(|| relative_to_workspace(&workspace_root, &batch_file))
        .transpose()?;
    let batch_entries = if batch_file.is_file() {
        let batch_content = fs::read_to_string(&batch_file)
            .with_context(|| format!("read batch record {}", batch_file.display()))?;
        parse_batches(&batch_content)
    } else {
        Vec::new()
    };
    Ok(TaskRecord {
        workspace_root,
        workspace: workspace.name.clone(),
        task: task.to_owned(),
        task_path,
        batch_path,
        goal: section_text(&content, GOAL_SECTION),
        dependencies: section_list_lines(&content, DEPENDENCIES_SECTION),
        loaded_knowledge: section_list_lines(&content, LOADED_KNOWLEDGE_SECTION),
        batch_entries,
    })
}

fn relative_to_workspace(workspace_root: &Path, path: &Path) -> Result<String> {
    relative_path(workspace_root, path)
        .map_err(|_| anyhow::anyhow!("path is outside the workspace: {}", path.display()))
}

/// Body of a fixed section after its heading, joined with newlines; empty
/// when the section is absent.
fn section_text(content: &str, title: &str) -> String {
    find_fixed_section(content, title).map_or_else(String::new, |located| {
        section_body_without_heading(content, &located.section).join("\n")
    })
}

/// Bullet lines (`- ` / `* `) of a fixed section, trimmed; empty when absent.
fn section_list_lines(content: &str, title: &str) -> Vec<String> {
    find_fixed_section(content, title).map_or_else(Vec::new, |located| {
        section_body_without_heading(content, &located.section)
            .into_iter()
            .filter(|line| {
                let trimmed = line.trim_start();
                trimmed.starts_with("- ") || trimmed.starts_with("* ")
            })
            .map(|line| line.trim().to_owned())
            .collect()
    })
}

fn batch_views(entries: &[BatchEntry]) -> Vec<BatchView> {
    entries.iter().map(BatchView::from_entry).collect()
}

#[derive(Debug, Serialize)]
struct TaskContextOutput {
    workspace: String,
    task: String,
    task_path: String,
    batch_path: Option<String>,
    goal: String,
    dependencies: Vec<String>,
    loaded_knowledge: Vec<String>,
    batches: Vec<BatchView>,
    notes: Vec<String>,
}

pub(crate) fn task_context_command(
    root: &Path,
    config: &Config,
    args: &TaskContextArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let started = Instant::now();
    let record = load_task(root, config, &args.workspace, &args.task)?;
    let manifest = read_manifest(&root.join(&config.manifest_path))?;
    let mut notes = Vec::new();
    if record.batch_path.is_none() {
        notes.push(format!(
            "No batch.md yet; start one with `memroute batch add --workspace {} --task {}`.",
            record.workspace, record.task
        ));
    }
    let batches = batch_views(&record.batch_entries);
    let output = TaskContextOutput {
        workspace: record.workspace.clone(),
        task: record.task.clone(),
        task_path: record.task_path,
        batch_path: record.batch_path,
        goal: record.goal,
        dependencies: record.dependencies,
        loaded_knowledge: record.loaded_knowledge,
        batches,
        notes,
    };
    emit_command_invocation(
        event_log,
        "task-context",
        started,
        &manifest,
        Some(record.workspace),
        Some(output.batches.len()),
    )?;
    print_output(&output)
}

#[derive(Debug, Serialize)]
struct FeedbackCoverage {
    available: bool,
    route_requests: usize,
    fed_back_requests: usize,
    coverage_percent: usize,
}

/// Route requests are attributed to a task through the opaque `task_id`
/// recorded by `route --task-id <task>` (the task name fingerprint).
fn feedback_coverage(
    event_log: Option<&EventLog>,
    workspace: &str,
    task: &str,
) -> FeedbackCoverage {
    let unavailable = FeedbackCoverage {
        available: false,
        route_requests: 0,
        fed_back_requests: 0,
        coverage_percent: 0,
    };
    let Some(event_log) = event_log else {
        return unavailable;
    };
    let Ok(parsed) = parse_event_log(&event_log.path) else {
        return FeedbackCoverage {
            available: true,
            ..unavailable
        };
    };
    let task_fingerprint = value_fingerprint(task);
    let fed_back = parsed
        .events
        .iter()
        .filter_map(|event| match event {
            LoggedEvent::RouteFeedback(feedback) => Some(feedback.request_id.clone()),
            _ => None,
        })
        .collect::<HashSet<_>>();
    let route_requests = parsed
        .events
        .iter()
        .filter_map(|event| match event {
            LoggedEvent::RouteInvoked(route)
                if route.workspace == workspace
                    && route.task_id.as_deref() == Some(task_fingerprint.as_str()) =>
            {
                Some(route.request_id.clone())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    let fed_back_requests = route_requests
        .iter()
        .filter(|request_id| fed_back.contains(*request_id))
        .count();
    let route_requests_count = route_requests.len();
    FeedbackCoverage {
        available: true,
        route_requests: route_requests_count,
        fed_back_requests,
        coverage_percent: (fed_back_requests * 100)
            .checked_div(route_requests_count)
            .unwrap_or(100),
    }
}

#[derive(Debug, Serialize)]
struct FinishTaskOutput {
    workspace: String,
    task: String,
    task_path: String,
    batch_path: Option<String>,
    batches_total: usize,
    open_batch: Option<BatchView>,
    promotion_candidates: Vec<PromotionCandidate>,
    feedback: FeedbackCoverage,
    notes: Vec<String>,
}

pub(crate) fn finish_task_command(
    root: &Path,
    config: &Config,
    args: &FinishTaskArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let started = Instant::now();
    let record = load_task(root, config, &args.workspace, &args.task)?;
    let candidates = promotion_candidates(root, config, &record.workspace, &record.task)?;
    let feedback = feedback_coverage(event_log, &record.workspace, &record.task);
    let batches = batch_views(&record.batch_entries);
    let open_batch = record
        .batch_entries
        .iter()
        .find(|entry| entry.is_open())
        .map(BatchView::from_entry);
    let mut notes = Vec::new();
    if feedback.available && feedback.route_requests > 0 && feedback.coverage_percent < 100 {
        notes.push(format!(
            "Feedback coverage is {}% ({}/{} route requests); backfill with `memroute feedback --request-id <id> --outcome <outcome>`.",
            feedback.coverage_percent, feedback.fed_back_requests, feedback.route_requests
        ));
    }
    if !candidates.is_empty() {
        notes.push(format!(
            "{} promotion candidate(s); review and promote with `memroute create memory --review-source <task.md#section>` after human confirmation.",
            candidates.len()
        ));
    }
    let manifest = read_manifest(&root.join(&config.manifest_path))?;
    let output = FinishTaskOutput {
        workspace: record.workspace.clone(),
        task: record.task.clone(),
        task_path: record.task_path,
        batch_path: record.batch_path,
        batches_total: batches.len(),
        open_batch,
        promotion_candidates: candidates,
        feedback,
        notes,
    };
    emit_command_invocation(
        event_log,
        "finish-task",
        started,
        &manifest,
        Some(record.workspace),
        Some(output.promotion_candidates.len()),
    )?;
    print_output(&output)
}

#[derive(Debug, Serialize)]
struct PromptOutput {
    workspace: String,
    task: String,
    prompt: String,
}

pub(crate) fn prompt_command(
    root: &Path,
    config: &Config,
    args: &PromptArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let started = Instant::now();
    let record = load_task(root, config, &args.workspace, &args.task)?;
    let agents_rules = fs::read_to_string(record.workspace_root.join(AGENTS_FILE))
        .with_context(|| format!("read {AGENTS_FILE}"))?;
    let mut prompt = String::new();
    prompt.push_str("# MemRoute task context\n\n");
    let _ = writeln!(
        prompt,
        "- workspace: `{}`\n- task: `{}`\n",
        record.workspace, record.task_path
    );
    prompt.push_str("## L0 rules\n\n");
    prompt.push_str(agents_rules.trim_end());
    prompt.push_str("\n\n## Task goal\n\n");
    let goal = record.goal.trim();
    if goal.is_empty() {
        prompt.push_str("- （无）\n");
    } else {
        prompt.push_str(goal);
        prompt.push('\n');
    }
    prompt.push_str("\n## Dependencies\n\n");
    push_list_or_none(&mut prompt, &record.dependencies);
    prompt.push_str("\n## Loaded knowledge\n\n");
    push_list_or_none(&mut prompt, &record.loaded_knowledge);
    prompt.push_str("\n## Operating rules\n\n");
    prompt.push_str("- Retrieve with `memroute route`; when it returns nothing, fall back to `memroute list --workspace <ws>`.\n");
    prompt.push_str("- Write knowledge only through `memroute create/update/delete/batch`; never edit managed files directly.\n");
    prompt.push_str("- Backfill `memroute feedback` for every route request you used.\n");
    prompt.push_str(
        "- High-risk changes require `--risk high` and Ref verification against the original system.\n",
    );
    let manifest = read_manifest(&root.join(&config.manifest_path))?;
    let output = PromptOutput {
        workspace: record.workspace.clone(),
        task: record.task.clone(),
        prompt,
    };
    emit_command_invocation(
        event_log,
        "prompt",
        started,
        &manifest,
        Some(record.workspace),
        None,
    )?;
    print_output(&output)
}

fn push_list_or_none(out: &mut String, lines: &[String]) {
    if lines.is_empty() {
        out.push_str("- （无）\n");
    } else {
        for line in lines {
            out.push_str(line);
            out.push('\n');
        }
    }
}
