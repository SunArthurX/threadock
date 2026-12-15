# WorkBuddy 接入设计（threadock 新增只读来源）

日期：2026-12-14 · 状态：已实施（2026-12-15，分支 `feature/workbuddy-adapter`，未合并、未发版；实施与设计的差异见实施计划末尾的「实施偏离记录」）· 发版：未定

## 背景与目标

WorkBuddy（腾讯桌面 Agent，本机 v5.13.1，Electron，bundle `com.tencent.workbuddy.mac`）把会话
转录存为追加式 JSONL，并用一个 SQLite 库做会话索引。目标：threadock 以**只读被动导入**方式
新增 WorkBuddy 来源——启动 auto_sync 自动拉取、导入面板列出与单条导入、来源徽章与筛选、
搜索、ContextView 全保真上下文（思考过程 / 系统注入 / 工具完整输出）。

## 范围

- **范围内**：发现、解析、导入、auto_sync、来源标识与文案、端到端测试、README（EN + zh-CN）
- **范围外**（本次不做）：
  - ops 用量采集（token / 成本 / 上下文窗口面板）。WorkBuddy 每个模型步都带 usage，
    后续可单独加采集器（采集器直接读源文件，不依赖本次适配器）
  - Live Board 实时探测、handoff 写回
  - `transport='cloud'` 的云端会话（没有本地转录，无法导入）
  - 其它来源的任何改动——不修、不重构 sun-harness 及既有适配器
  - 发版（版本号、推送、tag）：实现并通过验证后另行确认

## 数据源事实（本机实测，2026-12-14）

- 数据根目录解析（读自 app.asar 内的 `resolveConfigDir`，空串环境变量视为未设置）：
  `$WORKBUDDY_CONFIG_DIR` → `$CODEBUDDY_CONFIG_DIR` → `~/($WORKBUDDY_DATA_FOLDER_NAME | .workbuddy)`
- 转录文件：`<root>/projects/<cwd 把 / 替换成 ->/<session-uuid>.jsonl`，本机 41 个 / 约 13 MB。
  同目录的 `<id>.acp-session.json`、`<id>.file-rollback.ndjson`、`<id>/tool-results/*.txt`
  与转录无关；图片不内联，引用 `~/.workbuddy/blobs` 下的文件
- 索引库：`<root>/workbuddy.db`（SQLite，WAL，应用运行期间持续写入）。`sessions` 表的
  `id` 等于转录文件名；相关列：`title`、`custom_title`、`model`、`created_at`（Unix 毫秒）、
  `deleted_at`（NULL 或 -1 = 未删，时间戳 = 已删）、`transport`（`local` | `cloud`）
- 行类型 9 种，`timestamp` 为 Unix 毫秒，模型与 usage 在 `providerData` 里：

| 行类型 | 本机行数 | 说明 |
|---|---|---|
| `message` | 447 | `role` 为 user / assistant；`content` 是块数组（`input_text` / `output_text` / `input_image` / `image_blob_ref`） |
| `reasoning` | 469 | `rawContent[].text` |
| `function_call` | 1248 | `callId`、`name`、`arguments`（JSON 字符串，参数名与 Claude Code 工具同名） |
| `function_call_result` | 1237 | `callId`、`status`、`output`（`{text}`、字符串或 `[{text}]`） |
| `file-history-snapshot` | 247 | 文件备份快照 |
| `session-meta` | 111 | `meta["codebuddy.ai/sessionTitle"][].aiTitle`；`contextWindow` 为上下文压缩标记 |
| `ai-title` | 24 | `aiTitle` |
| `acp-terminal-state` | 19 | 轮次终止原因 |
| `context-usage` | 19 | 上下文占用分解 |

- 格式随版本演进：usage、`ai-title`、`context-usage`、`acp-terminal-state` 只在新版本会话
  出现（41 个会话里 24 个有 `ai-title`），全部按可选处理
