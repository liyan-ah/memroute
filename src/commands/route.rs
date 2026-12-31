use std::{collections::HashSet, fs, path::Path, time::Instant};

use anyhow::{Result, bail};
use policy_kernel::constants::{
    KIND_EXTERNAL_AUTHORITY, KIND_PLAN, KIND_RUNBOOK, KIND_STABLE_FACT, KIND_TASK_EXPERIENCE,
    PLANS_DIR, TASKS_DIR,
};
use policy_kernel::query::query_terms;
use serde::Serialize;

use crate::{
    cli::{ExcerptMode, RouteArgs},
    commands::plan::load_plan_state,
    config::{Config, enabled_domains, require_domain},
    dependency::{
        DependencyOutput, dependency_level_order, dependency_output, dependency_severity,
        parse_declarations,
    },
    events::{EventLog, RouteInvocationEvent, event_candidates, new_request_id},
    manifest::{manifest_fingerprint, read_manifest},
    search::{Fields, SearchResult, ensure_index, open_index, search_scoped},
    util::{elapsed_millis, epoch_millis, print_output, value_fingerprint},
    vocab::Vocab,
};

#[derive(Debug, Serialize)]
pub(crate) struct TaskBatches {
    task: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    batches: Vec<BatchSummary>,
}

#[derive(Debug, Serialize)]
pub(crate) struct BatchSummary {
    id: String,
    title: String,
}

/// The ranking weights that produced a result.
///
/// The knowledge-kind order is fixed by policy and therefore not listed
/// here; everything the workspace can tune is reported so a reader can
/// reproduce the ordering.
#[derive(Debug, Serialize)]
pub(crate) struct RankingWeights {
    rrf_k: f32,
    recency_half_life_days: f32,
    recency_max_boost: f32,
    citation_max_boost: f32,
    citation_max_count: u16,
    mention_max_boost: f32,
    mention_max_count: u16,
    domain_preference: f32,
    /// Weight of each recall arm in the fusion.
    arm_weights: std::collections::BTreeMap<String, f32>,
}

impl RankingWeights {
    fn of(ranking: &crate::config::RankingConfig) -> Self {
        Self {
            rrf_k: ranking.rrf_k,
            recency_half_life_days: ranking.recency_half_life_days,
            recency_max_boost: ranking.recency_max_boost,
            citation_max_boost: ranking.citation_max_boost,
            citation_max_count: ranking.citation_max_count,
            mention_max_boost: ranking.mention_max_boost,
            mention_max_count: ranking.mention_max_count,
            domain_preference: ranking.domain_preference,
            arm_weights: ranking.arm_weights.clone(),
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct RouteOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
    task: TaskProfile,
    pub(crate) l1_context: Vec<SearchResult>,
    pub(crate) l2_context: Vec<SearchResult>,
    pub(crate) refs: Vec<SearchResult>,
    /// The ranking weights this result was produced with.
    pub(crate) ranking: RankingWeights,
    dependencies: Vec<DependencyOutput>,
    batches: Vec<TaskBatches>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recall: Option<RecallReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vocab: Option<VocabMatchReport>,
    notes: Vec<String>,
}

/// How much of the requested entities and query terms the routed candidates
/// actually cover; used by agents to decide whether to fall back to `list`.
#[derive(Debug, Serialize)]
pub(crate) struct RecallReport {
    entities_total: usize,
    entities_matched: Vec<String>,
    entities_missing: Vec<String>,
    terms_total: usize,
    terms_matched: Vec<String>,
    terms_missing: Vec<String>,
    coverage_percent: usize,
}

/// One synonym pair expanded from a query term at query time.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct SynonymExpansion {
    from: String,
    to: String,
}

/// Dictionary contributions resolved automatically at query time, echoed back so
/// callers can see which entity terms and synonyms the dictionaries added without
/// having to specify `--entities` explicitly (a misspelled explicit entity acts as
/// a hard filter and yields zero candidates).
#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct VocabMatchReport {
    /// Dictionary entity terms found in the query text (longest match first;
    /// terms shadowed by a longer match are dropped).
    entity_terms: Vec<String>,
    /// Synonym pairs expanded from query terms (mirrors the capped query-time
    /// expansion in `search::build_query`).
    synonyms_expanded: Vec<SynonymExpansion>,
    /// Entities passed explicitly via `--entities`.
    explicit_entities: Vec<String>,
}

/// Resolve the dictionary entries the query triggers automatically. The expansion
/// set mirrors what `search::build_query` adds at query time so the report always
/// matches the actual retrieval behavior.
pub(crate) fn vocab_report(
    vocab: &Vocab,
    query: &str,
    explicit_entities: &[String],
) -> Option<VocabMatchReport> {
    let entity_terms = vocab.entity_terms_in(query);
    let mut synonyms_expanded = Vec::new();
    for term in query_terms(query) {
        for to in vocab.synonyms_for(&term) {
            synonyms_expanded.push(SynonymExpansion {
                from: term.clone(),
                to,
            });
        }
    }
    synonyms_expanded.sort_by(|left, right| (&left.from, &left.to).cmp(&(&right.from, &right.to)));
    synonyms_expanded.dedup();
    synonyms_expanded.truncate(12);
    let explicit_entities = explicit_entities.to_vec();
    if entity_terms.is_empty() && synonyms_expanded.is_empty() && explicit_entities.is_empty() {
        return None;
    }
    Some(VocabMatchReport {
        entity_terms,
        synonyms_expanded,
        explicit_entities,
    })
}

