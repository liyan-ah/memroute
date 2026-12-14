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
