use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use policy_kernel::constants::{
    KIND_EXTERNAL_AUTHORITY, KIND_PLAN, KIND_ROUTE, KIND_RUNBOOK, KIND_STABLE_FACT,
    KIND_TASK_EXPERIENCE,
};
use serde::{Deserialize, Serialize};

#[derive(Parser, Debug)]
#[command(
    name = "memroute",
    version,
    long_version = concat!(
        env!("CARGO_PKG_VERSION"),
        "+",
        env!("MEMROUTE_GIT_SHA"),
        env!("MEMROUTE_VERSION_SUFFIX")
    ),
    about = "A portable local Tantivy knowledge router for agent workspaces"
)]
pub(crate) struct Cli {
    /// Workspace root containing memroute.toml and named domains.
    /// When omitted, the nearest memroute.toml is discovered upward from the
    /// current directory.
    #[arg(long, global = true)]
    pub(crate) root: Option<PathBuf>,

    /// Local JSONL event log; `off` disables logging. Relative paths resolve from the
    /// workspace root. Feedback is unavailable when logging is disabled.
    #[arg(long, value_name = "PATH|off")]
    pub(crate) event_log: Option<String>,

    /// Produce JSON for agents and other callers.
    #[arg(long, global = true)]
    pub(crate) json: bool,

    /// Skip index rebuild after write commands; run `memroute index` once afterwards.
    #[arg(long, global = true)]
    pub(crate) no_index: bool,

    #[command(subcommand)]
    pub(crate) command: Command,
}

/// Target domain. Empty (the default) infers the enabled domain from the
/// process working directory; callers outside every domain (for example the
/// MCP server) must pass an explicit name.
#[derive(Args, Debug, Clone)]
pub(crate) struct DomainArg {
    #[arg(long, default_value = "")]
    pub(crate) domain: String,
}

impl DomainArg {
    pub(crate) fn name(&self) -> &str {
        &self.domain
    }
}

/// Task name (the directory under `tasks/`).
#[derive(Args, Debug, Clone)]
pub(crate) struct TaskArg {
    #[arg(long)]
    pub(crate) task: String,
}

impl TaskArg {
    pub(crate) fn name(&self) -> &str {
        &self.task
    }
}

#[derive(Subcommand, Debug)]
pub(crate) enum Command {
    /// Initialize a workspace (`memroute.toml`, domain directories, AGENTS.md
    /// skeleton, initial index), or add a domain to an existing workspace.
    Init(InitArgs),
    /// Build a fresh local index from the configured index patterns (read-only).
    Index(IndexArgs),
    /// Retrieve knowledge: plan mode assembles L1/L2/Ref context and dependency
    /// status; `--lookup` performs a raw point lookup without plan policy.
    Route(RouteArgs),
    /// List documents or resolve one knowledge point's location, metadata, and
    /// content fingerprint. Enumerates when no target is given.
    List(ListArgs),
    /// Library-level governance: navigation references, coverage, freshness, and
    /// reference checks.
    Audit(AuditArgs),
    /// Review a task record for candidate knowledge promotion; never changes files.
    Review(ReviewArgs),
    /// Show index documents affected by a source path, plus dependent plans/tasks.
    Impact(ImpactArgs),
    /// Show build provenance, workspace layout, and index freshness.
    Status(StatusArgs),
    /// Assemble one-call context for a task (goal, dependencies, batches).
    TaskContext(TaskContextArgs),
    /// Report task closeout: batches, promotion candidates, feedback coverage.
    FinishTask(FinishTaskArgs),
    /// Print a prompt fragment for injecting into an agent session.
    Prompt(PromptArgs),
    /// Run a stdio MCP server so agent frameworks can call memroute as tools.
    Mcp(McpArgs),
    /// Manage agent task sessions (begin/end/list).
    Session(SessionArgs),
    /// Summarize `needs-ref` feedback as knowledge gaps.
    Gaps(GapsArgs),
    /// Record how an agent or caller used the candidates from a prior route request.
    Feedback(FeedbackArgs),
    /// Run retrieval regression cases against the current index.
    Eval(EvalArgs),
    /// Analyze local execution records and report retrieval effectiveness metrics.
    Analyze(AnalyzeArgs),
    /// Maintain the entity and synonym dictionaries used by the indexer and queries.
    Vocab(VocabArgs),
    /// Check or update plan dependencies against current knowledge states.
    Plan(PlanArgs),
    /// Create a knowledge item from the fixed section template.
    Create(CreateArgs),
    /// Update a section (fixed, custom, or nested), append-only section, or dependency of a knowledge item.
    Update(UpdateArgs),
    /// Delete a knowledge item, or any section (fixed, custom, or nested), after showing its dependents.
    Delete(DeleteArgs),
    /// Maintain per-task batch progress in `tasks/<task>/batch.md`.
    Batch(BatchArgs),
}

