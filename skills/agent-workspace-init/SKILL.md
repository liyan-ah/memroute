---
name: agent-workspace-init
description: 初始化 Agent workspace，建立知识分层、任务空间和 MemRoute 本地检索。当用户提到“AGENT workspace 初始化”时触发。
---

# Agent Workspace 初始化与知识治理

## 触发条件

当用户输入包含“AGENT workspace 初始化”时执行本 Skill。

## 目标与原则

建立可持续维护的任务空间：知识可以增长，但每次任务只装配经过路由的最小证据上下文。

- `AGENTS.md` **只维护规则，不维护知识导航**；`memory/` 保存已确认、可复用、可追溯的长期知识；`tasks/` 保存任务过程、证据和产物。
- 知识导航一律通过 `memroute route` 检索；`route` 返回为空时，用 `memroute list` 列出该 workspace 的所有知识作为兜底，再按需阅读、回填 `feedback`。
- 每项关键事实只保留一个 canonical 来源；源码、OpenAPI、运行平台、工单和其他外部系统仍是原始权威来源。
- 临时观察、命令输出、备份、生成物和未确认推断留在任务目录，不能直接提升为长期事实。
- 不记录密码、Cookie、Token、私钥、个人数据、内部地址或完整敏感请求体。
- MemRoute 只提供候选证据和路由计划；索引与本地事件日志可删除、可重建，不能取代源文件或权威系统。

## 目录结构

```text
<collection-root>/
├── memroute.toml
├── .gitignore
├── <workspace>/
│   ├── AGENTS.md
│   ├── memory/
│   ├── tasks/<task-name>/task.md
│   ├── plans/<scenario>/plan.md
│   ├── reference/
│   └── scripts/<task-name>/
└── .memroute/                  # 索引、manifest、事件日志、词典、plan-state
```

`<collection-root>` 是多个可选 workspace 的注册根目录；`.memroute/` 保存 Tantivy 索引、manifest、事件日志、词典与 plan 快照，属于派生物，必须由 `.gitignore` 忽略。

## 五类信息与加载策略

| 类型 | 定义 | 默认位置 | 加载策略 |
|---|---|---|---|
| 全局规则 | 安全约束、目录规范、代码引用规范、工作边界 | `AGENTS.md` | L0；每次任务加载，保持简短 |
| 路由知识 | 主题入口、适用条件、跨 workspace 边界 | 不落盘：由 `memroute route` 检索；为空时用 `memroute list` 兜底 | L1/L2；`memory/` 建为 `stable_fact`/`runbook`，`tasks/`、`plans/` 建为 `task_experience`/`plan` |
| 可复用长期知识 | 已确认的稳定事实、约束、操作手册与决策结论 | `memory/` | L1；索引为 `stable_fact` 或 `runbook` |
| 任务过程与产物 | 临时观察、任务拆解、证据、备份、脚本和生成物 | `tasks/`、`scripts/` | 当前任务默认加载；历史任务按需检索为 `task_experience` |
| 权威外部来源（Ref，原 L3） | 源码、OpenAPI、平台页面、运行数据和工单 | 源文档中的 URL、路径或锚点 | Ref；索引为核验入口，不缓存敏感原文 |

## 初始化步骤

1. 确认 collection 根目录、workspace 名称、初始任务、环境、风险边界和允许的跨 workspace 关系；信息缺失时询问用户。
2. 创建每个 workspace 的 `memory/`、`tasks/`、`scripts/`，以及初始任务的同名 `tasks/<task-name>/`、`scripts/<task-name>/`。
3. 创建简短的 `AGENTS.md`，其中至少包含以下八个二级标题，表头逐字一致，不得改名或合并：

   | 必需二级标题 | 内容要求 |
   |---|---|
   | `## 概述` | 本 workspace 的定位与范围 |
   | `## 对象约束` | 目录、命名、引用与对象边界规则 |
   | `## 行为指引` | 开工前先定归属、未经真实验收不得声称完成等硬规则 |
   | `## 五类信息与存放规则` | 全局规则、路由知识、长期知识、任务过程、权威外部来源五类信息的存放位置 |
   | `## 知识分层与渐进式加载` | L0/L1/L2/Ref 分层、加载策略；跨 workspace 边界可作为其下三级标题 |
   | `## MemRoute 检索与维护` | 命令模板、feedback 五档判定表、指标口径、`route` 为空时 `list` 兜底的检索流程（见“任务开始流程”） |
   | `## 小规模治理边界` | 何时评估语义召回或混合检索升级 |
   | `## 工作范围` | 本 workspace 负责与不负责的对象 |

   “简短”只约束规则正文；`## MemRoute 检索与维护` 属操作约定，允许带表格与命令块，不得因精简而省略。涉及代码级约定时另加 `## 代码引用规范`。

   **AGENTS.md 只维护规则，不维护知识导航**：不得在 `AGENTS.md` 中写入“知识导航表”、主题 → 知识文件 → Ref 边界之类的大段导航文本，也不得使用 `## 知识导航`、`## 知识导航补充`、`## 导航` 等标题承载路由表。知识导航一律通过 `memroute route` 检索（`memory/` 的 `stable_fact`/`runbook` 与 `tasks/`、`plans/` 的 `task_experience`/`plan` 都是召回候选）；`route` 返回为空时，用 `memroute list --workspace <workspace>` 列出该 workspace 的全部知识再按需阅读。`AGENTS.md` 只写“何时、如何检索”，不写“知识在哪”。
