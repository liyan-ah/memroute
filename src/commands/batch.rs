//! `batch`: maintain per-task progress batches in `tasks/<task>/batch.md`.
//!
//! `batch.md` records *how execution went* (batches, start/end times, step
//! advance results, record lines), not how the task is supposed to be done —
//! that stays in `task.md`. Each batch is a second-level heading
//! `## 批次 N：<标题>`; the `## 状态总览` section is recomputed by this command
//! on every write and is never edited by hand.

use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{Context, Result, bail};
use policy_kernel::{
    constants::{BATCH_FILE, BATCH_SECTION_PREFIX, TASKS_DIR},
    path::relative_path,
};
use serde::Serialize;

use crate::{
    cli::{
        BatchAddArgs, BatchAppendArgs, BatchArgs, BatchCommand, BatchFinishArgs, BatchListArgs,
        BatchRemoveArgs, BatchUpdateArgs, DomainArg, TaskArg,
    },
    commands::{
        index::maybe_rebuild_index,
        write::{emit_write_event, write_file},
    },
    config::{Config, require_domain, resolve_domain},
    dependency::resolve_target,
    events::{EventLog, emit_command_invocation},
    manifest::read_manifest,
    template::{batch_path, task_path, validate_name},
    util::{is_valid_stamp, now_stamp, print_output},
};

const OVERVIEW_SECTION: &str = "状态总览";
const STARTED_FIELD: &str = "开始时间：";
const ENDED_FIELD: &str = "结束时间：";
const STEP_FIELD: &str = "步骤：";
const RESULT_FIELD: &str = "推进结果：";
const OPEN_MARK: &str = "-";

/// One parsed batch block in `batch.md`.
#[derive(Clone, Debug)]
pub(crate) struct BatchEntry {
    pub(crate) number: u32,
    pub(crate) title: String,
    pub(crate) started: String,
    pub(crate) ended: String,
    pub(crate) step: String,
    pub(crate) result: String,
    pub(crate) records: Vec<String>,
}

impl BatchEntry {
    pub(crate) fn is_open(&self) -> bool {
        self.ended.trim().is_empty() || self.ended.trim() == OPEN_MARK
    }

