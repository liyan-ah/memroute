---
name: agent-domain-init
description: 初始化 Agent domain，建立知识分层、任务空间和 MemRoute 本地检索。当用户提到“AGENT domain 初始化”时触发。
---

# Agent Workspace 初始化与知识治理

## 触发条件

当用户输入包含“AGENT domain 初始化”时执行本 Skill。

## 目标与原则

建立可持续维护的任务空间：知识可以增长，但每次任务只装配经过路由的最小证据上下文。

- `AGENTS.md` **只维护规则，不维护知识导航、命令清单和动态信息**（知识路径、主题清单、进度、成员、环境取值等会变化的内容都不得写入）；`memory/` 保存已确认、可复用、可追溯的长期知识；`tasks/` 保存任务说明、知识使用与进度；`plans/` 保存可复用场景计划；`reference/` 保存外部权威的核验入口。
- 知识导航一律通过 `memroute route` 检索；`route` 返回为空时，用 `memroute list` 列出该 domain 的所有知识作为兜底，再按需阅读、回填 `feedback`。
- 知识文件按固定章节模板维护，章节是机器可读的契约（见“知识文件章节模板”）；`memory/`、`tasks/`、`plans/`、`reference/` 中文件的新建、章节正文、依赖声明与删除，一律通过 `memroute create/update/delete/batch` 完成，不得手改章节名或另起别名；`AGENTS.md` 与 `memroute.toml` 由初始化步骤创建，之后只在规则/配置变化时修改。
- 依赖声明（`## 依赖`）的新增/删除只通过 `memroute update ... --add-dep/--remove-dep`（可带 `--purpose`、`--pin`）完成；依赖状态检查只通过 `plan check`、`audit --fingerprints --refs`、`route` 的 `dependencies` 完成。检查未通过（`CHANGED`/`BROKEN`/`INVALID`）时用 `plan rebind` 或 `update ... --remove-dep/--add-dep` 修复，不得手工改声明行。
- 每项关键事实只保留一个 canonical 来源；源码、OpenAPI、运行平台、工单和其他外部系统仍是原始权威来源。
- 临时观察、命令输出、备份、生成物和未确认推断留在任务目录，不能直接提升为长期事实。
- 不记录密码、Cookie、Token、私钥、个人数据、内部地址或完整敏感请求体。
- MemRoute 只提供候选证据和路由计划；索引与本地事件日志可删除、可重建，不能取代源文件或权威系统。

## 目录结构

```text
<workspace-root>/
├── memroute.toml
├── .gitignore
├── <domain>/
│   ├── AGENTS.md
│   ├── memory/<topic>.md
│   ├── tasks/<task-name>/task.md          # 任务说明与知识使用（低频）
│   ├── tasks/<task-name>/batch.md         # 批次与进度（高频，append/受控更新）
│   ├── plans/<scenario>/plan.md
│   ├── reference/<ref-name>.md            # 每个外部引用一个文件
│   └── scripts/<task-name>/
└── .memroute/                  # 索引、manifest、事件日志、词典、plan-state
```

`<workspace-root>` 是 workspace 根目录（`memroute.toml` 所在目录，包含若干 domain）；`.memroute/` 保存 Tantivy 索引、manifest、事件日志、词典与 plan 快照，属于派生物，必须由 `.gitignore` 忽略。

## 知识类别与加载策略

知识导航本身不落盘：统一由 `memroute route` 检索，为空时用 `memroute list` 兜底；`memory/` 建为 `stable_fact`/`runbook`，`tasks/`、`plans/` 建为 `task_experience`/`plan`，`reference/` 建为 `external_authority`。

| 类型 | 定义 | 默认位置 | 加载策略 |
|---|---|---|---|
| 全局规则 | 安全约束、目录规范、代码引用规范、工作边界 | `AGENTS.md` | L0；每次任务加载，保持简短 |
| 可复用长期知识 | 已确认的稳定事实、约束、操作手册与决策结论 | `memory/<topic>.md` | L1；索引为 `stable_fact` 或 `runbook` |
| 任务说明（L2） | 任务目标、边界、任务拆解、依赖的 memory/plan 章节与 Ref | `tasks/<task-name>/task.md` | L2；索引为 `task_experience`；低频变化 |
| 场景计划（L2） | 可复用的场景步骤、验收、回滚；声明对 `memory/` 与 Ref 的依赖 | `plans/<scenario>/plan.md` | L2；索引为 `plan`；task 按需引用 plan 的具体章节，plan 不引用 task |
| 任务批次与进度 | 批次开始/结束时间、步骤推进结果；不记录步骤如何执行 | `tasks/<task-name>/batch.md` | L2；`task_experience`；高频变化，append/受控更新 |
| 权威外部来源（Ref，原 L3） | 源码、OpenAPI、平台页面、运行数据和工单的核验入口 | `reference/<ref-name>.md`，以及依赖中的 `Ref:` 目标 | Ref；索引为 `external_authority`，只登记入口与核验时间，不缓存敏感原文 |

## 初始化步骤

