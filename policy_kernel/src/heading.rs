//! Markdown heading rules.

/// A Markdown ATX heading.
#[derive(Clone, Debug)]
pub struct Heading {
    /// Heading level (1..=6).
    pub level: usize,
    /// One-based line number.
    pub line: usize,
    /// Heading text without the leading hashes.
    pub title: String,
}

/// Collect ATX headings outside fenced code blocks.
#[must_use]
pub fn markdown_headings(lines: &[&str]) -> Vec<Heading> {
    let mut headings = Vec::new();
    let mut in_fence = false;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let hashes = trimmed
            .chars()
            .take_while(|character| *character == '#')
            .count();
        if hashes > 0 && hashes <= 6 && trimmed.chars().nth(hashes) == Some(' ') {
            headings.push(Heading {
                level: hashes,
                line: index + 1,
                title: trimmed[hashes..].trim().to_owned(),
            });
        }
    }
    headings
}

/// A heading with the one-based inclusive line range it owns.
///
/// The range starts at the heading line and ends at the line before the next
/// heading of any level (or the last line of the document). This mirrors the
/// chunk boundaries used by the indexer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Section {
    /// Heading level (1..=6).
    pub level: usize,
    /// One-based line number of the heading.
    pub line: usize,
    /// One-based inclusive last line of the section.
    pub line_end: usize,
    /// Heading text without the leading hashes.
    pub title: String,
    /// ` > `-joined ancestor path of the heading.
    pub heading_path: String,
}

/// Collect headings with their line ranges from a line slice.
#[must_use]
pub fn markdown_sections(lines: &[&str]) -> Vec<Section> {
    let headings = markdown_headings(lines);
    let total = lines.len().max(1);
    headings
        .iter()
        .enumerate()
        .map(|(index, heading)| {
            let line_end = headings
                .get(index + 1)
                .map_or(total, |next| next.line.saturating_sub(1))
                .max(heading.line);
            Section {
                level: heading.level,
                line: heading.line,
                line_end,
                title: heading.title.clone(),
                heading_path: heading_path(&headings, index),
            }
        })
        .collect()
}

/// Structured lookup failure: `section_ambiguous` or `section_not_found`.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct SectionLookupError {
    pub code: &'static str,
    pub message: String,
    pub available: Vec<String>,
}

impl std::fmt::Display for SectionLookupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for SectionLookupError {}

/// Find the unique section matching a selector.
///
/// A selector matches a section when it equals the section title or the full
/// ` > `-joined heading path. A `title@<line>` suffix addresses the section by
/// its one-based heading line, which disambiguates duplicate titles. Returns
/// `Err` with the candidate titles when zero or several sections match.
///
/// # Errors
///
/// Returns a message when no section matches or the selector is ambiguous.
pub fn find_section<'a>(
    sections: &'a [Section],
    selector: &str,
) -> Result<&'a Section, SectionLookupError> {
    let selector = selector.trim();
    let (title_selector, line) = split_line_address(selector);
    if let Some(line) = line {
        let matches = sections
            .iter()
            .filter(|section| section.line == line)
            .collect::<Vec<_>>();
        return match matches.as_slice() {
            [only] => Ok(only),
            [] => Err(SectionLookupError {
                code: "section_not_found",
                message: format!("no section starts at line {line}"),
                available: available_titles(sections),
            }),
            _ => Err(SectionLookupError {
                code: "section_ambiguous",
                message: format!("line {line} matches several sections"),
                available: available_titles(sections),
            }),
        };
    }
    let exact_path = sections
        .iter()
        .filter(|section| section.heading_path == title_selector)
        .collect::<Vec<_>>();
    let matches = if exact_path.is_empty() {
        sections
            .iter()
            .filter(|section| section.title == title_selector)
            .collect::<Vec<_>>()
    } else {
        exact_path
    };
    // A title selector is not ambiguous with a deeper section that happens to
    // share the title: prefer the top-most level.
    let minimum_level = matches.iter().map(|section| section.level).min();
    let matches = matches
        .into_iter()
        .filter(|section| Some(section.level) == minimum_level)
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [only] => Ok(only),
        [] => Err(SectionLookupError {
            code: "section_not_found",
            message: format!("no section matches `{title_selector}`"),
            available: available_titles(sections),
        }),
        _ => Err(SectionLookupError {
            code: "section_ambiguous",
            message: format!("selector `{title_selector}` is ambiguous; use the full heading path"),
            available: matches
                .iter()
                .map(|section| section.title.clone())
                .collect(),
        }),
    }
}

