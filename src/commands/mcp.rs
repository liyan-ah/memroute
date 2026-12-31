//! `mcp`: stdio MCP (Model Context Protocol) server.
//!
//! The agent framework spawns this command once and keeps it alive as a child
//! process, speaking newline-delimited JSON-RPC 2.0 over stdin/stdout. Each
//! `tools/call` maps to a `memroute --json <subcommand>` subprocess so the MCP
//! surface stays a thin adapter over the CLI; the core logic and governance
//! rules are shared with the CLI.

use std::{
    io::{BufRead, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};

use crate::cli::McpArgs;
use crate::commands::mcp_write_contract;
use crate::util::VERSION;

#[derive(Debug)]
struct RpcRequest {
    id: Option<Value>,
    method: String,
    params: Option<Value>,
}

#[derive(Debug)]
struct RpcError {
    code: i64,
    message: String,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

pub(crate) fn mcp_command(_args: McpArgs, root: Option<&PathBuf>) -> Result<()> {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("memroute"));
    // Resolve the workspace root once so tool responses can echo the event log
    // location. Without an explicit `--root`, the CLI discovers it from the
    // server process's working directory, which the caller cannot inspect.
    // When neither yields a workspace, initialize the per-user default at
    // `$HOME/.mem` so the tool surface works right after installation;
    // `MEMROUTE_NO_DEFAULT_WORKSPACE` restores the fail-fast behavior.
    let mut workspace_notice: Option<String> = None;
    let resolved_root = match root {
        Some(root) => Some(root.clone()),
        None => match std::env::current_dir()
            .ok()
            .and_then(|dir| crate::config::discover_root(&dir))
        {
            Some(root) => Some(root),
            None if crate::commands::workspace::default_workspace_disabled() => None,
            None => match crate::commands::workspace::default_workspace_root() {
                Some(default) => {
                    let outcome = crate::commands::workspace::ensure_workspace(
                        &default,
                        crate::commands::workspace::DEFAULT_DOMAIN,
                    )
                    .context("initialize default workspace")?;
                    let notice = format!(
                        "no workspace found; using the default workspace at {} (domain \"{}\"). \
                         To choose another directory, stop the server and run \
                         `memroute init --root <dir>` (or restart with `--root <dir>`).",
                        outcome.root.display(),
                        outcome.domain
                    );
                    eprintln!("memroute: {notice}");
                    workspace_notice = Some(notice);
                    Some(outcome.root)
                }
                None => None,
            },
        },
    };
    let workspace_info = workspace_notice
        .as_ref()
        .map(|notice| json!({ "default_fallback": true, "notice": notice.clone() }));
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    let mut pending_notice = workspace_notice;
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = request.get("id").cloned();
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let params = request.get("params").cloned();
        let rpc_request = RpcRequest { id, method, params };
        let Some(response) = handle_request(
            &rpc_request,
            &exe,
            resolved_root.as_ref(),
            workspace_info.as_ref(),
            &mut pending_notice,
        ) else {
            continue;
        };
        let rendered = serde_json::to_string(&response)?;
        writeln!(stdout, "{rendered}")?;
        stdout.flush()?;
    }
    Ok(())
}

fn handle_request(
    request: &RpcRequest,
    exe: &Path,
    root: Option<&PathBuf>,
    workspace_info: Option<&Value>,
    pending_notice: &mut Option<String>,
) -> Option<Value> {
    // Notifications (no id) never receive a response.
    let id = request.id.clone()?;
    let outcome = match request.method.as_str() {
        "initialize" => {
            let mut result = json!({
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "memroute", "version": VERSION }
            });
            if let Some(info) = workspace_info {
                result["workspace"] = info.clone();
            }
            Ok(result)
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "resources/list" => Ok(json!({ "resources": [] })),
        "prompts/list" => Ok(json!({ "prompts": [] })),
        "tools/call" => handle_tool_call(request.params.as_ref(), exe, root, pending_notice),
        other => Err(RpcError::new(-32601, format!("method not found: {other}"))),
    };
    Some(match outcome {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(error) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": error.code, "message": error.message }
        }),
    })
}

/// Surface the one-shot workspace notice in the first tool response, so the
/// agent can relay it to the user even when the client hides server stderr.
fn inject_workspace_notice(structured: &mut Value, notice: &mut Option<String>) {
    let Some(text) = notice.take() else {
        return;
    };
    let Some(object) = structured.as_object_mut() else {
        return;
    };
    object
        .entry("notes".to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Some(Value::Array(notes)) = object.get_mut("notes") {
        notes.push(Value::String(text));
    }
}

fn handle_tool_call(
    params: Option<&Value>,
    exe: &Path,
    root: Option<&PathBuf>,
    pending_notice: &mut Option<String>,
) -> Result<Value, RpcError> {
    let params = params.ok_or_else(|| RpcError::new(-32602, "missing params"))?;
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::new(-32602, "missing tool name"))?;
    let empty = json!({});
    let arguments = params.get("arguments").unwrap_or(&empty);
    let (subcommand, stdin_body) = build_args(name, arguments)?;
    let output = run_command(exe, root, &subcommand, stdin_body.as_deref())?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        // clap usage errors (for example an unknown flag) only reach stderr,
        // while command failures report structured JSON on stdout; surface
        // whichever stream carries the diagnostic so the caller can act on it.
        let text = if stdout.trim().is_empty() {
            stderr.trim()
        } else {
            stdout.trim()
        };
        return Ok(json!({
            "content": [{ "type": "text", "text": text.to_owned() }],
            "isError": true
        }));
    }
    let mut structured: Value =
        serde_json::from_str(stdout.trim()).unwrap_or_else(|_| json!({ "output": stdout.trim() }));
    // Echo where the invocation's events are recorded: without this the caller
    // cannot locate the event log that `feedback` reads back from.
    if let Some(event_log) = event_log_label(root, arguments)
        && let Some(object) = structured.as_object_mut()
    {
        object.insert("event_log".to_owned(), Value::String(event_log.clone()));
        if let Some(Value::Array(notes)) = object.get_mut("notes") {
            notes.push(Value::String(format!("event log: {event_log}")));
        }
    }
    inject_workspace_notice(&mut structured, pending_notice);
    Ok(json!({
        "content": [{
            "type": "text",
            "text": content_text(name, &structured, content_mode())
        }],
        "structuredContent": structured
    }))
}

/// How much of the payload is mirrored into the human-readable `content`
/// text. `Full` (the default) renders the payload so agents whose client only
/// surfaces `content` can still read results; `Summary` keeps the historical
/// one-line form for token-sensitive callers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContentMode {
    Full,
    Summary,
}

fn content_mode() -> ContentMode {
    match std::env::var("MEMROUTE_MCP_CONTENT").as_deref() {
        Ok("summary") => ContentMode::Summary,
        _ => ContentMode::Full,
    }
}

