//! `init`: workspace and domain scaffolding.
//!
//! `memroute init` creates the smallest usable workspace: a `memroute.toml`
//! that registers one enabled domain, the domain's knowledge directories, an
//! `AGENTS.md` skeleton, and an initial (empty) index. Pointed at an existing
//! workspace with `--domain <name>` it instead registers and scaffolds one more
//! domain, which is the supported way to grow a workspace without hand-editing
//! `memroute.toml`.
//!
//! The same scaffolding backs the MCP server: when `memroute mcp` starts and no
//! workspace can be resolved (no `--root`, no `memroute.toml` ancestor), it
//! initializes the per-user default workspace at `~/.mem` so the tool surface
//! works immediately after installation.

use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{Context, Result};
use policy_kernel::constants::{AGENTS_FILE, MEMORY_DIR, PLANS_DIR, REFERENCE_DIR, TASKS_DIR};
use serde::Serialize;

use crate::{
    cli::InitArgs,
    commands::index::maybe_rebuild_index,
    config::{CONFIG_FILE, load_config},
    error::fail,
    events::{EventLog, emit_command_invocation},
    util::print_output,
};

/// Domain used when the default workspace is initialized.
pub(crate) const DEFAULT_DOMAIN: &str = "default";

/// Task-output directories that should never be walked by an index built from
/// a fresh workspace. Mirrors the README/skill recommendation.
const DEFAULT_IGNORE_PATHS: &[&str] = &[
    "backups",
    "generated",
    "data",
    ".memroute",
    ".git",
    "runs",
    "artifacts",
    "stdout",
    "node_modules",
];

/// Result of one scaffolding operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceInitOutcome {
    /// `created` (new workspace), `domain_added` (new domain in an existing
    /// workspace), or `reused` (workspace already present).
    pub(crate) mode: &'static str,
    pub(crate) root: PathBuf,
    pub(crate) domain: String,
    pub(crate) created: Vec<PathBuf>,
    pub(crate) notes: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct InitOutput {
    action: String,
    mode: String,
    root: String,
    domain: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    created: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    notes: Vec<String>,
}

impl WorkspaceInitOutcome {
    fn to_output(&self) -> InitOutput {
        InitOutput {
            action: "init".to_owned(),
            mode: self.mode.to_owned(),
            root: self.root.display().to_string(),
            domain: self.domain.clone(),
            created: self
                .created
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
            notes: self.notes.clone(),
        }
    }
}