#[derive(Args, Debug)]
pub(crate) struct CreateArgs {
    #[command(subcommand)]
    pub(crate) command: CreateCommand,
}

#[derive(Subcommand, Debug)]
pub(crate) enum CreateCommand {
    /// Create `memory/<topic>.md` (kind `stable_fact` or `runbook`).
    Memory {
        #[arg(long, default_value = "")]
        domain: String,
        #[arg(long)]
        topic: String,
        /// Memory kind: `stable_fact` or `runbook`.
        #[arg(long, value_enum)]
        kind: MemoryKindArg,
        #[arg(long, allow_hyphen_values = true)]
        title: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        scope: Option<String>,
        /// Date `YYYY-MM-DD` recorded as `最近核验时间`.
        #[arg(long)]
        verified_at: Option<String>,
        /// Authority URL (repeatable); recorded as `权威来源`.
        #[arg(long = "source")]
        sources: Vec<String>,
        /// Required provenance, e.g. `tasks/<task>/task.md#章节` of the confirmed
        /// review candidate. Plain free text (e.g. a session-confirmed code
        /// review) is accepted when no task record exists.
        #[arg(long)]
        review_source: String,
        #[arg(long)]
        canonical: Option<String>,
    },
    /// Create `tasks/<task>/task.md`, `scripts/<task>/`, and optionally `batch.md`.
    Task {
        #[arg(long, default_value = "")]
        domain: String,
        #[arg(long)]
        task: String,
        #[arg(long, allow_hyphen_values = true)]
        title: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        scope: Option<String>,
        #[arg(long)]
        verified_at: Option<String>,
        /// Authority URL (repeatable).
        #[arg(long = "source")]
        sources: Vec<String>,
        /// Initial `## 目标` body (values may start with `-`).
        #[arg(long, allow_hyphen_values = true)]
        goal: Option<String>,
        /// Risk level recorded in the header.
        #[arg(long, value_enum)]
        risk: Option<Risk>,
        /// Also create `batch.md` with `状态总览` and start the first batch.
        #[arg(long)]
        with_batch: bool,
    },
    /// Create `plans/<scenario>/plan.md`.
    Plan {
        #[arg(long, default_value = "")]
        domain: String,
        #[arg(long)]
        scenario: String,
        #[arg(long, allow_hyphen_values = true)]
        title: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        scope: Option<String>,
        #[arg(long)]
        verified_at: Option<String>,
        #[arg(long = "source")]
        sources: Vec<String>,
        #[arg(long, allow_hyphen_values = true)]
        goal: Option<String>,
    },
    /// Create `reference/<name>.md` and refresh the index.
    Ref {
        #[arg(long, default_value = "")]
        domain: String,
        #[arg(long = "ref", value_name = "REF_NAME")]
        name: String,
        #[arg(long, allow_hyphen_values = true)]
        title: String,
        /// Address of the external system (URL, path, or system identifier).
        #[arg(long)]
        location: String,
        #[arg(long)]
        verified_at: Option<String>,
        /// `核验项` entry (repeatable).
        #[arg(long = "check-item")]
        check_items: Vec<String>,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        canonical: Option<String>,
    },
}

#[derive(Args, Debug)]
pub(crate) struct UpdateArgs {
    #[command(subcommand)]
    pub(crate) command: UpdateCommand,
}

