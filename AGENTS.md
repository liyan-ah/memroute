# MemRoute Repository Conventions

## Scope

This repository contains the portable `memroute` CLI and the `agent-workspace-init` skill. It must not contain any user's workspace knowledge, task records, generated indexes, credentials, private URLs, machine-specific paths, or organization-specific operating details.

## Purpose

MemRoute exists to give large language models the knowledge-management capabilities that its own conventions advocate: local, progressive retrieval over scoped knowledge (L0--L3), durable task records, feedback collection, and auditability. The CLI and skill in this repository are the reference implementation of those capabilities, so every change must keep the documented usage consistent with the shipping behavior.

## Repository Layout

- `src/`: Rust implementation and unit tests.
- `skills/agent-workspace-init/SKILL.md`: reusable skill for initializing an agent workspace and using MemRoute.
- `Cargo.toml` and `Cargo.lock`: CLI package definition and locked dependencies.
- `.gitignore`: excludes local build artifacts and generated indexes.

## Implementation Rules

- Keep the CLI portable: accept collection locations through `--root`; when omitted, discover the nearest `memroute.toml` upward from the process working directory. Never add a machine-specific default path.
- Treat a collection's `memroute.toml`, `AGENTS.md`, `memory/`, and `tasks/` as user-owned input. Do not add real collection data to this repository.
- Keep indexing local and rebuildable. `.memroute/`, including the default `.memroute/events.jsonl` event log, is derived data and must stay untracked.
- Event logging is local and opt-out: commands write to `.memroute/events.jsonl` by default; `--event-log <path>` selects another local JSONL path and `--no-event-log` disables logging. A feedback command must use the same event log that produced the route `request_id`.
- Event records may contain only command names, duration, index fingerprint, workspace/scope, risk, opaque request/chunk IDs, candidate ranks/kinds and hashed opaque task/intent IDs. They must never contain query text, entities, environment values, paths, headings, titles, excerpts, URLs, source bodies, credentials, personal data, private hostnames, internal URLs, or full sensitive request payloads.
- `feedback` is append-only caller input: validate each `chunk_id` against the route request before recording `used`, `background`, `rejected` or `needs-l3`; use `blocked` with no chunk ID when execution is stopped for missing authority or another safety boundary.
- Never add passwords, tokens, cookies, private keys, personal data, private hostnames, internal URLs, or full sensitive request payloads.
- Prefer generic examples such as `example.com`, `<collection-root>`, and `<memroute-repository>`.
- The `mcp` subcommand is a thin stdio adapter over the CLI: every tool call dispatches `memroute --json <subcommand>` through the same binary. The surface covers the whole CLI: twelve read/feedback tools plus one `write` tool whose `op` enum selects the write subcommands (create, update, delete, batch, index, vocab, plan, session). Do not duplicate CLI logic in `src/commands/mcp.rs`, and keep tool parameters aligned with the flags the target subcommand actually accepts; a schema parameter the CLI does not support is a defect.
- MCP is the preferred agent-facing entry point (see README "MCP server"): automatic tool discovery, schema-constrained parameters, structured diagnostics, and full CLI coverage. The skill remains the governance layer for workflows and judgment rules.
- Preserve the L0--L3 workflow: routing output is evidence selection, not a replacement for reading source sections or verifying L3 authorities.

## Change and Verification Workflow

1. For behavior changes, update or add focused unit tests in the module that owns the behavior (`src/*.rs`); `src/main.rs` is only the CLI shell and dispatch.
2. Follow the repository-owned `rustfmt.toml`; run `cargo fmt --check`, `cargo test`, and `cargo clippy --all-targets -- -D warnings` from this repository.
3. Treat warnings as errors. The `Cargo.toml` `[lints]` table enables Clippy `all`, `pedantic`, `nursery`, and `cargo` lint groups; new suppressions require a short local justification. `cargo_common_metadata` remains temporarily allowed only until the repository owner sets the public `package.repository` URL.
4. Treat unit tests and the Kani proofs in `policy_kernel` as the correctness gate for code changes: run `cargo kani --manifest-path policy_kernel/Cargo.toml` in addition to `cargo test`. Once both pass, re-check that every memroute usage described in `skills/agent-workspace-init/SKILL.md` and `templates/AGENTS.md.tmpl` (command names, flags, event schema, `feedback` contract) still matches the changed CLI; when it does not, update the skill in the same change set.
5. Before committing, scan tracked content for machine paths and sensitive data.
6. Do not commit build output, `.memroute/`, or a caller's collection configuration and knowledge files.
7. When a CLI command or flag changes, update `src/commands/mcp.rs` (tool mappings and input schemas) in the same change set. Smoke-test the MCP surface (`initialize`, `tools/list`, and one `tools/call` per changed command) to confirm the tools still match the CLI.

## Agent Integration

Agents should reach MemRoute through the MCP server registered in the agent framework (stdio, `memroute mcp`; see README "MCP server" for configuration). MCP is the preferred entry point; the 13 tools mirror the whole CLI (reads and feedback directly, writes via the `write` tool), so the agent rarely needs shell access for retrieval or knowledge writes. The MCP surface is a thin adapter over the CLI, so it inherits the CLI's governance rules and cannot drift from command behavior. The `agent-workspace-init` skill is the governance layer: it defines when to route, when to verify Ref authorities, how to judge feedback outcomes, and how to close out tasks. The CLI remains the scriptable entry point, and the README the complete command reference. Keep the layers aligned in the same change set: CLI behavior, MCP tool surface, skill workflows, and README documentation.

## Skill Maintenance

The skill must remain self-contained and portable. Its day-to-day command examples must prefer an installed `memroute` binary on `PATH`; document the local event-log and `feedback` contract without embedding organization-specific paths, identifiers or event data:

```bash
memroute --root <collection-root> index
```

Use `cargo run --manifest-path <memroute-repository>/Cargo.toml -- --root <collection-root> <command>` only for first installation or binary upgrades, and for developing, debugging, or validating source that is not installed. After source validation, use `cargo install --path <memroute-repository> --force` to update the `PATH` binary. When users run the command from `<collection-root>` or any subdirectory below it, `--root <collection-root>` may be omitted; the nearest ancestor `memroute.toml` is discovered. Keep the skill's governance guidance aligned with the CLI command names, event schema and feedback contract. This alignment is a mandatory post-change check: after code changes pass the unit tests and the Kani proofs in `policy_kernel`, verify that the skill's documented usage is still valid and land any skill fix in the same change set.