/// The per-user default workspace root: `$MEMROUTE_DEFAULT_WORKSPACE` when
/// set, otherwise `$HOME/.mem` (so the generated `.memroute/` derived tree
/// lives at `~/.mem/.memroute/`). `None` means there is nowhere to fall back
/// to (for example `HOME` unset); callers then keep the fail-fast behavior of
/// an unresolved workspace.
pub(crate) fn default_workspace_root() -> Option<PathBuf> {
    default_workspace_root_from(
        std::env::var_os("MEMROUTE_DEFAULT_WORKSPACE").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

/// Pure root resolution, split out so tests do not mutate process
/// environment (unsafe in edition 2024).
fn default_workspace_root_from(
    override_dir: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    if let Some(path) = override_dir {
        let path = PathBuf::from(path);
        if !path.as_os_str().is_empty() {
            return Some(path);
        }
    }
    home.map(PathBuf::from).map(|home| home.join(".mem"))
}

/// Whether the default-workspace fallback is switched off
/// (`MEMROUTE_NO_DEFAULT_WORKSPACE=1`).
pub(crate) fn default_workspace_disabled() -> bool {
    matches!(
        std::env::var("MEMROUTE_NO_DEFAULT_WORKSPACE").as_deref(),
        Ok("1" | "true" | "yes")
    )
}

/// Initialize `root` as a workspace owning `domain`, unless it already has a
/// `memroute.toml` (then it is reported as `reused`). Never overwrites existing
/// domain files; only missing directories and a missing `AGENTS.md` are
/// created.
pub(crate) fn ensure_workspace(root: &Path, domain: &str) -> Result<WorkspaceInitOutcome> {
    let domain = validate_domain_name(domain)?.to_owned();
    let config_path = root.join(CONFIG_FILE);
    if config_path.is_file() {
        // A configuration that cannot be parsed is the caller's problem; do
        // not paper over it by rewriting the file.
        load_config(root).context("validate existing workspace configuration")?;
        return Ok(WorkspaceInitOutcome {
            mode: "reused",
            root: root.to_path_buf(),
            domain,
            created: Vec::new(),
            notes: vec!["workspace already initialized".to_owned()],
        });
    }

    fs::create_dir_all(root)
        .with_context(|| format!("create workspace root {}", root.display()))?;
    write_workspace_config(root, &[domain.as_str()])?;
    let created = scaffold_domain(root, &domain)?;
    let mut outcome = WorkspaceInitOutcome {
        mode: "created",
        root: root.to_path_buf(),
        domain,
        created,
        notes: Vec::new(),
    };
    if ensure_gitignore(root)? {
        outcome
            .notes
            .push("added `.memroute/` to .gitignore".to_owned());
    }
    finalize_workspace(root)?;
    Ok(outcome)
}

/// Register one more domain in the workspace at `root` and scaffold it.
pub(crate) fn add_domain(root: &Path, domain: &str) -> Result<WorkspaceInitOutcome> {
    let domain = validate_domain_name(domain)?.to_owned();
    let config = load_config(root).context("validate workspace configuration")?;
    if config
        .domain
        .iter()
        .any(|existing| existing.name == domain || existing.path == domain)
    {
        return Err(fail(
            "domain_already_registered",
            format!(
                "domain `{domain}` is already registered in {}",
                root.display()
            ),
        )
        .with_fix_hint("choose another domain name, or remove the stale entry from memroute.toml")
        .into());
    }

    let domain_root = root.join(&domain);
    if domain_root.exists() {
        let occupied = fs::read_dir(&domain_root)
            .with_context(|| format!("inspect {}", domain_root.display()))?
            .next()
            .is_some();
        if occupied {
            return Err(fail(
                "domain_directory_not_empty",
                format!(
                    "domain directory {} exists and is not empty; move it aside or choose another name",
                    domain_root.display()
                ),
            )
            .into());
        }
    }

    let created = scaffold_domain(root, &domain)?;
    append_domain_entry(root, &domain)?;
    // Parse the file we just edited: a hand-corrupted table must be caught
    // here rather than on the next command.
    load_config(root).context("validate workspace configuration after edit")?;
    finalize_workspace(root)?;
    Ok(WorkspaceInitOutcome {
        mode: "domain_added",
        root: root.to_path_buf(),
        domain,
        created,
        notes: vec!["registered in memroute.toml".to_owned()],
    })
}

/// Build the initial index for a freshly created workspace so the first
/// `route` call works without a separate `memroute index`.
fn finalize_workspace(root: &Path) -> Result<()> {
    let config = load_config(root)?;
    maybe_rebuild_index(root, &config)?;
    Ok(())
}

pub(crate) fn init_command(
    root: &Path,
    args: &InitArgs,
    event_log: Option<&EventLog>,
) -> Result<()> {
    let started = Instant::now();
    let requested_domain = args
        .domain
        .as_deref()
        .map(str::trim)
        .filter(|domain| !domain.is_empty());
    if let Some(domain) = requested_domain
        && domain != args.domain.as_deref().unwrap_or_default()
    {
        return Err(fail(
            "invalid_domain_name",
            "domain name must not have leading or trailing whitespace",
        )
        .into());
    }

    let config_path = root.join(CONFIG_FILE);
    let outcome = if config_path.is_file() {
        match requested_domain {
            Some(domain) => add_domain(root, domain)?,
            None => {
                return Err(fail(
                    "workspace_already_initialized",
                    format!(
                        "workspace already initialized at {}; pass --domain <name> to add a domain",
                        root.display()
                    ),
                )
                .with_fix_hint(
                    "run `memroute init --root <workspace-root> --domain <name>` to add a domain",
                )
                .into());
            }
        }
    } else {
        let domain = requested_domain.map_or_else(|| derive_domain_name(root), str::to_owned);
        ensure_workspace(root, &domain)?
    };

    if let Some(event_log) = event_log
        && outcome.mode != "reused"
    {
        let config = load_config(root)?;
        let manifest = crate::manifest::read_manifest(&root.join(&config.manifest_path))?;
        emit_command_invocation(
            Some(event_log),
            "init",
            started,
            &manifest,
            Some(outcome.domain.clone()),
            None,
        )?;
    }
    print_output(&outcome.to_output())
}

fn derive_domain_name(root: &Path) -> String {
    let candidate = root
        .file_name()
        .map_or_default(|name| name.to_string_lossy().into_owned());
    if is_usable_domain_name(&candidate) {
        candidate
    } else {
        DEFAULT_DOMAIN.to_owned()
    }
}

fn is_usable_domain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('"')
}

fn validate_domain_name(name: &str) -> Result<&str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(fail("invalid_domain_name", "domain name must not be empty").into());
    }
    if !is_usable_domain_name(trimmed) {
        return Err(fail(
            "invalid_domain_name",
            format!("invalid domain name `{trimmed}`: use letters, digits, `-`, `_`, or `.`"),
        )
        .with_fix_hint("avoid `/`, `\\`, `\"`, leading dots, and `.`/`..`")
        .into());
    }
    Ok(trimmed)
}

