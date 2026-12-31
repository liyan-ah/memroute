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
    ("init", &["domain"]),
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

/// One op's `(action, properties)` table.
pub(crate) type ActionProperties = &'static [(&'static str, &'static [&'static str])];

/// Property contract per `action` for the ops that take a sub-command besides
/// `batch`: `vocab` (list|add|remove|stats|export|import), `plan`
/// (check|rebind), `session` (begin|end|list).
///
/// Mirrors the CLI sub-command arg structs in `src/cli.rs` the same way
/// `BATCH_ACTION_PROPERTIES` does for `batch`; `allowed_properties` and the
/// schema branches both read this table.
pub(crate) const SUB_ACTION_PROPERTIES: &[(&str, ActionProperties)] = &[
    (
        "vocab",
        &[
            // `vocab list` ignores --domain, but still accepts the flag.
            ("list", &["vocab_kind", "domain"]),
            ("add", &["vocab_kind", "terms", "source", "oneway"]),
            ("remove", &["vocab_kind", "terms"]),
            ("stats", &["domain"]),
            ("export", &["path"]),
            ("import", &["path"]),
        ],
    ),
    (
        "plan",
        &[
            ("check", &["scenario", "domain"]),
            ("rebind", &["scenario", "domain", "dep", "to", "reason"]),
        ],
    ),
    (
        "session",
        &[
            ("begin", &["domain", "task"]),
            ("end", &["session"]),
            ("list", &["domain"]),
        ],
    ),
];

/// The `(action, properties)` table of one op, if the op takes a sub-command.
fn action_table(op: &str) -> Option<ActionProperties> {
    SUB_ACTION_PROPERTIES
        .iter()
        .find(|(name, _)| *name == op)
        .map(|(_, table)| *table)
}

/// Whether `value` is one of the `batch` sub-command names.
///
/// Used to tell apart `{action: "update"}` (which means `op: "update"`) from
/// `{op: "batch", action: "update"}`; a `write` call without `op` whose
/// `action` is a batch sub-command gets a dedicated hint instead of a bare
/// "requires op" error.
pub(crate) fn is_batch_action(value: &str) -> bool {
    BATCH_ACTION_PROPERTIES
        .iter()
        .any(|(name, _)| *name == value)
}

/// The properties one `write` call may use, given its op and - for `batch`,
/// `vocab`, `plan` and `session` - its action.
pub(crate) fn allowed_properties(op: &str, action: Option<&str>) -> Vec<&'static str> {
    let table = if op == "batch" {
        BATCH_ACTION_PROPERTIES
    } else if let Some(table) = action_table(op) {
        table
    } else {
        return OP_PROPERTIES
            .iter()
            .find(|(name, _)| *name == op)
            .map_or_else(Vec::new, |(_, props)| props.to_vec());
    };
    let default_action = table.first().map_or("", |(name, _)| *name);
    let action = action.unwrap_or(default_action);
    // `action` selects the sub-action, so it is always accepted even though
    // it is not one of the action's own properties.
    let mut allowed = vec!["action"];
    allowed.extend(
        table
            .iter()
            .find(|(name, _)| *name == action)
            .map_or_else(Vec::new, |(_, props)| props.to_vec()),
    );
    allowed
}

