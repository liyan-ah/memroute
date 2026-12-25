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

use anyhow::Result;
use serde_json::{Value, json};

use crate::cli::McpArgs;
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
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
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
        let Some(response) = handle_request(&rpc_request, &exe, root) else {
            continue;
        };
        let rendered = serde_json::to_string(&response)?;
        writeln!(stdout, "{rendered}")?;
        stdout.flush()?;
    }
    Ok(())
}

fn handle_request(request: &RpcRequest, exe: &Path, root: Option<&PathBuf>) -> Option<Value> {
    // Notifications (no id) never receive a response.
    let id = request.id.clone()?;
    let outcome = match request.method.as_str() {
        "initialize" => Ok(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "memroute", "version": VERSION }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "resources/list" => Ok(json!({ "resources": [] })),
        "prompts/list" => Ok(json!({ "prompts": [] })),
        "tools/call" => handle_tool_call(request.params.as_ref(), exe, root),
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

fn handle_tool_call(
    params: Option<&Value>,
    exe: &Path,
    root: Option<&PathBuf>,
) -> Result<Value, RpcError> {
    let params = params.ok_or_else(|| RpcError::new(-32602, "missing params"))?;
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::new(-32602, "missing tool name"))?;
    let empty = json!({});
    let arguments = params.get("arguments").unwrap_or(&empty);
    let subcommand = build_args(name, arguments)?;

    let mut command = std::process::Command::new(exe);
    command.arg("--json");
    if let Some(root) = root {
        command.arg("--root").arg(root);
    }
    command.args(&subcommand);
    let output = command
        .output()
        .map_err(|error| RpcError::new(-32000, format!("failed to run memroute: {error}")))?;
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
    let structured: Value =
        serde_json::from_str(stdout.trim()).unwrap_or_else(|_| json!({ "output": stdout.trim() }));
    Ok(json!({
        "content": [{
            "type": "text",
            "text": serde_json::to_string_pretty(&structured).unwrap_or_default()
        }],
        "structuredContent": structured
    }))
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

fn build_args(name: &str, arguments: &Value) -> Result<Vec<String>, RpcError> {
    let mut args = Vec::new();
    match name {
        "route" => {
            let query = arguments
                .get("query")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::new(-32602, "route requires a string `query`"))?;
            args.push("route".to_owned());
            args.push(query.to_owned());
            push_repeated(&mut args, "--workspace", arguments.get("workspace"));
            push_optional(&mut args, "--intent", arguments.get("intent"));
            push_repeated(&mut args, "--entity", arguments.get("entities"));
            push_optional(&mut args, "--environment", arguments.get("environment"));
            push_optional(&mut args, "--limit", arguments.get("limit"));
            push_optional(&mut args, "--risk", arguments.get("risk"));
            push_optional(&mut args, "--excerpt", arguments.get("excerpt"));
            push_flag(&mut args, "--lookup", arguments.get("lookup"));
        }
        "list" => {
            args.push("list".to_owned());
            push_optional(&mut args, "--workspace", arguments.get("workspace"));
            push_optional(&mut args, "--kind", arguments.get("kind"));
            push_flag(&mut args, "--detail", arguments.get("detail"));
            push_flag(&mut args, "--paths-only", arguments.get("paths_only"));
            if let Some(target) = arguments.get("target").and_then(Value::as_str) {
                args.push(target.to_owned());
            }
        }
        "status" => args.push("status".to_owned()),
        "task-context" => {
            args.push("task-context".to_owned());
            push_optional(&mut args, "--workspace", arguments.get("workspace"));
            push_optional(&mut args, "--task", arguments.get("task"));
        }
        "finish-task" => {
            args.push("finish-task".to_owned());
            push_optional(&mut args, "--workspace", arguments.get("workspace"));
            push_optional(&mut args, "--task", arguments.get("task"));
        }
        "prompt" => {
            args.push("prompt".to_owned());
            push_optional(&mut args, "--workspace", arguments.get("workspace"));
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
        }
        "audit" => {
            args.push("audit".to_owned());
            push_flag(&mut args, "--refs", arguments.get("refs"));
            push_flag(&mut args, "--fingerprints", arguments.get("fingerprints"));
            push_flag(&mut args, "--deep", arguments.get("deep"));
        }
        "analyze" => {
            args.push("analyze".to_owned());
            push_optional(&mut args, "--workspace", arguments.get("workspace"));
        }
        other => {
            return Err(RpcError::new(
                -32602,
                format!("unknown tool `{other}`; call tools/list for the available set"),
            ));
        }
    }
    Ok(args)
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

// Tool definitions are declarative JSON schemas shown verbatim to agents;
// splitting them further would obscure the contract each caller sees.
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
                    "workspace": string_array_property("Workspaces to search; omit for all"),
                    "intent": string_property("Task action: create, investigate, migrate, validate, retire"),
                    "entities": string_array_property("Protected entity terms to focus the search"),
                    "environment": string_property("Environment value such as production"),
                    "limit": { "type": "integer", "minimum": 3, "maximum": 8 },
                    "risk": { "type": "string", "enum": ["low", "normal", "high"] },
                    "excerpt": { "type": "string", "enum": ["full", "none"] },
                    "lookup": { "type": "boolean" }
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
                    "workspace": string_property("Workspace to list"),
                    "kind": { "type": "string", "enum": ["route", "stable_fact", "runbook", "task_experience", "plan", "external_authority"] },
                    "target": string_property("Optional path or path#heading target"),
                    "detail": { "type": "boolean" },
                    "paths_only": { "type": "boolean" }
                }
            }),
        ),
        tool(
            "status",
            "Show build provenance, collection layout, and index freshness.",
            &json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "task-context",
            "Assemble one-call context for a task: goal, dependencies, loaded knowledge, batches.",
            &json!({
                "type": "object",
                "properties": {
                    "workspace": string_property("Workspace name"),
                    "task": string_property("Task name")
                },
                "required": ["workspace", "task"]
            }),
        ),
        tool(
            "finish-task",
            "Report task closeout: batches, promotion candidates, feedback coverage.",
            &json!({
                "type": "object",
                "properties": {
                    "workspace": string_property("Workspace name"),
                    "task": string_property("Task name")
                },
                "required": ["workspace", "task"]
            }),
        ),
        tool(
            "prompt",
            "Return a prompt fragment for injecting into an agent session.",
            &json!({
                "type": "object",
                "properties": {
                    "workspace": string_property("Workspace name"),
                    "task": string_property("Task name")
                },
                "required": ["workspace", "task"]
            }),
        ),
        tool(
            "feedback",
            "Record how routed candidates were used; requires the local event log.",
            &json!({
                "type": "object",
                "properties": {
                    "request_id": string_property("request_id printed by the route invocation"),
                    "outcome": { "type": "string", "enum": ["used", "background", "rejected", "needs-ref", "blocked"] },
                    "chunk": string_array_property("chunk_id, bare rank, or l1:N / l2:N / ref:N"),
                    "chunk_ids_file": string_property("Path to a file with one chunk id per line")
                },
                "required": ["request_id", "outcome"]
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
                    "deep": { "type": "boolean" }
                }
            }),
        ),
        tool(
            "analyze",
            "Summarize command durations, route coverage, feedback outcomes, and effectiveness.",
            &json!({
                "type": "object",
                "properties": {
                    "workspace": string_property("Restrict to one workspace")
                }
            }),
        ),
    ]
}
