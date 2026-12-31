//! Multi-arm recall and rank fusion.
//!
//! A keyword index answers "which section mentions these words". A knowledge
//! router has to answer "which section answers this task", so `MemRoute` asks
//! several questions in parallel and fuses the answers:
//!
//! | arm | question | source of truth |
//! |---|---|---|
//! | `text` | which sections mention the query words | Tantivy BM25, CJK n-grams, dictionary synonyms |
//! | `exact` | which sections mention the query as an identifier | extracted entities and protected dictionary terms |
//! | `navigation` | which L2 knowledge the domain navigation table points at for this topic | `## 知识导航` rows in `AGENTS.md` |
//! | `link` | which knowledge is linked to the seed candidates | `## 依赖` declarations and the document paths a body mentions |
//!
//! The arms are fused with reciprocal rank fusion: a candidate several arms
//! agree on outranks a candidate one arm ranks first, and no arm's score
//! magnitude can dominate the result.
//!
//! The arms never widen the scope of a route: the domain, kind, entity, and
//! environment filters of the request apply to every arm.

use std::path::Path;

use anyhow::Result;
use policy_kernel::constants::{
    KIND_EXTERNAL_AUTHORITY, KIND_PLAN, KIND_ROUTE, KIND_RUNBOOK, KIND_STABLE_FACT,
    KIND_TASK_EXPERIENCE,
};
use tantivy::{
    Index, IndexReader,
    query::{BooleanQuery, Occur, Query, TermQuery},
    schema::{IndexRecordOption, Term},
};

use crate::{
    config::Config,
    links::LinkGraph,
    search::{
        Fields, SearchResult, exact_any_query, execute_search, search_exact_path_with,
        search_scoped_with,
    },
    vocab::Vocab,
};

/// Number of seed candidates that seed the link arm.
const DEPENDENCY_SEEDS: usize = 3;

/// Number of sections read per referenced document.
const SECTIONS_PER_DOCUMENT: usize = 2;

/// Maximum number of linked documents read per seed candidate.
const MAX_RELATED_PER_SEED: usize = 4;

/// The shared state of one recall: the index, its reader, the schema, the
/// scope filters, and the dictionaries.
///
/// The reader is shared on purpose: opening a reader loads the segment
/// readers, and a four-arm recall would otherwise pay that cost per query.
pub(crate) struct RecallContext<'a> {
    /// The index to search.
    pub(crate) index: &'a Index,
    /// The reader every arm searches through.
    pub(crate) reader: &'a IndexReader,
    /// The index schema.
    pub(crate) fields: &'a Fields,
    /// Domains the recall is limited to; empty means every domain.
    pub(crate) scopes: &'a [String],
    /// The entity and synonym dictionaries.
    pub(crate) vocab: Option<&'a Vocab>,
}

/// One retrieval arm and its ranked results.
#[derive(Debug, Clone)]
pub(crate) struct Arm {
    /// Arm name, reported with every candidate it produced.
    pub(crate) name: &'static str,
    /// Results in rank order (best first).
    pub(crate) results: Vec<SearchResult>,
}

/// A candidate produced by one or more arms.
#[derive(Debug, Clone)]
pub(crate) struct Candidate {
    /// The candidate itself.
    pub(crate) result: SearchResult,
    /// Names of the arms that returned the candidate.
    pub(crate) arms: Vec<&'static str>,
    /// Fused reciprocal-rank score.
    pub(crate) rrf: f32,
    /// Best keyword score the text arm gave the candidate.
    pub(crate) keyword_score: f32,
}