#[derive(Debug, Serialize)]
pub(crate) struct TaskProfile {
    domain: String,
    query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    task_id: Option<String>,
    intent: Option<String>,
    entities: Vec<String>,
    environment: Option<String>,
    risk: String,
    scopes: Vec<String>,
}

#[allow(clippy::too_many_lines)]
pub(crate) fn route_command(
    root: &Path,
    config: &Config,
    args: &RouteArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let output = route_output(root, config, args, event_log)?;
    print_output(&output)
}

/// Collect the routed candidates for one request.
///
/// `route` prints the result; `eval` calls this directly so a retrieval
/// regression case runs in the same process as the command it checks.
#[allow(clippy::too_many_lines)]
pub(crate) fn route_output(
    root: &Path,
    config: &Config,
    args: &RouteArgs,
    event_log: Option<&EventLog>,
) -> Result<RouteOutput> {
    let started = Instant::now();
    let plan_mode = !args.lookup;
    if plan_mode && !(3..=8).contains(&args.limit) {
        bail!("route --limit must be between 3 and 8 in plan mode; use --lookup for point lookups");
    }
    if !plan_mode && !(1..=64).contains(&args.limit) {
        bail!("route --limit must be between 1 and 64");
    }
    ensure_index(root, config)?;
    let vocab = Vocab::load(root)?;
    let owning = args.domain.first().cloned();
    let scopes = route_scopes(config, args)?;
    let index = open_index(root, config)?;
    let fields = Fields::from_schema(&index.schema())?;
    let reader = index
        .reader_builder()
        .reload_policy(tantivy::ReloadPolicy::OnCommitWithDelay)
        .try_into()?;
    let query = args.query.join(" ");
    let combined_query = build_route_query(args, &query);
    // The candidate pool per arm is deeper than the requested context, so a
    // candidate that one arm ranks just outside the pool can still win the
    // fused ranking. The floor keeps that depth for small limits: without it a
    // section that no arm ranks inside `limit * 8` becomes invisible to the
    // fusion, even when it would rank high after fusion.
    let candidate_limit = args.limit.saturating_mul(8).max(64);
    let kinds = crate::recall::candidate_kinds();
    // Four arms answer the request in parallel: keyword search, identifier
    // search, the domain navigation table, and the dependency graph. The
    // fused result keeps the arm that produced every candidate, so an agent
    // can see why a section was offered.
    let context = crate::recall::RecallContext {
        index: &index,
        reader: &reader,
        fields: &fields,
        scopes: &scopes,
        vocab: Some(&vocab),
    };
    let text_arm = crate::recall::text_arm(
        &context,
        &combined_query,
        &kinds,
        &args.entities,
        candidate_limit,
    )?;
    let exact_arm = crate::recall::exact_arm(&context, &combined_query, &kinds, candidate_limit)?;
    let navigation_arm = crate::recall::navigation_arm(&context, &combined_query, candidate_limit)?;
    let graph = crate::recall::load_links(root, config);
    let seeds = crate::recall::fuse(
        &[text_arm.clone(), exact_arm.clone(), navigation_arm.clone()],
        config.ranking.rrf_k,
        &config.ranking.arm_weights,
    );
    let link_arm = crate::recall::link_arm(&context, &seeds, &graph, candidate_limit)?;
    let candidates = crate::recall::fuse(
        &[text_arm, exact_arm, navigation_arm, link_arm],
        config.ranking.rrf_k,
        &config.ranking.arm_weights,
    );
    let ranked = rank_route_candidates(candidates, owning.as_deref(), &graph, &config.ranking);
    // The context budget is filled in two passes: confirmed knowledge first
    // (policy: stable facts and runbooks rank ahead of task records and
    // plans), then the task layer with what is left. One slot is reserved for
    // the task layer whenever it has candidates, so a strongly linked task
    // record can never squeeze the knowledge it points at out of the context.
    let mut l1_candidates: Vec<SearchResult> = Vec::new();
    let mut l2_candidates: Vec<SearchResult> = Vec::new();
    for mut result in ranked {
        apply_excerpt_mode(&mut result, args.excerpt);
        if matches!(result.kind.as_str(), KIND_STABLE_FACT | KIND_RUNBOOK) {
            l1_candidates.push(result);
        } else if matches!(result.kind.as_str(), KIND_TASK_EXPERIENCE | KIND_PLAN) {
            l2_candidates.push(result);
        }
    }
    let l1_budget = knowledge_budget(args.limit, l2_candidates.len());
    l1_candidates.truncate(l1_budget);
    let l2_budget = args.limit.saturating_sub(l1_candidates.len());
    l2_candidates.truncate(l2_budget);
    let l1_context = l1_candidates;
    let l2_context = l2_candidates;

    let refs = if args.risk.is_high() {
        let mut refs = search_scoped(
            &index,
            &fields,
            &combined_query,
            &scopes,
            &[KIND_EXTERNAL_AUTHORITY.to_owned()],
            &[],
            None,
            args.limit.saturating_mul(2),
            Some(&vocab),
        )?;
        for result in &mut refs {
            apply_excerpt_mode(result, args.excerpt);
        }
        refs
    } else {
        Vec::new()
    };
    let (dependencies, batches) = if plan_mode {
        (
            route_dependencies(root, config, &l2_context),
            route_batches(root, config, &l2_context),
        )
    } else {
        (Vec::new(), Vec::new())
    };
    let recall = recall_report(args, &query, &l1_context, &l2_context, &refs);
    let vocab_matches = vocab_report(&vocab, &query, &args.entities);
    let mut notes = route_notes(args, &scopes, &refs, &dependencies);
    if let Some(report) = &vocab_matches {
        let expansions = report
            .synonyms_expanded
            .iter()
            .map(|pair| format!("{}->{}", pair.from, pair.to))
            .collect::<Vec<_>>();
        notes.push(format!(
            "Vocabulary auto-match (query-time, no explicit --entities needed): entity terms {:?}, synonym expansions {:?}; explicit --entities {:?} act as a hard filter.",
            report.entity_terms, expansions, report.explicit_entities
        ));
    }
    if let Some(recall) = &recall
        && recall.coverage_percent < 100
    {
        notes.push(format!(
            "Recall incomplete ({}%): missing entities {:?}, missing terms {:?}; consider `memroute list --domain <ws>` as a fallback.",
            recall.coverage_percent, recall.entities_missing, recall.terms_missing
        ));
    }

    // Knowledge-health hints: purely additive notes derived from the feedback
    // event log. They never reorder `l1_context`/`l2_context`, never change a
    // score, and never add or drop a candidate (requirement R-05).
    let health_tally = crate::knowledge_health::tally_from_log(event_log);
    notes.extend(knowledge_health_notes(
        &health_tally,
        l1_context
            .iter()
            .chain(l2_context.iter())
            .chain(refs.iter())
            .collect::<Vec<_>>()
            .as_slice(),
    ));

    let request_id = event_log.map(|_| new_request_id());
    let output = RouteOutput {
        request_id: request_id.clone(),
        task: TaskProfile {
            domain: owning.unwrap_or_default(),
            query,
            task_id: args.task_id.clone(),
            intent: args.intent.clone(),
            entities: args.entities.clone(),
            environment: args.environment.clone(),
            risk: format!("{:?}", args.risk).to_lowercase(),
            scopes,
        },
        l1_context,
        l2_context,
        refs,
        ranking: RankingWeights::of(&config.ranking),
        dependencies,
        batches,
        recall,
        vocab: vocab_matches,
        notes,
    };
    if let (Some(event_log), Some(request_id)) = (event_log, &request_id) {
        let manifest = read_manifest(&root.join(&config.manifest_path))?;
        event_log.append(&RouteInvocationEvent {
            schema_version: 1,
            event_type: "route_invoked".to_owned(),
            timestamp_epoch_millis: epoch_millis(),
            request_id: request_id.clone(),
            task_id: output
                .task
                .task_id
                .as_ref()
                .map(|value| value_fingerprint(value)),
            domain: output.task.domain.clone(),
            intent_fingerprint: output
                .task
                .intent
                .as_ref()
                .map(|value| value_fingerprint(value)),
            risk: output.task.risk.clone(),
            scopes: output.task.scopes.clone(),
            duration_millis: elapsed_millis(started),
            index_fingerprint: manifest_fingerprint(&manifest),
            l1_context: event_candidates(&output.l1_context),
            l2_context: event_candidates(&output.l2_context),
            refs: event_candidates(&output.refs),
        })?;
    }
    if let Some(session_id) = &args.session
        && let Some(request_id) = &request_id
    {
        crate::commands::session::record_route_request(root, session_id, request_id)?;
    }
    Ok(output)
}

