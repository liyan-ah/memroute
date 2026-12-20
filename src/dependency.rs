use std::{fs, path::Path};

use policy_kernel::{
    constants::DEPENDENCY_SECTION,
    heading::{heading_path, markdown_headings, markdown_sections},
    path::normalize_reference_path,
};
use serde::Serialize;

use crate::util::content_hash;

/// Prefix of an inline content fingerprint on a declaration target:
/// `L1:memory/x.md#heading@sha256:<hex>`.
pub(crate) const HASH_MARKER: &str = "@sha256:";

#[derive(Debug, Clone)]
pub(crate) struct DependencyDecl {
    pub(crate) level: String,
    pub(crate) target: String,
    /// Inline content fingerprint declared on the target, if any.
    pub(crate) expected_sha256: Option<String>,
}

/// Split an optional `@sha256:<hex>` suffix from a raw declaration target.
///
/// A malformed suffix is not a fingerprint: the whole raw string is returned as
/// the target so the declaration surfaces as `BROKEN` instead of silently
/// validating. A valid hash is normalized to the `sha256:<hex>` form used by
/// [`content_hash`]; an empty hex part is accepted as the empty fingerprint so it
/// never matches a real body.
pub(crate) fn split_hash_suffix(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim().trim_matches('`').trim();
    let Some((target, hash)) = trimmed.split_once(HASH_MARKER) else {
        return (trimmed.to_owned(), None);
    };
    let hash = hash.trim().trim_matches('`').trim();
    if hash.chars().all(|character| character.is_ascii_hexdigit()) {
        return (target.trim().to_owned(), Some(format!("sha256:{hash}")));
    }
    (trimmed.to_owned(), None)
}

#[derive(Debug, Default)]
pub(crate) struct ResolvedTarget {
    pub(crate) exists: bool,
    pub(crate) heading_requested: bool,
    pub(crate) heading_found: bool,
    pub(crate) heading_path: Option<String>,
    pub(crate) line_start: Option<u64>,
    pub(crate) line_end: Option<u64>,
    pub(crate) body: Option<String>,
    pub(crate) suggestions: Vec<String>,
}

#[derive(Debug, Serialize, Default)]
pub(crate) struct DependencyOutput {
    pub(crate) rank: usize,
    pub(crate) level: String,
    pub(crate) status: String,
    pub(crate) target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) expected_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) current_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) line_start: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) line_end: Option<u64>,
    pub(crate) declared_by: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) suggestions: Vec<String>,
}

/// A dependency declaration as written in a document, together with its
/// one-based line number so writers can remove or replace the exact line.
#[derive(Debug, Clone)]
pub(crate) struct LineDeclaration {
    pub(crate) decl: DependencyDecl,
    pub(crate) line: usize,
}

/// Parse dependency declarations from a document.
///
/// Declarations live **only** in the structured `## 依赖` level-two section:
/// one list item per declaration, with the optional human-readable purpose
/// after a dash, e.g. `` - `L1:memory/x.md#章节@sha256:<hex>` — 用途 ``.
/// Dependency-like lines anywhere else in the document are ignored, and a
/// document whose `## 依赖` section is duplicated is treated as having none
/// (the fixed H2 section must be unique; writers already reject duplicates).
pub(crate) fn parse_declarations(content: &str) -> Vec<DependencyDecl> {
    let mut declarations = parse_declaration_lines(content)
        .into_iter()
        .map(|line| line.decl)
        .collect::<Vec<_>>();
    declarations.sort_by(|left, right| {
        left.target
            .cmp(&right.target)
            .then_with(|| left.level.cmp(&right.level))
    });
    declarations.dedup_by(|left, right| left.target == right.target && left.level == right.level);
    declarations
}

/// Like [`parse_declarations`] but keeps source line numbers and does not
/// deduplicate, so a writer can edit the exact declaration line.
///
/// Only list items inside the unique `## 依赖` level-two section are read; a
/// document without that section (or with more than one) has no dependency
/// declarations.
pub(crate) fn parse_declaration_lines(content: &str) -> Vec<LineDeclaration> {
    let mut lines_out = Vec::new();
    let lines = content.lines().collect::<Vec<_>>();
    let sections = markdown_sections(&lines);
    let dependency_sections = sections
        .iter()
        .filter(|section| section.level == 2 && section.title == DEPENDENCY_SECTION)
        .collect::<Vec<_>>();
    let [section] = dependency_sections.as_slice() else {
        return lines_out;
    };
    for (offset, line) in lines[section.line..section.line_end].iter().enumerate() {
        let line_number = section.line + offset + 1;
        let trimmed = line.trim();
        let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        else {
            continue;
        };
        let raw_target = item.split(['—', '–']).next().unwrap_or(item).trim();
        let target = raw_target.trim_matches('`').trim();
        if target.is_empty() {
            continue;
        }
        let (level, target, expected_sha256) = parse_target_with_hash(target);
        if target.is_empty() {
            continue;
        }
        lines_out.push(LineDeclaration {
            decl: DependencyDecl {
                level,
                target,
                expected_sha256,
            },
            line: line_number,
        });
    }
    lines_out
}