fn content_text(name: &str, structured: &Value, mode: ContentMode) -> String {
    let summary = content_summary(name, structured);
    if mode == ContentMode::Summary {
        return summary;
    }
    let body = truncate_chars(&render_readable(structured), MAX_CONTENT_CHARS);
    if body.trim().is_empty() {
        summary
    } else {
        format!("{summary}\n\n{body}")
    }
}

/// Compact one-line summary for the tool `content` text; in `Full` mode the
/// readable payload is appended below it, while programmatic callers keep the
/// complete structure in `structuredContent`.
fn content_summary(name: &str, structured: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(request_id) = structured.get("request_id").and_then(Value::as_str) {
        parts.push(format!("request_id={request_id}"));
    }
    for key in [
        "l1_context",
        "l2_context",
        "refs",
        "results",
        "batches",
        "candidates",
        "promotion_candidates",
        "gaps",
        "dependencies",
        "tools",
    ] {
        if let Some(Value::Array(items)) = structured.get(key) {
            parts.push(format!("{key}={}", items.len()));
        }
    }
    if let Some(output) = structured.get("output").and_then(Value::as_str) {
        let trimmed = output.trim();
        if !trimmed.is_empty() {
            let brief: String = trimmed.chars().take(200).collect();
            parts.push(format!("output={brief}"));
        }
    }
    if let Some(prompt) = structured.get("prompt").and_then(Value::as_str) {
        parts.push(format!("prompt_chars={}", prompt.chars().count()));
    }
    if parts.is_empty() {
        return format!("memroute {name} completed; full payload in structuredContent");
    }
    format!("memroute {name}: {}", parts.join(", "))
}

const MAX_CONTENT_CHARS: usize = 60_000;

fn truncate_chars(text: &str, max: usize) -> String {
    let total = text.chars().count();
    if total <= max {
        return text.to_owned();
    }
    let head: String = text.chars().take(max).collect();
    format!(
        "{head}\n[content truncated: {total} chars total, {} omitted]",
        total - max
    )
}

/// Render a payload as readable plain text. Commands that already produce a
/// text blob (`output`, `prompt`) are passed through verbatim; everything else
/// becomes an indented key/value outline.
fn render_readable(value: &Value) -> String {
    for key in ["output", "prompt"] {
        if let Some(text) = value.get(key).and_then(Value::as_str) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    let mut out = String::new();
    render_value(value, 0, &mut out);
    out
}

fn render_value(value: &Value, depth: usize, out: &mut String) {
    match value {
        Value::Object(map) => render_object(map, depth, out),
        Value::Array(items) => render_array(items, depth, out),
        scalar => {
            let text = scalar_text(scalar).unwrap_or_default();
            push_line(out, depth, &text);
        }
    }
}

fn render_object(map: &Map<String, Value>, depth: usize, out: &mut String) {
    for (key, value) in map {
        if let Some(text) = scalar_text(value) {
            if text.contains('\n') {
                push_line(out, depth, &format!("{key}:"));
                for line in text.lines() {
                    push_line(out, depth + 1, line);
                }
            } else {
                push_line(out, depth, &format!("{key}: {text}"));
            }
            continue;
        }
        match value {
            Value::Array(items) if !items.is_empty() => {
                push_line(out, depth, &format!("{key}:"));
                render_array(items, depth + 1, out);
            }
            Value::Object(inner) if !inner.is_empty() => {
                push_line(out, depth, &format!("{key}:"));
                render_object(inner, depth + 1, out);
            }
            other => push_line(out, depth, &format!("{key}: {}", empty_marker(other))),
        }
    }
}

fn render_array(items: &[Value], depth: usize, out: &mut String) {
    for item in items {
        if let Some(text) = scalar_text(item) {
            push_line(out, depth, &format!("- {text}"));
            continue;
        }
        let mut block = String::new();
        render_value(item, 0, &mut block);
        for (index, line) in block.lines().enumerate() {
            let bullet = if index == 0 { "- " } else { "  " };
            push_line(out, depth, &format!("{bullet}{line}"));
        }
    }
}

fn push_line(out: &mut String, depth: usize, text: &str) {
    out.push_str(&"  ".repeat(depth));
    out.push_str(text);
    out.push('\n');
}

fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => Some("null".to_owned()),
        Value::Bool(value) => Some(value.to_string()),
        Value::Number(value) => Some(value.to_string()),
        Value::String(value) => Some(value.clone()),
        Value::Array(_) | Value::Object(_) => None,
    }
}

const fn empty_marker(value: &Value) -> &'static str {
    match value {
        Value::Array(_) => "[]",
        Value::Object(_) => "{}",
        _ => "",
    }
}

/// Run one CLI invocation. When `stdin_body` is present it is fed to the
/// child on stdin (the `update --stdin` path); otherwise stdin is nulled so
/// a subprocess can never consume the server's own JSON-RPC stream.
fn run_command(
    exe: &Path,
    root: Option<&PathBuf>,
    args: &[String],
    stdin_body: Option<&str>,
) -> Result<std::process::Output, RpcError> {
    let mut command = std::process::Command::new(exe);
    command.arg("--json");
    if let Some(root) = root {
        command.arg("--root").arg(root);
    }
    command.args(args);
    let run_error =
        |error: std::io::Error| RpcError::new(-32000, format!("failed to run memroute: {error}"));
    if let Some(body) = stdin_body {
        command.stdin(std::process::Stdio::piped());
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::piped());
        let mut child = command.spawn().map_err(run_error)?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(body.as_bytes());
        }
        child.wait_with_output().map_err(run_error)
    } else {
        command.stdin(std::process::Stdio::null());
        command.output().map_err(run_error)
    }
}

fn push_optional(args: &mut Vec<String>, flag: &str, value: Option<&Value>) {
    let Some(value) = value else { return };
    if let Some(text) = value.as_str() {
        args.push(flag.to_owned());
        args.push(text.to_owned());
    } else if let Some(number) = value.as_i64() {
        args.push(flag.to_owned());
        args.push(number.to_string());
    }
}

fn push_repeated(args: &mut Vec<String>, flag: &str, value: Option<&Value>) {
    let Some(values) = value.and_then(Value::as_array) else {
        return;
    };
    for value in values {
        if let Some(text) = value.as_str() {
            args.push(flag.to_owned());
            args.push(text.to_owned());
        }
    }
}

fn push_flag(args: &mut Vec<String>, flag: &str, value: Option<&Value>) {
    if value.and_then(Value::as_bool).unwrap_or(false) {
        args.push(flag.to_owned());
    }
}

fn push_positional(args: &mut Vec<String>, value: Option<&Value>) {
    if let Some(text) = value.and_then(Value::as_str) {
        args.push(text.to_owned());
    }
}

fn push_positional_list(args: &mut Vec<String>, value: Option<&Value>) {
    let Some(values) = value.and_then(Value::as_array) else {
        return;
    };
    for value in values {
        if let Some(text) = value.as_str() {
            args.push(text.to_owned());
        }
    }
}