1. 确认 workspace 根目录、domain 名称、初始任务、环境、风险边界和允许的跨 domain 关系；信息缺失时询问用户。
2. 用 `memroute init --root <workspace-root> --domain <domain>` 创建每个 domain 的 `memory/`、`tasks/`、`plans/`、`reference/`、`scripts/` 与 `AGENTS.md` 骨架（同时写出 `memroute.toml` 并构建初始索引）；向已有 workspace 追加 domain 用同一命令再加一个 `--domain <name>`。初始任务的同名 `tasks/<task-name>/`、`scripts/<task-name>/` 仍由后续步骤用 `memroute create task` 建立。
3. 创建简短的 `AGENTS.md`（`memroute init` 生成的骨架已含下列九个二级标题与“行为指引”中的 MCP 注册提示、feedback 维护清单；按 domain 实际裁剪，但不得删除这两类提示）。九个二级标题的结构与意图在本文件下文给出，细则与验收标准以本文件为准，其中至少包含以下九个二级标题，表头逐字一致，不得改名或合并：

   | 必需二级标题 | 内容要求 |
   |---|---|
   | `## 概述` | 本 domain 的定位与范围（稳定描述）；不写具体知识主题、文件或进度 |
   | `## 对象约束` | 目录归属、命名、固定章节（`memory/`、`tasks/`、`plans/`、`reference/` 的通用模板，不点名具体文件）、引用与对象边界规则 |
   | `## 行为指引` | 开工前先定归属、未经真实验收不得声称完成、知识/依赖/检查一律走 `memroute` 命令（不直接改知识文件）等硬规则 |
   | `## 知识定位与存放规则` | memory（L1）、task（L2）、plan（L2）、Ref、batch 的定位、存放位置与写入时机；只写定位，不列具体主题 |
   | `## 知识文件章节模板` | 各类文件的固定章节名、允许的写入操作（替换/追加/受控枚举）、依赖声明 `## 依赖` 的写法 |
   | `## 知识分层与渐进式加载` | L0/L1/L2/Ref 分层、加载策略；跨 domain 边界可作为其下三级标题 |
   | `## 知识维护与写入边界` | **所有受管知识文件（`memory/`、`tasks/`、`plans/`、`reference/`）的内容、依赖与删除一律经 `memroute create/update/delete/batch` 写入，禁止用编辑器/脚本直接改**；依赖只经 `update --add-dep/--remove-dep`、检查只经 `plan check`/`audit`/`route`；review 只出候选、需人工确认；删除的依赖检查与 `--yes`/`--force`/`--dry-run`；依赖变化后 `plan check`/`audit --fingerprints`/`index` |
   | `## 小规模治理边界` | 何时评估语义召回或混合检索升级 |
   | `## 工作范围` | 本 domain 负责与不负责的对象 |

   **domain 的 `AGENTS.md` 只维护知识库的规则、边界与检索方法，保持简短；不承载任何路由、清单或摘要信息。** 具体禁止写入的内容：

   - 路由/导航：知识导航表、`主题 → 知识文件 → Ref 边界` 映射、`## 知识导航`/`## 知识导航补充`/`## 导航`/`## MemRoute 检索与维护` 等承载路由表或命令清单的标题；
   - 具体对象清单：具体 `memory/<topic>.md`、`tasks/<task>/task.md`、`batch.md`、`plans/<scenario>/plan.md`、`reference/<ref>.md` 的文件名/路径，或它们的主题、摘要、结论、章节现状；
   - 动态信息：任务/批次进度、成员、环境取值（集群、域名、URL 等）、可变命令参数全集、索引/统计数字。

   “简短”只约束规则正文，**稳定规则可以写全，动态内容一律不写**。知识在哪里、有什么内容、用什么命令、当前状态如何，一律由 `memroute route`/`list` 和文件自身回答（`memory/` 的 `stable_fact`/`runbook` 与 `tasks/`、`plans/` 的 `task_experience`/`plan` 都是召回候选；`route` 返回为空时，用 `memroute list --domain <domain>` 列出该 domain 的全部知识再按需阅读）。`AGENTS.md` 只写“规则、边界、何时如何检索”，不写“知识在哪、有哪些知识、当前是什么状态”；示例标题用占位名（如 `<topic>`、`<task-name>`、`<scenario>`、`<ref-name>`），不写真实主题/文件名。涉及代码级约定时另加 `## 代码引用规范`。

   AGENTS.md 自身变化也应很少：只有规则变更时才修改；知识的新增、更新、删除、任务/批次进度与命令输出都不得改动 AGENTS.md。
4. 在 `<workspace-root>/memroute.toml` 注册每个 domain（`memroute init` 已写好并注册；手工编辑仅作回退）；根 `.gitignore` 必须忽略 `.memroute/`（`memroute init` 在 git 仓库中会自动追加该行）。
5. 只在已有可复用且可追溯事实时用 `memroute create memory --domain <ws> --topic <topic> --kind stable_fact|runbook --review-source <task.md#章节> [--source <URL>...]` 建立 `memory/` 内容；不要为占位创建空知识文件，不得直接写 `memory/` 文件。
6. 初始任务用 `memroute create task --domain <ws> --task <t> --with-batch ...` 建立 `tasks/<task-name>/task.md` 与 `batch.md`（首个批次随 `--with-batch` 开启），目标/任务拆解/依赖/已加载知识均随后用 `memroute update task` 写入；任务进度只写 `batch.md`，不写 `task.md`。
7. 每个外部引用用 `memroute create ref --domain <ws> --ref <ref-name> --title ... --location ...` 建立 `reference/<ref-name>.md`；依赖方用 `memroute update task|plan ... --add-dep 'Ref:reference/<ref-name>.md[#章节]'` 在 `## 依赖` 中引用。

最小 `memroute.toml` 结构如下，domain 名称与路径必须由当前用户的 domain 决定：

```toml
index_dir = ".memroute/index"
manifest_path = ".memroute/manifest.json"
links_path = ".memroute/links.json"
# 目录名命中即在遍历时被剪枝：任务产出目录（runs/、artifacts/、stdout/ 等）应列在这里，
# 否则每次 index/status/audit 都要遍历它们。
ignore_paths = ["backups", "generated", "data", ".memroute", ".git", "runs", "artifacts", "stdout"]

# 知识文件中的凭据形态值：block（默认）/ redact / warn / off。
secret_scan = "block"

# 混合排序权重（只影响相近候选的次序；知识类型的先后由策略固定，不可配置）。
[ranking]
rrf_k = 60
recency_half_life_days = 365
recency_max_boost = 0.25
citation_max_boost = 0.05
domain_preference = 0.9

[ranking.arm_weights]
text = 1.0
exact = 0.9
navigation = 0.9
link = 0.6

[[domain]]
name = "example-domain"
path = "example-domain"
enabled = true
```

命令中的 `--domain` 可省略：缺省按“当前工作目录所落在的 enabled domain”匹配（依据 `memroute.toml` 的 `path`）；在 workspace 根目录等任何 domain 之外的位置运行时会提示显式传 `--domain`。MCP 工具例外：MCP server 的工作目录不是 domain 目录，单 domain 工具（`list`、`task-context`、`finish-task`、`prompt`、`review`）必须显式传 `domain`。

## 使用本仓库的 MemRoute

令 `<memroute-repository>` 为本仓库克隆路径，`<workspace-root>` 为目标 workspace 根目录。日常检索优先使用已安装且位于 `PATH` 的 CLI：

```bash
memroute --root <workspace-root> index
```

若在 workspace 根目录或其任意子目录下执行，可省略 `--root <workspace-root>`；memroute 会从当前目录向上查找最近的 `memroute.toml`：

```bash
memroute index
```

仅在首次安装或升级可执行文件，以及开发、调试或验证尚未安装的仓库源码时，使用：

```bash
cargo run --manifest-path <memroute-repository>/Cargo.toml -- --root <workspace-root> <command>
cargo install --path <memroute-repository> --force
```

