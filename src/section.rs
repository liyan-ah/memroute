//! Section-level text editing used by `create` / `update` / `delete`.
//!
//! Sections are located with [`policy_kernel::heading::markdown_sections`]
//! (the same line ranges the indexer chunks on); no table of contents is
//! stored or inserted into user files.

use std::fmt::Write as _;

use anyhow::{Result, bail};
use policy_kernel::heading::{Section, markdown_sections};

use crate::{
    dependency::{render_declaration_line, split_hash_suffix},
    template::{
        KnowledgeKind, add_dependency_line, allowed_sections, body_contains_line, is_append_only,
        remove_line, replace_lines, validate_dependency_level,
    },
    util::content_hash,
};

/// A located section with its one-based inclusive line range.
#[derive(Clone, Debug)]
pub(crate) struct LocatedSection {
    pub(crate) section: Section,
}

impl LocatedSection {
    /// Content hash of the section body (heading line through the line before
    /// the next heading), matching what dependency resolution computes.
    pub(crate) fn body_hash(&self, content: &str) -> String {
        content_hash(&section_body(content, &self.section))
    }
}

fn line_slice(content: &str) -> Vec<&str> {
    content.lines().collect()
}

/// Body of a section: from the heading line up to the line before the next
/// heading of any level (or the end of the document), without a trailing
/// newline. Mirrors the chunk and dependency body boundaries.
pub(crate) fn section_body(content: &str, section: &Section) -> String {
    let lines = line_slice(content);
    let start = section.line.saturating_sub(1).min(lines.len());
    let end = section.line_end.min(lines.len());
    lines[start..end].join("\n").trim_end().to_owned()
}

/// Body lines of a section after its heading line, without trailing blanks.
pub(crate) fn section_body_without_heading(content: &str, section: &Section) -> Vec<String> {
    let lines = line_slice(content);
    let start = section.line.min(lines.len());
    let end = section.line_end.min(lines.len());
    let mut body = lines[start..end]
        .iter()
        .map(|line| (*line).to_owned())
        .collect::<Vec<_>>();
    while body.last().is_some_and(|last| last.trim().is_empty()) {
        body.pop();
    }
    body
}

/// Locate the unique level-two section with the exact title.
pub(crate) fn find_fixed_section(content: &str, title: &str) -> Option<LocatedSection> {
    let lines = line_slice(content);
    let matches = markdown_sections(&lines)
        .into_iter()
        .filter(|section| section.level == 2 && section.title == title)
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [only] => Some(LocatedSection {
            section: only.clone(),
        }),
        _ => None,
    }
}

/// Locate the unique section for an edit operation at any heading level,
/// matching either the exact heading title or a full ` > ` heading path.
/// Returns `None` when no unique section matches (including ambiguity).
pub(crate) fn find_any_section(content: &str, selector: &str) -> Option<LocatedSection> {
    let lines = line_slice(content);
    let sections = markdown_sections(&lines);
    policy_kernel::heading::find_section(&sections, selector)
        .ok()
        .map(|section| LocatedSection {
            section: section.clone(),
        })
}

pub(crate) fn require_section(content: &str, title: &str) -> Result<LocatedSection> {
    let lines = line_slice(content);
    let sections = markdown_sections(&lines);
    let section = policy_kernel::heading::find_section(&sections, title).map_err(|error| {
        anyhow::Error::new(
            crate::error::MemrouteError::new(error.code, error.message)
                .with_available(error.available)
                .with_fix_hint("use the full heading path `父 > 子` or a `title@<line>` suffix"),
        )
    })?;
    Ok(LocatedSection {
        section: section.clone(),
    })
}

