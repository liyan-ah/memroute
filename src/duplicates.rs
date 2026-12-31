//! Near-duplicate detection over indexed knowledge sections.
//!
//! A knowledge base drifts: two `memory/` files end up stating the same fact
//! in slightly different words, and the second copy is never found again.
//! `MemRoute` does not merge anything by itself — merging knowledge is a human
//! decision — but it can point at the pairs that look like copies.
//!
//! Detection is a two-stage filter, so the cost stays proportional to the
//! number of sections instead of their square:
//!
//! 1. every section is reduced to a token set and a 64-bit `SimHash`;
//! 2. sections are bucketed by four 16-bit `SimHash` bands, which keeps only
//!    the pairs that are close in `SimHash` space;
//! 3. a candidate pair is confirmed with the exact `Jaccard` similarity of the
//!    two token sets.

use std::collections::{BTreeSet, HashMap};

/// Number of `SimHash` bands used for candidate generation.
const BANDS: u32 = 4;
/// Bits per band.
const BAND_BITS: u32 = 16;
/// Minimum number of distinct tokens for a section to be comparable.
const MIN_TOKENS: usize = 12;
/// Default similarity above which two sections count as near-duplicates.
pub(crate) const DEFAULT_THRESHOLD: f64 = 0.75;

/// One comparable section.
#[derive(Debug, Clone)]
pub(crate) struct SectionFingerprint {
    /// Domain the section belongs to.
    pub(crate) domain: String,
    /// Domain-relative document path.
    pub(crate) path: String,
    /// Heading path of the section.
    pub(crate) heading_path: String,
    /// Knowledge kind of the section.
    pub(crate) kind: String,
    /// Section body.
    pub(crate) body: String,
}

/// A pair of sections that state the same content.
#[derive(Debug, Clone)]
pub(crate) struct DuplicatePair {
    /// First section of the pair.
    pub(crate) left: SectionFingerprint,
    /// Second section of the pair.
    pub(crate) right: SectionFingerprint,
    /// `Jaccard` similarity of the two token sets, in `[0, 1]`.
    pub(crate) similarity: f64,
}

/// Split a body into comparable tokens.
///
/// ASCII words are lowercased; CJK text is reduced to character bigrams,
/// because Chinese knowledge files rarely contain whitespace-delimited words.
fn tokenize(body: &str) -> BTreeSet<u64> {
    let mut tokens = BTreeSet::new();
    let mut ascii = String::new();
    let mut cjk_run: Vec<char> = Vec::new();

    let flush_ascii = |ascii: &mut String, tokens: &mut BTreeSet<u64>| {
        if ascii.len() >= 3 {
            tokens.insert(hash_token(&ascii.to_lowercase()));
        }
        ascii.clear();
    };
    let flush_cjk = |run: &mut Vec<char>, tokens: &mut BTreeSet<u64>| {
        if run.len() == 1 {
            tokens.insert(hash_token(&run.iter().collect::<String>()));
        }
        for window in run.windows(2) {
            tokens.insert(hash_token(&window.iter().collect::<String>()));
        }
        run.clear();
    };

    for character in body.chars() {
        if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
            flush_cjk(&mut cjk_run, &mut tokens);
            ascii.push(character);
        } else if is_cjk(character) {
            flush_ascii(&mut ascii, &mut tokens);
            cjk_run.push(character);
        } else {
            flush_ascii(&mut ascii, &mut tokens);
            flush_cjk(&mut cjk_run, &mut tokens);
        }
    }
    flush_ascii(&mut ascii, &mut tokens);
    flush_cjk(&mut cjk_run, &mut tokens);
    tokens
}

/// Whether a character belongs to a CJK block.
const fn is_cjk(character: char) -> bool {
    matches!(
        character as u32,
        0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2A6DF
    )
}