#[derive(Subcommand, Debug)]
pub(crate) enum UpdateCommand {
    /// Update `memory/<topic>.md` sections or metadata header.
    Memory {
        #[arg(long, default_value = "")]
        domain: String,
        #[arg(long)]
        topic: String,
        #[command(flatten)]
        section: SectionUpdateArgs,
        #[arg(long, allow_hyphen_values = true)]
        title: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        scope: Option<String>,
        #[arg(long)]
        verified_at: Option<String>,
        #[arg(long = "source")]
        sources: Vec<String>,
        #[arg(long)]
        canonical: Option<String>,
    },
    /// Update `tasks/<task>/task.md` sections or dependency declarations.
    Task {
        #[arg(long, default_value = "")]
        domain: String,
        #[arg(long)]
        task: String,
        #[command(flatten)]
        section: SectionUpdateArgs,
        #[command(flatten)]
        dep: DependencyUpdateArgs,
        /// Append one line to `## 已加载知识` (append-only; repeatable; values may start with `-`).
        #[arg(long = "append-knowledge", allow_hyphen_values = true)]
        append_knowledge: Vec<String>,
        #[arg(long, allow_hyphen_values = true)]
        title: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        scope: Option<String>,
        #[arg(long)]
        verified_at: Option<String>,
        #[arg(long = "source")]
        sources: Vec<String>,
        #[arg(long)]
        canonical: Option<String>,
    },
    /// Update `plans/<scenario>/plan.md` sections or dependency declarations.
    Plan {
        #[arg(long, default_value = "")]
        domain: String,
        #[arg(long)]
        scenario: String,
        #[command(flatten)]
        section: SectionUpdateArgs,
        #[command(flatten)]
        dep: DependencyUpdateArgs,
        #[arg(long, allow_hyphen_values = true)]
        title: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        scope: Option<String>,
        #[arg(long)]
        verified_at: Option<String>,
        #[arg(long = "source")]
        sources: Vec<String>,
        #[arg(long)]
        canonical: Option<String>,
    },
    /// Update `reference/<name>.md` sections, metadata, or verification date.
    Ref {
        #[arg(long, default_value = "")]
        domain: String,
        #[arg(long = "ref", value_name = "REF_NAME")]
        name: String,
        #[command(flatten)]
        section: SectionUpdateArgs,
        /// Replace the `- 地址：` line in `## 定位`.
        #[arg(long, allow_hyphen_values = true)]
        location: Option<String>,
        /// Append one `核验项` list item (repeatable; values may start with `-`).
        #[arg(long = "check-item", allow_hyphen_values = true)]
        check_items: Vec<String>,
        #[arg(long, allow_hyphen_values = true)]
        title: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        scope: Option<String>,
        #[arg(long)]
        verified_at: Option<String>,
        #[arg(long = "source")]
        sources: Vec<String>,
        #[arg(long)]
        canonical: Option<String>,
    },
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Args, Clone, Debug, Default)]
pub(crate) struct SectionUpdateArgs {
    /// Section title: a fixed template section or any existing custom/nested heading.
    #[arg(long)]
    pub(crate) section: Option<String>,
    /// Replace the section body with the supplied text (fixed or custom; body
    /// must not include the heading line; requires `--expected-hash`).
    #[arg(long, conflicts_with = "append")]
    pub(crate) replace: bool,
    /// Append the supplied text to the section body (only for append-only sections).
    #[arg(long, conflicts_with = "replace")]
    pub(crate) append: bool,
    /// Create a new second-level section with the supplied body when absent.
    #[arg(long)]
    pub(crate) create_section: bool,
    /// Optimistic lock: `content_hash` of the section body currently on disk.
    #[arg(long)]
    pub(crate) expected_hash: Option<String>,
    /// Read the body text from this file.
    #[arg(long, value_name = "PATH", conflicts_with = "stdin")]
    pub(crate) from_file: Option<PathBuf>,
    /// Read the body text from standard input.
    #[arg(long, conflicts_with = "from_file")]
    pub(crate) stdin: bool,
}

#[derive(Args, Clone, Debug, Default)]
pub(crate) struct DependencyUpdateArgs {
    /// Dependency to add under `## 依赖`.
    #[arg(long)]
    pub(crate) add_dep: Vec<String>,
    /// Dependency target to remove from `## 依赖`.
    #[arg(long)]
    pub(crate) remove_dep: Vec<String>,
    /// Purpose text recorded after `—` on added dependency lines; repeat to
    /// pair with each `--add-dep` by position (one value applies to all).
    #[arg(long, allow_hyphen_values = true)]
    pub(crate) purpose: Vec<String>,
    /// Pin the added dependency lines with the current `@sha256:<hex>` of the target section.
    #[arg(long)]
    pub(crate) pin: bool,
}

#[derive(Args, Debug)]
pub(crate) struct DeleteArgs {
    #[command(subcommand)]
    pub(crate) command: DeleteCommand,
}