/// Fuse the arms into one ranked candidate list.
///
/// A candidate is identified by its chunk id, so the same section returned by
/// several arms is merged instead of repeated.
#[must_use]
pub(crate) fn fuse(
    arms: &[Arm],
    rrf_k: f32,
    arm_weights: &std::collections::BTreeMap<String, f32>,
) -> Vec<Candidate> {
    let mut order: Vec<String> = Vec::new();
    let mut scores: std::collections::HashMap<String, f32> = std::collections::HashMap::new();
    let mut arm_names: std::collections::HashMap<String, Vec<&'static str>> =
        std::collections::HashMap::new();
    let mut keyword_scores: std::collections::HashMap<String, f32> =
        std::collections::HashMap::new();
    let mut results: std::collections::HashMap<String, SearchResult> =
        std::collections::HashMap::new();

    for arm in arms {
        for (index, result) in arm.results.iter().enumerate() {
            let rank = u16::try_from(index + 1).unwrap_or(u16::MAX);
            let weight = arm_weights.get(arm.name).copied().unwrap_or(1.0);
            let contribution = weight / (rrf_k + f32::from(rank));
            if !results.contains_key(&result.chunk_id) {
                order.push(result.chunk_id.clone());
                results.insert(result.chunk_id.clone(), result.clone());
            }
            *scores.entry(result.chunk_id.clone()).or_default() += contribution;
            let names = arm_names.entry(result.chunk_id.clone()).or_default();
            if !names.contains(&arm.name) {
                names.push(arm.name);
            }
            if arm.name == "text" {
                keyword_scores
                    .entry(result.chunk_id.clone())
                    .or_insert(result.score);
            }
        }
    }

    order
        .into_iter()
        .filter_map(|chunk_id| {
            let result = results.get(&chunk_id)?.clone();
            let mut arms = arm_names.get(&chunk_id).cloned().unwrap_or_default();
            arms.sort_unstable();
            Some(Candidate {
                result,
                arms,
                rrf: scores.get(&chunk_id).copied().unwrap_or_default(),
                keyword_score: keyword_scores.get(&chunk_id).copied().unwrap_or_default(),
            })
        })
        .collect()
}

/// The text arm: keyword search over the whole index.
pub(crate) fn text_arm(
    context: &RecallContext<'_>,
    query_text: &str,
    kinds: &[String],
    entities: &[String],
    limit: usize,
) -> Result<Arm> {
    let results = search_scoped_with(
        context.reader,
        context.index,
        context.fields,
        query_text,
        context.scopes,
        kinds,
        entities,
        None,
        limit,
        context.vocab,
    )?;
    Ok(Arm {
        name: "text",
        results,
    })
}

/// The exact arm: sections that mention the query as an identifier.
///
/// The query words are matched against the extracted entities and the
/// protected dictionary terms, both of which are indexed with a raw
/// tokenizer, so `catalog-v3` matches the identifier and not every word that
/// happens to contain it.
pub(crate) fn exact_arm(
    context: &RecallContext<'_>,
    query_text: &str,
    kinds: &[String],
    limit: usize,
) -> Result<Arm> {
    let mut should: Vec<(Occur, Box<dyn Query>)> = Vec::new();
    for term in policy_kernel::query::query_terms(query_text) {
        if !is_identifier(&term) {
            continue;
        }
        should.push((
            Occur::Should,
            Box::new(TermQuery::new(
                Term::from_field_text(context.fields.entities, &term.to_lowercase()),
                IndexRecordOption::WithFreqs,
            )) as Box<dyn Query>,
        ));
    }
    if let Some(vocab) = context.vocab {
        for term in vocab.entity_terms_in(query_text) {
            should.push((
                Occur::Should,
                Box::new(TermQuery::new(
                    Term::from_field_text(context.fields.entity_terms, &term),
                    IndexRecordOption::WithFreqs,
                )) as Box<dyn Query>,
            ));
        }
    }
    if should.is_empty() {
        return Ok(Arm {
            name: "exact",
            results: Vec::new(),
        });
    }
    let mut clauses: Vec<(Occur, Box<dyn Query>)> = vec![(
        Occur::Must,
        Box::new(BooleanQuery::from(should)) as Box<dyn Query>,
    )];
    if !context.scopes.is_empty() {
        clauses.push((
            Occur::Must,
            exact_any_query(context.fields.domain, context.scopes),
        ));
    }
    if !kinds.is_empty() {
        clauses.push((Occur::Must, exact_any_query(context.fields.kind, kinds)));
    }
    let results = execute_search(
        context.reader,
        context.fields,
        &BooleanQuery::from(clauses),
        limit.max(1),
    )?;
    Ok(Arm {
        name: "exact",
        results,
    })
}

