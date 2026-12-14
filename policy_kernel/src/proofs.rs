//! Kani harnesses for the cross-cutting policy propositions.
//!
//! Modeling rules follow the established convention: no symbolic loop trip
//! counts, no symbolic index writes, and no counting propositions. Under
//! those rules the candidate-rank proposition is fully decidable and lives
//! here.
//!
//! The other two propositions are pinned by exact unit tests instead of
//! harnesses because their natural models hit CBMC unwinding limits:
//! path normalization needs `str` pattern searches (`trim`, `replace`), and
//! n-gram equivalence needs ordered-set comparisons over symbolic text. The
//! tests live next to the rules in `path` and `query`.

use crate::{
    constants::RANK_BASE,
    rank::{rank_of, resolve_rank},
};

/// Fixed candidate array length.
const MAX_CANDIDATES: usize = 8;

/// Ranks are one-based, given the documented `rank_of` precondition.
#[kani::proof]
fn ranks_are_one_based() {
    let index: usize = kani::any();
    // Contract enforced by `rank_of`: a real position satisfies
    // index < len <= usize::MAX, so the increment cannot overflow.
    kani::assume(index < usize::MAX);
    assert!(rank_of(index) >= RANK_BASE);
}

/// Enumerated candidate positions produce exactly the ranks 1..=n.
///
/// This is the producer-level claim: it matches how `event_candidates` builds
/// ranks from a real vector, so it needs no `usize`-domain assumption.
#[kani::proof]
fn ranks_from_enumerated_candidates_are_one_based() {
    let candidates = (0..MAX_CANDIDATES).map(rank_of).collect::<Vec<_>>();
    for (index, rank) in candidates.iter().enumerate() {
        assert!(*rank >= RANK_BASE);
        assert_eq!(*rank, index + RANK_BASE);
    }
}

/// Rank resolution only returns a candidate that carries the requested rank.
#[kani::proof]
fn resolve_rank_returns_only_matching_candidates() {
    let candidates: [usize; MAX_CANDIDATES] = kani::any();
    let requested: usize = kani::any();
    if let Some(position) = resolve_rank(candidates.as_slice(), requested) {
        assert!(position < candidates.len());
        assert_eq!(candidates[position], requested);
    }
}

/// Enumerated ranks resolve to their originating position, and only they do.
#[kani::proof]
fn enumerated_ranks_resolve_bijectively() {
    let candidates = (0..MAX_CANDIDATES).map(rank_of).collect::<Vec<_>>();
    for requested in RANK_BASE..=MAX_CANDIDATES {
        assert_eq!(
            resolve_rank(&candidates, requested),
            Some(requested - RANK_BASE)
        );
    }
    assert_eq!(resolve_rank(&candidates, 0), None);
    assert_eq!(resolve_rank(&candidates, MAX_CANDIDATES + RANK_BASE), None);
}