/// Render one `## 依赖` list item for a dependency declaration.
pub(crate) fn render_declaration_line(
    level: &str,
    target: &str,
    expected_sha256: Option<&str>,
    purpose: Option<&str>,
) -> String {
    let hash = expected_sha256.map_or_else(String::new, |hash| {
        let hex = hash.strip_prefix("sha256:").unwrap_or(hash);
        format!("@sha256:{hex}")
    });
    let purpose = purpose
        .map(str::trim)
        .filter(|purpose| !purpose.is_empty())
        .map_or_else(String::new, |purpose| format!(" — {purpose}"));
    format!("- `{level}:{target}{hash}`{purpose}")
}

/// Split a declaration target into `(level, path[#heading])`.
pub(crate) fn parse_target(raw: &str) -> (String, String) {
    let (without_hash, _) = split_hash_suffix(raw);
    split_level_target(without_hash.trim())
}

/// Split a declaration target into `(level, path[#heading])` and its optional
/// inline fingerprint.
pub(crate) fn parse_target_with_hash(raw: &str) -> (String, String, Option<String>) {
    let (without_hash, expected_sha256) = split_hash_suffix(raw);
    let (level, target) = split_level_target(without_hash.trim());
    (level, target, expected_sha256)
}

fn split_level_target(raw: &str) -> (String, String) {
    if let Some((level, rest)) = raw.split_once(':') {
        let level = match level.trim() {
            "L1" | "L2" | "L3" | "Ref" | "ref" => match level.trim() {
                "L3" | "Ref" | "ref" => "Ref",
                value => value,
            },
            _ => "L1",
        };
        (level.to_owned(), normalize_reference_path(rest))
    } else {
        ("L1".to_owned(), normalize_reference_path(raw))
    }
}

/// Resolve a target `path[#heading]` against a workspace root.
pub(crate) fn resolve_target(workspace_root: &Path, target: &str) -> ResolvedTarget {
    let (path_part, heading) = target.split_once('#').unwrap_or((target, ""));
    let file_path = workspace_root.join(path_part);
    if !file_path.is_file() {
        return ResolvedTarget {
            exists: false,
            heading_requested: !heading.is_empty(),
            heading_found: false,
            heading_path: None,
            line_start: None,
            line_end: None,
            body: None,
            suggestions: Vec::new(),
        };
    }
    let Ok(content) = fs::read_to_string(&file_path) else {
        return ResolvedTarget {
            exists: false,
            heading_requested: !heading.is_empty(),
            heading_found: false,
            heading_path: None,
            line_start: None,
            line_end: None,
            body: None,
            suggestions: Vec::new(),
        };
    };
    let lines = content.lines().collect::<Vec<_>>();
    if heading.is_empty() {
        return ResolvedTarget {
            exists: true,
            heading_requested: false,
            heading_found: true,
            heading_path: None,
            line_start: Some(1),
            line_end: Some(lines.len().max(1) as u64),
            body: Some(content.trim_end().to_owned()),
            suggestions: Vec::new(),
        };
    }
    let headings = markdown_headings(&lines);
    let found = headings
        .iter()
        .enumerate()
        .find_map(|(index, heading_entry)| {
            let path = heading_path(&headings, index);
            (heading_entry.title == heading || path.ends_with(&format!(" > {heading}")))
                .then_some(index)
        });
    let Some(index) = found else {
        return ResolvedTarget {
            exists: true,
            heading_requested: true,
            heading_found: false,
            heading_path: None,
            line_start: None,
            line_end: None,
            body: None,
            suggestions: headings
                .iter()
                .map(|heading_entry| heading_entry.title.clone())
                .take(6)
                .collect(),
        };
    };
    let start = headings[index].line as u64;
    let end = headings
        .get(index + 1)
        .map_or_else(
            || lines.len().max(1) as u64,
            |next| next.line.saturating_sub(1) as u64,
        )
        .max(start);
    let start_index = usize::try_from(start - 1).unwrap_or_default();
    let end_index = usize::try_from(end).unwrap_or(lines.len());
    // Trim trailing blank lines so the resolved body (and its `content_hash`)
    // matches `section::section_body`, used by `--expected-hash` and
    // `--pin` / audit fingerprints.
    let body = lines[start_index..end_index]
        .join("\n")
        .trim_end()
        .to_owned();
    ResolvedTarget {
        exists: true,
        heading_requested: true,
        heading_found: true,
        heading_path: Some(heading_path(&headings, index)),
        line_start: Some(start),
        line_end: Some(end),
        body: Some(body),
        suggestions: Vec::new(),
    }
}