不得手动加载、复制或提交 `target/` 编译产物；Cargo 将其作为本地构建缓存管理。

### Agent 协作命令与 MCP

除基础检索外，memroute 提供一组面向 Agent 的复合命令：

- `memroute status --json`：输出版本（`version+sha`，含 dirty 标记）、workspace/domain 布局、索引指纹与是否最新，供 Agent 开工前对齐二进制与索引状态。
- `memroute task-context --domain <ws> --task <t> --json`：一次装配任务上下文（目标、依赖解析、已加载知识、批次），减少逐轮 route。
- `memroute finish-task --domain <ws> --task <t> --json`：任务收口报告（未关闭批次、review 候选、feedback 覆盖率）。
- `memroute prompt --domain <ws> --task <t>`：输出可直接注入 Agent system prompt 的片段（L0 规则 + 目标 + 依赖 + 已加载知识 + 操作规则）。
- `memroute route ... --excerpt none`：导航模式，仅返回路径/标题/行号/指纹，不返回 excerpt，节省上下文 token；route 输出中的 `recall` 字段给出实体/词条覆盖率，低于 100% 时用 `list` 兜底。
- `memroute mcp`：以 stdio JSON-RPC 运行 MCP server，是**优先的 Agent 使用方式**；工具面覆盖全部 CLI 能力（13 个读/反馈工具 + 1 个 `write` 工具），详见下段。CLI 仍可用于脚本与自动化。
- `memroute session begin --domain <ws> --task <t>` / `session end --session <id>` / `session list`：管理任务会话；`route --session <id>` 记录请求，`feedback --session <id> --outcome <outcome>` 一次回填会话内所有未反馈的路由。
- `memroute gaps [--domain <ws>]`：汇总 `needs-ref` 反馈为知识缺口，便于定向补充 Ref 或已确认知识。
- `route` 的排序是**混合排序**：四个召回臂（关键词/标识符/知识导航/链接图）先按 RRF（Reciprocal Rank Fusion，倒数排名融合，`score = Σ 1/(k + rank)`，只取决于各臂的名次、不取决于分数量纲）融合，再按知识类型、所属域、核验新鲜度与被引用次数加权；`[ranking]` 配置段可调后者的权重，`[ranking.arm_weights]` 可调四个召回臂在融合中的权重（link 臂只指向关联知识，权重最低但仍会补充候选），`route` 输出的 `ranking` 字段会回显本次生效的权重。上下文预算按"知识优先"填充：L1 先占位，L2 有候选时保留一席，避免关联的任务记录把被指向的知识挤出上下文；--limit 是上下文预算而非检索深度，每个召回臂会取更深的候选池（下限 64）。
- `memroute eval --cases <path>`：跑检索回归用例并给出命中率；用例是 JSON 数组，每项含 `query`、可选 `domain`/`limit` 与 `expect`（`domain/path#章节` 或 `domain/path`）。有用例未命中时退出码为 2，用于在改动召回逻辑后做回归确认。
- `memroute audit --duplicates [--json]`：报告内容高度重合的章节对（只报告，不合并），用于清理重复知识；`--secrets` 报告已落盘文件中的凭据形态值与个人数据。

**优先以 MCP 使用 memroute**：把 memroute 放进 Agent 的 MCP 工具配置（stdio；`--root` 是全局参数，须置于 `mcp` 之前；框架通常需要绝对路径或可用的 `PATH` 解析）。Agent 开工时若发现当前框架尚未提供 memroute 工具，必须明确提示用户注册，不得以“CLI 可兜底”为由静默跳过；注册前可用 CLI 继续检索。多个 workspace 并存时可省略 `--root`，改为 `args: ["mcp"]` 并把框架启动该扩展的工作目录（cwd）设为目标 workspace 或其子目录，memroute 会从 cwd 向上发现最近的 `memroute.toml`：

```json
{
  "mcpServers": {
    "memroute": { "command": "memroute", "args": ["--root", "<workspace-root>", "mcp"] }
  }
}
```

MCP 工具面覆盖全部 CLI 能力：13 个读/反馈工具（`route`、`list`、`status`、`task-context`、`finish-task`、`prompt`、`feedback`、`audit`、`analyze`、`review`、`impact`、`gaps`、`eval`）+ 1 个 `write` 工具（`op`: `create`|`update`|`delete`|`batch`|`index`|`vocab`|`plan`|`session`）。工具自动发现、参数受 schema 约束、失败返回结构化诊断；成功响应的 `content` 带摘要与可读正文（客户端只显示 `content` 时也能直接读取结果），`structuredContent` 保留全量 JSON 供程序化使用（`MEMROUTE_MCP_CONTENT=summary` 可恢复仅摘要）；工具面与 CLI 同源、不会漂移。写操作同样受治理（`update --replace` 需 `expected_hash`，`delete` 需显式 `dry_run` 或 `yes`）。本 skill 继续承担治理层（何时检索、如何判定 outcome、高风险核验、任务收口）。`feedback` 依赖本地事件日志，保持默认开启（`--event-log off` 会禁用 feedback）。

知识写法建议：每个章节尽量自包含（一个段落能独立说明一个事实或步骤），避免跨章节的长指代；这样标题级 excerpt 与 `--excerpt none` 导航后回读原文都能获得完整语义。

`--json` 模式下错误以 `{ "error": { code, message, available, fix_hint } }` 输出，Agent 可依据 `fix_hint` 自助恢复；同名 section 可用 `title@<line>` 行号后缀定位。

### 本地事件日志与反馈

MemRoute 默认在 `<workspace-root>/.memroute/events.jsonl` 追加本地 JSONL 调用事件；该文件是派生数据，必须被忽略且不得上传。可用 `--event-log <local-jsonl>` 改用另一本地日志，或用 `--event-log off` 关闭记录；关闭后不能使用 `feedback`。

事件仅记录命令、耗时、索引指纹、domain/scope、风险、候选 `chunk_id`、排名/类型，以及哈希化的 `task-id`/intent。不得记录任务摘要、查询、实体、环境值、路径、标题、正文、URL 或任何敏感数据。

