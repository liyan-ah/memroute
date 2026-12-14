//! Query text policy rules.

use std::collections::BTreeSet;

use crate::constants::QUERY_RESERVED_CHARS;

/// Report whether a character belongs to a CJK range that the plain tokenizer
/// would treat as one token.
#[must_use]
pub const fn is_cjk(character: char) -> bool {
    matches!(character as u32,
        0x3400..=0x4DBF      // CJK 扩展 A
        | 0x4E00..=0x9FFF    // CJK 基本区
        | 0xF900..=0xFAFF    // CJK 兼容
        | 0x3040..=0x30FF    // 日文假名
        | 0xAC00..=0xD7AF    // 韩文音节
        | 0x20000..=0x2FA1F  // CJK 扩展 B-F
    )
}

/// Generate distinct character n-grams for contiguous `min..=max` windows.
///
/// This is the production core of query-side n-gram expansion; it is kept on
/// character slices so the formal-verification harness can reason about it
/// without symbolic string lifetimes.
#[must_use]
pub fn ngrams_for_chars(chars: &[char], min: usize, max: usize) -> Vec<Vec<char>> {
    let mut grams = BTreeSet::new();
    for size in min..=max {
        if size == 0 || size > chars.len() {
            continue;
        }
        for window in chars.windows(size) {
            grams.insert(window.to_vec());
        }
    }
    grams.into_iter().collect()
}

/// Generate the character n-grams that mirror the indexing tokenizer.
///
/// Equivalent to `NgramTokenizer::new(2, 4, false)`: contiguous runs of
/// `min..=max` characters, no prefix padding, deduplicated and sorted so
/// query construction stays deterministic.
#[must_use]
pub fn cjk_ngrams(text: &str, min: usize, max: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    ngrams_for_chars(&chars, min, max)
        .into_iter()
        .map(|gram| gram.into_iter().collect())
        .collect()
}

/// Replace query syntax characters with spaces.
#[must_use]
pub fn sanitize_query(query: &str) -> String {
    query
        .chars()
        .map(|character| {
            if QUERY_RESERVED_CHARS.contains(&character) {
                ' '
            } else {
                character
            }
        })
        .collect()
}

/// Split sanitized query text into non-empty terms.
#[must_use]
pub fn query_terms(query: &str) -> Vec<String> {
    let sanitized = sanitize_query(query);
    let mut terms = sanitized
        .split_whitespace()
        .filter(|term| !term.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if terms.is_empty() && !sanitized.trim().is_empty() {
        terms.push(sanitized);
    }
    terms
}

/// Produce a whitespace-normalized excerpt with an ellipsis when truncated.
#[must_use]
pub fn excerpt(body: &str, max_chars: usize) -> String {
    let normalized = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = normalized.chars();
    let excerpt = chars.by_ref().take(max_chars).collect::<String>();
    if chars.next().is_some() {
        format!("{excerpt}…")
    } else {
        excerpt
    }
}
