# Changelog

## [Unreleased]

### Fixed
- **Cursor 会话采集不完整**：2026-10-28 之后的 Cursor 会话大多没能入库，同步时也不报错。现在本机三处
  Cursor 会话存储都能读取：
  - 旧版 `state.vscdb`：2026-10-28 起 Cursor 把会话头改为分块存放（`composerConvHeaders`），适配器仍只认
    旧字段，把这些会话当成空的跳过
  - Cursor 3.x 的 IDE 会话：已迁到 agent-host 守护进程的 `~/.grok/agent-host-daemon/sessions/`
  - cursor-agent CLI / ACP 会话（含 Orca 等宿主驱动的）：`~/.cursor/acp-sessions/` 与 `~/.cursor/chats/`，
    此前完全不支持
  Cursor 升级时复制进新库的旧会话以旧版库为准，不重复入库；新库里的会话按源侧更新时间增量同步
- Cursor 会话里运行时注入的「用户」消息（后台任务完成通知、goal 自动续跑等）不再进入对话正文，
  保留为「系统注入」事件；Cursor 3.x / CLI 会话的思考过程、工具调用与完整输出全量保留，并记录模型名
- Cursor 导入：旧版会话没有会话名时，占位标题不再通过「源侧改名」同步覆盖库内标题
- Windows / Linux 下 Cursor 来源此前因 `state.vscdb` 路径写死成 macOS 位置而不参与自动同步，现按平台解析

### Known issues
- Cursor 3.x 与 cursor-agent CLI 的会话库是 Cursor 未公开的内部格式（按内容寻址的 protobuf），字段语义
  来自对真实库的实测；Cursor 后续版本若调整结构，需要跟进适配。在结构无法识别时整条会话跳过并记日志，
  单个损坏的消息只跳过该条

## [1.9.1] - 2026-12-25

### Changed
- 搜索优先显示正文中连续包含完整关键词的消息，分散命中排在后面。Tantivy 同档按消息时间倒序，FTS5 同档按相关性排序。无需重建索引。
- 调整 WorkBuddy、Codex 和 ZCode 的来源配色，补全 Sun 和 WorkBuddy 的徽章配色。

### Fixed
- 点击搜索结果时优先定位预览中的消息，上下键仍按阅读顺序跳转。
- CI：Windows 下一处测试在设置文件修改时间时需要以写权限打开文件（仅影响测试，不影响程序）
- 依赖：npm 侧 `cross-spawn` / `minimatch` / `semver` 的 3 条安全公告已修补

## [1.9.0] - 2026-12-16

新增 WorkBuddy（腾讯桌面 Agent）作为只读来源，能力与既有来源同级；会话右键菜单新增「复制原始 Session ID」。

### Added
- **WorkBuddy 接入**：读取 WorkBuddy 本地会话转录（`~/.workbuddy/projects` 下的 JSONL），
  标题 / 模型 / 软删除以 WorkBuddy 自己的 SQLite 索引为准；索引缺失、被占用或表结构变化时
  自动退回纯文件模式，发现与导入不受影响。只读，不写 WorkBuddy 的任何文件
- **WorkBuddy 全保真上下文**：用户提问外层的环境上下文提醒块不进正文，转为「系统注入」事件；
  思考过程与工具完整输出全量保留；工具调用与结果按 `callId` 配对
- **右键「复制原始 Session ID」**：会话列表与搜索结果左栏的右键菜单新增一项，复制来源工具
  自己的会话标识（如 Claude Code 的 sessionId，可直接用于 `claude --resume`）；多选时每行一个

### Fixed
- 自动同步完成的提示此前不统计 WorkBuddy 的导入数量
- CI：「Rust Tests & Lints」自 v1.7.0 起因新版 clippy 的一条规则（`manual_is_variant_and`）持续失败，已修正
- 依赖：升级 `serde_json`、`url`、`zstd` 系列、`rustix`、`cookie`，修补已公布的 RUSTSEC 公告

### Known issues
- `libsqlite3-sys 0.28` 有一条 RUSTSEC 公告（RUSTSEC-2026-0459）；修复需要把 `rusqlite` 升级到
  新的大版本，涉及多个适配器，本版未处理

## [1.8.0] - 2026-11-11

新增 Sun Harness 作为只读来源（对标 DeepSeek Harness 全链路）。

## [1.7.0] - 2026-11-02

实时任务监控（Live Board）：一个窗口看到本机所有正在运行的 coding agent 会话与实时进度，当天已结束的会话保留可回看。全保真上下文（上一周期完成）随本版首发。

### Added
- **实时任务面板（侧栏「实时」，⌘9）**：被动只读探测 Claude Code / Codex
  （桌面端与 CLI 经 `originator` 自动区分）/ ZCode / MiniMax Code 四源——
  直接读各 Agent 本地存储（JSONL 追加文件 / 只读 SQLite），零注入零干扰，
  与主同步互不抢占
- **状态体系**：运行中（近 45 秒有写入，呼吸灯）/ 等待输入（捕获 Codex
  审批事件）/ 空闲 / 刚活跃 / 今日；ZCode `turn_usage` 与 MiniMax `status`
  等源侧显式运行态优先于时间启发式
- **当天窗口 + 只看运行中**：上板范围为本地当天零点起，当天已结束的会话
  以「今日」徽标保留可回看；右上角开关可只显示执行中的任务
- **每任务进度**：TODO 完成度、消息数、token 估算、最近一条活动（正在跑
  的命令 / 最新回复），卡片 3 秒轮询
- **实时流抽屉**：点卡片展开该会话最近 80 条活动（消息 / 工具 / 思考，
  2 秒自动刷新）；会话已导入时可一键「打开会话」跳转完整时间线
- **新 crate `ch-live-monitor`**：四源探测器 + 状态判定 + transcript 接口，
  含 (mtime, len) 尾部解析缓存与真机冒烟测试；`live_tasks` / `live_transcript`
  两个新命令（api.md 已同步，133 commands）

全保真上下文（Full-fidelity context）：对话的思考过程、系统注入与完整工具输出不再被截断或丢弃，历史会话自动回填，详情页新增上下文查看插件。

### Added
- **thinking 全量保留**：四源思考过程转为 `thinking` 事件落库（不进全文索引，
  不污染搜索）——Claude Code（content thinking 块）、ZCode（`reasoning`
  part，实测 3.4 万条）、MiniMax Code（`thinking_content`）、DeepSeek
  Harness（reasoning 块）；Codex 的 reasoning 为服务端加密内容，无法还原，
  跳过
- **系统注入块成事件**：`system_block` 事件类型承接三类此前被丢/被污染的
  上下文——ZCode `<system-reminder>`（此前静默丢弃）、Claude Code 纯注入
  user 消息（此前误入消息流污染「仅用户消息」筛选）、Claude 钩子附件
  （SessionStart hook 每会话重复注入同一段 boilerplate，实测 2.1 万条
  114.7 MB，去重为轻量标记事件，内容不落库）；ZCode `compaction` 标记
  （上下文压缩位置）一并保留
- **放开 4096 输出截断**：ZCode / MiniMax / DeepSeek Harness 工具输出、
  Codex 输出合并全量入库（Claude Code 此前已全量）；实测五源有价值增量
  ~173 MB（截断尾巴 72 + thinking 98 + 系统块 3）
