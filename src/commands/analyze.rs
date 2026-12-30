use std::collections::{BTreeMap, HashSet};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::{
    cli::{AnalyzeArgs, FeedbackOutcome},
    config::{Config, require_domain},
    events::{
        EventLog, LoggedEvent, ParsedEventLog, RouteInvocationEvent, parse_event_log,
        repair_event_log,
    },
    util::print_output,
};

#[derive(Debug, Serialize)]
pub(crate) struct AnalysisOutput {
    data_quality: AnalysisDataQuality,
    metrics: AnalysisMetrics,
    conclusion: EffectivenessConclusion,
    /// Repair actions taken before the analysis (empty when nothing was repaired).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    repairs: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct AnalysisDataQuality {
    event_count: usize,
    physical_line_count: usize,
    concatenated_event_lines: usize,
    malformed_line_count: usize,
}

#[derive(Debug, Serialize)]
pub(crate) struct AnalysisMetrics {
    command_invocations: BTreeMap<String, usize>,
    command_duration_millis: BTreeMap<String, DurationSummary>,
    route_count: usize,
    routes_by_domain: BTreeMap<String, usize>,
    routes_by_risk: BTreeMap<String, usize>,
    routes_with_l2_context: usize,
    l2_route_coverage_percent: Option<f64>,
    route_duration_millis: Option<DurationSummary>,
    high_risk_route_count: usize,
    high_risk_routes_with_l3: usize,
    high_risk_l3_coverage_percent: Option<f64>,
    l2_candidate_count: usize,
    l3_candidate_count: usize,
    routes_with_feedback: usize,
    routes_without_feedback: usize,
    feedback_route_coverage_percent: Option<f64>,
    feedback_event_count: usize,
    feedback_chunk_count: usize,
    judged_candidate_count: usize,
    used_candidate_count: usize,
    used_candidate_rate_among_judged_percent: Option<f64>,
    feedback_outcomes: BTreeMap<String, usize>,
    used_candidates_by_kind: BTreeMap<String, usize>,
    orphan_feedback_count: usize,
}

#[derive(Debug, Serialize)]
pub(crate) struct DurationSummary {
    count: usize,
    min: u64,
    max: u64,
    average: f64,
}

#[derive(Debug, Serialize)]
pub(crate) struct EffectivenessConclusion {
    status: String,
    confidence: String,
    findings: Vec<String>,
    recommendations: Vec<String>,
}

pub(crate) fn analyze_command(
    config: &Config,
    args: &AnalyzeArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let event_log = event_log.context(
        "analyze requires the local event log; do not run with `--event-log off` and use the event log that contains route and feedback records",
    )?;
    if let Some(domain) = args.domain.as_deref() {
        require_domain(config, domain)?;
    }
    let mut repairs = Vec::new();
    if args.repair_event_log {
        let (kept, dropped) = repair_event_log(&event_log.path)?;
        repairs.push(format!(
            "event log repaired: kept {kept} records, moved {dropped} malformed lines to {}",
            event_log.path.with_extension("repaired").display()
        ));
    }
    let parsed = parse_event_log(&event_log.path)?;
    let mut output = analyze_events(parsed, args.domain.as_deref());
    output.repairs = repairs;
    print_output(&output)
}