`route` 默认返回 `request_id`（形如 `route_<yyMMddHHmmss>_<6 hex>`，UTC 秒级时间 + 后缀，如 `route_261231161012_a1b2c3`，事件日志里持久化的就是它）和每个候选的 `chunk_id`（字段分 `l1_context` / `l2_context` / `refs`）。`feedback --request-id` 与 `batch append --request-id` 都接受任意**唯一前缀**（至少 4 个字符，带不带 `route_` 均可，类似 git 短 hash）；输出与写入事件里回显的始终是解析后的全值，前缀匹配到多条 route 时报 `route_request_id_ambiguous` 并列出候选 id。Agent 或调用方仅在实际阅读并判断候选后，通过 `memroute feedback` 更新使用记录，并使用**同一 domain 根目录和同一事件日志**回填。ID 必须从该次 route 输出的 `l1_context` / `l2_context` / `refs` 原样取得，不得引用其他 route、重建后的检索结果或自行推导的 ID。相同 `request_id`、相同 outcome 的多个候选优先合并为一条命令并重复 `--chunk`，避免 `&&` 链中前一条失败阻断后续记录；回填后检查 JSON 输出：

```bash
memroute --root <workspace-root> feedback --request-id <request-id> --chunk <chunk-id-1> --chunk <chunk-id-2> --outcome used --json
```

等价的免抄写方式（`--chunk` 的值支持裸 rank（l2）、`l1:N`、`l2:N`、`ref:N`；`l3:N` 为 `ref:N` 的弃用别名；每个 `--chunk` 可用逗号分隔多个值）：

```bash
# 按 rank 引用：裸 N 为 l2_context 第 N 名；l1:N / ref:N 分别指向 l1_context / refs 第 N 名
memroute --root <workspace-root> feedback --request-id <request-id> --chunk 1,l2:2,l1:1,ref:1 --outcome used --json
# Ref 下钻：needs-ref（needs-l3 为弃用别名）
memroute --root <workspace-root> feedback --request-id <request-id> --chunk ref:1,ref:2 --outcome needs-ref --json
# 从文件读取 ID（一行一个；空行与 '#' 注释忽略）
memroute --root <workspace-root> feedback --request-id <request-id> --chunk-ids-file <path> --outcome used --json
```

`outcome` 可为 `used`、`background`、`rejected`、`needs-ref`（`needs-l3` 为弃用别名）、`blocked`，判定口径如下：

| outcome | 何时用 |
|---|---|
| `used` | 读了候选源文件后，其内容直接支撑了本次改动或结论 |
| `rejected` | 读了候选但未采用（不相关、过期或有更权威来源） |
| `background` | 只作背景/素材，未直接支撑改动 |
| `needs-ref` | 候选不足以判断，必须下钻 Ref（源文件、命令输出、官方文档） |
| `blocked` | 检索或工具链本身不可用，或安全边界要求停止执行 |

`used`、`background`、`rejected`、`needs-ref` 必须至少通过 `--chunk` 或 `--chunk-ids-file` 之一提供一个候选，CLI 会拒绝没有候选的 feedback；`blocked` 不接受任何候选。反馈只能引用该 `request_id` 的 l1/l2/ref 候选，不可写解释文本或来源原文。事件为本地 append-only JSONL，CLI 已串行化并发写入。

每次 route 回填 feedback 时评估维护信号，命中才行动：① 出现 `needs-ref`，或出现跨任务可复用的已确认结论 → 走 `review` 候选 + 人工确认，再 `create/update memory`；② 出现专有实体词或查询同义词 → `memroute vocab add --kind entity|synonym <terms> --source <出处>`；③ 出现知识归属混乱、反复跨 domain 检索 → 新增 domain 用 `memroute init --root <workspace-root> --domain <name>`（知识用 memroute 命令迁移）；需要拆分 domain 时由 Agent 评估并执行迁移（迁移任务记录与知识、更新 memroute.toml、重建索引），并向用户报告。

`chunk_id` 是长十六进制串，人工抄写容易出错；报错会同时列出该 route 的可用候选与最近邻提示（`edit distance`）。优先用 `--chunk` 的 rank 形式（如 `l1:1`、`l2:2`、`ref:1`）或把 `route` 的整个 JSON 重定向到任务目录下的文件后用 `--chunk-ids-file` 回填，避免手工转录：

```bash
memroute --root <workspace-root> route "..." --domain <domain> --limit 3 --json > tasks/<task-name>/route-<request-id>.json
python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d["request_id"]); [print(c["chunk_id"]) for k in ("l1_context","l2_context","refs") for c in d.get(k, [])]' tasks/<task-name>/route-<request-id>.json > tasks/<task-name>/feedback-chunk-ids.txt
memroute --root <workspace-root> feedback --request-id <request-id> --chunk-ids-file tasks/<task-name>/feedback-chunk-ids.txt --outcome used --json
```

## 任务开始流程

1. 用 `memroute create task --domain <domain> --task <task-name> --with-batch` 创建当前任务的 `tasks/<task-name>/`、`scripts/<task-name>/`、`task.md` 与 `batch.md`（首个批次开始时间记在 `batch.md`）。
2. 读取所属 domain 的 L0 `AGENTS.md`，从任务请求提取 L1：目标、实体、环境、动作、生命周期与风险。
3. 用 `memroute update task --section 目标 --replace` / `--section 任务拆解 --replace`（均带 `--expected-hash`）写入目标、边界与风险、任务拆解；需要参考某个场景计划时，用 `memroute update task ... --add-dep 'L2:plans/<scenario>/plan.md#章节' --purpose <用途>` 在 `## 依赖` 中声明（`--pin` 可冻结指纹），只引用需要的 plan 章节，不复制 plan 内容。不得手工编辑 `task.md`。
4. 运行 `memroute index`，再执行以下路由命令，获取最多 3--8 个证据片段：

```bash
memroute --root <workspace-root> route "<task-summary>" --domain <domain> --intent <action> --entity <entity> --environment <environment> --limit 3 --task-id <task-name> --json
```

`--domain` 可重复以包含多个 domain；省略时检索全部已启用 domain。`<task-summary>` 可以用引号写成一个字符串，也可以写成多个位置参数（按空格顺序拼接成一个查询）。`--lookup` 为点位查询模式（不做计划策略与依赖装配，limit 1--64）。

   若 `route` 的 `l1_context`、`l2_context`、`refs` 全为空（或召回明显不相关），不要回头依赖 `AGENTS.md` 的导航表，改用 `list` 列出该 domain 的全部知识，再从中挑选候选并阅读：

   ```bash
   memroute --root <workspace-root> list --domain <domain> --json
   # 只需路径清单时
   memroute --root <workspace-root> list --domain <domain> --paths-only
   # 需要摘要/详情时
   memroute --root <workspace-root> list --domain <domain> --detail --json
   ```

   `list` 支持 `domain`（列出 domain 全部）、`path`（列出某目录）与 `#heading`（列出某标题）目标。`route` 为空时按 `blocked` 回填 `feedback` 并在 `batch.md` 对应批次记录兜底所用的 `list` 目标；若 `route` 有候选但未采用，按 `rejected`/`background`/`needs-ref` 回填，不得跳过。