- **Codex `.jsonl.zst` 压缩会话补发现**：旧会话压缩文件（实测一机 96 个
  13 GB）此前完全不在导入范围；zstd 流式解压（自动跨多帧），配合超长
  base64 连续串剥离（压缩历史 99.9% 是图片 base64）与 Claude 事件 payload
  图片剥离（只留媒体类型引用），防体积黑洞
- **存量自动回填**：升级后首次启动按 `app_settings.full_fidelity_backfill`
  标记一次性 replace 重导全部变更源会话（Cursor 无变化跳过），进度走
  sync_progress 顶部进度条，完成后整库重建 tantivy 索引（FTS 由触发器
  联动）；中途退出下次启动续跑
- **上下文查看插件（ContextView）**：详情页 thinking / 系统注入默认折叠
  （摘要行 + 字数 + 耗时），点击展开等宽正文 + 一键复制；工具事件详情
  新增结构化视图（命令 / 完整输出 / 入参，替代裸 JSON）；超 8KB 的
  payload 展开时按事件懒加载全文（新 RPC `event_payload_full`，后端
  `Repository::get_event_payload`）
- 事件序号稳定策略：上下文事件一律追加在事件列表末尾（序号按位置分配，
  展示按时间排序），保证增量重导 upsert 命中旧行；handoff 时间线过滤
  thinking/系统块，避免淹没真正的工具事件

### Changed
- `import_conversation_batch` 新增 `replace_content` 参数（全保真重导：
  事务内先清空该会话旧消息/事件再写入，解析形态变化导致序号移动时不残留
  旧行）；`import_raw_inner` 透传

## [1.6.1] - 2026-10-23

v1.6.0 发布当日补丁：供应链修复与稳定性（不涉及交接功能行为变化）。

### Fixed
- **供应链（进入安装包）**：rustls-webpki 0.103.14 → 0.103.16
  （RUSTSEC-2026-0382：证书校验可接受不受信中间人）、webpki-roots 1.0.9 →
  1.0.10（RUSTSEC-2026-0381：内置根证书信任已弃用 emSign 中间人）。两份
  Cargo.lock 同步（来源链 ureq→rustls，影响 ch-llm 的 HTTPS 调用）
- **Windows「重建索引」间歇失败**：`SearchIndex::recreate` 先释放旧
  index/reader 再删目录并带退避重试——Windows 不允许删除仍被句柄/mmap
  占用的文件，旧实现以 DirectoryNotEmpty 失败（连续两轮 CI 在
  macOS/Windows 各挂一次同源竞态测试）
- 测试：handoff 往返测试路径断言改平台无关（Windows 分隔符 \），
  产品代码不受影响

## [1.6.0] - 2026-10-23

会话交接（Handoff）：把归档会话连同上下文写回任意 Agent 的原生会话存储，在那边继续开发。

### Added
- **交接到其他 Agent（Handoff）**：新增 `ch-handoff` crate——threadock 迄今
  唯一的「写出口」。把归档会话按目标工具的**原生格式**落成一条全新会话，
  目标 `resume` 后即可基于完整上下文继续开发。五个目标全覆盖：
  Claude Code（`~/.claude/projects/<encoded-cwd>/<uuid>.jsonl`，parentUuid
  链 + sessionId + cwd，对齐真实文件字段集）、Codex（`~/.codex/sessions/
  YYYY/MM/DD/rollout-*.jsonl`，session_meta + response_item）、ZCode
  （`db.sqlite` 的 session/message/part 三表）、MiniMax Code
  （`runtime-state.sqlite` 的 sessions + message rows，columnar_version=3）、
  Cursor（`state.vscdb` 的 bubble 行 + composerData 索引 + composerHeaders
  会话头，value 按新版 TEXT 形态写）。每个写回器均有**往返测试**：写出的
  会话用 threadock 自己的同名 adapter 读回，保证格式与真实库一致
- **上下文随行**：各 Agent 的工具协议互不相通、无法原生重放，统一折叠为
  一段「上下文前言」（来源 / 标题 / 工作目录 / 模型 / 时间 + **执行时间线**：
  存档里的命令、文件读写、补丁、工具调用逐条列出），再接完整的用户 /
  助手对话。前言可关闭（`--no-context`）
- **三端入口**：桌面端会话详情工具栏「⇄ 交接」、列表右键「交接到其他
  Agent…」（多选整批）、弹窗内「改为交接全部会话」一键全库；目标选择器
  自动灰掉本机未检测到会话存储的 Agent，结果区给出 `claude --resume` /
  `codex resume` 一键复制。CLI `ch handoff <目标|all> (--all|--ids|
  --provider|--workspace) [--cwd] [--dest] [--dry-run] [--no-context]`；
  daemon 新增 `conversation.handoff` RPC
- **脱敏随行**：交接与导出同一策略——配置了自定义脱敏规则时内容先脱敏
  再写入目标库，未配置则完全不脱敏（保真优先）
- **Cursor 路径跨平台**：`state.vscdb` 的解析提取为
  `ch_domain::config::cursor_db_path`（macOS / Windows / Linux 各自实际
  位置），读取侧（SourcesConfig / Tauri import）与写回侧（handoff）同源；
  此前非 macOS 平台的 Cursor 路径是硬编码 macOS 形态（读取同样受益）
- **home 目录解析兼容 Windows**：handoff 各端优先 `HOME`、回退
  `USERPROFILE`

### Security / Hardening
- **纯增量写入**：永远生成全新会话 ID，不触碰目标已有数据；已存在同名
  文件时拒绝覆盖（claude/codex）
- **schema 守卫**：sqlite 目标（zcode/minimax/cursor）写入前校验必需表
  存在，Agent 升级导致存储格式漂移时立即中止并给出明确错误，不写坏库
- **预演**：`--dry-run` / 弹窗「预演（不写入）」先列出将创建的会话与落点
- 目标 SQLite 被对应 Agent 持锁时等待 5s 后明确报错；批量交接默认排除
  软删除与子任务会话；单条失败不中断整批
- `docs/privacy.md` 更新「第三方数据边界」：如实说明交接是唯一的显式
  写入例外及其边界（仅本机、仅追加、可预演、可脱敏）

## [1.5.1] - 2026-10-17

Cursor 新版 state.vscdb 兼容——导入发现层修复。

### Fixed
- **Cursor 导入对新版库失效（发现层全挂）**：新版 Cursor 的
  `state.vscdb` 有两处破坏性变化——① `cursorDiskKV.value` 从 BLOB 改为
  **TEXT** 存储（真实库实测 composerData/bubbleId 全为 text），旧读取按
  `Vec<u8>` 强转在第一行即报 "Invalid column type Text"；② 会话头迁移到
  新表 `composerHeaders`（`value` 列存会话头 JSON，含 LLM 生成的会话
  `name`）。适配器两处跟进：`kv_value_bytes` 统一 TEXT/BLOB 兼容读；
  发现列表与解析标题优先取 `composerHeaders` 的真实会话名（如
  "Project optimization analysis"），旧版库无此表时回退原路径不受影响。
  真实库验证：13 个 composer 发现 → 2 个有内容的会话导入（21/9 条消息），
  空草稿正确跳过

## [1.5.0] - 2026-10-12

DeepSeek Harness (dsh) 对话导入 + 源侧标题改名同步 + Codex/Claude Code 标题修复 + 会话列表同名折叠。