/// Sorted property keys visible to this tool call. Error messages echo the
/// keys (never the values — `body`/`review_source` may carry sensitive text)
/// so a "requires X" failure immediately shows whether X was received at all
/// (client-side serialization can silently drop a property).
fn received_property_keys(arguments: &Value) -> String {
    let mut keys: Vec<&str> = Vec::new();
    if let Some(object) = arguments.as_object() {
        keys.extend(object.keys().map(String::as_str));
    }
    keys.sort_unstable();
    keys.join(", ")
}

/// Message for a `write` call that supplies neither `op` nor a usable
/// `action` alias. When `action` is a batch sub-command name the caller almost
/// certainly meant `op: "batch"`, so say so instead of repeating the op list.
fn write_missing_op_message(arguments: &Value) -> String {
    let received = received_property_keys(arguments);
    if let Some(action) = arguments.get("action").and_then(Value::as_str)
        && mcp_write_contract::is_batch_action(action)
    {
        return format!(
            "write requires `op`: `action: \"{action}\"` is a batch sub-command, not an op. Pass \
             op: \"batch\" with action: \"{action}\"; received properties: {received}"
        );
    }
    format!(
        "write requires `op` (create|update|delete|batch|index|init|vocab|plan|session); received properties: {received}"
    )
}

fn require_action(arguments: &Value, tool: &str, allowed: &str) -> Result<String, RpcError> {
    arguments
        .get("action")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| {
            RpcError::new(
                -32602,
                format!(
                    "{tool} requires `action` ({allowed}); received properties: {}",
                    received_property_keys(arguments)
                ),
            )
        })
}

/// Event log location to echo in tool responses: an explicit `--event-log`
/// (including `off`) wins; otherwise the workspace default under the resolved
/// root.
fn event_log_label(root: Option<&PathBuf>, arguments: &Value) -> Option<String> {
    if let Some(value) = arguments.get("event_log").and_then(Value::as_str) {
        return Some(value.to_owned());
    }
    root.map(|root| {
        root.join(crate::config::EVENT_LOG_PATH)
            .display()
            .to_string()
    })
}

/// Push the CLI locator flag for create/update/delete. The explicit
/// `topic`/`task`/`scenario`/`name` argument wins; otherwise derive it from the
/// generic `path` argument so both entry points work.
fn push_locator(args: &mut Vec<String>, kind: &str, arguments: &Value) {
    let (flag, key) = match kind {
        "memory" => ("--topic", "topic"),
        "task" => ("--task", "task"),
        "plan" => ("--scenario", "scenario"),
        "ref" => ("--ref", "name"),
        _ => return,
    };
    if arguments.get(key).is_some() {
        push_optional(args, flag, arguments.get(key));
    } else if let Some((flag, value)) = arguments
        .get("path")
        .and_then(Value::as_str)
        .and_then(|path| derive_locator(kind, path))
    {
        args.push(flag.to_owned());
        args.push(value);
    }
}

/// Derive the locator (topic/task/scenario/ref name) from a knowledge file
/// path such as `memory/<topic>.md` or `tasks/<task>/task.md`. Tolerates an
/// optional `<domain>/` prefix and a `#section` suffix.
fn derive_locator(kind: &str, path: &str) -> Option<(&'static str, String)> {
    let path = path.split('#').next().unwrap_or(path).trim();
    let path = path.strip_suffix(".md").unwrap_or(path);
    let (folder, flag) = match kind {
        "memory" => ("memory/", "--topic"),
        "task" => ("tasks/", "--task"),
        "plan" => ("plans/", "--scenario"),
        "ref" => ("reference/", "--ref"),
        _ => return None,
    };
    let rest = path
        .find(folder)
        .map(|index| &path[index + folder.len()..])?;
    let locator = rest.split('/').next().filter(|value| !value.is_empty())?;
    Some((flag, locator.to_owned()))
}

