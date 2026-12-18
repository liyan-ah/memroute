use std::{collections::HashSet, fs, path::Path, time::Instant};

use anyhow::{Result, bail};
use policy_kernel::{
    constants::{
        KIND_EXTERNAL_AUTHORITY, KIND_PLAN, KIND_RUNBOOK, KIND_STABLE_FACT, KIND_TASK_EXPERIENCE,
        PLANS_DIR, TASKS_DIR,
    },
    heading::markdown_headings,
};
use serde::Serialize;

use crate::{
    cli::RouteArgs,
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
    notes: Vec<String>,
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
    let combined_query = build_route_query(&args);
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
    for result in ranked {
        if total >= args.limit {
            break;
        }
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
        search_scoped(
            &index,
            &fields,
            &combined_query,
            &scopes,
            &[KIND_EXTERNAL_AUTHORITY.to_owned()],
            &[],
            None,
            args.limit.saturating_mul(2),
            Some(&vocab),
        )?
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
    let notes = route_notes(&args, &scopes, &refs, &dependencies);

    let request_id = event_log.map(|_| new_request_id());
    let output = RouteOutput {
        request_id: request_id.clone(),
        task: TaskProfile {
            workspace: owning.unwrap_or_default(),
            query: args.query,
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
        notes,
    };
    if let (Some(event_log), Some(request_id)) = (event_log, request_id) {
        let manifest = read_manifest(&root.join(&config.manifest_path))?;
        event_log.append(&RouteInvocationEvent {
            schema_version: 1,
            event_type: "route_invoked".to_owned(),
            timestamp_epoch_millis: epoch_millis(),
            request_id,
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
    print_output(&output)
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

/// Batch summaries declared in `tasks/<task>/batches.md` (`## <id> <title>`).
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
        let batches_path = root
            .join(&workspace.path)
            .join(TASKS_DIR)
            .join(&task)
            .join("batches.md");
        let batches = if batches_path.is_file() {
            parse_batch_summaries(&batches_path)
        } else {
            Vec::new()
        };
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

pub(crate) fn parse_batch_summaries(path: &Path) -> Vec<BatchSummary> {
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    markdown_headings(&content.lines().collect::<Vec<_>>())
        .into_iter()
        .filter(|heading| heading.level == 2)
        .map(|heading| {
            let (id, title) = heading
                .title
                .split_once(' ')
                .unwrap_or((heading.title.as_str(), ""));
            BatchSummary {
                id: id.to_owned(),
                title: title.trim().to_owned(),
            }
        })
        .collect()
}

pub(crate) fn build_route_query(args: &RouteArgs) -> String {
    let generic_entities = args
        .entities
        .iter()
        .filter_map(|entity| entity.rsplit_once('-').map(|(prefix, _)| prefix.to_owned()))
        .collect::<Vec<_>>()
        .join(" ");
    [
        Some(args.query.as_str()),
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
                excerpt: String::new(),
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
                excerpt: String::new(),
            },
        ];
        let ranked = rank_route_candidates(candidates, None, 2);
        assert_eq!(ranked[0].kind, KIND_STABLE_FACT);
    }
}