/// JSON-Schema `if`/`then` branches that spell out, per op (and per batch
/// action), exactly which properties a `write` call may carry.
///
/// `tools/list` hands the agent the 56-property flat bag as one object; without
/// these branches the only way to learn that `batch add` rejects `batch` was to
/// call it and read the error. The branches are derived from the same tables
/// used for validation, so the schema and the error contract cannot drift.
///
/// Each branch is `{"if": {"properties": {"op": {"const": "..."}},
/// "required": ["op"]}, "then": {"properties": {"<allowed>": {}}, ...}}`.
/// `additionalProperties` is intentionally not set to `false`: the global
/// properties (`event_log`, `no_index`) are accepted by every op and the
/// runtime check already reports a precise list.
pub(crate) fn write_schema_branches() -> Vec<serde_json::Value> {
    use serde_json::json;

    let mut branches = Vec::new();
    for (op, properties) in OP_PROPERTIES {
        let description = action_table(op).map_or_else(
            || format!("op `{op}` accepts: {}", properties.join(", ")),
            |table| {
                format!(
                    "op `{op}` accepts: {} (action: {})",
                    properties.join(", "),
                    table
                        .iter()
                        .map(|(action, _)| *action)
                        .collect::<Vec<_>>()
                        .join("|")
                )
            },
        );
        branches.push(json!({
            "if": { "properties": { "op": { "const": op } }, "required": ["op"] },
            "then": {
                "description": description,
                "properties": permissive_property_map(properties)
            }
        }));
    }
    // `batch` is refined per action; `action` selects the sub-command. The
    // other sub-command ops (`vocab` / `plan` / `session`) get the same
    // treatment from `SUB_ACTION_PROPERTIES`.
    let action_tables = std::iter::once(("batch", BATCH_ACTION_PROPERTIES))
        .chain(SUB_ACTION_PROPERTIES.iter().copied());
    for (op, table) in action_tables {
        for (action, properties) in table {
            branches.push(json!({
                "if": {
                    "properties": {
                        "op": { "const": op },
                        "action": { "const": action }
                    },
                    "required": ["op", "action"]
                },
                "then": {
                    "description": format!("{op} action `{action}` accepts: {}", properties.join(", ")),
                    "properties": permissive_property_map(properties)
                }
            }));
        }
    }
    // `action` used as the op alias: `{action: "create"}` (no `op`) behaves
    // like `op: "create"` for the non-batch ops.
    for (op, properties) in OP_PROPERTIES {
        branches.push(json!({
            "if": {
                "properties": { "action": { "const": op } },
                "required": ["action"],
                "not": { "required": ["op"] }
            },
            "then": {
                "description": format!("`action: \"{op}\"` with no `op` is op `{op}`, accepting: {}", properties.join(", ")),
                "properties": permissive_property_map(properties)
            }
        }));
    }
    branches
}