pub(crate) fn analyze_events(
    parsed: ParsedEventLog,
    domain_filter: Option<&str>,
) -> AnalysisOutput {
    let ParsedEventLog {
        events,
        physical_line_count,
        concatenated_event_lines,
        malformed_line_count,
    } = parsed;
    let event_count = events.len();
    let all_route_ids = events
        .iter()
        .filter_map(|event| match event {
            LoggedEvent::RouteInvoked(route) => Some(route.request_id.as_str()),
            _ => None,
        })
        .collect::<HashSet<_>>();
    let routes = events
        .iter()
        .filter_map(|event| match event {
            LoggedEvent::RouteInvoked(route) => Some(route),
            _ => None,
        })
        .filter(|route| domain_filter.is_none_or(|domain| route.domain == domain))
        .collect::<Vec<_>>();
    let route_ids = routes
        .iter()
        .map(|route| route.request_id.as_str())
        .collect::<HashSet<_>>();

    let (command_invocations, command_duration_millis) =
        summarize_command_events(&events, domain_filter);
    let route_summary = summarize_route_events(&routes);
    let feedback_summary =
        summarize_feedback_events(&events, &all_route_ids, &route_ids, &route_summary);

    let routes_without_feedback = routes
        .len()
        .saturating_sub(feedback_summary.routes_with_feedback.len());
    let route_durations = routes
        .iter()
        .map(|route| route.duration_millis)
        .collect::<Vec<_>>();
    let metrics = AnalysisMetrics {
        command_invocations,
        command_duration_millis,
        route_count: routes.len(),
        routes_by_domain: route_summary.routes_by_domain,
        routes_by_risk: route_summary.routes_by_risk,
        routes_with_l2_context: route_summary.routes_with_l2_context,
        l2_route_coverage_percent: percentage(route_summary.routes_with_l2_context, routes.len()),
        route_duration_millis: duration_summary(&route_durations),
        high_risk_route_count: route_summary.high_risk_route_count,
        high_risk_routes_with_l3: route_summary.high_risk_routes_with_l3,
        high_risk_l3_coverage_percent: percentage(
            route_summary.high_risk_routes_with_l3,
            route_summary.high_risk_route_count,
        ),
        l2_candidate_count: route_summary.l2_candidate_count,
        l3_candidate_count: route_summary.l3_candidate_count,
        routes_with_feedback: feedback_summary.routes_with_feedback.len(),
        routes_without_feedback,
        feedback_route_coverage_percent: percentage(
            feedback_summary.routes_with_feedback.len(),
            routes.len(),
        ),
        feedback_event_count: feedback_summary.feedback_event_count,
        feedback_chunk_count: feedback_summary.feedback_chunk_count,
        judged_candidate_count: feedback_summary.judged_candidate_count,
        used_candidate_count: feedback_summary.used_candidate_count,
        used_candidate_rate_among_judged_percent: percentage(
            feedback_summary.used_candidate_count,
            feedback_summary.judged_candidate_count,
        ),
        feedback_outcomes: feedback_summary.feedback_outcomes,
        used_candidates_by_kind: feedback_summary.used_candidates_by_kind,
        orphan_feedback_count: feedback_summary.orphan_feedback_count,
    };
    AnalysisOutput {
        data_quality: AnalysisDataQuality {
            event_count,
            physical_line_count,
            concatenated_event_lines,
            malformed_line_count,
        },
        repairs: Vec::new(),
        conclusion: effectiveness_conclusion(&metrics, domain_filter, malformed_line_count),
        metrics,
    }
}

pub(crate) fn summarize_command_events(
    events: &[LoggedEvent],
    domain_filter: Option<&str>,
) -> (BTreeMap<String, usize>, BTreeMap<String, DurationSummary>) {
    let mut command_invocations = BTreeMap::new();
    let mut command_durations = BTreeMap::<String, Vec<u64>>::new();
    for command in events.iter().filter_map(|event| match event {
        LoggedEvent::CommandInvoked(command)
            if domain_filter.is_none_or(|domain| command.domain.as_deref() == Some(domain)) =>
        {
            Some(command)
        }
        _ => None,
    }) {
        *command_invocations
            .entry(command.command.clone())
            .or_default() += 1;
        command_durations
            .entry(command.command.clone())
            .or_default()
            .push(command.duration_millis);
    }
    let command_duration_millis = command_durations
        .into_iter()
        .map(|(command, durations)| {
            let sum = durations.iter().sum::<u64>();
            let count = durations.len();
            (
                command,
                DurationSummary {
                    count,
                    min: *durations.iter().min().unwrap_or(&0),
                    max: *durations.iter().max().unwrap_or(&0),
                    average: round_percent(as_f64(sum) / as_f64(count)),
                },
            )
        })
        .collect();
    (command_invocations, command_duration_millis)
}

#[derive(Default)]
pub(crate) struct RouteSummary {
    routes_by_domain: BTreeMap<String, usize>,
    routes_by_risk: BTreeMap<String, usize>,
    candidate_kinds: BTreeMap<(String, String), String>,
    routes_with_l2_context: usize,
    high_risk_route_count: usize,
    high_risk_routes_with_l3: usize,
    l2_candidate_count: usize,
    l3_candidate_count: usize,
}