#[derive(Subcommand, Debug)]
pub(crate) enum DeleteCommand {
    /// Delete `memory/<topic>.md` or any of its sections (fixed, custom, or nested).
    Memory {
        #[arg(long, default_value = "")]
        domain: String,
        #[arg(long)]
        topic: String,
        #[arg(long)]
        section: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        yes: bool,
        /// Proceed although `@sha256` fingerprints reference the target.
        #[arg(long)]
        force: bool,
    },
    /// Delete `tasks/<task>/task.md`; `batch.md` and `scripts/` need explicit flags.
    Task {
        #[arg(long, default_value = "")]
        domain: String,
        #[arg(long)]
        task: String,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        force: bool,
        /// Also delete `tasks/<task>/batch.md`.
        #[arg(long)]
        with_batch: bool,
        /// Also delete `scripts/<task>/`.
        #[arg(long)]
        with_scripts: bool,
    },
    /// Delete `plans/<scenario>/plan.md` and its plan-state snapshot.
    Plan {
        #[arg(long, default_value = "")]
        domain: String,
        #[arg(long)]
        scenario: String,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        force: bool,
    },
    /// Delete `reference/<name>.md`.
    Ref {
        #[arg(long, default_value = "")]
        domain: String,
        #[arg(long = "ref", value_name = "REF_NAME")]
        name: String,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        force: bool,
    },
}

#[derive(Args, Debug)]
pub(crate) struct BatchArgs {
    #[command(subcommand)]
    pub(crate) command: BatchCommand,
}

#[derive(Subcommand, Debug)]
pub(crate) enum BatchCommand {
    /// Start a new batch in `tasks/<task>/batch.md` (creates the file if needed).
    Add(BatchAddArgs),
    /// Close a batch: set `结束时间` and `推进结果`.
    Finish(BatchFinishArgs),
    /// Update a batch's `步骤` or `推进结果`.
    Update(BatchUpdateArgs),
    /// Append a record line to a batch.
    Append(BatchAppendArgs),
    /// List batches with their fields.
    List(BatchListArgs),
    /// Remove a batch from `batch.md`.
    Remove(BatchRemoveArgs),
}

#[derive(Args, Debug)]
pub(crate) struct BatchAddArgs {
    #[command(flatten)]
    pub(crate) domain: DomainArg,
    #[command(flatten)]
    pub(crate) task: TaskArg,
    #[arg(long)]
    pub(crate) title: Option<String>,
    /// Step name or number from `task.md` (`任务拆解`).
    #[arg(long, allow_hyphen_values = true)]
    pub(crate) step: Option<String>,
    /// Start time (default: now, `YYYY-MM-DD HH:MM`).
    #[arg(long)]
    pub(crate) started: Option<String>,
}

#[derive(Args, Debug)]
pub(crate) struct BatchFinishArgs {
    #[command(flatten)]
    pub(crate) domain: DomainArg,
    #[command(flatten)]
    pub(crate) task: TaskArg,
    #[arg(long)]
    pub(crate) batch: u32,
    /// End time (default: now).
    #[arg(long)]
    pub(crate) ended: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub(crate) result: Option<String>,
}

#[derive(Args, Debug)]
pub(crate) struct BatchUpdateArgs {
    #[command(flatten)]
    pub(crate) domain: DomainArg,
    #[command(flatten)]
    pub(crate) task: TaskArg,
    #[arg(long)]
    pub(crate) batch: u32,
    #[arg(long, allow_hyphen_values = true)]
    pub(crate) step: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub(crate) result: Option<String>,
}

#[derive(Args, Debug)]
pub(crate) struct BatchAppendArgs {
    #[command(flatten)]
    pub(crate) domain: DomainArg,
    #[command(flatten)]
    pub(crate) task: TaskArg,
    #[arg(long)]
    pub(crate) batch: u32,
    #[arg(long, allow_hyphen_values = true)]
    pub(crate) note: String,
    /// Route request id whose candidates were used in this record.
    #[arg(long)]
    pub(crate) request_id: Option<String>,
    #[arg(long, value_enum)]
    pub(crate) outcome: Option<FeedbackOutcome>,
}

#[derive(Args, Debug)]
pub(crate) struct BatchListArgs {
    #[command(flatten)]
    pub(crate) domain: DomainArg,
    #[command(flatten)]
    pub(crate) task: TaskArg,
}