/// Validate a `--section` selector.
///
/// Fixed template sections are always accepted. Custom headings are accepted
/// when `allow_custom` is set (`--create-section`, `--replace`, and `delete`);
/// `--append` keeps the stricter rule because appendable sections are defined
/// by the kind's template.
pub(crate) fn validate_section_name(
    kind: KnowledgeKind,
    section: &str,
    allow_custom: bool,
) -> Result<()> {
    let section = section.trim();
    if section.is_empty() {
        bail!("--section must not be empty");
    }
    if section.contains('#') || section.contains('\n') {
        bail!("--section must be a single heading text without `#`");
    }
    if allowed_sections(kind).contains(&section) || allow_custom {
        return Ok(());
    }
    bail!(
        "section `{section}` is not a fixed section of a {} file, so `--append` is rejected; \
         fixed sections: {}. `--append` only accepts the kind's append-only template sections. \
         For a custom or nested heading use `--replace` (read its current body hash with \
         `memroute list --domain <ws> '<path>#<section>' --json`) or `--create-section`.",
        kind.as_str(),
        allowed_sections(kind).join(", ")
    );
}

/// Append one line to an append-only section. Returns the new content.
pub(crate) fn append_to_section(
    kind: KnowledgeKind,
    content: &str,
    section_title: &str,
    line: &str,
) -> Result<String> {
    validate_section_name(kind, section_title, false)?;
    if !is_append_only(section_title) {
        bail!("section `{section_title}` is not append-only; use --replace with --expected-hash");
    }
    let located = require_section(content, section_title)?;
    if body_contains_line(&section_body(content, &located.section), line) {
        return Ok(content.to_owned());
    }
    let heading = section_heading_line(content, &located.section);
    let body = section_body_without_heading(content, &located.section);
    // Drop the blank separator line after the heading so the rebuilt block has
    // exactly one blank line between the heading and the first body line.
    let body_lines = body
        .iter()
        .skip_while(|text| text.trim().is_empty())
        .cloned()
        .collect::<Vec<_>>();
    let new_body = if body_lines.is_empty() {
        format!("{heading}\n\n{}\n", line.trim_end())
    } else {
        format!(
            "{heading}\n\n{}\n{}\n",
            body_lines.join("\n").trim_end(),
            line.trim_end()
        )
    };
    let updated = replace_lines(
        content,
        located.section.line,
        located.section.line_end,
        &new_body,
    );
    Ok(ensure_trailing_newline(updated))
}

fn section_heading_line(content: &str, section: &Section) -> String {
    content
        .lines()
        .nth(section.line.saturating_sub(1))
        .unwrap_or_default()
        .trim_end()
        .to_owned()
}

/// Replace the body of a section, keeping the heading line. `expected_hash`
/// must match the current section `content_hash`. Returns the new content.
pub(crate) fn replace_section_body(
    content: &str,
    section_title: &str,
    replacement: &str,
    expected_hash: Option<&str>,
) -> Result<String> {
    let located = require_section(content, section_title)?;
    if is_append_only(section_title) {
        bail!("section `{section_title}` is append-only; use --append instead of --replace");
    }
    verify_expected_hash(content, &located, expected_hash)?;
    let heading = section_heading_line(content, &located.section);
    let trimmed = replacement.trim();
    reject_leading_heading(trimmed, located.section.level, section_title)?;
    let new_block = if trimmed.is_empty() {
        heading
    } else {
        // Keep one blank line between the body and the next heading.
        format!("{heading}\n\n{trimmed}\n")
    };
    // A body that opens deeper subsections replaces the whole subtree (the
    // supplied subsections stand in for the existing ones). Plain body text
    // stops at the next heading so sibling subsections stay untouched.
    let end = if contains_deeper_heading(trimmed, located.section.level) {
        subtree_end(content, &located.section)
    } else {
        located.section.line_end
    };
    let updated = replace_lines(content, located.section.line, end, &new_block);
    Ok(ensure_trailing_newline(updated))
}

