//! Fixed file templates and path rules for knowledge files managed by
//! `create` / `update` / `delete` / `batch`.
//!
//! Section names are a machine-readable contract: they are defined once in
//! [`policy_kernel::constants`] and the writers here render the same headers
//! the indexer and dependency resolver expect.

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
};

use anyhow::{Result, bail};
use policy_kernel::constants::{
    BATCH_FILE, DEPENDENCY_SECTION, LOADED_KNOWLEDGE_SECTION, MEMORY_DIR, MEMORY_RUNBOOK_SECTIONS,
    MEMORY_STABLE_FACT_SECTIONS, PLAN_FILE, PLAN_SECTIONS, PLANS_DIR, REFERENCE_DIR,
    REFERENCE_SECTIONS, TASK_FILE, TASK_SECTIONS, TASKS_DIR,
};

/// Knowledge file kinds managed by the write commands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum KnowledgeKind {
    /// `memory/<topic>.md` with kind `stable_fact`.
    MemoryStableFact,
    /// `memory/<topic>.md` with kind `runbook`.
    MemoryRunbook,
    /// `tasks/<task>/task.md`.
    Task,
    /// `plans/<scenario>/plan.md`.
    Plan,
    /// `reference/<ref>.md`.
    Reference,
}

impl KnowledgeKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::MemoryStableFact | Self::MemoryRunbook => "memory",
            Self::Task => "task",
            Self::Plan => "plan",
            Self::Reference => "ref",
        }
    }
}

/// Validate a single path segment used as a file or directory stem.
///
/// Segments must be non-empty, free of path separators, whitespace-only
/// leading/trailing characters and `.`/`..`, and must not contain control
/// characters. Characters that break Markdown headings (`#`, `\`, `|`) are
/// rejected so the name can be written into a heading and a dependency line.
pub(crate) fn validate_name(kind: &str, value: &str) -> Result<()> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed != value {
        bail!("{kind} must not be empty or carry leading/trailing whitespace");
    }
    if trimmed == "." || trimmed == ".." {
        bail!("{kind} must not be `.` or `..`");
    }
    if trimmed
        .chars()
        .any(|character| matches!(character, '/' | '\\' | '#' | '|' | '\n' | '\r' | '\t'))
    {
        bail!("{kind} must not contain path separators, `#`, `|` or control characters");
    }
    Ok(())
}

pub(crate) fn memory_path(domain_root: &Path, topic: &str) -> PathBuf {
    domain_root.join(MEMORY_DIR).join(format!("{topic}.md"))
}

pub(crate) fn task_path(domain_root: &Path, task: &str) -> PathBuf {
    domain_root.join(TASKS_DIR).join(task).join(TASK_FILE)
}

pub(crate) fn batch_path(domain_root: &Path, task: &str) -> PathBuf {
    domain_root.join(TASKS_DIR).join(task).join(BATCH_FILE)
}

pub(crate) fn task_scripts_dir(domain_root: &Path, task: &str) -> PathBuf {
    domain_root.join("scripts").join(task)
}

pub(crate) fn plan_path(domain_root: &Path, scenario: &str) -> PathBuf {
    domain_root.join(PLANS_DIR).join(scenario).join(PLAN_FILE)
}

pub(crate) fn reference_path(domain_root: &Path, name: &str) -> PathBuf {
    domain_root.join(REFERENCE_DIR).join(format!("{name}.md"))
}

/// Sections a file of this kind is allowed to expose to `update --section`.
pub(crate) const fn allowed_sections(kind: KnowledgeKind) -> &'static [&'static str] {
    match kind {
        KnowledgeKind::MemoryStableFact => MEMORY_STABLE_FACT_SECTIONS,
        KnowledgeKind::MemoryRunbook => MEMORY_RUNBOOK_SECTIONS,
        KnowledgeKind::Task => TASK_SECTIONS,
        KnowledgeKind::Plan => PLAN_SECTIONS,
        KnowledgeKind::Reference => REFERENCE_SECTIONS,
    }
}