- 标题的权威来源是索引库：40 个有效本地会话标题全在 `sessions` 表；其中 17 个转录文件里
  没有标题，4 个是用户在 WorkBuddy 里改过名、与文件内 `ai-title` 不同
- 用户消息：真实提问 100% 包在 `<user_query>…</user_query>` 里（85/85），外面拼着约 11 KB 的
  `<system-reminder data-role="user-context|additional-data|current-context">` 环境上下文，
  16 条的 `<user_query>` 内部还嵌着提醒块；`providerData.isMeta` 的是 `<task-notification>`
- 没有子任务父子链；`DeferExecuteTool{toolName, params}` 是 MCP / 插件工具的延迟执行包装
- 本机 41 个转录文件中，1 个属于 WorkBuddy 侧已删除的会话（文件仍在磁盘）

## §1 发现层

- `discover_sessions(root)`：扫描 `<root>/projects/*/` 下一层的 `*.jsonl`（0 字节跳过），
  会话 id 取文件名去扩展名，按文件 mtime 降序。`projects` 目录不存在 → 空列表（非错误）
- 轻量扫描每个文件：只解析 `ai-title` 与 `session-meta` 行；消息数用子串计数
  （含 `"role"` 的行），仅面板展示用，容许极小概率误报
- `session_index(root)`：以只读模式打开 `workbuddy.db`，读 `sessions` 表的
  `id / title / custom_title / model / created_at / deleted_at`，按列名取值
- 已删除会话（`deleted_at` 非空且 ≠ -1）不进入发现结果
- 标题优先级：`custom_title` > `title` > 文件内 `ai-title`（`ai-title` 行后发覆盖先发，缺则取
  `session-meta` 的 `sessionTitle`）> 空
- `DiscoveredSession` 字段：`session_id`、`title`（上述生效标题，可为空串）、
  `title_from_index`（标题是否来自索引库）、`message_count`、`created_at_ms`
  （索引 `created_at` 优先，否则首行 `timestamp`）、`file_path`、`size_bytes`、`mtime_ms`

`title_from_index` 为真当且仅当标题取自索引库的 `custom_title` 或 `title`。它的用途：
auto_sync 的「源侧改名传播」只对索引库给出的标题生效。索引库暂时不可用时标题会退回
文件内 `ai-title`（与改名后的标题不同），若参与比对会把已改名的标题刷回去、下次又刷回来。

## §2 解析与映射

`parse_session(root, file_path)` → `RawConversation`（`provider = WorkBuddy`，
`source_conversation_id` = 文件名去扩展名，`source_parent_id = None`）。

**元信息**

- 标题：§1 的生效标题 > 首条用户正文前 60 字
- 模型：索引 `model` > 首个带 `providerData.model` 的行
- `started_at`：索引 `created_at` > 首行 `timestamp`

**行映射**

| 行 | 映射 |
|---|---|
| `message`，`role=user`，`providerData.isMeta = true` | 不进消息流；文本整体 → `system_block` 事件（`kind = meta`） |
| `message`，`role=user` | 全文 = 各 `input_text` 块文本按序换行拼接。全文里每个 `<system-reminder …>…</system-reminder>` 与 `<automation_system_reminder>…</automation_system_reminder>` 片段 → 一个 `system_block` 事件（`kind = system-reminder`）；起始标签没有对应的结束标签时，片段延伸到文本末尾。正文 = 全部 `<user_query>…</user_query>` 的内文（多段按序换行拼接）并剥除其中的提醒块；没有 `<user_query>` 时正文 = 全文去掉提醒块后的剩余文本。`input_image` / `image_blob_ref` 块 → 正文追加一行 `[图片: 文件名]`（无文件名用 mime），mime / size / 文件名进 `content_json.attachments`，不读 blob 文件。追加占位行后正文仍为空则不产生消息 |
| `message`，`role=assistant` | `output_text` 按序换行拼接 → 助手消息；`message.usage`（缺则 `providerData.usage`）→ `content_json.usage`；`status` ≠ `completed` 时另记 `content_json.status` 与 `content_json.error`（`providerData.error` 原样，如「Interrupted by user」「429 too many requests」） |
| `reasoning` | `rawContent[].text`（缺则 `content[].text`）非空 → `thinking` 事件 |
| `function_call` | 一次调用一个事件（见下表）；`source_event_id` 取行 `id`；按 `callId` 暂存待配对 |
| `function_call_result` | 按 `callId` 并入对应事件：`output` 全量写入 payload（`{text}` / 字符串 / `[{text}]` 按序换行拼接）；`status` ≠ `completed` 时写 `status` 与 `error`（`providerData.toolResult.error`）；`command_started` → `command_completed`、`tool_call_started` → `tool_call_completed`，文件类事件类型不变。没有配对调用的孤立结果忽略 |
| `ai-title` / `session-meta` | 文件侧标题（见 §1）；其余字段忽略 |
| `acp-terminal-state` / `context-usage` / `file-history-snapshot` | 忽略 |