### Added
- **会话列表同名折叠**：标题完全相同的会话（批量脚本拉起的一次性任务，
  如 `claude -p` 文档梳理批跑——真实库 1014 条同名 + 311 条同名两个
  家族）折叠成一行，组头带高亮 `×N` 角标，点 ▶ 以子行展开其余成员；
  复用父子任务展开 UI，搜索/日期/排序/视图切换后依然生效。规则：无标题
  会话不参与折叠（避免不同上下文的「(无标题)」误并）；手动改过名
  （user_title）的会话自然脱离折叠组。纯展示层折叠，不改任何数据；
  工具栏新增「同名折叠」开关（默认开，偏好 localStorage 持久化），
  甘特图/搜索/活动页仍逐条显示
- **搜索结果左栏右键菜单**：搜索模式下左侧命中列表（主对话行 / 子对话
  行 / 分组头）支持右键，菜单与普通会话列表完全一致（收藏 / 归档 /
  置顶 / 加标签 / 复制标题 / 删除带撤销）——菜单构建逻辑提取为共享模块
  `ConvMenu`（`buildConvMenuItems` / `TagInputPopup` / 置顶持久化），
  两个左栏同源共用；治理 handler（批量收藏/归档/删除/加标签）在 App
  层提取为命名函数复用，搜索面板动作完成后自动刷新搜索结果与会话列表
- **DeepSeek Harness (dsh) 会话导入**：新增 `ch-adapter-deepseek-harness`
  适配器（会话徽标统一显示为 `dsh`：列表/详情/搜索/Ops 各视图 + 来源
  筛选 chip + DeepSeek 品牌蓝徽标配色，亮暗双主题），读取 `~/.dsh/sessions/<project>/<sessionId>/session.jsonl(.zstd)`
  （zstd 压缩或纯文本 JSONL 事件日志）。解析会话头（createdAt / cwd /
  parentSession 委派链）、`session/title` 标题事件（fallback → LLM →
  用户手动重命名，最后一条生效）、user/assistant 消息（runtime 注入块与
  reasoning 块过滤）、tool/call + tool/result 配对（bash → 命令事件并
  升格 Completed、read/write/edit 语义映射、未知工具降级 ToolCallStarted
  保留原名）。接入 auto_sync 增量同步（mtime 新鲜度 + 主子链路 repair）、
  `list_deepseek_sessions` / `import_from_deepseek` 命令、前端来源标签
  与统计。含单测、golden fixture、真实 `~/.dsh` 数据冒烟（1103 行压缩
  日志 → 16 消息 / 31 事件）与命令层旅程测试
- **源侧标题改名同步（title sync）**：源应用里重命名会话后（如 dsh 的
  手动重命名、ZCode / MiniMax / Cursor 侧改标题），下次同步时
  Threadock 侧标题一并更新——包括 staleness 判定跳过重解析的会话
  （对比 discovery 标题与库内 title，差异即批量刷新，输出
  `titles_synced` 计数）。**用户自定义重命名永远优先**：`user_title`
  不在任何同步 UPDATE 列中，`effective_title()` 展示口径不变；同时
  修复重导入后搜索索引标题被源标题覆盖的问题（索引改用入库后回读的
  effective_title），改名传播后同步重建对应会话的索引文档

### Fixed
- **dsh「外部导入镜像」误导入为 dsh 会话（错误归属 + 重复）**：dsh 的
  session-import 功能会把 ZCode / Codex / Claude Code 等外部工具的历史
  会话以 `ext-<provider>-<原id>` 镜像进 `~/.dsh/sessions`（真实库中
  201 条）。早期 dsh adapter 把这些镜像当作 dsh 会话整体导入——导致
  ZCode 的会话（如「参考炉石传说优化游戏项目」）同时出现在 ZCode 和
  dsh 两个来源下、且被标上 dsh 徽标。适配器现按双重信号在发现层排除
  镜像（目录/会话 id 的 `ext-` 前缀 + 日志内 `session-import/source`
  来源事件，后者也是 `parse_session` 的防御性拒绝依据）；启动时一次性
  迁移清理存量误导入（`delete_conversations_by_source_prefix`：消息
  先显式删以触发 FTS 触发器，import_state 同步清理；本体由各来源
  adapter 导入、不受影响）
- **右键「加标签」内联输入被立即关闭（存量 bug）**：菜单项点击后
  `onClose` 一并清空 `tagInput` 状态，导致输入层刚打开就被清掉；
  现改为只关菜单，输入层由自身生命周期管理（普通列表与搜索面板同修）
- **Codex 会话标题被桌面端注入事件顶替**：Codex 桌面端把
  `<external_codex_apps_open_page>`（打开页面）等事件以 role=user 写进
  rollout 且排在真实提问之前，被当成「首条真实用户消息」当了标题（真实
  库 5 条中招）。注入过滤清单 `INJECTED_TAGS` 增补真实库扫描归纳的标签
  家族（`<external_codex_` 前缀、`<codex_internal_context>` /
  `<subagent_notification>` / `<goal_context>` / `<realtime_delegation>` /
  `<in-app-browser-context>` 等）——既不进正文也不再作标题；
  `is_injected_context` 改 pub 供迁移复用
- **Claude Code 会话大量「(无标题)」**：源文件只有 2% 带 aiTitle/summary
  记录（真实库 1386 个会话仅 32 个有），适配器此前只认这两种记录、无
  兜底。现对齐 Codex/MiniMax：无 aiTitle 时用首条非注入用户消息前 60 字
  生成标题（注入开头如 `<task-notification>` / `<bash-input>` /
  `<ide_selection>` / `<command-name>` 等跳过，仅影响标题选择不动正文），
  取不到再回退首条助手消息
- **存量标题一次性迁移（title_fallback_migration）**：适配器修复后已
  导入且 mtime 未变的会话不会自动纠正（增量同步按 mtime 跳过），启动时
  对库内标题为空或被注入标签顶替的会话走轻路径修复（解析出新标题后
  批量 UPDATE + 单次索引重建 commit，复用 title sync 同款机制，不逐条
  重导；user_title 保留）。真实库 7 秒修复 claude-code 1254 条 +
  codex 5 条，`app_settings` 标记只跑一次

## [1.4.0] - 2026-08-23

中英文双语界面 + MiniMax v2 同步三轮修复（无标题会话/内部事件/列化元数据）。

### Added
- **中英文双语界面（设置 → 外观 → 语言）**：新增轻量 i18n（中文原文为
  key，英文查词典、缺失回退中文），全量替换 930 条界面文案；语言偏好
  localStorage 持久化（ch-pref-lang），切换即时生效（根组件 key 重挂载）；
  模块级常量（导航/选项卡/快捷键表等）函数化避免切换后不刷新；新增词典
  覆盖率守护测试（源码新增 t() 文案缺译文即测试失败）+ en 渲染冒烟

### Fixed
- **MiniMax 会话标题/父子关系错误（v2 元数据列化）**：v2 运行时把
  title / parent_session_id / workspace_dir / created_at_ms 存为独立列，
  record_json 里不再填充——适配器读旧 JSON 字段导致 27 个会话标题被
  首条消息兜底顶替（「分析前端页面数量」变成「给我统一看一下这个
  项目……」）、12 个子任务被当主任务（列表刷屏）。适配器三条查询
  （discover×2 + parse）全部改为列优先 COALESCE 回退 JSON；启动时
  检测 `minimax_col_migration` 标记，一次性全量重导修正存量