fn write_workspace_config(root: &Path, domains: &[&str]) -> Result<()> {
    let mut text = String::from(
        "# Generated by `memroute init`: workspace configuration.\n\
         # Edit domain names, paths, and ignore/index settings for this workspace.\n",
    );
    text.push_str("index_dir = \".memroute/index\"\n");
    text.push_str("manifest_path = \".memroute/manifest.json\"\n");
    text.push_str("links_path = \".memroute/links.json\"\n");
    let ignore = DEFAULT_IGNORE_PATHS
        .iter()
        .map(|path| format!("\"{path}\""))
        .collect::<Vec<_>>()
        .join(", ");
    writeln!(text, "ignore_paths = [{ignore}]").unwrap();
    text.push_str("secret_scan = \"block\"\n");
    for domain in domains {
        writeln!(
            text,
            "\n[[domain]]\nname = \"{domain}\"\npath = \"{domain}\"\nenabled = true"
        )
        .unwrap();
    }
    let path = root.join(CONFIG_FILE);
    fs::write(&path, text).with_context(|| format!("write {}", path.display()))
}

fn append_domain_entry(root: &Path, domain: &str) -> Result<()> {
    let path = root.join(CONFIG_FILE);
    let mut text = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    if !text.ends_with('\n') {
        text.push('\n');
    }
    writeln!(
        text,
        "\n[[domain]]\nname = \"{domain}\"\npath = \"{domain}\"\nenabled = true"
    )
    .unwrap();
    fs::write(&path, text).with_context(|| format!("update {}", path.display()))
}

fn scaffold_domain(root: &Path, domain: &str) -> Result<Vec<PathBuf>> {
    let domain_root = root.join(domain);
    let mut created = Vec::new();
    for dir in [MEMORY_DIR, TASKS_DIR, PLANS_DIR, REFERENCE_DIR, "scripts"] {
        let path = domain_root.join(dir);
        if !path.exists() {
            fs::create_dir_all(&path).with_context(|| format!("create {}", path.display()))?;
            created.push(path);
        }
    }
    let agents_path = domain_root.join(AGENTS_FILE);
    if !agents_path.exists() {
        fs::write(&agents_path, render_agents_md(domain))
            .with_context(|| format!("write {}", agents_path.display()))?;
        created.push(agents_path);
    }
    Ok(created)
}

