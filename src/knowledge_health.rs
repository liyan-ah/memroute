//! Knowledge-health signals derived from the local feedback event log.
//!
//! The event log already records, per route, which `chunk_id`s the caller
//! named and with which outcome. This module turns that stream into a per-chunk
//! tally and three views a maintainer can act on: which sections are rejected
//! more than they are used, which of those are also past `verified_at` TTL, and
//! which sections have never been used at all.
//!
//! Everything here is **read-only**. The tally is derived from
//! `.memroute/events.jsonl` (itself derived and rebuildable), and the views
//! never reorder a route or edit a knowledge file.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::{
    cli::FeedbackOutcome,
    events::{LoggedEvent, parse_event_log},
    util::datetime_from_epoch,
};

/// A chunk must have been observed at least this many times before a rejected
/// verdict is worth surfacing. One route that rejects a section says almost
/// nothing; a handful says the section does not answer what it is routed for.
pub(crate) const MIN_REJECTED_SEEN: usize = 3;

/// Section freshness TTL, mirroring the `audit` reference TTL.
pub(crate) const KNOWLEDGE_TTL_DAYS: i64 = 90;

/// Per-chunk feedback counters, accumulated across every route that named it.
#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct ChunkHealth {
    pub(crate) used: usize,
    pub(crate) rejected: usize,
    pub(crate) background: usize,
    pub(crate) needs_ref: usize,
    /// Epoch milliseconds of the most recent event that named this chunk.
    pub(crate) last_seen_millis: u64,
}

impl ChunkHealth {
    pub(crate) const fn seen(&self) -> usize {
        self.used + self.rejected + self.background + self.needs_ref
    }

    /// A rejected verdict is only interesting when it outweighs the uses.
    pub(crate) const fn is_rejection_signal(&self) -> bool {
        self.rejected > self.used && self.seen() >= MIN_REJECTED_SEEN
    }
}

/// The tally for every chunk named by any feedback event.
pub(crate) type HealthTally = BTreeMap<String, ChunkHealth>;

pub(crate) fn tally_from_events(events: &[LoggedEvent]) -> HealthTally {
    let mut tally: HealthTally = BTreeMap::new();
    for event in events {
        let LoggedEvent::RouteFeedback(feedback) = event else {
            continue;
        };
        for chunk_id in &feedback.chunk_ids {
            let entry = tally.entry(chunk_id.clone()).or_default();
            match feedback.outcome {
                FeedbackOutcome::Used => entry.used += 1,
                FeedbackOutcome::Rejected => entry.rejected += 1,
                FeedbackOutcome::Background => entry.background += 1,
                FeedbackOutcome::NeedsRef => entry.needs_ref += 1,
                // `blocked` carries no chunk ids by contract; nothing to tally.
                FeedbackOutcome::Blocked => {}
            }
            entry.last_seen_millis = entry.last_seen_millis.max(feedback.timestamp_epoch_millis);
        }
    }
    tally
}

pub(crate) fn tally_from_log(event_log: Option<&crate::events::EventLog>) -> HealthTally {
    let Some(event_log) = event_log else {
        return HealthTally::new();
    };
    let Ok(parsed) = parse_event_log(&event_log.path) else {
        return HealthTally::new();
    };
    tally_from_events(&parsed.events)
}

/// One section in the knowledge-health report.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct KnowledgeHealthEntry {
    pub(crate) chunk_id: String,
    pub(crate) domain: String,
    pub(crate) path: String,
    pub(crate) heading_path: String,
    pub(crate) used: usize,
    pub(crate) rejected: usize,
    pub(crate) background: usize,
    pub(crate) needs_ref: usize,
    pub(crate) last_seen: String,
    /// Days since the section's `verified_at`, when it declares one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) verified_days_ago: Option<i64>,
}

/// The knowledge-health report: views over the tally joined with the index.
#[derive(Debug, Default, Serialize)]
pub(crate) struct KnowledgeHealthReport {
    pub(crate) chunks_with_feedback: usize,
    /// Sections rejected more often than used.
    pub(crate) rejected_knowledge: Vec<KnowledgeHealthEntry>,
    /// Sections that are both past their `verified_at` TTL and rejected.
    pub(crate) stale_and_rejected: Vec<KnowledgeHealthEntry>,
    /// Sections past their `verified_at` TTL that have never been used.
    pub(crate) never_used: Vec<KnowledgeHealthEntry>,
    pub(crate) note: Option<String>,
}

