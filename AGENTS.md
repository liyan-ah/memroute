# MemRoute Repository Conventions

## Scope

This repository contains the portable `memroute` CLI and the `agent-domain-init` skill. It must not contain any user's workspace knowledge, task records, generated indexes, credentials, private URLs, machine-specific paths, or organization-specific operating details.

## Purpose

MemRoute exists to give large language models the knowledge-management capabilities that its own conventions advocate: local, progressive retrieval over scoped knowledge (L0--L3), durable task records, feedback collection, and auditability. The CLI and skill in this repository are the reference implementation of those capabilities, so every change must keep the documented usage consistent with the shipping behavior.

## Repository Layout

- `src/`: Rust implementation and unit tests.
- `skills/agent-domain-init/SKILL.md`: reusable skill for initializing an agent workspace and using MemRoute.
- `Cargo.toml` and `Cargo.lock`: CLI package definition and locked dependencies.
- `.gitignore`: excludes local build artifacts and generated indexes.

## Implementation Rules

- Keep the CLI portable: accept workspace locations through `--root`; when omitted, discover the nearest `memroute.toml` upward from the process working directory. The only default fallback is the per-user workspace, resolved from `$HOME/.mem` (override with `MEMROUTE_DEFAULT_WORKSPACE`, disable with `MEMROUTE_NO_DEFAULT_WORKSPACE=1`); never hardcode a machine-specific path.
- Treat a workspace's `memroute.toml`, `AGENTS.md`, `memory/`, and `tasks/` as user-owned input. Do not add real workspace data to this repository.
- Keep indexing local and rebuildable. `.memroute/`, including the default `.memroute/events.jsonl` event log and the derived `.memroute/links.json` link graph, is derived data and must stay untracked.
- Scan every knowledge write for credential-shaped values before it reaches disk: the `secret_scan` policy in `memroute.toml` decides whether the write is blocked, redacted, or only reported. The scanner never keeps the matched value, so a rejection message names the pattern and the line without echoing the secret.
- Prune the source walk twice and keep both rules documented: a directory whose name matches an `ignore_paths` entry is skipped entirely, and a directory no `index_patterns` allow pattern can reach is not walked either (`scripts/`, `.kube/`, generated output). Workspaces that keep bulk task output (`runs/`, `artifacts/`, `stdout/`) must list those names, otherwise every index, status, and audit run walks them, and pruning the traversal is what keeps an index build in seconds.
- Keep the link graph consistent with the sources: `memroute index` rebuilds `.memroute/links.json` from the `## 依赖` declarations and the document paths the bodies mention, and `route` uses it for the link recall arm and the citation count.
- Keep the ranking configuration honest: `[ranking]` and `[ranking.arm_weights]` in `memroute.toml` re-weight candidates that are already close to each other, and `route` reports the weights it used in its output. The knowledge-kind order (stable knowledge ahead of task records and plans) and the budget rule that reserves one slot for the task layer are policy, not preferences, so they stay hard-coded in `rank_route_candidates`. A change to the weights, the arms, the fusion, or the candidate pool needs `memroute eval --cases` against a checked-in case file in the same change set.
- Keep configuration keys consistent: the CLI does not reject unknown keys in `memroute.toml`, so a documented key that does not exist in the `Config`, `DomainConfig`, or `RankingConfig` structs fails silently. When a key is added to `src/config.rs`, update the README configuration sample and the skill template in the same change set.
- Event logging is local and opt-out: commands write to `.memroute/events.jsonl` by default; `--event-log <path>` selects another local JSONL path and `--event-log off` disables logging. A feedback command must use the same event log that produced the route `request_id`.
- Event records may contain only command names, duration, index fingerprint, domain/scope, risk, opaque request/chunk IDs, candidate ranks/kinds and hashed opaque task/intent IDs. They must never contain query text, entities, environment values, paths, headings, titles, excerpts, URLs, source bodies, credentials, personal data, private hostnames, internal URLs, or full sensitive request payloads.
- `feedback` is append-only caller input: validate each `chunk_id` against the route request before recording `used`, `background`, `rejected` or `needs-l3`; use `blocked` with no chunk ID when execution is stopped for missing authority or another safety boundary.
- Never add passwords, tokens, cookies, private keys, personal data, private hostnames, internal URLs, or full sensitive request payloads.
- `init` and the default workspace are one scaffolding path: `memroute init` writes `memroute.toml`, the domain directories, an `AGENTS.md` skeleton, and the initial index; it is idempotent (reuses, never overwrites) and `--domain <name>` adds one more domain to an existing workspace. The MCP server falls back to `$HOME/.mem` when no workspace root can be resolved, and reports that choice in the `initialize` result, on stderr, and once in the first tool response. Change `src/cli.rs`, `src/main.rs` (init/mcp bypass root discovery), `src/commands/workspace.rs`, and the MCP `write` op contract in the same change set.
- Releases run in `.github/workflows/release.yml`: it triggers on `release-<version>` tags whose suffix must equal `Cargo.toml`'s `version`; the gates are `cargo fmt --check`, `cargo test --workspace`, and `cargo clippy --workspace --all-targets -- -D warnings`; artifacts (binary, README, VERSION.txt, LICENSE-MIT/LICENSE-APACHE, and the agent-domain-init skill + AGENTS.md template) are listed in the workflow header and the README `Release artifacts` section. Keep tag contract, gates, and artifact list aligned in one change set.
- Prefer generic examples such as `example.com`, `<workspace-root>`, and `<memroute-repository>`.
- The `mcp` subcommand is a thin stdio adapter over the CLI: every tool call dispatches `memroute --json <subcommand>` through the same binary. The surface covers the whole CLI: thirteen read/feedback tools plus one `write` tool whose `op` enum selects the write subcommands (create, update, delete, batch, index, init, vocab, plan, session). Do not duplicate CLI logic in `src/commands/mcp.rs`, and keep tool parameters aligned with the flags the target subcommand actually accepts; a schema parameter the CLI does not support is a defect.
- Design every CLI flag and MCP tool parameter for agent consumption: keep required input minimal, prefer schema-constrained enums over free text, and make every failure message one-step repairable — name the exact missing parameter and its expected value shape, list the accepted properties for the selected op, and echo the received property keys (never values) so a dropped or misplaced parameter is visible in a single round trip. A parameter an agent has to guess at is a defect.
- MCP is the preferred agent-facing entry point (see README "MCP server"): automatic tool discovery, schema-constrained parameters, structured diagnostics, and full CLI coverage. The skill remains the governance layer for workflows and judgment rules.
- Preserve the L0--L3 workflow: routing output is evidence selection, not a replacement for reading source sections or verifying L3 authorities.

