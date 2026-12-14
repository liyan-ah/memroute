//! Zero-dependency policy rules for the memroute CLI.
//!
//! Everything in this crate is pure and deliberately free of third-party
//! dependencies so the rules can be exercised under `cargo kani`. The
//! candidate-rank proofs that are decidable under the modeling rules live in
//! the `#[cfg(kani)] mod proofs` module; the path-normalization and n-gram
//! rules are pinned by exact unit tests next to each rule.

pub mod constants;
pub mod heading;
pub mod path;
pub mod query;
pub mod rank;

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::{
        constants::{NGRAM_MAX, NGRAM_MIN},
        heading::{heading_path, markdown_headings},
        path::{normalize_reference_path, relative_path},
        query::{cjk_ngrams, query_terms, sanitize_query},
        rank::{rank_of, resolve_rank},
    };

    #[test]
    fn normalization_trims_and_maps_separators() {
        assert_eq!(normalize_reference_path(" ./memory/a.md` "), "memory/a.md");
        assert_eq!(normalize_reference_path("memory\\a.md"), "memory/a.md");
    }

    #[test]
    fn reserved_query_characters_become_spaces() {
        assert_eq!(sanitize_query("(a:b)"), " a b ");
        assert_eq!(query_terms("(a:b)"), vec!["a", "b"]);
    }

    #[test]
    fn cjk_ngrams_cover_min_to_max_window_sizes() {
        let grams = cjk_ngrams("显卡驱动", NGRAM_MIN, NGRAM_MAX);
        assert!(grams.contains(&"显卡".to_owned()));
        assert!(grams.contains(&"卡驱".to_owned()));
        assert!(grams.contains(&"驱动".to_owned()));
        assert!(
            grams
                .iter()
                .all(|gram| (NGRAM_MIN..=NGRAM_MAX).contains(&gram.chars().count()))
        );
    }

    #[test]
    fn cjk_ngrams_match_tokenizer_profile_on_representative_inputs() {
        // Sorted, deduplicated windows for sizes 2..=4.
        assert_eq!(
            cjk_ngrams("abcd", NGRAM_MIN, NGRAM_MAX),
            vec![
                "ab".to_owned(),
                "abc".to_owned(),
                "abcd".to_owned(),
                "bc".to_owned(),
                "bcd".to_owned(),
                "cd".to_owned(),
            ]
        );
        // Repeated input collapses into the same distinct set.
        assert_eq!(
            cjk_ngrams("aaaa", NGRAM_MIN, NGRAM_MAX),
            vec!["aa".to_owned(), "aaa".to_owned(), "aaaa".to_owned()]
        );
        assert_eq!(
            cjk_ngrams("abc", NGRAM_MIN, NGRAM_MAX),
            vec!["ab".to_owned(), "abc".to_owned(), "bc".to_owned()]
        );
    }

    #[test]
    fn heading_path_includes_ancestors() {
        let headings = markdown_headings(&["# Root", "## Child", "### Leaf"]);
        assert_eq!(heading_path(&headings, 2), "Root > Child > Leaf");
    }

    #[test]
    fn relative_path_keeps_only_normal_components() {
        let relative = relative_path("/root", "/root/memory/../a.md").unwrap();
        assert_eq!(relative, "memory/a.md");
    }

    #[test]
    fn ranks_are_one_based_and_resolvable() {
        let candidates = [rank_of(0), rank_of(1), rank_of(2)];
        assert_eq!(resolve_rank(&candidates, 3), Some(2));
        assert_eq!(resolve_rank(&candidates, 9), None);
    }

    #[test]
    fn rank_of_maps_real_element_positions() {
        // Ordinary case: 0-based position -> 1-based rank, usable as an index.
        let items: Vec<u8> = vec![10, 20, 30];
        for (index, item) in items.iter().enumerate() {
            assert_eq!(items[rank_of(index) - 1], *item);
        }
        // Largest position of a non-ZST Vec: the allocation bound caps the
        // length at isize::MAX, so the largest index is isize::MAX - 1.
        let non_zst_max = usize::try_from(isize::MAX).unwrap() - 1;
        assert_eq!(rank_of(non_zst_max), non_zst_max + 1);
        // Largest position of any Vec: ZST lengths can reach usize::MAX, so
        // usize::MAX - 1 is still a valid position and maps to usize::MAX.
        assert_eq!(rank_of(usize::MAX - 1), usize::MAX);
        // The only excluded value, usize::MAX, would need a rank above usize::MAX.
        assert!(usize::MAX.checked_add(1).is_none());
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "representable element position")]
    fn rank_of_rejects_the_unreachable_position() {
        let _ = rank_of(usize::MAX);
    }

    #[test]
    fn reference_paths_reach_a_normalization_fixed_point() {
        for raw in [
            "",
            "./",
            "a",
            "a/b",
            "./a",
            "a`b",
            "a\\b",
            "  memory/a.md  ",
            "`x`",
            "a/./b",
            "..\\secret",
        ] {
            let once = normalize_reference_path(raw);
            assert_eq!(normalize_reference_path(&once), once, "input {raw:?}");
        }
    }

    #[test]
    fn normalization_maps_escaped_traversal_into_a_real_parent_segment() {
        // The normalizer maps `\` to `/` before any separator logic, so an
        // escaped parent segment becomes a real one. Callers that join the
        // result to a root must keep workspace-owned references only.
        assert_eq!(normalize_reference_path("..\\secret"), "../secret");
        assert_eq!(normalize_reference_path("a\\..\\b"), "a/../b");
    }
}