// `write` maps one op enum onto the CLI's many write subcommands; one readable
// match beats fragmenting the dispatch across helpers.
#[allow(clippy::too_many_lines)]
fn build_args(name: &str, arguments: &Value) -> Result<(Vec<String>, Option<String>), RpcError> {
    let mut args = Vec::new();
    let mut stdin_body: Option<String> = None;
    // Global options come before the subcommand; they apply to every tool.
    push_optional(&mut args, "--event-log", arguments.get("event_log"));
    push_flag(&mut args, "--no-index", arguments.get("no_index"));
    match name {
        "route" => {
            let query = arguments
                .get("query")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::new(-32602, "route requires a string `query`"))?;
            args.push("route".to_owned());
            args.push(query.to_owned());
            push_repeated(&mut args, "--domain", arguments.get("domain"));
            push_optional(&mut args, "--intent", arguments.get("intent"));
            push_repeated(&mut args, "--entity", arguments.get("entities"));
            push_optional(&mut args, "--environment", arguments.get("environment"));
            push_optional(&mut args, "--limit", arguments.get("limit"));
            push_optional(&mut args, "--risk", arguments.get("risk"));
            push_optional(&mut args, "--excerpt", arguments.get("excerpt"));
            push_flag(&mut args, "--lookup", arguments.get("lookup"));
            push_optional(&mut args, "--session", arguments.get("session"));
            push_optional(&mut args, "--task-id", arguments.get("task_id"));
        }
        "list" => {
            args.push("list".to_owned());
            push_optional(&mut args, "--domain", arguments.get("domain"));
            push_optional(&mut args, "--kind", arguments.get("kind"));
            push_repeated(&mut args, "--kind", arguments.get("kinds"));
            push_optional(&mut args, "--keyword", arguments.get("keyword"));
            push_optional(&mut args, "--limit", arguments.get("limit"));
            push_flag(&mut args, "--detail", arguments.get("detail"));
            push_flag(&mut args, "--paths-only", arguments.get("paths_only"));
            if let Some(target) = arguments.get("target").and_then(Value::as_str) {
                args.push(target.to_owned());
            }
        }
        "status" => args.push("status".to_owned()),
        "task-context" => {
            args.push("task-context".to_owned());
            push_optional(&mut args, "--domain", arguments.get("domain"));
            push_optional(&mut args, "--task", arguments.get("task"));
        }
        "finish-task" => {
            args.push("finish-task".to_owned());
            push_optional(&mut args, "--domain", arguments.get("domain"));
            push_optional(&mut args, "--task", arguments.get("task"));
        }
        "prompt" => {
            args.push("prompt".to_owned());
            push_optional(&mut args, "--domain", arguments.get("domain"));
            push_optional(&mut args, "--task", arguments.get("task"));
        }
        "feedback" => {
            args.push("feedback".to_owned());
            push_optional(&mut args, "--request-id", arguments.get("request_id"));
            push_optional(&mut args, "--outcome", arguments.get("outcome"));
            push_optional(
                &mut args,
                "--chunk-ids-file",
                arguments.get("chunk_ids_file"),
            );
            push_repeated(&mut args, "--chunk", arguments.get("chunk"));
            push_optional(&mut args, "--session", arguments.get("session"));
        }
        "eval" => {
            args.push("eval".to_owned());
            push_optional(&mut args, "--cases", arguments.get("cases"));
        }
        "audit" => {
            args.push("audit".to_owned());
            push_flag(&mut args, "--refs", arguments.get("refs"));
            push_flag(&mut args, "--fingerprints", arguments.get("fingerprints"));
            push_flag(&mut args, "--deep", arguments.get("deep"));
            push_flag(&mut args, "--feedback", arguments.get("feedback"));
            push_flag(&mut args, "--secrets", arguments.get("secrets"));
            push_flag(&mut args, "--duplicates", arguments.get("duplicates"));
        }
        "analyze" => {
            args.push("analyze".to_owned());
            push_optional(&mut args, "--domain", arguments.get("domain"));
            push_flag(
                &mut args,
                "--repair-event-log",
                arguments.get("repair_event_log"),
            );
        }
        "write" => {
            // `action` aliases `op` for the non-batch ops, and for `batch`
            // only when its value is the literal `batch` (the batch
            // sub-command names `update` / `remove` collide with op names, so
            // a bare `action: "update"` stays `op: "update"` and the
            // sub-command must be supplied separately). Clients conflate the
            // two names, and rejecting `action: "create"` as missing `op`
            // costs a full retry round.
            let mut action_alias_used = false;
            let op = arguments
                .get("op")
                .and_then(Value::as_str)
                .or_else(|| {
                    arguments
                        .get("action")
                        .and_then(Value::as_str)
                        .filter(|candidate| {
                            matches!(
                                *candidate,
                                "create"
                                    | "update"
                                    | "delete"
                                    | "batch"
                                    | "index"
                                    | "init"
                                    | "vocab"
                                    | "plan"
                                    | "session"
                            )
                        })
                })
                .map(|op| {
                    action_alias_used = arguments.get("op").is_none();
                    op.to_owned()
                })
                .ok_or_else(|| RpcError::new(-32602, write_missing_op_message(arguments)))?;
            match op.as_str() {
                "create" | "update" | "delete" | "batch" | "index" | "init" | "vocab" | "plan"
                | "session" => {}
                other => {
                    return Err(RpcError::new(
                        -32602,
                        format!(
                            "write: unknown op `{other}` (expected create|update|delete|batch|index|init|vocab|plan|session)"
                        ),
                    ));
                }
            }
            args.push(op.clone());
            // Per-op property contract: a property that the selected op (or, for
            // `batch`, the selected action) does not consume is either silently
            // dropped today or forwarded blindly and rejected by clap with
            // "unexpected argument". Reject it here, once, naming what is
            // accepted, so the caller can fix the call in a single step.
            // An `action` consumed as the op alias (e.g. `action: "create"` with
            // no `op`) is already spent: it must not be reported as unexpected,
            // and it must not be mistaken for a batch sub-command either
            // (`{action: "batch"}` would otherwise look up the `batch` contract
            // with action="batch" and reject every other property).
            let action_hint = if action_alias_used {
                None
            } else {
                arguments.get("action").and_then(Value::as_str)
            };
            let provided: Vec<String> = arguments.as_object().map_or_else(Vec::new, |object| {
                object
                    .keys()
                    .filter(|key| !(action_alias_used && key.as_str() == "action"))
                    .cloned()
                    .collect()
            });
            let unexpected = mcp_write_contract::unexpected_properties(&op, action_hint, &provided);
            if !unexpected.is_empty() {
                let allowed = mcp_write_contract::allowed_properties(&op, action_hint);
                return Err(RpcError::new(
                    -32602,
                    format!(
                        "write {op} does not accept {unexpected:?}; accepted properties: {allowed:?} (global: event_log, no_index)"
                    ),
                ));
            }
            match op.as_str() {
                "index" => push_flag(&mut args, "--force", arguments.get("force")),
                // `init` scaffolds the server's workspace on first use and adds
                // a domain to it on later calls; `domain` is the only accepted
                // payload property.
                "init" => push_optional(&mut args, "--domain", arguments.get("domain")),
                "session" => {
                    let action = require_action(arguments, "write session", "begin|end|list")?;
                    args.push(action);
                    push_optional(&mut args, "--domain", arguments.get("domain"));
                    push_optional(&mut args, "--task", arguments.get("task"));
                    push_optional(&mut args, "--session", arguments.get("session"));
                }
                "vocab" => {
                    let action = require_action(
                        arguments,
                        "write vocab",
                        "list|add|remove|stats|export|import",
                    )?;
                    args.push(action.clone());
                    push_optional(&mut args, "--kind", arguments.get("vocab_kind"));
                    push_optional(&mut args, "--source", arguments.get("source"));
                    // `--domain` is only accepted by `vocab stats`; the other
                    // subcommands reject it, so injecting it unconditionally
                    // turns a valid call into a clap usage error.
                    if action == "stats" {
                        push_optional(&mut args, "--domain", arguments.get("domain"));
                    }
                    push_flag(&mut args, "--oneway", arguments.get("oneway"));
                    push_positional_list(&mut args, arguments.get("terms"));
                    push_positional(&mut args, arguments.get("path"));
                }
                "plan" => {
                    let action = require_action(arguments, "write plan", "check|rebind")?;
                    args.push(action);
                    push_positional(&mut args, arguments.get("scenario"));
                    push_optional(&mut args, "--domain", arguments.get("domain"));
                    push_optional(&mut args, "--dep", arguments.get("dep"));
                    push_optional(&mut args, "--to", arguments.get("to"));
                    push_optional(&mut args, "--reason", arguments.get("reason"));
                }
                "create" | "update" | "delete" => {
                    let kind = arguments
                        .get("kind")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            RpcError::new(
                                -32602,
                                format!(
                                    "write {op} requires `kind` (memory|task|plan|ref); received properties: {}",
                                    received_property_keys(arguments)
                                ),
                            )
                        })?;
                    args.push(kind.to_owned());
                    push_optional(&mut args, "--domain", arguments.get("domain"));
                    // The generic `path` argument is a second entry point:
                    // when the kind's locator argument is absent, derive it
                    // from the file path (memory/<topic>.md,
                    // tasks/<task>/task.md, plans/<scenario>/plan.md,
                    // reference/<name>.md).
                    push_locator(&mut args, kind, arguments);
                    // Header properties exist for create/update only; the delete
                    // kinds do not accept them, so forwarding them turned a
                    // valid delete into a clap usage error.
                    if op != "delete" {
                        push_optional(&mut args, "--title", arguments.get("title"));
                        push_optional(&mut args, "--scope", arguments.get("scope"));
                        push_optional(&mut args, "--verified-at", arguments.get("verified_at"));
                        push_repeated(&mut args, "--source", arguments.get("sources"));
                        push_optional(&mut args, "--canonical", arguments.get("canonical"));
                    }
                    if op == "update" {
                        push_optional(&mut args, "--section", arguments.get("section"));
                        push_flag(&mut args, "--replace", arguments.get("replace"));
                        push_flag(&mut args, "--append", arguments.get("append"));
                        push_flag(
                            &mut args,
                            "--create-section",
                            arguments.get("create_section"),
                        );
                        push_optional(&mut args, "--expected-hash", arguments.get("expected_hash"));
                        push_optional(&mut args, "--from-file", arguments.get("from_file"));
                        stdin_body = arguments
                            .get("body")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        if stdin_body.is_some() {
                            args.push("--stdin".to_owned());
                        }
                        push_repeated(&mut args, "--add-dep", arguments.get("add_dep"));
                        push_repeated(&mut args, "--remove-dep", arguments.get("remove_dep"));
                        push_repeated(&mut args, "--purpose", arguments.get("purpose"));
                        push_flag(&mut args, "--pin", arguments.get("pin"));
                        push_repeated(
                            &mut args,
                            "--append-knowledge",
                            arguments.get("append_knowledge"),
                        );
                        push_optional(&mut args, "--location", arguments.get("location"));
                        push_repeated(&mut args, "--check-item", arguments.get("check_items"));
                    }
                    if op == "create" {
                        push_optional(&mut args, "--kind", arguments.get("memory_kind"));
                        push_optional(&mut args, "--review-source", arguments.get("review_source"));
                        push_optional(&mut args, "--goal", arguments.get("goal"));
                        push_optional(&mut args, "--risk", arguments.get("risk"));
                        push_optional(&mut args, "--location", arguments.get("location"));
                        push_optional(&mut args, "--owner", arguments.get("owner"));
                        push_repeated(&mut args, "--check-item", arguments.get("check_items"));
                        push_flag(&mut args, "--with-batch", arguments.get("with_batch"));
                    }
                    if op == "delete" {
                        push_optional(&mut args, "--section", arguments.get("section"));
                        push_flag(&mut args, "--dry-run", arguments.get("dry_run"));
                        push_flag(&mut args, "--yes", arguments.get("yes"));
                        push_flag(&mut args, "--force", arguments.get("force"));
                        push_flag(&mut args, "--with-batch", arguments.get("with_batch"));
                        push_flag(&mut args, "--with-scripts", arguments.get("with_scripts"));
                    }
                }
                "batch" => {
                    let action = require_action(
                        arguments,
                        "write batch",
                        "add|finish|update|append|list|remove",
                    )?;
                    // Forward only the properties this action consumes: the batch
                    // arg structs differ per action, so forwarding everything
                    // made the CLI answer "unexpected argument" for harmless
                    // cross-action properties.
                    let allow = mcp_write_contract::allowed_properties("batch", Some(&action));
                    args.push(action);
                    push_optional(&mut args, "--domain", arguments.get("domain"));
                    push_optional(&mut args, "--task", arguments.get("task"));
                    if allow.contains(&"batch") {
                        push_optional(&mut args, "--batch", arguments.get("batch"));
                    }
                    if allow.contains(&"title") {
                        push_optional(&mut args, "--title", arguments.get("title"));
                    }
                    if allow.contains(&"step") {
                        push_optional(&mut args, "--step", arguments.get("step"));
                    }
                    if allow.contains(&"started") {
                        push_optional(&mut args, "--started", arguments.get("started"));
                    }
                    if allow.contains(&"ended") {
                        push_optional(&mut args, "--ended", arguments.get("ended"));
                    }
                    if allow.contains(&"result") {
                        push_optional(&mut args, "--result", arguments.get("result"));
                    }
                    if allow.contains(&"note") {
                        push_optional(&mut args, "--note", arguments.get("note"));
                    }
                    if allow.contains(&"request_id") {
                        push_optional(&mut args, "--request-id", arguments.get("request_id"));
                    }
                    if allow.contains(&"outcome") {
                        push_optional(&mut args, "--outcome", arguments.get("outcome"));
                    }
                    if allow.contains(&"yes") {
                        push_flag(&mut args, "--yes", arguments.get("yes"));
                    }
                }
                _ => {}
            }
        }
        "review" => {
            args.push("review".to_owned());
            push_optional(&mut args, "--domain", arguments.get("domain"));
            push_optional(&mut args, "--task", arguments.get("task"));
        }
        "impact" => {
            args.push("impact".to_owned());
            push_positional(&mut args, arguments.get("path"));
        }
        "gaps" => {
            args.push("gaps".to_owned());
            push_optional(&mut args, "--domain", arguments.get("domain"));
        }
        other => {
            return Err(RpcError::new(
                -32602,
                format!("unknown tool `{other}`; call tools/list for the available set"),
            ));
        }
    }
    Ok((args, stdin_body))
}