- **MiniMax v2 无标题会话不同步**：v2 运行时生成的 `sessionType=branch`、
  无 `title` 但有大量真实消息的会话（最新一条 1389 行消息，另有一批
  08-16~08-19 同类）被「title IS NOT NULL」残根过滤整体挡在同步外。
  残根判定收紧为「无标题且无消息」；无标题会话入库时用首条 user 消息
  生成标题（截 50 字符），避免列表一排「(untitled)」
- **MiniMax 内部事件 JSON 污染对话**：`msg_type=3` 的事件行
  （`{"eventType":"todo_updated",...}`，role 为空被兜底成 user）曾被当
  用户消息入库（真实库 462 条 / 35 会话）。适配器双判据过滤
  （msg_type=3 或载荷含 eventType）；schema V16 迁移清洗存量
  （FTS 触发器联动；tantivy 索引随重建排除）。附带修正
  `migrate_to(target)` 循环缺上限、会越界应用更高版本的框架缺陷

## [1.3.0] - 2026-08-23（重设）

知识提取 rule-v2（TODO 完成态）+ AI 提取全链路重构（经验导向 prompt-v3 / 落库 / 实时日志）+ GLM/MiniMax 兼容修复 + 规则引擎 27 倍提速 + 自动化任务三档分组。

（2026-08-23 重设 tag 并入搜索修复：结果按消息时间倒序 + 常见词低频命中会话不再被截断 + 索引 schema 自动迁移。）

### Added
- **搜索按消息时间倒序**：索引新增 `created_at_ms` fast 字段，搜索改为
  全局取「最新的 N 条命中消息」（`TopDocs.order_by_fast_field`），不再受
  BM25 相关性截断——搜常见词时最近的会话排在最前。`SearchHit` 透出
  `created_at_ms`（时间序模式下 `score` 恒 0）。所有入库路径（导入/
  sync/CLI/重建）写入消息时间
- **知识提取 rule-v2（TODO 完成态三分）**：TODO 判定 `pending`（待办）/
  `done`（已完成——句内措辞 / `[x]` 勾选框 / 后文完成证据 gram 匹配）/
  `stale`（过期——会话早期的叙事计划已被推进覆盖）；排除 system 角色注入
  （TodoWrite 提醒等，真实语料实测 54% 命中为这类噪音）与「不需要/无需/
  TodoList 自述」误判。知识库页 TODO 透传完成态、未完成优先入列、「隐藏
  已完成」开关（默认开）；CLI 状态符号 ☐/☑/⊘。旧 rule-v1 存档自动重提取升级
- **自动化任务三档分组**：运行中（真执行态）/ 已启用（cron·workflow 配置
  态）/ 已结束（历史，默认折叠带分页）——修复 174 条 MiniMax 历史后台任务
  被误判「进行中」；无元数据目录按产物推断（summary.txt → finished；
  output.log 15 分钟内仍在写 → running），摘要首行入 detail
- **LLM 提取兼容性修复（GLM / MiniMax）**：Anthropic 协议端点保存时拦截
  （提示改填 OpenAI 兼容端点）；GLM 网关 HTTP 200 + error JSON 的真实原因
  透传（不再是 `missing field choices`）；URL 归一化（粘贴完整端点不双拼、
  MiniMax `chatcompletion_v2` 原样识别）；GLM 思考模型档位自适应
  （glm-5+ 始终思考 → `low`、glm-4.5/4.6 → `disabled`，思考吃光 max_tokens
  导致的空 content 修复）；400 降级重试按服务端点名摘参；MiniMax 预设 +
  原生 `choices[].messages[]` 响应形态兼容；连接测试预算 8 → 1024
- **AI 提取全链路**：提取超时下限 180s；输出预算按 prompt 版本自适应
  （v3 经验导向 8192）；长会话转录**保头保尾**（头 70% + 尾 30%，结论不
  丢）+ 单条消息超 2000 字符掐中段 + system/tool 剔除 + 默认上限 48k → 24k
  （实测 116 万字符会话 97s/70 条 → 58s/17 条，输入 token 减半）；提取
  结果**版本化落库**（规则/AI 统一，知识库页可见）；**AI 运行留痕**
  （schema V15 `llm_extract_runs`，成功失败均记——失败原因可查）；实时
  进度事件（输入就绪 → 调用模型 → 结果逐条推送到「AI 知识」tab）
- **知识弹窗重构**：点「知识」零等待打开（骨架先行，数据后到并行拉取）；
  主视图恒为规则引擎结果；「AI 知识」tab 独立展示最近一次 AI 提取的**经验**
  （prompt-v3：每类 ≤5 宁缺毋滥——经验总结全文、精选决策、未解决事项、
  踩坑与解法）+ 运行日志与历史；已成功提取后再点 AI 引擎先确认（防重复
  花 token）
- **规则引擎性能**：万级事件会话提取 12s → 0.4s（`extract_path` 每事件
  编译正则改 `LazyLock` 缓存；候选/证据句去重提前；完成证据匹配改单调
  指针 + gram 集合，等价语义下消 O(候选×证据×gram) 交叉）；新增性能基准
  探针测试（`bench_rule`，防退化）
- **设置弹窗宽度自适应**：560px 固定 → `min(720px, 100vw-48px)`，标签列
  `clamp()` 流动、预设行可换行、输入框可收缩；「启用大模型提取」勾选即时
  生效（失败自动回滚并提示原因）
- **底部终端面板（ZCode/Codex 风格 bottom panel）**：topbar 右上角终端
  toggle（所有视图常驻）/ ⌘J 开关；真实 PTY（`portable-pty` 起 `$SHELL`，
  stdout base64 回传规避 UTF-8 分块截断）+ xterm.js 渲染；面板关闭仅隐藏
  （会话与回滚缓冲保留），「重启」kill 重开、清屏、退出标记；高度顶边
  拖拽（Resizer 新增 axis="y"）并持久化，开合状态持久化；配色跟随明暗
  主题。页面结构分层：主内容（`app-body-main`）→ 终端 dock → 状态栏
- **搜索历史单条删除**：历史下拉每行 hover 出现 ×（保存的搜索同款交互），
  删除同步 localStorage；下拉样式升级为悬浮卡片——backdrop 模糊 + 双层
  阴影 + elevated 背景、分区标题带分隔线、行中性 hover、长查询省略号
  截断、最高 340px 内滚动，与下方会话列表拉开视觉层次
- **左栏会话列表横向滚动**：列表列较窄时长标题不再省略号截断——行区
  （`.list-virtual-container`）支持左右滑动（原生横向滚动条 + macOS
  shift+滚轮 / 触控板横滑），表头与工具栏固定不随动；虚拟行 `max-content`
  宽度由最长行撑开
- **顶栏搜索框一键清空**：输入有内容时框内出现 ✕（Esc 同效）——清关键词
  并退出搜索模式（原搜索结果态的「清除」按钮并入，交互统一）；清空后焦点
  保持在输入框
- **对话视图触控板横滑切会话（右栏详情）**：双指左滑 → 下一
  会话、右滑 → 上一会话（与 j/k 同一条 `navigateConv` 通路，加载详情 +
  列表滚动到可见）。纯检测器 `swipeStep`（横向意图门控 / 累积阈值 110 /
  冷却 700ms / 停顿重置 / 微抖过滤）+ 横向溢出让位（payload JSON 块等
  可横向滚动内容不劫持）+ 12 项矩阵测试；左栏列表自身支持横向滚动
  （见上），不参与横滑导航
