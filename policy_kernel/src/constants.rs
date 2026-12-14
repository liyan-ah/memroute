//! Shared policy constants.
//!
//! These values were originally written as literals at several call sites.
//! Keeping them here lets indexing, querying, and analytics share one
//! definition so the rules cannot drift apart.

/// Minimum n-gram length used by the CJK tokenizer and query expansion.
pub const NGRAM_MIN: usize = 2;
/// Maximum n-gram length used by the CJK tokenizer and query expansion.
pub const NGRAM_MAX: usize = 4;
/// Whether n-grams are prefix-padded. `memroute` never pads.
pub const NGRAM_PREFIX_PAD: bool = false;

/// Characters stripped from query text before parsing.
pub const QUERY_RESERVED_CHARS: &[char] = &[':', '(', ')', '[', ']', '{', '}', '"', '^', '~', '*'];

/// First candidate rank is one-based.
pub const RANK_BASE: usize = 1;

/// Directory that holds long-lived reusable knowledge.
pub const MEMORY_DIR: &str = "memory";
/// Directory prefix that holds task records.
pub const MEMORY_PREFIX: &str = "memory/";
/// Directory that holds task records.
pub const TASKS_DIR: &str = "tasks";
/// Directory prefix that holds task records.
pub const TASKS_PREFIX: &str = "tasks/";
/// Governance file of a workspace.
pub const AGENTS_FILE: &str = "AGENTS.md";

/// Knowledge-navigation route kind.
pub const KIND_ROUTE: &str = "route";
/// Confirmed stable knowledge kind.
pub const KIND_STABLE_FACT: &str = "stable_fact";
/// Operational runbook kind.
pub const KIND_RUNBOOK: &str = "runbook";
/// Task experience kind.
pub const KIND_TASK_EXPERIENCE: &str = "task_experience";
/// External authority kind.
pub const KIND_EXTERNAL_AUTHORITY: &str = "external_authority";