/// ATX heading level (1..=6) of a line, or `None` for body text.
fn heading_level(line: &str) -> Option<usize> {
    let trimmed = line.trim_start();
    let hashes = trimmed
        .chars()
        .take_while(|character| *character == '#')
        .count();
    if hashes == 0 || hashes > 6 || trimmed.chars().nth(hashes) != Some(' ') {
        return None;
    }
    Some(hashes)
}

/// Whether the replacement opens deeper subsections than `level`. Such a
/// replacement rebuilds the whole target subtree: the supplied subsections are
/// meant to replace the existing ones, not to be merged into a body that stops
/// at the first nested heading.
fn contains_deeper_heading(replacement: &str, level: usize) -> bool {
    replacement
        .lines()
        .any(|line| heading_level(line).is_some_and(|hashes| hashes > level))
}

/// Reject a replacement whose first non-empty line is an ATX heading at or
/// above the section level; such input silently produces duplicate headings
/// that later make every section operation ambiguous.
fn reject_leading_heading(
    replacement: &str,
    section_level: usize,
    section_title: &str,
) -> Result<()> {
    let Some(first) = replacement.lines().find(|line| !line.trim().is_empty()) else {
        return Ok(());
    };
    let Some(hashes) = heading_level(first) else {
        return Ok(());
    };
    if hashes <= section_level {
        let title = first.trim_start()[hashes..].trim();
        bail!(
            "replacement body must not start with a level-{hashes} heading (`{title}`); \
             `--replace` keeps the `## {section_title}` heading and replaces only the body. \
             Remove the leading heading line and retry."
        );
    }
    Ok(())
}

/// Render a replacement body for a fixed section from plain text: each
/// non-empty line is kept verbatim; nothing is reformatted.
pub(crate) fn normalize_replacement(text: &str) -> String {
    text.trim_end().to_owned()
}

/// Verify an optional `--expected-hash` against the current body hash.
pub(crate) fn verify_expected_hash(
    content: &str,
    located: &LocatedSection,
    expected_hash: Option<&str>,
) -> Result<()> {
    let Some(expected) = expected_hash else {
        return Ok(());
    };
    let current = located.body_hash(content);
    let expected = normalize_hash(expected);
    if current == expected {
        return Ok(());
    }
    bail!(
        "content hash mismatch for section `{}`: expected {}, current {}. \
         The section changed since the hash was read; retry with `--expected-hash {}` \
         (get the current hash from `memroute list --domain <ws> '<path>#<section>' --json`).",
        located.section.title,
        expected,
        current,
        current
    );
}

/// Accept `sha256:<hex>` or a bare hex digest and normalize to `sha256:<hex>`.
pub(crate) fn normalize_hash(value: &str) -> String {
    let value = value.trim().trim_matches('`');
    if value.starts_with("sha256:") {
        value.to_owned()
    } else {
        format!("sha256:{value}")
    }
}

/// Create a new level-two section at the end of the document.
pub(crate) fn add_new_section(content: &str, title: &str, body: &str) -> Result<String> {
    if find_fixed_section(content, title).is_some() {
        bail!("section `{title}` already exists; use --replace or --append");
    }
    let mut out = content.trim_end().to_owned();
    let _ = write!(out, "\n\n## {title}\n");
    if body.trim().is_empty() {
        out.push('\n');
    } else {
        let _ = write!(out, "\n{}\n", body.trim());
    }
    Ok(out)
}

/// Append text to a nested block without touching its siblings.
///
/// The append-only template sections keep their governed list format; a
/// nested block (a heading addressed by its ` > ` path) receives the text at
/// the end of its own paragraph, before its first child heading, so the
/// sibling blocks of the parent section stay byte-identical.
pub(crate) fn append_to_block(content: &str, selector: &str, body: &str) -> Result<String> {
    let located = require_section(content, selector)?;
    let section = located.section;
    let lines = line_slice(content);
    let child_start = lines
        .iter()
        .enumerate()
        .skip(section.line)
        .find(|(_, line)| heading_level(line).is_some_and(|level| level > section.level))
        .map(|(index, _)| index + 1);
    let end = child_start.unwrap_or(section.line_end).max(section.line);
    let end = end.min(lines.len().max(1));
    let mut block = lines[section.line - 1..end.max(section.line)]
        .join("\n")
        .trim_end()
        .to_owned();
    let addition = body.trim_end();
    if !addition.is_empty() {
        if !block.is_empty() {
            block.push('\n');
        }
        block.push_str(addition);
    }
    let new_block = format!("{block}\n");
    let updated = replace_lines(content, section.line, end, &new_block);
    Ok(ensure_trailing_newline(updated))
}

