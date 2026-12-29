use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

use anyhow::{Context, Result};
use fs2::FileExt;
use policy_kernel::rank::rank_of;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    cli::{Cli, FeedbackOutcome},
    config::EVENT_LOG_PATH,
    manifest::{Manifest, manifest_fingerprint},
    search::SearchResult,
    util::{elapsed_millis, epoch_millis},
};

pub(crate) static REQUEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Rewrite the event log, keeping only well-formed JSON lines.
///
/// Returns `(kept, dropped)`. Malformed lines are copied next to the log as
/// `<name>.repaired` so nothing is silently lost, and the rewritten log is
/// installed with an atomic rename.
///
/// The event log is a local append-only file that a killed process can leave
/// half-written; `analyze` then reports malformed records and excludes them
/// from every metric, which makes the longitudinal numbers unusable. Repairing
/// is therefore a prerequisite for trusting `analyze` again.
pub(crate) fn repair_event_log(path: &Path) -> Result<(usize, usize)> {
    if !path.exists() {
        return Ok((0, 0));
    }
    let raw =
        fs::read_to_string(path).with_context(|| format!("read event log {}", path.display()))?;
    let mut kept = String::new();
    let mut dropped = String::new();
    let (mut kept_count, mut dropped_count) = (0usize, 0usize);
    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        // Same criterion as `parse_event_log`: a line is malformed when its JSON
        // is broken, or when the value does not deserialize into a known event
        // shape (JSON validity alone keeps those lines).
        let mut broken = false;
        for value in serde_json::Deserializer::from_str(line).into_iter::<serde_json::Value>() {
            match value {
                Err(_) => {
                    broken = true;
                    break;
                }
                Ok(value) => {
                    if parse_logged_event(value).is_err() {
                        broken = true;
                        break;
                    }
                }
            }
        }
        if broken {
            dropped.push_str(line);
            dropped.push('\n');
            dropped_count += 1;
        } else {
            kept.push_str(line);
            kept.push('\n');
            kept_count += 1;
        }
    }
    if dropped_count > 0 {
        let backup = path.with_extension("repaired");
        fs::write(&backup, &dropped).with_context(|| format!("write {}", backup.display()))?;
    }
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, &kept).with_context(|| format!("write {}", temporary.display()))?;
    fs::rename(&temporary, path)
        .with_context(|| format!("replace event log {}", path.display()))?;
    Ok((kept_count, dropped_count))
}