/// Guess the memory kind from an existing file so `update`/`delete` do not
/// need the caller to repeat `--kind`.
pub(crate) fn memory_kind_of(content: &str) -> KnowledgeKind {
    if content.contains("## 操作步骤") {
        KnowledgeKind::MemoryRunbook
    } else {
        KnowledgeKind::MemoryStableFact
    }
}

/// Values rendered in the shared metadata header block.
#[derive(Clone, Debug, Default)]
pub(crate) struct HeaderInput {
    pub(crate) title: String,
    pub(crate) scope: Option<String>,
    pub(crate) verified_at: Option<String>,
    pub(crate) sources: Vec<String>,
    pub(crate) canonical: Option<String>,
    /// Extra `> key：value` lines (e.g. `风险边界`).
    pub(crate) extra: Vec<(String, String)>,
}

/// Render the shared leading metadata block. `canonical` defaults to the
/// document's own relative path.
pub(crate) fn render_header(input: &HeaderInput, default_canonical: Option<&str>) -> String {
    let mut out = format!("# {}\n\n", input.title.trim());
    if let Some(scope) = input
        .scope
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        // Tolerate callers that include the rendered key themselves; the
        // header always renders `> 适用范围：<value>`.
        let scope = scope.trim();
        let scope = scope
            .strip_prefix("适用范围：")
            .or_else(|| scope.strip_prefix("适用范围:"))
            .unwrap_or(scope);
        let _ = writeln!(out, "> 适用范围：{scope}");
    }
    if let Some(verified_at) = input
        .verified_at
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        let _ = writeln!(out, "> 最近核验时间：{}", verified_at.trim());
    }
    if !input.sources.is_empty() {
        let _ = writeln!(out, "> 权威来源：{}", input.sources.join(", "));
    }
    let canonical = input
        .canonical
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .or(default_canonical);
    if let Some(canonical) = canonical {
        let _ = writeln!(out, "> canonical：{}", canonical.trim());
    }
    for (key, value) in &input.extra {
        if !value.trim().is_empty() {
            let _ = writeln!(out, "> {key}：{}", value.trim());
        }
    }
    out
}

/// Fixed section titles for each kind that only lists nodes and is never empty
/// (the `## 依赖` section is omitted until a dependency is added).
pub(crate) const fn skeleton_sections(kind: KnowledgeKind) -> &'static [&'static str] {
    // `## 依赖` is omitted from the skeleton and only appears when the first
    // dependency is added, so it is sliced off the front of task/plan lists.
    match kind {
        KnowledgeKind::MemoryStableFact => MEMORY_STABLE_FACT_SECTIONS,
        KnowledgeKind::MemoryRunbook => MEMORY_RUNBOOK_SECTIONS,
        KnowledgeKind::Task => &[
            "目标",
            "任务拆解",
            policy_kernel::constants::LOADED_KNOWLEDGE_SECTION,
        ],
        KnowledgeKind::Plan => &[
            "目标",
            "前置条件",
            "步骤",
            "验收标准",
            "回滚/止损",
            "风险与授权边界",
            "Ref 复核记录",
        ],
        KnowledgeKind::Reference => REFERENCE_SECTIONS,
    }
}

/// Render a document skeleton: the common header block, the fixed sections of
/// the kind, and the standard placeholder body for fixed fields that must
/// stay non-empty (`## 依赖` is omitted until a dependency is added).
pub(crate) fn render_skeleton(kind: KnowledgeKind, header: &str) -> String {
    let mut out = header.trim_end().to_owned();
    for name in skeleton_sections(kind) {
        let _ = write!(out, "\n\n## {name}");
        if let Some(placeholder) = placeholder_body(kind, name) {
            let _ = write!(out, "\n\n{placeholder}");
        }
    }
    out.push('\n');
    out
}