pub(crate) fn dependency_output(
    declared: &DependencyDecl,
    workspace_root: &Path,
    declared_by: &str,
    expected_sha256: Option<&str>,
) -> DependencyOutput {
    let level = declared.level.clone();
    let target = declared.target.clone();
    let resolved = resolve_target(workspace_root, &target);
    let path = target
        .split_once('#')
        .map_or(target.as_str(), |(path, _)| path)
        .to_owned();
    let expected = declared
        .expected_sha256
        .as_deref()
        .or(expected_sha256)
        .map(str::to_owned);
    let mut output = DependencyOutput {
        rank: 0,
        level,
        status: String::new(),
        target,
        expected_sha256: expected,
        current_sha256: None,
        path: Some(path),
        line_start: None,
        line_end: None,
        declared_by: declared_by.to_owned(),
        suggestions: resolved.suggestions.clone(),
    };
    if !resolved.exists || (resolved.heading_requested && !resolved.heading_found) {
        "BROKEN".clone_into(&mut output.status);
        return output;
    }
    let current = resolved.body.as_ref().map(|body| content_hash(body));
    output.current_sha256.clone_from(&current);
    output.line_start = resolved.line_start;
    output.line_end = resolved.line_end;
    // Inline fingerprint on the declaration wins over an external snapshot.
    let expected = output.expected_sha256.as_deref();
    let status = if output.level == "Ref" && expected.is_none() {
        "UNVERIFIED"
    } else {
        match (current.as_deref(), expected) {
            (Some(current), Some(expected)) if current == expected => "VALID",
            (Some(_), Some(_)) => "CHANGED",
            (Some(_), None) => "UNDECLARED",
            _ => "BROKEN",
        }
    };
    status.clone_into(&mut output.status);
    output
}

pub(crate) fn dependency_severity(status: &str) -> usize {
    match status {
        "CHANGED" | "BROKEN" | "STALE" => 0,
        "UNDECLARED" | "UNVERIFIED" => 1,
        _ => 2,
    }
}

pub(crate) fn dependency_level_order(level: &str) -> usize {
    match level {
        "L1" => 0,
        "L2" => 1,
        "Ref" => 2,
        _ => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "# Doc\n\n## 依赖\n\n- `L1:memory/a.md#超时排查@sha256:83988ceef0a05be1` — 用途：排查\n- `Ref:reference/x.md` — 用途：核验\n\n## 目标\n\n忽略正文中的 `L1:memory/b.md#事实`\n";

    #[test]
    fn declaration_parses_inline_hash() {
        let declarations = parse_declarations(SAMPLE);
        assert_eq!(declarations.len(), 2);
        assert_eq!(declarations[0].target, "memory/a.md#超时排查");
        assert_eq!(
            declarations[0].expected_sha256.as_deref(),
            Some("sha256:83988ceef0a05be1")
        );
        assert_eq!(declarations[1].level, "Ref");
        assert_eq!(declarations[1].expected_sha256, None);
    }

    #[test]
    fn declarations_outside_the_dependency_section_are_ignored() {
        // Scattered dependency-like lines and legacy `引用：` lines do not count.
        let content = "# Doc\n\n> 引用：L1:memory/a.md#超时排查 | Ref:reference/x.md\n\n## 目标\n\n- `L1:memory/b.md#事实` — 不是依赖\n";
        assert!(parse_declarations(content).is_empty());
        let lines = parse_declaration_lines(content);
        assert!(lines.is_empty());
    }

    #[test]
    fn duplicated_dependency_section_is_not_read() {
        let content = "# Doc\n\n## 依赖\n\n- `L1:memory/a.md#事实` — 一\n\n## 其他\n\n## 依赖\n\n- `L1:memory/b.md#事实` — 二\n";
        assert!(parse_declarations(content).is_empty());
        assert!(parse_declaration_lines(content).is_empty());
    }

    #[test]
    fn malformed_hash_stays_in_target() {
        let (target, hash) = split_hash_suffix("L1:memory/a.md#x@sha256:zzz");
        assert_eq!(target, "L1:memory/a.md#x@sha256:zzz");
        assert_eq!(hash, None);
    }

    #[test]
    fn parse_target_strips_hash_suffix() {
        assert_eq!(
            parse_target("L1:memory/a.md#x@sha256:abc"),
            ("L1".to_owned(), "memory/a.md#x".to_owned())
        );
        assert_eq!(
            parse_target_with_hash("L2:memory/a.md@sha256:abc"),
            (
                "L2".to_owned(),
                "memory/a.md".to_owned(),
                Some("sha256:abc".to_owned())
            )
        );
    }
}
