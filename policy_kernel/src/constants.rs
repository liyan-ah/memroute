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
/// Plan capability kind (derived from stable knowledge and external references).
pub const KIND_PLAN: &str = "plan";
/// Directory prefix that holds plan capabilities.
pub const PLANS_DIR: &str = "plans";
/// Directory prefix that holds plan capabilities.
pub const PLANS_PREFIX: &str = "plans/";
/// Directory that holds external reference registries (Ref layer).
pub const REFERENCE_DIR: &str = "reference";
/// Directory prefix that holds external reference registries (Ref layer).
pub const REFERENCE_PREFIX: &str = "reference/";
/// Task experience kind.
pub const KIND_TASK_EXPERIENCE: &str = "task_experience";
/// External authority kind.
pub const KIND_EXTERNAL_AUTHORITY: &str = "external_authority";

/// Section that declares a document's knowledge dependencies.
pub const DEPENDENCY_SECTION: &str = "依赖";
/// Section that records a task's batch progress.
pub const BATCH_SECTION_PREFIX: &str = "批次";
/// Per-task batch/progress file name inside `tasks/<task>/`.
pub const BATCH_FILE: &str = "batch.md";
/// Per-task description file name inside `tasks/<task>/`.
pub const TASK_FILE: &str = "task.md";
/// Per-scenario plan file name inside `plans/<scenario>/`.
pub const PLAN_FILE: &str = "plan.md";
/// Section holding append-only knowledge usage records.
pub const LOADED_KNOWLEDGE_SECTION: &str = "已加载知识";

/// Fixed second-level sections per knowledge file type.
pub const MEMORY_STABLE_FACT_SECTIONS: &[&str] = &["事实", "约束", "依据", "决策记录", "关联"];
/// Fixed sections of a `runbook` memory file.
pub const MEMORY_RUNBOOK_SECTIONS: &[&str] = &[
    "适用场景",
    "前置条件",
    "操作步骤",
    "验证/验收",
    "回滚",
    "依据",
];
/// Fixed sections of a task description file.
pub const TASK_SECTIONS: &[&str] = &[DEPENDENCY_SECTION, "目标", "任务拆解", "已加载知识"];
/// Fixed sections of a plan file.
pub const PLAN_SECTIONS: &[&str] = &[
    DEPENDENCY_SECTION,
    "目标",
    "前置条件",
    "步骤",
    "验收标准",
    "回滚/止损",
    "风险与授权边界",
    "Ref 复核记录",
];
/// Fixed sections of a reference registry file.
pub const REFERENCE_SECTIONS: &[&str] = &["定位", "核验项", "入口与负责人"];

/// Sections whose body may only be appended to, never replaced.
pub const APPEND_ONLY_SECTIONS: &[&str] = &["决策记录", "已加载知识", "Ref 复核记录"];