/// Standard placeholder body of a fixed field that must not be empty.
fn placeholder_body(kind: KnowledgeKind, section: &str) -> Option<&'static str> {
    let _ = kind;
    match section {
        DEPENDENCY_SECTION => None,
        "约束" | "核验项" | "入口与负责人" => Some("- 无"),
        "回滚/止损" => Some("- 无（低风险）"),
        "风险与授权边界" => Some("- 无额外授权边界"),
        _ => None,
    }
}

/// Ensure the document has a `## 依赖` section and append one declaration
/// line to it. Returns the new content and whether the line was inserted
/// (`false` when an identical line already exists).
pub(crate) fn add_dependency_line(content: &str, line: &str) -> (String, bool) {
    let lines = content.lines().collect::<Vec<_>>();
    let sections = policy_kernel::heading::markdown_sections(&lines);
    let existing = sections
        .iter()
        .find(|section| section.level == 2 && section.title == DEPENDENCY_SECTION);
    if let Some(section) = existing {
        let body = lines
            [section.line.saturating_sub(1).min(lines.len())..section.line_end.min(lines.len())]
            .join("\n");
        if body_contains_line(&body, line) {
            return (content.to_owned(), false);
        }
        let mut out = lines
            .iter()
            .map(|line| (*line).to_owned())
            .collect::<Vec<_>>();
        // Insert after the last non-blank line of the section.
        let mut insert_at = section.line_end;
        while insert_at > section.line && lines[insert_at - 1].trim().is_empty() {
            insert_at -= 1;
        }
        out.insert(insert_at, line.to_owned());
        return (join_lines(&out), true);
    }
    // Insert a new section before the first second-level section, or at the
    // end when none exists.
    let mut insert_at = sections
        .iter()
        .find(|section| section.level == 2)
        .map_or(lines.len(), |section| section.line - 1);
    let mut out = lines
        .iter()
        .map(|line| (*line).to_owned())
        .collect::<Vec<_>>();
    // The block already opens with a blank line, so trim trailing blank lines
    // from the preceding header block to avoid a double blank line.
    while insert_at > 0 && out[insert_at - 1].trim().is_empty() {
        out.remove(insert_at - 1);
        insert_at -= 1;
    }
    let block = vec![
        String::new(),
        format!("## {DEPENDENCY_SECTION}"),
        String::new(),
        line.to_owned(),
        String::new(),
    ];
    for (offset, item) in block.into_iter().enumerate() {
        out.insert(insert_at + offset, item);
    }
    (join_lines(&out), true)
}

/// Remove the line at a one-based line number.
pub(crate) fn remove_line(content: &str, line: usize) -> String {
    let mut out = content
        .lines()
        .enumerate()
        .filter(|(index, _)| index + 1 != line)
        .map(|(_, text)| text.to_owned())
        .collect::<Vec<_>>();
    while out.last().is_some_and(|last| last.trim().is_empty()) {
        out.pop();
    }
    join_lines(&out)
}

/// Replace the inclusive one-based line range `start..=end`.
pub(crate) fn replace_lines(content: &str, start: usize, end: usize, replacement: &str) -> String {
    let lines = content.lines().collect::<Vec<_>>();
    let mut out = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let number = index + 1;
        if number < start {
            out.push((*line).to_owned());
        } else if number == start {
            // `split('\n')` keeps a trailing empty segment, so a replacement
            // ending in `\n` yields an explicit blank line before the next
            // line (which may be the next heading).
            if !replacement.is_empty() {
                for new_line in replacement.split('\n') {
                    out.push(new_line.to_owned());
                }
            }
        } else if number > end {
            out.push((*line).to_owned());
        }
    }
    join_lines(&out)
}