#[derive(Args, Debug)]
pub(crate) struct BatchRemoveArgs {
    #[command(flatten)]
    pub(crate) domain: DomainArg,
    #[command(flatten)]
    pub(crate) task: TaskArg,
    #[arg(long)]
    pub(crate) batch: u32,
    #[arg(long)]
    pub(crate) yes: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub(crate) enum MemoryKindArg {
    #[value(name = "stable_fact")]
    StableFact,
    Runbook,
}

#[derive(Args, Clone, Copy, Debug)]
pub(crate) struct IndexArgs {
    /// Rebuild even when source hashes and dictionary fingerprints match the manifest.
    #[arg(long)]
    pub(crate) force: bool,
}

#[derive(Args, Debug)]
pub(crate) struct RouteArgs {
    /// One or more natural-language query terms; they are joined with spaces in
    /// order and treated as a single query. Supply them as separate positional
    /// arguments or as one combined string.
    #[arg(required = true, num_args = 1..)]
    pub(crate) query: Vec<String>,

    /// Owning domain (first) plus optional included domains; omit for all.
    #[arg(long)]
    pub(crate) domain: Vec<String>,

    /// Task action, such as create, investigate, migrate, validate, or retire.
    #[arg(long)]
    pub(crate) intent: Option<String>,

    /// Exact entities. May be supplied more than once.
    #[arg(long = "entity")]
    pub(crate) entities: Vec<String>,

    /// Environment, cluster, namespace, or region.
    #[arg(long)]
    pub(crate) environment: Option<String>,

    /// Risk level. High risk returns Ref (external authority) entries.
    #[arg(long, value_enum, default_value_t = Risk::Normal)]
    pub(crate) risk: Risk,

    /// Point-lookup mode: skip plan policy and dependency assembly.
    #[arg(long)]
    pub(crate) lookup: bool,

    /// Associate this route with an open session (`session begin`).
    #[arg(long)]
    pub(crate) session: Option<String>,

    /// Include section excerpts; `none` returns navigation-only candidates
    /// (path, heading, lines) to save context tokens.
    #[arg(long, value_enum, default_value_t = ExcerptMode::Full)]
    pub(crate) excerpt: ExcerptMode,

    /// Maximum context chunks (plan mode policy: 3..=8; lookup mode: 1..=64).
    #[arg(long, default_value_t = 6)]
    pub(crate) limit: usize,

    /// Opaque, non-sensitive identifier used only to group local route metrics.
    #[arg(long)]
    pub(crate) task_id: Option<String>,
}

#[derive(Args, Debug)]
pub(crate) struct ListArgs {
    /// Target knowledge point: `<domain>/<path>#<heading>` or `<path>#<heading>`.
    pub(crate) target: Option<String>,

    /// Domain declared in memroute.toml.
    #[command(flatten)]
    pub(crate) domain: DomainArg,

    /// Limit results to selected content kinds. May be supplied more than once.
    #[arg(long = "kind", value_enum)]
    pub(crate) kinds: Vec<KindArg>,

    /// Filter by keyword text (dictionary- and synonym-aware).
    #[arg(long)]
    pub(crate) keyword: Option<String>,

    /// Maximum documents (or sections with --detail) to return.
    #[arg(long, default_value_t = 50)]
    pub(crate) limit: usize,

    /// Emit section-level location, metadata, and content fingerprint.
    #[arg(long, conflicts_with = "paths_only")]
    pub(crate) detail: bool,

    /// Emit only paths (plain lines, no JSON).
    #[arg(long)]
    pub(crate) paths_only: bool,
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Args, Debug)]
pub(crate) struct AuditArgs {
    /// Focus on reference (Ref) integrity and freshness checks.
    #[arg(long)]
    pub(crate) refs: bool,

    /// Validate inline content fingerprints (`@sha256:<hex>`) declared in
    /// `## 依赖` sections of every domain document.
    #[arg(long)]
    pub(crate) fingerprints: bool,

    /// Also probe external targets. Network probing is limited; unreachable
    /// targets are reported as UNVERIFIED, never failed.
    #[arg(long)]
    pub(crate) deep: bool,

    /// Report knowledge health derived from the local feedback event log:
    /// sections rejected more often than used, sections that are both stale
    /// and rejected, and stale sections never used by any route. Read-only.
    #[arg(long)]
    pub(crate) feedback: bool,