## Change and Verification Workflow

1. For behavior changes, update or add focused unit tests in the module that owns the behavior (`src/*.rs`); `src/main.rs` is only the CLI shell and dispatch.
2. Follow the repository-owned `rustfmt.toml`; run `cargo fmt --check`, `cargo test`, and `cargo clippy --all-targets -- -D warnings` from this repository.
3. Treat warnings as errors. The `Cargo.toml` `[lints]` table enables Clippy `all`, `pedantic`, `nursery`, and `cargo` lint groups; new suppressions require a short local justification. `cargo_common_metadata` remains temporarily allowed only until the repository owner sets the public `package.repository` URL.
4. Treat unit tests and the Kani proofs in `policy_kernel` as the correctness gate for code changes: run `cargo kani --manifest-path policy_kernel/Cargo.toml` in addition to `cargo test`. A change that touches recall also needs retrieval cases: keep them in a JSON case file and run `memroute eval --cases <file>`, which exits with code 2 when a case misses. Once both pass, re-check that every memroute usage described in `skills/agent-domain-init/SKILL.md` and `README.md` (command names, flags, configuration keys, event schema, `feedback` contract) still matches the changed CLI; when it does not, update the skill and the README in the same change set.
5. Before committing, scan tracked content for machine paths and sensitive data.
6. Do not commit build output, `.memroute/`, or a caller's workspace configuration and knowledge files.
7. When a CLI command or flag changes, update `src/commands/mcp.rs` (tool mappings and input schemas) in the same change set. Smoke-test the MCP surface (`initialize`, `tools/list`, and one `tools/call` per changed command) to confirm the tools still match the CLI.

## Agent Integration

Agents should reach MemRoute through the MCP server registered in the agent framework (stdio, `memroute mcp`; see README "MCP server" for configuration). MCP is the preferred entry point; the 14 tools mirror the whole CLI (reads and feedback directly, writes via the `write` tool), so the agent rarely needs shell access for retrieval or knowledge writes. The MCP surface is a thin adapter over the CLI, so it inherits the CLI's governance rules and cannot drift from command behavior. The `agent-domain-init` skill is the governance layer: it defines when to route, when to verify Ref authorities, how to judge feedback outcomes, and how to close out tasks. The CLI remains the scriptable entry point, and the README the complete command reference. Keep the layers aligned in the same change set: CLI behavior, MCP tool surface, skill workflows, and README documentation.

## Agent Playbook (MCP)

Shortest path that keeps MCP calls valid and cheap. MCP is the intended entry point; the CLI stays the scriptable fallback.

**Canonical order.** `route` with the task's own nouns (keep its `request_id`) -> targeted `list` only for what `route` could not resolve -> `write` per change -> `feedback` with that `request_id` and an outcome. Every route whose candidates were judged must be closed by `feedback`, including "the knowledge base did not cover it" (`needs-ref`); a route with zero candidates still needs a feedback record.