- **会话甘特图（活动页）**：新增「会话甘特图」卡片——每会话一行，条 =
  `started_at → updated_at` 时间跨度，按 Agent 着色；卡片自带时间范围选择
  （7 天 / 30 天 / 90 天 / 1 年，**默认近 30 天**），独立于活动页全局范围
  （`list_conversations_by_date` 拉主任务会话）；悬停浮动详情（标题 / 来源 /
  起止 / 跨度）、点击跳转会话详情、「今天」刻度线（每分钟自动换位）、
  超 80 条截断提示。纯布局函数 `buildGanttRows`（窗口裁剪 / 倒序 /
  极短保底可见 / maxRows 截断）+ 14 项矩阵与交互测试

### Changed
- **索引 schema 自动迁移**：启动时检测旧索引（无时间字段）→ 后台全量
  重建（实测 1012 会话 / 5 万消息 ~5s，重建期 256MiB writer 堆）；
  「设置 → 存储 → 重建索引」同样先升级 schema。旧 schema 索引在迁移
  前仍可搜索（回退相关性排序），不破坏只读场景（如 CLI）

### Fixed
- **搜索常见中文词丢失低频命中会话**：GUI 搜索（`search_grouped` /
  `search_tree_hits`）的 tantivy 路径未把 `base_limit`（500）透传给查询，
  回落到 `SearchQuery::new` 默认 limit=50——常见二元词命中上千条消息时
  （实测「追问」命中 1609 条 / 266 会话），低分但相关的会话被整体截掉，
  表现为「搜『追问』找不到、搜『追问详细答案』才找到」。现在 tantivy
  查询统一走 `base_limit`（有 DB 后过滤时仍 ≥200 超量拉取），并补回归
  测试；`engine_search`/`fts_search` 同步重构为收 `&DaemonState`（可测性，
  与 `gc_raw_inner` 同模式）

## [1.2.0] - 2026-08-21

13 轮 UI/UX 打磨（默认对话 tab 等）+ AI 知识提取（大模型引擎）+ API Key 本地加密存储 + 四家来源事件采集修复 + 应用图标重做。

### Fixed
- **Codex 执行事件「获取不了」**（用户实例：西游记立绘 /goal 会话）：新版
  Codex 把 shell/生图/看图/计划更新全封装为 `custom_tool_call` 的 JS 工具桥
  （命令在 `input` 字段的 `tools.xxx({...})` 里，`arguments` 恒空）——新增
  `js_bridge` 模块解析 JS（括号配平 + 无引号键扫描 + 转义还原），命令/生图/
  看图/补丁/计划/目标映射为可读事件（`printf 'Prompt entries…`、`生成图片…`、
  `查看图片 …`）；`*_output` 按 `call_id` 配对合并输出（截断 4KB）；
  `wait` 轮询与 `get_goal` 降噪。真实会话验证：683 条噪音/空事件 →
  474 条可读事件
- **ZCode 事件采集为零（schema 漂移）**：真实 part 类型已变为 `tool`
  （`state.{status,input,output,time}`），Adapter 仍按旧 `tool_use`/`command`
  匹配——新增 `tool` 处理（Bash→命令、Read/Write/Edit→文件事件，输出并入
  payload）。真实库验证：0 → 465 条事件；旧类型保留兼容
- **MiniMax 事件采集为零**：`tool_calls[]`（含 `tool_call_args` 与
  `tool_call_result_data`）完全未解析——现映射为命令/文件事件并带输出。
  真实库验证：0 → 747 条事件
- **Claude Code 事件摘要无内容**：`Tool: Bash`/`Tool result` → 命令本身、
  `读取/写入/修改 文件名`、结果内容预览
- **事件→消息归属错乱**：消息/事件序号是两条独立流（曾按序号跨流比较），
  改为按时间戳归属；Claude Code/ZCode 事件补父消息时间戳；无时间戳事件
  归最后一条消息（近似）
- 测试：js_bridge 9 项矩阵 + 四家 Adapter 新 schema 用例 + 命令层集成旅程
  （解析→入库→详情→提取）+ 归属回归（独立序号流不再错挂）；前端 377 /
  桌面 33 / Adapter 43 项全过

### Added
- **恢复会话直接在终端打开**：详情页「⏯ 恢复命令」升级为「⏯ 恢复会话」——
  点击直接在系统终端新窗口执行恢复命令（macOS Terminal via osascript /
  Windows cmd / Linux gnome-terminal·konsole·xterm 逐个尝试）；终端打开
  失败自动回退为复制；右键仍可复制命令文本。命令在后端按会话来源构造，
  前端不传自由文本（避免任意命令执行面）。真实冒烟：osascript 打开
  Terminal 执行测试命令通过

### Fixed
- **重置数据后概览/成本需手动同步**：`reset_range` 会删除指标表
  （usage_records/tool_call_records），但重置后的自动重导只恢复会话、
  从不触发 `ops_sync`（且 30 分钟节流会拦住常规调用）→ 概览/成本一直
  空/旧直到手动点。现在重置后自动链式执行：重导会话 → 强制重算指标
  （force 绕过节流）→ 刷新预算条/红点，全程无需手动点击

### Added
- **会话详情「回到顶部」浮动按钮**：与现有「滚到底部」↓ 对称——向下滚动
  超过 400px 出现 ↑，点击平滑回顶；顶部/底部附近自动隐藏对应按钮
- **执行事件挂到对应消息下 + 详情展开**：事件按 `sequence_number` 归属到
  「序号 ≤ 事件序号的最大消息」，以紧凑行挂在消息气泡下（≤4 条，超出折叠
  「还有 N 条」）；点击事件行展开详情（完整摘要 / 状态 / 起止时间与耗时 /
  payload JSON 美化展示）。早于首条消息的事件显示为顶部「会话前置事件」组；
  底部平铺事件列表移除（上一轮的平铺分页方案被本设计取代）。
  `EventDto` 扩展 `status` / `completed_at_ms` / `payload_json`（超 8KB 截断）
- **消息内联本机图片**：消息里引用的本机图片（Markdown 图片语法 /
  Unix·Windows 绝对路径 / `file://` 链接，http 远程图除外）若仍在原位置，
  直接在对话流中展示；已移动/删除显示灰色占位。新命令 `read_image_file`
  （扩展名白名单 png/jpg/jpeg/gif/webp/bmp/svg/ico → MIME、单图 20MB 上限、
  不存在返回 None）；前端模块级缓存（同路径只读一次）、每消息限 6 张；
  纯函数 `extractLocalImagePaths` 12 项矩阵测试 + 组件三态测试
- **AI 提取（大模型引擎，可选，默认关闭）**：知识提取支持切换 LLM 引擎，
  输出与规则引擎同构（摘要/决策/TODO/错误/命令/文件 + 消息级来源引用），
  `extractor` 记录 `llm:{model}@prompt-v1`（模型 + Prompt 版本，plan §13.5）
- **OpenAI 兼容端点配置**：云端（OpenAI / DeepSeek / GLM…）与本地推理
  （Ollama / LM Studio / llama.cpp server）同一套配置；GUI 提供 4 个预设；
  本地端点自动识别并标记「本地」（允许 http），云端强制 https
