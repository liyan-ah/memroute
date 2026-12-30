use std::{collections::HashSet, fmt::Write as _, fs, path::Path};

use anyhow::{Context, Result, bail};
use policy_kernel::rank::resolve_rank;
use serde::Serialize;

use crate::{
    cli::{FeedbackArgs, FeedbackOutcome},
    events::{
        EventCandidate, EventLog, FeedbackEvent, LoggedEvent, RouteInvocationEvent, parse_event_log,
    },
    util::{epoch_millis, print_output},
};

#[derive(Debug, Serialize)]
pub(crate) struct FeedbackOutput {
    request_id: String,
    outcome: FeedbackOutcome,
    accepted_chunk_ids: Vec<String>,
}

pub(crate) fn feedback_command(
    root: &Path,
    args: FeedbackArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    if let Some(session_id) = &args.session {
        let event_log = event_log.context(
            "feedback requires the local event log; use the same `--event-log` path as route (event logging is currently on)",
        )?;
        return feedback_session(root, session_id, args.outcome, event_log);
    }
    let event_log = event_log.context(
        "feedback requires the local event log; use the same `--event-log` path as route (event logging is currently on)",
    )?;
    let request_id = args.request_id.as_deref().ok_or_else(|| {
        crate::error::fail(
            "feedback_request_id_required",
            "feedback requires --request-id unless --session is used",
        )
        .with_fix_hint(
            "pass `--request-id <id>` from the route output, or use `--session <id>` to close out a whole session",
        )
    })?;
    let mut chunk_ids = args.chunk;
    if let Some(path) = args.chunk_ids_file {
        chunk_ids.extend(read_chunk_ids_file(&path)?);
    }
    let output = record_feedback(event_log, request_id, args.outcome, &chunk_ids)?;
    print_output(&output)
}

/// Resolve the request id (short prefix or full), validate the chunks and
/// append the feedback event. Returns the output payload, which echoes the
/// resolved full id — a prefix is only an input convenience.
pub(crate) fn record_feedback(
    event_log: &EventLog,
    request_id: &str,
    outcome: FeedbackOutcome,
    chunk_ids: &[String],
) -> Result<FeedbackOutput> {
    let route_event = event_log.route_event(request_id)?;
    let resolved_request_id = route_event.request_id.clone();
    let chunk_ids = resolve_chunk_values(&route_event, chunk_ids)?;
    let accepted_chunk_ids = validate_feedback_chunks(&route_event, outcome, chunk_ids)?;
    event_log.append(&FeedbackEvent {
        schema_version: 1,
        event_type: "route_feedback".to_owned(),
        timestamp_epoch_millis: epoch_millis(),
        request_id: resolved_request_id.clone(),
        outcome,
        chunk_ids: accepted_chunk_ids.clone(),
    })?;
    Ok(FeedbackOutput {
        request_id: resolved_request_id,
        outcome,
        accepted_chunk_ids,
    })
}

#[derive(Debug, Serialize)]
pub(crate) struct FeedbackSessionOutput {
    pub(crate) session: String,
    pub(crate) outcome: FeedbackOutcome,
    pub(crate) recorded_requests: Vec<String>,
    pub(crate) candidates: usize,
}

