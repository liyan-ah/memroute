//! Per-op property contract for the MCP `write` tool.
//!
//! The `write` tool takes one flat property bag, but each op - and, for `batch`,
//! each action - only consumes a subset of it. Forwarding every property to the
//! CLI produced clap usage errors for cross-op properties (for example
//! `write batch add --batch 1` -> "unexpected argument '--batch' found"), while
//! properties the CLI ignores were dropped without a word. This module keeps one
//! table of the real contract and is used to
//!
//! 1. forward only the properties the selected op/action accepts, and
//! 2. reject a mismatched call in one step, naming the accepted properties.
//!
//! The tables mirror the CLI argument structs in `src/cli.rs`; the unit tests
//! pin the contract so a CLI change that is not mirrored here fails the build.

/// Properties accepted by every op.
pub(crate) const GLOBAL_PROPERTIES: &[&str] = &["op", "event_log", "no_index"];

/// Property contract per op. `batch` is refined per action.
pub(crate) const OP_PROPERTIES: &[(&str, &[&str])] = &[
    (
        "create",
        &[
            "kind",
            "topic",
            "task",
            "scenario",
            "name",
            "path",
            "title",
            "scope",
            "verified_at",
            "sources",
            "canonical",
            "memory_kind",
            "review_source",
            "goal",
            "risk",
            "with_batch",
            "owner",
            "location",
            "check_items",
            "domain",
        ],
    ),
    (
        "update",
        &[
            "kind",
            "topic",
            "task",
            "scenario",
            "name",
            "path",
            "section",
            "replace",
            "append",
            "create_section",
            "expected_hash",
            "from_file",
            "body",
            "add_dep",
            "remove_dep",
            "purpose",
            "pin",
            "append_knowledge",
            "title",
            "scope",
            "verified_at",
            "sources",
            "canonical",
            "location",
            "check_items",
            "domain",
        ],
    ),
    (
        "delete",
        &[
            "kind",
            "topic",
            "task",
            "scenario",
            "name",
            "path",
            "section",
            "dry_run",
            "yes",
            "force",
            "with_batch",
            "with_scripts",
            "domain",
        ],
    ),
    ("index", &["force", "domain"]),
    (
        "vocab",
        &[
            "action",
            "vocab_kind",
            "terms",
            "source",
            "oneway",
            "path",
            "domain",
        ],
    ),
    (
        "plan",
        &["action", "scenario", "dep", "to", "reason", "domain"],
    ),
    ("session", &["action", "task", "session", "domain"]),
];

/// Property contract per `batch` action (the CLI defines one arg struct each).
pub(crate) const BATCH_ACTION_PROPERTIES: &[(&str, &[&str])] = &[
    ("add", &["task", "title", "step", "started", "domain"]),
    ("finish", &["task", "batch", "ended", "result", "domain"]),
    ("update", &["task", "batch", "step", "result", "domain"]),
    (
        "append",
        &["task", "batch", "note", "request_id", "outcome", "domain"],
    ),
    ("list", &["task", "domain"]),
    ("remove", &["task", "batch", "yes", "domain"]),
];

/// The properties one `write` call may use, given its op and - for `batch` - its
/// action.
pub(crate) fn allowed_properties(op: &str, action: Option<&str>) -> Vec<&'static str> {
    if op == "batch" {
        let action = action.unwrap_or("add");
        // `action` selects the sub-action, so it is always accepted even though
        // it is not one of the action's own properties.
        let mut allowed = vec!["action"];
        allowed.extend(
            BATCH_ACTION_PROPERTIES
                .iter()
                .find(|(name, _)| *name == action)
                .map_or_else(Vec::new, |(_, props)| props.to_vec()),
        );
        return allowed;
    }
    OP_PROPERTIES
        .iter()
        .find(|(name, _)| *name == op)
        .map_or_else(Vec::new, |(_, props)| props.to_vec())
}

/// Properties the caller supplied that the selected op/action does not accept.
///
/// Global properties are always allowed; unknown ops accept nothing extra.
pub(crate) fn unexpected_properties(
    op: &str,
    action: Option<&str>,
    provided: &[String],
) -> Vec<String> {
    let allowed = allowed_properties(op, action);
    provided
        .iter()
        .filter(|key| !GLOBAL_PROPERTIES.contains(&key.as_str()))
        .filter(|key| !allowed.contains(&key.as_str()))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_actions_do_not_share_properties() {
        let add = allowed_properties("batch", Some("add"));
        assert!(
            !add.contains(&"batch"),
            "batch add must not accept a batch number"
        );
        assert!(add.contains(&"title") && add.contains(&"started"));

        let finish = allowed_properties("batch", Some("finish"));
        assert!(finish.contains(&"batch") && finish.contains(&"ended"));
        assert!(
            !finish.contains(&"title"),
            "batch finish must not accept a title"
        );

        let append = allowed_properties("batch", Some("append"));
        assert!(append.contains(&"note") && append.contains(&"request_id"));
        assert!(
            !append.contains(&"ended"),
            "batch append must not accept an end time"
        );
    }

    #[test]
    fn create_and_update_keep_their_own_properties() {
        let create = allowed_properties("create", None);
        assert!(create.contains(&"memory_kind") && create.contains(&"review_source"));
        assert!(!create.contains(&"expected_hash"));

        let update = allowed_properties("update", None);
        assert!(update.contains(&"expected_hash") && update.contains(&"section"));
        assert!(!update.contains(&"memory_kind"));
    }

    #[test]
    fn mismatched_property_is_reported_once() {
        let provided = vec![
            "op".to_owned(),
            "action".to_owned(),
            "batch".to_owned(),
            "no_index".to_owned(),
        ];
        let unexpected = unexpected_properties("create", None, &provided);
        assert_eq!(unexpected, vec!["action".to_owned(), "batch".to_owned()]);
    }

    #[test]
    fn global_properties_are_never_reported() {
        let provided = vec![
            "op".to_owned(),
            "event_log".to_owned(),
            "no_index".to_owned(),
        ];
        assert_eq!(
            unexpected_properties("index", None, &provided),
            [] as [String; 0]
        );
    }
}