- **API Key 本地加密存储**：XChaCha20-Poly1305 AEAD（随机 nonce + 固定 AAD
  + `v1` 版本前缀）；主密钥为应用数据目录下 **0600 权限密钥文件**
  （`keys/llm-master.key`，跨平台统一，不依赖 OS 钥匙串——用户决策，
  避免 macOS/Windows/Linux 钥匙串可用性差异）；明文永不落盘/不出现在
  日志与错误信息（plan §14.3）
- **新 crate `ch-llm`**：`LlmConfig`（校验/钳制/本地端点判定）+ `SecretVault`
  （密封保险库，主密钥 Zeroize）+ `HttpChat`（ureq+rustls；`response_format`
  被 400/422 拒绝时降级重试；401/429/5xx 分类）
- **`LlmExtractor`**（`ch-knowledge`）：编号转录（截断上限）+ 严格 JSON
  schema prompt + 宽松解析（剥围栏/条目裁剪/source 编号映射回真实消息 id）
- **GUI**：设置页「AI 提取（大模型）」区（开关/预设/Key 密码框 masked
  回显/测试连接/密钥破损提示）；知识弹窗 ⚙规则/✨AI 引擎切换 + 模型徽标
- **新 Tauri 命令**：`llm_config_get` / `llm_config_set` / `llm_test_connection`；
  `extract_knowledge` 增加 `engine` 参数（None/rule 默认规则引擎）

### Security
- API Key 视图契约：前端只接收 `has_api_key` + `api_key_masked`
  （`sk-***1234`），明文/密文均不回传
- 数据库单独泄露不解密（主密钥不在数据库中）；跨设备迁移检测（密文解不
  开 → 提示重新录入，不静默失败）
- 传输输入截断上限 `max_input_chars`（默认 48,000 字符，上限 200,000）

### Changed
- **应用图标重做**：Apple Blue 渐变（#0071E3 → #4F8CFF，135°）+ 缩放 logo；
  v2 源图去圆角交由各平台自加 superellipse / circular mask，logo 60% /
  底面 84% 下调 Dock 视觉占比；全套平台图标重生成（icns/ico/ios/android/store）
- **dev 模式 Dock 图标**：`npx tauri dev` 裸二进制无 bundle icns，启动时
  `NSApplication` 运行时直设应用图标（debug 构建 + 设置结果日志），
  发布包继续用内置 icns 不受影响
- 清理 11 个无引用旧版 `icon-NxN.png` 图标；Dock 预览图归档至
  `docs/optimization-rounds/`

## [1.1.1] - 2026-08-19

依赖安全修复轮（Dependabot 5 项告警清零）。

### Security
- **vite ^5.4.0 → ^6.4.3**：修复 fs.deny 绕过（high）、launch-editor UNC
  路径泄漏、优化依赖 .map 路径穿越三条公告（均无 5.x 补丁线）
- **esbuild 0.21.5 → 0.25.12 / nanoid → 3.3.18**：随 vite 6 升级 +
  `npm audit fix`；apps/desktop `npm audit` 0 漏洞
- **glib 告警（unsoundness）**：tauri 2.11.5 直接依赖 gtk ^0.18，当前
  生态无升级路径；受影响 API（`VariantStrIter` 迭代器）未被 tauri 栈
  使用且 glib 仅 Linux GUI 目标编译——已在 GitHub 按「受影响代码未使用」
  处置并留说明，待 tauri 升级 gtk-rs 后重评

### Fixed
- **vite 6 下 5 个测试套件加载失败**：vite 6 收紧根外文件访问，构建期
  `?raw` 导入工作区 Cargo.toml（版本号派生）被 Denied——vite/vitest
  配置增加 `server.fs.allow` 放行仓库根（恢复 vite 5 行为）

## [1.1.0] - 2026-08-19

搜索体验闭环：结果保留 + 按主对话分组 + 跨子对话命中步进 + 正文精准匹配。

### Added
- **搜索结果按主对话分组**（GUI 左栏）：新命令 `search_grouped` 复用双引擎
  （Tantivy→FTS5 降级统一抽为 `engine_search`）在命令层按主对话聚合，子任务
  命中经 `source_parent_id` 回溯折叠到主对话之下；左栏搜索模式呈现主对话树
  （root 行显示总命中数，子对话命中缩进折叠），与普通列表父子心智一致
- **跨子对话命中步进**（GUI 右栏）：新命令 `search_tree_hits` 返回某主对话及
  其全部子任务内的命中（按「主对话 → 子任务时间序 → 消息序号」阅读顺序）；
  详情区顶部步进条 `🎯 关键词 N/M ↑↓` 支持按钮与全局 ↑/↓ 键跳转，跨会话
  自动切换详情并高亮滚动；关键词经 `searchPreset` 预填详情页 ⌘F 页内搜索
- storage 批量查询 `conversations_by_ids` / `conversations_by_source_ids` /
  `message_order_by_ids`（分组与排序一次取齐，避免 N+1）

### Fixed
- **点击搜索结果后左栏结果被清空**：`jumpToSearchResult` 不再
  `setSearchResults(null)`，退出搜索统一走 Esc / 顶栏「清除」
- **命中步进条随内容滚出视野**：步进条移出 ScrollArea 钉在右栏顶部
  （此前 sticky 在 WKWebView 自绘滚动条场景下失效）
- **标题命中导致全文搜索噪音**：FTS5/Tantivy/prompt_reuse 三处统一只匹配
  消息正文（body-only）——此前标题含关键词的会话每条消息都算命中且 snippet
  无高亮；标题检索走列表既有「搜索标题…」入口

### Changed
- 搜索角色筛选（全部/仅用户/仅助手）由前端内存过滤升级为服务端重查；
  移除旧 SearchPanel 的「复制全部命中」（消息级平铺列表已由分组视图取代）

## [1.0.1] - 2026-08-17

v1.0.0 后的全功能测试轮（CLI 真人 E2E 59 项 + Tauri 命令层 3 旅程 + 浏览器 GUI 真人模拟）发现并修复：

### Fixed
- **daemon 忽略 `--db` 文件名**：`ch --db hub.db daemon` 实际打开的是 `<dir>/threadock.db`
  （空库）——CLI E2E 发现；`DaemonStateConfig` 新增 `db_path` 透传，默认行为不变
- **`import-from zcode` 在 `~/.zcode` 缺失时**报 sqlite 原始错误：list/import 加存在性
  守卫，对齐 claude-code 的友好提示行为
- **前端对后端 null 返回零容错**：`ops_by_provider` 等返回 null 时概览/成本页直接崩
  （ErrorBoundary 兜底但视图报废）——OpsView 18 处 + ActivityView 3 处 + KnowledgeView
  2 处归一化 `?? []`；恶劣后端（全部命令返回 null）下 8 视图全部正常渲染空态
- **GUI 版本号漂移**：前端 `APP_VERSION="0.1.0"` / `CORE_VERSION="0.2.0"` 硬编码从未
  随版本更新（更新日志弹窗显示 v0.1.0）——改为构建期从 `package.json` /
  workspace `Cargo.toml` 派生，新增 round5 契约测试锁定「三者一致」；补 1.0.0 更新
  日志条目
- **知识库页在 IPC 异常时永远「加载中」**：null 归一为空 KB 走空态

### Tests
- 新增 `scripts/e2e_cli.sh`：13 组场景 × 59 断言（真实二进制 + 临时库；导入幂等/
  双引擎搜索语法/知识/脱敏/导出/备份恢复/硬删级联/daemon 14 方法含错误路径）