/// Comma-separated titles of sections at or above level two, for error hints.
fn available_titles(sections: &[Section]) -> Vec<String> {
    sections
        .iter()
        .filter(|section| section.level <= 2)
        .map(|section| section.title.clone())
        .collect()
}

/// Split a `title@<line>` selector; the `@` suffix is only a line address when
/// it parses as a number, so titles that legitimately contain `@` stay intact.
fn split_line_address(selector: &str) -> (&str, Option<usize>) {
    match selector.split_once('@') {
        Some((title, suffix)) => suffix
            .trim()
            .parse::<usize>()
            .map_or((selector, None), |line| (title.trim(), Some(line))),
        None => (selector, None),
    }
}

/// Build the ` > `-joined ancestor path for a heading.
#[must_use]
pub fn heading_path(headings: &[Heading], index: usize) -> String {
    let current = &headings[index];
    let mut parts = vec![current.title.clone()];
    let mut level = current.level;
    for heading in headings[..index].iter().rev() {
        if heading.level < level {
            parts.push(heading.title.clone());
            level = heading.level;
        }
    }
    parts.reverse();
    parts.join(" > ")
}

#[cfg(test)]
mod tests {
    use super::{find_section, markdown_sections};

    #[test]
    fn sections_carry_line_ranges_and_paths() {
        let lines = [
            "# Title", "intro", "## A", "a1", "### A1", "a2", "## B", "b1",
        ];
        let sections = markdown_sections(&lines);
        assert_eq!(sections.len(), 4);
        assert_eq!(
            (sections[0].line, sections[0].line_end, sections[0].level),
            (1, 2, 1)
        );
        assert_eq!(
            (sections[2].line, sections[2].line_end),
            (5, 6),
            "third-level section ends before the next sibling"
        );
        assert_eq!(sections[2].heading_path, "Title > A > A1");
        assert_eq!(sections[3].line_end, 8);
    }

    #[test]
    fn find_section_rejects_unknown_and_ambiguous_selectors() {
        let lines = ["# T", "## 记录", "x", "### 记录", "y"];
        let sections = markdown_sections(&lines);
        assert_eq!(find_section(&sections, "记录").unwrap().line, 2);
        assert_eq!(find_section(&sections, "T > 记录").unwrap().line, 2);
        assert_eq!(find_section(&sections, "T > 记录 > 记录").unwrap().line, 4);
        assert!(find_section(&sections, "缺失").is_err());
        let lines = ["# T", "## 记录", "x", "## 记录", "y"];
        let sections = markdown_sections(&lines);
        assert!(find_section(&sections, "记录").is_err());
    }

    #[test]
    fn find_section_addresses_duplicate_titles_by_line_suffix() {
        let lines = ["# T", "## 记录", "x", "## 记录", "y"];
        let sections = markdown_sections(&lines);
        assert!(find_section(&sections, "记录").is_err());
        assert_eq!(find_section(&sections, "记录@2").unwrap().line, 2);
        assert_eq!(find_section(&sections, "记录@4").unwrap().line, 4);
        assert!(find_section(&sections, "记录@9").is_err());
    }

    #[test]
    fn at_suffix_is_only_a_line_address_when_numeric() {
        let lines = ["# T", "## a@b", "x"];
        let sections = markdown_sections(&lines);
        assert_eq!(find_section(&sections, "a@b").unwrap().line, 2);
    }
}