/// `{ "<name>": {}, ... }` over the allowed names plus the global ones: the
/// branch narrows *which* properties apply, while the real types stay in the
/// tool's top-level `properties` map (which clients render as the form).
fn permissive_property_map(properties: &[&str]) -> serde_json::Value {
    use serde_json::{Map, Value};
    let mut map = Map::new();
    for name in GLOBAL_PROPERTIES.iter().chain(properties.iter()) {
        map.insert((*name).to_owned(), Value::Object(Map::new()));
    }
    Value::Object(map)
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
    fn vocab_plan_session_are_refined_per_action() {
        // `vocab list` takes a kind filter but never a term list or a path.
        let list = allowed_properties("vocab", Some("list"));
        assert!(list.contains(&"vocab_kind") && list.contains(&"action"));
        assert!(!list.contains(&"terms") && !list.contains(&"path") && !list.contains(&"source"));

        // `vocab add` takes kind + terms + provenance; `export` only a path.
        let add = allowed_properties("vocab", Some("add"));
        assert!(add.contains(&"terms") && add.contains(&"source") && add.contains(&"oneway"));
        assert!(!add.contains(&"path"));
        let export = allowed_properties("vocab", Some("export"));
        assert_eq!(
            export,
            vec!["action", "path"],
            "vocab export takes action + path"
        );

        // `plan rebind` accepts dep/to/reason; `plan check` does not.
        let rebind = allowed_properties("plan", Some("rebind"));
        assert!(rebind.contains(&"dep") && rebind.contains(&"to"));
        let check = allowed_properties("plan", Some("check"));
        assert!(check.contains(&"scenario") && !check.contains(&"dep"));

        // `session end` needs a session id; `session begin` takes domain + task.
        let end = allowed_properties("session", Some("end"));
        assert!(end.contains(&"session") && !end.contains(&"task"));
        let begin = allowed_properties("session", Some("begin"));
        assert!(begin.contains(&"task") && !begin.contains(&"session"));
    }

    #[test]
    fn sub_action_tables_cover_every_declared_op_property() {
        // Every property that an op-level table allows must be reachable
        // through at least one of its actions, or the op table is lying.
        for (op, op_properties) in OP_PROPERTIES {
            let Some(table) = SUB_ACTION_PROPERTIES
                .iter()
                .find(|(name, _)| name == op)
                .map(|(_, table)| *table)
            else {
                continue;
            };
            for property in *op_properties {
                // `action` is the sub-command selector itself, not a payload
                // property of any single action.
                if *property == "action" {
                    continue;
                }
                assert!(
                    table.iter().any(|(_, props)| props.contains(property)),
                    "{op} op property `{property}` is not accepted by any action"
                );
            }
        }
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
    fn init_op_accepts_only_a_domain() {
        let allowed = allowed_properties("init", None);
        assert_eq!(allowed, vec!["domain"]);
        let provided = vec!["op".to_owned(), "domain".to_owned(), "kind".to_owned()];
        assert_eq!(
            unexpected_properties("init", None, &provided),
            vec!["kind".to_owned()]
        );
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
    fn schema_branches_mirror_the_contract_tables() {
        let branches = write_schema_branches();
        // One branch per op + one per sub-action (batch/vocab/plan/session) +
        // one per action-as-op alias.
        let sub_action_count: usize = BATCH_ACTION_PROPERTIES.len()
            + SUB_ACTION_PROPERTIES
                .iter()
                .map(|(_, table)| table.len())
                .sum::<usize>();
        assert_eq!(
            branches.len(),
            OP_PROPERTIES.len() + sub_action_count + OP_PROPERTIES.len()
        );
        // `vocab export` branch names only action + path (plus globals).
        let export = branches
            .iter()
            .find(|branch| {
                branch["if"]["properties"]["op"]["const"] == "vocab"
                    && branch["if"]["properties"]["action"]["const"] == "export"
            })
            .expect("vocab export branch");
        let props = export["then"]["properties"].as_object().unwrap();
        assert!(props.contains_key("path") && !props.contains_key("terms"));
        // The `update` branch names exactly the runtime-accepted set.
        let update = branches
            .iter()
            .find(|branch| branch["if"]["properties"]["op"]["const"] == "update")
            .expect("update branch");
        let props = update["then"]["properties"].as_object().unwrap();
        for name in allowed_properties("update", None) {
            assert!(props.contains_key(name), "missing {name}");
        }
        // `batch append` accepts `request_id` and rejects the add-only `title`.
        let append = branches
            .iter()
            .find(|branch| {
                branch["if"]["properties"]["op"]["const"] == "batch"
                    && branch["if"]["properties"]["action"]["const"] == "append"
            })
            .expect("batch append branch");
        let props = append["then"]["properties"].as_object().unwrap();
        assert!(props.contains_key("request_id") && props.contains_key("note"));
        assert!(!props.contains_key("title"));
        // Global properties appear in every branch.
        assert!(props.contains_key("no_index"));
    }

    #[test]
    fn write_tool_schema_carries_the_per_op_branches() {
        let tools = crate::commands::mcp::test_tool_definitions();
        let write = tools
            .iter()
            .find(|tool| tool["name"] == "write")
            .expect("write tool");
        let branches = write["inputSchema"]["allOf"].as_array().unwrap();
        assert!(branches.len() >= OP_PROPERTIES.len());
        assert!(branches.iter().any(|branch| {
            branch["if"]["properties"]["op"]["const"] == "batch"
                && branch["if"]["properties"]["action"]["const"] == "finish"
        }));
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