#[derive(Clone, Debug)]
pub(crate) struct EventLog {
    pub(crate) path: PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CommandInvocationEvent {
    pub(crate) schema_version: u8,
    pub(crate) event_type: String,
    pub(crate) timestamp_epoch_millis: u64,
    pub(crate) command: String,
    pub(crate) duration_millis: u64,
    pub(crate) index_fingerprint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) domain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) result_count: Option<usize>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct RouteInvocationEvent {
    pub(crate) schema_version: u8,
    pub(crate) event_type: String,
    pub(crate) timestamp_epoch_millis: u64,
    pub(crate) request_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) task_id: Option<String>,
    pub(crate) domain: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) intent_fingerprint: Option<String>,
    pub(crate) risk: String,
    pub(crate) scopes: Vec<String>,
    pub(crate) duration_millis: u64,
    pub(crate) index_fingerprint: String,
    #[serde(default)]
    pub(crate) l1_context: Vec<EventCandidate>,
    #[serde(default)]
    pub(crate) l2_context: Vec<EventCandidate>,
    /// Ref (external authority) candidates; `l3_authorities` remains a read alias.
    #[serde(default, alias = "l3_authorities")]
    pub(crate) refs: Vec<EventCandidate>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct EventCandidate {
    pub(crate) chunk_id: String,
    pub(crate) rank: usize,
    pub(crate) kind: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FeedbackEvent {
    pub(crate) schema_version: u8,
    pub(crate) event_type: String,
    pub(crate) timestamp_epoch_millis: u64,
    pub(crate) request_id: String,
    pub(crate) outcome: FeedbackOutcome,
    pub(crate) chunk_ids: Vec<String>,
}

#[derive(Debug)]
pub(crate) enum LoggedEvent {
    CommandInvoked(CommandInvocationEvent),
    RouteInvoked(RouteInvocationEvent),
    RouteFeedback(FeedbackEvent),
}

#[derive(Debug)]
pub(crate) struct ParsedEventLog {
    pub(crate) events: Vec<LoggedEvent>,
    pub(crate) physical_line_count: usize,
    pub(crate) concatenated_event_lines: usize,
    pub(crate) malformed_line_count: usize,
}

pub(crate) fn parse_event_log(path: &Path) -> Result<ParsedEventLog> {
    if !path.exists() {
        return Ok(ParsedEventLog {
            events: Vec::new(),
            physical_line_count: 0,
            concatenated_event_lines: 0,
            malformed_line_count: 0,
        });
    }
    let raw =
        fs::read_to_string(path).with_context(|| format!("read event log {}", path.display()))?;
    let mut events = Vec::new();
    let mut physical_line_count = 0;
    let mut concatenated_event_lines = 0;
    let mut malformed_line_count = 0;
    for line in raw.lines().filter(|line| !line.trim().is_empty()) {
        physical_line_count += 1;
        let deserializer =
            serde_json::Deserializer::from_str(line).into_iter::<serde_json::Value>();
        let mut parsed_on_line = 0;
        for value in deserializer {
            let Ok(value) = value else {
                malformed_line_count += 1;
                break;
            };
            let event = match parse_logged_event(value) {
                Ok(Some(event)) => event,
                Ok(None) => continue,
                Err(_) => {
                    malformed_line_count += 1;
                    continue;
                }
            };
            parsed_on_line += 1;
            events.push(event);
        }
        if parsed_on_line > 1 {
            concatenated_event_lines += 1;
        }
    }
    Ok(ParsedEventLog {
        events,
        physical_line_count,
        concatenated_event_lines,
        malformed_line_count,
    })
}

pub(crate) fn parse_logged_event(value: serde_json::Value) -> Result<Option<LoggedEvent>> {
    match value.get("event_type").and_then(serde_json::Value::as_str) {
        Some("command_invoked") => serde_json::from_value(value)
            .map(LoggedEvent::CommandInvoked)
            .map(Some)
            .context("parse command invocation event"),
        Some("route_invoked") => serde_json::from_value(value)
            .map(LoggedEvent::RouteInvoked)
            .map(Some)
            .context("parse route invocation event"),
        Some("route_feedback") => serde_json::from_value(value)
            .map(LoggedEvent::RouteFeedback)
            .map(Some)
            .context("parse route feedback event"),
        _ => Ok(None),
    }
}

pub(crate) fn event_log_for_cli(root: &Path, cli: &Cli) -> Option<EventLog> {
    if cli.no_event_log {
        return None;
    }
    let requested_path = match cli.event_log.as_deref() {
        Some("off") => return None,
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(EVENT_LOG_PATH),
    };
    let path = if requested_path.is_absolute() {
        requested_path
    } else {
        root.join(requested_path)
    };
    Some(EventLog { path })
}

impl EventLog {
    pub(crate) fn append<T: Serialize>(&self, event: &T) -> Result<()> {
        let parent = self.path.parent().context("event log must have a parent")?;
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        // One event is one write syscall: `writeln!` would issue the payload and
        // the newline separately, so a process killed in between left a
        // half-line (and the next append started on that line). The lock below
        // keeps concurrent writers apart; the single write keeps each line
        // whole.
        let mut line = serde_json::to_vec(event)?;
        line.push(b'\n');
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .with_context(|| format!("open event log {}", self.path.display()))?;
        file.lock_exclusive()
            .with_context(|| format!("lock event log {}", self.path.display()))?;
        let result = (|| {
            file.write_all(&line)
                .with_context(|| format!("write event log {}", self.path.display()))?;
            file.sync_data()
                .with_context(|| format!("sync event log {}", self.path.display()))
        })();
        let unlock_result = FileExt::unlock(&file)
            .with_context(|| format!("unlock event log {}", self.path.display()));
        result?;
        unlock_result
    }

    pub(crate) fn route_event(&self, request_id: &str) -> Result<RouteInvocationEvent> {
        let raw = fs::read_to_string(&self.path)
            .with_context(|| format!("read event log {}", self.path.display()))?;
        for line in raw.lines().rev().filter(|line| !line.trim().is_empty()) {
            let value: serde_json::Value = serde_json::from_str(line)
                .with_context(|| format!("parse event log {}", self.path.display()))?;
            if value.get("event_type").and_then(serde_json::Value::as_str) == Some("route_invoked")
                && value.get("request_id").and_then(serde_json::Value::as_str) == Some(request_id)
            {
                return serde_json::from_value(value).context("parse route invocation event");
            }
        }
        Err(crate::error::fail(
            "route_request_not_found",
            format!(
                "route request `{request_id}` was not found in {}",
                self.path.display()
            ),
        )
        .with_fix_hint(
            "use the request_id printed by the route invocation that produced the candidates",
        )
        .into())
    }
}

pub(crate) fn emit_command_invocation(
    event_log: Option<&EventLog>,
    command: &str,
    started: Instant,
    manifest: &Manifest,
    domain: Option<String>,
    result_count: Option<usize>,
) -> Result<()> {
    if let Some(event_log) = event_log {
        event_log.append(&CommandInvocationEvent {
            schema_version: 1,
            event_type: "command_invoked".to_owned(),
            timestamp_epoch_millis: epoch_millis(),
            command: command.to_owned(),
            duration_millis: elapsed_millis(started),
            index_fingerprint: manifest_fingerprint(manifest),
            domain,
            result_count,
        })?;
    }
    Ok(())
}

pub(crate) fn event_candidates(results: &[SearchResult]) -> Vec<EventCandidate> {
    results
        .iter()
        .enumerate()
        .map(|(index, result)| EventCandidate {
            chunk_id: result.chunk_id.clone(),
            rank: rank_of(index),
            kind: result.kind.clone(),
        })
        .collect()
}

pub(crate) fn new_request_id() -> String {
    let sequence = REQUEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let mut hasher = Sha256::new();
    hasher.update(epoch_millis().to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(sequence.to_le_bytes());
    format!("route_{:x}", hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Command, IndexArgs};
    use crate::util::content_hash;
    use policy_kernel::constants::KIND_STABLE_FACT;
    use tempfile::TempDir;

    #[test]
    fn event_log_append_serializes_concurrent_writers_as_jsonl() {
        let temp = TempDir::new().unwrap();
        let event_log = EventLog {
            path: temp.path().join("events.jsonl"),
        };
        let workers = (0..16)
            .map(|index| {
                let event_log = event_log.clone();
                std::thread::spawn(move || {
                    event_log
                        .append(&CommandInvocationEvent {
                            schema_version: 1,
                            event_type: "command_invoked".to_owned(),
                            timestamp_epoch_millis: index,
                            command: "index".to_owned(),
                            duration_millis: 0,
                            index_fingerprint: "sha256:test".to_owned(),
                            domain: None,
                            result_count: None,
                        })
                        .unwrap();
                })
            })
            .collect::<Vec<_>>();
        for worker in workers {
            worker.join().unwrap();
        }

        let contents = fs::read_to_string(&event_log.path).unwrap();
        let events = contents
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(events.len(), 16);
        assert!(
            events
                .iter()
                .all(|event| event["event_type"] == "command_invoked")
        );
    }

    #[test]
    fn event_log_selection_defaults_to_memroute_and_honors_opt_out() {
        let root = Path::new("/workspace");
        let mut cli = Cli {
            root: None,
            event_log: None,
            no_event_log: false,
            json: false,
            no_index: false,
            command: Command::Index(IndexArgs { force: false }),
        };

        assert_eq!(
            event_log_for_cli(root, &cli).unwrap().path,
            root.join(EVENT_LOG_PATH)
        );

        cli.event_log = Some("local/usage.jsonl".to_owned());
        assert_eq!(
            event_log_for_cli(root, &cli).unwrap().path,
            root.join("local/usage.jsonl")
        );

        cli.event_log = Some("off".to_owned());
        assert!(event_log_for_cli(root, &cli).is_none());

        cli.event_log = None;
        cli.no_event_log = true;
        assert!(event_log_for_cli(root, &cli).is_none());
    }

    #[test]
    fn route_event_candidates_do_not_include_source_content() {
        let results = vec![SearchResult {
            score: 1.0,
            chunk_id: "chunk_test".to_owned(),
            domain: "demo".to_owned(),
            kind: KIND_STABLE_FACT.to_owned(),
            path: "memory/private.md".to_owned(),
            heading_path: "Sensitive heading".to_owned(),
            line_start: 1,
            line_end: 2,
            title: "Sensitive title".to_owned(),
            entities: vec!["secret-entity".to_owned()],
            entity_terms: Vec::new(),
            environment: vec!["production".to_owned()],
            lifecycle: Vec::new(),
            source_urls: vec!["https://private.example".to_owned()],
            verified_at: None,
            canonical_ref: None,
            content_hash: content_hash("sensitive source text"),
            excerpt: Some("sensitive source text".to_owned()),
        }];
        let candidates = event_candidates(&results);
        let serialized = serde_json::to_string(&candidates).unwrap();
        assert_eq!(candidates[0].chunk_id, "chunk_test");
        assert!(!serialized.contains("private.md"));
        assert!(!serialized.contains("sensitive source text"));
        assert!(!serialized.contains("secret-entity"));
    }
}