pub(crate) fn summarize_route_events(routes: &[&RouteInvocationEvent]) -> RouteSummary {
    let mut summary = RouteSummary::default();
    for route in routes {
        *summary
            .routes_by_domain
            .entry(route.domain.clone())
            .or_default() += 1;
        *summary
            .routes_by_risk
            .entry(route.risk.clone())
            .or_default() += 1;
        if !route.l1_context.is_empty() || !route.l2_context.is_empty() {
            summary.routes_with_l2_context += 1;
        }
        if route.risk == "high" {
            summary.high_risk_route_count += 1;
            if !route.refs.is_empty() {
                summary.high_risk_routes_with_l3 += 1;
            }
        }
        summary.l2_candidate_count += route.l2_context.len();
        summary.l3_candidate_count += route.refs.len();
        for candidate in route
            .l1_context
            .iter()
            .chain(&route.l2_context)
            .chain(&route.refs)
        {
            summary.candidate_kinds.insert(
                (route.request_id.clone(), candidate.chunk_id.clone()),
                candidate.kind.clone(),
            );
        }
    }
    summary
}

#[derive(Default)]
pub(crate) struct FeedbackSummary {
    routes_with_feedback: HashSet<String>,
    feedback_outcomes: BTreeMap<String, usize>,
    used_candidates_by_kind: BTreeMap<String, usize>,
    feedback_event_count: usize,
    feedback_chunk_count: usize,
    judged_candidate_count: usize,
    used_candidate_count: usize,
    orphan_feedback_count: usize,
}

pub(crate) fn summarize_feedback_events(
    events: &[LoggedEvent],
    all_route_ids: &HashSet<&str>,
    route_ids: &HashSet<&str>,
    route_summary: &RouteSummary,
) -> FeedbackSummary {
    let mut summary = FeedbackSummary::default();
    let mut candidate_outcomes: BTreeMap<(String, String), FeedbackOutcome> = BTreeMap::new();
    for feedback in events.iter().filter_map(|event| match event {
        LoggedEvent::RouteFeedback(feedback) => Some(feedback),
        _ => None,
    }) {
        if !all_route_ids.contains(feedback.request_id.as_str()) {
            summary.orphan_feedback_count += feedback.chunk_ids.len();
            continue;
        }
        if !route_ids.contains(feedback.request_id.as_str()) {
            continue;
        }
        summary
            .routes_with_feedback
            .insert(feedback.request_id.clone());
        summary.feedback_event_count += 1;
        *summary
            .feedback_outcomes
            .entry(feedback.outcome.as_str().to_owned())
            .or_default() += 1;
        summary.feedback_chunk_count += feedback.chunk_ids.len();
        for chunk_id in &feedback.chunk_ids {
            if route_summary
                .candidate_kinds
                .contains_key(&(feedback.request_id.clone(), chunk_id.clone()))
            {
                candidate_outcomes.insert(
                    (feedback.request_id.clone(), chunk_id.clone()),
                    feedback.outcome,
                );
            } else {
                summary.orphan_feedback_count += 1;
            }
        }
    }
    for ((request_id, chunk_id), outcome) in &candidate_outcomes {
        if *outcome == FeedbackOutcome::Used
            && let Some(kind) = route_summary
                .candidate_kinds
                .get(&(request_id.clone(), chunk_id.clone()))
        {
            *summary
                .used_candidates_by_kind
                .entry(kind.clone())
                .or_default() += 1;
            summary.used_candidate_count += 1;
        }
    }
    summary.judged_candidate_count = candidate_outcomes.len();
    summary
}