    /// Report credential-shaped values and personal data found in indexed
    /// knowledge files. Read-only.
    #[arg(long)]
    pub(crate) secrets: bool,

    /// Report near-duplicate sections: pairs of indexed sections that state
    /// the same content. Read-only; nothing is merged.
    #[arg(long)]
    pub(crate) duplicates: bool,
}

#[derive(Args, Debug)]
pub(crate) struct EvalArgs {
    /// JSON file with the retrieval cases to run.
    #[arg(long, value_name = "PATH")]
    pub(crate) cases: PathBuf,
}

#[derive(Args, Debug)]
pub(crate) struct StatusArgs {}

#[derive(Args, Debug)]
pub(crate) struct TaskContextArgs {
    #[command(flatten)]
    pub(crate) domain: DomainArg,
    #[command(flatten)]
    pub(crate) task: TaskArg,
}

#[derive(Args, Debug)]
pub(crate) struct FinishTaskArgs {
    #[command(flatten)]
    pub(crate) domain: DomainArg,
    #[command(flatten)]
    pub(crate) task: TaskArg,
}

#[derive(Args, Debug)]
pub(crate) struct PromptArgs {
    #[command(flatten)]
    pub(crate) domain: DomainArg,
    #[command(flatten)]
    pub(crate) task: TaskArg,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct McpArgs {}

#[derive(Args, Debug, Clone)]
pub(crate) struct InitArgs {
    /// Domain to create and register; its directory takes the same name. When
    /// omitted on a fresh workspace, the directory name decides (the per-user
    /// default workspace uses `default`).
    #[arg(long)]
    pub(crate) domain: Option<String>,
}

#[derive(Args, Debug)]
pub(crate) struct SessionArgs {
    #[command(subcommand)]
    pub(crate) command: SessionCommand,
}

#[derive(Subcommand, Debug)]
pub(crate) enum SessionCommand {
    /// Open a session bound to a task.
    Begin(SessionBeginArgs),
    /// Close a session and report feedback coverage.
    End(SessionEndArgs),
    /// List sessions, newest first.
    List(SessionListArgs),
}

#[derive(Args, Debug)]
pub(crate) struct SessionBeginArgs {
    #[command(flatten)]
    pub(crate) domain: DomainArg,
    #[command(flatten)]
    pub(crate) task: TaskArg,
}

#[derive(Args, Debug)]
pub(crate) struct SessionEndArgs {
    #[arg(long)]
    pub(crate) session: String,
}

#[derive(Args, Debug)]
pub(crate) struct SessionListArgs {}

#[derive(Args, Debug)]
pub(crate) struct GapsArgs {
    /// Restrict the report to one domain.
    #[arg(long)]
    pub(crate) domain: Option<String>,
}

#[derive(Args, Debug)]
pub(crate) struct ReviewArgs {
    /// Domain containing the task.
    #[command(flatten)]
    pub(crate) domain: DomainArg,

    /// Task name, relative to tasks/.
    #[command(flatten)]
    pub(crate) task: TaskArg,
}

#[derive(Args, Debug)]
pub(crate) struct ImpactArgs {
    /// Relative source path, optionally prefixed with `<domain>/`.
    pub(crate) path: String,
}

#[derive(Args, Debug)]
pub(crate) struct FeedbackArgs {
    /// Identifier returned by a prior `route` invocation. Optional when
    /// `--session` closes out a whole session.
    #[arg(long)]
    pub(crate) request_id: Option<String>,

    /// Close out an open session by applying an outcome to all unfed routes.
    #[arg(long)]
    pub(crate) session: Option<String>,

    /// Chunk reference: a `chunk_id`, a 1-based rank (`3`), or a field rank
    /// (`l1:3`, `l2:1`, `ref:2`; `l3:` is a deprecated alias of `ref:`).
    /// May be supplied more than once.
    #[arg(long = "chunk")]
    pub(crate) chunk: Vec<String>,

    /// Read chunk references from a file (one per line; blank lines and '#'
    /// comments are ignored).
    #[arg(long = "chunk-ids-file", value_name = "PATH")]
    pub(crate) chunk_ids_file: Option<PathBuf>,