/// Whether a query word looks like an identifier rather than a natural word.
fn is_identifier(term: &str) -> bool {
    term.chars()
        .any(|character| character.is_ascii_digit() || matches!(character, '_' | '-' | '.' | '/'))
        || term.chars().any(|character| character.is_ascii_uppercase())
}

/// The navigation arm: the L2 knowledge the domain navigation table points at.
///
/// `AGENTS.md` carries a `## 知识导航` table whose rows name a task topic and
/// the L2 knowledge to load for it. When a query matches a row, the documents
/// the row points at are recalled even if their wording does not match the
/// query at all.
pub(crate) fn navigation_arm(
    context: &RecallContext<'_>,
    query_text: &str,
    limit: usize,
) -> Result<Arm> {
    // A workspace may keep no navigation table at all. A cheap term probe
    // answers that without paying for the keyword query.
    let mut probe: Vec<(Occur, Box<dyn Query>)> = vec![(
        Occur::Must,
        Box::new(TermQuery::new(
            Term::from_field_text(context.fields.kind, KIND_ROUTE),
            IndexRecordOption::Basic,
        )) as Box<dyn Query>,
    )];
    if !context.scopes.is_empty() {
        probe.push((
            Occur::Must,
            exact_any_query(context.fields.domain, context.scopes),
        ));
    }
    if execute_search(
        context.reader,
        context.fields,
        &BooleanQuery::from(probe),
        1,
    )?
    .is_empty()
    {
        return Ok(Arm {
            name: "navigation",
            results: Vec::new(),
        });
    }
    let rows = search_scoped_with(
        context.reader,
        context.index,
        context.fields,
        query_text,
        context.scopes,
        &[KIND_ROUTE.to_owned()],
        &[],
        None,
        limit.clamp(1, 8),
        context.vocab,
    )?;
    let mut results = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for row in &rows {
        // The navigation row names the L2 knowledge in a code span, so the
        // path is already part of the chunk's extracted entities.
        for path in row
            .entities
            .iter()
            .filter(|entity| is_markdown_path(entity))
        {
            let chunks = search_exact_path_with(
                context.reader,
                context.fields,
                Some(&row.domain),
                path,
                SECTIONS_PER_DOCUMENT,
            )?;
            for chunk in chunks {
                if chunk.kind == KIND_EXTERNAL_AUTHORITY {
                    continue;
                }
                if seen.insert(chunk.chunk_id.clone()) {
                    results.push(chunk);
                }
            }
        }
    }
    Ok(Arm {
        name: "navigation",
        results,
    })
}

/// Whether an entity is a domain-relative Markdown path.
fn is_markdown_path(entity: &str) -> bool {
    entity.to_ascii_lowercase().ends_with(".md")
        && (entity.starts_with("memory/")
            || entity.starts_with("tasks/")
            || entity.starts_with("plans/")
            || entity.starts_with("reference/"))
}