**工具映射**（所有工具事件的 payload 都含 `tool` = 工具名、`input` = 解析后的 `arguments`，解析失败则放原字符串）

| `name` | 事件类型 | 摘要 | 额外 payload |
|---|---|---|---|
| `Bash` | `command_started`（配对后 `command_completed`） | `command` 首行，≤120 字；`command` 为空时为「（空命令）」 | `cmd` = `command` |
| `Read` | `file_read` | 读取 <file_path>，路径 ≤80 字 | — |
| `Write` | `file_created` | 写入 <file_path>，路径 ≤80 字 | — |
| `Edit` | `file_updated` | 修改 <file_path>，路径 ≤80 字 | — |
| 其余 | `tool_call_started`（配对后 `tool_call_completed`） | `调用 <name>: <subject>`，subject ≤80 字，取入参里首个非空的 `query` / `url` / `pattern` / `skill` / `toolName` / `subject` / `task_id`；都没有则 `调用 <name>` | — |

**payload 键名**与前端一致（`ContextView` / `MessageEvents` 读这些键）：思考过程放 `thinking`，
注入块放 `block`（另带 `kind`：`system-reminder` 或 `meta`），工具输出放 `output`，
命令放 `cmd`，入参放 `input`。思考与注入块的摘要取正文前 100 字。

**事件顺序**：工具事件按行序；`thinking` 与 `system_block` 单独收集、整体追加在事件列表末尾
（事件序号按位置分配，追加可让重导时存量事件序号稳定）。

## §3 threadock 接线清单

1. **新 crate** `crates/adapter-workbuddy`（包名 `ch-adapter-workbuddy`）：两份职责分明的文件（`lib.rs` 解析转录，`index.rs` 读索引库并负责发现层），
   入口 `discover_sessions` / `parse_session`，错误类型 `WorkBuddyError { Io, NotFound, Empty }`；
   依赖 ch-adapter-sdk / ch-domain / ch-normalization / thiserror / serde_json / time / rusqlite
   （bundled，同 ZCode、Cursor 适配器）；加入根 `Cargo.toml` 的 members
2. **`crates/domain/src/lib.rs`**：`Provider::Workbuddy`（字符串 `"workbuddy"`）追加到枚举末尾，
   `as_str` / `from_str` 双向映射，加入 roundtrip 测试列表
3. **`apps/desktop/src-tauri/src/commands/import.rs`**：
   - `workbuddy_home()`：按「数据源事实」的规则解析根目录（home 取 `HOME`，缺失时 `USERPROFILE`）
   - `list_workbuddy_sessions` / `import_from_workbuddy` 两条命令（列表 detail 为「N 条消息」）
   - `import_ctx` 的 provider 新鲜度列表加 `"prov_workbuddy"`（已导入但有新消息的会话亮红点）
   - `source_table` 增 WorkBuddy 段：`provider_id: "prov_workbuddy"`、`stat_key: "workbuddy"`、
     `workspace: "WorkBuddy"`、`records_observed: false`（与 Claude Code / Codex 同为文件
     mtime 模型）；`SourceItem.title` 只在 `title_from_index` 为真时给出
   - auto_sync 统计键预置表加 `("workbuddy", (0, 0))`，输出 `workbuddy_imported` /
     `workbuddy_skipped`
   - 单测