    /// How the caller used the routed candidates.
    #[arg(long, value_enum)]
    pub(crate) outcome: FeedbackOutcome,
}

#[derive(Args, Clone, Debug)]
pub(crate) struct AnalyzeArgs {
    /// Limit metrics to one domain declared in memroute.toml.
    #[arg(long)]
    pub(crate) domain: Option<String>,
    /// Rewrite the event log first, dropping malformed lines into a `.repaired`
    /// sidecar. Malformed records make every metric below unreliable, because
    /// they are excluded from the parsed event stream.
    #[arg(long)]
    pub(crate) repair_event_log: bool,
}

#[derive(Args, Debug)]
pub(crate) struct VocabArgs {
    #[command(subcommand)]
    pub(crate) command: VocabCommand,
}

#[derive(Subcommand, Debug)]
pub(crate) enum VocabCommand {
    /// List dictionary entries.
    List {
        #[arg(long, value_enum)]
        kind: Option<VocabKindArg>,
    },
    /// Add entity terms or synonym pairs. Adding entries refreshes the index.
    Add {
        #[arg(long, value_enum)]
        kind: VocabKindArg,
        /// Provenance note recorded with the entry (L0/L1 reference).
        #[arg(long)]
        source: Option<String>,
        /// Only add the synonym in the `a -> b` direction.
        #[arg(long)]
        oneway: bool,
        /// Terms: one entity term, or `a b` for a synonym pair.
        terms: Vec<String>,
    },
    /// Remove entity terms or synonym pairs. Removing entries refreshes the index.
    Remove {
        #[arg(long, value_enum)]
        kind: VocabKindArg,
        terms: Vec<String>,
    },
    /// Dictionary summary: counts, dead entries, and overlapping entity terms.
    Stats {
        /// Domain whose sources are scanned for usage.
        #[arg(long)]
        domain: Option<String>,
    },
    /// Export the dictionaries as a JSON snapshot.
    Export { path: PathBuf },
    /// Import dictionaries from a JSON snapshot (replaces current entries).
    Import { path: PathBuf },
}

#[derive(Args, Debug)]
pub(crate) struct PlanArgs {
    #[command(subcommand)]
    pub(crate) command: PlanCommand,
}

#[derive(Subcommand, Debug)]
pub(crate) enum PlanCommand {
    /// Validate a plan's declared dependencies against current knowledge.
    Check {
        scenario: String,
        #[arg(long, default_value = "")]
        domain: String,
    },
    /// Rebind a plan dependency to the current state or a new target.
    Rebind {
        scenario: String,
        #[arg(long, default_value = "")]
        domain: String,
        /// Dependency selector: exact declaration target, or 1-based index.
        #[arg(long)]
        dep: String,
        /// New dependency target when replacing the knowledge point.
        #[arg(long)]
        to: Option<String>,
        #[arg(long)]
        reason: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub(crate) enum VocabKindArg {
    Entity,
    Synonym,
}

impl VocabKindArg {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Entity => "entity",
            Self::Synonym => "synonym",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, ValueEnum)]
pub(crate) enum FeedbackOutcome {
    #[serde(rename = "used")]
    Used,
    #[serde(rename = "background")]
    Background,
    #[serde(rename = "rejected")]
    Rejected,
    #[value(name = "needs-ref", alias = "needs-l3")]
    #[serde(rename = "needs_ref", alias = "needs_l3")]
    NeedsRef,
    #[serde(rename = "blocked")]
    Blocked,
}

impl FeedbackOutcome {
    pub(crate) const fn requires_chunks(self) -> bool {
        !matches!(self, Self::Blocked)
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Used => "used",
            Self::Background => "background",
            Self::Rejected => "rejected",
            Self::NeedsRef => "needs_ref",
            Self::Blocked => "blocked",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub(crate) enum KindArg {
    Route,
    StableFact,
    Runbook,
    Plan,
    TaskExperience,
    ExternalAuthority,
}

impl KindArg {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Route => KIND_ROUTE,
            Self::StableFact => KIND_STABLE_FACT,
            Self::Runbook => KIND_RUNBOOK,
            Self::Plan => KIND_PLAN,
            Self::TaskExperience => KIND_TASK_EXPERIENCE,
            Self::ExternalAuthority => KIND_EXTERNAL_AUTHORITY,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub(crate) enum ExcerptMode {
    Full,
    None,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub(crate) enum Risk {
    Low,
    Normal,
    High,
}

impl Risk {
    pub(crate) const fn is_high(self) -> bool {
        matches!(self, Self::High)
    }
}