    fn heading(&self) -> String {
        batch_heading(self.number, &self.title)
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct BatchOutput {
    action: String,
    domain: String,
    task: String,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    batch: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    index_status: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    batches: Vec<BatchView>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    notes: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct BatchView {
    batch: u32,
    title: String,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    started: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ended: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    records: Vec<String>,
}

impl BatchView {
    pub(crate) fn from_entry(entry: &BatchEntry) -> Self {
        Self {
            batch: entry.number,
            title: entry.title.clone(),
            status: if entry.is_open() { "open" } else { "done" }.to_owned(),
            started: Some(entry.started.clone()).filter(|value| !value.is_empty()),
            ended: Some(entry.ended.clone())
                .filter(|value| !value.is_empty() && value != OPEN_MARK),
            step: Some(entry.step.clone()).filter(|value| !value.is_empty()),
            result: Some(entry.result.clone())
                .filter(|value| !value.is_empty() && value != OPEN_MARK),
            records: entry.records.clone(),
        }
    }
}

/// Render the level-two heading of a batch. A missing title renders as
/// `## 批次 N`.
pub(crate) fn batch_heading(number: u32, title: &str) -> String {
    let title = title.trim();
    if title.is_empty() {
        format!("## {BATCH_SECTION_PREFIX} {number}")
    } else {
        format!("## {BATCH_SECTION_PREFIX} {number}：{title}")
    }
}

/// Parse the batch number and optional title from a level-two heading.
///
/// Accepts `批次 N：<标题>`, `批次 N: <标题>`, `批次 N <标题>` and `批次 N`.
pub(crate) fn parse_batch_heading(title: &str) -> Option<(u32, String)> {
    let rest = title.trim().strip_prefix(BATCH_SECTION_PREFIX)?;
    let rest = rest.trim_start();
    let digits = rest
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    if digits.is_empty() {
        return None;
    }
    let number = digits.parse::<u32>().ok()?;
    let remainder = rest[digits.len()..].trim_start();
    let remainder = remainder
        .strip_prefix('：')
        .or_else(|| remainder.strip_prefix(':'))
        .unwrap_or(remainder);
    Some((number, remainder.trim().to_owned()))
}

fn field_value(line: &str, label: &str) -> Option<String> {
    let value = line.trim().strip_prefix(label)?;
    Some(value.trim().to_owned())
}

/// Parse all `## 批次 N...` sections of a `batch.md` document.
pub(crate) fn parse_batches(content: &str) -> Vec<BatchEntry> {
    let lines = content.lines().collect::<Vec<_>>();
    let sections = policy_kernel::heading::markdown_sections(&lines);
    let mut entries = Vec::new();
    for section in sections.iter().filter(|section| section.level == 2) {
        let Some((number, title)) = parse_batch_heading(&section.title) else {
            continue;
        };
        let mut entry = BatchEntry {
            number,
            title,
            started: String::new(),
            ended: OPEN_MARK.to_owned(),
            step: String::new(),
            result: OPEN_MARK.to_owned(),
            records: Vec::new(),
        };
        for line in &lines[section.line..section.line_end.min(lines.len())] {
            let trimmed = line.trim();
            if let Some(value) = field_value(trimmed, STARTED_FIELD) {
                entry.started = value;
            } else if let Some(value) = field_value(trimmed, ENDED_FIELD) {
                entry.ended = value;
            } else if let Some(value) = field_value(trimmed, STEP_FIELD) {
                entry.step = value;
            } else if let Some(value) = field_value(trimmed, RESULT_FIELD) {
                entry.result = value;
            } else if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
                entry.records.push(trimmed.to_owned());
            }
        }
        entries.push(entry);
    }
    entries
}

/// Render the whole `batch.md` document from its parsed batches.
pub(crate) fn render_batch_document(task: &str, batches: &[BatchEntry]) -> String {
    let mut current = 0_u32;
    let mut finished = 0_u32;
    for batch in batches {
        if batch.is_open() {
            current += 1;
        } else {
            finished += 1;
        }
    }
    let mut out = format!("# {task} 批次与进度\n\n## {OVERVIEW_SECTION}\n\n");
    let _ = writeln!(out, "- 批次总数：{}", batches.len());
    let _ = writeln!(out, "- 进行中：{current}");
    let _ = writeln!(out, "- 已完成：{finished}");
    for batch in batches {
        out.push('\n');
        out.push_str(&batch.heading());
        out.push_str("\n\n");
        let _ = writeln!(out, "{STARTED_FIELD}{}", batch.started);
        let ended = if batch.is_open() {
            OPEN_MARK.to_owned()
        } else {
            batch.ended.clone()
        };
        let _ = writeln!(out, "{ENDED_FIELD}{ended}");
        let _ = writeln!(out, "{STEP_FIELD}{}", batch.step);
        let result = if batch.is_open() {
            OPEN_MARK.to_owned()
        } else {
            batch.result.clone()
        };
        let _ = writeln!(out, "{RESULT_FIELD}{result}");
        for record in &batch.records {
            out.push('\n');
            out.push_str(record);
            out.push('\n');
        }
    }
    out
}

/// Render a fresh `batch.md` that already contains a started first batch.
pub(crate) fn initial_batch_document(task: &str) -> String {
    render_batch_document(
        task,
        &[BatchEntry {
            number: 1,
            title: "首批次".to_owned(),
            started: now_stamp(),
            ended: String::new(),
            step: OPEN_MARK.to_owned(),
            result: String::new(),
            records: Vec::new(),
        }],
    )
}

fn validate_time(label: &str, value: &str) -> Result<()> {
    if !is_valid_stamp(value) {
        bail!("{label} must be `YYYY-MM-DD` or `YYYY-MM-DD HH:MM`, got `{value}`");
    }
    Ok(())
}

/// Resolve the domain root, the task's `batch.md` path, and its path
/// relative to the domain. The task itself must already exist.
fn batch_file(
    root: &Path,
    config: &Config,
    domain: &str,
    task: &str,
) -> Result<(PathBuf, PathBuf, String)> {
    validate_name("--task", task)?;
    let ws = require_domain(config, domain)?;
    let domain_root = root.join(&ws.path);
    let task_file = task_path(&domain_root, task);
    if !task_file.is_file() {
        bail!(
            "task does not exist: {} (create it with `memroute create task`)",
            relative_path(&domain_root, &task_file).unwrap_or_default()
        );
    }
    let batch = batch_path(&domain_root, task);
    let relative = relative_path(&domain_root, &batch)
        .map_err(|_| anyhow::anyhow!("batch file is not under the domain root"))?;
    Ok((domain_root, batch, relative))
}

pub(crate) fn read_batch(path: &Path, task: &str) -> Result<Vec<BatchEntry>> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let content = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let _ = task;
    Ok(parse_batches(&content))
}

fn find_batch_mut(batches: &mut [BatchEntry], number: u32) -> Result<&mut BatchEntry> {
    let available = batches.iter().map(|batch| batch.number).collect::<Vec<_>>();
    batches
        .iter_mut()
        .find(|batch| batch.number == number)
        .with_context(|| {
            format!(
                "batch {number} does not exist; available: {}",
                if available.is_empty() {
                    "(none)".to_owned()
                } else {
                    available
                        .iter()
                        .map(u32::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            )
        })
}

/// Write `batch.md`, rebuild the index, emit the content-free event, and print
/// the result. `action` is recorded as the write event's action.
#[allow(clippy::too_many_arguments)]
fn finish_batch(
    root: &Path,
    config: &Config,
    event_log: Option<&EventLog>,
    started: Instant,
    domain: &str,
    task: &str,
    relative: &str,
    content: &str,
    action: &str,
    output: BatchOutput,
    notes: Vec<String>,
) -> Result<()> {
    let batch = batch_path(&root.join(&require_domain(config, domain)?.path), task);
    write_file(&batch, content)?;
    // Incremental batch actions (add/append) do not rebuild the index: a batch
    // series (add -> append -> append -> finish) otherwise rebuilt the whole
    // index on every call, which dominated the wall time of batch writes. The
    // terminal actions (finish/update/remove) rebuild, and `index` can always
    // force one.
    let rebuild = matches!(action, "batch:finish" | "batch:update" | "batch:remove");
    let outcome = if rebuild {
        maybe_rebuild_index(root, config)?
    } else {
        None
    };
    let manifest = read_manifest(&root.join(&config.manifest_path))?;
    emit_write_event(
        event_log, "batch", domain, "batch", relative, content, action,
    )?;
    emit_command_invocation(
        event_log,
        "batch",
        started,
        &manifest,
        Some(domain.to_owned()),
        Some(1),
    )?;
    print_output(&BatchOutput {
        index_status: Some(if rebuild {
            outcome.as_ref().map_or("skipped", |o| o.status).to_owned()
        } else {
            "deferred_until_batch_finish".to_owned()
        }),
        notes,
        ..output
    })
}

#[allow(clippy::too_many_lines)]
/// `batch add` always opens a NEW batch; opening one while another batch is still
/// open silently fragments the ledger (each later `add` opens yet another batch).
/// Reject it and point the caller at `append`/`finish` instead.
fn ensure_no_open_batch(batches: &[BatchEntry]) -> Result<()> {
    if let Some(open) = batches.iter().find(|batch| batch.is_open()) {
        bail!(
            "batch {} is still open (started: {}); append progress with `memroute batch append --batch {} --note ...` or close it with `memroute batch finish --batch {}` before opening a new one",
            open.number,
            open.started,
            open.number,
            open.number
        );
    }
    Ok(())
}

#[allow(clippy::too_many_lines)] // batch_command 是 8 个子命令的扁平调度器,
// 拆分会把每个 op 的输出构造散落到子函数,收益低于连贯性
pub(crate) fn batch_command(
    root: &Path,
    config: &Config,
    args: BatchArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let started = Instant::now();
    match args.command {
        BatchCommand::Add(BatchAddArgs {
            domain: DomainArg { domain },
            task: TaskArg { task },
            title,
            step,
            started: started_at,
        }) => {
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (_ws_root, path, relative) = batch_file(root, config, &domain, &task)?;
            let mut batches = read_batch(&path, &task)?;
            ensure_no_open_batch(&batches)?;
            let number = batches.iter().map(|batch| batch.number).max().unwrap_or(0) + 1;
            let title = title.unwrap_or_default();
            if title.contains('\n') || title.contains('#') {
                bail!("--title must be a single line without `#`");
            }
            let started_at = started_at.unwrap_or_else(now_stamp);
            validate_time("--started", &started_at)?;
            let step = step.unwrap_or_default();
            if step.contains('\n') {
                bail!("--step must be a single line");
            }
            batches.push(BatchEntry {
                number,
                title: title.trim().to_owned(),
                started: started_at,
                ended: OPEN_MARK.to_owned(),
                step: step.trim().to_owned(),
                result: OPEN_MARK.to_owned(),
                records: Vec::new(),
            });
            let content = render_batch_document(&task, &batches);
            finish_batch(
                root,
                config,
                event_log,
                started,
                &domain,
                &task,
                &relative,
                &content,
                "batch:add",
                BatchOutput {
                    action: "batch_added".to_owned(),
                    domain: domain.clone(),
                    task: task.clone(),
                    path: relative.clone(),
                    batch: Some(number),
                    title: Some(title.trim().to_owned()),
                    status: Some("open".to_owned()),
                    index_status: None,
                    batches: Vec::new(),
                    notes: Vec::new(),
                },
                vec![format!(
                    "batch {number} opened; finish it with `memroute batch finish --batch {number}`"
                )],
            )?;
            Ok(())
        }
        BatchCommand::Finish(BatchFinishArgs {
            domain: DomainArg { domain },
            task: TaskArg { task },
            batch,
            ended,
            result,
        }) => {
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (_ws_root, path, relative) = batch_file(root, config, &domain, &task)?;
            let mut batches = read_batch(&path, &task)?;
            let ended_at = ended.unwrap_or_else(now_stamp);
            validate_time("--ended", &ended_at)?;
            if result.as_deref().is_some_and(|value| value.contains('\n')) {
                bail!("--result must be a single line");
            }
            let entry = find_batch_mut(&mut batches, batch)?;
            if !entry.is_open() {
                bail!(
                    "batch {batch} is already finished (结束时间：{}); use `batch update` or `batch append`",
                    entry.ended
                );
            }
            entry.ended = ended_at;
            result
                .unwrap_or_else(|| OPEN_MARK.to_owned())
                .trim()
                .clone_into(&mut entry.result);
            let content = render_batch_document(&task, &batches);
            finish_batch(
                root,
                config,
                event_log,
                started,
                &domain,
                &task,
                &relative,
                &content,
                "batch:finish",
                BatchOutput {
                    action: "batch_finished".to_owned(),
                    domain: domain.clone(),
                    task: task.clone(),
                    path: relative.clone(),
                    batch: Some(batch),
                    title: None,
                    status: Some("done".to_owned()),
                    index_status: None,
                    batches: Vec::new(),
                    notes: Vec::new(),
                },
                Vec::new(),
            )
        }
        BatchCommand::Update(BatchUpdateArgs {
            domain: DomainArg { domain },
            task: TaskArg { task },
            batch,
            step,
            result,
        }) => {
            if step.is_none() && result.is_none() {
                bail!("batch update needs --step and/or --result");
            }
            if step.as_deref().is_some_and(|value| value.contains('\n'))
                || result.as_deref().is_some_and(|value| value.contains('\n'))
            {
                bail!("--step/--result must be a single line");
            }
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (_ws_root, path, relative) = batch_file(root, config, &domain, &task)?;
            let mut batches = read_batch(&path, &task)?;
            let entry = find_batch_mut(&mut batches, batch)?;
            if let Some(step) = step {
                step.trim().clone_into(&mut entry.step);
            }
            if let Some(result) = result {
                let result = result.trim().to_owned();
                if result == OPEN_MARK && !entry.is_open() {
                    bail!("cannot reset 推进结果 to `-` on a finished batch");
                }
                entry.result = result;
            }
            let content = render_batch_document(&task, &batches);
            finish_batch(
                root,
                config,
                event_log,
                started,
                &domain,
                &task,
                &relative,
                &content,
                "batch:update",
                BatchOutput {
                    action: "batch_updated".to_owned(),
                    domain: domain.clone(),
                    task: task.clone(),
                    path: relative.clone(),
                    batch: Some(batch),
                    title: None,
                    status: None,
                    index_status: None,
                    batches: Vec::new(),
                    notes: Vec::new(),
                },
                Vec::new(),
            )
        }
        BatchCommand::Append(BatchAppendArgs {
            domain: DomainArg { domain },
            task: TaskArg { task },
            batch,
            note,
            request_id,
            outcome,
        }) => {
            let note = note.trim();
            if note.is_empty() {
                bail!("--note must not be empty");
            }
            if note.contains('\n') {
                bail!("--note must be a single line; use one append per record");
            }
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (domain_root, path, relative) = batch_file(root, config, &domain, &task)?;
            let mut batches = read_batch(&path, &task)?;
            let mut notes = Vec::new();
            if outcome.is_some() && request_id.is_none() {
                bail!("--outcome requires --request-id");
            }
            if let Some(request_id) = request_id.as_deref() {
                let resolved = validate_request_id(event_log, request_id)?;
                notes.push(format!("references route request `{resolved}`"));
            }
            if let Some(outcome) = outcome {
                notes.push(format!("knowledge outcome: {}", outcome.as_str()));
            }
            if let Some(target) = note.split_once(' ').and_then(|(first, _)| {
                first
                    .strip_prefix("L1:")
                    .or_else(|| first.strip_prefix("Ref:"))
            }) {
                let resolved = resolve_target(&domain_root, target);
                if !resolved.exists {
                    bail!("knowledge target `{target}` in the record does not exist");
                }
            }
            let line = if note.starts_with("- ") || note.starts_with("* ") {
                note.to_owned()
            } else {
                format!("- {note}")
            };
            let entry = find_batch_mut(&mut batches, batch)?;
            if !entry.records.iter().any(|existing| existing.trim() == line) {
                entry.records.push(line);
            }
            let content = render_batch_document(&task, &batches);
            finish_batch(
                root,
                config,
                event_log,
                started,
                &domain,
                &task,
                &relative,
                &content,
                "batch:append",
                BatchOutput {
                    action: "batch_appended".to_owned(),
                    domain: domain.clone(),
                    task: task.clone(),
                    path: relative.clone(),
                    batch: Some(batch),
                    title: None,
                    status: None,
                    index_status: None,
                    batches: Vec::new(),
                    notes: Vec::new(),
                },
                notes,
            )
        }
        BatchCommand::List(BatchListArgs {
            domain: DomainArg { domain },
            task: TaskArg { task },
        }) => {
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (_ws_root, path, relative) = batch_file(root, config, &domain, &task)?;
            let batches = read_batch(&path, &task)?;
            let views = batches
                .iter()
                .map(BatchView::from_entry)
                .collect::<Vec<_>>();
            print_output(&BatchOutput {
                action: "batch_list".to_owned(),
                domain,
                task,
                path: relative,
                batch: None,
                title: None,
                status: None,
                index_status: None,
                batches: views,
                notes: if path.is_file() {
                    Vec::new()
                } else {
                    vec![format!(
                        "{BATCH_FILE} does not exist yet; create it with `memroute batch add`"
                    )]
                },
            })
        }
        BatchCommand::Remove(BatchRemoveArgs {
            domain: DomainArg { domain },
            task: TaskArg { task },
            batch,
            yes,
        }) => {
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (_ws_root, path, relative) = batch_file(root, config, &domain, &task)?;
            let mut batches = read_batch(&path, &task)?;
            if !yes {
                let entry = batches.iter().find(|entry| entry.number == batch);
                match entry {
                    Some(entry) => {
                        bail!("removing batch {batch} (`{}`) requires --yes", entry.title)
                    }
                    None => bail!("batch {batch} does not exist"),
                }
            }
            let position = batches
                .iter()
                .position(|entry| entry.number == batch)
                .with_context(|| format!("batch {batch} does not exist"))?;
            batches.remove(position);
            let content = render_batch_document(&task, &batches);
            finish_batch(
                root,
                config,
                event_log,
                started,
                &domain,
                &task,
                &relative,
                &content,
                "batch:remove",
                BatchOutput {
                    action: "batch_removed".to_owned(),
                    domain: domain.clone(),
                    task: task.clone(),
                    path: relative.clone(),
                    batch: Some(batch),
                    title: None,
                    status: None,
                    index_status: None,
                    batches: Vec::new(),
                    notes: Vec::new(),
                },
                Vec::new(),
            )
        }
    }
}

/// When a route request id is supplied, it must exist in the same event log
/// that recorded the route (mirrors the `feedback` contract).
fn validate_request_id(event_log: Option<&EventLog>, request_id: &str) -> Result<String> {
    let Some(event_log) = event_log else {
        bail!(
            "--request-id requires the event log that recorded the route (event logging is disabled)"
        );
    };
    let event = event_log.route_event(request_id)?;
    Ok(event.request_id)
}

/// Batch summaries for `route`: read `tasks/<task>/batch.md`
/// (`## 批次 N：<标题>`), falling back to the legacy `batches.md` layout.
pub(crate) fn task_batch_summaries(domain_root: &Path, task: &str) -> Vec<(String, String)> {
    let batch = domain_root.join(TASKS_DIR).join(task).join(BATCH_FILE);
    if batch.is_file()
        && let Ok(content) = fs::read_to_string(&batch)
    {
        return parse_batches(&content)
            .into_iter()
            .map(|entry| {
                (
                    format!("{BATCH_SECTION_PREFIX} {}", entry.number),
                    entry.title,
                )
            })
            .collect();
    }
    let legacy = domain_root.join(TASKS_DIR).join(task).join("batches.md");
    if legacy.is_file()
        && let Ok(content) = fs::read_to_string(&legacy)
    {
        return policy_kernel::heading::markdown_headings(&content.lines().collect::<Vec<_>>())
            .into_iter()
            .filter(|heading| heading.level == 2)
            .map(|heading| {
                let (id, title) = heading
                    .title
                    .split_once(' ')
                    .unwrap_or((heading.title.as_str(), ""));
                (id.to_owned(), title.trim().to_owned())
            })
            .collect();
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heading_round_trips() {
        assert_eq!(
            parse_batch_heading("批次 2：部署验证"),
            Some((2, "部署验证".to_owned()))
        );
        assert_eq!(
            parse_batch_heading("批次 3: 冒烟"),
            Some((3, "冒烟".to_owned()))
        );
        assert_eq!(
            parse_batch_heading("批次 4 收尾"),
            Some((4, "收尾".to_owned()))
        );
        assert_eq!(parse_batch_heading("批次 5"), Some((5, String::new())));
        assert_eq!(parse_batch_heading("状态总览"), None);
        assert_eq!(batch_heading(2, "部署验证"), "## 批次 2：部署验证");
        assert_eq!(batch_heading(2, ""), "## 批次 2");
    }

    #[test]
    fn ensure_no_open_batch_rejects_when_a_batch_is_open() {
        let open_batch = BatchEntry {
            number: 2,
            title: String::new(),
            started: "2026-01-01 09:00".to_owned(),
            ended: OPEN_MARK.to_owned(),
            step: String::new(),
            result: OPEN_MARK.to_owned(),
            records: Vec::new(),
        };
        assert!(ensure_no_open_batch(std::slice::from_ref(&open_batch)).is_err());
        let mut closed = open_batch;
        closed.ended = "2026-01-01 09:30".to_owned();
        assert!(ensure_no_open_batch(&[closed]).is_ok());
    }

    #[test]
    fn document_round_trips_and_overview_is_recomputed() {
        let mut batches = vec![
            BatchEntry {
                number: 1,
                title: "准备".to_owned(),
                started: "2026-01-01 09:00".to_owned(),
                ended: "2026-01-01 09:30".to_owned(),
                step: "1".to_owned(),
                result: "完成".to_owned(),
                records: vec!["- 已确认前置条件".to_owned()],
            },
            BatchEntry {
                number: 2,
                title: "执行".to_owned(),
                started: "2026-01-01 09:31".to_owned(),
                ended: OPEN_MARK.to_owned(),
                step: "2".to_owned(),
                result: OPEN_MARK.to_owned(),
                records: Vec::new(),
            },
        ];
        let doc = render_batch_document("t", &batches);
        assert!(doc.contains("- 批次总数：2\n- 进行中：1\n- 已完成：1\n"));
        assert!(doc.contains("## 批次 1：准备\n\n开始时间：2026-01-01 09:00\n结束时间：2026-01-01 09:30\n步骤：1\n推进结果：完成\n\n- 已确认前置条件\n"));
        assert!(doc.contains(
            "## 批次 2：执行\n\n开始时间：2026-01-01 09:31\n结束时间：-\n步骤：2\n推进结果：-\n"
        ));
        let parsed = parse_batches(&doc);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].records, vec!["- 已确认前置条件".to_owned()]);
        assert!(parsed[1].is_open());
        // Editing the overview text by hand does not change the parse.
        batches[1].ended = "2026-01-01 10:00".to_owned();
        let doc = render_batch_document("t", &batches);
        assert!(doc.contains("- 进行中：0\n- 已完成：2\n"));
    }

    #[test]
    fn empty_document_has_zero_overview() {
        let doc = render_batch_document("demo", &[]);
        assert_eq!(
            doc,
            "# demo 批次与进度\n\n## 状态总览\n\n- 批次总数：0\n- 进行中：0\n- 已完成：0\n"
        );
        assert!(parse_batches(&doc).is_empty());
    }

    #[test]
    fn initial_document_starts_first_batch() {
        let doc = initial_batch_document("t1");
        assert!(doc.contains("- 批次总数：1"));
        assert!(doc.contains("- 进行中：1"));
        assert!(doc.contains("## 批次 1："));
        let parsed = parse_batches(&doc);
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].is_open());
    }

