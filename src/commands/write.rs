//! `create` / `update` / `delete`: template-based knowledge file writers.
//!
//! Every writer locates sections through `policy_kernel::heading`
//! (sections are computed on the fly; no table of contents is stored or
//! inserted into user files), validates the section selection (custom and
//! nested sections are allowed for replace/delete), writes, reparses to
//! confirm only the target and its ancestors changed, then rebuilds the
//! index and emits a content-free event.

use std::{
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{Context, Result, bail};
use policy_kernel::path::relative_path;
use serde::Serialize;

use crate::{
    cli::{
        CreateArgs, CreateCommand, DeleteArgs, DeleteCommand, MemoryKindArg, SectionUpdateArgs,
        UpdateArgs, UpdateCommand,
    },
    commands::{
        index::maybe_rebuild_index,
        plan::{check_plan_dependencies, delete_plan_state},
    },
    config::{Config, require_domain, resolve_domain, secret_scan_policy},
    dependency::{parse_declaration_lines, resolve_target},
    events::{EventLog, emit_command_invocation},
    manifest::read_manifest,
    section::{
        add_dependency, add_new_section, append_to_block, append_to_section, delete_section,
        find_any_section, find_fixed_section, normalize_replacement, remove_dependency,
        replace_section_body, subtree_end, validate_section_name, verify_expected_hash,
    },
    template::{
        HeaderInput, KnowledgeKind, batch_path, memory_kind_of, memory_path, plan_path,
        reference_path, render_header, render_skeleton, task_path, task_scripts_dir, validate_name,
    },
    util::{content_hash, epoch_millis, is_valid_stamp, print_output, today, value_fingerprint},
};

const WRITE_EVENT_TYPE: &str = "knowledge_write";

/// Content-free description of one knowledge write action. It records only
/// the command, domain, kind, hashed path, content hash, and action.
#[derive(Debug, Serialize)]
pub(crate) struct KnowledgeWriteEvent {
    schema_version: u8,
    event_type: String,
    timestamp_epoch_millis: u64,
    command: String,
    domain: String,
    kind: String,
    path_hash: String,
    file_hash: String,
    action: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct WriteOutput {
    action: String,
    kind: String,
    domain: String,
    path: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    sections: Vec<String>,
    /// Body hash of each edited section, so a follow-up `--replace` can reuse it
    /// without re-running `list`. Each item carries `section_hash` - the same
    /// value `--expected-hash` takes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    section_hashes: Vec<SectionHash>,
    /// Whole-file hash after the write (distinct from the per-section hashes).
    #[serde(skip_serializing_if = "Option::is_none")]
    file_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    index_status: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    notes: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct SectionHash {
    pub(crate) section: String,
    pub(crate) section_hash: String,
}

/// Body hash of every edited label that still resolves as a section title.
fn edited_section_hashes(content: &str, labels: &[String]) -> Vec<SectionHash> {
    labels
        .iter()
        .filter_map(|label| {
            find_any_section(content, label).map(|located| SectionHash {
                section: located.section.title.clone(),
                section_hash: located.body_hash(content),
            })
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_write_event(
    event_log: Option<&EventLog>,
    command: &str,
    domain: &str,
    kind: &str,
    path: &str,
    content: &str,
    action: &str,
) -> Result<()> {
    if let Some(event_log) = event_log {
        event_log.append(&KnowledgeWriteEvent {
            schema_version: 1,
            event_type: WRITE_EVENT_TYPE.to_owned(),
            timestamp_epoch_millis: epoch_millis(),
            command: command.to_owned(),
            domain: domain.to_owned(),
            kind: kind.to_owned(),
            path_hash: value_fingerprint(path),
            file_hash: content_hash(content),
            action: action.to_owned(),
        })?;
    }
    Ok(())
}

pub(crate) fn write_file(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    fs::write(path, content).with_context(|| format!("write {}", path.display()))
}

/// Write a new knowledge file after applying the secret-scan policy.
///
/// The whole file is new, so every finding is one this write introduces. The
/// stored text is returned because the `redact` policy rewrites the value.
fn write_guarded(
    config: &Config,
    path: &Path,
    content: &str,
    what: &str,
    notes: &mut Vec<String>,
) -> Result<String> {
    let policy = secret_scan_policy(config)?;
    let (text, findings) =
        crate::secret_scan::apply(policy, content, what).map_err(anyhow::Error::msg)?;
    if !findings.is_empty() {
        notes.push(format!(
            "secret scan: {}",
            findings
                .iter()
                .map(crate::secret_scan::Finding::describe)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    write_file(path, &text)?;
    Ok(text)
}

/// One-based inclusive line ranges of the sections whose body changed between
/// `previous` and `updated`.
fn changed_line_ranges(previous: &str, updated: &str) -> Vec<(usize, usize)> {
    let before = section_hashes(previous);
    let after = section_hashes(updated);
    let lines = updated.lines().collect::<Vec<_>>();
    policy_kernel::heading::markdown_sections(&lines)
        .into_iter()
        .filter(|section| before.get(&section_key(section)) != after.get(&section_key(section)))
        .map(|section| (section.line, section.line_end))
        .collect()
}

/// Apply the secret-scan policy to the regions an update changed.
///
/// A credential-shaped value inside a changed section was introduced by this
/// write and is blocked under the `block` policy. The same value elsewhere in
/// the file predates the edit, so it is reported without blocking it.
fn guard_update_content(
    config: &Config,
    previous: &str,
    updated: &str,
    notes: &mut Vec<String>,
) -> Result<String> {
    let policy = secret_scan_policy(config)?;
    if policy == crate::secret_scan::Policy::Off {
        return Ok(updated.to_owned());
    }
    let ranges = changed_line_ranges(previous, updated);
    let findings = crate::secret_scan::scan_ranges(updated);
    let mut introduced = Vec::new();
    let mut preexisting = Vec::new();
    for finding in &findings {
        let inside = ranges
            .iter()
            .any(|(start, end)| finding.line >= *start && finding.line <= *end);
        if inside {
            introduced.push(finding.clone());
        } else {
            preexisting.push(finding);
        }
    }
    if policy == crate::secret_scan::Policy::Redact {
        let text = crate::secret_scan::redact_ranges(updated, &introduced);
        if !introduced.is_empty() {
            notes.push(format!(
                "secret scan redacted: {}",
                introduced
                    .iter()
                    .map(|finding| format!("{} at line {}", finding.kind, finding.line))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        return Ok(text);
    }
    let credentials = introduced
        .iter()
        .filter(|finding| finding.severity == crate::secret_scan::Severity::Credential)
        .collect::<Vec<_>>();
    if policy == crate::secret_scan::Policy::Block && !credentials.is_empty() {
        let listed = credentials
            .iter()
            .map(|finding| format!("{} at line {}", finding.kind, finding.line))
            .collect::<Vec<_>>()
            .join(", ");
        bail!(
            "refused to write the update: {listed}. \
             Knowledge files must not contain credentials, tokens, or private keys; \
             reference the authoritative secret store instead. \
             To store the text anyway, set `secret_scan = \"warn\"` (values stay in the file and in the index) \
             or `secret_scan = \"redact\"` (values are replaced with [REDACTED:<kind>]) in memroute.toml."
        );
    }
    if !preexisting.is_empty() {
        notes.push(format!(
            "secret scan (pre-existing, outside the edited sections): {}",
            preexisting
                .iter()
                .map(|finding| format!("{} at line {}", finding.kind, finding.line))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok(updated.to_owned())
}

/// Read body text from `--from-file` or `--stdin` only.
pub(crate) fn read_body(args: &SectionUpdateArgs) -> Result<Option<String>> {
    if let Some(path) = &args.from_file {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("read body file {}", path.display()))?;
        return Ok(Some(normalize_replacement(&raw)));
    }
    if args.stdin {
        let mut raw = String::new();
        std::io::stdin()
            .read_to_string(&mut raw)
            .context("read body from stdin")?;
        return Ok(Some(normalize_replacement(&raw)));
    }
    Ok(None)
}

fn validate_date(label: &str, value: &str) -> Result<()> {
    if !is_valid_stamp(value) || value.contains(' ') {
        bail!("{label} must be `YYYY-MM-DD`, got `{value}`");
    }
    Ok(())
}

/// Reject a new file whose path already exists.
fn ensure_new_file(path: &Path, what: &str) -> Result<()> {
    if path.exists() {
        bail!("{what} already exists: {}", path.display());
    }
    Ok(())
}

fn read_existing(path: &Path, what: &str) -> Result<String> {
    fs::read_to_string(path)
        .with_context(|| format!("{what} does not exist or is unreadable: {}", path.display()))
}

fn relative_display(domain_root: &Path, path: &Path) -> Result<String> {
    Ok(relative_path(domain_root, path)?)
}

/// Validate name + dates and resolve a file locating helper for one domain.
fn domain_root<'a>(
    root: &Path,
    config: &'a Config,
    name: &str,
) -> Result<(PathBuf, &'a crate::config::DomainConfig)> {
    let ws = require_domain(config, name)?;
    Ok((root.join(&ws.path), ws))
}

/// Replace the body of a freshly rendered section while building a create payload.
fn set_initial_section(content: &str, title: &str, body: &str) -> Result<String> {
    replace_section_body(content, title, &normalize_replacement(body), None)
}

#[allow(clippy::too_many_lines)]
pub(crate) fn create_command(
    root: &Path,
    config: &Config,
    args: CreateArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let started = Instant::now();
    let (kind_name, domain, relative, path, content, notes): (
        String,
        String,
        String,
        PathBuf,
        String,
        Vec<String>,
    ) = match args.command {
        CreateCommand::Memory {
            domain,
            topic,
            kind,
            title,
            scope,
            verified_at,
            sources,
            review_source,
            canonical,
        } => {
            validate_name("--topic", &topic)?;
            if review_source.trim().is_empty() {
                bail!(
                    "--review-source is required: confirm a review candidate (or equivalent human confirmation) before creating memory"
                );
            }
            if let Some(verified_at) = &verified_at {
                validate_date("--verified-at", verified_at)?;
            }
            let kind = match kind {
                MemoryKindArg::StableFact => KnowledgeKind::MemoryStableFact,
                MemoryKindArg::Runbook => KnowledgeKind::MemoryRunbook,
            };
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (domain_root, _) = domain_root(root, config, &domain)?;
            let path = memory_path(&domain_root, &topic);
            let relative = relative_display(&domain_root, &path)?;
            ensure_new_file(&path, "memory file")?;
            let header = render_header(
                &HeaderInput {
                    title: title.unwrap_or_else(|| topic.clone()),
                    scope,
                    verified_at: Some(verified_at.unwrap_or_else(today)),
                    sources,
                    canonical,
                    extra: Vec::new(),
                },
                Some(&relative),
            );
            let content = render_skeleton(kind, &header);
            let mut notes = vec![format!("review source: {}", review_source.trim())];
            let content = write_guarded(config, &path, &content, "memory file", &mut notes)?;
            ("memory".to_owned(), domain, relative, path, content, notes)
        }
        CreateCommand::Task {
            domain,
            task,
            title,
            scope,
            verified_at,
            sources,
            goal,
            risk,
            with_batch,
        } => {
            validate_name("--task", &task)?;
            if let Some(verified_at) = &verified_at {
                validate_date("--verified-at", verified_at)?;
            }
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (domain_root, _) = domain_root(root, config, &domain)?;
            let path = task_path(&domain_root, &task);
            let relative = relative_display(&domain_root, &path)?;
            ensure_new_file(&path, "task file")?;
            let extra = risk.map_or_else(Vec::new, |risk| {
                vec![("风险边界".to_owned(), format!("{risk:?}").to_lowercase())]
            });
            let header = render_header(
                &HeaderInput {
                    title: title.unwrap_or_else(|| task.clone()),
                    scope,
                    verified_at: Some(verified_at.unwrap_or_else(today)),
                    sources,
                    canonical: None,
                    extra,
                },
                Some(&relative),
            );
            let mut content = render_skeleton(KnowledgeKind::Task, &header);
            if let Some(goal) = goal.filter(|goal| !goal.trim().is_empty()) {
                content = set_initial_section(&content, "目标", &goal)?;
            }
            let mut notes = vec![format!("created scripts/{task}/")];
            let content = write_guarded(config, &path, &content, "task file", &mut notes)?;
            fs::create_dir_all(task_scripts_dir(&domain_root, &task))
                .with_context(|| format!("create scripts directory for task `{task}`"))?;
            if with_batch {
                let batch = batch_path(&domain_root, &task);
                if !batch.exists() {
                    write_file(
                        &batch,
                        &crate::commands::batch::initial_batch_document(&task),
                    )?;
                    notes.push(format!("created tasks/{task}/batch.md with 批次 1"));
                }
            }
            ("task".to_owned(), domain, relative, path, content, notes)
        }
        CreateCommand::Plan {
            domain,
            scenario,
            title,
            scope,
            verified_at,
            sources,
            goal,
        } => {
            validate_name("--scenario", &scenario)?;
            if let Some(verified_at) = &verified_at {
                validate_date("--verified-at", verified_at)?;
            }
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (domain_root, _) = domain_root(root, config, &domain)?;
            let path = plan_path(&domain_root, &scenario);
            let relative = relative_display(&domain_root, &path)?;
            ensure_new_file(&path, "plan file")?;
            let header = render_header(
                &HeaderInput {
                    title: title.unwrap_or_else(|| scenario.clone()),
                    scope,
                    verified_at: Some(verified_at.unwrap_or_else(today)),
                    sources,
                    canonical: None,
                    extra: Vec::new(),
                },
                Some(&relative),
            );
            let mut content = render_skeleton(KnowledgeKind::Plan, &header);
            if let Some(goal) = goal.filter(|goal| !goal.trim().is_empty()) {
                content = set_initial_section(&content, "目标", &goal)?;
            }
            let mut notes = vec![
                "## 依赖 只允许 L1 与 Ref；plan 不引用 task".to_owned(),
                "高风险计划须填写 回滚/止损 与 风险与授权边界".to_owned(),
            ];
            let content = write_guarded(config, &path, &content, "plan file", &mut notes)?;
            ("plan".to_owned(), domain, relative, path, content, notes)
        }
        CreateCommand::Ref {
            domain,
            name,
            title,
            location,
            verified_at,
            check_items,
            owner,
            canonical,
        } => {
            validate_name("--ref", &name)?;
            if title.trim().is_empty() {
                bail!("--title must not be empty");
            }
            if location.trim().is_empty() {
                bail!("--location must not be empty");
            }
            if let Some(verified_at) = &verified_at {
                validate_date("--verified-at", verified_at)?;
            }
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (domain_root, _) = domain_root(root, config, &domain)?;
            let path = reference_path(&domain_root, &name);
            let relative = relative_display(&domain_root, &path)?;
            ensure_new_file(&path, "reference file")?;
            let header = render_header(
                &HeaderInput {
                    title,
                    scope: None,
                    verified_at: Some(verified_at.unwrap_or_else(today)),
                    sources: Vec::new(),
                    canonical,
                    extra: Vec::new(),
                },
                Some(&relative),
            );
            let mut content = render_skeleton(KnowledgeKind::Reference, &header);
            content =
                set_initial_section(&content, "定位", &format!("- 地址：{}", location.trim()))?;
            if !check_items.is_empty() {
                let body = check_items
                    .iter()
                    .map(|item| format!("- {}", item.trim()))
                    .collect::<Vec<_>>()
                    .join("\n");
                content = set_initial_section(&content, "核验项", &body)?;
            }
            if let Some(owner) = owner.filter(|owner| !owner.trim().is_empty()) {
                content = set_initial_section(
                    &content,
                    "入口与负责人",
                    &format!("- 负责人：{}", owner.trim()),
                )?;
            }
            let mut notes = vec!["Ref 只登记核验入口与时间，不缓存原文".to_owned()];
            let content = write_guarded(config, &path, &content, "reference file", &mut notes)?;
            ("ref".to_owned(), domain, relative, path, content, notes)
        }
    };
    let _ = path;
    let outcome = maybe_rebuild_index(root, config)?;
    let manifest = read_manifest(&root.join(&config.manifest_path))?;
    emit_write_event(
        event_log, "create", &domain, &kind_name, &relative, &content, "create",
    )?;
    emit_command_invocation(
        event_log,
        "create",
        started,
        &manifest,
        Some(domain.clone()),
        Some(1),
    )?;
    let mut notes = notes;
    notes.push(format!(
        "Confirm indexing with `memroute list --domain {domain} --json`."
    ));
    print_output(&WriteOutput {
        action: "created".to_owned(),
        kind: kind_name,
        domain,
        path: relative,
        sections: Vec::new(),
        section_hashes: Vec::new(),
        file_hash: Some(content_hash(&content)),
        index_status: Some(outcome.as_ref().map_or("skipped", |o| o.status).to_owned()),
        notes,
    })
}

/// Replace (or insert) a `- <label>：value` list line in a section body while
/// keeping all other lines of the section.
fn set_list_field(content: &str, section: &str, label: &str, value: &str) -> Result<String> {
    let located = find_fixed_section(content, section)
        .with_context(|| format!("section `{section}` is missing or duplicated"))?;
    let prefix = format!("- {label}：");
    let mut body = crate::section::section_body_without_heading(content, &located.section);
    let new_line = format!("- {label}：{value}");
    if let Some(existing) = body
        .iter_mut()
        .find(|line| line.trim_start().starts_with(&prefix))
    {
        *existing = new_line;
    } else {
        body.push(new_line);
    }
    let replacement = body.join("\n");
    replace_section_body(content, section, &replacement, None)
}

/// Result of applying one update's arguments to a document in memory.
struct UpdateOutcome {
    content: String,
    sections: Vec<String>,
    notes: Vec<String>,
}

type HeaderUpdates = (Option<String>, Vec<(String, String)>);

fn header_updates(
    title: Option<String>,
    scope: Option<String>,
    verified_at: Option<String>,
    sources: &[String],
    canonical: Option<String>,
) -> Result<HeaderUpdates> {
    let mut updates: Vec<(String, String)> = Vec::new();
    if let Some(scope) = scope {
        updates.push(("适用范围".to_owned(), scope));
    }
    if let Some(verified_at) = verified_at {
        validate_date("--verified-at", &verified_at)?;
        updates.push(("最近核验时间".to_owned(), verified_at));
    }
    if !sources.is_empty() {
        updates.push(("权威来源".to_owned(), sources.join(", ")));
    }
    if let Some(canonical) = canonical {
        updates.push(("canonical".to_owned(), canonical));
    }
    if let Some(title) = title {
        if title.trim().is_empty() {
            bail!("--title must not be empty");
        }
        return Ok((Some(title), updates));
    }
    Ok((None, updates))
}

fn set_title(content: &str, title: &str) -> Result<String> {
    let mut lines = content.lines().map(str::to_owned).collect::<Vec<_>>();
    let Some(first) = lines.first_mut() else {
        bail!("document is empty");
    };
    if !first.starts_with("# ") {
        bail!("document has no leading level-one title heading");
    }
    *first = format!("# {}", title.trim());
    let mut out = lines.join("\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

fn apply_section_update(
    kind: KnowledgeKind,
    content: &mut String,
    args: &SectionUpdateArgs,
) -> Result<Option<String>> {
    let Some(section) = args.section.as_deref() else {
        if args.replace
            || args.append
            || args.create_section
            || args.from_file.is_some()
            || args.stdin
        {
            bail!("--replace/--append/--create-section/--from-file/--stdin require --section");
        }
        return Ok(None);
    };
    let section = section.trim();
    // Custom/nested headings are addressable for create and replace. Append
    // stays strict: only the kind's append-only template sections accept it.
    validate_section_name(kind, section, args.create_section || args.replace)?;
    let body = read_body(args)?;
    let updated = match (args.replace, args.append, args.create_section) {
        (true, _, _) => {
            let body = body.context("--replace requires --from-file <path> or --stdin")?;
            replace_section_body(content, section, &body, args.expected_hash.as_deref())?
        }
        (_, true, _) => {
            let body = body.context("--append requires --from-file <path> or --stdin")?;
            if let Some(expected) = args.expected_hash.as_deref() {
                let located = find_fixed_section(content, section)
                    .with_context(|| format!("section `{section}` is missing or duplicated"))?;
                verify_expected_hash(content, &located, Some(expected))?;
            }
            append_to_section_body(kind, content, section, &body)?
        }
        (_, _, true) => {
            let body = body.context("--create-section requires --from-file <path> or --stdin")?;
            add_new_section(content, section, &body)?
        }
        _ => bail!(
            "--section requires one of --replace, --append or --create-section. \
             Append-only sections (已加载知识, 决策记录, Ref 复核记录) take --append; \
             a regular or custom section takes --replace together with --expected-hash \
             (the section body hash from `memroute list --domain <ws> '<path>#<section>' --json`); \
             --create-section adds a new second-level section without a hash"
        ),
    };
    verify_only_section_changed(content, &updated, section)?;
    *content = updated;
    Ok(Some(section.to_owned()))
}

/// Append body text to an append-only section; every non-empty supplied line
/// becomes a list item when it is not already one.
///
/// A nested block (a heading addressed by its ` > ` path) receives the text
/// at the end of its own paragraph instead, so a long section can grow one
/// block at a time without rewriting its siblings.
fn append_to_section_body(
    kind: KnowledgeKind,
    content: &str,
    section: &str,
    body: &str,
) -> Result<String> {
    let entries = body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    if entries.is_empty() {
        bail!("--append body is empty");
    }
    // A nested block (a heading below level two) receives the text at the
    // end of its own paragraph, so a long section can grow one block at a
    // time without rewriting its siblings.
    if let Some(located) = find_any_section(content, section)
        && located.section.level > 2
    {
        return append_to_block(content, section, &entries.join("\n"));
    }
    let mut updated = content.to_owned();
    for entry in entries {
        let line = if entry.starts_with("- ") || entry.starts_with("* ") {
            entry.to_owned()
        } else {
            format!("- {entry}")
        };
        updated = append_to_section(kind, &updated, section, &line)?;
    }
    Ok(updated)
}

/// Append list items to a regular (non-append-only) section, skipping items
/// that are already present. The rest of the document is untouched.
fn append_list_items(content: &str, section: &str, items: &[String]) -> Result<String> {
    let located = find_fixed_section(content, section)
        .with_context(|| format!("section `{section}` is missing or duplicated"))?;
    let mut body = crate::section::section_body_without_heading(content, &located.section);
    let mut changed = false;
    for item in items {
        let item = item.trim();
        if item.is_empty() {
            bail!("--check-item must not be empty");
        }
        let line = if item.starts_with("- ") || item.starts_with("* ") {
            item.to_owned()
        } else {
            format!("- {item}")
        };
        if body.iter().any(|existing| existing.trim() == line) {
            continue;
        }
        body.push(line);
        changed = true;
    }
    if !changed {
        return Ok(content.to_owned());
    }
    let updated = replace_section_body(content, section, &body.join("\n"), None)?;
    verify_only_section_changed(content, &updated, section)?;
    Ok(updated)
}

/// Re-parse the result and confirm the edited section is the only section
/// whose body changed (other sections keep their body hashes). When the
/// target is a newly created section it did not exist before, so only the
/// existing sections are compared.
fn verify_only_section_changed(before: &str, after: &str, section: &str) -> Result<()> {
    let before_sections = section_hashes(before);
    let after_sections = section_hashes(after);
    // Replacing or deleting a nested heading legitimately changes its parent
    // section body; all sections overlapping the target range are expected to
    // change. Everything else must keep its exact body hash.
    let allowed = find_any_section(before, section)
        .map_or_else(std::collections::BTreeSet::new, |located| {
            overlapping_section_keys(before, &located.section)
        });
    for (key, hash) in &before_sections {
        if allowed.contains(key) {
            continue;
        }
        match after_sections.get(key) {
            Some(other) if other == hash => {}
            Some(_) => bail!(
                "update would have changed non-target section `{}`; aborting",
                key.1
            ),
            None => bail!(
                "update would have removed non-target section `{}`; aborting",
                key.1
            ),
        }
    }
    Ok(())
}

fn section_key(section: &policy_kernel::heading::Section) -> (usize, String) {
    (section.level, section.title.clone())
}

fn overlapping_section_keys(
    content: &str,
    target: &policy_kernel::heading::Section,
) -> std::collections::BTreeSet<(usize, String)> {
    let lines = content.lines().collect::<Vec<_>>();
    let end = subtree_end(content, target);
    policy_kernel::heading::markdown_sections(&lines)
        .into_iter()
        .filter(|section| section.line <= end && section.line_end >= target.line)
        .map(|section| section_key(&section))
        .collect()
}

fn section_hashes(content: &str) -> std::collections::BTreeMap<(usize, String), String> {
    let lines = content.lines().collect::<Vec<_>>();
    policy_kernel::heading::markdown_sections(&lines)
        .into_iter()
        .map(|section| {
            let start = section.line.saturating_sub(1).min(lines.len());
            let end = section.line_end.min(lines.len());
            let body = lines[start..end].join("\n").trim_end().to_owned();
            (section_key(&section), content_hash(&body))
        })
        .collect()
}

/// Apply `--add-dep`/`--remove-dep` to the `## 依赖` section.
fn apply_dependency_update(
    kind: KnowledgeKind,
    content: &mut String,
    args: &crate::cli::DependencyUpdateArgs,
    domain_root: &Path,
    notes: &mut Vec<String>,
) -> Result<Option<String>> {
    if args.add_dep.is_empty() && args.remove_dep.is_empty() {
        if !args.purpose.is_empty() || args.pin {
            bail!("--purpose/--pin require --add-dep");
        }
        return Ok(None);
    }
    if args.purpose.len() > 1 && args.purpose.len() != args.add_dep.len() {
        bail!(
            "{} --purpose values given for {} --add-dep targets; pass one purpose per dependency or a single shared value",
            args.purpose.len(),
            args.add_dep.len()
        );
    }
    let mut changed = false;
    for raw in &args.remove_dep {
        let (updated, removed) = remove_dependency(content, raw)?;
        if removed {
            changed = true;
            *content = updated;
        }
    }
    for (index, raw) in args.add_dep.iter().enumerate() {
        let expected = if args.pin {
            Some(pin_hash(domain_root, raw)?)
        } else {
            None
        };
        let purpose = match args.purpose.as_slice() {
            [] => None,
            [single] => Some(single.as_str()),
            many => many.get(index).map(String::as_str),
        };
        let (updated, inserted) = add_dependency(kind, content, raw, purpose, expected.as_deref())?;
        if inserted {
            changed = true;
            *content = updated;
        }
    }
    if changed {
        // Re-parse: the dependency section itself is edited by design; every
        // other section must remain untouched.
        let lines = content.lines().collect::<Vec<_>>();
        if !policy_kernel::heading::markdown_sections(&lines)
            .iter()
            .any(|section| {
                section.level == 2 && section.title == policy_kernel::constants::DEPENDENCY_SECTION
            })
        {
            bail!("dependency update did not produce a `## 依赖` section");
        }
        notes.push(
            "dependency declarations changed; run plan check / audit --fingerprints".to_owned(),
        );
    }
    Ok(changed.then(|| "依赖".to_owned()))
}

/// Compute the current `@sha256:<hex>` of a dependency target's section body.
fn pin_hash(domain_root: &Path, raw: &str) -> Result<String> {
    let target = raw.trim();
    let target = target.split_once(':').map_or(target, |(_, rest)| rest);
    let target = target.split_once('@').map_or(target, |(head, _)| head);
    let resolved = resolve_target(domain_root, target.trim());
    if !resolved.exists || (resolved.heading_requested && !resolved.heading_found) {
        bail!("cannot pin dependency `{raw}`: target does not resolve");
    }
    let body = resolved
        .body
        .context("cannot pin dependency: target has no body")?;
    Ok(content_hash(&body))
}

#[allow(clippy::too_many_lines)]
pub(crate) fn update_command(
    root: &Path,
    config: &Config,
    args: UpdateArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let started = Instant::now();
    let (kind_name, domain, relative, path, mut outcome) = match args.command {
        UpdateCommand::Memory {
            domain,
            topic,
            section,
            title,
            scope,
            verified_at,
            sources,
            canonical,
        } => {
            validate_name("--topic", &topic)?;
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (domain_root, _) = domain_root(root, config, &domain)?;
            let path = memory_path(&domain_root, &topic);
            let relative = relative_display(&domain_root, &path)?;
            let original = read_existing(&path, "memory file")?;
            let kind = memory_kind_of(&original);
            let mut content = original;
            let mut sections = Vec::new();
            let (title, header) = header_updates(title, scope, verified_at, &sources, canonical)?;
            if let Some(title) = title {
                content = set_title(&content, &title)?;
                sections.push("title".to_owned());
            }
            if !header.is_empty() {
                content = crate::template::set_header_metadata(&content, &header);
                sections.push("header".to_owned());
            }
            if let Some(label) = apply_section_update(kind, &mut content, &section)? {
                sections.push(label);
            }
            let outcome = UpdateOutcome {
                content,
                sections,
                notes: Vec::new(),
            };
            ("memory".to_owned(), domain, relative, path, outcome)
        }
        UpdateCommand::Task {
            domain,
            task,
            section,
            dep,
            append_knowledge,
            title,
            scope,
            verified_at,
            sources,
            canonical,
        } => {
            validate_name("--task", &task)?;
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (domain_root, _) = domain_root(root, config, &domain)?;
            let path = task_path(&domain_root, &task);
            let relative = relative_display(&domain_root, &path)?;
            let original = read_existing(&path, "task file")?;
            let mut content = original;
            let mut sections = Vec::new();
            let mut notes = Vec::new();
            let (title, header) = header_updates(title, scope, verified_at, &sources, canonical)?;
            if let Some(title) = title {
                content = set_title(&content, &title)?;
                sections.push("title".to_owned());
            }
            if !header.is_empty() {
                content = crate::template::set_header_metadata(&content, &header);
                sections.push("header".to_owned());
            }
            if let Some(label) = apply_section_update(KnowledgeKind::Task, &mut content, &section)?
            {
                sections.push(label);
            }
            if let Some(label) = apply_dependency_update(
                KnowledgeKind::Task,
                &mut content,
                &dep,
                &domain_root,
                &mut notes,
            )? {
                sections.push(label);
            }
            if !append_knowledge.is_empty() {
                let body = append_knowledge
                    .iter()
                    .map(|line| line.trim().to_owned())
                    .collect::<Vec<_>>()
                    .join("\n");
                content = append_to_section_body(
                    KnowledgeKind::Task,
                    &content,
                    policy_kernel::constants::LOADED_KNOWLEDGE_SECTION,
                    &body,
                )?;
                sections.push(policy_kernel::constants::LOADED_KNOWLEDGE_SECTION.to_owned());
            }
            (
                "task".to_owned(),
                domain,
                relative,
                path,
                UpdateOutcome {
                    content,
                    sections,
                    notes,
                },
            )
        }
        UpdateCommand::Plan {
            domain,
            scenario,
            section,
            dep,
            title,
            scope,
            verified_at,
            sources,
            canonical,
        } => {
            validate_name("--scenario", &scenario)?;
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (domain_root, _) = domain_root(root, config, &domain)?;
            let path = plan_path(&domain_root, &scenario);
            let relative = relative_display(&domain_root, &path)?;
            let original = read_existing(&path, "plan file")?;
            let mut content = original;
            let mut sections = Vec::new();
            let mut notes = Vec::new();
            let (title, header) = header_updates(title, scope, verified_at, &sources, canonical)?;
            if let Some(title) = title {
                content = set_title(&content, &title)?;
                sections.push("title".to_owned());
            }
            if !header.is_empty() {
                content = crate::template::set_header_metadata(&content, &header);
                sections.push("header".to_owned());
            }
            if let Some(label) = apply_section_update(KnowledgeKind::Plan, &mut content, &section)?
            {
                sections.push(label);
            }
            if let Some(label) = apply_dependency_update(
                KnowledgeKind::Plan,
                &mut content,
                &dep,
                &domain_root,
                &mut notes,
            )? {
                sections.push(label);
                let check = check_plan_dependencies(root, config, &domain, &scenario, &content)?;
                notes.push(format!("plan check: {}", check.status));
            }
            (
                "plan".to_owned(),
                domain,
                relative,
                path,
                UpdateOutcome {
                    content,
                    sections,
                    notes,
                },
            )
        }
        UpdateCommand::Ref {
            domain,
            name,
            section,
            location,
            check_items,
            title,
            scope,
            verified_at,
            sources,
            canonical,
        } => {
            validate_name("--ref", &name)?;
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (domain_root, _) = domain_root(root, config, &domain)?;
            let path = reference_path(&domain_root, &name);
            let relative = relative_display(&domain_root, &path)?;
            let original = read_existing(&path, "reference file")?;
            let mut content = original;
            let mut sections = Vec::new();
            let (title, header) = header_updates(title, scope, verified_at, &sources, canonical)?;
            if let Some(title) = title {
                content = set_title(&content, &title)?;
                sections.push("title".to_owned());
            }
            if !header.is_empty() {
                content = crate::template::set_header_metadata(&content, &header);
                sections.push("header".to_owned());
            }
            if let Some(label) =
                apply_section_update(KnowledgeKind::Reference, &mut content, &section)?
            {
                sections.push(label);
            }
            if let Some(location) = location {
                content = set_list_field(&content, "定位", "地址", location.trim())?;
                sections.push("定位".to_owned());
            }
            if !check_items.is_empty() {
                content = append_list_items(&content, "核验项", &check_items)?;
                sections.push("核验项".to_owned());
            }
            let outcome = UpdateOutcome {
                content,
                sections,
                notes: Vec::new(),
            };
            ("ref".to_owned(), domain, relative, path, outcome)
        }
    };
    if outcome.sections.is_empty() {
        bail!("update did nothing: pass --section, --add-dep/--remove-dep, or metadata flags");
    }
    if outcome.content != fs::read_to_string(&path).unwrap_or_default() {
        let previous = fs::read_to_string(&path).unwrap_or_default();
        let mut guard_notes = outcome.notes.clone();
        let content = guard_update_content(config, &previous, &outcome.content, &mut guard_notes)?;
        write_file(&path, &content)?;
        outcome.content = content;
        outcome.notes = guard_notes;
    }
    let index_outcome = maybe_rebuild_index(root, config)?;
    let manifest = read_manifest(&root.join(&config.manifest_path))?;
    emit_write_event(
        event_log,
        "update",
        &domain,
        &kind_name,
        &relative,
        &outcome.content,
        &format!("update:{}", outcome.sections.join(",")),
    )?;
    emit_command_invocation(
        event_log,
        "update",
        started,
        &manifest,
        Some(domain.clone()),
        Some(outcome.sections.len()),
    )?;
    let mut notes = outcome.notes;
    notes.push(
        "Run `memroute impact <domain>/<path> --json` to see affected chunks, and `memroute audit --fingerprints --json` if the section is a dependency target."
            .to_owned(),
    );
    if !outcome.sections.is_empty() {
        notes.push(
            "section_hashes carries the new body hash of each edited section (section_hash); reuse it as --expected-hash for the next --replace. file_hash is the whole-file hash and must not be used as --expected-hash."
                .to_owned(),
        );
    }
    let section_hashes = edited_section_hashes(&outcome.content, &outcome.sections);
    print_output(&WriteOutput {
        action: "updated".to_owned(),
        kind: kind_name,
        domain,
        path: relative,
        sections: outcome.sections,
        section_hashes,
        file_hash: Some(content_hash(&outcome.content)),
        index_status: Some(
            index_outcome
                .as_ref()
                .map_or("skipped", |o| o.status)
                .to_owned(),
        ),
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = "# T\n\n## 事实\n\nx\n\n## 现场\n\nwater\n\n### 子现象\n\ndetail\n";

    #[test]
    fn subsection_replace_keeps_ancestors_and_siblings() {
        let replaced = replace_section_body(DOC, "子现象", "new detail", None).unwrap();
        assert!(replaced.contains("### 子现象\n\nnew detail\n"));
        assert!(replaced.contains("## 事实\n\nx\n"));
        verify_only_section_changed(DOC, &replaced, "子现象").unwrap();
    }

    #[test]
    fn subsection_delete_keeps_parent_and_siblings() {
        let deleted = delete_section(DOC, "子现象").unwrap();
        assert!(!deleted.contains("### 子现象"));
        assert!(deleted.contains("## 现场\n\nwater\n"));
        verify_only_section_changed(DOC, &deleted, "子现象").unwrap();
    }

    #[test]
    fn parent_delete_allows_descendants_to_disappear() {
        let deleted = delete_section(DOC, "现场").unwrap();
        assert!(!deleted.contains("## 现场"));
        assert!(!deleted.contains("### 子现象"));
        verify_only_section_changed(DOC, &deleted, "现场").unwrap();
    }

    #[test]
    fn unrelated_section_change_is_rejected() {
        let mutated = DOC.replace("## 事实\n\nx", "## 事实\n\ny");
        let error = verify_only_section_changed(DOC, &mutated, "子现象").unwrap_err();
        assert!(error.to_string().contains("事实"));
    }

    #[test]
    fn section_update_without_mode_names_both_paths() {
        // Both the append-only path (`已加载知识` → --append) and the regular
        // path (自定义 → --replace + --expected-hash) must be spelled out, with
        // the --create-section escape hatch, so a single retry can succeed.
        let args = SectionUpdateArgs {
            section: Some("已加载知识".to_owned()),
            ..SectionUpdateArgs::default()
        };
        // `已加载知识` is a task (append-only) section; `事实` is fixed but
        // replace-only on a memory file.
        let mut content = DOC.to_owned();
        let error = apply_section_update(KnowledgeKind::Task, &mut content, &args).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("--append"), "{message}");
        assert!(message.contains("--replace"), "{message}");
        assert!(message.contains("--expected-hash"), "{message}");
        assert!(message.contains("--create-section"), "{message}");
        // A regular (non-append-only) section failure names the same paths.
        let args = SectionUpdateArgs {
            section: Some("事实".to_owned()),
            ..SectionUpdateArgs::default()
        };
        let error =
            apply_section_update(KnowledgeKind::MemoryStableFact, &mut DOC.to_owned(), &args)
                .unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("--replace") && message.contains("--expected-hash"),
            "{message}"
        );
    }

    #[test]
    fn nested_block_append_keeps_sibling_blocks_untouched() {
        let doc = "# T\n\n## 事实\n\nalpha\n\n### 约束\n\none\n\n### 依据\n\ntwo\n";
        let updated =
            append_to_section_body(KnowledgeKind::MemoryStableFact, doc, "约束", "- 新的约束")
                .unwrap();
        assert!(updated.contains("### 约束\n\none\n- 新的约束"), "{updated}");
        assert!(updated.contains("### 依据\n\ntwo"), "{updated}");
        assert!(updated.contains("## 事实\n\nalpha"), "{updated}");
    }

    #[test]
    fn nested_block_append_accepts_the_full_heading_path() {
        let doc = "# T\n\n## 事实\n\nalpha\n\n### 约束\n\none\n\n### 依据\n\ntwo\n";
        let updated = append_to_section_body(
            KnowledgeKind::MemoryStableFact,
            doc,
            "T > 事实 > 约束",
            "补充一条约束",
        )
        .unwrap();
        assert!(
            updated.contains("### 约束\n\none\n补充一条约束"),
            "{updated}"
        );
        assert!(updated.contains("### 依据\n\ntwo"), "{updated}");
    }

    #[test]
    fn custom_section_replace_and_delete_round_trip() {
        let missing = replace_section_body(DOC, "现象不存在", "x", None);
        assert!(missing.is_err());
        let custom = "# T\n\n## 自定义\n\nbody\n";
        let replaced = replace_section_body(custom, "自定义", "new", None).unwrap();
        assert!(replaced.contains("## 自定义\n\nnew\n"));
        verify_only_section_changed(custom, &replaced, "自定义").unwrap();
        let deleted = delete_section(custom, "自定义").unwrap();
        assert!(!deleted.contains("## 自定义"));
        verify_only_section_changed(custom, &deleted, "自定义").unwrap();
    }
}

/// A document that references a knowledge target (for delete impact).
#[derive(Debug, Clone, Serialize)]
pub(crate) struct DependentRef {
    domain: String,
    declared_by: String,
    target: String,
    level: String,
    line: usize,
    /// `@sha256` fingerprint when the declaration pins one.
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_sha256: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct DeleteOutput {
    action: String,
    kind: String,
    domain: String,
    path: String,
    dry_run: bool,
    /// Files or sections removed (or planned, with `--dry-run`).
    targets: Vec<String>,
    dependents: Vec<DependentRef>,
    pinned_dependents: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    index_status: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    notes: Vec<String>,
}

/// Scan all indexed domain documents for dependency declarations that point
/// at `target_paths` (relative domain paths).
fn find_dependents(
    root: &Path,
    config: &Config,
    target_paths: &[String],
) -> Result<Vec<DependentRef>> {
    let sources = crate::source::collect_sources(root, config)?;
    let mut dependents = Vec::new();
    for source in sources {
        let Ok(domain) = crate::config::domain_for_path(root, config, &source) else {
            continue;
        };
        let domain_root = root.join(&domain.path);
        let Ok(relative) = relative_path(&domain_root, &source) else {
            continue;
        };
        let Ok(content) = fs::read_to_string(&source) else {
            continue;
        };
        for declaration in parse_declaration_lines(&content) {
            let declaration_path = declaration
                .decl
                .target
                .split_once('#')
                .map_or(declaration.decl.target.as_str(), |(path, _)| path);
            if target_paths.iter().any(|target| target == declaration_path) {
                dependents.push(DependentRef {
                    domain: domain.name.clone(),
                    declared_by: relative.clone(),
                    target: declaration.decl.target.clone(),
                    level: declaration.decl.level.clone(),
                    line: declaration.line,
                    expected_sha256: declaration.decl.expected_sha256.clone(),
                });
            }
        }
    }
    Ok(dependents)
}

/// Refuse a destructive action when pinned dependents exist and `--force` was
/// not given. Returns the number of pinned dependents.
fn enforce_pinned(dependents: &[DependentRef], force: bool) -> Result<usize> {
    let pinned = dependents
        .iter()
        .filter(|dependent| dependent.expected_sha256.is_some())
        .count();
    if pinned > 0 && !force {
        bail!(
            "{pinned} dependency declaration(s) pin this target with @sha256; pass --force to delete anyway"
        );
    }
    Ok(pinned)
}

/// Remove one level-two section from a document and write it back.
fn delete_section_from_file(
    path: &Path,
    content: &str,
    section: &str,
    kind: KnowledgeKind,
) -> Result<String> {
    // Custom and nested headings are deletable; append-only template
    // sections are rejected by the check below.
    validate_section_name(kind, section, true)?;
    if crate::template::is_append_only(section) {
        bail!("section `{section}` is append-only and cannot be deleted");
    }
    let updated = delete_section(content, section)?;
    verify_only_section_changed(content, &updated, section)?;
    write_file(path, &updated)?;
    Ok(updated)
}

#[allow(clippy::too_many_arguments)]
fn print_delete(
    kind: &str,
    domain: &str,
    relative: &str,
    dry_run: bool,
    targets: Vec<String>,
    dependents: Vec<DependentRef>,
    index_status: Option<String>,
    mut notes: Vec<String>,
) -> Result<()> {
    let pinned = dependents
        .iter()
        .filter(|dependent| dependent.expected_sha256.is_some())
        .count();
    if !dependents.is_empty() {
        notes.push(format!(
            "{} dependent declaration(s) will become BROKEN; dependents are not edited automatically",
            dependents.len()
        ));
    }
    if pinned > 0 {
        notes.push(format!(
            "{pinned} dependent(s) pin this target with @sha256; --force is required"
        ));
    }
    print_output(&DeleteOutput {
        action: if dry_run { "would_delete" } else { "deleted" }.to_owned(),
        kind: kind.to_owned(),
        domain: domain.to_owned(),
        path: relative.to_owned(),
        dry_run,
        targets,
        dependents,
        pinned_dependents: pinned,
        index_status,
        notes,
    })
}

/// Rebuild the index, emit the content-free event, and report the deletion.
#[allow(clippy::too_many_arguments)]
fn finish_delete(
    root: &Path,
    config: &Config,
    event_log: Option<&EventLog>,
    started: Instant,
    kind: &str,
    domain: &str,
    relative: &str,
    targets: Vec<String>,
    dependents: Vec<DependentRef>,
    pinned: usize,
    mut notes: Vec<String>,
) -> Result<()> {
    let index_outcome = maybe_rebuild_index(root, config)?;
    let manifest = read_manifest(&root.join(&config.manifest_path))?;
    emit_write_event(event_log, "delete", domain, kind, relative, "", "delete")?;
    emit_command_invocation(
        event_log,
        "delete",
        started,
        &manifest,
        Some(domain.to_owned()),
        Some(targets.len()),
    )?;
    if !dependents.is_empty() {
        notes.push(format!(
            "{} dependent declaration(s) are now BROKEN; run plan check / audit --fingerprints and update dependents manually",
            dependents.len()
        ));
    }
    print_output(&DeleteOutput {
        action: "deleted".to_owned(),
        kind: kind.to_owned(),
        domain: domain.to_owned(),
        path: relative.to_owned(),
        dry_run: false,
        targets,
        dependents,
        pinned_dependents: pinned,
        index_status: Some(
            index_outcome
                .as_ref()
                .map_or("skipped", |o| o.status)
                .to_owned(),
        ),
        notes,
    })
}

#[allow(clippy::too_many_lines)]
pub(crate) fn delete_command(
    root: &Path,
    config: &Config,
    args: DeleteArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let started = Instant::now();
    match args.command {
        DeleteCommand::Memory {
            domain,
            topic,
            section,
            dry_run,
            yes,
            force,
        } => {
            validate_name("--topic", &topic)?;
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (domain_root, _) = domain_root(root, config, &domain)?;
            let path = memory_path(&domain_root, &topic);
            let relative = relative_display(&domain_root, &path)?;
            let content = read_existing(&path, "memory file")?;
            let kind = memory_kind_of(&content);
            let mut dependents = find_dependents(root, config, std::slice::from_ref(&relative))?;
            if let Some(section) = section.as_deref() {
                // Any existing heading (fixed or custom, level two or deeper) is
                // deletable unless it is an append-only template section.
                validate_section_name(kind, section, true)?;
                if crate::template::is_append_only(section) {
                    bail!("section `{section}` is append-only and cannot be deleted");
                }
                // Resolve now so `--dry-run` reports the same ambiguity or
                // missing-section error as the real execution.
                crate::section::require_section(&content, section)?;
                let title_part = match section.split_once('@') {
                    Some((title, suffix)) if suffix.trim().parse::<usize>().is_ok() => title.trim(),
                    _ => section,
                };
                let exact = format!("{relative}#{title_part}");
                dependents.retain(|dependent| {
                    dependent.target == exact
                        || (!dependent.target.contains('#') && dependent.target == relative)
                });
            }
            let targets = vec![section.as_deref().map_or_else(
                || relative.clone(),
                |section| format!("{relative}#{section}"),
            )];
            if dry_run {
                return print_delete(
                    "memory",
                    &domain,
                    &relative,
                    true,
                    targets,
                    dependents,
                    None,
                    Vec::new(),
                );
            }
            if !yes {
                bail!("delete requires --yes (use --dry-run to inspect dependents first)");
            }
            let pinned = enforce_pinned(&dependents, force)?;
            if let Some(section) = section.as_deref() {
                delete_section_from_file(&path, &content, section, kind)?;
            } else {
                fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
            }
            finish_delete(
                root,
                config,
                event_log,
                started,
                "memory",
                &domain,
                &relative,
                targets,
                dependents,
                pinned,
                Vec::new(),
            )
        }
        DeleteCommand::Task {
            domain,
            task,
            dry_run,
            yes,
            force,
            with_batch,
            with_scripts,
        } => {
            validate_name("--task", &task)?;
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (domain_root, _) = domain_root(root, config, &domain)?;
            let path = task_path(&domain_root, &task);
            let relative = relative_display(&domain_root, &path)?;
            let batch = batch_path(&domain_root, &task);
            let scripts = task_scripts_dir(&domain_root, &task);
            let has_task_file = path.is_file();
            let has_batch = with_batch && batch.is_file();
            let has_scripts = with_scripts && scripts.is_dir();
            if !has_task_file && !has_batch && !has_scripts {
                read_existing(&path, "task file")?;
            }
            let mut target_paths = Vec::new();
            if has_task_file {
                target_paths.push(relative.clone());
            }
            if has_batch {
                target_paths.push(relative_display(&domain_root, &batch)?);
            }
            if has_scripts {
                target_paths.push(relative_display(&domain_root, &scripts)?);
            }
            let dependents = if has_task_file {
                find_dependents(root, config, std::slice::from_ref(&relative))?
            } else {
                Vec::new()
            };
            if dry_run {
                return print_delete(
                    "task",
                    &domain,
                    &relative,
                    true,
                    target_paths,
                    dependents,
                    None,
                    Vec::new(),
                );
            }
            if !yes {
                bail!("delete requires --yes (use --dry-run to inspect dependents first)");
            }
            let pinned = enforce_pinned(&dependents, force)?;
            let mut targets = Vec::new();
            if has_task_file {
                fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
                targets.push(relative.clone());
            }
            if has_batch {
                fs::remove_file(&batch).with_context(|| format!("remove {}", batch.display()))?;
                targets.push(relative_display(&domain_root, &batch)?);
            }
            if has_scripts {
                fs::remove_dir_all(&scripts)
                    .with_context(|| format!("remove {}", scripts.display()))?;
                targets.push(relative_display(&domain_root, &scripts)?);
            }
            if let Some(dir) = path.parent() {
                let _ = fs::remove_dir(dir);
            }
            finish_delete(
                root,
                config,
                event_log,
                started,
                "task",
                &domain,
                &relative,
                targets,
                dependents,
                pinned,
                Vec::new(),
            )
        }
        DeleteCommand::Plan {
            domain,
            scenario,
            dry_run,
            yes,
            force,
        } => {
            validate_name("--scenario", &scenario)?;
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (domain_root, _) = domain_root(root, config, &domain)?;
            let path = plan_path(&domain_root, &scenario);
            let relative = relative_display(&domain_root, &path)?;
            read_existing(&path, "plan file")?;
            let dependents = find_dependents(root, config, std::slice::from_ref(&relative))?;
            if dry_run {
                let has_state =
                    crate::commands::plan::load_plan_state(root, &domain, &scenario).is_some();
                let notes = vec![if has_state {
                    "plan-state snapshot will be removed".to_owned()
                } else {
                    "no plan-state snapshot".to_owned()
                }];
                return print_delete(
                    "plan",
                    &domain,
                    &relative,
                    true,
                    vec![relative.clone()],
                    dependents,
                    None,
                    notes,
                );
            }
            if !yes {
                bail!("delete requires --yes (use --dry-run to inspect dependents first)");
            }
            let pinned = enforce_pinned(&dependents, force)?;
            fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
            if let Some(parent) = path.parent() {
                let _ = fs::remove_dir(parent);
            }
            delete_plan_state(root, &domain, &scenario)?;
            finish_delete(
                root,
                config,
                event_log,
                started,
                "plan",
                &domain,
                &relative,
                vec![relative.clone()],
                dependents,
                pinned,
                Vec::new(),
            )
        }
        DeleteCommand::Ref {
            domain,
            name,
            dry_run,
            yes,
            force,
        } => {
            validate_name("--ref", &name)?;
            let domain = resolve_domain(root, config, &domain)?.name.clone();
            let (domain_root, _) = domain_root(root, config, &domain)?;
            let path = reference_path(&domain_root, &name);
            let relative = relative_display(&domain_root, &path)?;
            read_existing(&path, "reference file")?;
            let dependents = find_dependents(root, config, std::slice::from_ref(&relative))?;
            if dry_run {
                return print_delete(
                    "ref",
                    &domain,
                    &relative,
                    true,
                    vec![relative.clone()],
                    dependents,
                    None,
                    Vec::new(),
                );
            }
            if !yes {
                bail!("delete requires --yes (use --dry-run to inspect dependents first)");
            }
            let pinned = enforce_pinned(&dependents, force)?;
            fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
            finish_delete(
                root,
                config,
                event_log,
                started,
                "ref",
                &domain,
                &relative,
                vec![relative.clone()],
                dependents,
                pinned,
                Vec::new(),
            )
        }
    }
}