/// Keep `.memroute/` out of version control, but only for directories that are
/// actually a git repository: a plain folder does not need a `.gitignore`.
fn ensure_gitignore(root: &Path) -> Result<bool> {
    if !root.join(".git").exists() {
        return Ok(false);
    }
    let path = root.join(".gitignore");
    let existing = fs::read_to_string(&path).unwrap_or_default();
    if existing.lines().any(|line| line.trim() == ".memroute/") {
        return Ok(false);
    }
    let mut text = existing;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(".memroute/\n");
    fs::write(&path, text).with_context(|| format!("update {}", path.display()))?;
    Ok(true)
}

/// Generic `AGENTS.md` skeleton written by `memroute init`.
///
/// It is deliberately compact: the `agent-domain-init` skill remains the full
/// governance reference, while this file keeps the nine required second-level
/// headings, the MCP-tool registration prompt, and the feedback-time
/// maintenance checklist a fresh workspace needs.
pub(crate) fn render_agents_md(domain: &str) -> String {
    DEFAULT_AGENTS_MD.replace("<domain>", domain)
}

const DEFAULT_AGENTS_MD: &str = r"# <domain> 知识库约定

> 由 `memroute init` 生成；只维护规则、边界与检索方法。知识内容一律通过 memroute 写入对应目录。

## 概述

<domain> 是本 workspace 的知识 domain，用于沉淀该领域的长期知识、任务记录与外部权威入口。

## 对象约束

- `memory/` 存放已确认、可复用、可追溯的长期知识；临时观察与未确认推断留在 `tasks/`。
- 每个任务维护 `tasks/<task-name>/task.md`（低频：目标、边界、拆解、已加载知识）与 `tasks/<task-name>/batch.md`（高频：批次与推进结果）；任务脚本放 `scripts/<task-name>/`。
- `plans/<scenario>/plan.md` 存放可复用场景计划；`reference/<ref-name>.md` 只登记外部权威入口与核验时间。
- 受管知识文件（`memory/`、`tasks/`、`plans/`、`reference/`）的内容、依赖与删除一律通过 memroute 写入命令完成，不得用编辑器或脚本直接改。
- 每项关键事实只保留一个 canonical 来源；不记录密码、Token、私钥、个人数据或敏感请求体。

## 行为指引

- 将 memroute 注册为当前 Agent 框架的 MCP server（stdio；全局 `--root` 须置于 `mcp` 之前），把 memroute 放进 Agent 的 MCP 工具配置；若当前框架尚未注册，明确提示用户注册（配置见 memroute README 的 “MCP server” 章节），注册前用 CLI 兜底。
- 开始任务前先定归属（本 domain 还是跨 domain），再检索知识、读原文、回填 feedback。
- 每次 route 回填 feedback 时评估维护信号，命中才行动：
  - 出现 `needs-ref`，或出现跨任务可复用的已确认结论 → 走 `review` 候选 + 人工确认，再 `create/update memory`；
  - 出现专有实体词或查询同义词 → `memroute vocab add --kind entity|synonym <terms> --source <出处>`；
  - 出现知识归属混乱、反复跨 domain 检索 → 新增 domain 用 `memroute init --root <workspace-root> --domain <name>`（知识用 memroute 命令迁移）；需要拆分 domain 时由 Agent 评估并执行（迁移任务记录与知识、更新 memroute.toml、重建索引），并向用户报告。
- 未经真实验收不得声称完成；高风险任务（生产变更、权限、删除、迁移、数据一致性）必须 `--risk high` 并核验 Ref。
- 临时观察与未确认推断留在任务记录中，不得直接提升为长期知识。

## 知识定位与存放规则

| 类型 | 定义 | 存放位置 | 加载策略 |
|---|---|---|---|
| 全局规则 | 安全约束、目录规范、工作边界 | 本文件 | L0；每次任务加载 |
| 可复用长期知识 | 已确认的事实、约束、操作手册 | `memory/<topic>.md` | L1；`stable_fact`/`runbook` |
| 任务说明 | 目标、边界、任务拆解、已加载知识 | `tasks/<task-name>/task.md` | L2；低频 |
| 任务批次与进度 | 批次起止时间、推进结果 | `tasks/<task-name>/batch.md` | L2；高频 |
| 场景计划 | 可复用步骤、验收、回滚 | `plans/<scenario>/plan.md` | L2 |
| 权威外部来源（Ref） | 源码、OpenAPI、运行平台、工单 | `reference/<ref-name>.md` | Ref；执行前核验 |