- 新增 Tauri 命令层 E2E（`src/e2e_journeys.rs`）：mock app + 真实后端 3 条用户旅程
  （会话生命周期/Workspace 治理/保存搜索），直接调 GUI 实际 invoke 的命令函数
- 浏览器 GUI 真人模拟：IPC mock 注入驱动真实前端——8 视图巡检、搜索语法、保存搜索
  下拉、原始视图切换、恢复命令复制、Workspace 重命名/置信度徽标、恶劣后端压力

## [1.0.0] - 2026-08-17

首个正式版本。以执行计划 Phase 2（MVP，Gate 1）为验收基线，P0 发布工程 +
P1 MVP 功能缺口 + P2 验收证据全部闭环。

### Added
- **搜索查询语法**（plan §13.2）：`provider:` `workspace:` `type:` `role:` `status:`
  `file:` `model:` `after:` `before:` 前缀，FTS5 全量 SQL 过滤 + Tantivy 索引内过滤
  （含纯过滤 AllQuery、多 workspace OR），双引擎三集成层（GUI/daemon/CLI）一致生效
- **保存搜索**：V14 `saved_searches` 表，搜索框 ☆ 保存 → 下拉一键执行/删除
- **Workspace 治理**（plan §4.3/P2-2）：手动合并（并入 + 治理审计 + 映射升 manual/1.0）、
  拆分（会话多选 → 移到新 Workspace）、重命名、来源映射置信度列表；
  设置页新增「Workspace 管理」分区（<0.8 低置信度警示徽标）
- **原始视图 ↔ 统一视图**（plan P2-3）：会话详情一键查看 Raw Store 未标准化归档
- **一键打开来源应用 / 恢复命令**（plan P2-3）：GUI 来源拉起应用；
  claude-code / codex 生成 `claude --resume` / `codex resume` 命令并复制
- **jieba 可插拔中文分词器**（plan §13.1）：`--features jieba` 启用（自实现
  tantivy TokenStream 适配，词典全局单例），默认 N-gram 兜底；CI 独立 job 验证
- **Release 流水线**：推 v* tag → 三平台 Tauri 安装包 + CLI 四平台二进制 + SHA256SUMS
- **用户文档**：`docs/user-guide.md`（11 章用户指南）+ `docs/privacy.md`（隐私声明）
- **Golden Fixture Kit**（plan §20.2）：`fixtures/` 脱敏样本集 + adapter golden tests
- **Gate 1 大规模基准**：10 万会话 / 50 万消息 FTS5 P95 = **50.9ms**（红线 300ms），
  报告留档 `docs/benchmark-report-v1.0.0.md`

### Fixed
- **resolver 误并缺陷**：候选与已知项都带结构化标识（remote/path/fsid）却全未命中时，
  纯名称相同不再静默 AutoMerge，降级 NeedsConfirmation（合并准确率基准化时发现）
- 版本三处不一致（workspace/Tauri/CHANGELOG）自 0.4.0 起统一

### Tests
- workspace 421（+42：query_syntax 18 / 语法集成 8 / saved-search 与 workspace 治理 6 /
  golden 4 / 大规模基准 1 / jieba 1 等）+ Tauri 13 + 前端 344，全绿
- ESLint 0 error / 0 warning（57 个历史 warning 清零：40+ 真修复 + 10 处带理由豁免）
- 合并准确率：11 例标注样本 100%（错误 AutoMerge = 0）

### 已知限制（发布说明）
- 安装包**未签名**（macOS 右键打开 / Windows SmartScreen「仍要运行」；SHA256 校验）
- 自动更新（Tauri Updater）未配置，规划 1.1
- OpenCode Adapter、Daemon UDS IPC、Adapter 进程配额移至 1.1（v1.0 范围裁剪决策）

## [0.4.0] - 2026-08-17

> 版本治理：此前 workspace（0.2.0）/ Tauri（0.1.0）/ CHANGELOG（0.3.0）三处版本不一致，自本版起统一。

### Added（0.3.0 后 26 轮产品迭代补记）
- **Command Palette**：全局命令面板 + 快捷键
- **首次启动引导**（OnboardingTour）+ 启动更新日志（ChangelogModal）
- **活动页大改版**：GitHub 风格热力图（7×N 布局 + hover tooltip + 自适应）、4 张统计卡、工具 Top 10、24h 时间分布
- **会话详情增强**：页内搜索、多选批量操作、新鲜度标识、Toast undo、右键菜单、代码块语法高亮
- **知识库增强**：跨会话知识引用、知识筛选导出、周对比视图
- **私人笔记**：会话级 user-only markdown 笔记（V13 conversation_notes 表，不参与搜索/导出/统计）
- **配置导入导出** + 批量加标签 + 自定义标题（空 = 恢复原始）
- **Prompt 复用 / 会话续做**：write_clipboard 自定义 Tauri command（绕开 macOS WKWebView 剪贴板限制）
- **UI 体系**：自定义 ScrollArea 组件（WKWebView 滚动条兼容）、可拖拽 resizer、暗色/亮色主题协调、全页 max-width 布局
- **底部状态栏** + 排序置顶 + 用户偏好持久化

### Fixed
- 项目页「查看会话」SQL JOIN 列名错（sqlite no such column）
- 重置时间范围改为用户自选 + 修 import_state 残留导致「重置 = 数据丢失」
- ScrollArea 滚轮失灵、热力图 cell 变形/黑屏回归、activity_stats tuple 序列化
- 第 26 轮 4 区并发体检：32 findings → 0

### Engineering
- CI：修复三类历史失败 + clippy 1.97+ 新增 lint + rustfmt 版本要求
- 安全：启用 Dependabot + CodeQL；修 supply-chain advisory 3 个（2 完成 + 1 个上游 blocked：RUSTSEC-2026-0253 lru，等 tantivy 升级，CI 已容忍）
- 测试增长：workspace 379 + Tauri 13 + 前端 344（全绿）；ESLint 0 error

## [0.3.0] - 2026-08-15

### Governance Closed-Loop (治理闭环，三批次)
- **Budget alerting**: notify_on_exceed now enforced (settings toggle + topbar global budget bar + over-limit toast with per-month dedup); month-end cost/token projection (daily-run-rate extrapolation)
- **Audit disposition**: findings persisted fingerprints (V11 audit_finding_states), ignore / false-positive whitelist, per-conversation rescan, policy rule enable/disable switches (was delete-only)
- **Notification system**: in-app toasts (budget/audit/weekly/retention) — none existed before
- **Conversation governance**: favorite star + tag editing (backend APIs existed, UI was zero), archive, soft-delete + recycle-bin view with restore, hard delete with typed「删除」confirmation
- **Hard delete now cascades**: raw blob + tantivy documents + governance log (previously leaked both)
- **Timeline fixed (M15)**: messages+events merged by timestamp (was unsorted concat), event timestamps shown (EventDto.created_at_ms added), cap 100 → 2000
- **Data lifecycle**: storage dashboard (db/raw/index), orphan-blob GC with 1h race protection, retention policy (auto-archive >N days at startup), search-index rebuild
- **Weekly report automation**: auto-generated when >7 days stale into app_data/reports/ + manual button
- **Governance audit trail**: audit_logs table enabled — every sensitive action (reset/GC/delete/policy/disposition) recorded and shown in Settings
- **Dashboard**: per-card visibility toggles (persisted), daily cache-hit trend chart, automation watch-list (read-only principle preserved)