5. 按路由输出中的 `path`、`heading_path` 与行号读取源内容；`l1_context`（稳定事实/手册）优先于 `l2_context`（任务经历/计划）。
6. 涉及生产变更、权限、删除、迁移、数据一致性或其他高风险行为时，必须添加 `--risk high`，并读取返回的 `refs`（Ref 外部权威）入口、核验原始系统后再执行。
7. 用 `memroute update task` 在 `task.md` 的“已加载知识”追加实际采用的 memory 章节、task/plan 章节和 Ref 核验结论（文件路径、章节/行号、核验项与结果）；每次 `route` 返回 `request_id` 后**本轮必须回填一次** `feedback`（按上节五档口径）。一次 route 都没回填视为任务未完成。
8. 执行中只推进 `batch.md`：用 `memroute batch add/finish/update/append` 记录每个批次的开始/结束时间、所处步骤及推进结果；不在 `batch.md` 记录步骤如何执行（步骤说明与拆解在 `task.md`），也不在 `task.md` 记录进度。`feedback` 的 `request_id` 与 outcome 记在 `batch.md` 的对应条目里。

## 知识文件章节模板

章节名是机器读取的契约：固定二级章节名逐字固定、不得改名或加别名，同名二级标题在每个文件中唯一；`--create-section` 新增的自定义章节与三级及更深层小节同样可由 `--section` 寻址（标题须唯一，重名时用 `父 > 子` 完整路径）。章节内格式由 CLI 生成，调用方只传值，不得手改其他章节。

### 通用头部（所有知识文件）

```markdown
# <标题>

> 适用范围：<环境/集群/命名空间，可多个>
> 最近核验时间：YYYY-MM-DD
> 权威来源：<URL 列表>
> canonical：<domain/path#章节 或 外部系统标识>

## 依赖
- `L1:memory/<topic>.md#<章节>@sha256:<hex>` — 用途：...
- `L2:plans/<scenario>/plan.md#<章节>` — 用途：...（仅 task 可写）
- `Ref:reference/<ref-name>.md#<章节>` — 用途：...
```

- `## 依赖` 是依赖声明的**唯一**位置，格式固化：每个依赖一个 `-`（或 `*`）列表项，`级别:目标[#章节][@sha256:<hex>]` 加 `— 用途`；级别只用 `L1`（memory）、`L2`（plan 章节，仅 task 可写）、`Ref`（外部引用）。文档其他位置出现的类似依赖行一律忽略：只能写入文档唯一的二级 `## 依赖` 章节（同名二级标题重复时视为无依赖声明）；不写 `引用：` 等其他声明形式。`## 依赖` 不进索引，只作机器可读声明（由 CLI `update --add-dep/--remove-dep` 受控增删）。
- `memory/` 第一版不写 `## 依赖`；它的被引用关系由 `impact`/`audit` 反查。
- plan 的 `## 依赖` 只允许 `L1` 与 `Ref`，**禁止 `L2`**；task 按需单向引用 plan 章节，plan 不引用 task。
- `Ref:` 是执行前必须核验的入口；文件头 `> 权威来源：` 是结论出处，二者语义不混用。

### `memory/<topic>.md`（L1，`stable_fact` 或 `runbook`）

`stable_fact`：

```markdown
## 事实
## 约束
## 依据
## 决策记录      （append-only：- YYYY-MM-DD: 结论 + 原因 + 来源）
## 关联          （可选：普通链接，非依赖声明）
```

`runbook`：

```markdown
## 适用场景
## 前置条件
## 操作步骤
## 验证/验收
## 回滚
## 依据
```

- 只在已有可复用、可追溯、已确认的事实时创建；创建时不写空章节占位。
- 核心章节（事实/约束/适用场景/前置条件/操作步骤/验证/回滚/依据）允许替换与删除（删除需 `--yes`，被 `@sha256` 指纹引用时需 `--force`）；`决策记录` 只追加；`依据` 默认只追加。
- 修改核心章节用 `memroute update memory --topic <topic> --section <章节> --replace --from-file/--stdin --expected-hash <hex>`，防止误覆盖；`--replace` 的 body 不得包含标题行（CLI 会自动保留标题），否则报错并提示删除首行标题。

### `tasks/<task-name>/task.md`（L2，低频）

只存任务说明与使用的知识，**不记录进度**：

```markdown
## 依赖          （L1 memory 章节、L2 plan 章节、Ref；按需）
## 目标          （目标、环境、边界与风险）
## 任务拆解      （- [ ] 一步说明；步骤如何进行写在这里）
## 已加载知识    （append-only：- `memory/<topic>.md#章节`：行 X--Y；用途；Ref 核验项与结论）
```

- 修改只经 `memroute update task`：`## 目标` 与 `## 任务拆解` 均用 `--replace`（带 `--expected-hash`）整段改写，`--append` 仅限 append-only 章节（决策记录、已加载知识、Ref 复核记录、batch 记录行），对其他章节会被拒绝；`## 已加载知识` 只追加（`--append` 或 `--append-knowledge`）；`## 依赖` 只用 `--add-dep/--remove-dep [--purpose ...] [--pin]`，不手写依赖行。
- 任务拆解写“做什么、怎么做”的说明；勾选状态、批次时间、推进结果不放这里。

### `tasks/<task-name>/batch.md`（L2，高频，只记录批次与推进结果）

记录每个批次的开始/结束时间与步骤推进结果，**不记录步骤如何执行**（步骤说明在 `task.md`）：

```markdown
# <task-name> 批次与进度

## 状态总览          （由 CLI 依据各批次重算，不手写）

## 批次 1：<标题>
开始时间：YYYY-MM-DD HH:MM
结束时间：-              （未结束为 -）
步骤：<task.md 任务拆解中的步骤名称或编号>
推进结果：-              （如：完成 / 部分完成 / 阻塞：原因）
- YYYY-MM-DD: 记录（可含 request_id、outcome、引用的章节）

## 批次 2：<标题>
...
```