/// One-based inclusive end line of the whole subtree owned by `target`: the
/// line before the next heading at the same or a higher level (or end of
/// document). Section line ranges from `markdown_sections` stop at the next
/// heading of any level, so callers that delete a section must extend the
/// range through its nested subsections.
pub(crate) fn subtree_end(content: &str, target: &Section) -> usize {
    let lines = line_slice(content);
    let sections = markdown_sections(&lines);
    let Some(index) = sections
        .iter()
        .position(|section| section.line == target.line)
    else {
        return target.line_end;
    };
    sections
        .iter()
        .skip(index + 1)
        .find(|section| section.level <= target.level)
        .map_or(lines.len(), |section| section.line.saturating_sub(1))
}

/// Delete one section and its nested subsections.
pub(crate) fn delete_section(content: &str, section_title: &str) -> Result<String> {
    let located = require_section(content, section_title)?;
    let end = subtree_end(content, &located.section);
    let updated = replace_lines(content, located.section.line, end, "");
    Ok(collapse_blank_runs(ensure_trailing_newline(updated)))
}

/// Add one dependency declaration line to `## 依赖`, validating the level
/// against the kind. Returns the new content and whether a line was added.
pub(crate) fn add_dependency(
    kind: KnowledgeKind,
    content: &str,
    raw: &str,
    purpose: Option<&str>,
    expected_sha256: Option<&str>,
) -> Result<(String, bool)> {
    let dependency_sections = markdown_sections(&line_slice(content))
        .into_iter()
        .filter(|section| {
            section.level == 2 && section.title == policy_kernel::constants::DEPENDENCY_SECTION
        })
        .count();
    if dependency_sections > 1 {
        bail!("document has several `## 依赖` sections; merge them into one");
    }
    let raw = raw.trim();
    let (level, target) = split_level(raw);
    validate_dependency_level(kind, level)?;
    let target = target.trim();
    if !(target.starts_with("memory/")
        || target.starts_with("plans/")
        || target.starts_with("reference/"))
    {
        bail!("dependency target `{target}` must start with `memory/`, `plans/` or `reference/`");
    }
    if level == "L2" && !target.starts_with("plans/") {
        bail!("L2 dependency must point into `plans/`");
    }
    if level == "L1" && !target.starts_with("memory/") {
        bail!("L1 dependency must point into `memory/`");
    }
    if level == "Ref" && !target.starts_with("reference/") {
        bail!("Ref dependency must point into `reference/`");
    }
    let line = render_declaration_line(level, target, expected_sha256, purpose);
    Ok(add_dependency_line(content, &line))
}

fn split_level(raw: &str) -> (&str, &str) {
    if let Some((level, rest)) = raw.split_once(':') {
        let normalized = match level.trim() {
            "L3" | "ref" => "Ref",
            other => other,
        };
        (normalized, rest)
    } else {
        ("L1", raw)
    }
}