fn tool(name: &str, description: &str, input_schema: &Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema
    })
}

fn string_property(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn string_array_property(description: &str) -> Value {
    json!({
        "type": "array",
        "items": { "type": "string" },
        "description": description
    })
}

#[cfg(test)]
pub(crate) fn test_tool_definitions() -> Vec<Value> {
    tool_definitions()
}

/// The `write` tool: one flat property bag whose per-op contract is expressed
/// as JSON-Schema `if`/`then` branches (see `write_schema_branches`), so a
/// caller can read from `tools/list` which properties each op accepts.
#[allow(clippy::too_many_lines)]
fn write_tool_definition() -> Value {
    tool(
        "write",
        "Write operations behind one entry point. `op` selects create|update|delete|batch|index|init|vocab|plan|session; `action` aliases `op` (`action: \"batch\"` works too, but then the batch sub-command still needs a separate field: batch uses `action` for its subcommand, and the sub-command names `update`/`remove` collide with op names, so `{action: \"update\"}` means op=update). Per-op required properties: create/update/delete need `kind` plus the kind's locator (`topic`/`task`/`scenario`/`name`, or `path`); batch add/finish/update need `task`; index needs nothing; init takes only `domain` (scaffolds the server workspace on first use, otherwise registers one more domain); vocab/plan/session need `action`. Pass an explicit `domain` for create/update/delete/index/vocab/plan/session when the server cwd is not inside an enabled domain, otherwise the call fails with a missing_domain error. Each op (and, for `batch`, each action) accepts only its own properties: a property outside that set is rejected with the accepted list, so fix the call in one step. Failure messages echo the received property keys (never values) so a dropped parameter is visible immediately. Knowledge writes stay governed: update requires exactly one mode - `append` for append-only sections (已加载知识 / 决策记录 / Ref 复核记录, appended line by line) or `replace` for regular/custom sections together with `expected_hash` (take it from list's `section_hash`, never the whole-file `file_hash`); an append-only section rejects `replace` and a regular section rejects `append`; `create_section` creates a new second-level section and needs no expected_hash; delete requires an explicit `dry_run` (preview dependents) or `yes` (execute).",
        &json!({
            "type": "object",
            "properties": {
                "op": { "type": "string", "enum": ["create", "update", "delete", "batch", "index", "init", "vocab", "plan", "session"] },
                "event_log": string_property("Global: local JSONL event log path, or `off` to disable"),
                "no_index": { "type": "boolean", "description": "Global: skip index rebuild after write commands" },
                "kind": string_property(
                    "create/update/delete only: memory|task|plan|ref; it selects the locator argument (topic for memory, task for task, scenario for plan, name for ref)"
                ),
                "action": string_property("aliases `op` for the non-batch ops (create|update|delete|index|vocab|plan|session); batch: add|finish|update|append|list|remove; vocab: list|add|remove|stats|export|import; plan: check|rebind; session: begin|end|list"),
                "domain": string_property("Target domain; defaults to the domain containing the working directory"),
                "topic": string_property("memory topic"),
                "task": string_property("Task name"),
                "scenario": string_property("Plan scenario"),
                "name": string_property(
                    "Reference name for kind=ref only (passed as --ref; other kinds ignore it and use their own locator argument)"
                ),
                "section": string_property("Section title (update/delete)"),
                "replace": { "type": "boolean", "description": "update: replace the section body (requires expected_hash)" },
                "append": { "type": "boolean", "description": "update: append to an append-only section" },
                "create_section": { "type": "boolean", "description": "update: create the section when absent" },
                "expected_hash": string_property("update: section body hash of the section being replaced (take it from list's `section_hash`; it is NOT the whole-file `file_hash`)"),
                "from_file": string_property("update: read the section body from this path"),
                "body": string_property("update: section body text, sent via stdin (conflicts with from_file)"),
                "add_dep": string_array_property("update: dependency declarations to add"),
                "remove_dep": string_array_property("update: dependency targets to remove"),
                "purpose": string_array_property("update: purpose text paired with add_dep entries"),
                "pin": { "type": "boolean", "description": "update: pin added dependencies with @sha256 fingerprints" },
                "append_knowledge": string_array_property("update task: lines appended to 已加载知识"),
                "location": string_property("create/update ref: external address"),
                "check_items": string_array_property("create/update ref: 核验项 entries"),
                "title": string_property("Document or batch title"),
                "scope": string_property("Header 适用范围"),
                "verified_at": string_property("Header 最近核验时间 (YYYY-MM-DD)"),
                "sources": string_array_property("Header 权威来源 URLs"),
                "canonical": string_property("Header canonical reference"),
                "memory_kind": string_property("create memory only: stable_fact|runbook"),
                "review_source": string_property("create memory only: tasks/<task>/task.md#章节 of the confirmed review candidate; plain text (e.g. session-confirmed code review) is accepted when no task record exists"),
                "goal": string_property("create task/plan: initial 目标 body"),
                "risk": string_property("create task only: low|normal|high"),
                "owner": string_property("create ref only: owner/team"),
                "with_batch": { "type": "boolean", "description": "create task: also create batch.md and start batch 1" },
                "with_scripts": { "type": "boolean", "description": "delete task: also delete scripts/<task>/" },
                "dry_run": { "type": "boolean", "description": "delete: preview dependents (no changes; delete requires this or `yes`)" },
                "yes": { "type": "boolean", "description": "delete/batch remove: execute (delete without dry_run requires this)" },
                "force": { "type": "boolean", "description": "delete: override @sha256 dependents; index: rebuild unconditionally" },
                "vocab_kind": string_property("vocab only: entity|synonym"),
                "source": string_property("vocab add: provenance note"),
                "oneway": { "type": "boolean", "description": "vocab add: only the a -> b synonym direction" },
                "terms": string_array_property("vocab add/remove: one entity term or `a b` for a synonym pair"),
                "path": string_property("create/update/delete: knowledge file path (memory/<topic>.md, tasks/<task>/task.md, plans/<scenario>/plan.md, reference/<name>.md); derives the locator when topic/task/scenario/name is absent. vocab export/import: target file path"),
                "batch": { "type": "integer", "description": "batch: batch number" },
                "step": string_property("batch: step name or number"),
                "started": string_property("batch add: start time (default now)"),
                "ended": string_property("batch finish: end time (default now)"),
                "result": string_property("batch finish/update: 推进结果"),
                "note": string_property("batch append: record line"),
                "request_id": string_property(
                    "batch append: route request id used in the record; a short prefix (at least 4 hex chars, with or without route_) resolves to the full id that gets recorded"
                ),
                "outcome": { "type": "string", "enum": ["used", "background", "rejected", "needs-ref", "blocked"] },
                "dep": string_property("plan rebind: dependency selector (target or 1-based index)"),
                "to": string_property("plan rebind: new dependency target"),
                "reason": string_property("plan rebind: change reason"),
                "session": string_property("session end: session id")
            },
            "required": ["op"],
            "allOf": mcp_write_contract::write_schema_branches()
        }),
    )
}

// Tool definitions are declarative JSON schemas shown verbatim to agents; the
// long `write` schema lives in `write_tool_definition`.
#[allow(clippy::too_many_lines)]
fn tool_definitions() -> Vec<Value> {
    vec![
        tool(
            "route",
            "Route a task query to a bounded evidence plan (L1/L2 candidates plus Ref for high risk).",
            &json!({
                "type": "object",
                "properties": {
                    "query": string_property("Natural-language query terms"),
                    "domain": string_array_property("Domains to search; omit for all"),
                    "intent": string_property("Task action: create, investigate, migrate, validate, retire"),
                    "entities": string_array_property("Protected entity terms to focus the search"),
                    "environment": string_property("Environment value such as production"),
                    "limit": { "type": "integer", "minimum": 3, "maximum": 8 },
                    "risk": { "type": "string", "enum": ["low", "normal", "high"] },
                    "excerpt": { "type": "string", "enum": ["full", "none"] },
                    "lookup": { "type": "boolean" },
                    "session": string_property("Associate this route with an open session"),
                    "task_id": string_property("Opaque, non-sensitive identifier used only to group local route metrics")
                },
                "required": ["query"]
            }),
        ),
        tool(
            "list",
            "List documents, section-level knowledge points, or plain paths.",
            &json!({
                "type": "object",
                "properties": {
                    "domain": string_property("Domain to list (required: the MCP server working directory is not a domain directory)"),
                    "kind": { "type": "string", "enum": ["route", "stable_fact", "runbook", "task_experience", "plan", "external_authority"] },
                    "kinds": string_array_property("Repeatable content-kind filter; may be supplied more than once"),
                    "keyword": string_property("Filter by keyword text (dictionary- and synonym-aware)"),
                    "limit": { "type": "integer", "description": "Maximum documents (or sections with detail) to return" },
                    "target": string_property("Optional path or path#heading target"),
                    "detail": { "type": "boolean" },
                    "paths_only": { "type": "boolean" }
                },
                "required": ["domain"]
            }),
        ),
        tool(
            "status",
            "Show build provenance, workspace layout, and index freshness.",
            &json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "task-context",
            "Assemble one-call context for a task: goal, dependencies, loaded knowledge, batches.",
            &json!({
                "type": "object",
                "properties": {
                    "domain": string_property("Domain name (required: the MCP server working directory is not a domain directory)"),
                    "task": string_property("Task name")
                },
                "required": ["domain", "task"]
            }),
        ),
        tool(
            "finish-task",
            "Report task closeout: batches, promotion candidates, feedback coverage.",
            &json!({
                "type": "object",
                "properties": {
                    "domain": string_property("Domain name (required: the MCP server working directory is not a domain directory)"),
                    "task": string_property("Task name")
                },
                "required": ["domain", "task"]
            }),
        ),
        tool(
            "prompt",
            "Return a prompt fragment for injecting into an agent session.",
            &json!({
                "type": "object",
                "properties": {
                    "domain": string_property("Domain name (required: the MCP server working directory is not a domain directory)"),
                    "task": string_property("Task name")
                },
                "required": ["domain", "task"]
            }),
        ),
        tool(
            "feedback",
            "Record how routed candidates were used; requires the local event log. When the route returned no candidates, record the outcome with no chunk to close the loop.",
            &json!({
                "type": "object",
                "properties": {
                    "request_id": string_property(
                        "request_id printed by the route invocation, e.g. route_261231161012_a1b2c3; any unambiguous prefix of at least 4 chars is accepted, with or without the route_ prefix"
                    ),
                    "outcome": { "type": "string", "enum": ["used", "background", "rejected", "needs-ref", "blocked"] },
                    "chunk": string_array_property(
                        "chunk_id, bare rank, or l1:N / l2:N / ref:N; omit it when the route returned no candidates"
                    ),
                    "chunk_ids_file": string_property("Path to a file with one chunk id per line"),
                    "session": string_property("Close out an open session by applying an outcome to all unfed routes")
                },
                "required": ["request_id", "outcome"]
            }),
        ),
        tool(
            "eval",
            "Run retrieval regression cases against the current index and report the hit rate. Each case is a JSON object with `query`, optional `domain`, optional `limit`, and `expect` (a list of `domain/path#heading` or `domain/path` entries). Exits with code 2 when a case misses.",
            &json!({
                "type": "object",
                "properties": {
                    "cases": string_property("Path to the JSON file with the retrieval cases")
                },
                "required": ["cases"]
            }),
        ),
        tool(
            "audit",
            "Find broken navigation references, unrouted memory files, and dependency issues.",
            &json!({
                "type": "object",
                "properties": {
                    "refs": { "type": "boolean" },
                    "fingerprints": { "type": "boolean" },
                    "deep": { "type": "boolean" },
                    "feedback": { "type": "boolean" },
                    "secrets": { "type": "boolean", "description": "Report credential-shaped values and personal data in indexed knowledge files" },
                    "duplicates": { "type": "boolean", "description": "Report near-duplicate sections that state the same content" }
                }
            }),
        ),
        tool(
            "analyze",
            "Summarize command durations, route coverage, feedback outcomes, and effectiveness. Pass repair_event_log=true first when the report says records were malformed: the malformed lines are excluded from every metric, and the repair moves them to a `.repaired` sidecar.",
            &json!({
                "type": "object",
                "properties": {
                    "domain": string_property("Restrict to one domain"),
                    "repair_event_log": { "type": "boolean", "description": "Rewrite the event log first, keeping only well-formed JSON lines" }
                }
            }),
        ),
        tool(
            "review",
            "Suggest reusable conclusions from a task record; never edits files.",
            &json!({
                "type": "object",
                "properties": {
                    "domain": string_property("Domain name (required: the MCP server working directory is not a domain directory)"),
                    "task": string_property("Task name")
                },
                "required": ["domain", "task"]
            }),
        ),
        tool(
            "impact",
            "Show indexed chunks and dependent plans/tasks affected by a source path.",
            &json!({
                "type": "object",
                "properties": {
                    "path": string_property("Relative source path, optionally <domain>-prefixed")
                },
                "required": ["path"]
            }),
        ),
        tool(
            "gaps",
            "Summarize needs-ref feedback into knowledge gaps for a domain.",
            &json!({
                "type": "object",
                "properties": {
                    "domain": string_property("Restrict to one domain")
                }
            }),
        ),
        write_tool_definition(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_summary_reports_request_id_and_counts() {
        let payload = json!({
            "request_id": "route_abc",
            "l1_context": [1, 2],
            "l2_context": [],
            "refs": [],
            "dependencies": [1],
            "batches": [],
            "notes": []
        });
        let summary = content_summary("route", &payload);
        assert!(summary.contains("request_id=route_abc"));
        assert!(summary.contains("l1_context=2"));
        assert!(summary.contains("dependencies=1"));
    }

    #[test]
    fn content_summary_shows_the_request_id_verbatim() {
        let payload = json!({
            "request_id": "route_261231161012_a1b2c3",
            "l1_context": [],
            "l2_context": [],
            "refs": [],
            "dependencies": [],
            "batches": [],
            "notes": []
        });
        let summary = content_summary("route", &payload);
        assert!(
            summary.contains("request_id=route_261231161012_a1b2c3,"),
            "{summary}"
        );
    }

    #[test]
    fn render_readable_prefers_output_blob() {
        let payload = json!({ "output": "a\nb\n", "count": 2 });
        assert_eq!(render_readable(&payload), "a\nb");
    }

    #[test]
    fn render_readable_outlines_nested_objects_and_arrays() {
        let payload = json!({
            "domain": "demo",
            "entries": [
                { "path": "memory/a.md", "kind": "runbook" },
                { "path": "memory/b.md", "kind": "stable_fact" }
            ],
            "empty": [],
            "nested": { "enabled": true, "count": 3 }
        });
        let text = render_readable(&payload);
        assert!(text.contains("domain: demo"));
        assert!(text.contains("entries:"));
        assert!(text.contains("- kind: runbook"));
        assert!(text.contains("path: memory/a.md"));
        assert!(text.contains("empty: []"));
        assert!(text.contains("nested:"));
        assert!(text.contains("enabled: true"));
    }

    #[test]
    fn content_text_summary_mode_is_one_line() {
        let payload = json!({ "output": "hello" });
        let text = content_text("status", &payload, ContentMode::Summary);
        assert_eq!(text, "memroute status: output=hello");
    }

    #[test]
    fn content_text_full_mode_appends_body() {
        let payload = json!({ "domain": "demo", "entries": [{ "path": "a" }] });
        let text = content_text("list", &payload, ContentMode::Full);
        assert!(text.contains("memroute list"));
        assert!(text.contains("domain: demo"));
        assert!(text.contains("- path: a"));
    }

    #[test]
    fn truncate_chars_marks_omitted_tail() {
        assert_eq!(
            truncate_chars("abcdef", 3),
            "abc\n[content truncated: 6 chars total, 3 omitted]"
        );
    }

    #[test]
    fn vocab_list_omits_domain_flag() {
        let arguments = json!({"op": "vocab", "action": "list", "domain": "influxdb"});
        let (args, _) = build_args("write", &arguments).unwrap();
        assert!(args.contains(&"vocab".to_owned()));
        assert!(args.contains(&"list".to_owned()));
        assert!(!args.contains(&"--domain".to_owned()));
    }

    #[test]
    fn vocab_stats_keeps_domain_flag() {
        let arguments = json!({"op": "vocab", "action": "stats", "domain": "influxdb"});
        let (args, _) = build_args("write", &arguments).unwrap();
        assert!(args.contains(&"--domain".to_owned()));
    }

    #[test]
    fn derive_locator_handles_all_kinds_and_path_shapes() {
        assert_eq!(
            derive_locator("memory", "memory/topic-x.md"),
            Some(("--topic", "topic-x".to_owned()))
        );
        assert_eq!(
            derive_locator("task", "tasks/my-task/task.md"),
            Some(("--task", "my-task".to_owned()))
        );
        assert_eq!(
            derive_locator("plan", "plans/scen/plan.md"),
            Some(("--scenario", "scen".to_owned()))
        );
        assert_eq!(
            derive_locator("ref", "reference/r1.md"),
            Some(("--ref", "r1".to_owned()))
        );
        // 容忍 `<domain>/` 前缀与 `#section` 后缀
        assert_eq!(
            derive_locator("memory", "influxdb/memory/topic-x.md"),
            Some(("--topic", "topic-x".to_owned()))
        );
        assert_eq!(
            derive_locator("memory", "memory/topic-x.md#事实"),
            Some(("--topic", "topic-x".to_owned()))
        );
        assert_eq!(derive_locator("memory", "memory/"), None);
        assert_eq!(derive_locator("memory", "other/x.md"), None);
    }

    #[test]
    fn update_locator_prefers_explicit_argument_over_path() {
        let arguments = json!({
            "op": "update", "kind": "memory", "topic": "explicit",
            "path": "memory/from-path.md", "section": "事实"
        });
        let (args, _) = build_args("write", &arguments).unwrap();
        let position = args.iter().position(|arg| arg == "--topic").unwrap();
        assert_eq!(args[position + 1], "explicit");
    }

    #[test]
    fn update_locator_falls_back_to_path() {
        let arguments = json!({
            "op": "update", "kind": "memory",
            "path": "influxdb/memory/from-path.md", "section": "事实"
        });
        let (args, _) = build_args("write", &arguments).unwrap();
        let position = args.iter().position(|arg| arg == "--topic").unwrap();
        assert_eq!(args[position + 1], "from-path");
    }

    #[test]
    fn event_log_label_prefers_explicit_value_then_root_default() {
        let root = PathBuf::from("/ws");
        let explicit = json!({"event_log": "off"});
        assert_eq!(
            event_log_label(Some(&root), &explicit),
            Some("off".to_owned())
        );
        let default = json!({});
        assert_eq!(
            event_log_label(Some(&root), &default),
            Some("/ws/.memroute/events.jsonl".to_owned())
        );
        assert_eq!(event_log_label(None, &default), None);
    }

    #[test]
    fn write_locator_ignores_reference_name_for_non_ref_kinds() {
        let arguments = json!({
            "op": "create", "kind": "task", "task": "my-task",
            "name": "my-ref", "domain": "demo"
        });
        let (args, _) = build_args("write", &arguments).unwrap();
        let position = args.iter().position(|arg| arg == "--task").unwrap();
        assert_eq!(args[position + 1], "my-task");
        assert!(!args.contains(&"--ref".to_owned()));
    }

    #[test]
    fn write_locator_uses_reference_name_for_ref_kind() {
        let arguments = json!({
            "op": "create", "kind": "ref", "name": "my-ref", "domain": "demo"
        });
        let (args, _) = build_args("write", &arguments).unwrap();
        let position = args.iter().position(|arg| arg == "--ref").unwrap();
        assert_eq!(args[position + 1], "my-ref");
    }

    #[test]
    fn write_accepts_action_batch_as_op_alias() {
        // `action` doubles as the op alias for the non-batch ops and for the
        // literal `batch`; the batch sub-command then still needs action, so
        // this is the shape a caller lands on after one retry round.
        let (args, _) = build_args("write", &json!({ "action": "batch" })).unwrap();
        assert_eq!(args[0], "batch");
        // The alias is spent as the op, so the property contract is not
        // consulted for a batch sub-command and `batch` is not flagged as an
        // unexpected property.
        assert!(!args.contains(&"action".to_owned()));
        // `action: "update"` stays op=update (it collides with the batch
        // sub-command name), never op=batch.
        let (args, _) = build_args(
            "write",
            &json!({
                "action": "update", "kind": "memory", "topic": "a", "domain": "demo"
            }),
        )
        .unwrap();
        assert_eq!(args[0], "update");
        assert_eq!(args[1], "memory");
        assert!(!args.contains(&"batch".to_owned()));
    }

    #[test]
    fn write_missing_op_points_batch_subcommand_at_op_batch() {
        let message = write_missing_op_message(&json!({ "action": "append", "task": "t" }));
        assert!(message.contains("op: \"batch\""), "{message}");
        let plain = write_missing_op_message(&json!({ "topic": "a" }));
        assert!(plain.contains("write requires `op`"), "{plain}");
        assert!(plain.contains("topic"), "{plain}");
    }

    #[test]
    fn initialize_reports_the_fallback_workspace() {
        let info = json!({ "default_fallback": true, "notice": "choose a directory" });
        let request = RpcRequest {
            id: Some(json!(1)),
            method: "initialize".to_owned(),
            params: None,
        };
        let response = handle_request(
            &request,
            Path::new("/bin/memroute"),
            None,
            Some(&info),
            &mut None,
        )
        .expect("initialize response");
        assert_eq!(
            response["result"]["workspace"]["notice"],
            "choose a directory"
        );
    }

    #[test]
    fn workspace_notice_is_injected_once() {
        let mut structured = json!({ "mode": "created" });
        let mut pending = Some("default workspace in use".to_owned());
        inject_workspace_notice(&mut structured, &mut pending);
        assert_eq!(structured["notes"][0], "default workspace in use");
        assert!(pending.is_none());
        inject_workspace_notice(&mut structured, &mut pending);
        assert_eq!(structured["notes"].as_array().unwrap().len(), 1);
    }
}