- 每个批次是一个二级标题 `## 批次 N：<标题>`（`N` 由 CLI 递增生成，标题可省略为 `## 批次 N`）；批次可有多个。
- 固定字段（`开始时间`、`结束时间`、`步骤`、`推进结果`）由 CLI 受控更新；其下 `- ` 记录只追加。
- `batch.md` 的创建、字段更新与记录追加只经 `memroute batch`（及 `create task --with-batch`），不得用编辑器/脚本直接改；由 `memroute batch` 维护，不手改字段名：
  - `memroute batch add --domain <ws> --task <t> [--title <标题>] [--step <步骤>] [--started <时间>]`
  - `memroute batch finish --domain <ws> --task <t> --batch <N> [--ended <时间>] [--result <推进结果>]`
  - `memroute batch update --domain <ws> --task <t> --batch <N> [--step <步骤>] [--result <推进结果>]`
  - `memroute batch append --domain <ws> --task <t> --batch <N> --note "<记录>" [--request-id <id> --outcome used]`
  - `memroute batch list --domain <ws> --task <t> [--json]`
  - `memroute batch remove --domain <ws> --task <t> --batch <N> --yes`
- `batch.md` 不写 `## 依赖`；批次删除只删进度，不改 `task.md`。
- `create task --with-batch` 会同时创建 `batch.md` 并直接开启 `批次 1`（含开始时间，`结束时间`/`推进结果` 为 `-`）。

### `plans/<scenario>/plan.md`（L2）

```markdown
## 依赖          （仅 L1 与 Ref）
## 目标
## 前置条件
## 步骤          （有序列表；每步可引用具体 L1 章节）
## 验收标准      （停止条件）
## 回滚/止损
## 风险与授权边界
## Ref 复核记录   （append-only：- YYYY-MM-DD: `Ref:...`；核验项；结论）
```

- 风险高（含 `Ref:` 依赖或 risk high）时 `回滚/止损` 与 `风险与授权边界` 必须非空。
- `## 依赖` 只由 `memroute update plan ... --add-dep/--remove-dep`（`--pin` 可冻结指纹）增删，不手写依赖行；CLI 增删后自动跑 `plan check`，输出 `VALID/CHANGED/BROKEN`；变更后用 `memroute plan rebind` 刷新快照。
- 不建立与 task 的连接，不写 `L2:` 依赖，不记录 task 执行情况。

### `reference/<ref-name>.md`（Ref，每个外部引用一个文件）

```markdown
# <外部引用名称>

> 最近核验时间：YYYY-MM-DD

## 定位          （地址：URL/路径/系统标识；系统或服务名）
## 核验项        （执行前必须确认的点，逐条列出）
## 入口与负责人  （文档入口、负责人/团队）
```

- 只登记核验入口、核验项与最近核验时间；**不缓存网页快照或敏感原文**，真实状态以原始系统为准。
- 依赖方写 `Ref:reference/<ref-name>.md` 或 `Ref:reference/<ref-name>.md#核验项`；`audit --refs` 依据 `最近核验时间` 判断过期。
- 创建与修改只经 `memroute create ref` / `memroute update ref`（章节正文、`--location`、`--check-item`、`--verified-at`），不得直接编辑 `reference/` 文件；核验后由 `memroute update ref --ref <ref-name> --verified-at <日期>` 刷新时间，并在引用方的 `Ref 复核记录`/`已加载知识` 里用 `memroute update ... --append` 追加核验结论。

## 知识写入命令（create / update / delete）

`memory/`、`tasks/`、`plans/`、`reference/` 下文件的内容（章节正文、标题/元数据、依赖声明、`batch.md` 字段）的新增、修改、删除**一律通过 `memroute` 命令**完成：不得用编辑器、`sed`、`cat >`、脚本或 `apply_patch` 直接改这些知识文件，也不得绕开 CLI 自行拼装章节或依赖行。唯一例外是初始化步骤创建 `AGENTS.md`、`memroute.toml`、`.gitignore` 及目录（这些不是受管知识文件）；`AGENTS.md` 规则变化时可手工修改，但不得写入依赖知识文件的内容。CLI 当前不会拒绝绕过它的编辑，因此这是调用方必须遵守的治理约束：直接用编辑器改的文件会跳过章节/依赖校验、`--expected-hash` 乐观锁与自动 `index`/`plan check`，并让事件日志缺失对应记录。所有写命令默认在**同一 domain 根目录与同一事件日志**下运行，写后自动 `index` 并输出新 `file_hash`（整文件）与 `section_hashes`（各章节 `section_hash`）；事件日志只记命令、domain、类型、路径哈希与动作，不记正文。

| 知识项 | create | update | delete |
|---|---|---|---|
| memory | `create memory --domain <ws> --topic <topic> --kind stable_fact\|runbook --review-source <task.md#章节> [--source <URL>...] [--scope ...] [--verified-at <日期>]` | `update memory --domain <ws> --topic <t> [--section <章节> --replace/--append --from-file/--stdin [--expected-hash <hex>]] [--title/--scope/--verified-at/--source/--canonical ...]` | `delete memory --domain <ws> --topic <t> [--section <章节>] [--dry-run] [--yes] [--force]` |
| task | `create task --domain <ws> --task <t> [--goal ...] [--risk low\|normal\|high] [--with-batch]`，同时建 `scripts/<t>/` | `update task --domain <ws> --task <t> [--section <章节> --replace/--append --from-file/--stdin [--expected-hash <hex>]] [--append-knowledge <行>...] [--add-dep/--remove-dep [--purpose ...] [--pin]] [--title/--scope/--verified-at/--source/--canonical ...]` | `delete task --domain <ws> --task <t> [--dry-run] [--yes] [--force] [--with-batch] [--with-scripts]`，**默认只删 `task.md`**，`batch.md` 与 `scripts/` 需显式参数 |
| plan | `create plan --domain <ws> --scenario <s> [--goal ...]` | `update plan --domain <ws> --scenario <s> [--section <章节> --replace/--append --from-file/--stdin [--expected-hash <hex>]] [--add-dep/--remove-dep [--purpose ...] [--pin]]`（拒绝 `L2:`，依赖变动后自动 `plan check`） | `delete plan --domain <ws> --scenario <s> [--dry-run] [--yes] [--force]`，同时清理 `.memroute/plan-state/` 对应快照 |
| ref | `create ref --domain <ws> --ref <ref-name> --title <名称> --location <URL/路径> [--check-item ...] [--owner ...]` | `update ref --domain <ws> --ref <ref-name> [--section <章节> --replace/--append ...] [--location ...] [--check-item ...] [--verified-at <日期>]` | `delete ref --domain <ws> --ref <ref-name> [--dry-run] [--yes] [--force]` |

