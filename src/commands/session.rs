//! `session`: lightweight agent task sessions.
//!
//! A session binds a task to the route requests issued during it so feedback
//! coverage can be reported and closed out in one step. Session state lives in
//! `.memroute/sessions/<id>.json` (derived data, safe to delete).

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::{
    cli::{SessionArgs, SessionCommand},
    config::{Config, SESSIONS_DIR},
    events::{EventLog, LoggedEvent, parse_event_log},
    manifest::read_manifest,
    util::{epoch_millis, now_stamp, print_output, value_fingerprint},
};

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Session {
    pub(crate) id: String,
    pub(crate) task: String,
    pub(crate) domain: String,
    pub(crate) started_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ended_at: Option<String>,
    #[serde(default)]
    pub(crate) route_requests: Vec<String>,
}

impl Session {
    pub(crate) const fn is_open(&self) -> bool {
        self.ended_at.is_none()
    }
}

fn sessions_dir(root: &Path) -> PathBuf {
    root.join(SESSIONS_DIR)
}

fn session_path(root: &Path, id: &str) -> PathBuf {
    sessions_dir(root).join(format!("{id}.json"))
}

pub(crate) fn load_session(root: &Path, id: &str) -> Result<Session> {
    let path = session_path(root, id);
    let raw =
        fs::read_to_string(&path).with_context(|| format!("read session {}", path.display()))?;
    serde_json::from_str(&raw).context("parse session")
}

pub(crate) fn save_session(root: &Path, session: &Session) -> Result<()> {
    let path = session_path(root, &session.id);
    let parent = path.parent().context("session path must have a parent")?;
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    fs::write(&path, serde_json::to_string_pretty(session)?)
        .with_context(|| format!("write session {}", path.display()))
}

/// Record a route request against an open session (used by `route --session`).
pub(crate) fn record_route_request(root: &Path, session_id: &str, request_id: &str) -> Result<()> {
    let mut session = load_session(root, session_id)?;
    if !session.is_open() {
        bail!("session `{session_id}` is closed; start a new session");
    }
    if !session.route_requests.contains(&request_id.to_owned()) {
        session.route_requests.push(request_id.to_owned());
        save_session(root, &session)?;
    }
    Ok(())
}

pub(crate) fn session_command(
    root: &Path,
    config: &Config,
    args: SessionArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    match args.command {
        SessionCommand::Begin(begin) => begin_session(root, config, &begin, event_log),
        SessionCommand::End(end) => end_session(root, &end, event_log),
        SessionCommand::List(_) => list_sessions(root),
    }
}

fn begin_session(
    root: &Path,
    config: &Config,
    begin: &crate::cli::SessionBeginArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let domain = crate::config::resolve_domain(root, config, begin.domain.name())?;
    let id = format!(
        "session_{}",
        value_fingerprint(&format!(
            "{}:{}:{}",
            domain.name,
            begin.task.name(),
            epoch_millis()
        ))
    );
    let session = Session {
        id,
        task: begin.task.name().to_owned(),
        domain: domain.name.clone(),
        started_at: now_stamp(),
        ended_at: None,
        route_requests: Vec::new(),
    };
    save_session(root, &session)?;
    let manifest = read_manifest(&root.join(&config.manifest_path))?;
    crate::events::emit_command_invocation(
        event_log,
        "session begin",
        std::time::Instant::now(),
        &manifest,
        Some(domain.name.clone()),
        None,
    )?;
    print_output(&session)
}

fn end_session(
    root: &Path,
    end: &crate::cli::SessionEndArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let mut session = load_session(root, &end.session)?;
    if !session.is_open() {
        bail!("session `{}` is already closed", end.session);
    }
    session.ended_at = Some(now_stamp());
    save_session(root, &session)?;
    let coverage = session_coverage(event_log, &session);
    let output = SessionEndOutput {
        session,
        coverage,
        notes: vec![
            "Session closed; route requests recorded in it can be reviewed with `memroute feedback --session <id> --outcome <outcome>` before closure."
                .to_owned(),
        ],
    };
    print_output(&output)
}

fn list_sessions(root: &Path) -> Result<()> {
    let dir = sessions_dir(root);
    let mut sessions = Vec::new();
    if dir.is_dir() {
        for entry in fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "json")
                && let Ok(session) =
                    load_session(root, &path.file_stem().unwrap().to_string_lossy())
            {
                sessions.push(session);
            }
        }
    }
    sessions.sort_by(|left, right| right.started_at.cmp(&left.started_at));
    print_output(&SessionsOutput {
        sessions: sessions.len(),
        session_list: sessions,
    })
}

#[derive(Debug, Serialize)]
struct SessionsOutput {
    sessions: usize,
    session_list: Vec<Session>,
}

#[derive(Debug, Serialize)]
pub(crate) struct SessionEndOutput {
    pub(crate) session: Session,
    pub(crate) coverage: SessionCoverage,
    pub(crate) notes: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct SessionCoverage {
    pub(crate) route_requests: usize,
    pub(crate) fed_back_requests: usize,
    pub(crate) coverage_percent: usize,
}

pub(crate) fn session_coverage(event_log: Option<&EventLog>, session: &Session) -> SessionCoverage {
    let Some(event_log) = event_log else {
        return SessionCoverage {
            route_requests: session.route_requests.len(),
            fed_back_requests: 0,
            coverage_percent: 0,
        };
    };
    let Ok(parsed) = parse_event_log(&event_log.path) else {
        return SessionCoverage {
            route_requests: session.route_requests.len(),
            fed_back_requests: 0,
            coverage_percent: 0,
        };
    };
    let feedback_requests = parsed
        .events
        .iter()
        .filter_map(|event| match event {
            LoggedEvent::RouteFeedback(feedback) => Some(feedback.request_id.clone()),
            _ => None,
        })
        .collect::<HashSet<_>>();
    let fed_back = session
        .route_requests
        .iter()
        .filter(|request_id| feedback_requests.contains(*request_id))
        .count();
    let coverage_percent = if session.route_requests.is_empty() {
        100
    } else {
        fed_back * 100 / session.route_requests.len()
    };
    SessionCoverage {
        route_requests: session.route_requests.len(),
        fed_back_requests: fed_back,
        coverage_percent,
    }
}
