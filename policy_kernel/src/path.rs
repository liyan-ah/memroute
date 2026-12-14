//! Path handling rules shared by indexing, routing, and impact analysis.

use std::{
    fmt,
    path::{Component, Path},
};

/// Normalize a Markdown reference path.
///
/// This is a total projection: surrounding whitespace and backticks are
/// trimmed, a repeated leading `./` is removed, and backslashes become `/`.
/// It does not resolve `.` or `..` segments, so callers must not treat the
/// result as validated input.
#[must_use]
pub fn normalize_reference_path(path: &str) -> String {
    path.trim()
        .trim_matches('`')
        .trim_start_matches("./")
        .replace('\\', "/")
}

/// Report whether `path` points at a Markdown file.
#[must_use]
pub fn is_markdown(path: &Path) -> bool {
    path.extension().and_then(|extension| extension.to_str()) == Some("md")
}

/// Report whether `path` matches an ignore entry.
///
/// A match is the path itself, any descendant, or a path that contains the
/// entry as a directory segment.
#[must_use]
pub fn path_matches_ignore(path: &str, ignored: &str) -> bool {
    path == ignored
        || path.starts_with(&format!("{ignored}/"))
        || path.contains(&format!("/{ignored}/"))
}

/// Error returned when a path is not located under the expected root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NotUnderRoot {
    root: String,
    path: String,
}

impl fmt::Display for NotUnderRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} is not under {}", self.path, self.root)
    }
}

impl std::error::Error for NotUnderRoot {}

/// Convert `path` to a forward-slash relative string under `root`.
///
/// Only `Normal` components survive, so the result never contains `..` or a
/// root prefix.
///
/// # Errors
///
/// Returns [`NotUnderRoot`] when `path` is not located under `root`.
pub fn relative_path(
    root: impl AsRef<Path>,
    path: impl AsRef<Path>,
) -> Result<String, NotUnderRoot> {
    let relative = path
        .as_ref()
        .strip_prefix(root.as_ref())
        .map_err(|_| NotUnderRoot {
            root: root.as_ref().display().to_string(),
            path: path.as_ref().display().to_string(),
        })?;
    Ok(relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(value) => value.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/"))
}