写入规则：

- 路径固定：`memory/<topic>.md`、`tasks/<task-name>/task.md`、`tasks/<task-name>/batch.md`、`plans/<scenario>/plan.md`、`reference/<ref-name>.md`；`create` 时文件已存在即报错，目录不存在则创建。
- `update --section` 只允许模板中约定的章节；未知章节需 `--create-section`，否则报错并列出可用章节。写前解析文件确认章节唯一、`--expected-hash` 一致；写后重解析确认只改动目标章节。`--expected-hash` 取章节正文（标题行起、去除尾部空行）的 `sha256`，与 `route`/`list` 输出的 `section_hash` 一致（不是整文件的 `file_hash`）。凡 `--replace` 修改已有章节，都必须带 `--expected-hash`（CLI 目前把它当可选校验，这里作为治理要求强制执行，避免并发/误覆盖）。
- `## 依赖` 只作机器可读声明，不进索引；增删只经 `memroute update ... --add-dep/--remove-dep [--purpose ...] [--pin]`，不得手工编辑依赖行；依赖状态只通过 `memroute route` 的 `dependencies`、`memroute plan check` 与 `memroute audit --fingerprints` 查看。
- `delete` 默认 `--dry-run`：列出引用方与将变为 `BROKEN` 的 `## 依赖` 声明；执行需 `--yes`；目标被 `@sha256` 指纹引用时需 `--force`。删除不级联修改引用方，由 `plan check`/`audit` 报 `BROKEN` 后人工用 `plan rebind` 或 `update ... --remove-dep/--add-dep` 更新依赖（不手改引用方文件）。
- 追加类章节（`决策记录`、`已加载知识`、`Ref 复核记录`、`batch.md` 记录行）只允许追加，不得替换。
- 正文通过 `--from-file`/`--stdin` 传入，不放在命令行参数里；不得写入密码、Cookie、Token、私钥、个人数据、内部地址或完整敏感请求体。
- 创建 `memory` 前须有人确认 `review` 候选（或等价的人工确认）：可复用、正确、有权威来源；`create memory` 必须带 `--review-source <task.md#章节>` 记录出处（缺省报错），`--source <URL>` 记录权威来源。`review` 只出候选、不改文件，不得把 task 观察自动提升为 memory。

## 知识维护流程

- 通过 `memroute create/update/delete/batch` 写入的知识文件会自动 `index` 并输出新 `file_hash` 与各章节 `section_hash`；不得手工改文件来绕过写入命令。若在异常情况下（如修复误操作、恢复备份）不得不手工改动知识文件，改完必须运行 `memroute index`、`memroute plan check`（plan）与 `memroute audit --fingerprints --json`，确认索引与依赖状态一致；source hash 会跳过未变化的输入。
- `AGENTS.md` 只在规则变化时修改，不得随知识新增/删除、任务进度、命令变化而改动；修改前核对“AGENTS.md 自检”。
- 修改长期知识后，执行 `memroute impact <domain>/<path> --json`，检查受影响的索引片段；删除 memory/plan/ref 章节或被引用的文件前，先 `memroute delete ... --dry-run` 查看引用方与 `BROKEN` 列表。
- 依赖声明变化后（`## 依赖` 增删通过 `update --add-dep/--remove-dep`、目标章节改名通过 `update`/`delete`）运行 `memroute plan check --domain <ws> <scenario>`（plan）与 `memroute audit --fingerprints --json`（全部 domain 文档的 `## 依赖` 声明），确认 `VALID`/`CHANGED`/`BROKEN` 状态；`plan check` 退出码 2（`CHANGED`/`BROKEN`）时用 `plan rebind` 或 `update --add-dep/--remove-dep` 修复。
- 定期或实质更新后执行 `memroute audit --json`，检查引用的断链和规模阈值。因 `AGENTS.md` 不再维护知识导航，`audit` 报出的 `un_routed_memory_files` 属预期提示（无导航行引用 `memory/` 文件），不作为缺陷处理；需要确认知识可检索时，用 `memroute list --domain <domain>` 查看全部知识或用 `route` 做召回验证。
- 需要冻结某个知识点时，用 `memroute update task|plan ... --add-dep '<级别:目标#章节>' --pin [--purpose <用途>]` 在唯一的二级 `## 依赖` 章节的声明列表项上写入内联指纹（渲染为 ``- `L1:memory/x.md#标题@sha256:<hex>` — 用途``，`sha256:` 前缀可省；hex 取 `memroute list --domain <domain> '<domain>/<path>#<heading>' --json` 的 `section_hash`；已有依赖需改指纹时用 `--remove-dep` 再 `--add-dep --pin`，不要手改声明行）；`audit --fingerprints --json` 对全部 domain 文档的 `## 依赖` 声明校验该指纹，输出 `checked/valid/changed/broken`，任一 `CHANGED`/`BROKEN` 时退出码为 2。`plans/<scenario>/plan.md` 的 `## 依赖` 声明同样支持内联指纹：`plan check` 以声明内联指纹优先于 `.memroute/plan-state` 快照（一致为 `VALID`，内容变化为 `CHANGED`，目标不可解析为 `BROKEN`）；内联指纹与目标 body 不一致时须更新声明或用 `plan rebind` 刷新。写在 `## 依赖` 之外的依赖行不参与任何检查（`plan check`/`audit`/`route` 均不读取）。
- 任务结束后执行 `memroute review --domain <domain> --task <task-name> --json`；该命令只提出候选（不修改文件），必须由人工确认可复用性、正确性和权威来源后，才用 `memroute create memory`/`update memory` 写入 `memory/`（并记录 `--source`）；不得直接写 `memory/` 文件。规则变更才更新 `AGENTS.md`。`review` 读取 `task.md`/`batch.md` 中带确认性措辞和来源的章节作为候选启发式。
- 需要保护专有实体词（Appkey、Topic、脚本名）或在查询时扩展同义词时，用 `vocab add --kind entity|synonym ... --source <出处>` 维护 `.memroute/vocab/dictionaries.json`；词典只通过 `vocab` 命令修改，变更后 CLI 自动按需重建索引。
- domain 增长与拆分：新增 domain 用 `memroute init --root <workspace-root> --domain <name>`（注册并生成目录与 `AGENTS.md` 骨架）；拆分 domain 由 Agent 评估并执行：按归属用 `memroute create/update/delete` 把任务记录与知识迁移到新 domain，更新 `memroute.toml`，重建索引，并在任务记录中留下迁移说明、向用户报告。
- 需要收窄索引范围时，在 `memroute.toml` 的 domain 中声明 `index_patterns`，按“先允许后拒绝”匹配（`!pattern` 为拒绝，glob 可用）；省略时默认覆盖 `AGENTS.md`、`memory/`、`tasks/`、`plans/`、`reference/`。