4. 在 `<collection-root>/memroute.toml` 注册每个 workspace；根 `.gitignore` 必须忽略 `.memroute/`。
5. 只在已有可复用且可追溯事实时建立 `memory/` 内容；不要为占位创建空知识文件。
6. 在 `tasks/<task-name>/task.md` 记录目标、拆解、环境、风险边界和已加载知识。

最小 `memroute.toml` 结构如下，workspace 名称与路径必须由当前用户的 collection 决定：

```toml
index_dir = ".memroute/index"
manifest_path = ".memroute/manifest.json"
ignore_paths = ["backups", "generated", "data", ".memroute", ".git"]

[[workspace]]
name = "example-workspace"
path = "example-workspace"
enabled = true
```

## 使用本仓库的 MemRoute

令 `<memroute-repository>` 为本仓库克隆路径，`<collection-root>` 为目标 collection 根目录。日常检索优先使用已安装且位于 `PATH` 的 CLI：

```bash
memroute --root <collection-root> index
```

若当前目录就是 `<collection-root>`，可以省略 `--root <collection-root>`：

```bash
memroute index
```

仅在首次安装或升级可执行文件，以及开发、调试或验证尚未安装的仓库源码时，使用：

```bash
cargo run --manifest-path <memroute-repository>/Cargo.toml -- --root <collection-root> <command>
cargo install --path <memroute-repository> --force
```

不得手动加载、复制或提交 `target/` 编译产物；Cargo 将其作为本地构建缓存管理。

### 本地事件日志与反馈

MemRoute 默认在 `<collection-root>/.memroute/events.jsonl` 追加本地 JSONL 调用事件；该文件是派生数据，必须被忽略且不得上传。可用 `--event-log <local-jsonl>` 改用另一本地日志，或用 `--event-log off` 关闭记录；关闭后不能使用 `feedback`。

事件仅记录命令、耗时、索引指纹、workspace/scope、风险、候选 `chunk_id`、排名/类型，以及哈希化的 `task-id`/intent。不得记录任务摘要、查询、实体、环境值、路径、标题、正文、URL 或任何敏感数据。

`route` 默认返回 `request_id` 和每个候选的 `chunk_id`（字段分 `l1_context` / `l2_context` / `refs`）。Agent 或调用方仅在实际阅读并判断候选后，通过 `memroute feedback` 更新使用记录，并使用**同一 collection 根目录和同一事件日志**回填。ID 必须从该次 route 输出的 `l1_context` / `l2_context` / `refs` 原样取得，不得引用其他 route、重建后的检索结果或自行推导的 ID。相同 `request_id`、相同 outcome 的多个候选优先合并为一条命令并重复 `--chunk`，避免 `&&` 链中前一条失败阻断后续记录；回填后检查 JSON 输出：

```bash
memroute --root <collection-root> feedback --request-id <request-id> --chunk <chunk-id-1> --chunk <chunk-id-2> --outcome used --json
```

等价的免抄写方式（`--chunk` 的值支持裸 rank（l2）、`l1:N`、`l2:N`、`ref:N`；`l3:N` 为 `ref:N` 的弃用别名；每个 `--chunk` 可用逗号分隔多个值）：