/// Apply one outcome to every unfed route request recorded in a session.
fn feedback_session(
    root: &Path,
    session_id: &str,
    outcome: FeedbackOutcome,
    event_log: &EventLog,
) -> Result<()> {
    let session = crate::commands::session::load_session(root, session_id)?;
    let parsed = parse_event_log(&event_log.path)?;
    let fed_back = parsed
        .events
        .iter()
        .filter_map(|event| match event {
            LoggedEvent::RouteFeedback(feedback) => Some(feedback.request_id.clone()),
            _ => None,
        })
        .collect::<HashSet<_>>();
    let mut recorded_requests = Vec::new();
    let mut candidates = 0usize;
    for request_id in &session.route_requests {
        if fed_back.contains(request_id) {
            continue;
        }
        let route_event = event_log.route_event(request_id)?;
        let chunk_ids = if outcome.requires_chunks() {
            route_event
                .l1_context
                .iter()
                .chain(&route_event.l2_context)
                .chain(&route_event.refs)
                .map(|candidate| candidate.chunk_id.clone())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let accepted = validate_feedback_chunks(&route_event, outcome, chunk_ids)?;
        candidates += accepted.len();
        event_log.append(&FeedbackEvent {
            schema_version: 1,
            event_type: "route_feedback".to_owned(),
            timestamp_epoch_millis: epoch_millis(),
            request_id: request_id.clone(),
            outcome,
            chunk_ids: accepted,
        })?;
        recorded_requests.push(request_id.clone());
    }
    print_output(&FeedbackSessionOutput {
        session: session_id.to_owned(),
        outcome,
        recorded_requests,
        candidates,
    })
}

pub(crate) fn validate_feedback_chunks(
    route_event: &RouteInvocationEvent,
    outcome: FeedbackOutcome,
    mut chunk_ids: Vec<String>,
) -> Result<Vec<String>> {
    if outcome.requires_chunks() && chunk_ids.is_empty() {
        // A route that returned no candidates has nothing to attribute, so the
        // caller can still close the loop with a request-level outcome and an
        // empty chunk set. When candidates were returned, naming none of them
        // is a mistake and stays an error.
        let candidate_count =
            route_event.l1_context.len() + route_event.l2_context.len() + route_event.refs.len();
        if candidate_count == 0 {
            return Ok(Vec::new());
        }
        return Err(crate::error::fail(
            "feedback_chunks_required",
            format!(
                "feedback outcome `{}` requires at least one --chunk",
                outcome.as_str()
            ),
        )
        .with_fix_hint(
            "pass `--chunk <id>`, `--chunk l1:N` / `l2:N` / `ref:N`, or `--chunk-ids-file <path>`; \
             when the route returned no candidates, record the outcome without --chunk",
        )
        .into());
    }
    if !outcome.requires_chunks() && !chunk_ids.is_empty() {
        return Err(crate::error::fail(
            "feedback_chunks_forbidden",
            "blocked feedback must not include --chunk",
        )
        .into());
    }

    let routed_chunk_ids = route_event
        .l1_context
        .iter()
        .chain(&route_event.l2_context)
        .chain(&route_event.refs)
        .map(|candidate| candidate.chunk_id.as_str())
        .collect::<HashSet<_>>();
    let invalid_chunk_ids = chunk_ids
        .iter()
        .filter(|chunk_id| !routed_chunk_ids.contains(chunk_id.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    if !invalid_chunk_ids.is_empty() {
        let mut message = format!(
            "feedback chunk IDs were not returned by route request `{}`: {}\n",
            route_event.request_id,
            invalid_chunk_ids.join(", ")
        );
        message.push_str(
            "available candidates from this route (1-based rank; reference them with --chunk N, l1:N, l2:N, or ref:N):\n",
        );
        for (label, candidates) in [
            ("l1", &route_event.l1_context),
            ("l2", &route_event.l2_context),
            ("ref", &route_event.refs),
        ] {
            for candidate in candidates {
                let _ = writeln!(
                    message,
                    "  {label} rank={} kind={} {}",
                    candidate.rank, candidate.kind, candidate.chunk_id
                );
            }
        }
        let mut suggestions = Vec::new();
        for bad in &invalid_chunk_ids {
            if let Some((distance, label, chunk_id)) = nearest_candidate(bad, route_event)
                && distance <= 3
            {
                let _ = writeln!(
                    message,
                    "  nearest candidate for `{bad}`: {label} {chunk_id} (edit distance {distance})"
                );
                if let Some(rank) = candidate_rank(route_event, label, &chunk_id) {
                    suggestions.push(format!("--chunk {label}:{rank}"));
                }
            }
        }
        let mut available = routed_chunk_ids
            .iter()
            .map(|chunk_id| (*chunk_id).to_owned())
            .collect::<Vec<_>>();
        available.sort();
        let fix_hint = if suggestions.is_empty() {
            "reference candidates by rank: --chunk l1:N, l2:N, ref:N, or a bare rank".to_owned()
        } else {
            format!(
                "reference candidates by rank: --chunk l1:N, l2:N, ref:N, or a bare rank; \
                 did you mean {}?",
                suggestions.join(", ")
            )
        };
        return Err(
            crate::error::fail("feedback_chunk_unknown", message.trim_end().to_owned())
                .with_available(available)
                .with_fix_hint(fix_hint)
                .into(),
        );
    }

    chunk_ids.sort();
    chunk_ids.dedup();
    Ok(chunk_ids)
}

pub(crate) fn read_chunk_ids_file(path: &Path) -> Result<Vec<String>> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("read chunk ids file {}", path.display()))?;
    Ok(raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect())
}

pub(crate) fn resolve_chunk_values(
    route_event: &RouteInvocationEvent,
    values: &[String],
) -> Result<Vec<String>> {
    let mut resolved = Vec::new();
    for value in values {
        for item in value.split(',') {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            if let Some(rest) = item.strip_prefix("l1:") {
                resolved.push(
                    rank_candidate(&route_event.l1_context, rest, "l1")?
                        .chunk_id
                        .clone(),
                );
            } else if let Some(rest) = item.strip_prefix("l2:") {
                resolved.push(
                    rank_candidate(&route_event.l2_context, rest, "l2")?
                        .chunk_id
                        .clone(),
                );
            } else if let Some(rest) = item
                .strip_prefix("ref:")
                .or_else(|| item.strip_prefix("l3:"))
            {
                resolved.push(
                    rank_candidate(&route_event.refs, rest, "ref")?
                        .chunk_id
                        .clone(),
                );
            } else if !item.starts_with("chunk_") && item.parse::<usize>().is_ok() {
                resolved.push(
                    rank_candidate(&route_event.l2_context, item, "l2")?
                        .chunk_id
                        .clone(),
                );
            } else if item.starts_with("chunk_") {
                resolved.push(item.to_owned());
            } else {
                bail!(
                    "invalid chunk index `{item}`; expected a 1-based rank, l1:/l2:/ref:<rank>, or a chunk_ id"
                );
            }
        }
    }
    Ok(resolved)
}

pub(crate) fn rank_candidate<'a>(
    candidates: &'a [EventCandidate],
    spec: &str,
    label: &str,
) -> Result<&'a EventCandidate> {
    let rank: usize = spec.trim().parse().map_err(|_| {
        crate::error::fail(
            "feedback_rank_invalid",
            format!("invalid chunk index `{spec}`; expected a 1-based rank or {label}:<rank>"),
        )
    })?;
    let ranks = candidates
        .iter()
        .map(|candidate| candidate.rank)
        .collect::<Vec<_>>();
    let position = resolve_rank(&ranks, rank).ok_or_else(|| {
        crate::error::fail(
            "feedback_rank_not_found",
            format!("chunk index {rank} not found among this route's {label} candidates"),
        )
        .with_available(ranks.iter().map(ToString::to_string).collect())
    })?;
    Ok(&candidates[position])
}

