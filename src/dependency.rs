use std::{fs, path::Path};

use policy_kernel::{
    heading::{heading_path, markdown_headings},
    path::normalize_reference_path,
};
use serde::Serialize;

use crate::util::content_hash;

#[derive(Debug, Clone)]
pub(crate) struct DependencyDecl {
    pub(crate) level: String,
    pub(crate) target: String,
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

/// Parse `引用：` declaration lines from an L0/L1/L2 document body.
pub(crate) fn parse_declarations(content: &str) -> Vec<DependencyDecl> {
    let mut declarations = Vec::new();
    for line in content.lines().take(40) {
        let trimmed = line.trim().trim_start_matches('>').trim();
        let Some(value) = trimmed.strip_prefix("引用：") else {
            continue;
        };
        for part in value.split('|') {
            let part = part.trim().trim_matches('`').trim();
            if part.is_empty() {
                continue;
            }
            let (level, target) = parse_target(part);
            declarations.push(DependencyDecl { level, target });
        }
    }
    declarations.sort_by(|left, right| {
        left.target
            .cmp(&right.target)
            .then_with(|| left.level.cmp(&right.level))
    });
    declarations.dedup_by(|left, right| left.target == right.target && left.level == right.level);
    declarations
}

/// Split a declaration target into `(level, path[#heading])`.
pub(crate) fn parse_target(raw: &str) -> (String, String) {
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
    let body = lines[start_index..end_index].join("\n");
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
    let mut output = DependencyOutput {
        rank: 0,
        level,
        status: String::new(),
        target,
        expected_sha256: expected_sha256.map(str::to_owned),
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
    let status = if output.level == "Ref" && expected_sha256.is_none() {
        "UNVERIFIED"
    } else {
        match (current.as_deref(), expected_sha256) {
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
