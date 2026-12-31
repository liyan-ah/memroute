# MemRoute

**MemRoute** is a portable, local knowledge router for agent workspaces. It uses [Tantivy](https://github.com/quickwit-oss/tantivy) to index the Markdown knowledge already owned by a domain and returns small, cited context plans instead of injecting entire document trees into an agent session.

- **Local-first** — indexes stay in the workspace's `.memroute/` directory and can be deleted and rebuilt at any time.
- **Traceable** — every result includes its domain, source path, heading path, and exact line range.
- **Scoped** — routing starts in the owning domain and only crosses domain boundaries when explicitly requested.
- **Risk-aware** — high-risk routes surface Ref (external authority) entries for manual verification.
- **Agent-ready** — includes an `agent-domain-init` Skill for creating and operating governed workspaces and domains.

> [!IMPORTANT]
> MemRoute selects candidate evidence. It does **not** make a result true, grant permission to modify a system, or replace verification against the original source of authority.

## Contents

- [Concepts](#concepts)
- [Requirements](#requirements)
- [Quick start](#quick-start)
- [Workspace layout](#workspace-layout)
- [Configuration](#configuration)
- [Commands](#commands)
- [Ranking weights](#ranking-weights)
- [MCP server (preferred entry point)](#mcp-server-preferred-entry-point)
- [Agent Skill](#agent-skill)
- [Release artifacts](#release-artifacts)
- [Safety and privacy](#safety-and-privacy)
- [Development](#development)
- [License](#license)

## Concepts

MemRoute uses progressive context loading:

| Layer | Purpose | Typical source |
|---|---|---|
| **L0** | Always-read rules and knowledge navigation | `AGENTS.md` |
| **L1** | Confirmed stable facts, constraints, and runbooks | `memory/` |
| **L2** | Task records and scenario plans | `tasks/`, `plans/` |
| **Ref** (formerly L3) | Original, mutable, or high-risk authorities | Source code, APIs, platform pages, live configuration, and operational systems |

The CLI indexes Markdown in each enabled domain's `AGENTS.md`, `memory/`, `tasks/`, `plans/`, and `reference/` paths by default. Each domain's `index_patterns` selects what to index: a plain pattern allows the path itself or any descendant, a `!`-prefixed pattern denies it, and a file must match at least one allow pattern and no deny pattern (checked in order, so a later deny wins over an earlier allow). Globs (`*`, `?`) are supported and matched per file. The allow list also decides what is traversed: a directory no allow pattern can reach (`scripts/`, `.kube/`, generated output) is not walked at all. It creates heading-level chunks and classifies them as:

- `route` — a row from the `## 知识导航` table in `AGENTS.md`.
- `stable_fact` — reusable knowledge from `memory/`.
- `runbook` — operational knowledge from `memory/`.
- `task_experience` — task records under `tasks/`.
- `plan` — scenario plans under `plans/`.
- `external_authority` — a Ref verification entry derived from a source reference or knowledge-navigation boundary.

A route answers four questions in parallel and fuses the answers with reciprocal rank fusion, so a section several questions agree on outranks a section one question ranks first:

| Arm | Question | Source of truth |
|---|---|---|
| `text` | which sections mention the query words | Tantivy BM25, CJK n-grams, dictionary synonyms |
| `exact` | which sections mention the query as an identifier | extracted entities and protected dictionary terms |
| `navigation` | which L2 knowledge the domain navigation table points at | `## 知识导航` rows in `AGENTS.md` |
| `link` | which knowledge is linked to the seed candidates | `## 依赖` declarations and the document paths a body mentions |

The link arm and the citation count come from a derived link graph (`.memroute/links.json`) that `memroute index` rebuilds from every source: a declared dependency is a governed edge, a mentioned path is an informal one. Every candidate reports the arms that produced it (`recall_arms`) and how many documents point at it (`citations`), and its score combines the fused rank with the knowledge kind, the owning domain, the verification date, and the citation count.

## Requirements

- A current stable [Rust toolchain](https://www.rust-lang.org/tools/install) with Cargo. The project uses Rust edition 2024.
- A workspace directory containing a `memroute.toml` configuration file. Create one with `memroute init` (or let `memroute mcp` initialize the per-user default workspace at `~/.mem` on first start).

## Quick start

Clone this repository and set paths for the cloned repository and your own workspace. The workspace is **your data**; it is not stored in this repository.

```bash
git clone <repository-url> memroute
export MEMROUTE_REPOSITORY="$PWD/memroute"
export WORKSPACE_ROOT=/path/to/your/workspace
```

Install the CLI once, then create (or adopt) the workspace. `memroute init` writes `memroute.toml`, the domain directories, an `AGENTS.md` skeleton, and the initial index; pointed at an existing workspace it registers one more domain:

```bash
cargo install --path "$MEMROUTE_REPOSITORY"
memroute init --root "$WORKSPACE_ROOT" --domain platform   # create; creates the directory
memroute init --root "$WORKSPACE_ROOT" --domain data       # add a domain later
```

Then use the `memroute` binary for normal retrieval:

```bash
memroute --root "$WORKSPACE_ROOT" index
```

If the workspace still does not exist when the MCP server starts without `--root` and outside every `memroute.toml` ancestor, the server initializes the per-user default workspace at `~/.mem` (see [MCP server](#mcp-server-preferred-entry-point)).

Route a task to a small L2 context plan:

```bash
memroute --root "$WORKSPACE_ROOT" \
  route "investigate API timeout" \
  --domain platform \
  --intent investigate \
  --entity api-gateway \
  --environment production \
  --limit 3 \
  --json
```

If the shell's current directory is inside the workspace (the workspace root or any subdirectory below it), `--root` is optional: the nearest `memroute.toml` is discovered upward, like git finding `.git`:

```bash
cd "$WORKSPACE_ROOT"
memroute index
memroute --root "$WORKSPACE_ROOT" index  # explicit form
```

Use the checked-out source only to install or upgrade the binary, or to develop, debug, or validate source changes before installation:

```bash
cargo run --manifest-path "$MEMROUTE_REPOSITORY/Cargo.toml" -- --root "$WORKSPACE_ROOT" index
cargo install --path "$MEMROUTE_REPOSITORY" --force
```

Do not manually load, copy, or commit the repository's `target/` directory; Cargo manages it as local build cache.

## Workspace layout

A workspace can contain one or more independently owned domains.

```text
<workspace-root>/
├── memroute.toml
├── .gitignore
├── platform/
│   ├── AGENTS.md
│   ├── memory/
│   │   └── api-operations.md
│   ├── tasks/
│   │   └── investigate-timeout/
│   │       └── task.md
│   ├── plans/
│   │   └── migrate-db/
│   │       └── plan.md
│   ├── reference/
│   │   └── authorities.md
│   └── scripts/
│       └── investigate-timeout/
└── .memroute/                  # generated, ignored by Git
```

Recommended ownership boundaries:

| Path | Purpose |
|---|---|
| `AGENTS.md` | L0 rules, knowledge navigation, domain boundaries, and safety constraints. |
| `memory/` | Confirmed, reusable, and traceable facts or runbooks. |
| `tasks/<task-name>/task.md` | Task-specific goal, evidence, decisions, and execution history. |
| `plans/<scenario>/plan.md` | Scenario plans with `## 依赖` dependency declarations. |
| `reference/` | External authority registries (Ref layer). |
| `scripts/<task-name>/` | Scripts used only by that task. |
| `.memroute/` | Generated index, manifest, link graph, event log, dictionaries, and plan state; never a source of truth. |

## Configuration

Create `<workspace-root>/memroute.toml` and register each domain explicitly:

```toml
# Generated index and manifest locations, relative to this file.
index_dir = ".memroute/index"               # Tantivy index directory
manifest_path = ".memroute/manifest.json"   # per-source hashes and the section table (incremental diff basis)
links_path = ".memroute/links.json"         # link graph (## 依赖 declarations and body path mentions)

# Paths excluded while scanning workspace Markdown. A directory of that name is
# pruned during the walk, so bulk task output never costs a directory entry.
ignore_paths = ["backups", "generated", "data", ".memroute", ".git", "runs"]

# Credential-shaped values in knowledge files: block (default), redact, warn, off.
secret_scan = "block"

[[domain]]
name = "platform"
path = "platform"
enabled = true
# Allow then deny: index everything under tasks/ except drafts.
index_patterns = ["AGENTS.md", "memory/", "tasks/", "!tasks/draft/"]

[[domain]]
name = "data"
path = "data"
enabled = true
```

`index_patterns` defaults to `AGENTS.md`, `memory/`, `tasks/`, `plans/`, and `reference/` when omitted. The walk is pruned in two independent ways: a directory whose name matches an `ignore_paths` entry is skipped entirely, and a directory no allow pattern can reach is skipped too. Together they bound the traversal, while the allow/deny check bounds what is indexed: on a workspace that keeps large task output directories (`runs/`, `artifacts/`, `stdout/`) listing those names is the difference between an index build that takes seconds and one that takes minutes. Per domain, `preferd_memory_count` only raises a knowledge-health hint when `memory/` grows past it; it does not stop retrieval.

`secret_scan` decides what happens when a knowledge write contains a credential-shaped value (an access key, a token, a private key, credentials in a URL): `block` (the default) refuses the write, `redact` stores `[REDACTED:<kind>]` instead of the value, `warn` reports it and writes anyway, and `off` disables the scan. Personal data (a phone number, an id number) is always reported, never rewritten.

Also ignore the generated index in `<workspace-root>/.gitignore`:

```gitignore
.memroute/
```

Each enabled domain must have a unique `name`, a directory under the workspace root, and should provide an `AGENTS.md` with a `## 知识导航` section. A navigation table may link L2 files and identify the L3 authority boundary:

```markdown
## 知识导航

| 任务主题 | 优先加载的 L2 知识 | L3 核验/扩展边界 |
|---|---|---|
| API 运行与超时 | `memory/api-operations.md` | Service dashboard, deployment configuration, and API contract |
```

## Commands

All commands accept `--root <workspace-root>`. JSON output is intended for agent integrations and includes paths and line ranges that should be read from the original source.

`--domain` may be omitted on commands that act on a single domain (`list`, `review`, `task-context`, `finish-task`, `prompt`, `session begin`, `plan check`/`plan rebind`, `create`/`update`/`delete`, `batch`): it defaults to the enabled domain whose configured `path` contains the current working directory. Run from the workspace root (outside every domain) and the command asks for an explicit `--domain`. MCP tools are the exception: the MCP server's working directory is not a domain directory, so single-domain tools (`list`, `task-context`, `finish-task`, `prompt`, `review`) require `domain` explicitly.

| Command | Purpose |
|---|---|
| `init [--domain <name>]` | Initialize a workspace (`memroute.toml`, domain directories, `AGENTS.md` skeleton, initial index) or register one more domain in an existing workspace. Idempotent: an existing workspace is reused, never overwritten. |
| `index [--force]` | Build or refresh the local index. It picks one of three paths: `current` (nothing changed; walk plus hashing only), `updated` (an incremental update of the changed sources), or a full rebuild (schema or dictionary change, or `--force`). |
| `route <query>... [--domain <name>]...` | Generate a bounded evidence plan (l1_context, l2_context, refs, dependencies, batches); `--lookup` switches to point lookup. |
| `list [--domain <name>] [--detail] [--paths-only]` | List documents, section-level knowledge points, or plain paths. |
| `audit [--refs] [--fingerprints] [--deep] [--feedback] [--duplicates] [--secrets]` | Find broken knowledge-navigation references, unrouted memory files, and document-size warnings; `--refs` adds Ref integrity and freshness checks; `--fingerprints` validates inline `@sha256:<hex>` content fingerprints on every `## 依赖` declaration (exit code 2 when any is `CHANGED` or `BROKEN`); `--feedback` adds a read-only knowledge-health report derived from the feedback event log (sections rejected more often than used, stale-and-rejected sections, and stale sections never used); `--duplicates` reports near-duplicate sections (reported, never merged); `--secrets` reports credential-shaped values and personal data found in indexed files. |
| `eval --cases <path>` | Run retrieval regression cases against the current index and report the hit rate; a case is a JSON object with `query`, optional `domain` and `limit`, and `expect` (a list of `domain/path#heading` or `domain/path` entries); exits with code 2 when a case misses. |
| `review --domain <name> --task <task-name>` | Suggest reusable conclusions from a task record; it never edits knowledge files. |
| `impact <path>` | Show indexed chunks and likely navigation entries affected by a source path. |
| `status` | Show build provenance (git sha, dirty flag, build time), workspace and domain layout, and index freshness. `--version` prints `version+sha`. |
| `task-context --domain <name> --task <name>` | Assemble one-call context for a task: goal, resolved dependencies, loaded knowledge, batches. |
| `finish-task --domain <name> --task <name>` | Task closeout report: open batches, promotion candidates, feedback coverage. |
| `prompt --domain <name> --task <name>` | Print a prompt fragment (L0 rules, goal, dependencies, loaded knowledge, operating rules) for injecting into an agent session. |
| `mcp` | Run the stdio MCP server, the preferred agent entry point; its 14 tools mirror the whole CLI (writes via the `write` tool). |
| `session begin/end/list` | Manage agent task sessions; `route --session` records requests, `feedback --session --outcome` closes them out, `session end` reports coverage. |
| `gaps [--domain <name>]` | Summarize `needs-ref` feedback as knowledge gaps to fill. |
| `feedback --request-id <id> --chunk <ref>... --outcome <outcome>` | Record how routed candidates were used; requires the local event log. |
| `analyze [--domain <name>]` | Summarize command durations, route coverage, candidate counts, feedback outcomes, and an effectiveness conclusion from the local event log. |
| `vocab <list \| add \| remove \| stats \| export \| import>` | Manage protected entity terms and query-time synonyms; mutations rebuild the index. |
| `plan check \| plan rebind <scenario> --domain <name>` | Validate a plan's declared dependencies against current knowledge or rebind one to a new snapshot. |
| `create <memory \| task \| plan \| ref>` | Create a knowledge file from the fixed section template (`memory/<topic>.md`, `tasks/<task>/task.md` + `scripts/<task>/`, `plans/<scenario>/plan.md`, `reference/<name>.md`). |
| `update <memory \| task \| plan \| ref>` | Replace or append a section (fixed, custom, or nested; body via `--from-file`/`--stdin`, `--expected-hash` optimistic lock), edit metadata, or add/remove `## 依赖` declarations. |
| `delete <memory \| task \| plan \| ref>` | Delete a section or file; `--dry-run` (default) lists dependents, `--yes` executes, `--force` overrides pinned `@sha256` dependents. `delete task` keeps `batch.md` and `scripts/` unless `--with-batch`/`--with-scripts` is given. |
| `batch <add \| finish \| update \| append \| list \| remove>` | Maintain `tasks/<task>/batch.md`: one `## 批次 N：<标题>` block per batch with `开始时间`/`结束时间`/`步骤`/`推进结果` and append-only record lines. |

All commands accept `--json` for structured output and the global `--event-log <path|off>` option to redirect or disable the local event log. `memroute feedback --session <id> --outcome <outcome>` applies one outcome to every unfed route request in a session, which closes out a task in one step.

Managed knowledge files (`memory/`, `tasks/`, `plans/`, `reference/`) should be created, modified, dependency-edited, and deleted through `memroute create/update/delete/batch` only — not edited directly. The CLI does not currently reject out-of-band edits, so this is a caller/agent governance rule (see the `agent-domain-init` skill): direct edits skip section/dependency validation, the `--expected-hash` optimistic lock, and the automatic `index` / `plan check` hooks, and leave no event-log record.

### Index

```bash
memroute --root "$WORKSPACE_ROOT" index
memroute --root "$WORKSPACE_ROOT" index --force
```

Writes (`create`/`update`/`delete`/`batch`) rebuild automatically at the end of the command, and that rebuild is incremental when only section content moved, so a write costs a fraction of a full build. For consecutive writes pass the global `--no-index` and finish with one `index` call: N writes then cost N cheap file updates plus one incremental scan instead of N rebuilds. A full rebuild parses every source and rewrites the index, so it stays the exception (schema or dictionary change, or an explicit `--force`).

### Ranking weights

`route` fuses the recall arms with reciprocal rank fusion and then re-weights the fused candidates. Every weight that only re-orders candidates which are already close to each other is configurable per workspace:

```toml
[ranking]
rrf_k = 60                   # larger values flatten the difference between ranks
recency_half_life_days = 365  # when a section counts as stale
recency_max_boost = 0.25      # largest boost a freshly verified section gets
citation_max_boost = 0.05     # per document that declares a dependency on it
citation_max_count = 4        # how many such documents count
mention_max_boost = 0.02       # per document that mentions it in a body
mention_max_count = 5
domain_preference = 0.9       # factor for a candidate outside the owning domain

# The weight of each recall arm in the fusion.
[ranking.arm_weights]
text = 1.0         # a direct match is the evidence
exact = 0.9         # the query names an identifier
navigation = 0.9   # the navigation table points at the section
link = 0.6         # related knowledge: fewer points, still a candidate
```

The knowledge-kind order is **not** configurable: stable facts and runbooks outrank task records and plans by policy, not by preference. The context budget is filled knowledge-first, and one slot is reserved for the task layer whenever it has candidates, so a strongly linked task record can never squeeze the knowledge it points at out of the context. `route` reports the weights it used in the `ranking` field of its output, so a result can be reproduced from the workspace configuration.

### Route

In plan mode `route --limit` must be between **3** and **8**; `--lookup` is a point-lookup mode with a **1**--**64** range and skips plan policy and dependency assembly. Each arm retrieves a deeper candidate pool than the requested context (at least 64 candidates), so a section that one arm ranks just outside the visible context can still win the fused ranking; the requested `--limit` is the context budget, not the retrieval depth. `--domain` is repeatable; omit it to search all enabled domains. The query may be given as one combined string or as several separate positional terms; the terms are joined with spaces in order, so `route migrate database storage` is equivalent to `route "migrate database storage"`.

```bash
memroute --root "$WORKSPACE_ROOT" \
  route "migrate database storage" \
  --domain platform \
  --domain data \
  --intent migrate \
  --entity database-cluster \
  --environment production \
  --limit 6 \
  --risk high \
  --json
```

`--excerpt none` returns navigation-only candidates (path, heading, line range, hash) without section excerpts, which saves context tokens when the agent plans to read the cited source next.

For `--risk high`, MemRoute returns `refs` (external authority entries) in addition to `l1_context` and `l2_context`. In plan mode the output also carries `dependencies` (with `VALID` / `CHANGED` / `BROKEN` / `UNDECLARED` / `UNVERIFIED` status) and `batches`. Before acting, open the cited original systems and verify current state, permissions, and change requirements.

### List

```bash
memroute --root "$WORKSPACE_ROOT" list --domain platform --json
memroute --root "$WORKSPACE_ROOT" list --domain platform --detail --json
memroute --root "$WORKSPACE_ROOT" list --domain platform --paths-only
memroute --root "$WORKSPACE_ROOT" list --domain platform platform/memory/api-operations.md#超时排查 --json
```

### Feedback

```bash
memroute --root "$WORKSPACE_ROOT" \
  feedback --request-id <request-id> --chunk 1,l2:2,l1:1,ref:1 --outcome used --json
memroute --root "$WORKSPACE_ROOT" \
  feedback --request-id <request-id> --chunk-ids-file <path> --outcome needs-ref --json
```

`--chunk` accepts a `chunk_id`, a bare 1-based rank (l2), or `l1:N` / `l2:N` / `ref:N` (`l3:N` is a deprecated alias). Outcomes are `used`, `background`, `rejected`, `needs-ref` (alias `needs-l3`), and `blocked`; all except `blocked` require at least one candidate.

`route` prints `request_id` in the form `route_<yyMMddHHmmss>_<6 hex>` (UTC second + suffix, e.g. `route_261231161012_a1b2c3`), which sorts by time and is the value persisted in the event log. `feedback --request-id` and `batch append --request-id` accept the full id or any unambiguous prefix of at least 4 chars, with or without the `route_` prefix — like a short git hash. The output and the recorded event always echo the resolved full id; a prefix that matches several routes returns `route_request_id_ambiguous` listing them.

### Vocabulary dictionaries

Protected entity terms and query-time synonyms live in `.memroute/vocab/dictionaries.json`; mutations automatically rebuild the index when fingerprints change.

```bash
memroute --root "$WORKSPACE_ROOT" vocab add --kind entity --source "L0" api-gateway --json
memroute --root "$WORKSPACE_ROOT" vocab add --kind synonym LogCenter 日志中心 --json
memroute --root "$WORKSPACE_ROOT" vocab stats --json
memroute --root "$WORKSPACE_ROOT" vocab export ./dictionaries.json --json
memroute --root "$WORKSPACE_ROOT" vocab import ./dictionaries.json --json
```

### Plan dependencies

Scenario plans live in `<domain>/plans/<scenario>/plan.md` and declare dependencies in the `## 依赖` section as list items such as ``- `L1:memory/x.md#heading@sha256:<hex>` — purpose`` (`L1:path#heading`, `L2:path` only in tasks, `Ref:path`, or a plain path defaulting to L1). The `## 依赖` section is the only place dependency declarations are read from: it must be the unique level-two `## 依赖` section of the document (a duplicated section is treated as having no declarations), dependency-like lines elsewhere are ignored, and the section is not indexed. The declaration format is fixed: one `-` or `*` list item per dependency, optional purpose after `—`/`–`, level prefix required and limited to the levels allowed per document kind (plan rejects `L2`).

Any declaration target may carry an inline content fingerprint: `L1:memory/x.md#heading@sha256:<hex>`. The hash is `content_hash` of the resolved section body, the same value printed as `section_hash` by `memroute list --domain <ws> <ws>/<path>#<heading> --json` (or by `list --detail`; `file_hash` is the whole-file hash and must not be used here). An inline fingerprint takes precedence over the `.memroute/plan-state` snapshot: with a matching body the dependency is `VALID`, a changed body is `CHANGED`, and an unresolvable target is `BROKEN`. `audit --fingerprints` validates inline fingerprints on `## 依赖` declarations in every domain document and exits with code 2 when any is `CHANGED` or `BROKEN`.

```bash
memroute --root "$WORKSPACE_ROOT" plan check --domain platform migrate-db --json
memroute --root "$WORKSPACE_ROOT" \
  plan rebind --domain platform migrate-db --dep 2 --to "L1:memory/api-operations.md#超时排查" --reason "anchor moved" --json
```

Snapshots are stored in `.memroute/plan-state/<domain>/<scenario>.json`. A dependency with a matching snapshot is `VALID`; after the source changes it becomes `CHANGED` until `plan rebind` refreshes it. `plan check` exits with code 2 when any dependency is `CHANGED` or `BROKEN`.

### Audit, review, impact, and analyze

```bash
memroute --root "$WORKSPACE_ROOT" audit --json
memroute --root "$WORKSPACE_ROOT" audit --refs --deep --json
memroute --root "$WORKSPACE_ROOT" audit --fingerprints --json
memroute --root "$WORKSPACE_ROOT" audit --feedback --json
memroute --root "$WORKSPACE_ROOT" audit --duplicates --json
memroute --root "$WORKSPACE_ROOT" audit --secrets --json

memroute --root "$WORKSPACE_ROOT" \
  review --domain platform --task investigate-timeout --json

memroute --root "$WORKSPACE_ROOT" \
  impact platform/memory/api-operations.md --json

memroute --root "$WORKSPACE_ROOT" analyze --json
memroute --root "$WORKSPACE_ROOT" analyze --domain platform --json
```

`analyze` reads the local event log only and emits `data_quality`, `metrics`, and `conclusion`. Focus on `data_quality.malformed_line_count`, `feedback_route_coverage_percent`, `used_candidate_rate_among_judged_percent`, and `conclusion`. When the conclusion is `insufficient_data`, `early_signal`, `insufficient_discrimination`, or `needs_attention`, keep recording `background`, `rejected`, or `needs-ref` feedback and fix log integrity or high-risk Ref coverage before treating the result as effective.

## MCP server (preferred entry point)

`memroute mcp` runs a stdio MCP (Model Context Protocol) server and is the **preferred way to use memroute**: the agent calls tools instead of assembling shell commands. The framework starts it once as a long-lived child process and speaks newline-delimited JSON-RPC 2.0 with it; it is not a system daemon and exposes no network port. Every tool call is dispatched to a `memroute --json <subcommand>` subprocess, so the tool surface and the CLI stay the single source of truth.

The surface mirrors the whole CLI in 14 tools:

| Group | Tools |
|---|---|
| Retrieval and context | `route`, `list`, `status`, `task-context`, `finish-task`, `prompt` |
| Feedback and governance | `feedback`, `audit`, `analyze`, `review`, `impact`, `gaps`, `eval` |
| Writes | `write` — one entry point whose `op` selects `create`, `update`, `delete`, `batch`, `index`, `init`, `vocab`, `plan`, `session`; all other properties apply per op. `init` takes only `domain`: first use scaffolds the server's workspace, later calls register one more domain |

`write` keeps the CLI's governance: `update --replace` requires `expected_hash`, and `delete` requires an explicit `dry_run` (preview dependents) or `yes` (execute). The `write` tool's `inputSchema` carries `if`/`then` branches naming what each `op` — and each action of `batch`, `vocab`, `plan` and `session` — accepts — generated from the same contract that validates calls — so `tools/list` is enough to compose a valid call without probing. Each op, and each action of `batch`/`vocab`/`plan`/`session`, accepts only its own properties; a foreign property is rejected with the accepted list so the call is fixed in one step. When `op` is absent, `action` may name the op (`action: "create"|"update"|"delete"|"batch"|"index"|"vocab"|"plan"|"session"`); batch sub-commands (`add`/`finish`/`append`/...) need an explicit `op: "batch"`, and a bare `action: "append"` fails with that instruction. `section_hash` (one section body) is the value `update --replace` takes as `expected_hash`; `file_hash` (whole file) must not be used for that. Successful responses carry a one-line `content` summary followed by a readable rendering of the payload, so agents whose client only surfaces `content` can read results directly; programmatic callers keep complete JSON in `structuredContent`. Set `MEMROUTE_MCP_CONTENT=summary` to restore the compact one-line `content`.

For the shortest valid call sequence (route -> targeted list -> write -> feedback), the per-op property table, the index-cost rules (`no_index`, batch index deferral) and the event-log repair flow, see AGENTS.md "Agent Playbook (MCP)".

### Registering with an agent framework

Install the CLI first (`cargo install --path "$MEMROUTE_REPOSITORY"`), then register the `memroute` binary as an MCP server in the framework's MCP configuration:

```json
{
  "mcpServers": {
    "memroute": {
      "command": "memroute",
      "args": ["--root", "<workspace-root>", "mcp"]
    }
  }
}
```

- `command` must resolve to the installed binary; frameworks that spawn stdio servers without a shell usually need an absolute path or a supported `PATH` lookup.
- `--root` is a global option and must precede `mcp`; it is forwarded to every tool call so the server always targets the intended workspace. When `--root` is omitted (e.g. `args: ["mcp"]` with the framework's working directory set to the workspace root or any subdirectory below it), the workspace is discovered from the nearest `memroute.toml` ancestor of the server's working directory.
- When neither an explicit `--root` nor a discoverable `memroute.toml` exists, the server initializes the per-user default workspace at `~/.mem` (so the generated index lives at `~/.mem/.memroute/index`). The event log goes to `~/.mem/.memroute/events.jsonl`. Override the directory with `MEMROUTE_DEFAULT_WORKSPACE=<path>`; disable the fallback with `MEMROUTE_NO_DEFAULT_WORKSPACE=1` to restore the fail-fast behavior. The chosen directory is reported to the client in the `initialize` result (`workspace.notice`), printed once to stderr, and included in the first tool response's `notes` so the agent can tell the user. To use another directory later, run `memroute init --root <dir>` (or restart the server with `--root <dir>`).
- After saving the configuration, reload or restart the agent framework; the server connects automatically and its tools appear in the agent's tool list.

### Relationship to the CLI and the Skill

The CLI remains the scriptable, automation-friendly entry point; the MCP tools are the same commands with schema-constrained parameters and structured diagnostics, so there is nothing to keep in sync by hand. The Skill remains the governance layer for *when* and *how* to use the tools (task start, high-risk verification, the feedback contract, and task closeout); see [Agent Skill](#agent-skill).

`feedback` requires the local event log. Keep event logging enabled (the default `.memroute/events.jsonl`) so route `request_id` values can be fed back; starting the server with `--event-log off` disables feedback.

## Agent Skill

The portable workspace-initialization Skill is located at:

```text
skills/agent-domain-init/SKILL.md
```

Load or register that directory in an Agent-Skill-compatible environment. The Skill defines:

- the L0/L1/L2/Ref context model;
- workspace, domain, and task directory conventions;
- a minimal `memroute.toml` template;
- task-start, high-risk verification, audit, impact, and review workflows;
- the requirement that commands invoke this checked-out repository through `Cargo.toml`, rather than relying on a machine-specific installation path.

The Skill can be used as the governance layer for a workspace while the `memroute` binary supplies local retrieval. The two complement each other: the MCP server ([MCP server](#mcp-server-preferred-entry-point)) is the recommended execution entry point for tool calls, while the Skill teaches the workflows and judgment rules that tool schemas cannot express.

## Release artifacts

Pushing a `release-<version>` tag (the suffix must equal `version` in `Cargo.toml`) runs `.github/workflows/release.yml`: `fmt` + `test` + `clippy -D warnings` gate, then release builds for Linux x86_64, macOS (Intel and Apple Silicon) and Windows x86_64, published as a GitHub Release.

Each archive `memroute-<version>-<target>.tar.gz` (or `.zip` on Windows) contains:

- `memroute` / `memroute.exe` (release build, stripped on Unix);
- `README.md`;
- `VERSION.txt` (`memroute --version` output: version, git sha, dirty flag);
- `LICENSE-MIT` and `LICENSE-APACHE`;
- `skills/agent-domain-init/SKILL.md` and `skills/agent-domain-init/templates/AGENTS.md.tmpl` — register the skill directory in an agent environment, or copy the template when creating a workspace.

The release root also carries `SHA256SUMS` for every archive. Source, `.memroute/`, and `policy_kernel/` stay in the repository (the library is statically linked into the binary).

## Safety and privacy

MemRoute is designed to keep retrieval local, but the indexed source content remains the responsibility of the workspace owner.

- Do not place credentials, tokens, cookies, private keys, personal data, full sensitive request bodies, or private endpoints in indexed files.
- Do not commit `.memroute/`, real task records, or an organization's `memroute.toml` and knowledge data to this public repository.
- Treat index output as a pointer to evidence, not as authoritative content.
- For production changes, permission changes, deletion, migration, or data-consistency work, use `--risk high` and verify the original Ref authority before making changes.

## Development

Run the verification suite from the repository root:

```bash
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
```

Before publishing changes, also inspect the tracked files for machine-specific paths and sensitive information. Repository-specific rules are maintained in [`AGENTS.md`](AGENTS.md).

## License

MemRoute is dual-licensed under **MIT OR Apache-2.0**, as declared in [`Cargo.toml`](Cargo.toml).