**Request ids.** `route` prints `request_id` as `route_<yyMMddHHmmss>_<6 hex>` (UTC second + suffix, e.g. `route_261231161012_a1b2c3`); the same string is the persisted value. `feedback` and `batch append` accept any unambiguous prefix of at least 4 chars, with or without the `route_` prefix (like a short git hash); the response and the recorded event always carry the resolved full id. A prefix that matches more than one route fails with `route_request_id_ambiguous` listing the matching ids instead of guessing.

**`action` aliases `op`.** In the `write` tool, when `op` is absent, `action` may name the op: `action: "create"|"update"|"delete"|"batch"|"index"|"vocab"|"plan"|"session"`. The batch sub-commands keep their own names in `action` (`add`, `finish`, `append`, ...) and require an explicit `op: "batch"` because `update`/`remove` collide with op names — that collision is why `action: "update"` always means `op: "update"`. A call with `action: "append"` and no `op` fails telling you to pass `op: "batch"`. Prefer an explicit `op` in new calls.

**One op per call, only that op's properties.** `write` takes one flat property bag, but each op consumes only its own properties; a foreign property is rejected with the accepted list, so fix the call instead of retrying it. Contract: `src/commands/mcp_write_contract.rs`.

| op | properties (beyond `domain`/`event_log`/`no_index`) |
|---|---|
| `create` | `kind` + locator (`topic`/`task`/`scenario`/`name`, or `path`) + header (`title`, `scope`, `verified_at`, `sources`, `canonical`) + kind-specific (`memory_kind`, `review_source`, `goal`, `risk`, `with_batch`, `owner`, `location`, `check_items`) |
| `update` | `kind` + locator + `section` + one of `replace`/`append`/`create_section` + `body`/`from_file` + `expected_hash` + dependency edits (`add_dep`, `remove_dep`, `purpose`, `pin`) |
| `delete` | `kind` + locator + `section` + exactly one of `dry_run`/`yes` (+ `force`, `with_batch`, `with_scripts`) |
| `batch` | `action` + that action's own properties: `add`(`title`,`step`,`started`) / `finish`(`batch`,`ended`,`result`) / `update`(`batch`,`step`,`result`) / `append`(`batch`,`note`,`request_id`,`outcome`) / `list` / `remove`(`batch`,`yes`) |
| `index` | `force` |
| `vocab` | `action` + `vocab_kind`/`terms`/`source`/`oneway`/`path` |
| `plan` | `action` + `scenario`/`dep`/`to`/`reason` |
| `session` | `action` + `task`/`session` |

**Discovering the parameters.** Three layers, cheapest first: (1) `tools/list` — every tool's `inputSchema` describes each property, and `write` carries `if`/`then` branches per op and per action of the ops that take one (`batch`, `vocab`, `plan`, `session`) naming exactly the accepted properties; (2) a rejected call echoes the accepted property list and required locator; (3) the CLI reference (`memroute <command> --help`) and README for semantics. Do not guess a property name: if it is not in the schema branch for the op you are calling, it will be rejected.

**Hashes.** `section_hash` is the body hash of one section and the only value `update --replace` accepts as `expected_hash`; `file_hash` is the whole-file hash and must never be used for that.

**Index cost.** A batch series rebuilds the index only on its terminal action; incremental actions report `index_status=deferred_until_batch_finish`. For consecutive independent writes pass `no_index: true` and finish with one `write op=index` (or the `index` CLI): a full rebuild costs seconds and dominates write wall time.

**Broken event log.** `analyze` excludes malformed records from every metric. Call `analyze` with `repair_event_log: true` first: malformed lines move to a `.repaired` sidecar and the log is rewritten atomically. Log records are written as single synced lines, so a repaired log stays clean.

## Skill Maintenance

The skill must remain self-contained and portable. Its day-to-day command examples must prefer an installed `memroute` binary on `PATH`; document the local event-log and `feedback` contract without embedding organization-specific paths, identifiers or event data:

```bash
memroute --root <workspace-root> index
```

Use `cargo run --manifest-path <memroute-repository>/Cargo.toml -- --root <workspace-root> <command>` only for first installation or binary upgrades, and for developing, debugging, or validating source that is not installed. After source validation, use `cargo install --path <memroute-repository> --force` to update the `PATH` binary. When users run the command from `<workspace-root>` or any subdirectory below it, `--root <workspace-root>` may be omitted; the nearest ancestor `memroute.toml` is discovered. Keep the skill's governance guidance aligned with the CLI command names, event schema and feedback contract. This alignment is a mandatory post-change check: after code changes pass the unit tests and the Kani proofs in `policy_kernel`, verify that the skill's documented usage is still valid and land any skill fix in the same change set.