```bash
# 按 rank 引用：裸 N 为 l2_context 第 N 名；l1:N / ref:N 分别指向 l1_context / refs 第 N 名
memroute --root <collection-root> feedback --request-id <request-id> --chunk 1,l2:2,l1:1,ref:1 --outcome used --json
# Ref 下钻：needs-ref（needs-l3 为弃用别名）
memroute --root <collection-root> feedback --request-id <request-id> --chunk ref:1,ref:2 --outcome needs-ref --json
# 从文件读取 ID（一行一个；空行与 '#' 注释忽略）
memroute --root <collection-root> feedback --request-id <request-id> --chunk-ids-file <path> --outcome used --json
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

`chunk_id` 是长十六进制串，人工抄写容易出错；报错会同时列出该 route 的可用候选与最近邻提示（`edit distance`）。优先用 `--chunk` 的 rank 形式（如 `l1:1`、`l2:2`、`ref:1`）或把 `route` 的整个 JSON 重定向到任务目录下的文件后用 `--chunk-ids-file` 回填，避免手工转录：

```bash
memroute --root <collection-root> route "..." --workspace <workspace> --limit 3 --json > tasks/<task-name>/route-<request-id>.json
python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d["request_id"]); [print(c["chunk_id"]) for k in ("l1_context","l2_context","refs") for c in d.get(k, [])]' tasks/<task-name>/route-<request-id>.json > tasks/<task-name>/feedback-chunk-ids.txt
memroute --root <collection-root> feedback --request-id <request-id> --chunk-ids-file tasks/<task-name>/feedback-chunk-ids.txt --outcome used --json
```

## 任务开始流程

1. 创建当前任务的 `tasks/<task-name>/`、`scripts/<task-name>/` 与 `task.md`。
2. 读取所属 workspace 的 L0 `AGENTS.md`，从任务请求提取 L1：目标、实体、环境、动作、生命周期与风险。
3. 运行 `index`，再执行以下路由命令，获取最多 3--8 个证据片段：

```bash
memroute --root <collection-root> route "<task-summary>" --workspace <workspace> --intent <action> --entity <entity> --environment <environment> --limit 3 --task-id <task-name> --json
```

`--workspace` 可重复以包含多个 workspace；省略时检索全部已启用 workspace。`--lookup` 为点位查询模式（不做计划策略与依赖装配，limit 1--64）。

   若 `route` 的 `l1_context`、`l2_context`、`refs` 全为空（或召回明显不相关），不要回头依赖 `AGENTS.md` 的导航表，改用 `list` 列出该 workspace 的全部知识，再从中挑选候选并阅读：

   ```bash
   memroute --root <collection-root> list --workspace <workspace> --json
   # 只需路径清单时
   memroute --root <collection-root> list --workspace <workspace> --paths-only
   # 需要摘要/详情时
   memroute --root <collection-root> list --workspace <workspace> --detail --json
   ```

   `list` 支持 `workspace`（列出 workspace 全部）、`path`（列出某目录）与 `#heading`（列出某标题）目标。`route` 为空时按 `blocked` 回填 `feedback` 并在 `task.md` 记录兜底所用的 `list` 目标；若 `route` 有候选但未采用，按 `rejected`/`background`/`needs-ref` 回填，不得跳过。
4. 按路由输出中的 `path`、`heading_path` 与行号读取源内容；`l1_context`（稳定事实/手册）优先于 `l2_context`（任务经历/计划）。
5. 涉及生产变更、权限、删除、迁移、数据一致性或其他高风险行为时，必须添加 `--risk high`，并读取返回的 `refs`（Ref 外部权威）入口、核验原始系统后再执行。
6. 在 `task.md` 的“已加载知识”记录实际采用的文件路径、章节/行号和 Ref 核验来源；每次 `route` 返回 `request_id` 后**本轮必须回填一次** `feedback`（按上节五档口径），在 `task.md` 记录对应的 `request_id` 与 outcome。一次 route 都没回填视为任务未完成。

## 知识维护流程