#[allow(clippy::too_many_lines)]
pub(crate) fn effectiveness_conclusion(
    metrics: &AnalysisMetrics,
    domain_filter: Option<&str>,
    malformed_line_count: usize,
) -> EffectivenessConclusion {
    let scope = domain_filter.map_or_else(
        || "workspace".to_owned(),
        |domain| format!("domain `{domain}`"),
    );
    if metrics.route_count == 0 {
        return EffectivenessConclusion {
            status: "insufficient_data".to_owned(),
            confidence: "none".to_owned(),
            findings: vec![format!("No route events are available for the selected {scope}.")],
            recommendations: vec![
                "Run route with local event logging enabled, then record feedback after judging candidates."
                    .to_owned(),
            ],
        };
    }

    let coverage = metrics.feedback_route_coverage_percent.unwrap_or_default();
    let mut findings = vec![format!(
        "{} of {} route request(s) have feedback coverage ({coverage:.1}%).",
        metrics.routes_with_feedback, metrics.route_count
    )];
    let mut recommendations = Vec::new();
    if metrics.high_risk_route_count > 0 {
        findings.push(format!(
            "{} of {} high-risk route request(s) returned L3 authority candidates.",
            metrics.high_risk_routes_with_l3, metrics.high_risk_route_count
        ));
    }
    if malformed_line_count > 0 {
        findings.push(format!(
            "{malformed_line_count} event-log record(s) were malformed and excluded from metrics."
        ));
        recommendations.push(
            "Repair or rotate the local event log before using the result for a longitudinal decision."
                .to_owned(),
        );
    }
    if metrics.orphan_feedback_count > 0 {
        findings.push(format!(
            "{} feedback chunk reference(s) could not be matched to the selected route events.",
            metrics.orphan_feedback_count
        ));
        recommendations.push(
            "Use the request_id and chunk_id emitted by the same route invocation for feedback."
                .to_owned(),
        );
    }
    if metrics.judged_candidate_count == 0 {
        recommendations.push(
            "Record used, background, rejected, or needs-ref outcomes for every candidate actually judged."
                .to_owned(),
        );
    } else if !metrics.feedback_outcomes.contains_key("background")
        && !metrics.feedback_outcomes.contains_key("rejected")
        && !metrics.feedback_outcomes.contains_key("needs_ref")
        && !metrics.feedback_outcomes.contains_key("needs_l3")
    {
        recommendations.push(
            "Record background, rejected, and needs-ref outcomes when applicable; used-only feedback cannot measure ranking precision."
                .to_owned(),
        );
    }
    if metrics.routes_without_feedback > 0 {
        recommendations.push(
            "Close feedback for route requests whose candidates were actually judged.".to_owned(),
        );
    }
    if metrics.l2_candidate_count == 0 {
        recommendations.push(
            "If L2 context remains empty for recurring work, promote confirmed and traceable task conclusions into memory."
                .to_owned(),
        );
    }

    let confidence = if metrics.judged_candidate_count >= 30 && coverage >= 80.0 {
        "high"
    } else if metrics.judged_candidate_count >= 10 && coverage >= 50.0 {
        "medium"
    } else {
        "low"
    };
    let has_discriminating_feedback = metrics.feedback_outcomes.contains_key("background")
        || metrics.feedback_outcomes.contains_key("rejected")
        || metrics.feedback_outcomes.contains_key("needs_ref")
        || metrics.feedback_outcomes.contains_key("needs_l3");
    let status = if malformed_line_count > 0
        || metrics.orphan_feedback_count > 0
        || coverage < 50.0
        || (metrics.high_risk_route_count > metrics.high_risk_routes_with_l3)
    {
        "needs_attention"
    } else if confidence == "low" {
        "early_signal"
    } else if !has_discriminating_feedback {
        "insufficient_discrimination"
    } else {
        "effective"
    };
    EffectivenessConclusion {
        status: status.to_owned(),
        confidence: confidence.to_owned(),
        findings,
        recommendations,
    }
}

pub(crate) fn duration_summary(durations: &[u64]) -> Option<DurationSummary> {
    (!durations.is_empty()).then(|| DurationSummary {
        count: durations.len(),
        min: *durations.iter().min().unwrap_or(&0),
        max: *durations.iter().max().unwrap_or(&0),
        average: round_percent(as_f64(durations.iter().sum::<u64>()) / as_f64(durations.len())),
    })
}

pub(crate) fn percentage(numerator: usize, denominator: usize) -> Option<f64> {
    (denominator != 0).then(|| round_percent(as_f64(numerator) * 100.0 / as_f64(denominator)))
}

pub(crate) fn as_f64(value: impl IntoF64) -> f64 {
    value.into_f64()
}

pub(crate) trait IntoF64 {
    fn into_f64(self) -> f64;
}