知识导航不落盘：统一用 `memroute route` 检索，为空时用 `memroute list --domain <domain>` 兜底。

## 知识文件章节模板

固定章节名逐字一致、同名唯一；章节清单与 `## 依赖` 写法以 `memroute create --help` 及 memroute 仓库 `skills/agent-domain-init/SKILL.md` 为准。`## 依赖` 只允许 `L1`（memory）、`L2`（plan 章节，仅 task 可写）与 `Ref`，plan 禁止 `L2`；依赖只经 `memroute update ... --add-dep/--remove-dep` 增删。

## 知识分层与渐进式加载

| 层级 | 内容 | 使用规则 |
|---|---|---|
| L0 | 本文件的规则与边界 | 每次任务加载 |
| L1 | `memory/` 已确认的事实、约束与手册 | 按任务检索，默认 3--8 个候选片段 |
| L2 | `tasks/<task-name>/`、`plans/<scenario>/` | 当前任务默认加载；历史任务按需检索 |
| Ref | 源码、OpenAPI、运行平台、完整配置 | L1/L2 不足、信息易变或高风险变更时按需展开 |

## 知识维护与写入边界

- 受管知识文件的内容、依赖与删除一律经 `memroute create/update/delete/batch` 写入；依赖状态只经 `route` 的 `dependencies`、`plan check`、`audit --fingerprints` 查看。
- 实体词与查询同义词只通过 `memroute vocab add` 维护；词典文件不得手工编辑，变更后 CLI 自动重建索引。
- `delete` 默认 `--dry-run`，需 `--yes`；被 `@sha256` 指纹引用时需 `--force`。
- 任务进度只写 `batch.md`；任务结束后执行 `memroute review`，候选需人工确认后才写入 `memory`。
- 事件日志默认写 `.memroute/events.jsonl`；`route` 返回 `request_id` 后必须回填 `feedback`（`used`/`background`/`rejected`/`needs-ref`/`blocked` 五档）。

## 小规模治理边界

仅当 `memory/` 超过约 30 个主题、经常需要检查超过 8 个候选片段、跨 domain 检索成为常态或检索无法稳定定位知识时，再评估语义召回或混合检索；在此之前以主题拆分、route/list 与渐进式阅读控制上下文。

## 工作范围