- 更新 `memory/`、`AGENTS.md` 或任务记录后运行 `index`；source hash 会跳过未变化的输入。
- 修改长期知识后，执行 `impact <workspace>/<path> --json`，检查受影响的索引片段。
- 定期或实质更新后执行 `audit --json`，检查引用的断链和规模阈值。因 `AGENTS.md` 不再维护知识导航，`audit` 报出的 `un_routed_memory_files` 属预期提示（无导航行引用 `memory/` 文件），不作为缺陷处理；需要确认知识可检索时，用 `memroute list --workspace <workspace>` 查看全部知识或用 `route` 做召回验证。
- 任务结束后执行 `review --workspace <workspace> --task <task-name> --json`；该命令只提出候选，必须由人工确认可复用性、正确性和权威来源后，才更新 `memory/` 或 `AGENTS.md`。
- 需要保护专有实体词（Appkey、Topic、脚本名）或在查询时扩展同义词时，用 `vocab add --kind entity|synonym ... --source <出处>` 维护 `.memroute/vocab/dictionaries.json`；词典只通过 `vocab` 命令修改，变更后 CLI 自动按需重建索引。
- 需要收窄索引范围时，在 `memroute.toml` 的 workspace 中声明 `index_patterns`，按“先允许后拒绝”匹配（`!pattern` 为拒绝，glob 可用）；省略时默认覆盖 `AGENTS.md`、`memory/`、`tasks/`、`plans/`、`reference/`。

### AGENTS.md 自检

初始化完成和每次修改 `AGENTS.md` 后逐项核对，`audit` 不检查这些项，只能手工或脚本核对：

1. 八个必需二级标题全部存在且逐字一致：`## 概述`、`## 对象约束`、`## 行为指引`、`## 五类信息与存放规则`、`## 知识分层与渐进式加载`、`## MemRoute 检索与维护`、`## 小规模治理边界`、`## 工作范围`。写成“知识分层（L0--L3）”“MemRoute 使用”这类近似名都算缺失。
2. `AGENTS.md` 只维护规则、不维护知识导航：全文不得出现 `## 知识导航`、`## 知识导航补充`、`## 导航` 等承载路由表的标题，也不得写入“主题 → 知识文件 → Ref 边界”之类的大段导航文本；知识一律通过 `memroute route` 检索、为空时用 `memroute list` 列出。
3. `## MemRoute 检索与维护` 至少含：`index` / `route` / `list` / `feedback` 命令模板（`--event-log off`、`--chunk` 五类取值）、五档 outcome 判定表、“所有 outcome 都要通过 `--chunk` 或 `--chunk-ids-file` 提供候选”的实测限制，以及“`route` 返回为空时用 `list` 兜底”的检索流程。
4. `memory/` 每新增一个文件，运行 `index` 后用 `memroute list --workspace <workspace>` 确认该文件已被索引并可列出（或 `route` 能召回）；`audit` 报 `un_routed_memory_files` 属预期提示，不要求补导航行。

### 执行记录分析

使用 `analyze` 汇总同一事件日志中的命令耗时、路由覆盖、l1/l2/ref 候选量、反馈分布与按知识类型的 `used` 数量，并输出基于数据质量、反馈覆盖、高风险 Ref 返回和反馈区分度的有效性结论。它仅读取本地脱敏事件日志，不会写入新事件：

```bash
memroute --root <collection-root> analyze --json
memroute --root <collection-root> analyze --workspace <workspace> --json
```

优先关注 `data_quality.malformed_line_count`、`feedback_route_coverage_percent`、`used_candidate_rate_among_judged_percent` 与 `conclusion`。当结论为 `insufficient_data`、`early_signal`、`insufficient_discrimination` 或 `needs_attention` 时，不应据此认定检索质量已达标；应继续以实际判断结果回填 `background`、`rejected` 或 `needs-ref`，并修复日志完整性或高风险 Ref 覆盖问题。只有 `effective` 且有足够样本与反馈覆盖时，才表示当前记录支持正向有效性结论。

## Task 文件模板

```markdown
# [任务名称]

## 状态
[未开始 / 进行中 / 已完成 / 已搁置]

## 目标
[目标、环境、边界与风险]

## 已加载知识
- `memory/<topic>.md`：第 N 节（行 X--Y）；用途：...
- [权威来源标题](https://example.com)：核验项：...

## 拆解
- [ ] 子任务 1
- [ ] 子任务 2

## 记录
- YYYY-MM-DD: [进展、证据、决策与 MemRoute 审计/复盘结果]
```

## 小规模升级边界

当前以 Tantivy 的标题级全文、实体和路径检索为主，不建设服务化 RAG。只有在 `memory/` 超过约 30 个主题、任务反复需要检查超过 8 个候选片段、跨 workspace 成为常态，或 MemRoute 无法稳定处理同义表达时，再评估加入语义召回或服务化混合检索。