/// The link arm: knowledge linked to the seed candidates.
///
/// The seed candidates come from the other arms; their documents are looked up
/// in the link graph, so the arm reaches the knowledge a document declares a
/// dependency on, the knowledge that declares a dependency on it, and the
/// knowledge that mentions it in a body.
pub(crate) fn link_arm(
    context: &RecallContext<'_>,
    seeds: &[Candidate],
    graph: &LinkGraph,
    limit: usize,
) -> Result<Arm> {
    let mut results = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for seed in seeds.iter().take(DEPENDENCY_SEEDS) {
        let document = crate::links::document_key(&seed.result.domain, &seed.result.path);
        let mut related: Vec<String> = graph.dependencies_of(&document).to_vec();
        related.extend(graph.citers_of(&document).iter().cloned());
        related.extend(graph.mentions_of(&document).iter().cloned());
        related.extend(graph.mentioned_by(&document).iter().cloned());
        related.truncate(MAX_RELATED_PER_SEED);
        for target in related {
            let Some((domain, path)) = target.split_once('/') else {
                continue;
            };
            let chunks = search_exact_path_with(
                context.reader,
                context.fields,
                Some(domain),
                path,
                SECTIONS_PER_DOCUMENT,
            )?;
            for chunk in chunks {
                if chunk.kind == KIND_EXTERNAL_AUTHORITY {
                    continue;
                }
                if seen.insert(chunk.chunk_id.clone()) {
                    results.push(chunk);
                }
            }
        }
    }
    results.truncate(limit);
    Ok(Arm {
        name: "link",
        results,
    })
}

/// The knowledge kinds a route candidate can have.
pub(crate) fn candidate_kinds() -> Vec<String> {
    vec![
        KIND_STABLE_FACT.to_owned(),
        KIND_RUNBOOK.to_owned(),
        KIND_TASK_EXPERIENCE.to_owned(),
        KIND_PLAN.to_owned(),
    ]
}

/// Load the link graph of a workspace.
pub(crate) fn load_links(root: &Path, config: &Config) -> LinkGraph {
    crate::links::read(&root.join(&config.links_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(chunk_id: &str, score: f32) -> SearchResult {
        SearchResult {
            score,
            chunk_id: chunk_id.to_owned(),
            domain: "demo".to_owned(),
            kind: KIND_STABLE_FACT.to_owned(),
            path: "memory/a.md".to_owned(),
            heading_path: "事实".to_owned(),
            line_start: 1,
            line_end: 2,
            title: "t".to_owned(),
            entities: Vec::new(),
            entity_terms: Vec::new(),
            environment: Vec::new(),
            lifecycle: Vec::new(),
            source_urls: Vec::new(),
            verified_at: None,
            canonical_ref: None,
            content_hash: "hash".to_owned(),
            citations: 0,
            recall_arms: Vec::new(),
            excerpt: None,
        }
    }

    #[test]
    fn fusion_prefers_candidates_found_by_several_arms() {
        let arms = vec![
            Arm {
                name: "text",
                results: vec![result("a", 10.0), result("b", 9.0)],
            },
            Arm {
                name: "exact",
                results: vec![result("b", 3.0)],
            },
        ];
        let fused = fuse(
            &arms,
            crate::config::default_rrf_k(),
            &crate::config::default_arm_weights(),
        );
        let b = fused
            .iter()
            .find(|candidate| candidate.result.chunk_id == "b")
            .unwrap();
        let a = fused
            .iter()
            .find(|candidate| candidate.result.chunk_id == "a")
            .unwrap();
        assert!(b.rrf > a.rrf);
        assert_eq!(b.arms, vec!["exact", "text"]);
    }

    #[test]
    fn fusion_keeps_one_entry_per_candidate() {
        let arms = vec![
            Arm {
                name: "text",
                results: vec![result("a", 1.0)],
            },
            Arm {
                name: "navigation",
                results: vec![result("a", 1.0)],
            },
        ];
        assert_eq!(
            fuse(
                &arms,
                crate::config::default_rrf_k(),
                &crate::config::default_arm_weights()
            )
            .len(),
            1
        );
    }

    #[test]
    fn identifier_detection_follows_token_shape() {
        assert!(is_identifier("catalog-v3"));
        assert!(is_identifier("k8s_logcenter"));
        assert!(!is_identifier("timeout"));
        assert!(!is_identifier("资源组"));
    }
}