### Fixed
- **Search delete was silently broken**: "raw" tokenizer was actually SimpleTokenizer — underscore IDs were tokenized so delete_term never matched; switched to RawTokenizer + realistic-ID regression test + rebuild-index migration command for existing indexes
- MSRV job/toolchain: lockfile requires 1.88 (declared 1.75 was fictional)

### Tests
- 371 workspace (was 361) + 7 tauri (was 4... now 7) + 34 frontend (was 24)

## [0.2.1] - 2026-08-15

### Security
- **Search snippet XSS fixed (stored)**: Tantivy & FTS5 highlight paths both HTML-escape output; CSP enabled in tauri.conf.json (was null)
- **Backup KDF upgraded to Argon2id**: random 16-byte salt per backup (v2 format); v1 backups still restorable; zip-slip path validation + length-field bounds (no panic on crafted files)
- **Redaction coverage extended**: content_json now redacted in JSON exports; custom rules applied on GUI & batch export paths (was CLI-single-only); new patterns: sk-proj-/sk-ant- (hyphenated keys), glpat-, xox[baprs]-, AIza, bare JWT, PEM private key blocks
- **Daemon hardening**: 16MiB per-line request cap (capped reader), panic recovery via catch_unwind (handler crash no longer kills daemon)
- **Audit HTML report**: rule names now escaped (was raw injection point)

### Performance
- **Import throughput 1575 → 3903 msg/s (2.48x)**: synchronous=FULL → NORMAL (WAL-recommended), all 4 legacy per-message upsert paths unified onto single-transaction import_conversation_batch (Tauri import_file, daemon provider.sync, CLI import/import_raw)
- **N+1 eliminated on conversation list**: one GROUP BY for all child counts (was 1 query per conversation on every UI refresh)
- **RawStore dedup short-circuit**: existing content-hash objects skip zstd-9 recompression + rewrite + fsync
- **Audit scan O(n²) → O(n)**: OFFSET pagination replaced with keyset (WHERE m.id > last)
- **conversation.similar bounded**: 100 candidates x 20 messages cap (was: entire DB in memory)
- **Heavy commands off the async runtime**: auto_sync/ops_sync/audit/import wrapped in block_in_place; ops_sync collects (lock-free) before taking the write lock
- **daemon read path on read connection**: all read handlers use read_repo (was: write lock for everything)
- **Tantivy writer heap centralized** as ch_search::DEFAULT_WRITER_HEAP

### Fixed
- import_conversation_batch no longer overwrites conv.workspace_id with NULL when workspace_name is None
- IS_BUSY panic-safety: RAII BusyGuard (a panic no longer permanently blocks sync/reset)
- 7 silent error swallows now logged (import-state persistence failures caused invisible duplicate imports)
- MSRV violation: NonZero::get fn-ref (stable 1.79) replaced with 1.75-compatible call

### Changed
- Error codes actually classified now: 139 internal_err sites split into storage/search/import/io (was: everything Internal)
- open_db deduplicated into ch_adapter_sdk::open_readonly (3 copies removed)
- README updated: Threadock branding, V10 schema/22 tables, current crate tree, corrected doc paths
- Clippy clean under rust 1.95 pedantic (37 new-lint fixes across workspace)

### Refactored
- **storage/repository.rs split (3373 → 2082 lines)**: ops metrics into `repository/ops_queries.rs` (25 methods), audit/policy/budget into `repository/audit_repo.rs`, knowledge persistence into `repository/knowledge_repo.rs`, settings/redaction rules into `repository/settings.rs` — public re-export paths unchanged
- **auto_sync_inner table-driven**: 5 copy-pasted provider blocks replaced by `source_table()` descriptor table + one generic loop; JSON output keys byte-identical (frontend contract)
- **src-tauri/lib.rs split (1913 → 174 lines)**: commands organized into `commands/{conversations,import,ops,audit,export_cmd,dto}` with shared helpers in `commands/mod.rs`

### Engineering
- **Frontend testing from zero**: vitest + Testing Library (14 tests incl. snippet XSS regression), ESLint (typescript-eslint + react-hooks, 0 errors)
- **CI extended**: workspace tests on ubuntu/macos/windows matrix, MSRV job (1.88 — declared 1.75 was fictional, lockfile requires 1.88; verified locally), cargo-audit supply-chain job, frontend lint+test steps
- **Tauri command layer tests from zero**: source_table/auto_sync roundtrip (output-key contract), import_file_inner roundtrip + idempotency

### Tests
- 361 workspace tests (was 342) + 3 Tauri + 14 frontend: +XSS escape (tantivy/fts5), +Argon2 salt/zip-slip/truncated-backup rejection, +content_json redaction, +capped-line reader, +batch workspace preservation, +bulk child counts, +RawStore idempotency


## [0.2.0] - 2026-08-15

### Added
- **M1-M15 CodeAgentOps**: Full observability platform for AI coding agents
  - M1-M2: Metrics collection (4 agents, 44K+ request-level usage records)
  - M3: Governance dashboard with animated charts
  - M4: Security audit engine (sensitive info + dangerous commands)
  - M5: Policy, budget, and pricing model
  - M6: Asset inventory (skills/plugins across all agents)
  - M7: Cost attribution by project + cache hit rate analysis
  - M8: Automation/cron task governance
  - M9: Anomaly detection (error spikes, retry storms, context exceeded)
  - M10: Agent health scoring (stability 0-100)
  - M11: Latency P50/P95 percentile tracking
  - M12: Token waste detection (context accumulation patterns)
  - M13: Agent side-by-side benchmark comparison
  - M14: Weekly HTML report generation
  - M15: Conversation timeline view
- **5 AI IDE adapters**: ZCode, Claude Code, Cursor, MiniMax Code, Codex
- **Dual-connection SQLite**: WAL mode read/write separation for zero-lock UI
- **All 56 Tauri commands async**: Non-blocking IPC on tokio runtime
- **Collapsible left sidebar**: 5-tab navigation with icon-only collapse mode
- **Incremental import**: Stale detection via source update timestamps
- **10-minute auto-sync**: Background data refresh with cancel support
- **Dark/light theme**: CSS variable design system with persistence

### Performance
- WAL dual-connection: reads never blocked by writes (6ms concurrent queries)
- Chunked batch transactions: 2000 rows per commit
- Single tantivy commit per sync cycle
- Fire-and-forget ops_sync: zero blocking on page render
- Parallel codex collection: 8 threads, 8s → 1.8s

### Fixed
- providers.adapter_id NOT NULL constraint crash (silent import failures)
- MiniMax hidden session filtering (visibility vs archived distinction)
- ZCode subagent_child parent linkage (424 orphan children repaired)
- Audit UTF-8 char boundary panic (multibyte context slicing)
- Invalid Date in risk calls (OffsetDateTime serialization → ms)
- ops_overview parameter count mismatch (10 placeholders, 1 param)
- Import freshness via V10 import_state table

## [0.1.0] - 2026-08-02

### Initial Release
- Core conversation archival and search platform
- 4 AI IDE adapters with read-only snapshot principle
- Tantivy full-text search with N-gram Chinese tokenization
- BLAKE3 content-addressed raw storage with zstd compression
- Encrypted backup (XChaCha20-Poly1305)
- Redaction engine (7 builtin + custom regex rules)
