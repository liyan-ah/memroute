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

use crate::{
    cli::{Cli, FeedbackOutcome},
    config::EVENT_LOG_PATH,
    manifest::{Manifest, manifest_fingerprint},
    search::SearchResult,
    util::{compact_timestamp, elapsed_millis, epoch_millis},
};

pub(crate) static REQUEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Shortest id prefix accepted when resolving a route request id.
pub(crate) const MIN_REQUEST_ID_PREFIX: usize = 4;

/// Hex digits of the per-second suffix in a route request id.
const REQUEST_ID_SUFFIX_HEX: usize = 6;

/// Build a route request id of the form `route_<yyMMddHHmmss>_<6 hex>`.
///
/// The UTC second makes the id sortable and self-describing (a reader sees
/// when the route ran); the suffix disambiguates several routes in the same
/// second (`epoch_millis ^ pid` plus a per-process counter).
pub(crate) fn new_request_id() -> String {
    let epoch_millis = epoch_millis();
    let seconds = epoch_millis / 1000;
    let sequence = REQUEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let mixed = epoch_millis
        ^ (u64::from(std::process::id()) << 16)
        ^ sequence.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mask = (1u64 << (REQUEST_ID_SUFFIX_HEX * 4)) - 1;
    format!(
        "route_{}_{:0width$x}",
        compact_timestamp(seconds),
        mixed & mask,
        width = REQUEST_ID_SUFFIX_HEX
    )
}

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

    /// Resolve a route request id.
    ///
    /// Accepts the full `route_<yyMMddHHmmss>_<6 hex>` id, an unambiguous
    /// prefix of its tail (`route_261231`, `261231`), or a legacy
    /// `route_<64 hex>` sha256 id. Matching only looks at `route_invoked`
    /// events. An ambiguous prefix fails with the list of matching ids rather
    /// than guessing; a prefix shorter than `MIN_REQUEST_ID_PREFIX` chars is
    /// rejected as not-found-with-hint.
    pub(crate) fn route_event(&self, request_id: &str) -> Result<RouteInvocationEvent> {
        let raw = fs::read_to_string(&self.path)
            .with_context(|| format!("read event log {}", self.path.display()))?;
        let mut exact: Option<RouteInvocationEvent> = None;
        let mut prefixed: Vec<RouteInvocationEvent> = Vec::new();
        let needle = request_id.trim();
        // An id is `route_<tail>`; a prefix may be given with or without the
        // `route_` prefix, so match the needle against the tail. A bare
        // `route_` (no tail) is not a usable prefix.
        let tail_needle = needle
            .strip_prefix("route_")
            .unwrap_or(needle)
            .trim()
            .to_ascii_lowercase();
        for line in raw.lines().rev().filter(|line| !line.trim().is_empty()) {
            let value: serde_json::Value = serde_json::from_str(line)
                .with_context(|| format!("parse event log {}", self.path.display()))?;
            if value.get("event_type").and_then(serde_json::Value::as_str) != Some("route_invoked")
            {
                continue;
            }
            let Some(candidate_id) = value.get("request_id").and_then(serde_json::Value::as_str)
            else {
                continue;
            };
            if candidate_id == needle && exact.is_none() {
                exact =
                    Some(serde_json::from_value(value).context("parse route invocation event")?);
                continue;
            }
            // Match the prefix against the id tail so both `route_26123116`
            // and `26123116` resolve; the tail is compared case-insensitively.
            if let Some(tail) = candidate_id.strip_prefix("route_")
                && tail_needle.len() >= MIN_REQUEST_ID_PREFIX
                && tail.to_ascii_lowercase().starts_with(&tail_needle)
            {
                prefixed
                    .push(serde_json::from_value(value).context("parse route invocation event")?);
            }
        }
        if let Some(event) = exact {
            return Ok(event);
        }
        // A prefix search walks the whole log newest-first; the last recorded
        // match wins, consistent with the exact path scanning in reverse.
        match prefixed.len() {
            1 => Ok(prefixed.remove(0)),
            0 => Err(crate::error::fail(
                "route_request_not_found",
                format!(
                    "route request `{request_id}` was not found in {}",
                    self.path.display()
                ),
            )
            .with_fix_hint(format!(
                "use the request_id printed by the route invocation that produced the candidates; \
                 a prefix of at least {MIN_REQUEST_ID_PREFIX} chars resolves unambiguously \
                 (e.g. `route_261231` or `261231`)"
            ))
            .into()),
            _ => {
                let mut ids = prefixed
                    .iter()
                    .map(|event| event.request_id.clone())
                    .collect::<Vec<_>>();
                ids.sort();
                ids.dedup();
                Err(crate::error::fail(
                    "route_request_id_ambiguous",
                    format!(
                        "route request `{request_id}` matches {} recorded routes: {}",
                        ids.len(),
                        ids.join(", ")
                    ),
                )
                .with_fix_hint(
                    "pass a longer prefix or the full request_id printed by the route invocation",
                )
                .into())
            }
        }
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
            citations: 0,
            recall_arms: Vec::new(),
            excerpt: Some("sensitive source text".to_owned()),
        }];
        let candidates = event_candidates(&results);
        let serialized = serde_json::to_string(&candidates).unwrap();
        assert_eq!(candidates[0].chunk_id, "chunk_test");
        assert!(!serialized.contains("private.md"));
        assert!(!serialized.contains("sensitive source text"));
        assert!(!serialized.contains("secret-entity"));
    }

    fn route_event_fixture(request_id: &str) -> RouteInvocationEvent {
        RouteInvocationEvent {
            schema_version: 1,
            event_type: "route_invoked".to_owned(),
            timestamp_epoch_millis: 0,
            request_id: request_id.to_owned(),
            task_id: None,
            domain: "demo".to_owned(),
            intent_fingerprint: None,
            risk: "normal".to_owned(),
            scopes: Vec::new(),
            duration_millis: 0,
            index_fingerprint: "sha256:test".to_owned(),
            l1_context: Vec::new(),
            l2_context: Vec::new(),
            refs: Vec::new(),
        }
    }

    fn log_with(ids: &[&str]) -> (TempDir, EventLog) {
        let temp = TempDir::new().unwrap();
        let event_log = EventLog {
            path: temp.path().join("events.jsonl"),
        };
        for id in ids {
            event_log.append(&route_event_fixture(id)).unwrap();
        }
        (temp, event_log)
    }

    #[test]
    fn route_event_resolves_full_id_prefix_and_bare_tail() {
        let (_temp, event_log) = log_with(&["route_261231161012_a1b2c3"]);
        let full = event_log.route_event("route_261231161012_a1b2c3").unwrap();
        assert_eq!(full.request_id, "route_261231161012_a1b2c3");
        for needle in [
            "route_261231161012_a1b2c3",
            "route_261231161012",
            "route_261231",
            "261231",
            "261231161012_A1B2C3",
        ] {
            let resolved = event_log.route_event(needle).unwrap();
            assert_eq!(resolved.request_id, "route_261231161012_a1b2c3", "{needle}");
        }
    }

    #[test]
    fn legacy_sha256_id_prefix_still_resolves() {
        let (_temp, event_log) = log_with(&["route_3f9a2b1c4d5e6f00"]);
        for needle in ["route_3f9a2b1c4d5e", "route_3f9a", "3f9a", "3F9A"] {
            let resolved = event_log.route_event(needle).unwrap();
            assert_eq!(resolved.request_id, "route_3f9a2b1c4d5e6f00", "{needle}");
        }
    }

    #[test]
    fn route_event_rejects_ambiguous_prefix_listing_matches() {
        let (_temp, event_log) = log_with(&["route_3f9a0000aaaa", "route_3f9a1111bbbb"]);
        let error = event_log.route_event("route_3f9a").unwrap_err();
        let payload = crate::error::payload_of(&error).unwrap();
        assert_eq!(payload.code, "route_request_id_ambiguous");
        assert!(
            payload.message.contains("route_3f9a0000aaaa"),
            "{payload:?}"
        );
        assert!(
            payload.message.contains("route_3f9a1111bbbb"),
            "{payload:?}"
        );
        assert!(payload.fix_hint.is_some());
        // A longer prefix disambiguates again.
        let resolved = event_log.route_event("3f9a1111").unwrap();
        assert_eq!(resolved.request_id, "route_3f9a1111bbbb");
    }

    #[test]
    fn route_event_hint_and_not_found_for_unknown_or_too_short_prefix() {
        let (_temp, event_log) = log_with(&["route_3f9a2b1c4d5e"]);
        for needle in ["route_deadbeef", "3f9", ""] {
            let error = event_log.route_event(needle).unwrap_err();
            let payload = crate::error::payload_of(&error).unwrap();
            assert_eq!(payload.code, "route_request_not_found", "{needle}");
            assert!(
                payload
                    .fix_hint
                    .as_deref()
                    .is_some_and(|hint| hint.contains("prefix")),
                "{needle}: {payload:?}"
            );
        }
    }

    #[test]
    fn new_request_id_carries_a_utc_second_and_six_hex_suffix() {
        let id = new_request_id();
        let (prefix, tail) = id.split_once('_').unwrap();
        assert_eq!(prefix, "route");
        let (stamp, suffix) = tail.split_once('_').unwrap();
        assert_eq!(stamp.len(), 12, "{id}");
        assert!(stamp.bytes().all(|byte| byte.is_ascii_digit()), "{id}");
        assert_eq!(suffix.len(), 6, "{id}");
        assert!(suffix.bytes().all(|byte| byte.is_ascii_hexdigit()), "{id}");
        assert_eq!(id.len(), 6 + 12 + 1 + 6);
        // Two consecutive ids in the same second still differ.
        assert_ne!(id, new_request_id());
    }

    #[test]
    fn new_request_id_is_sortable_by_time() {
        let earlier = new_request_id();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let later = new_request_id();
        assert!(
            earlier.split('_').nth(1) < later.split('_').nth(1),
            "{earlier} {later}"
        );
    }
}