pub(crate) fn edit_distance(left: &str, right: &str) -> usize {
    let left = left.chars().collect::<Vec<_>>();
    let right = right.chars().collect::<Vec<_>>();
    let mut previous = (0..=right.len()).collect::<Vec<_>>();
    let mut current = vec![0usize; right.len() + 1];
    for i in 1..=left.len() {
        current[0] = i;
        for j in 1..=right.len() {
            let substitution = usize::from(left[i - 1] != right[j - 1]);
            current[j] = (previous[j] + 1)
                .min(current[j - 1] + 1)
                .min(previous[j - 1] + substitution);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

/// Rank of a routed candidate so a near-miss id can be answered with a
/// copy-pasteable `--chunk <label>:<rank>` hint.
fn candidate_rank(
    route_event: &RouteInvocationEvent,
    label: &str,
    chunk_id: &str,
) -> Option<usize> {
    let candidates = match label {
        "l1" => &route_event.l1_context,
        "l2" => &route_event.l2_context,
        _ => &route_event.refs,
    };
    candidates
        .iter()
        .find(|candidate| candidate.chunk_id == chunk_id)
        .map(|candidate| candidate.rank)
}

pub(crate) fn nearest_candidate(
    bad: &str,
    route_event: &RouteInvocationEvent,
) -> Option<(usize, &'static str, String)> {
    let mut best: Option<(usize, &'static str, String)> = None;
    for (label, candidates) in [
        ("l1", &route_event.l1_context),
        ("l2", &route_event.l2_context),
        ("ref", &route_event.refs),
    ] {
        for candidate in candidates {
            let distance = edit_distance(bad, &candidate.chunk_id);
            if best
                .as_ref()
                .is_none_or(|(current, _, _)| distance < *current)
            {
                best = Some((distance, label, candidate.chunk_id.clone()));
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use policy_kernel::constants::{
        KIND_EXTERNAL_AUTHORITY, KIND_RUNBOOK, KIND_STABLE_FACT, KIND_TASK_EXPERIENCE,
    };
    use tempfile::TempDir;

    #[test]
    fn feedback_validation_accepts_returned_chunks_and_deduplicates() {
        let route_event = RouteInvocationEvent {
            schema_version: 1,
            event_type: "route_invoked".to_owned(),
            timestamp_epoch_millis: 1,
            request_id: "route_test".to_owned(),
            task_id: None,
            domain: "demo".to_owned(),
            intent_fingerprint: None,
            risk: "normal".to_owned(),
            scopes: vec!["demo".to_owned()],
            duration_millis: 1,
            index_fingerprint: "sha256:index".to_owned(),
            l1_context: vec![],
            l2_context: vec![EventCandidate {
                chunk_id: "chunk_l2".to_owned(),
                rank: 1,
                kind: KIND_STABLE_FACT.to_owned(),
            }],
            refs: vec![EventCandidate {
                chunk_id: "chunk_l3".to_owned(),
                rank: 1,
                kind: KIND_EXTERNAL_AUTHORITY.to_owned(),
            }],
        };
        let accepted = validate_feedback_chunks(
            &route_event,
            FeedbackOutcome::Used,
            vec![
                "chunk_l3".to_owned(),
                "chunk_l2".to_owned(),
                "chunk_l2".to_owned(),
            ],
        )
        .unwrap();
        assert_eq!(accepted, vec!["chunk_l2", "chunk_l3"]);
    }

    #[test]
    fn feedback_validation_rejects_unknown_or_invalid_chunk_sets() {
        let route_event = RouteInvocationEvent {
            schema_version: 1,
            event_type: "route_invoked".to_owned(),
            timestamp_epoch_millis: 1,
            request_id: "route_test".to_owned(),
            task_id: None,
            domain: "demo".to_owned(),
            intent_fingerprint: None,
            risk: "normal".to_owned(),
            scopes: vec!["demo".to_owned()],
            duration_millis: 1,
            index_fingerprint: "sha256:index".to_owned(),
            l1_context: vec![],
            l2_context: vec![EventCandidate {
                chunk_id: "chunk_l2".to_owned(),
                rank: 1,
                kind: KIND_STABLE_FACT.to_owned(),
            }],
            refs: Vec::new(),
        };
        assert!(
            validate_feedback_chunks(
                &route_event,
                FeedbackOutcome::Used,
                vec!["unknown_chunk".to_owned()],
            )
            .is_err()
        );
        assert!(validate_feedback_chunks(&route_event, FeedbackOutcome::Used, Vec::new()).is_err());
        assert!(
            validate_feedback_chunks(
                &route_event,
                FeedbackOutcome::Blocked,
                vec!["chunk_l2".to_owned()],
            )
            .is_err()
        );
    }

    fn test_route_event() -> RouteInvocationEvent {
        RouteInvocationEvent {
            schema_version: 1,
            event_type: "route_invoked".to_owned(),
            timestamp_epoch_millis: 1,
            request_id: "route_test".to_owned(),
            task_id: None,
            domain: "demo".to_owned(),
            intent_fingerprint: None,
            risk: "normal".to_owned(),
            scopes: vec!["demo".to_owned()],
            duration_millis: 1,
            index_fingerprint: "sha256:test".to_owned(),
            l1_context: vec![EventCandidate {
                chunk_id: "chunk_zero".to_owned(),
                rank: 1,
                kind: KIND_STABLE_FACT.to_owned(),
            }],
            l2_context: vec![
                EventCandidate {
                    chunk_id: "chunk_one".to_owned(),
                    rank: 1,
                    kind: KIND_RUNBOOK.to_owned(),
                },
                EventCandidate {
                    chunk_id: "chunk_two".to_owned(),
                    rank: 2,
                    kind: KIND_TASK_EXPERIENCE.to_owned(),
                },
            ],
            refs: vec![EventCandidate {
                chunk_id: "chunk_three".to_owned(),
                rank: 1,
                kind: KIND_EXTERNAL_AUTHORITY.to_owned(),
            }],
        }
    }

    #[test]
    fn chunk_ids_file_ignores_blank_lines_and_comments() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("chunk-ids.txt");
        fs::write(&path, "# comment\nchunk_file\n\n  chunk_second  \n").unwrap();
        let ids = read_chunk_ids_file(&path).unwrap();
        assert_eq!(
            ids,
            vec!["chunk_file".to_owned(), "chunk_second".to_owned()]
        );
    }

    #[test]
    fn resolve_chunk_values_selects_l1_l2_and_ref_by_rank() {
        let route_event = test_route_event();
        let values = vec!["1, ref:1, l2:2, l1:1".to_owned()];
        let resolved = resolve_chunk_values(&route_event, &values).unwrap();
        assert_eq!(
            resolved,
            vec![
                "chunk_one".to_owned(),
                "chunk_three".to_owned(),
                "chunk_two".to_owned(),
                "chunk_zero".to_owned()
            ]
        );
    }

    #[test]
    fn resolve_chunk_values_rejects_invalid_and_unknown_ranks() {
        let route_event = test_route_event();
        let err = resolve_chunk_values(&route_event, &["x".to_owned()]).unwrap_err();
        assert!(err.to_string().contains("invalid chunk index"));
        let err = resolve_chunk_values(&route_event, &["9".to_owned()]).unwrap_err();
        assert!(err.to_string().contains("not found"));
    }

    #[test]
    fn feedback_merges_explicit_and_index_sources() {
        let route_event = test_route_event();
        let mut chunk_ids = vec!["chunk_two".to_owned()];
        chunk_ids.extend(resolve_chunk_values(&route_event, &["1,ref:1".to_owned()]).unwrap());
        let accepted =
            validate_feedback_chunks(&route_event, FeedbackOutcome::Used, chunk_ids).unwrap();
        assert_eq!(
            accepted,
            vec![
                "chunk_one".to_owned(),
                "chunk_three".to_owned(),
                "chunk_two".to_owned()
            ]
        );
    }

    #[test]
    fn feedback_validation_accepts_empty_chunk_set_when_route_returned_no_candidates() {
        let route_event = RouteInvocationEvent {
            schema_version: 1,
            event_type: "route_invoked".to_owned(),
            timestamp_epoch_millis: 1,
            request_id: "route_empty".to_owned(),
            task_id: None,
            domain: "demo".to_owned(),
            intent_fingerprint: None,
            risk: "normal".to_owned(),
            scopes: vec!["demo".to_owned()],
            duration_millis: 1,
            index_fingerprint: "sha256:index".to_owned(),
            l1_context: vec![],
            l2_context: vec![],
            refs: Vec::new(),
        };
        let accepted =
            validate_feedback_chunks(&route_event, FeedbackOutcome::Rejected, Vec::new()).unwrap();
        assert_eq!(accepted, Vec::<String>::new());
        // The request-level close works for every outcome that describes the
        // route itself; there is simply nothing to attribute.
        let accepted =
            validate_feedback_chunks(&route_event, FeedbackOutcome::NeedsRef, Vec::new()).unwrap();
        assert_eq!(accepted, Vec::<String>::new());
    }

    #[test]
    fn feedback_validation_still_requires_a_chunk_when_candidates_were_returned() {
        let route_event = RouteInvocationEvent {
            schema_version: 1,
            event_type: "route_invoked".to_owned(),
            timestamp_epoch_millis: 1,
            request_id: "route_with_candidates".to_owned(),
            task_id: None,
            domain: "demo".to_owned(),
            intent_fingerprint: None,
            risk: "normal".to_owned(),
            scopes: vec!["demo".to_owned()],
            duration_millis: 1,
            index_fingerprint: "sha256:index".to_owned(),
            l1_context: vec![],
            l2_context: vec![EventCandidate {
                chunk_id: "chunk_l2".to_owned(),
                rank: 1,
                kind: KIND_STABLE_FACT.to_owned(),
            }],
            refs: Vec::new(),
        };
        assert!(
            validate_feedback_chunks(&route_event, FeedbackOutcome::Rejected, Vec::new()).is_err()
        );
    }

    #[test]
    fn feedback_error_lists_available_candidates_and_nearest_match() {
        let route_event = test_route_event();
        let err = validate_feedback_chunks(
            &route_event,
            FeedbackOutcome::Used,
            vec!["chunk_onf".to_owned()],
        )
        .unwrap_err();
        let message = err.to_string();
        assert!(message.contains("available candidates"));
        assert!(message.contains("l2 rank=1 kind=runbook chunk_one"));
        assert!(message.contains("ref rank=1 kind=external_authority chunk_three"));
        assert!(message.contains("nearest candidate"));
        assert!(message.contains("edit distance 1"));
        // The hint must be actionable: a near-miss id yields a ready rank reference.
        let structured = err
            .downcast_ref::<crate::error::MemrouteError>()
            .expect("structured error");
        let hint = structured.fix_hint.as_deref().unwrap_or_default();
        assert!(hint.contains("--chunk l2:1"), "fix_hint was: {hint}");
    }

    #[test]
    fn edit_distance_matches_single_character_transcription_errors() {
        assert_eq!(edit_distance("chunk_one", "chunk_one"), 0);
        assert_eq!(edit_distance("chunk_one", "chunk_onf"), 1);
        assert_eq!(edit_distance("chunk_one", "chunk"), 4);
        assert_eq!(edit_distance("kitten", "sitting"), 3);
    }

    #[test]
    fn feedback_echoes_the_resolved_full_request_id_for_a_prefix() {
        let temp = TempDir::new().unwrap();
        let event_log = EventLog {
            path: temp.path().join("events.jsonl"),
        };
        let full_id = "route_3f9a2b1c4d5e6f70";
        event_log
            .append(&RouteInvocationEvent {
                schema_version: 1,
                event_type: "route_invoked".to_owned(),
                timestamp_epoch_millis: 1,
                request_id: full_id.to_owned(),
                task_id: None,
                domain: "demo".to_owned(),
                intent_fingerprint: None,
                risk: "normal".to_owned(),
                scopes: vec!["demo".to_owned()],
                duration_millis: 1,
                index_fingerprint: "sha256:index".to_owned(),
                l1_context: vec![],
                l2_context: vec![EventCandidate {
                    chunk_id: "chunk_l2".to_owned(),
                    rank: 1,
                    kind: KIND_STABLE_FACT.to_owned(),
                }],
                refs: vec![],
            })
            .unwrap();
        // Callers pass the short display id (or a bare hex prefix).
        for needle in ["route_3f9a2b1c4d5e", "3f9a"] {
            let output = record_feedback(
                &event_log,
                needle,
                FeedbackOutcome::Used,
                &["chunk_l2".to_owned()],
            )
            .unwrap();
            assert_eq!(output.request_id, full_id, "{needle}");
            let recorded = parse_event_log(&event_log.path).unwrap();
            let last = recorded
                .events
                .iter()
                .rev()
                .find_map(|event| match event {
                    LoggedEvent::RouteFeedback(feedback) => Some(feedback),
                    _ => None,
                })
                .unwrap();
            assert_eq!(last.request_id, full_id, "{needle}");
        }
    }
}