/// Compute entity/term coverage of the routed candidates so agents can judge
/// whether to trust the recall or fall back to `list`.
pub(crate) fn recall_report(
    args: &RouteArgs,
    query: &str,
    l1_context: &[SearchResult],
    l2_context: &[SearchResult],
    refs: &[SearchResult],
) -> Option<RecallReport> {
    let entities = args.entities.clone();
    let terms = query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|term| !term.is_empty())
        .collect::<Vec<_>>();
    if entities.is_empty() && terms.is_empty() {
        return None;
    }
    let mut haystack = String::new();
    for result in l1_context.iter().chain(l2_context).chain(refs) {
        haystack.push_str(&result.heading_path.to_lowercase());
        haystack.push(' ');
        haystack.push_str(&result.title.to_lowercase());
        haystack.push(' ');
        haystack.push_str(&result.entities.join(" ").to_lowercase());
        haystack.push(' ');
        if let Some(excerpt) = &result.excerpt {
            haystack.push_str(&excerpt.to_lowercase());
            haystack.push(' ');
        }
    }
    let mut entities_matched = Vec::new();
    let mut entities_missing = Vec::new();
    for entity in &entities {
        if haystack.contains(&entity.to_lowercase()) {
            entities_matched.push(entity.clone());
        } else {
            entities_missing.push(entity.clone());
        }
    }
    let mut terms_matched = Vec::new();
    let mut terms_missing = Vec::new();
    for term in &terms {
        if haystack.contains(term) {
            terms_matched.push(term.clone());
        } else {
            terms_missing.push(term.clone());
        }
    }
    let total = entities.len() + terms.len();
    let matched = entities_matched.len() + terms_matched.len();
    let coverage_percent = matched
        .checked_mul(100)
        .and_then(|matched| matched.checked_div(total))
        .unwrap_or(100);
    Some(RecallReport {
        entities_total: entities.len(),
        entities_matched,
        entities_missing,
        terms_total: terms.len(),
        terms_matched,
        terms_missing,
        coverage_percent,
    })
}