4. **`apps/desktop/src-tauri/src/lib.rs`**：注册两条命令；空 HOME auto_sync 契约测试的键数组加
   `"workbuddy"`
5. **`apps/desktop/src-tauri/examples/typegen.rs`**：两条命令的类型映射；运行后 `docs/api.md` 再生
6. **`apps/desktop/src-tauri/src/adapter_journeys.rs`**：WorkBuddy journey（发现 → 解析 →
   入库 → 详情）
7. **前端 6 文件**：`types.ts`（`"workbuddy": "WorkBuddy"` 标签）、`ops-types.ts` 与
   `OverviewCards.tsx`（来源配色 `#f43f5e`，与现有 7 色不重复）、`ConversationList.tsx`
   （来源筛选 chips + 空态提示文案）、`App.tsx`（同步说明文案）、`ImportMenu.tsx`
   （`NewCount.workbuddy`）
8. **`apps/desktop/src-tauri/Cargo.toml`** 加 `ch-adapter-workbuddy` 依赖；dev 依赖里再引一次并开
   `test-support` feature，让应用层测试复用适配器里的索引库 fixture（夹具单源，不复制）；
   两份 `Cargo.lock` 随构建刷新
9. **`README.md` + `README.zh-CN.md`**：来源清单与适配器计数（9 → 10）

**不改**：live-monitor、handoff、ops-metrics、export、storage、其它适配器。

## §4 错误处理与降级

- `workbuddy.db` 缺失、被锁、没有 `sessions` 表或列缺失 → 索引为空或缺列按空处理，整体退回
  纯文件模式（标题走文件内 `ai-title` → 首条正文；不做已删过滤；改名传播不生效）。
  导入不因索引库失败而失败
- 未知行类型忽略；未知工具名泛化为 `tool_call_started`；`content` 既非数组也非字符串的
  消息忽略
- 坏行（崩溃留下的半截行）跳过；单行超过 2 MB 跳过
- 幂等沿用 auto_sync 既有机制（mtime + 内容 hash），无新增逻辑

## §5 测试与验收

- **适配器单测**（fixture 用脱敏的真实形态行）：
  - 正文提取：三块形态、单块形态、`<user_query>` 内嵌提醒、无 `user_query` 的退化、
    只有提醒块时不产生消息
  - `isMeta` → `system_block`；图片块占位
  - 工具配对：Bash 升格 `command_completed` 且输出全量、孤立结果忽略、未完成结果带
    `status` / `error`、`DeferExecuteTool` 摘要取内层工具名
  - `reasoning` → `thinking`；助手 `incomplete` 的 `content_json`
  - 索引库：改名标题生效、已删会话被排除、索引库缺失时退回文件标题、`title_from_index` 取值
  - 坏行容忍、空会话报 `Empty`
- **import.rs 单测**：临时 HOME 下 `auto_sync` 的 `workbuddy_imported` 计数、重跑幂等、
  索引库改名后标题同步
- **journey**：发现 → 解析 → 入库 → 详情（标题取自索引库、provider、命令输出、系统块可见）
- 全量 `cargo test` + precheck 通过
- **真机**：`cargo test -p ch-adapter-workbuddy --lib -- --ignored --show-output` 跑本机
  `~/.workbuddy`（预期发现 40 个会话，标题全部非空，没有以 `<system-reminder` 开头的消息）；
  `tauri dev` 冒烟：启动自动同步显示「导入中 N/M · WorkBuddy」、列表出现 WorkBuddy 筛选项、
  库内 `provider_id='prov_workbuddy'` 约 40 条、详情页可见命令 / 思考 / 系统注入