/// One indexed section, reduced to what the health views need.
pub(crate) struct IndexedSection {
    pub(crate) chunk_id: String,
    pub(crate) domain: String,
    pub(crate) path: String,
    pub(crate) heading_path: String,
    pub(crate) verified_at: Option<String>,
    /// The section kind (`stable_fact`, `runbook`, `external_authority`, ...).
    /// `external_authority` includes the Ref blocks memroute derives from every
    /// cited URL; those are bookkeeping, not knowledge a maintainer wrote, so
    /// they never appear in the `never_used` view.
    pub(crate) kind: String,
}

fn days_since(date: &str) -> Option<i64> {
    crate::commands::audit::days_since(date)
}

fn entry_for(section: &IndexedSection, health: &ChunkHealth) -> KnowledgeHealthEntry {
    let verified_days_ago = section.verified_at.as_deref().and_then(days_since);
    KnowledgeHealthEntry {
        chunk_id: section.chunk_id.clone(),
        domain: section.domain.clone(),
        path: section.path.clone(),
        heading_path: section.heading_path.clone(),
        used: health.used,
        rejected: health.rejected,
        background: health.background,
        needs_ref: health.needs_ref,
        last_seen: datetime_from_epoch(health.last_seen_millis / 1000),
        verified_days_ago,
    }
}

/// Build the three views by joining the tally onto the indexed sections.
///
/// A section with no feedback at all is absent from the tally, which is exactly
/// what `never_used` reports: the index has it, no route ever used it, and its
/// `verified_at` has aged out.
pub(crate) fn build_report(
    sections: &[IndexedSection],
    tally: &HealthTally,
) -> KnowledgeHealthReport {
    let mut rejected_knowledge = Vec::new();
    let mut stale_and_rejected = Vec::new();
    let mut never_used = Vec::new();

    for section in sections {
        let health = tally.get(&section.chunk_id).cloned().unwrap_or_default();
        let verified_days_ago = section.verified_at.as_deref().and_then(days_since);
        let past_ttl = verified_days_ago.is_some_and(|days| days > KNOWLEDGE_TTL_DAYS);

        if health.is_rejection_signal() {
            let entry = entry_for(section, &health);
            if past_ttl {
                stale_and_rejected.push(entry.clone());
            }
            rejected_knowledge.push(entry);
        } else if health.used == 0
            && past_ttl
            && section.kind != policy_kernel::constants::KIND_EXTERNAL_AUTHORITY
        {
            never_used.push(entry_for(section, &health));
        }
    }

    KnowledgeHealthReport {
        chunks_with_feedback: tally.len(),
        rejected_knowledge,
        stale_and_rejected,
        never_used,
        note: Some(
            "Knowledge health is advisory: it names sections whose feedback history suggests decay. It never edits a knowledge file or changes a route ranking.".to_owned(),
        ),
    }
}