/// Strip section excerpts when navigation-only output is requested.
pub(crate) fn apply_excerpt_mode(result: &mut SearchResult, mode: ExcerptMode) {
    if mode == ExcerptMode::None {
        result.excerpt = None;
    }
}

pub(crate) fn route_scopes(config: &Config, args: &RouteArgs) -> Result<Vec<String>> {
    if args.domain.is_empty() {
        return Ok(enabled_domains(config)
            .map(|domain| domain.name.clone())
            .collect());
    }
    let mut scopes = Vec::new();
    for domain in &args.domain {
        require_domain(config, domain)?;
        if !scopes.contains(domain) {
            scopes.push(domain.clone());
        }
    }
    Ok(scopes)
}

/// Build the additive knowledge-health notes for the routed candidates.
///
/// Pure: it reads the tally and the already-ranked candidates, never reorders
/// them, and never touches a score (requirement R-05).
pub(crate) fn knowledge_health_notes(
    tally: &crate::knowledge_health::HealthTally,
    candidates: &[&SearchResult],
) -> Vec<String> {
    let mut notes = Vec::new();
    for result in candidates {
        if let Some(hint) = tally
            .get(&result.chunk_id)
            .and_then(crate::knowledge_health::route_hint)
        {
            notes.push(format!(
                "Knowledge health hint for `{path}` ({heading}): {hint}",
                path = result.path,
                heading = result.heading_path,
            ));
        }
    }
    notes
}

pub(crate) fn route_notes(
    args: &RouteArgs,
    scopes: &[String],
    refs: &[SearchResult],
    dependencies: &[DependencyOutput],
) -> Vec<String> {
    let mut notes = vec![
        "MemRoute returns routing evidence only. Read the cited source section before treating a result as fact."
            .to_owned(),
        format!(
            "Context is limited to {} section(s); stable facts and runbooks rank ahead of task experience and plans.",
            args.limit
        ),
    ];
    if args.lookup {
        notes.push(
            "Lookup mode returns semantic matches without plan policy or dependency assembly."
                .to_owned(),
        );
    }
    if args.excerpt == ExcerptMode::None {
        notes.push(
            "Navigation-only mode: excerpts omitted; read the cited source section for content."
                .to_owned(),
        );
    }
    if args.risk.is_high() {
        notes.push(
            "High-risk route: verify the returned Ref (external authority) entries against the original system before changing production, permissions, deletion, migration, or data state."
                .to_owned(),
        );
        if refs.is_empty() {
            notes.push(
                "No explicit external authority was indexed. Use the owning domain AGENTS.md and source documents to locate an original authority before acting."
                    .to_owned(),
            );
        }
    }
    if !args.lookup {
        if dependencies.is_empty() {
            notes.push(
                "No task-level dependencies were extracted from the routed L2 documents; confirmed declarations are required before plans can auto-reuse."
                    .to_owned(),
            );
        }
        for dependency in dependencies {
            if matches!(dependency.status.as_str(), "CHANGED" | "BROKEN") {
                notes.push(format!(
                    "Dependency {} is {}: {}",
                    dependency.target, dependency.status, dependency.declared_by
                ));
            }
        }
        let undeclared = dependencies
            .iter()
            .filter(|dependency| dependency.status == "UNDECLARED")
            .count();
        if undeclared > 0 {
            notes.push(format!(
                "{undeclared} dependency(ies) are UNDECLARED (no snapshot); their current fingerprints are shown but plans must not auto-reuse them.",
            ));
        }
    }
    if scopes.len() > 1 {
        notes.push(format!(
            "Search scope expanded explicitly to: {}.",
            scopes.join(", ")
        ));
    }
    notes
}

