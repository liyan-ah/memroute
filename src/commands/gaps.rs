//! `gaps`: summarize `needs-ref` feedback so knowledge gaps are visible and can
//! be filled by targeted research or Ref registration.

use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use crate::{
    cli::GapsArgs,
    config::Config,
    events::{EventLog, LoggedEvent, parse_event_log},
    util::{datetime_from_epoch, print_output},
};

#[derive(Debug, Serialize)]
pub(crate) struct GapsOutput {
    pub(crate) total: usize,
    pub(crate) gaps: Vec<GapEntry>,
    pub(crate) notes: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct GapEntry {
    pub(crate) request_id: String,
    pub(crate) workspace: String,
    pub(crate) task_id: Option<String>,
    pub(crate) timestamp: String,
    pub(crate) candidates: usize,
}

pub(crate) fn gaps_command(
    _root: &Path,
    _config: &Config,
    args: &GapsArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let Some(event_log) = event_log else {
        anyhow::bail!("gaps requires the local event log; rerun with event logging enabled");
    };
    let parsed = parse_event_log(&event_log.path)?;
    let mut route_events = Vec::new();
    let mut gap_events = Vec::new();
    for event in &parsed.events {
        match event {
            LoggedEvent::RouteInvoked(route) => route_events.push(route),
            LoggedEvent::RouteFeedback(feedback) if feedback.outcome.as_str() == "needs_ref" => {
                gap_events.push(feedback);
            }
            _ => {}
        }
    }
    let mut gaps = Vec::new();
    for feedback in gap_events {
        let Some(route) = route_events
            .iter()
            .find(|route| route.request_id == feedback.request_id)
        else {
            continue;
        };
        if let Some(workspace) = args.workspace.as_deref()
            && route.workspace != workspace
        {
            continue;
        }
        gaps.push(GapEntry {
            request_id: feedback.request_id.clone(),
            workspace: route.workspace.clone(),
            task_id: route.task_id.clone(),
            timestamp: datetime_from_epoch(feedback.timestamp_epoch_millis / 1000),
            candidates: route.l1_context.len() + route.l2_context.len() + route.refs.len(),
        });
    }
    gaps.sort_by(|left, right| right.timestamp.cmp(&left.timestamp));
    let total = gaps.len();
    let mut notes = vec![
        "needs-ref marks a candidate as insufficient; fill the gap by registering a Ref or adding confirmed knowledge, then re-verify."
            .to_owned(),
    ];
    if total == 0 {
        notes.push("No needs-ref feedback recorded yet.".to_owned());
    }
    print_output(&GapsOutput { total, gaps, notes })
}