/// A short hint for a routed candidate, when its feedback history is worth
/// showing. `None` when the chunk has no rejection signal.
pub(crate) fn route_hint(health: &ChunkHealth) -> Option<String> {
    if !health.is_rejection_signal() {
        return None;
    }
    Some(format!(
        "rejected {} time(s) vs used {} time(s) in past routes; treat as possibly stale or wrong and verify before relying on it",
        health.rejected, health.used
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::FeedbackEvent;

    fn feedback(outcome: FeedbackOutcome, chunks: &[&str]) -> LoggedEvent {
        LoggedEvent::RouteFeedback(FeedbackEvent {
            schema_version: 1,
            event_type: "route_feedback".to_owned(),
            timestamp_epoch_millis: 1_700_000_000_000,
            request_id: "route_test".to_owned(),
            outcome,
            chunk_ids: chunks.iter().map(|c| (*c).to_owned()).collect(),
        })
    }

    #[test]
    fn tally_counts_each_outcome_per_chunk() {
        let events = vec![
            feedback(FeedbackOutcome::Used, &["chunk_a"]),
            feedback(FeedbackOutcome::Rejected, &["chunk_a"]),
            feedback(FeedbackOutcome::Background, &["chunk_a"]),
            feedback(FeedbackOutcome::NeedsRef, &["chunk_a"]),
        ];
        let tally = tally_from_events(&events);
        let health = tally.get("chunk_a").unwrap();
        assert_eq!(health.used, 1);
        assert_eq!(health.rejected, 1);
        assert_eq!(health.background, 1);
        assert_eq!(health.needs_ref, 1);
        assert_eq!(health.seen(), 4);
    }

    #[test]
    fn rejection_signal_needs_more_rejects_than_uses_and_enough_observations() {
        let mut health = ChunkHealth {
            rejected: 2,
            used: 0,
            ..ChunkHealth::default()
        };
        // Below MIN_REJECTED_SEEN, not surfaced yet.
        assert!(!health.is_rejection_signal());
        health.rejected = MIN_REJECTED_SEEN;
        assert!(health.is_rejection_signal());
        health.used = MIN_REJECTED_SEEN;
        assert!(!health.is_rejection_signal());
    }

    #[test]
    fn build_report_separates_the_three_views() {
        let today = crate::util::date_from_epoch(crate::util::epoch_seconds());
        // A date far in the past so it is past the TTL.
        let old_date = "2000-01-01".to_owned();
        let sections = vec![
            IndexedSection {
                chunk_id: "chunk_rejected".to_owned(),
                domain: "d".to_owned(),
                path: "memory/a.md".to_owned(),
                heading_path: "# A".to_owned(),
                verified_at: Some(today),
                kind: "stable_fact".to_owned(),
            },
            IndexedSection {
                chunk_id: "chunk_stale_rejected".to_owned(),
                domain: "d".to_owned(),
                path: "memory/b.md".to_owned(),
                heading_path: "# B".to_owned(),
                verified_at: Some(old_date.clone()),
                kind: "stable_fact".to_owned(),
            },
            IndexedSection {
                chunk_id: "chunk_never_used".to_owned(),
                domain: "d".to_owned(),
                path: "memory/c.md".to_owned(),
                heading_path: "# C".to_owned(),
                verified_at: Some(old_date),
                kind: "stable_fact".to_owned(),
            },
        ];
        let mut tally = HealthTally::new();
        tally.insert(
            "chunk_rejected".to_owned(),
            ChunkHealth {
                rejected: 5,
                ..ChunkHealth::default()
            },
        );
        tally.insert(
            "chunk_stale_rejected".to_owned(),
            ChunkHealth {
                rejected: 5,
                ..ChunkHealth::default()
            },
        );

        let report = build_report(&sections, &tally);
        let rejected_paths: Vec<&str> = report
            .rejected_knowledge
            .iter()
            .map(|e| e.path.as_str())
            .collect();
        assert!(rejected_paths.contains(&"memory/a.md"));
        assert!(rejected_paths.contains(&"memory/b.md"));
        let stale_paths: Vec<&str> = report
            .stale_and_rejected
            .iter()
            .map(|e| e.path.as_str())
            .collect();
        assert_eq!(stale_paths, vec!["memory/b.md"]);
        let never: Vec<&str> = report.never_used.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(never, vec!["memory/c.md"]);
    }

    #[test]
    fn never_used_skips_derived_external_authority_blocks() {
        let old_date = "2000-01-01".to_owned();
        let sections = vec![IndexedSection {
            chunk_id: "chunk_derived".to_owned(),
            domain: "d".to_owned(),
            path: "memory/a.md".to_owned(),
            heading_path: "# A > 权威外部来源".to_owned(),
            verified_at: Some(old_date),
            kind: policy_kernel::constants::KIND_EXTERNAL_AUTHORITY.to_owned(),
        }];
        let report = build_report(&sections, &HealthTally::new());
        assert!(report.never_used.is_empty());
    }

    #[test]
    fn route_hint_is_none_without_a_rejection_signal() {
        assert!(route_hint(&ChunkHealth::default()).is_none());
        let hint = route_hint(&ChunkHealth {
            rejected: 4,
            used: 1,
            ..ChunkHealth::default()
        })
        .unwrap();
        assert!(hint.contains("rejected 4"));
    }
}