### AGENTS.md 自检

初始化完成和每次修改 `AGENTS.md` 后逐项核对，`audit` 不检查这些项，只能手工或脚本核对：

1. 九个必需二级标题全部存在且逐字一致：`## 概述`、`## 对象约束`、`## 行为指引`、`## 知识定位与存放规则`、`## 知识文件章节模板`、`## 知识分层与渐进式加载`、`## 知识维护与写入边界`、`## 小规模治理边界`、`## 工作范围`。写成“知识分层（L0--L3）”“MemRoute 使用”这类近似名都算缺失。
2. `AGENTS.md` 只维护知识库规则/边界/检索方法，保持简短，不写路由、清单或摘要信息：全文不得出现 `## 知识导航`、`## 知识导航补充`、`## 导航`、`## MemRoute 检索与维护` 等承载路由表或命令清单的标题，也不得写入“主题 → 知识文件 → Ref 边界”之类的大段导航文本；不得点名具体 `memory/<topic>.md`、`tasks/<task>/task.md`（`batch.md`）、`plans/<scenario>/plan.md`、`reference/<ref>.md` 文件或列出其主题、摘要、结论、章节现状；不得写入任务/批次进度、成员或环境取值、索引/统计数字、可变命令参数全集。示例只能用占位名（`<topic>`、`<task-name>`、`<scenario>`、`<ref-name>`）。知识一律通过 `memroute route` 检索、为空时用 `memroute list` 列出。`## 行为指引` 只写“何时、如何检索”和硬规则，不写完整命令模板（命令用 `memroute --help` 或 `memroute list` 的结果为准）；且必须包含 MCP 注册提示（把 memroute 放进 Agent 的 MCP 工具配置，未注册时明确提示用户）与 feedback 维护清单（memory / vocab / domain 三类分级，见“任务开始流程”与“知识维护流程”）。
3. `## 知识文件章节模板` 至少含：memory（stable_fact/runbook）、task、batch、plan、ref 的固定二级章节名，`## 依赖` 的写法与三级别（L1/L2/Ref）及 plan 禁止 `L2` 的规则，追加型章节清单（决策记录、已加载知识、Ref 复核记录、batch 记录行）。
4. `## 知识维护与写入边界` 至少含：**受管知识文件（`memory/`、`tasks/`、`plans/`、`reference/`）的内容、依赖与删除一律经 `memroute create/update/delete/batch` 写入、不得用编辑器/脚本直接改**（含依赖只用 `--add-dep/--remove-dep`、检查只用 `plan check`/`audit`/`route`）、`memroute create/update/delete/batch` 的用途与受控章程（`--section`、`--expected-hash`、`--from-file/--stdin`）、`delete` 默认 `--dry-run` + `--yes` + 被指纹引用时 `--force`、`delete task` 默认只删 `task.md`（`--with-batch`/`--with-scripts` 显式删除）、`review` 只出候选需人工确认、实体词（Appkey、Topic、脚本名）与查询同义词只通过 `memroute vocab add --kind entity|synonym <terms> --source <出处>` 维护（词典文件不得手工编辑）、写后 `index`/`plan check`/`audit --fingerprints`。
   `## 知识文件章节模板` 至少注明：`## 依赖` 只能经 `memroute update ... --add-dep/--remove-dep` 增删（`--pin` 冻结 `@sha256` 指纹），不得手写依赖行。
5. `memory/` 每新增一个文件，运行 `index` 后用 `memroute list --domain <domain>` 确认该文件已被索引并可列出（或 `route` 能召回）；`audit` 报 `un_routed_memory_files` 属预期提示，不要求补导航行。

### 执行记录分析

使用 `analyze` 汇总同一事件日志中的命令耗时、路由覆盖、l1/l2/ref 候选量、反馈分布与按知识类型的 `used` 数量，并输出基于数据质量、反馈覆盖、高风险 Ref 返回和反馈区分度的有效性结论。它仅读取本地脱敏事件日志，不会写入新事件：

```bash
memroute --root <workspace-root> analyze --json
memroute --root <workspace-root> analyze --domain <domain> --json
```

优先关注 `data_quality.malformed_line_count`、`feedback_route_coverage_percent`、`used_candidate_rate_among_judged_percent` 与 `conclusion`。当结论为 `insufficient_data`、`early_signal`、`insufficient_discrimination` 或 `needs_attention` 时，不应据此认定检索质量已达标；应继续以实际判断结果回填 `background`、`rejected` 或 `needs-ref`，并修复日志完整性或高风险 Ref 覆盖问题。只有 `effective` 且有足够样本与反馈覆盖时，才表示当前记录支持正向有效性结论。

## Task 文件模板

```markdown
# [任务名称]

> 适用范围：[环境/集群]
> 最近核验时间：YYYY-MM-DD
> 风险边界：normal | high
> 权威来源：[URL]

## 依赖
- `L1:memory/<topic>.md#<章节>@sha256:<hex>` — 用途：...
- `L2:plans/<scenario>/plan.md#步骤` — 本任务按需引用的 plan 章节
- `Ref:reference/<ref-name>.md#核验项` — 执行前核验

## 目标
[目标、环境、边界与风险]

## 任务拆解
- [ ] 子任务 1（写做什么、怎么做）
- [ ] 子任务 2

## 已加载知识
- `memory/<topic>.md#<章节>`：行 X--Y；用途：...；Ref 核验项与结论：...
```

进度、批次开始/结束时间与推进结果只写在同目录 `tasks/<task-name>/batch.md`（由 `memroute batch` 维护），不写入 `task.md`，也不在 `task.md` 追加进度记录。

## 小规模升级边界

当前以 Tantivy 的标题级全文、实体和路径检索为主，不建设服务化 RAG。只有在 `memory/` 超过约 30 个主题、任务反复需要检查超过 8 个候选片段、跨 domain 成为常态，或 MemRoute 无法稳定处理同义表达时，再评估加入语义召回或服务化混合检索。