    #[test]
    fn batch_append_resolves_a_request_id_prefix_to_the_full_id() {
        let temp = tempfile::TempDir::new().unwrap();
        let event_log = crate::events::EventLog {
            path: temp.path().join("events.jsonl"),
        };
        let full_id = "route_ab12cd34ef56ab78";
        event_log
            .append(&crate::events::RouteInvocationEvent {
                schema_version: 1,
                event_type: "route_invoked".to_owned(),
                timestamp_epoch_millis: 1,
                request_id: full_id.to_owned(),
                task_id: None,
                domain: "demo".to_owned(),
                intent_fingerprint: None,
                risk: "normal".to_owned(),
                scopes: vec!["demo".to_owned()],
                duration_millis: 1,
                index_fingerprint: "sha256:index".to_owned(),
                l1_context: vec![],
                l2_context: vec![],
                refs: vec![],
            })
            .unwrap();
        // The note records the resolved full id, not the short prefix.
        for needle in ["route_ab12cd34", "ab12cd34"] {
            assert_eq!(
                validate_request_id(Some(&event_log), needle).unwrap(),
                full_id
            );
        }
        let error = validate_request_id(Some(&event_log), "route_deadbeef").unwrap_err();
        let payload = crate::error::payload_of(&error).unwrap();
        assert_eq!(payload.code, "route_request_not_found");
        // Without an event log the message names the opt-out.
        let error = validate_request_id(None, full_id).unwrap_err();
        assert!(error.to_string().contains("event logging is disabled"));
    }
}