/// Remove a dependency declaration line from `## 依赖` by target (with or
/// without its level prefix or fingerprint suffix). Returns the new content
/// and whether a line was removed.
pub(crate) fn remove_dependency(content: &str, selector: &str) -> Result<(String, bool)> {
    let selector = selector.trim();
    let selector_target = split_level(selector).1.trim();
    let lines = line_slice(content);
    let sections = markdown_sections(&lines);
    let dependency_sections = sections
        .iter()
        .filter(|section| {
            section.level == 2 && section.title == policy_kernel::constants::DEPENDENCY_SECTION
        })
        .collect::<Vec<_>>();
    let [section] = dependency_sections.as_slice() else {
        if dependency_sections.is_empty() {
            bail!("document has no `## 依赖` section");
        }
        bail!("document has several `## 依赖` sections; merge them into one");
    };
    let mut matching_lines = Vec::new();
    for (offset, line) in lines[section.line..section.line_end].iter().enumerate() {
        let trimmed = line.trim();
        let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        else {
            continue;
        };
        let raw_target = item.split(['—', '–']).next().unwrap_or(item).trim();
        let raw_target = raw_target.trim_matches('`').trim();
        let (without_hash, _) = split_hash_suffix(raw_target);
        let (_, target) = split_level(without_hash.trim());
        if target.trim() == selector_target || raw_target == selector {
            matching_lines.push(section.line + offset + 1);
        }
    }
    match matching_lines.as_slice() {
        [] => bail!("no dependency matches `{selector}` in `## 依赖`"),
        [line] => Ok((remove_line(content, *line), true)),
        _ => bail!("dependency selector `{selector}` matches several lines; use the full target"),
    }
}

/// Collapse runs of three or more newlines produced by block replacement into
/// a single blank line, keeping the document tidy without altering bodies.
fn collapse_blank_runs(content: String) -> String {
    let mut out = content;
    while out.contains("\n\n\n") {
        out = out.replace("\n\n\n", "\n\n");
    }
    out
}