/// Extract dependencies declared by the routed L2 documents, sorted in
/// confirmation order (abnormal first, then load order).
pub(crate) fn route_dependencies(
    root: &Path,
    config: &Config,
    l2_context: &[SearchResult],
) -> Vec<DependencyOutput> {
    let mut dependencies = Vec::new();
    let mut seen = HashSet::new();
    for result in l2_context {
        if !matches!(result.kind.as_str(), KIND_TASK_EXPERIENCE | KIND_PLAN) {
            continue;
        }
        let Ok(domain) = require_domain(config, &result.domain) else {
            continue;
        };
        let domain_root = root.join(&domain.path);
        let document_path = domain_root.join(&result.path);
        let Ok(content) = fs::read_to_string(&document_path) else {
            continue;
        };
        let scenario = scenario_of(&result.path);
        let state = scenario
            .as_ref()
            .and_then(|scenario| load_plan_state(root, &result.domain, scenario));
        for declaration in parse_declarations(&content) {
            if !seen.insert((result.domain.clone(), declaration.target.clone())) {
                continue;
            }
            let expected = state
                .as_ref()
                .and_then(|state| state.expected_sha256(&declaration.target));
            let mut dependency = dependency_output(
                &declaration,
                &domain_root,
                &result.path,
                expected.as_deref(),
            );
            dependency.rank = 0;
            dependencies.push(dependency);
        }
    }
    dependencies.sort_by(|left, right| {
        (
            dependency_severity(&left.status),
            dependency_level_order(&left.level),
            left.target.clone(),
        )
            .cmp(&(
                dependency_severity(&right.status),
                dependency_level_order(&right.level),
                right.target.clone(),
            ))
    });
    for (index, dependency) in dependencies.iter_mut().enumerate() {
        dependency.rank = index + 1;
    }
    dependencies
}

/// Batch summaries declared in `tasks/<task>/batch.md` (`## 批次 N：<标题>`; legacy `batches.md` fallback).
pub(crate) fn route_batches(
    root: &Path,
    config: &Config,
    l2_context: &[SearchResult],
) -> Vec<TaskBatches> {
    let mut output = Vec::new();
    let mut seen = HashSet::new();
    for result in l2_context {
        if result.kind != KIND_TASK_EXPERIENCE {
            continue;
        }
        let Some(task) = task_name_of(&result.path) else {
            continue;
        };
        if !seen.insert(task.clone()) {
            continue;
        }
        let Ok(domain) = require_domain(config, &result.domain) else {
            continue;
        };
        let batches = crate::commands::batch::task_batch_summaries(&root.join(&domain.path), &task)
            .into_iter()
            .map(|(id, title)| BatchSummary { id, title })
            .collect();
        output.push(TaskBatches { task, batches });
    }
    output
}

pub(crate) fn task_name_of(path: &str) -> Option<String> {
    let mut parts = path.split('/');
    match (parts.next(), parts.next()) {
        (Some(TASKS_DIR), Some(name)) => Some(name.to_owned()),
        _ => None,
    }
}

pub(crate) fn scenario_of(path: &str) -> Option<String> {
    let mut parts = path.split('/');
    match (parts.next(), parts.next()) {
        (Some(TASKS_DIR | PLANS_DIR), Some(name)) => Some(name.to_owned()),
        _ => None,
    }
}

pub(crate) fn build_route_query(args: &RouteArgs, query: &str) -> String {
    let generic_entities = args
        .entities
        .iter()
        .filter_map(|entity| entity.rsplit_once('-').map(|(prefix, _)| prefix.to_owned()))
        .collect::<Vec<_>>()
        .join(" ");
    [
        Some(query),
        args.intent.as_deref(),
        args.environment.as_deref(),
        (!args.entities.is_empty())
            .then(|| args.entities.join(" "))
            .as_deref(),
        (!generic_entities.is_empty()).then_some(generic_entities.as_str()),
    ]
    .into_iter()
    .flatten()
    .filter(|part| !part.trim().is_empty())
    .collect::<Vec<_>>()
    .join(" ")
}

