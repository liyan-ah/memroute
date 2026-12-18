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
    about = "A portable local Tantivy knowledge router for agent workspaces"
)]
pub(crate) struct Cli {
    /// Workspace collection root containing memroute.toml and named workspaces.
    #[arg(long, global = true)]
    pub(crate) root: Option<PathBuf>,

    /// Local JSONL event log; `off` disables logging. Relative paths resolve from the
    /// collection root. Feedback is unavailable when logging is disabled.
    #[arg(
        long,
        global = true,
        value_name = "PATH|off",
        conflicts_with = "no_event_log"
    )]
    pub(crate) event_log: Option<String>,

    /// Deprecated: use `--event-log off` instead.
    #[arg(long, global = true, hide = true)]
    pub(crate) no_event_log: bool,

    /// Produce JSON for agents and other callers.
    #[arg(long, global = true)]
    pub(crate) json: bool,

    #[command(subcommand)]
    pub(crate) command: Command,
}

#[derive(Subcommand, Debug)]
pub(crate) enum Command {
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
    /// Record how an agent or caller used the candidates from a prior route request.
    Feedback(FeedbackArgs),
    /// Analyze local execution records and report retrieval effectiveness metrics.
    Analyze(AnalyzeArgs),
    /// Maintain the entity and synonym dictionaries used by the indexer and queries.
    Vocab(VocabArgs),
    /// Check or update plan dependencies against current knowledge states.
    Plan(PlanArgs),
}

#[derive(Args, Clone, Copy, Debug)]
pub(crate) struct IndexArgs {
    /// Rebuild even when source hashes and dictionary fingerprints match the manifest.
    #[arg(long)]
    pub(crate) force: bool,
}

#[derive(Args, Debug)]
pub(crate) struct RouteArgs {
    /// Natural-language task statement or compact task title.
    pub(crate) query: String,

    /// Owning workspace (first) plus optional included workspaces; omit for all.
    #[arg(long)]
    pub(crate) workspace: Vec<String>,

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

    /// Maximum context chunks (plan mode policy: 3..=8; lookup mode: 1..=64).
    #[arg(long, default_value_t = 6)]
    pub(crate) limit: usize,

    /// Opaque, non-sensitive identifier used only to group local route metrics.
    #[arg(long)]
    pub(crate) task_id: Option<String>,
}

#[derive(Args, Debug)]
pub(crate) struct ListArgs {
    /// Target knowledge point: `<workspace>/<path>#<heading>` or `<path>#<heading>`.
    pub(crate) target: Option<String>,

    /// Workspace declared in memroute.toml.
    #[arg(long)]
    pub(crate) workspace: String,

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

#[derive(Args, Debug)]
pub(crate) struct AuditArgs {
    /// Focus on reference (Ref) integrity and freshness checks.
    #[arg(long)]
    pub(crate) refs: bool,

    /// Also probe external targets. Network probing is limited; unreachable
    /// targets are reported as UNVERIFIED, never failed.
    #[arg(long)]
    pub(crate) deep: bool,
}

#[derive(Args, Debug)]
pub(crate) struct ReviewArgs {
    /// Workspace containing the task.
    #[arg(long)]
    pub(crate) workspace: String,

    /// Task name, relative to tasks/.
    #[arg(long)]
    pub(crate) task: String,
}

#[derive(Args, Debug)]
pub(crate) struct ImpactArgs {
    /// Relative source path, optionally prefixed with `<workspace>/`.
    pub(crate) path: String,
}

#[derive(Args, Debug)]
pub(crate) struct FeedbackArgs {
    /// Identifier returned by a prior `route` invocation.
    #[arg(long)]
    pub(crate) request_id: String,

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
    /// Limit metrics to one workspace declared in memroute.toml.
    #[arg(long)]
    pub(crate) workspace: Option<String>,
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
        /// Workspace whose sources are scanned for usage.
        #[arg(long)]
        workspace: Option<String>,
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
        #[arg(long)]
        workspace: String,
    },
    /// Rebind a plan dependency to the current state or a new target.
    Rebind {
        scenario: String,
        #[arg(long)]
        workspace: String,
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
