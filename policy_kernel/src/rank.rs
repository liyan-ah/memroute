//! Candidate ranking rules.

use crate::constants::RANK_BASE;

/// Convert a zero-based position to its one-based candidate rank.
///
/// # Precondition
///
/// `index` must be the position of a real element. Any real position satisfies
/// `index < len`, and a `Vec` length cannot exceed `usize::MAX`, so `index` is
/// always below `usize::MAX`; for non-zero-sized elements the allocation bound
/// is even tighter (`len <= isize::MAX`). The excluded value `usize::MAX`
/// would still compile as an index, but it could only come from a collection
/// longer than `usize::MAX` elements, and it would need a rank of
/// `usize::MAX + 1`, which is not representable. The assertion below makes
/// this contract visible in debug builds.
#[must_use]
pub const fn rank_of(index: usize) -> usize {
    debug_assert!(
        index < usize::MAX,
        "rank_of requires a representable element position"
    );
    index + RANK_BASE
}

/// Return the position of the candidate whose rank matches `requested_rank`.
#[must_use]
pub fn resolve_rank(candidates: &[usize], requested_rank: usize) -> Option<usize> {
    candidates.iter().position(|&rank| rank == requested_rank)
}