pub(crate) fn rank_route_candidates(
    candidates: Vec<crate::recall::Candidate>,
    owning_domain: Option<&str>,
    graph: &crate::links::LinkGraph,
    ranking: &crate::config::RankingConfig,
) -> Vec<SearchResult> {
    let mut scored = candidates
        .into_iter()
        .map(|candidate| {
            let kind_factor = match candidate.result.kind.as_str() {
                KIND_RUNBOOK => 0.95,
                KIND_PLAN => 0.8,
                KIND_TASK_EXPERIENCE => 0.7,
                _ => 1.0,
            };
            let domain_factor =
                if owning_domain.is_some_and(|domain| candidate.result.domain == domain) {
                    1.0
                } else {
                    ranking.domain_preference
                };
            let recency_factor = recency_factor(candidate.result.verified_at.as_deref(), ranking);
            let document =
                crate::links::document_key(&candidate.result.domain, &candidate.result.path);
            let citation_count = graph.citation_count(&document);
            let mention_count = graph.mentions.get(&document).copied().unwrap_or_default();
            let citations = u16::try_from(citation_count).unwrap_or(u16::MAX);
            let mentions = u16::try_from(mention_count).unwrap_or(u16::MAX);
            let citation_boost =
                ranking.citation_max_boost * f32::from(citations.min(ranking.citation_max_count));
            let mention_boost =
                ranking.mention_max_boost * f32::from(mentions.min(ranking.mention_max_count));
            let citation_factor = 1.0 + citation_boost + mention_boost;
            let fused = candidate.rrf * 1000.0;
            let weighted = fused * kind_factor * domain_factor * recency_factor * citation_factor;
            let score = weighted + candidate.keyword_score.min(10.0);
            let mut result = candidate.result;
            result.score = score;
            result.citations = citation_count;
            result.recall_arms = candidate
                .arms
                .iter()
                .map(|arm| (*arm).to_owned())
                .collect::<Vec<_>>();
            (score, result)
        })
        .collect::<Vec<_>>();
    scored.sort_by(|left, right| right.0.total_cmp(&left.0));
    let mut seen = HashSet::new();
    // The budget is applied when the context is split into the knowledge
    // and the task layer; truncating here would drop the knowledge that a
    // strongly linked task record pushed past the limit.
    scored
        .into_iter()
        .filter_map(|(_, result)| {
            let key = format!("{}:{}:{}", result.domain, result.path, result.heading_path);
            seen.insert(key).then_some(result)
        })
        .collect()
}

/// How many slots the knowledge layer may use inside the context budget.
///
/// The task layer keeps one slot whenever it has candidates, so a strongly
/// linked task record can never squeeze the knowledge it points at out of the
/// context.
pub(crate) const fn knowledge_budget(limit: usize, task_candidates: usize) -> usize {
    if task_candidates == 0 {
        limit
    } else {
        limit.saturating_sub(1)
    }
}