- <逐条列出本 domain 负责的工作域；由使用方按需补充。>
";

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn renders_the_nine_required_headings_and_both_prompts() {
        let text = render_agents_md("demo");
        for heading in [
            "## 概述",
            "## 对象约束",
            "## 行为指引",
            "## 知识定位与存放规则",
            "## 知识文件章节模板",
            "## 知识分层与渐进式加载",
            "## 知识维护与写入边界",
            "## 小规模治理边界",
            "## 工作范围",
        ] {
            assert!(text.contains(heading), "missing {heading}");
        }
        assert!(!text.contains("<domain>"));
        assert!(text.contains("MCP"));
        assert!(text.contains("feedback"));
        assert!(text.contains("vocab"));
        assert!(text.contains("拆分 domain"));
    }

    #[test]
    fn domain_names_are_validated() {
        assert_eq!(validate_domain_name("demo").unwrap(), "demo");
        assert_eq!(validate_domain_name(" log-center ").unwrap(), "log-center");
        for bad in ["", "  ", ".", "..", "/etc", "a/b", "a\\b", ".hidden"] {
            assert!(validate_domain_name(bad).is_err(), "{bad} should fail");
        }
    }

    fn empty_root(label: &str) -> (TempDir, PathBuf) {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join(label);
        (temp, root)
    }

    #[test]
    fn ensure_workspace_writes_config_scaffolds_and_index() {
        let (_temp, root) = empty_root("created-ws");
        let outcome = ensure_workspace(&root, "demo").unwrap();
        assert_eq!(outcome.mode, "created");
        let config = load_config(&root).unwrap();
        assert_eq!(config.domain.len(), 1);
        assert_eq!(config.domain[0].name, "demo");
        assert!(root.join("memroute.toml").is_file());
        assert!(root.join("demo/AGENTS.md").is_file());
        assert!(root.join("demo/memory").is_dir());
        assert!(root.join("demo/scripts").is_dir());
        assert!(root.join(".memroute/manifest.json").is_file());

        // A second call is a reuse, not an overwrite.
        let again = ensure_workspace(&root, "demo").unwrap();
        assert_eq!(again.mode, "reused");
        assert_eq!(again.created, [] as [PathBuf; 0]);
    }

    #[test]
    fn existing_non_workspace_directory_is_scaffolded() {
        // `init` is also the supported way to adopt an existing project
        // directory: unrelated files stay untouched.
        let (_temp, root) = empty_root("existing-project");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("README.md"), "# project").unwrap();
        let outcome = ensure_workspace(&root, "platform").unwrap();
        assert_eq!(outcome.mode, "created");
        assert!(root.join("README.md").is_file());
    }

    #[test]
    fn git_repository_gets_the_generated_index_ignored() {
        let (_temp, root) = empty_root("git-ws");
        fs::create_dir_all(root.join(".git")).unwrap();
        ensure_workspace(&root, "demo").unwrap();
        let ignore = fs::read_to_string(root.join(".gitignore")).unwrap();
        assert!(ignore.contains(".memroute/"), "{ignore}");
        // Idempotent: a second init does not duplicate the line.
        ensure_workspace(&root, "demo").unwrap();
        let again = fs::read_to_string(root.join(".gitignore")).unwrap();
        assert_eq!(again.matches(".memroute/").count(), 1);
    }

    #[test]
    fn non_repository_directory_is_left_alone() {
        let (_temp, root) = empty_root("plain-ws");
        ensure_workspace(&root, "demo").unwrap();
        assert!(!root.join(".gitignore").exists());
    }

    #[test]
    fn add_domain_registers_and_scaffolds_a_second_domain() {
        let (_temp, root) = empty_root("multi-ws");
        ensure_workspace(&root, "one").unwrap();
        let outcome = add_domain(&root, "two").unwrap();
        assert_eq!(outcome.mode, "domain_added");
        let config = load_config(&root).unwrap();
        let names: Vec<&str> = config.domain.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["one", "two"]);
        assert!(root.join("two/AGENTS.md").is_file());
        // Duplicates and occupied directories are refused.
        assert!(add_domain(&root, "one").is_err());
        fs::create_dir_all(root.join("three")).unwrap();
        fs::write(root.join("three/notes.txt"), "x").unwrap();
        assert!(add_domain(&root, "three").is_err());
    }

    #[test]
    fn corrupted_existing_config_is_reported_not_replaced() {
        let (_temp, root) = empty_root("broken-ws");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(CONFIG_FILE), "not toml [[[").unwrap();
        let error = ensure_workspace(&root, "demo").unwrap_err().to_string();
        assert!(
            error.contains("validate existing workspace configuration"),
            "{error}"
        );
    }

    #[test]
    fn default_root_follows_home_and_can_be_overridden() {
        use std::ffi::OsStr;
        // The override wins over HOME, and an empty override falls back to it.
        assert_eq!(
            default_workspace_root_from(
                Some(OsStr::new("/tmp/memroute-test-home")),
                Some(OsStr::new("/home/u"))
            ),
            Some(PathBuf::from("/tmp/memroute-test-home"))
        );
        assert_eq!(
            default_workspace_root_from(Some(OsStr::new("")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.mem"))
        );
        assert_eq!(
            default_workspace_root_from(None, Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.mem"))
        );
        assert_eq!(default_workspace_root_from(None, None), None);
    }
}