fn join_lines(lines: &[String]) -> String {
    let mut out = lines.join("\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Sections that only accept appends.
pub(crate) fn is_append_only(section: &str) -> bool {
    policy_kernel::constants::APPEND_ONLY_SECTIONS.contains(&section)
        || section == LOADED_KNOWLEDGE_SECTION
}

/// Allowed dependency levels for a kind: `L2` is only valid for tasks (plan
/// chapters referenced on demand); plans accept `L1` and `Ref` only.
pub(crate) fn validate_dependency_level(kind: KnowledgeKind, level: &str) -> Result<()> {
    let level = level.trim();
    let allowed = match kind {
        KnowledgeKind::Plan | KnowledgeKind::MemoryStableFact | KnowledgeKind::MemoryRunbook => {
            matches!(level, "L1" | "Ref")
        }
        KnowledgeKind::Task => matches!(level, "L1" | "L2" | "Ref"),
        KnowledgeKind::Reference => false,
    };
    if !allowed {
        bail!(
            "dependency level `{level}` is not allowed in a {} file",
            kind.as_str()
        );
    }
    Ok(())
}

/// Update (or insert) `> key：value` metadata lines in the leading header
/// block. Existing keys are replaced in place; new keys are appended after the
/// last header line (the last non-blank line before the first heading of level
/// two, or the leading block when the document has no level-two heading).
pub(crate) fn set_header_metadata(content: &str, updates: &[(String, String)]) -> String {
    let mut lines = content.lines().map(str::to_owned).collect::<Vec<_>>();
    let sections = policy_kernel::heading::markdown_sections(
        &lines.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    // Header block ends at the line before the first level-2 heading.
    let header_end = sections
        .iter()
        .find(|section| section.level == 2)
        .map_or(lines.len(), |section| section.line.saturating_sub(2));
    for (key, value) in updates {
        if value.trim().is_empty() {
            continue;
        }
        // 与 render_header 对齐：容忍调用方自带 `适用范围：` 前缀。
        let value = if key == "适用范围" {
            value
                .trim()
                .strip_prefix("适用范围：")
                .or_else(|| value.trim().strip_prefix("适用范围:"))
                .unwrap_or_else(|| value.trim())
        } else {
            value.trim()
        };
        let prefix = format!("> {key}：");
        let rendered = format!("> {key}：{value}");
        if let Some(index) = lines[..header_end]
            .iter()
            .position(|line| line.trim_start().starts_with(&prefix))
        {
            lines[index] = rendered;
        } else {
            // Insert after the last non-blank line of the header block.
            let mut insert_at = header_end.min(lines.len());
            while insert_at > 0 && lines[insert_at - 1].trim().is_empty() {
                insert_at -= 1;
            }
            lines.insert(insert_at, rendered);
        }
    }
    let mut out = lines.join("\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Whether a section body already contains the exact line.
pub(crate) fn body_contains_line(body: &str, line: &str) -> bool {
    body.lines().any(|existing| existing.trim() == line.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header_with_scope(scope: &str) -> String {
        let input = HeaderInput {
            title: "T".to_owned(),
            scope: Some(scope.to_owned()),
            ..HeaderInput::default()
        };
        render_header(&input, None)
    }

    #[test]
    fn render_header_strips_fullwidth_scope_prefix() {
        let header = header_with_scope("适用范围：demo");
        assert!(header.contains("> 适用范围：demo"));
        assert!(!header.contains("适用范围：适用范围："));
    }

    #[test]
    fn render_header_strips_halfwidth_scope_prefix() {
        let header = header_with_scope("适用范围:demo");
        assert!(header.contains("> 适用范围：demo"));
        assert!(!header.contains("适用范围：适用范围"));
    }

    #[test]
    fn render_header_keeps_bare_scope() {
        let header = header_with_scope("  demo  ");
        assert!(header.contains("> 适用范围：demo"));
    }

    #[test]
    fn set_header_metadata_strips_scope_prefix_on_update() {
        let content = "# T\n\n> 适用范围：old\n\n## 事实\n\n- x\n";
        let updated = set_header_metadata(
            content,
            &[("适用范围".to_owned(), "适用范围：new".to_owned())],
        );
        assert!(updated.contains("> 适用范围：new"));
        assert!(!updated.contains("适用范围：适用范围："));
        assert!(!updated.contains("> 适用范围：old"));
    }
}