/// Ranking factor for how recently a section was verified.
///
/// A section verified today is worth more than one verified a year ago, but
/// the factor never demotes a section below the neutral weight: freshness
/// breaks ties, it does not hide knowledge.
pub(crate) fn recency_factor(
    verified_at: Option<&str>,
    ranking: &crate::config::RankingConfig,
) -> f32 {
    let Some(verified_at) = verified_at else {
        return 1.0;
    };
    let Some(age) = crate::commands::audit::days_since(verified_at) else {
        return 1.0;
    };
    if age <= 0 {
        return 1.0 + ranking.recency_max_boost;
    }
    let age = f32::from(u16::try_from(age.clamp(0, i64::from(u16::MAX))).unwrap_or(u16::MAX));
    let decay = 1.0 - age / ranking.recency_half_life_days;
    let boost = ranking.recency_max_boost * decay;
    (1.0 + boost).max(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{ExcerptMode, Risk};

    fn route_args(query: Vec<&str>) -> RouteArgs {
        RouteArgs {
            query: query.into_iter().map(str::to_owned).collect(),
            domain: Vec::new(),
            intent: None,
            entities: Vec::new(),
            environment: None,
            risk: Risk::Normal,
            lookup: false,
            excerpt: ExcerptMode::Full,
            session: None,
            limit: 6,
            task_id: None,
        }
    }

    #[test]
    fn recall_report_marks_missing_entities_and_terms() {
        let args = RouteArgs {
            entities: vec!["present-entity".to_owned(), "absent-entity".to_owned()],
            ..route_args(vec!["alpha"])
        };
        let result = SearchResult {
            score: 1.0,
            chunk_id: "chunk_a".to_owned(),
            domain: "demo".to_owned(),
            kind: KIND_STABLE_FACT.to_owned(),
            path: "memory/a.md".to_owned(),
            heading_path: "alpha heading".to_owned(),
            line_start: 1,
            line_end: 2,
            title: "alpha title".to_owned(),
            entities: vec!["present-entity".to_owned()],
            entity_terms: vec![],
            environment: vec![],
            lifecycle: vec![],
            source_urls: vec![],
            verified_at: None,
            canonical_ref: None,
            content_hash: String::new(),
            citations: 0,
            recall_arms: Vec::new(),
            excerpt: Some("alpha body".to_owned()),
        };
        let recall = recall_report(&args, "alpha gamma", &[result], &[], &[]).unwrap();
        assert_eq!(recall.entities_total, 2);
        assert_eq!(recall.entities_matched, vec!["present-entity"]);
        assert_eq!(recall.entities_missing, vec!["absent-entity"]);
        assert_eq!(recall.terms_matched, vec!["alpha"]);
        assert_eq!(recall.terms_missing, vec!["gamma"]);
        assert!(recall.coverage_percent < 100);
    }

    #[test]
    fn recall_report_is_none_without_entities_or_terms() {
        let args = route_args(vec![""]);
        assert!(recall_report(&args, "", &[], &[], &[]).is_none());
    }

    #[test]
    fn excerpt_none_strips_excerpt_and_full_keeps_it() {
        let mut result = SearchResult {
            score: 1.0,
            chunk_id: "chunk_a".to_owned(),
            domain: "demo".to_owned(),
            kind: KIND_STABLE_FACT.to_owned(),
            path: "memory/a.md".to_owned(),
            heading_path: "Fact".to_owned(),
            line_start: 1,
            line_end: 2,
            title: "Fact".to_owned(),
            entities: vec![],
            entity_terms: vec![],
            environment: vec![],
            lifecycle: vec![],
            source_urls: vec![],
            verified_at: None,
            canonical_ref: None,
            content_hash: String::new(),
            citations: 0,
            recall_arms: Vec::new(),
            excerpt: Some("body text".to_owned()),
        };
        apply_excerpt_mode(&mut result, ExcerptMode::Full);
        assert_eq!(result.excerpt.as_deref(), Some("body text"));
        apply_excerpt_mode(&mut result, ExcerptMode::None);
        assert!(result.excerpt.is_none());
    }

    #[test]
    fn route_query_joins_positional_terms_in_order() {
        let args = route_args(vec![
            "iox-worker-shared-51",
            "hl10",
            "jemalloc worker memory",
        ]);
        let query = args.query.join(" ");
        assert_eq!(query, "iox-worker-shared-51 hl10 jemalloc worker memory");
        assert_eq!(build_route_query(&args, &query), query);
    }

    #[test]
    fn route_query_appends_structured_fields_after_query_terms() {
        let mut args = route_args(vec!["jemalloc", "worker", "memory"]);
        args.intent = Some("investigate".to_owned());
        args.entities = vec!["iox-worker-shared-51".to_owned()];
        let query = args.query.join(" ");
        assert_eq!(
            build_route_query(&args, &query),
            "jemalloc worker memory investigate iox-worker-shared-51 iox-worker-shared"
        );
    }

    fn candidate(chunk_id: &str, kind: &str, path: &str) -> crate::recall::Candidate {
        crate::recall::Candidate {
            result: SearchResult {
                score: 0.0,
                chunk_id: chunk_id.to_owned(),
                domain: "demo".to_owned(),
                kind: kind.to_owned(),
                path: path.to_owned(),
                heading_path: "Section".to_owned(),
                line_start: 1,
                line_end: 10,
                title: "Section".to_owned(),
                entities: vec![],
                entity_terms: vec![],
                environment: vec![],
                lifecycle: vec![],
                source_urls: vec![],
                verified_at: None,
                canonical_ref: None,
                content_hash: String::new(),
                citations: 0,
                recall_arms: vec![],
                excerpt: None,
            },
            arms: vec!["text"],
            rrf: 1.0 / 61.0,
            keyword_score: 0.0,
        }
    }

    #[test]
    fn route_ranking_prefers_stable_knowledge_over_task_experience() {
        let candidates = vec![
            candidate("chunk_demo_task", KIND_TASK_EXPERIENCE, "tasks/a/task.md"),
            candidate("chunk_demo_fact", KIND_STABLE_FACT, "memory/topic.md"),
        ];
        let graph = crate::links::LinkGraph::default();
        let ranking = crate::config::RankingConfig::default();
        let ranked = rank_route_candidates(candidates, None, &graph, &ranking);
        assert_eq!(ranked[0].kind, KIND_STABLE_FACT);
    }

    #[test]
    fn route_ranking_reports_arms_and_citation_count() {
        let mut graph = crate::links::LinkGraph::default();
        graph.citations.insert("demo/memory/topic.md".to_owned(), 3);
        let candidates = vec![candidate(
            "chunk_demo_fact",
            KIND_STABLE_FACT,
            "memory/topic.md",
        )];
        let ranking = crate::config::RankingConfig::default();
        let ranked = rank_route_candidates(candidates, None, &graph, &ranking);
        assert_eq!(ranked[0].citations, 3);
        assert_eq!(ranked[0].recall_arms, vec!["text"]);
    }

    #[test]
    fn citation_and_domain_weights_are_configurable() {
        let mut graph = crate::links::LinkGraph::default();
        graph.citations.insert("demo/memory/cited.md".to_owned(), 3);
        let candidates = vec![
            candidate("chunk_plain", KIND_STABLE_FACT, "memory/plain.md"),
            candidate("chunk_cited", KIND_STABLE_FACT, "memory/cited.md"),
        ];
        let ranking = crate::config::RankingConfig::default();
        let ranked = rank_route_candidates(candidates.clone(), Some("demo"), &graph, &ranking);
        assert_eq!(ranked[0].chunk_id, "chunk_cited");

        // Without the citation boost the two candidates tie.
        let flat = crate::config::RankingConfig {
            citation_max_boost: 0.0,
            ..crate::config::RankingConfig::default()
        };
        let ranked = rank_route_candidates(candidates, Some("demo"), &graph, &flat);
        assert!((ranked[0].score - ranked[1].score).abs() < 0.001);
    }

    #[test]
    fn knowledge_budget_keeps_a_slot_for_the_task_layer() {
        // Without task candidates the knowledge layer may use the whole budget.
        assert_eq!(knowledge_budget(5, 0), 5);
        // With task candidates one slot is reserved for them.
        assert_eq!(knowledge_budget(5, 3), 4);
        assert_eq!(knowledge_budget(1, 1), 0);
    }

    #[test]
    fn recency_factor_rewards_fresh_knowledge_and_never_demotes() {
        let ranking = crate::config::RankingConfig::default();
        let fresh = recency_factor(Some("2999-01-01"), &ranking);
        let stale = recency_factor(Some("2000-01-01"), &ranking);
        let unknown = recency_factor(None, &ranking);
        assert!(fresh > 1.0);
        assert_eq!(stale, 1.0);
        assert_eq!(unknown, 1.0);
    }

    #[test]
    fn vocab_report_detects_entity_terms_and_synonym_expansions() {
        let vocab = Vocab {
            entities: vec!["influxdb".to_owned()],
            synonyms: vec![vec!["mke".to_owned(), "influxdb".to_owned()]],
        };
        let report = vocab_report(&vocab, "mke cluster load check", &[]).unwrap();
        // "influxdb" does not appear in the query, so no entity term matches;
        // the synonym pair mke -> influxdb IS expanded at query time.
        assert_eq!(report.entity_terms, Vec::<String>::new());
        assert_eq!(
            report.synonyms_expanded,
            vec![SynonymExpansion {
                from: "mke".to_owned(),
                to: "influxdb".to_owned()
            }]
        );
        assert_eq!(report.explicit_entities, Vec::<String>::new());
    }

    #[test]
    fn vocab_report_reports_entity_terms_present_in_query() {
        let vocab = Vocab {
            entities: vec!["iox-router".to_owned()],
            ..Default::default()
        };
        let report = vocab_report(&vocab, "check iox-router write failures", &[]).unwrap();
        assert_eq!(report.entity_terms, vec!["iox-router"]);
        assert_eq!(report.synonyms_expanded, Vec::<SynonymExpansion>::new());
    }

    #[test]
    fn vocab_report_echoes_explicit_entities_without_dictionary_hits() {
        let vocab = Vocab::default();
        let report = vocab_report(
            &vocab,
            "nothing relevant",
            &["iox-worker-shared-51".to_owned()],
        )
        .unwrap();
        assert_eq!(report.entity_terms, Vec::<String>::new());
        assert_eq!(report.synonyms_expanded, Vec::<SynonymExpansion>::new());
        assert_eq!(report.explicit_entities, vec!["iox-worker-shared-51"]);
    }

    #[test]
    fn vocab_report_is_none_without_matches_or_explicit_entities() {
        let vocab = Vocab::default();
        assert!(vocab_report(&vocab, "completely unrelated query", &[]).is_none());
    }

    #[test]
    fn knowledge_health_notes_are_additive_and_never_reorder_candidates() {
        use crate::knowledge_health::{ChunkHealth, HealthTally};

        let candidate = |chunk_id: &str, score: f32| SearchResult {
            score,
            chunk_id: chunk_id.to_owned(),
            domain: "demo".to_owned(),
            kind: KIND_STABLE_FACT.to_owned(),
            path: format!("memory/{chunk_id}.md"),
            heading_path: "Section".to_owned(),
            line_start: 1,
            line_end: 2,
            title: "Section".to_owned(),
            entities: vec![],
            entity_terms: vec![],
            environment: vec![],
            lifecycle: vec![],
            source_urls: vec![],
            verified_at: None,
            canonical_ref: None,
            content_hash: String::new(),
            citations: 0,
            recall_arms: Vec::new(),
            excerpt: None,
        };
        let ranked = [
            candidate("chunk_first", 9.0),
            candidate("chunk_second", 4.0),
        ];
        let mut tally = HealthTally::new();
        tally.insert(
            "chunk_first".to_owned(),
            ChunkHealth {
                rejected: 4,
                ..ChunkHealth::default()
            },
        );

        let before: Vec<&str> = ranked.iter().map(|r| r.chunk_id.as_str()).collect();
        let references: Vec<&SearchResult> = ranked.iter().collect();
        let notes = knowledge_health_notes(&tally, &references);
        let after: Vec<&str> = ranked.iter().map(|r| r.chunk_id.as_str()).collect();

        assert_eq!(before, after, "hints must not reorder the candidate list");
        assert_eq!(notes.len(), 1, "only the rejected chunk gets a hint");
        assert!(notes[0].contains("memory/chunk_first.md"));
        assert!(notes[0].contains("rejected 4"));
    }
}
