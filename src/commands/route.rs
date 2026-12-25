use std::{collections::HashSet, fs, path::Path, time::Instant};

use anyhow::{Result, bail};
use policy_kernel::constants::{
    KIND_EXTERNAL_AUTHORITY, KIND_PLAN, KIND_RUNBOOK, KIND_STABLE_FACT, KIND_TASK_EXPERIENCE,
    PLANS_DIR, TASKS_DIR,
};
use serde::Serialize;

use crate::{
    cli::{ExcerptMode, RouteArgs},
    commands::plan::load_plan_state,
    config::{Config, enabled_workspaces, require_workspace},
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

#[derive(Debug, Serialize)]
pub(crate) struct RouteOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
    task: TaskProfile,
    l1_context: Vec<SearchResult>,
    l2_context: Vec<SearchResult>,
    refs: Vec<SearchResult>,
    dependencies: Vec<DependencyOutput>,
    batches: Vec<TaskBatches>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recall: Option<RecallReport>,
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

#[derive(Debug, Serialize)]
pub(crate) struct TaskProfile {
    workspace: String,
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
    args: RouteArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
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
    let owning = args.workspace.first().cloned();
    let scopes = route_scopes(config, &args)?;
    let index = open_index(root, config)?;
    let fields = Fields::from_schema(&index.schema())?;
    let query = args.query.join(" ");
    let combined_query = build_route_query(&args, &query);
    let candidates = search_scoped(
        &index,
        &fields,
        &combined_query,
        &scopes,
        &[
            KIND_STABLE_FACT.to_owned(),
            KIND_RUNBOOK.to_owned(),
            KIND_TASK_EXPERIENCE.to_owned(),
            KIND_PLAN.to_owned(),
        ],
        &args.entities,
        None,
        args.limit.saturating_mul(8),
        Some(&vocab),
    )?;
    let ranked = rank_route_candidates(candidates, owning.as_deref(), args.limit);
    let mut l1_context = Vec::new();
    let mut l2_context = Vec::new();
    let mut total = 0usize;
    for mut result in ranked {
        if total >= args.limit {
            break;
        }
        apply_excerpt_mode(&mut result, args.excerpt);
        let l1_candidate = matches!(result.kind.as_str(), KIND_STABLE_FACT | KIND_RUNBOOK);
        let l2_candidate = matches!(result.kind.as_str(), KIND_TASK_EXPERIENCE | KIND_PLAN);
        if l1_candidate && l1_context.len() < args.limit {
            l1_context.push(result);
            total += 1;
        } else if l2_candidate && l2_context.len() < args.limit {
            l2_context.push(result);
            total += 1;
        }
    }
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
    let recall = recall_report(&args, &query, &l1_context, &l2_context, &refs);
    let mut notes = route_notes(&args, &scopes, &refs, &dependencies);
    if let Some(recall) = &recall
        && recall.coverage_percent < 100
    {
        notes.push(format!(
            "Recall incomplete ({}%): missing entities {:?}, missing terms {:?}; consider `memroute list --workspace <ws>` as a fallback.",
            recall.coverage_percent, recall.entities_missing, recall.terms_missing
        ));
    }

    let request_id = event_log.map(|_| new_request_id());
    let output = RouteOutput {
        request_id: request_id.clone(),
        task: TaskProfile {
            workspace: owning.unwrap_or_default(),
            query,
            task_id: args.task_id,
            intent: args.intent,
            entities: args.entities,
            environment: args.environment,
            risk: format!("{:?}", args.risk).to_lowercase(),
            scopes,
        },
        l1_context,
        l2_context,
        refs,
        dependencies,
        batches,
        recall,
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
            workspace: output.task.workspace.clone(),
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
    print_output(&output)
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
    if args.workspace.is_empty() {
        return Ok(enabled_workspaces(config)
            .map(|workspace| workspace.name.clone())
            .collect());
    }
    let mut scopes = Vec::new();
    for workspace in &args.workspace {
        require_workspace(config, workspace)?;
        if !scopes.contains(workspace) {
            scopes.push(workspace.clone());
        }
    }
    Ok(scopes)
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
                "No explicit external authority was indexed. Use the owning workspace AGENTS.md and source documents to locate an original authority before acting."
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
        let Ok(workspace) = require_workspace(config, &result.workspace) else {
            continue;
        };
        let workspace_root = root.join(&workspace.path);
        let document_path = workspace_root.join(&result.path);
        let Ok(content) = fs::read_to_string(&document_path) else {
            continue;
        };
        let scenario = scenario_of(&result.path);
        let state = scenario
            .as_ref()
            .and_then(|scenario| load_plan_state(root, &result.workspace, scenario));
        for declaration in parse_declarations(&content) {
            if !seen.insert((result.workspace.clone(), declaration.target.clone())) {
                continue;
            }
            let expected = state
                .as_ref()
                .and_then(|state| state.expected_sha256(&declaration.target));
            let mut dependency = dependency_output(
                &declaration,
                &workspace_root,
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
        let Ok(workspace) = require_workspace(config, &result.workspace) else {
            continue;
        };
        let batches =
            crate::commands::batch::task_batch_summaries(&root.join(&workspace.path), &task)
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
    candidates: Vec<SearchResult>,
    owning_workspace: Option<&str>,
    limit: usize,
) -> Vec<SearchResult> {
    let mut scored = candidates
        .into_iter()
        .map(|result| {
            let kind_bonus = match result.kind.as_str() {
                KIND_STABLE_FACT => 60.0,
                KIND_RUNBOOK => 45.0,
                KIND_PLAN => 20.0,
                KIND_TASK_EXPERIENCE => 5.0,
                _ => 0.0,
            };
            let workspace_bonus =
                if owning_workspace.is_some_and(|workspace| result.workspace == workspace) {
                    20.0
                } else {
                    0.0
                };
            (result.score + kind_bonus + workspace_bonus, result)
        })
        .collect::<Vec<_>>();
    scored.sort_by(|left, right| right.0.total_cmp(&left.0));
    let mut seen = HashSet::new();
    scored
        .into_iter()
        .filter_map(|(_, result)| {
            let key = format!(
                "{}:{}:{}",
                result.workspace, result.path, result.heading_path
            );
            seen.insert(key).then_some(result)
        })
        .take(limit)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{ExcerptMode, Risk};

    fn route_args(query: Vec<&str>) -> RouteArgs {
        RouteArgs {
            query: query.into_iter().map(str::to_owned).collect(),
            workspace: Vec::new(),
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
            workspace: "demo".to_owned(),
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
            workspace: "demo".to_owned(),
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

    #[test]
    fn route_ranking_prefers_navigated_stable_knowledge() {
        let candidates = vec![
            SearchResult {
                score: 40.0,
                chunk_id: "chunk_demo_task".to_owned(),
                workspace: "demo".to_owned(),
                kind: KIND_TASK_EXPERIENCE.to_owned(),
                path: "tasks/a/task.md".to_owned(),
                heading_path: "Task".to_owned(),
                line_start: 1,
                line_end: 10,
                title: "Task".to_owned(),
                entities: vec![],
                entity_terms: vec![],
                environment: vec![],
                lifecycle: vec![],
                source_urls: vec![],
                verified_at: None,
                canonical_ref: None,
                content_hash: String::new(),
                excerpt: None,
            },
            SearchResult {
                score: 50.0,
                chunk_id: "chunk_demo_fact".to_owned(),
                workspace: "demo".to_owned(),
                kind: KIND_STABLE_FACT.to_owned(),
                path: "memory/topic.md".to_owned(),
                heading_path: "Fact".to_owned(),
                line_start: 1,
                line_end: 10,
                title: "Fact".to_owned(),
                entities: vec![],
                entity_terms: vec![],
                environment: vec![],
                lifecycle: vec![],
                source_urls: vec![],
                verified_at: None,
                canonical_ref: None,
                content_hash: String::new(),
                excerpt: None,
            },
        ];
        let ranked = rank_route_candidates(candidates, None, 2);
        assert_eq!(ranked[0].kind, KIND_STABLE_FACT);
    }
}