fn ensure_trailing_newline(content: String) -> String {
    if content.ends_with('\n') {
        content
    } else {
        format!("{content}\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = "# T\n\n## 依赖\n\n- `L1:memory/a.md#事实@sha256:abc` — 用途：x\n\n## 目标\n\nold body\n\n## 决策记录\n\n- 2026-01-01: first\n";

    #[test]
    fn sections_locate_body_and_hash() {
        let located = find_fixed_section(DOC, "目标").unwrap();
        assert_eq!(section_body(DOC, &located.section), "## 目标\n\nold body");
        assert_eq!(located.body_hash(DOC), content_hash("## 目标\n\nold body"));
    }

    #[test]
    fn replace_requires_matching_expected_hash() {
        let located = find_fixed_section(DOC, "目标").unwrap();
        let hash = located.body_hash(DOC);
        let updated = replace_section_body(DOC, "目标", "new body", Some(&hash)).unwrap();
        assert!(updated.contains("## 目标\n\nnew body\n"));
        assert!(!updated.contains("old body"));
        assert!(updated.contains("- 2026-01-01: first"));
        let error = replace_section_body(DOC, "目标", "x", Some("sha256:dead")).unwrap_err();
        assert!(error.to_string().contains("content hash mismatch"));
        assert!(replace_section_body(DOC, "目标", "x", None).is_ok());
    }

    #[test]
    fn replace_rejects_leading_heading_that_would_duplicate_section() {
        let doc = "# T\n\n## 事实\n\nold body\n\n## 约束\n\nx\n";
        let error = replace_section_body(doc, "事实", "## 事实\n\nnew body", None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("must not start with a level-2 heading")
        );
        // A deeper subsection heading is valid body content.
        let updated = replace_section_body(doc, "事实", "### 子现象\n\ndetail", None).unwrap();
        assert!(updated.contains("### 子现象\n\ndetail"));
        assert!(updated.contains("## 约束"));
    }

    #[test]
    fn replace_resolves_duplicate_titles_by_line_suffix() {
        let doc = "# T\n\n## 事实\n\nfirst\n\n## 事实\n\nsecond\n";
        let updated = replace_section_body(doc, "事实@7", "replaced", None).unwrap();
        assert!(updated.contains("## 事实\n\nreplaced\n"));
        assert!(updated.contains("## 事实\n\nfirst\n"));
        assert!(!updated.contains("second"));
    }

    #[test]
    fn append_only_sections_accept_only_appends_and_skip_duplicates() {
        // Append-only sections refuse replacement and accept appends only.
        let memory = "# T\n\n## 事实\n\nx\n\n## 决策记录\n\n- 2026-01-01: first\n";
        assert!(replace_section_body(memory, "决策记录", "x", None).is_err());
        assert!(append_to_section(KnowledgeKind::Task, DOC, "目标", "- x").is_err());
        let updated = append_to_section(
            KnowledgeKind::MemoryStableFact,
            memory,
            "决策记录",
            "- 2026-01-02: second",
        )
        .unwrap();
        assert!(updated.contains("- 2026-01-01: first\n- 2026-01-02: second\n"));
        // Appending must keep a blank line between the section and what follows.
        let with_next = "# T\n\n## 决策记录\n\n- a\n\n## 关联\n\n- b\n";
        let appended = append_to_section(
            KnowledgeKind::MemoryStableFact,
            with_next,
            "决策记录",
            "- c",
        )
        .unwrap();
        assert!(appended.contains("- a\n- c\n\n## 关联"));
        assert_eq!(
            append_to_section(
                KnowledgeKind::MemoryStableFact,
                &updated,
                "决策记录",
                "- 2026-01-02: second"
            )
            .unwrap(),
            updated
        );
    }

    #[test]
    fn dependency_lines_validate_level_by_kind() {
        let base = "# P\n\n## 目标\n\nx\n";
        let (content, inserted) = add_dependency(
            KnowledgeKind::Plan,
            base,
            "L1:memory/a.md#事实",
            Some("用途：x"),
            Some("sha256:abc"),
        )
        .unwrap();
        assert!(inserted);
        assert!(
            content.contains("## 依赖\n\n- `L1:memory/a.md#事实@sha256:abc` — 用途：x\n\n## 目标")
        );
        let (again, inserted) = add_dependency(
            KnowledgeKind::Plan,
            &content,
            "L1:memory/a.md#事实",
            Some("用途：x"),
            Some("sha256:abc"),
        )
        .unwrap();
        assert!(!inserted);
        assert_eq!(again, content);
        assert!(
            add_dependency(
                KnowledgeKind::Plan,
                base,
                "L2:plans/s/plan.md#步骤",
                None,
                None
            )
            .is_err()
        );
        assert!(
            add_dependency(
                KnowledgeKind::Task,
                base,
                "L2:plans/s/plan.md#步骤",
                None,
                None
            )
            .is_ok()
        );
        assert!(
            add_dependency(
                KnowledgeKind::MemoryStableFact,
                base,
                "L2:plans/s/plan.md#步骤",
                None,
                None
            )
            .is_err()
        );
        assert!(
            add_dependency(
                KnowledgeKind::MemoryStableFact,
                base,
                "Ref:reference/r.md#定位",
                None,
                None
            )
            .is_ok()
        );
        let duplicated = "# T\n\n## 依赖\n\n- `L1:memory/a.md#事实` — 一\n\n## 依赖\n\n- `L1:memory/b.md#事实` — 二\n";
        assert!(
            add_dependency(
                KnowledgeKind::Task,
                duplicated,
                "L1:memory/c.md#事实",
                None,
                None
            )
            .is_err()
        );
        assert!(remove_dependency(duplicated, "L1:memory/a.md#事实").is_err());
        let (removed, removed_flag) = remove_dependency(&content, "L1:memory/a.md#事实").unwrap();
        assert!(removed_flag);
        assert!(!removed.contains("@sha256:abc"));
        assert!(removed.contains("## 依赖"));
        assert!(remove_dependency(&content, "memory/missing.md").is_err());
    }

    #[test]
    fn new_and_deleted_sections_round_trip() {
        let base = "# T\n\n## 事实\n\nx\n";
        let added = add_new_section(base, "关联", "- link").unwrap();
        assert!(added.contains("## 事实\n\nx\n\n## 关联\n\n- link\n"));
        assert!(add_new_section(&added, "关联", "").is_err());
        let deleted = delete_section(&added, "关联").unwrap();
        assert_eq!(deleted, "# T\n\n## 事实\n\nx\n");
        assert!(validate_section_name(KnowledgeKind::MemoryStableFact, "事实", false).is_ok());
        assert!(validate_section_name(KnowledgeKind::MemoryStableFact, "乱写", false).is_err());
        assert!(validate_section_name(KnowledgeKind::MemoryStableFact, "乱写", true).is_ok());
    }

    #[test]
    fn custom_and_subsection_sections_can_be_replaced_or_deleted() {
        let doc = "# T\n\n## 现象\n\nx\n\n## 现场\n\nwater\n\n### 子现象\n\ndetail\n";
        let located = find_any_section(doc, "现象").expect("custom level-two section");
        let replaced =
            replace_section_body(doc, "现象", "y", Some(&located.body_hash(doc))).unwrap();
        assert!(replaced.contains("## 现象\n\ny\n"));
        assert!(replaced.contains("### 子现象\n\ndetail"));

        let sub = find_any_section(doc, "子现象").expect("subsection");
        let sub_replaced =
            replace_section_body(doc, "子现象", "new detail", Some(&sub.body_hash(doc))).unwrap();
        assert!(sub_replaced.contains("### 子现象\n\nnew detail\n"));
        assert!(sub_replaced.contains("## 现场\n\nwater"));

        let sub_deleted = delete_section(doc, "子现象").unwrap();
        assert!(!sub_deleted.contains("### 子现象"));
        assert!(sub_deleted.contains("## 现场\n\nwater\n"));

        let deleted = delete_section(doc, "现象").unwrap();
        assert!(!deleted.contains("## 现象"));
        assert!(deleted.contains("## 现场"));

        assert!(find_any_section(doc, "不存在").is_none());
        assert!(validate_section_name(KnowledgeKind::MemoryStableFact, "现象", true).is_ok());
        assert!(validate_section_name(KnowledgeKind::MemoryStableFact, "现象", false).is_err());
    }

    #[test]
    fn replace_with_deeper_heading_rebuilds_subtree_only_when_needed() {
        let doc = "# T\n\n## 现场\n\nwater\n\n### 子现象\n\ndetail\n\n## 其他\n\nkeep\n";
        // Plain body text stops at the next heading: sibling subsections survive.
        let plain = replace_section_body(doc, "现场", "fresh water", None).unwrap();
        assert!(plain.contains("fresh water"));
        assert!(plain.contains("### 子现象\n\ndetail"));
        assert!(plain.contains("## 其他\n\nkeep"));
        // A replacement opening a deeper heading rebuilds the subtree, so the
        // old nested subsection is replaced instead of left behind.
        let rebuilt = replace_section_body(doc, "现场", "### 新的子\n\nnew detail", None).unwrap();
        assert!(rebuilt.contains("### 新的子\n\nnew detail"));
        assert!(!rebuilt.contains("### 子现象"));
        assert!(rebuilt.contains("## 其他\n\nkeep"));
    }

    #[test]
    fn append_to_empty_section_keeps_single_blank_line() {
        let doc = "# t\n\n## 已加载知识\n";
        let out = append_to_section(KnowledgeKind::Task, doc, "已加载知识", "- a").unwrap();
        assert!(out.contains("## 已加载知识\n\n- a\n"), "{out:?}");
        assert!(!out.contains("\n\n\n"), "{out:?}");
        let out2 = append_to_section(KnowledgeKind::Task, &out, "已加载知识", "- b").unwrap();
        assert!(out2.contains("## 已加载知识\n\n- a\n- b\n"), "{out2:?}");
        assert!(!out2.contains("\n\n\n"), "{out2:?}");
    }
}