/// FNV-1a hash of a token, used for the token set and the `SimHash`.
fn hash_token(token: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in token.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 64-bit `SimHash` of a token set.
fn simhash(tokens: &BTreeSet<u64>) -> u64 {
    let mut accumulator = [0i32; 64];
    for token in tokens {
        for (bit, weight) in accumulator.iter_mut().enumerate() {
            if token & (1u64 << bit) == 0 {
                *weight -= 1;
            } else {
                *weight += 1;
            }
        }
    }
    let mut hash = 0u64;
    for (bit, weight) in accumulator.iter().enumerate() {
        if *weight > 0 {
            hash |= 1u64 << bit;
        }
    }
    hash
}

/// `Jaccard` similarity of two sorted token sets.
fn jaccard(left: &BTreeSet<u64>, right: &BTreeSet<u64>) -> f64 {
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let intersection = u32::try_from(left.intersection(right).count()).unwrap_or(u32::MAX);
    let union = u32::try_from(left.union(right).count()).unwrap_or(u32::MAX);
    if union == 0 {
        return 0.0;
    }
    f64::from(intersection) / f64::from(union)
}

/// Find pairs of sections whose content is (nearly) the same.
///
/// The result is sorted by descending similarity and truncated to
/// `max_pairs` entries.
#[must_use]
pub(crate) fn find_near_duplicates(
    sections: &[SectionFingerprint],
    threshold: f64,
    max_pairs: usize,
) -> Vec<DuplicatePair> {
    let comparable = sections
        .iter()
        .filter_map(|section| {
            let tokens = tokenize(&section.body);
            if tokens.len() < MIN_TOKENS {
                return None;
            }
            let hash = simhash(&tokens);
            Some((section, tokens, hash))
        })
        .collect::<Vec<_>>();

    let mut buckets: HashMap<(u32, u64), Vec<usize>> = HashMap::new();
    for (index, (_, _, hash)) in comparable.iter().enumerate() {
        for band in 0..BANDS {
            let shift = band * BAND_BITS;
            let value = (hash >> shift) & ((1u64 << BAND_BITS) - 1);
            buckets.entry((band, value)).or_default().push(index);
        }
    }

    let mut seen: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut pairs = Vec::new();
    for members in buckets.values() {
        if members.len() < 2 || members.len() > 64 {
            continue;
        }
        for (offset, left_index) in members.iter().enumerate() {
            for right_index in members.iter().skip(offset + 1) {
                let (low, high) = if left_index < right_index {
                    (*left_index, *right_index)
                } else {
                    (*right_index, *left_index)
                };
                if !seen.insert((low, high)) {
                    continue;
                }
                let (left_section, left_tokens, _) = &comparable[low];
                let (right_section, right_tokens, _) = &comparable[high];
                let similarity = jaccard(left_tokens, right_tokens);
                if similarity >= threshold {
                    pairs.push(DuplicatePair {
                        left: (*left_section).clone(),
                        right: (*right_section).clone(),
                        similarity,
                    });
                }
            }
        }
    }
    pairs.sort_by(|left, right| {
        right
            .similarity
            .total_cmp(&left.similarity)
            .then_with(|| left.left.path.cmp(&right.left.path))
    });
    pairs.truncate(max_pairs);
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(path: &str, heading: &str, body: &str) -> SectionFingerprint {
        SectionFingerprint {
            domain: "demo".to_owned(),
            path: path.to_owned(),
            heading_path: heading.to_owned(),
            kind: "stable_fact".to_owned(),
            body: body.to_owned(),
        }
    }

    #[test]
    fn identical_sections_are_reported() {
        let body = "catalog-v3 的资源组由 influxdb 资源组绑定，切换前必须确认 SLO 口径一致。";
        let pairs = find_near_duplicates(
            &[
                section("memory/a.md", "事实", body),
                section("memory/b.md", "事实", body),
            ],
            DEFAULT_THRESHOLD,
            10,
        );
        assert_eq!(pairs.len(), 1);
        assert!(pairs[0].similarity > 0.99);
    }

    #[test]
    fn different_sections_are_not_reported() {
        let pairs = find_near_duplicates(
            &[
                section(
                    "memory/a.md",
                    "事实",
                    "catalog-v3 的资源组由 influxdb 资源组绑定，切换前必须确认 SLO 口径一致。",
                ),
                section(
                    "memory/b.md",
                    "事实",
                    "MKE 集群的 namespace 迁移需要先回收 PVC，再滚动更新 deployment 与 service。",
                ),
            ],
            DEFAULT_THRESHOLD,
            10,
        );
        assert!(pairs.is_empty());
    }

    #[test]
    fn short_sections_are_ignored() {
        let pairs = find_near_duplicates(
            &[
                section("memory/a.md", "事实", "短文本"),
                section("memory/b.md", "事实", "短文本"),
            ],
            DEFAULT_THRESHOLD,
            10,
        );
        assert!(pairs.is_empty());
    }

    #[test]
    fn chinese_bodies_are_compared_by_bigrams() {
        let body = "资源组切换前必须确认写入 SLO 口径与查询 SLO 口径一致，避免口径漂移。";
        let pairs = find_near_duplicates(
            &[
                section("memory/a.md", "事实", body),
                section("memory/b.md", "事实", body),
            ],
            DEFAULT_THRESHOLD,
            10,
        );
        assert_eq!(pairs.len(), 1);
    }

    #[test]
    fn results_are_capped_and_sorted() {
        let body = "日志中心写入路径的 SLO 统计口径以压测报告为准，查询口径以线上看板为准。";
        let sections = (0..5)
            .map(|index| section(&format!("memory/{index}.md"), "事实", body))
            .collect::<Vec<_>>();
        let pairs = find_near_duplicates(&sections, DEFAULT_THRESHOLD, 3);
        assert!(pairs.len() <= 3);
        assert!(
            pairs
                .windows(2)
                .all(|pair| pair[0].similarity >= pair[1].similarity)
        );
    }
}