impl IntoF64 for usize {
    fn into_f64(self) -> f64 {
        // usize is at most 64 bits; on 64-bit platforms this may exceed f64 precision,
        // but memory event counts stay well below 2^53.
        #[allow(clippy::cast_precision_loss)]
        {
            self as f64
        }
    }
}

impl IntoF64 for u64 {
    fn into_f64(self) -> f64 {
        // u64 may exceed f64 precision, but route durations and counts stay below 2^53.
        #[allow(clippy::cast_precision_loss)]
        {
            self as f64
        }
    }
}

pub(crate) fn round_percent(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{CommandInvocationEvent, EventCandidate, FeedbackEvent, ParsedEventLog};
    use policy_kernel::constants::{KIND_EXTERNAL_AUTHORITY, KIND_STABLE_FACT};
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn analysis_reports_metrics_and_effectiveness_for_domain() {
        let parsed = ParsedEventLog {
            physical_line_count: 4,
            concatenated_event_lines: 0,
            malformed_line_count: 0,
            events: vec![
                LoggedEvent::CommandInvoked(CommandInvocationEvent {
                    schema_version: 1,
                    event_type: "command_invoked".to_owned(),
                    timestamp_epoch_millis: 1,
                    command: "route".to_owned(),
                    duration_millis: 25,
                    index_fingerprint: "sha256:index".to_owned(),
                    domain: Some("demo".to_owned()),
                    result_count: Some(2),
                }),
                LoggedEvent::RouteInvoked(RouteInvocationEvent {
                    schema_version: 1,
                    event_type: "route_invoked".to_owned(),
                    timestamp_epoch_millis: 2,
                    request_id: "route_demo".to_owned(),
                    task_id: None,
                    domain: "demo".to_owned(),
                    intent_fingerprint: None,
                    risk: "high".to_owned(),
                    scopes: vec!["demo".to_owned()],
                    duration_millis: 20,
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
                }),
                LoggedEvent::RouteFeedback(FeedbackEvent {
                    schema_version: 1,
                    event_type: "route_feedback".to_owned(),
                    timestamp_epoch_millis: 3,
                    request_id: "route_demo".to_owned(),
                    outcome: FeedbackOutcome::Used,
                    chunk_ids: vec!["chunk_l2".to_owned()],
                }),
                LoggedEvent::RouteFeedback(FeedbackEvent {
                    schema_version: 1,
                    event_type: "route_feedback".to_owned(),
                    timestamp_epoch_millis: 4,
                    request_id: "route_demo".to_owned(),
                    outcome: FeedbackOutcome::Rejected,
                    chunk_ids: vec!["chunk_l3".to_owned()],
                }),
            ],
        };

        let output = analyze_events(parsed, Some("demo"));
        assert_eq!(output.metrics.route_count, 1);
        assert_eq!(output.metrics.routes_with_feedback, 1);
        assert_eq!(output.metrics.feedback_route_coverage_percent, Some(100.0));
        assert_eq!(output.metrics.judged_candidate_count, 2);
        assert_eq!(output.metrics.used_candidate_count, 1);
        assert_eq!(
            output.metrics.used_candidate_rate_among_judged_percent,
            Some(50.0)
        );
        assert_eq!(output.metrics.high_risk_routes_with_l3, 1);
        assert_eq!(output.metrics.used_candidates_by_kind[KIND_STABLE_FACT], 1);
        assert_eq!(output.conclusion.status, "early_signal");
    }

    #[test]
    fn event_log_parser_tolerates_concatenated_and_malformed_records() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("events.jsonl");
        fs::write(
            &path,
            concat!(
                r#"{"schema_version":1,"event_type":"command_invoked","timestamp_epoch_millis":1,"command":"index","duration_millis":1,"index_fingerprint":"sha256:index"}"#,
                r#"{"schema_version":1,"event_type":"route_feedback","timestamp_epoch_millis":2,"request_id":"route_demo","outcome":"blocked","chunk_ids":[]}"#,
                "\n{not-json}\n"
            ),
        )
        .unwrap();

        let parsed = parse_event_log(&path).unwrap();
        assert_eq!(parsed.events.len(), 2);
        assert_eq!(parsed.physical_line_count, 2);
        assert_eq!(parsed.concatenated_event_lines, 1);
        assert_eq!(parsed.malformed_line_count, 1);
    }
}
