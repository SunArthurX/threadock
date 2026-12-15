# WorkBuddy Adapter Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** threadock 新增 WorkBuddy（腾讯桌面 Agent）只读来源：发现、解析、导入、auto_sync、来源标识，能力与既有来源同级。

**Architecture:** 新建适配器 crate `ch-adapter-workbuddy`，两份职责分明的文件：`lib.rs` 解析转录 JSONL（用户正文提取 / 思考 / 工具配对），`index.rs` 读 SQLite 会话索引并负责发现层。转录是内容的唯一来源，索引库只提供标题 / 模型 / 软删除，读不到时整体退回纯文件模式。应用层沿用表驱动的 `source_table` 接线。

**Tech Stack:** Rust（workspace，MSRV 1.88）、rusqlite 0.31（bundled）、serde_json、time、Tauri 2 命令层、React + TypeScript 前端。

**Spec:** `docs/superpowers/specs/2026-12-14-workbuddy-adapter-design.md`

## Global Constraints

- **范围**：只新增 WorkBuddy 来源。不改 sun-harness 及任何既有适配器、live-monitor、handoff、ops-metrics、export、storage。
- **命名（逐字）**：Provider 字符串 `"workbuddy"`（枚举成员 `Provider::Workbuddy`）；provider_id `"prov_workbuddy"`；stat_key `"workbuddy"`；workspace `"WorkBuddy"`；命令 `list_workbuddy_sessions` / `import_from_workbuddy`；crate 包名 `ch-adapter-workbuddy`。
- **payload 键名**（前端 `ContextView` / `MessageEvents` 读这些键）：思考 `thinking`；注入块 `block` + `kind`（`system-reminder` | `meta`）；工具事件 `tool` + `input`，`Bash` 另有 `cmd`，配对结果后有 `output`，结果未完成时另有 `status` 与 `error`。
- **全保真**：工具输出、工具入参、思考、注入块一律不截断（只对事件「摘要」截断：命令首行 120 字、路径 / subject 80 字、上下文事件摘要 100 字）。
- **事件 payload 中不出现 `unwrap()`**：工作区 clippy 带 `-W clippy::unwrap_used -D warnings`，测试里用 `expect` / `unwrap_or_default`。
- **依赖**：rusqlite 写成 `rusqlite = { version = "0.31", features = ["bundled"] }`。前端用 npm，不用 pnpm。
- **测试夹具单源**：会话行常量与索引库夹具只在适配器 crate 的 `test_support` 模块定义一份；应用层测试经它的 `test-support` feature 复用，不复制夹具代码。
- **clippy 旗标（CI 同款，`scripts/precheck.sh` 的 `CLIPPY_FLAGS`）**：`-D warnings -A unknown_lints -W clippy::unwrap_used -W clippy::pedantic -A clippy::missing_errors_doc -A clippy::missing_panics_doc -A clippy::cast_precision_loss -A clippy::cast_possible_wrap -A clippy::cast_sign_loss -A clippy::cast_possible_truncation -A clippy::doc_markdown -A clippy::assert_is_empty`。
- **提交**：每个 Task 结束提交一次，提交信息用仓库惯例 `type(scope): 中文摘要`。提交会触发 pre-commit 钩子跑全量 lint 预检（冷启动 5 分钟以上），耐心等待，**不要用 `--no-verify`**。Rust 任务提交前先 `cargo fmt --all`（根 workspace）和 `cd apps/desktop/src-tauri && cargo fmt --all`。
- **工作分支**：`feature/workbuddy-adapter`（已存在，`master` 不动）。

## File Structure

| 文件 | 职责 | 动作 |
|---|---|---|
| `crates/domain/src/lib.rs` | `Provider` 枚举 | 改 |
| `crates/adapter-workbuddy/Cargo.toml` | crate 清单 | 建 |
| `crates/adapter-workbuddy/src/lib.rs` | 转录解析：消息正文、思考、工具配对；`parse_session` 入口 | 建 |
| `crates/adapter-workbuddy/src/index.rs` | SQLite 索引 + 发现层 `discover_sessions` | 建 |
| `crates/adapter-workbuddy/src/test_support.rs` | 测试夹具（真实形态的会话行 + 索引库）；`test-support` feature 向应用层测试开放 | 建 |
| `Cargo.toml` / `Cargo.lock`（根） | workspace 成员与锁 | 改 |
| `apps/desktop/src-tauri/Cargo.toml` / `Cargo.lock` | 应用依赖 + dev 依赖（开 `test-support` feature） | 改 |
| `apps/desktop/src-tauri/src/commands/import.rs` | home 解析、两条命令、`source_table` 段、统计键、单测 | 改 |
| `apps/desktop/src-tauri/src/lib.rs` | 命令注册、空环境契约测试 | 改 |
| `apps/desktop/src-tauri/examples/typegen.rs` + `docs/api.md` | 命令清单与再生文档 | 改 |
| `apps/desktop/src-tauri/src/adapter_journeys.rs` | 端到端旅程 | 改 |
| `apps/desktop/src/{types,ops-types,ImportMenu,OverviewCards,ConversationList,App}.tsx|ts` | 来源标签 / 配色 / chips / 文案 | 改 |
| `apps/desktop/src/__tests__/pure.test.ts` | `sourceLabel` 单测 | 改 |
| `README.md` / `README.zh-CN.md` | 来源清单 | 改 |

所有命令默认在仓库根目录 `/Users/sunqingguang/Downloads/06.code/threadock` 执行，另有说明的除外。

---

### Task 1: `Provider::Workbuddy` 枚举

**Files:**
- Modify: `crates/domain/src/lib.rs`（枚举 ~line 56、`as_str` ~line 76、`from_str` ~line 100、roundtrip 测试列表 ~line 666）

**Interfaces:**
- Produces: `ch_domain::Provider::Workbuddy`，`as_str() == "workbuddy"`，serde 名 `"workbuddy"`。Task 2 起的适配器 crate 依赖它。

- [ ] **Step 1: 写失败的测试**

在 `crates/domain/src/lib.rs` 的 `mod tests` 里，把 `Provider::Workbuddy` 加进 `provider_roundtrip` 的列表（`Provider::SunHarness,` 之后），并新增一个测试：

```rust
    #[test]
    fn provider_workbuddy_wire_name() {
        assert_eq!(Provider::Workbuddy.as_str(), "workbuddy");
        let json = serde_json::to_string(&Provider::Workbuddy).expect("unexpected None");
        assert_eq!(json, "\"workbuddy\"");
        assert_eq!("workbuddy".parse::<Provider>(), Ok(Provider::Workbuddy));
    }
```

- [ ] **Step 2: 运行测试，确认失败**

Run: `cargo test -p ch-domain provider`
Expected: 编译失败，`error[E0599]: no variant named `Workbuddy` found for enum `Provider``

- [ ] **Step 3: 实现**

枚举末尾（`SunHarness` 成员之后）追加：

```rust
    /// WorkBuddy（腾讯桌面 Agent）。
    /// 按上方约定追加到枚举末尾，保证已有成员序列化稳定。
    #[serde(rename = "workbuddy")]
    Workbuddy,
```

`as_str` 的 `match` 里（`Provider::SunHarness => "sun-harness",` 之后）追加：

```rust
            Provider::Workbuddy => "workbuddy",
```

`FromStr` 的 `match` 里（`"sun-harness" => Ok(Provider::SunHarness),` 之后）追加：

```rust
            "workbuddy" => Ok(Provider::Workbuddy),
```

- [ ] **Step 4: 运行测试，确认通过**

Run: `cargo test -p ch-domain provider`
Expected: `provider_roundtrip` 与 `provider_workbuddy_wire_name` 都是 `ok`，`test result: ok`

- [ ] **Step 5: 提交**

```bash
cargo fmt --all
git add crates/domain/src/lib.rs
git commit -m "feat(domain): Provider::Workbuddy 来源枚举"
```

---

### Task 2: 适配器 crate 骨架 + 消息解析

本任务结束时：crate 能解析用户 / 助手消息、思考、文件内标题；提醒块剥出正文并转 `SystemBlock` 事件。工具配对（Task 3）和索引库（Task 4）在它之上叠加。

**Files:**
- Create: `crates/adapter-workbuddy/Cargo.toml`
- Create: `crates/adapter-workbuddy/src/lib.rs`
- Create: `crates/adapter-workbuddy/src/test_support.rs`
- Modify: `Cargo.toml`（根，workspace members）、`Cargo.lock`（随构建自动更新）

**Interfaces:**
- Consumes: `ch_domain::Provider::Workbuddy`（Task 1）、`ch_domain::{EventType, Role}`、`ch_normalization::{RawConversation, RawEvent, RawMessage}`。
- Produces:
  - `pub enum WorkBuddyError { Io(std::io::Error), NotFound(String), Empty(String) }`
  - `pub type AdapterResult<T> = Result<T, WorkBuddyError>`
  - `pub const ADAPTER_ID: &str = "workbuddy"`、`pub const PROVIDER: Provider = Provider::Workbuddy`
  - crate 私有（Task 3/4 继续用）：`fn parse_file(file_path: &Path) -> AdapterResult<RawConversation>`、`fn for_each_line(path: &Path, f: impl FnMut(&str)) -> AdapterResult<()>`、`fn parse_line(line: &str) -> Option<serde_json::Value>`、`fn nonblank_str(v: &Value, key: &str) -> Option<String>`、`fn session_id_from_path(path: &Path) -> String`、`fn ms_to_ts(ms: i64) -> Option<time::OffsetDateTime>`、`fn truncate_chars(s: &str, max: usize) -> String`、`struct Parser`（含 `handle`、`into_conversation`）。
  - 测试夹具 `test_support::{USER_TURN, THINKING, ASSISTANT, AI_TITLE, TASK_NOTE, ASSISTANT_INTERRUPTED, write_session}`。

- [ ] **Step 1: 建 crate 清单并加入 workspace**

`crates/adapter-workbuddy/Cargo.toml`：

```toml
[package]
name = "ch-adapter-workbuddy"
description = "WorkBuddy（腾讯桌面 Agent）Adapter：读取 ~/.workbuddy/projects 下 <id>.jsonl 与 workbuddy.db 索引（plan §10.5）"
version.workspace = true
edition.workspace = true
rust-version.workspace = true
license.workspace = true

[dependencies]
ch-adapter-sdk = { path = "../adapter-sdk" }
ch-domain = { path = "../domain" }
ch-normalization = { path = "../normalization" }
thiserror.workspace = true
serde_json.workspace = true
rusqlite = { version = "0.31", features = ["bundled"] }
time.workspace = true

# 把测试夹具开放给 threadock 应用的测试（夹具单源）；生产构建不开
[features]
test-support = []

[dev-dependencies]
tempfile = "3"
```

根 `Cargo.toml` 的 `members` 里，`"crates/adapter-sun-harness",` 之后追加一行：

```toml
    "crates/adapter-workbuddy",
```

- [ ] **Step 2: 写测试夹具**

`crates/adapter-workbuddy/src/test_support.rs`（夹具行照搬真实转录的字段名与形态，内容脱敏）：

```rust
//! 测试夹具：贴近真实 schema 的 WorkBuddy 会话行与索引库。
//! 适配器自己的测试和 threadock 应用的测试共用（`test-support` feature），
//! 夹具只在这里定义一份。

use std::path::{Path, PathBuf};

/// 三块形态的用户消息：环境上下文提醒 + 附加数据提醒 + 真实提问。
pub const USER_TURN: &str = r#"{"id":"m1","timestamp":1797215279838,"type":"message","role":"user","content":[{"type":"input_text","text":"<system-reminder data-role=\"user-context\">\n<user_info>\nOS Version: darwin\n</user_info>\n</system-reminder>"},{"type":"input_text","text":"<system-reminder data-role=\"additional-data\">\n<current_time>\nMonday\n</current_time>\n</system-reminder>"},{"type":"input_text","text":"<user_query>将飞书中的知识库下载到本地</user_query>"}],"providerData":{"agent":"cli","startsNewUserRequest":true},"sessionId":"wb-1","cwd":"/Users/me/proj"}"#;

/// 思考过程（rawContent 里是 reasoning_text 块）。
pub const THINKING: &str = r#"{"id":"r1","parentId":"m1","timestamp":1797215284615,"type":"reasoning","providerData":{"model":"hy4-flash-free","requestModelName":"Hy4 flash"},"content":[],"rawContent":[{"type":"reasoning_text","text":"用户想下载知识库，先看目录。"}],"sessionId":"wb-1","cwd":"/Users/me/proj"}"#;

/// 助手正文（带 usage）。
pub const ASSISTANT: &str = r#"{"id":"a1","parentId":"r1","timestamp":1797215284707,"type":"message","role":"assistant","providerData":{"model":"hy4-flash-free"},"status":"completed","content":[{"type":"output_text","text":"我先看一下目录。"}],"message":{"usage":{"input_tokens":34016,"output_tokens":81,"total_tokens":34097}},"sessionId":"wb-1","cwd":"/Users/me/proj"}"#;

/// 文件内 AI 标题行。
pub const AI_TITLE: &str = r#"{"id":"t1","timestamp":1797215280408,"type":"ai-title","aiTitle":"下载飞书知识库","sessionId":"wb-1","cwd":"/Users/me/proj"}"#;

/// isMeta 的用户消息（后台任务通知）：不进消息流。
pub const TASK_NOTE: &str = r#"{"id":"n1","timestamp":1797215288000,"type":"message","role":"user","content":[{"type":"input_text","text":"<task-notification>\n<task-id>tgY0iF</task-id>\n<status>completed</status>\n</task-notification>"}],"providerData":{"isMeta":true},"sessionId":"wb-1","cwd":"/Users/me/proj"}"#;

/// 被用户打断的助手消息（status=incomplete）。
pub const ASSISTANT_INTERRUPTED: &str = r#"{"id":"a9","parentId":"m1","timestamp":1797215290000,"type":"message","role":"assistant","status":"incomplete","providerData":{"agent":"cli","error":{"message":"Interrupted by user","isNetworkError":false,"isStreamTimeout":false,"isRetryable":false}},"content":[{"type":"output_text","text":"Interrupted by user"}],"sessionId":"wb-1","cwd":"/Users/me/proj"}"#;

/// 在 `<projects>/<cwd 编码>/` 下写一条会话，返回文件路径。
pub fn write_session(projects: &Path, id: &str, lines: &[&str]) -> PathBuf {
    let dir = projects.join("Users-me-proj");
    std::fs::create_dir_all(&dir).expect("mkdir failed");
    let path = dir.join(format!("{id}.jsonl"));
    std::fs::write(&path, lines.join("\n")).expect("write failed");
    path
}
```

- [ ] **Step 3: 写失败的测试**

新建 `crates/adapter-workbuddy/src/lib.rs`，先只放下面这个模块声明和测试模块（实现留到 Step 5）：

```rust
/// 测试夹具；`test-support` feature 让应用层测试也能用（夹具单源）。
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
```

测试模块：

```rust
#[cfg(test)]
mod tests {
    use super::test_support::{AI_TITLE, ASSISTANT, ASSISTANT_INTERRUPTED, TASK_NOTE, THINKING, USER_TURN};
    use super::*;

    /// 解析一组会话行（落在临时根目录的 projects 下）。
    fn parse_lines(dir: &Path, lines: &[&str]) -> RawConversation {
        let path = test_support::write_session(&dir.join("projects"), "wb-1", lines);
        parse_file(&path).expect("parse failed")
    }

    /// payload / content_json 里某个字符串字段的取值。
    fn str_of(v: Option<&Value>, path: &str) -> Option<String> {
        v.and_then(|x| x.pointer(path))
            .and_then(Value::as_str)
            .map(String::from)
    }

    #[test]
    fn user_body_strips_reminders_and_keeps_them_as_system_blocks() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let raw = parse_lines(dir.path(), &[USER_TURN, THINKING, ASSISTANT, AI_TITLE]);

        assert_eq!(raw.provider, Provider::Workbuddy);
        assert_eq!(raw.source_conversation_id, "wb-1");
        assert_eq!(raw.messages.len(), 2, "提醒块移出消息流后：用户 + 助手各 1 条");
        assert_eq!(raw.messages[0].role, Role::User);
        assert_eq!(
            raw.messages[0].text.as_deref(),
            Some("将飞书中的知识库下载到本地")
        );
        assert_eq!(raw.messages[0].source_message_id.as_deref(), Some("m1"));
        assert_eq!(raw.messages[1].role, Role::Assistant);
        assert_eq!(raw.messages[1].text.as_deref(), Some("我先看一下目录。"));
        assert_eq!(
            raw.messages[1]
                .content_json
                .as_ref()
                .and_then(|c| c.pointer("/usage/input_tokens"))
                .and_then(Value::as_i64),
            Some(34016),
            "usage 应进 content_json"
        );

        // 上下文事件：2 个提醒块 + 1 条 thinking
        assert_eq!(raw.events.len(), 3);
        assert_eq!(raw.events[0].event_type, EventType::SystemBlock);
        assert_eq!(str_of(raw.events[0].payload_json.as_ref(), "/kind").as_deref(), Some("system-reminder"));
        assert!(str_of(raw.events[0].payload_json.as_ref(), "/block")
            .unwrap_or_default()
            .starts_with("<system-reminder data-role=\"user-context\">"));
        assert_eq!(raw.events[0].source_event_id.as_deref(), Some("m1#reminder-0"));
        assert_eq!(raw.events[1].source_event_id.as_deref(), Some("m1#reminder-1"));
        assert_eq!(raw.events[2].event_type, EventType::Thinking);
        assert_eq!(
            str_of(raw.events[2].payload_json.as_ref(), "/thinking").as_deref(),
            Some("用户想下载知识库，先看目录。")
        );

        assert_eq!(raw.title.as_deref(), Some("下载飞书知识库"), "ai-title 行是文件侧标题");
        assert_eq!(raw.model.as_deref(), Some("hy4-flash-free"));
        assert_eq!(
            raw.started_at.map(|t| t.unix_timestamp_nanos() / 1_000_000),
            Some(1_797_215_279_838)
        );
    }

    #[test]
    fn nested_reminder_inside_user_query_is_stripped() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        // 旧版单块形态：提醒与提问同在一个文本块里，提问内部还嵌着提醒
        let line = r#"{"id":"m1","timestamp":1797215279838,"type":"message","role":"user","content":[{"type":"input_text","text":"<system-reminder data-role=\"user-context\">\n环境上下文\n</system-reminder><user_query>帮我排查<system-reminder>\n定时任务提醒\n</system-reminder>这个问题</user_query>"}],"sessionId":"wb-1"}"#;
        let raw = parse_lines(dir.path(), &[line, ASSISTANT]);
        assert_eq!(raw.messages[0].text.as_deref(), Some("帮我排查这个问题"));
        let ids: Vec<&str> = raw
            .events
            .iter()
            .filter(|e| e.event_type == EventType::SystemBlock)
            .map(|e| e.source_event_id.as_deref().unwrap_or_default())
            .collect();
        assert_eq!(ids, vec!["m1#reminder-0", "m1#reminder-1"]);
    }

    #[test]
    fn without_user_query_body_is_remainder_and_reminder_only_yields_no_message() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let plain = r#"{"id":"m1","timestamp":1797215279838,"type":"message","role":"user","content":[{"type":"input_text","text":"<system-reminder data-role=\"additional-data\">\n<current_time>\n周一\n</current_time>\n</system-reminder>直接提问"}],"sessionId":"wb-1"}"#;
        let raw = parse_lines(dir.path(), &[plain, ASSISTANT]);
        assert_eq!(raw.messages[0].text.as_deref(), Some("直接提问"), "没有 user_query 时正文是去掉提醒后的剩余文本");

        let dir2 = tempfile::TempDir::new().expect("tempdir failed");
        let only_reminder = r#"{"id":"m1","timestamp":1797215279838,"type":"message","role":"user","content":[{"type":"input_text","text":"<system-reminder>\n只有提醒\n</system-reminder>"}],"sessionId":"wb-1"}"#;
        let raw2 = parse_lines(dir2.path(), &[only_reminder, ASSISTANT]);
        assert_eq!(raw2.messages.len(), 1, "只有提醒块时不产生用户消息");
        assert_eq!(raw2.messages[0].role, Role::Assistant);
        assert_eq!(raw2.events.len(), 1);
        assert!(raw2.title.is_none(), "没有用户正文就没有标题兜底");
    }

    #[test]
    fn unclosed_reminder_extends_to_end_of_text() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let line = r#"{"id":"m1","timestamp":1797215279838,"type":"message","role":"user","content":[{"type":"input_text","text":"<user_query>保留我</user_query><system-reminder>\n未闭合的提醒"}],"sessionId":"wb-1"}"#;
        let raw = parse_lines(dir.path(), &[line, ASSISTANT]);
        assert_eq!(raw.messages[0].text.as_deref(), Some("保留我"));
        let block = raw
            .events
            .iter()
            .find(|e| e.event_type == EventType::SystemBlock)
            .expect("system block");
        assert!(str_of(block.payload_json.as_ref(), "/block")
            .unwrap_or_default()
            .ends_with("未闭合的提醒"));
    }

    #[test]
    fn meta_note_interrupted_assistant_and_images() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let with_images = r#"{"id":"m1","timestamp":1797215279838,"type":"message","role":"user","content":[{"type":"input_text","text":"<system-reminder>\n环境上下文\n</system-reminder><user_query>看这两张图</user_query>"},{"type":"input_image","image":{"type":"image_blob_ref","blob_id":"dca6","mime":"image/jpeg","size":143875,"blob_path":"/Users/me/.workbuddy/blobs/dc/dca6.jpg","original_filename":"photo.jpg"}},{"type":"image_blob_ref","original_filename":"Clipboard_Screenshot.png","mime":"image/png","size":"21715","blob_id":"d873"}],"sessionId":"wb-1"}"#;
        let raw = parse_lines(dir.path(), &[with_images, TASK_NOTE, ASSISTANT_INTERRUPTED]);

        // 图片块：占位行进正文，元数据进 content_json（不读 blob）
        assert_eq!(
            raw.messages[0].text.as_deref(),
            Some("看这两张图\n[图片: photo.jpg]\n[图片: Clipboard_Screenshot.png]")
        );
        let attachments = raw.messages[0]
            .content_json
            .as_ref()
            .and_then(|c| c.get("attachments"))
            .and_then(Value::as_array)
            .expect("attachments");
        assert_eq!(attachments.len(), 2);
        assert!(!raw.messages[0].text.as_deref().unwrap_or_default().contains("blob_path"));

        // isMeta 消息不进消息流：用户 + 被打断的助手
        assert_eq!(raw.messages.len(), 2);
        let meta_block = raw
            .events
            .iter()
            .find(|e| str_of(e.payload_json.as_ref(), "/kind").as_deref() == Some("meta"))
            .expect("meta block");
        assert!(str_of(meta_block.payload_json.as_ref(), "/block")
            .unwrap_or_default()
            .starts_with("<task-notification>"));

        // 被打断的助手：文本保留，status / error 进 content_json
        let interrupted = &raw.messages[1];
        assert_eq!(interrupted.text.as_deref(), Some("Interrupted by user"));
        let cj = interrupted.content_json.as_ref().expect("content json");
        assert_eq!(str_of(Some(cj), "/status").as_deref(), Some("incomplete"));
        assert_eq!(str_of(Some(cj), "/error/message").as_deref(), Some("Interrupted by user"));
    }

    #[test]
    fn title_falls_back_to_first_user_body_and_reads_session_meta() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        // 没有 ai-title 行：取首条用户正文前 60 字
        let long_body = format!(
            r#"{{"id":"m1","timestamp":1797215279838,"type":"message","role":"user","content":[{{"type":"input_text","text":"<user_query>{}</user_query>"}}],"sessionId":"wb-1"}}"#,
            "长".repeat(80)
        );
        let raw = parse_lines(dir.path(), &[long_body.as_str(), ASSISTANT]);
        assert_eq!(
            raw.title,
            Some(format!("{}…", "长".repeat(60))),
            "标题兜底截到 60 字"
        );

        // session-meta 里的 sessionTitle 是文件侧的第二个兜底
        let dir2 = tempfile::TempDir::new().expect("tempdir failed");
        let session_meta = r#"{"type":"session-meta","id":"sm1","sessionId":"wb-1","timestamp":1797215280213,"meta":{"codebuddy.ai/hostKind":"unopted","codebuddy.ai/sessionTitle":[{"type":"ai-title","id":"x1","timestamp":1797215280408,"aiTitle":"元信息里的标题"}]}}"#;
        let raw2 = parse_lines(dir2.path(), &[USER_TURN, session_meta, ASSISTANT]);
        assert_eq!(raw2.title.as_deref(), Some("元信息里的标题"));

        // ai-title 行优先于 session-meta
        let dir3 = tempfile::TempDir::new().expect("tempdir failed");
        let raw3 = parse_lines(dir3.path(), &[USER_TURN, session_meta, AI_TITLE, ASSISTANT]);
        assert_eq!(raw3.title.as_deref(), Some("下载飞书知识库"));
    }

    #[test]
    fn torn_final_line_is_skipped() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let raw = parse_lines(dir.path(), &[USER_TURN, ASSISTANT, AI_TITLE]);
        assert_eq!(raw.messages.len(), 2);
        let path = dir.path().join("projects/Users-me-proj/wb-1.jsonl");
        let mut content = std::fs::read_to_string(&path).expect("read");
        content.push_str("\n{\"id\":\"c9\",\"timestamp\":17972152"); // 崩溃留下的半截行
        std::fs::write(&path, content).expect("write");
        let raw2 = parse_file(&path).expect("parse");
        assert_eq!(raw2.messages.len(), 2, "坏行不应影响有效行");
    }

    #[test]
    fn session_without_messages_is_empty() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let path = test_support::write_session(
            &dir.path().join("projects"),
            "wb-empty",
            &[r#"{"id":"u1","timestamp":1797215312135,"type":"context-usage","contextTokens":40298}"#],
        );
        match parse_file(&path) {
            Err(WorkBuddyError::Empty(id)) => assert_eq!(id, "wb-empty"),
            other => panic!("expected Empty, got {other:?}"),
        }
    }

    #[test]
    fn missing_file_is_not_found() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        match parse_file(&dir.path().join("nope.jsonl")) {
            Err(WorkBuddyError::NotFound(_)) => {}
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    #[test]
    fn normalize_pipeline_accepts_raw() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let raw = parse_lines(dir.path(), &[USER_TURN, THINKING, ASSISTANT, AI_TITLE]);
        let normalized = ch_normalization::normalize(raw).expect("normalize failed");
        assert_eq!(normalized.messages.len(), 2);
        assert_eq!(normalized.conversation.provider, Provider::Workbuddy);
        assert!(normalized.conversation.title.is_some());
    }
}
```

- [ ] **Step 4: 运行测试，确认失败**

Run: `cargo test -p ch-adapter-workbuddy`
Expected: 编译失败（`parse_file`、`WorkBuddyError`、`Provider::Workbuddy` 之外的符号未定义，如 `cannot find function parse_file`）

- [ ] **Step 5: 写实现**

`crates/adapter-workbuddy/src/lib.rs`：用下面的内容替换文件头部（模块文档必须在所有 item 之前），Step 3 的测试模块原样接在后面：

```rust
//! WorkBuddy（腾讯桌面 Agent）Adapter：只读导入 `~/.workbuddy` 下的会话。
//!
//! ## 数据源
//!
//! - 转录：`<root>/projects/<cwd 把 / 替换成 ->/<session-uuid>.jsonl`，每行一个
//!   JSON 事件，`timestamp` 为 Unix 毫秒。行类型：`message`（user / assistant）、
//!   `reasoning`、`function_call` / `function_call_result`（按 `callId` 配对）、
//!   `ai-title`、`session-meta`；`acp-terminal-state` / `context-usage` /
//!   `file-history-snapshot` 忽略
//! - 索引：`<root>/workbuddy.db` 的 `sessions` 表，标题与模型的权威来源；
//!   读不到时整体退回纯文件模式（标题取文件内 `ai-title`，不做已删过滤）
//!
//! 用户消息的真实提问包在 `<user_query>…</user_query>` 里，其余是
//! `<system-reminder>` 环境上下文：前者进消息正文，后者保留为 `SystemBlock` 事件。
//! 思考过程（`reasoning`）保留为 `Thinking` 事件。
//!
//! ## 能力
//!
//! - `discover_sessions`：会话列表（面板 / auto_sync 发现用）
//! - `parse_session`：单条会话 → `RawConversation`

/// 测试夹具；`test-support` feature 让应用层测试也能用（夹具单源）。
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

use ch_domain::{EventType, Provider, Role};
use ch_normalization::{RawConversation, RawEvent, RawMessage};
use serde_json::Value;
use std::io::BufRead;
use std::path::Path;
use thiserror::Error;
use time::OffsetDateTime;

pub type AdapterResult<T> = std::result::Result<T, WorkBuddyError>;

#[derive(Debug, Error)]
pub enum WorkBuddyError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("session file not found: {0}")]
    NotFound(String),

    #[error("session {0} has no messages")]
    Empty(String),
}

pub const ADAPTER_ID: &str = "workbuddy";
pub const PROVIDER: Provider = Provider::Workbuddy;

/// JSONL 单行上限：超过视为二进制负载跳过（防超长行内存尖峰）。
const MAX_LINE: usize = 2 * 1024 * 1024;

/// 运行时提醒标签：从用户消息正文剥出，保留为 `SystemBlock` 事件。
const REMINDER_TAGS: &[&str] = &["system-reminder", "automation_system_reminder"];

/// 用户真实提问的包裹标签。
const QUERY_TAG: &str = "user_query";

/// 纯文件解析：只看转录文件。坏行（崩溃留下的半截行）跳过。
fn parse_file(file_path: &Path) -> AdapterResult<RawConversation> {
    if !file_path.exists() {
        return Err(WorkBuddyError::NotFound(
            file_path.display().to_string(),
        ));
    }
    let session_id = session_id_from_path(file_path);
    let mut parser = Parser::default();
    for_each_line(file_path, |line| {
        if let Some(rec) = parse_line(line) {
            parser.handle(&rec);
        }
    })?;
    parser.into_conversation(session_id)
}

/// 单文件解析状态。
#[derive(Debug, Default)]
struct Parser {
    /// 文件内标题：`ai-title` 行优先，其次 `session-meta` 的 `sessionTitle`。
    file_title: Option<String>,
    /// 首个带 `providerData.model` 的行给出的模型名。
    model: Option<String>,
    /// 首行 `timestamp`（Unix 毫秒）。
    started_ms: Option<i64>,
    messages: Vec<RawMessage>,
    /// 高保真上下文事件（thinking / system_block）：单独收集、最后整体追加，
    /// 让重导时存量事件序号稳定。
    context_events: Vec<RawEvent>,
}

impl Parser {
    fn handle(&mut self, rec: &Value) {
        let ts = timestamp_of(rec);
        if self.started_ms.is_none() {
            self.started_ms = rec.get("timestamp").and_then(Value::as_i64);
        }
        if self.model.is_none() {
            self.model = rec
                .pointer("/providerData/model")
                .and_then(Value::as_str)
                .filter(|m| !m.trim().is_empty())
                .map(String::from);
        }
        match rec.get("type").and_then(Value::as_str).unwrap_or("") {
            "message" => match rec.get("role").and_then(Value::as_str) {
                Some("user") => self.on_user(rec, ts),
                Some("assistant") => self.on_assistant(rec, ts),
                _ => {}
            },
            "reasoning" => self.on_reasoning(rec, ts),
            "ai-title" => {
                // ai-title 行后发覆盖先发
                if let Some(t) = nonblank_str(rec, "aiTitle") {
                    self.file_title = Some(t);
                }
            }
            "session-meta" => {
                // 只在没有 ai-title 行时兜底
                if self.file_title.is_none() {
                    self.file_title = session_title_of(rec)
                        .and_then(Value::as_array)
                        .and_then(|a| a.iter().rev().find_map(|s| nonblank_str(s, "aiTitle")));
                }
            }
            // acp-terminal-state / context-usage / file-history-snapshot：忽略
            _ => {}
        }
    }

    /// 用户消息：`isMeta` 整条转系统块；否则剥提醒块、取 `<user_query>` 内文为正文。
    fn on_user(&mut self, rec: &Value, ts: Option<OffsetDateTime>) {
        let text = block_texts(rec.get("content"), "input_text");
        let line_id = line_id(rec);
        if is_meta(rec) {
            if !text.trim().is_empty() {
                self.context_events
                    .push(system_block(&text, "meta", line_id, ts));
            }
            return;
        }
        let (clean, reminders) = split_reminders(&text);
        for (n, block) in reminders.iter().enumerate() {
            let id = line_id.clone().map(|id| format!("{id}#reminder-{n}"));
            self.context_events
                .push(system_block(block, "system-reminder", id, ts));
        }
        let mut body = user_query_or_whole(&clean);
        let attachments = image_attachments(rec.get("content"), &mut body);
        if body.trim().is_empty() {
            return;
        }
        self.messages.push(RawMessage {
            role: Role::User,
            text: Some(body.trim().to_string()),
            content_json: (!attachments.is_empty())
                .then(|| serde_json::json!({ "attachments": attachments })),
            source_message_id: line_id,
            created_at: ts,
        });
    }

    /// 助手消息：`output_text` 按序拼接为正文；usage 与未完成状态进 `content_json`。
    fn on_assistant(&mut self, rec: &Value, ts: Option<OffsetDateTime>) {
        let text = block_texts(rec.get("content"), "output_text");
        if text.trim().is_empty() {
            return;
        }
        let mut content = serde_json::Map::new();
        if let Some(usage) = rec
            .pointer("/message/usage")
            .or_else(|| rec.pointer("/providerData/usage"))
            .filter(|u| u.is_object())
        {
            content.insert("usage".into(), usage.clone());
        }
        let status = rec.get("status").and_then(Value::as_str).unwrap_or("completed");
        if status != "completed" {
            content.insert("status".into(), Value::String(status.to_string()));
            if let Some(err) = rec
                .pointer("/providerData/error")
                .filter(|e| !e.is_null())
            {
                content.insert("error".into(), err.clone());
            }
        }
        self.messages.push(RawMessage {
            role: Role::Assistant,
            text: Some(text),
            content_json: (!content.is_empty()).then(|| Value::Object(content)),
            source_message_id: line_id(rec),
            created_at: ts,
        });
    }

    /// 思考过程 → `Thinking` 事件（全量保留）。
    fn on_reasoning(&mut self, rec: &Value, ts: Option<OffsetDateTime>) {
        let raw = rec
            .get("rawContent")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
            .or_else(|| rec.get("content").and_then(Value::as_array));
        let text = block_texts(raw, "reasoning_text");
        if text.trim().is_empty() {
            return;
        }
        self.context_events.push(RawEvent {
            event_type: EventType::Thinking,
            summary: Some(truncate_chars(text.trim(), 100)),
            payload_json: Some(serde_json::json!({ "thinking": text })),
            source_event_id: line_id(rec),
            created_at: ts,
        });
    }

    fn into_conversation(self, session_id: String) -> AdapterResult<RawConversation> {
        if self.messages.is_empty() {
            return Err(WorkBuddyError::Empty(session_id));
        }
        // 标题兜底：首条用户正文前 60 字
        let Parser {
            file_title,
            model,
            started_ms,
            messages,
            context_events,
        } = self;
        let title = file_title.or_else(|| {
            messages
                .iter()
                .find(|m| m.role == Role::User)
                .and_then(|m| m.text.as_deref())
                .map(|t| truncate_chars(t.trim(), 60))
        });
        Ok(RawConversation {
            provider: PROVIDER,
            source_conversation_id: session_id,
            title,
            model,
            started_at: started_ms.and_then(ms_to_ts),
            messages,
            events: context_events,
            source_parent_id: None,
        })
    }
}

/// 逐行读取（限行防超长负载），回调文本行。
fn for_each_line(path: &Path, mut f: impl FnMut(&str)) -> AdapterResult<()> {
    let file = std::fs::File::open(path)?;
    let mut reader = std::io::BufReader::new(file);
    let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
    loop {
        let n = reader.read_until(b'\n', &mut buf)?;
        if n == 0 {
            break;
        }
        let oversized = buf.len() > MAX_LINE;
        let line = String::from_utf8_lossy(&buf).into_owned();
        buf.clear();
        if oversized {
            continue;
        }
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        f(t);
    }
    Ok(())
}

/// 解析单行 JSON；坏行返回 None。
fn parse_line(line: &str) -> Option<Value> {
    serde_json::from_str(line).ok()
}

/// 读取对象里非空的字符串字段。
fn nonblank_str(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(String::from)
}

fn line_id(rec: &Value) -> Option<String> {
    nonblank_str(rec, "id")
}

/// `providerData.isMeta` 为真的用户消息是 runtime 通知，不是用户输入。
fn is_meta(rec: &Value) -> bool {
    rec.pointer("/providerData/isMeta")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// `session-meta.meta["codebuddy.ai/sessionTitle"]`（键名含斜杠，不能走 JSON pointer）。
fn session_title_of(rec: &Value) -> Option<&Value> {
    rec.get("meta")?.get("codebuddy.ai/sessionTitle")
}

/// 按序拼接指定类型块的 `text`（换行连接）；`content` 非数组返回空串。
fn block_texts(content: Option<&Value>, block_type: &str) -> String {
    content
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some(block_type))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// 剥掉提醒块，返回（剩余文本，按出现顺序的提醒块原文）。
fn split_reminders(text: &str) -> (String, Vec<String>) {
    let mut rest = String::with_capacity(text.len());
    let mut blocks = Vec::new();
    let mut cursor = 0;
    while let Some((open_at, tag)) = find_tag_open(text, cursor, REMINDER_TAGS) {
        let (_, close) = tag_span(text, open_at, tag);
        rest.push_str(&text[cursor..open_at]);
        blocks.push(text[open_at..close].to_string());
        cursor = close;
    }
    rest.push_str(&text[cursor..]);
    (rest, blocks)
}

/// 正文：全部 `<user_query>` 内文按序换行拼接；没有则取整段文本。
fn user_query_or_whole(text: &str) -> String {
    let mut inners: Vec<&str> = Vec::new();
    let mut cursor = 0;
    while let Some((open_at, tag)) = find_tag_open(text, cursor, &[QUERY_TAG]) {
        let (body_start, close) = tag_span(text, open_at, tag);
        inners.push(&text[body_start..close]);
        cursor = close;
    }
    let joined = inners.join("\n");
    let body = if inners.is_empty() { text } else { joined.as_str() };
    body.trim().to_string()
}

/// `<tag …>…</tag>` 的（正文起始偏移，整段结束偏移，含结束标签）。
/// 起始标签没有对应的结束标签时，整段延伸到文本末尾。
fn tag_span(text: &str, open_at: usize, tag: &str) -> (usize, usize) {
    let body_start = text[open_at..]
        .find('>')
        .map_or(text.len(), |p| open_at + p + 1);
    (
        body_start,
        find_tag_close(text, body_start, tag).unwrap_or(text.len()),
    )
}

/// 从 `from` 起找首个 `<tag`（后跟 `>`、空白或 `/`，避免误中前缀相同的标签）。
fn find_tag_open(text: &str, from: usize, tags: &[&str]) -> Option<(usize, &str)> {
    let mut best: Option<(usize, &str)> = None;
    for tag in tags {
        let pattern = format!("<{tag}");
        let Some(off) = text[from..].find(&pattern).map(|p| from + p) else {
            continue;
        };
        let next = text[off + pattern.len()..].chars().next();
        let is_boundary = matches!(
            next,
            None | Some('>') | Some(' ') | Some('\t') | Some('\n') | Some('\r') | Some('/')
        );
        if is_boundary && best.is_none_or(|(b, _)| off < b) {
            best = Some((off, tag));
        }
    }
    best
}

/// 从 `from` 起找 `</tag>` 的起始偏移。
fn find_tag_close(text: &str, from: usize, tag: &str) -> Option<usize> {
    text[from..].find(&format!("</{tag}>")).map(|p| from + p)
}

/// 图片块 → 正文追加占位行；返回附件元数据（不读 blob 文件）。
fn image_attachments(content: Option<&Value>, body: &mut String) -> Vec<Value> {
    let mut out = Vec::new();
    let Some(blocks) = content.and_then(Value::as_array) else {
        return out;
    };
    for b in blocks {
        let Some(kind) = b.get("type").and_then(Value::as_str) else {
            continue;
        };
        let meta = match kind {
            "input_image" => b.get("image"),
            "image_blob_ref" => Some(b),
            _ => None,
        };
        let Some(meta) = meta.filter(|m| m.is_object()) else {
            continue;
        };
        let filename = nonblank_str(meta, "original_filename");
        let mime = meta.get("mime").and_then(Value::as_str).unwrap_or("image");
        let label = filename.as_deref().unwrap_or(mime);
        body.push_str(&format!("\n[图片: {label}]"));
        out.push(serde_json::json!({
            "type": kind,
            "mime": mime,
            "size": meta.get("size"),
            "original_filename": meta.get("original_filename"),
        }));
    }
    out
}

fn system_block(
    text: &str,
    kind: &str,
    source_id: Option<String>,
    created_at: Option<OffsetDateTime>,
) -> RawEvent {
    RawEvent {
        event_type: EventType::SystemBlock,
        summary: Some(truncate_chars(text.trim(), 100)),
        payload_json: Some(serde_json::json!({ "block": text, "kind": kind })),
        source_event_id: source_id,
        created_at,
    }
}

fn timestamp_of(rec: &Value) -> Option<OffsetDateTime> {
    rec.get("timestamp").and_then(Value::as_i64).and_then(ms_to_ts)
}

fn ms_to_ts(ms: i64) -> Option<OffsetDateTime> {
    OffsetDateTime::from_unix_timestamp_nanos(ms.saturating_mul(1_000_000)).ok()
}

fn session_id_from_path(path: &Path) -> String {
    path.file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string()
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max).collect();
        format!("{cut}…")
    }
}
```

- [ ] **Step 6: 运行测试，确认通过**

Run: `cargo test -p ch-adapter-workbuddy`
Expected: `test result: ok. 10 passed; 0 failed`

Run: `cargo clippy -p ch-adapter-workbuddy --all-targets -- -D warnings -A unknown_lints -W clippy::unwrap_used -W clippy::pedantic -A clippy::missing_errors_doc -A clippy::missing_panics_doc -A clippy::cast_precision_loss -A clippy::cast_possible_wrap -A clippy::cast_sign_loss -A clippy::cast_possible_truncation -A clippy::doc_markdown -A clippy::assert_is_empty`
Expected: 无输出（零告警）。有告警就按提示改到零告警，再跑一遍测试。

- [ ] **Step 7: 提交**

```bash
cargo fmt --all
git add Cargo.toml Cargo.lock crates/adapter-workbuddy
git commit -m "feat(adapter): workbuddy 消息解析——提醒剥出正文、思考与系统块成事件"
```

### Task 3: 工具调用配对

**Files:**
- Modify: `crates/adapter-workbuddy/src/lib.rs`（`Parser` 加两个字段与两个方法、三个辅助函数、`into_conversation` 改写）
- Modify: `crates/adapter-workbuddy/src/test_support.rs`（加工具夹具）
- Test: `crates/adapter-workbuddy/src/lib.rs` 的 `mod tests`

**Interfaces:**
- Consumes: Task 2 的 `Parser`、`nonblank_str`、`line_id`、`parse_file`。
- Produces（crate 私有，供 Task 4 及测试用）: `Parser.events: Vec<RawEvent>`、`Parser.pending: HashMap<String, usize>`；工具事件 payload 形状 `{ tool, input, cmd?, output?, status?, error? }`。

- [ ] **Step 1: 加工具夹具**

`crates/adapter-workbuddy/src/test_support.rs` 末尾（`write_session` 之前，接在 `ASSISTANT_INTERRUPTED` 之后）追加：

```rust
/// Bash 调用与结果（按 callId 配对）。
pub const BASH_CALL: &str = r#"{"id":"c1","parentId":"a1","timestamp":1797215284713,"type":"function_call","providerData":{"model":"hy4-flash-free"},"callId":"call_bash","name":"Bash","arguments":"{\"command\":\"git status --short\",\"description\":\"看状态\"}","sessionId":"wb-1","cwd":"/Users/me/proj"}"#;
pub const BASH_RESULT: &str = r#"{"id":"x1","parentId":"c1","timestamp":1797215284802,"type":"function_call_result","name":"Bash","callId":"call_bash","status":"completed","output":{"type":"text","text":" M src/lib.rs"},"sessionId":"wb-1","cwd":"/Users/me/proj"}"#;

/// Edit 调用与结果（结果带 toolResult.title）。
pub const EDIT_CALL: &str = r#"{"id":"c2","parentId":"x1","timestamp":1797215284900,"type":"function_call","callId":"call_edit","name":"Edit","arguments":"{\"file_path\":\"/Users/me/proj/src/lib.rs\",\"old_string\":\"fn a(){}\",\"new_string\":\"fn b(){}\"}","sessionId":"wb-1","cwd":"/Users/me/proj"}"#;
pub const EDIT_RESULT: &str = r#"{"id":"x2","parentId":"c2","timestamp":1797215284950,"type":"function_call_result","name":"Edit","callId":"call_edit","status":"completed","output":{"type":"text","text":"The file has been updated."},"providerData":{"toolResult":{"title":"Made 1 replacement"}},"sessionId":"wb-1","cwd":"/Users/me/proj"}"#;

/// 孤立结果：没有配对的调用。
pub const ORPHAN_RESULT: &str = r#"{"id":"x9","parentId":"c2","timestamp":1797215284960,"type":"function_call_result","name":"Read","callId":"call_orphan","status":"completed","output":{"type":"text","text":"?"},"sessionId":"wb-1","cwd":"/Users/me/proj"}"#;

/// MCP / 插件工具的延迟执行包装；结果未完成（数组形态 output + error）。
pub const DEFER_CALL: &str = r#"{"id":"c3","parentId":"x2","timestamp":1797215285000,"type":"function_call","callId":"call_defer","name":"DeferExecuteTool","arguments":"{\"toolName\":\"list_installed_plugins\",\"params\":{}}","sessionId":"wb-1","cwd":"/Users/me/proj"}"#;
pub const DEFER_RESULT: &str = r#"{"id":"x3","parentId":"c3","timestamp":1797215285100,"type":"function_call_result","name":"DeferExecuteTool","callId":"call_defer","status":"incomplete","output":[{"type":"input_text","text":"cancelled"}],"providerData":{"toolResult":{"error":{"message":"cancelled by user"}}},"sessionId":"wb-1","cwd":"/Users/me/proj"}"#;

/// Read 调用与结果。
pub const READ_CALL: &str = r#"{"id":"c4","parentId":"x3","timestamp":1797215285200,"type":"function_call","callId":"call_read","name":"Read","arguments":"{\"file_path\":\"/Users/me/proj/b.rs\",\"limit\":20}","sessionId":"wb-1","cwd":"/Users/me/proj"}"#;
pub const READ_RESULT: &str = r#"{"id":"x4","parentId":"c4","timestamp":1797215285250,"type":"function_call_result","name":"Read","callId":"call_read","status":"completed","output":{"type":"text","text":"fn b(){}"},"sessionId":"wb-1","cwd":"/Users/me/proj"}"#;
```

- [ ] **Step 2: 写失败的测试**

`crates/adapter-workbuddy/src/lib.rs` 的 `mod tests` 顶部：把 Task 2 的夹具导入那一行替换成完整的 15 个夹具

```rust
    use super::test_support::{
        AI_TITLE, ASSISTANT, ASSISTANT_INTERRUPTED, BASH_CALL, BASH_RESULT, DEFER_CALL,
        DEFER_RESULT, EDIT_CALL, EDIT_RESULT, ORPHAN_RESULT, READ_CALL, READ_RESULT, TASK_NOTE,
        THINKING, USER_TURN,
    };
```

并在测试模块末尾追加三个测试：

```rust
    #[test]
    fn tool_calls_pair_with_results() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let raw = parse_lines(
            dir.path(),
            &[
                USER_TURN, THINKING, BASH_CALL, BASH_RESULT, EDIT_CALL, EDIT_RESULT,
                ORPHAN_RESULT, DEFER_CALL, DEFER_RESULT, READ_CALL, READ_RESULT, ASSISTANT,
            ],
        );

        // 事件顺序：4 个工具事件按行序在前，上下文事件（2 个提醒块 + thinking）追加在末尾
        assert_eq!(raw.events.len(), 7);
        assert_eq!(raw.events[0].event_type, EventType::CommandCompleted, "配对后升格 Completed");
        assert_eq!(raw.events[0].summary.as_deref(), Some("git status --short"));
        assert_eq!(raw.events[0].source_event_id.as_deref(), Some("c1"));
        let bash = raw.events[0].payload_json.as_ref();
        assert_eq!(str_of(bash, "/tool").as_deref(), Some("Bash"));
        assert_eq!(str_of(bash, "/cmd").as_deref(), Some("git status --short"));
        assert_eq!(str_of(bash, "/output").as_deref(), Some(" M src/lib.rs"));
        assert_eq!(str_of(bash, "/input/description").as_deref(), Some("看状态"), "入参整体进 input");

        assert_eq!(raw.events[1].event_type, EventType::FileUpdated);
        assert_eq!(raw.events[1].summary.as_deref(), Some("修改 /Users/me/proj/src/lib.rs"));
        assert_eq!(
            str_of(raw.events[1].payload_json.as_ref(), "/output").as_deref(),
            Some("The file has been updated.")
        );

        assert_eq!(raw.events[2].event_type, EventType::ToolCallCompleted, "泛化工具配对后升格 Completed");
        assert_eq!(
            raw.events[2].summary.as_deref(),
            Some("调用 DeferExecuteTool: list_installed_plugins"),
            "摘要取内层工具名"
        );
        let defer = raw.events[2].payload_json.as_ref();
        assert_eq!(str_of(defer, "/output").as_deref(), Some("cancelled"), "数组形态的 output 取各块 text");
        assert_eq!(str_of(defer, "/status").as_deref(), Some("incomplete"), "未完成的结果带状态");
        assert_eq!(str_of(defer, "/error/message").as_deref(), Some("cancelled by user"));

        assert_eq!(raw.events[3].event_type, EventType::FileRead);
        assert_eq!(raw.events[3].summary.as_deref(), Some("读取 /Users/me/proj/b.rs"));
        assert_eq!(raw.events[4].event_type, EventType::SystemBlock);
        assert_eq!(raw.events[5].event_type, EventType::SystemBlock);
        assert_eq!(raw.events[6].event_type, EventType::Thinking);

        // 孤立结果（没有配对的调用）忽略
        assert!(raw
            .events
            .iter()
            .all(|e| str_of(e.payload_json.as_ref(), "/output").as_deref() != Some("?")));
    }

    #[test]
    fn generic_tool_summary_and_unpaired_calls() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let no_subject = r#"{"id":"c9","timestamp":1797215286000,"type":"function_call","callId":"call_w","name":"widget_guidelines","arguments":"{\"modules\":[\"charts\"]}","sessionId":"wb-1"}"#;
        let empty_bash = r#"{"id":"c8","timestamp":1797215286100,"type":"function_call","callId":"call_empty","name":"Bash","arguments":"{\"command\":\"\"}","sessionId":"wb-1"}"#;
        let unparsable_args = r#"{"id":"c7","timestamp":1797215286200,"type":"function_call","callId":"call_r","name":"Read","arguments":"not json","sessionId":"wb-1"}"#;
        let raw = parse_lines(
            dir.path(),
            &[USER_TURN, no_subject, empty_bash, unparsable_args, ASSISTANT],
        );

        // 都没有结果：类型保持不变
        assert_eq!(raw.events.len(), 5, "3 个工具事件 + 2 个提醒块");
        assert_eq!(raw.events[0].event_type, EventType::ToolCallStarted);
        assert_eq!(
            raw.events[0].summary.as_deref(),
            Some("调用 widget_guidelines"),
            "没有可展示的入参时只有工具名"
        );
        assert_eq!(raw.events[1].event_type, EventType::CommandStarted);
        assert_eq!(raw.events[1].summary.as_deref(), Some("（空命令）"));
        assert_eq!(raw.events[2].event_type, EventType::FileRead);
        assert_eq!(
            raw.events[2].payload_json.as_ref().and_then(|p| p.get("input")),
            Some(&Value::String("not json".to_string())),
            "arguments 不是合法 JSON 时原字符串进 input"
        );
    }

    /// 全保真：工具输出不截断（长输出原样入库）。
    #[test]
    fn tool_output_is_not_truncated() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let long_output = "x".repeat(10_000);
        let call = r#"{"id":"c1","timestamp":1797215284713,"type":"function_call","callId":"call_big","name":"Bash","arguments":"{\"command\":\"big\"}","sessionId":"wb-1"}"#;
        let result = format!(
            r#"{{"id":"x1","timestamp":1797215284802,"type":"function_call_result","name":"Bash","callId":"call_big","status":"completed","output":{{"type":"text","text":"{long_output}"}},"sessionId":"wb-1"}}"#
        );
        let raw = parse_lines(dir.path(), &[USER_TURN, call, result.as_str(), ASSISTANT]);
        let out = raw.events[0]
            .payload_json
            .as_ref()
            .and_then(|p| p.get("output"))
            .and_then(Value::as_str)
            .expect("output");
        assert_eq!(out.len(), 10_000, "长输出应全量保留，不截断");
    }
```

- [ ] **Step 3: 运行测试，确认失败**

Run: `cargo test -p ch-adapter-workbuddy`
Expected: 编译失败（`tool_calls_pair_with_results` 断言不会通过：事件里没有工具事件；实现缺失）

- [ ] **Step 4: 实现**

对 `crates/adapter-workbuddy/src/lib.rs` 做五处改动。

(1) 导入。`use serde_json::Value;` 之后加一行：

```rust
use std::collections::HashMap;
```

(2) `Parser` 结构体。在 `messages: Vec<RawMessage>,` 之后加两个字段（放在 `context_events` 之前）：

```rust
    /// 工具事件（按行序）。
    events: Vec<RawEvent>,
```

在结构体末尾（`context_events` 字段之后）加：

```rust
    /// callId → `events` 下标（结果到达时并入）。
    pending: HashMap<String, usize>,
```

(3) `handle` 的 `match`。在 `"reasoning" => self.on_reasoning(rec, ts),` 之后加两个分支：

```rust
            "function_call" => self.on_call(rec, ts),
            "function_call_result" => self.on_result(rec),
```

(4) 在 `on_reasoning` 之后、`into_conversation` 之前加两个方法：

```rust
    /// 工具调用 → 一个事件，按 `callId` 暂存等结果配对。
    fn on_call(&mut self, rec: &Value, ts: Option<OffsetDateTime>) {
        let name = rec.get("name").and_then(Value::as_str).unwrap_or("tool");
        let args = parse_args(rec.get("arguments"));
        let (event_type, summary, extra) = tool_event(name, &args);
        let mut payload = serde_json::json!({ "tool": name, "input": args });
        if let Some((key, value)) = extra {
            payload[key] = value;
        }
        let idx = self.events.len();
        self.events.push(RawEvent {
            event_type,
            summary: Some(summary),
            payload_json: Some(payload),
            source_event_id: line_id(rec),
            created_at: ts,
        });
        if let Some(call_id) = nonblank_str(rec, "callId") {
            self.pending.insert(call_id, idx);
        }
    }

    /// 工具结果按 `callId` 并入调用事件；孤立的（没有配对的调用）忽略。
    fn on_result(&mut self, rec: &Value) {
        let Some(call_id) = nonblank_str(rec, "callId") else {
            return;
        };
        let Some(&idx) = self.pending.get(&call_id) else {
            return;
        };
        let Some(ev) = self.events.get_mut(idx) else {
            return;
        };
        let Some(payload) = ev.payload_json.as_mut().and_then(Value::as_object_mut) else {
            return;
        };
        payload.insert(
            "output".into(),
            Value::String(output_text(rec.get("output"))),
        );
        let status = rec.get("status").and_then(Value::as_str).unwrap_or("completed");
        if status != "completed" {
            payload.insert("status".into(), Value::String(status.to_string()));
            if let Some(err) = rec
                .pointer("/providerData/toolResult/error")
                .filter(|e| !e.is_null())
            {
                payload.insert("error".into(), err.clone());
            }
        }
        ev.event_type = match ev.event_type {
            EventType::CommandStarted => EventType::CommandCompleted,
            EventType::ToolCallStarted => EventType::ToolCallCompleted,
            other => other,
        };
    }
```

(5) 用下面这版替换整个 `into_conversation`（函数签名不变）：

```rust
    fn into_conversation(mut self, session_id: String) -> AdapterResult<RawConversation> {
        if self.messages.is_empty() {
            return Err(WorkBuddyError::Empty(session_id));
        }
        // 上下文事件追加在工具事件之后（保证存量事件序号稳定）
        self.events.append(&mut self.context_events);
        // 标题兜底：首条用户正文前 60 字
        let Parser {
            file_title,
            model,
            started_ms,
            messages,
            events,
            ..
        } = self;
        let title = file_title.or_else(|| {
            messages
                .iter()
                .find(|m| m.role == Role::User)
                .and_then(|m| m.text.as_deref())
                .map(|t| truncate_chars(t.trim(), 60))
        });
        Ok(RawConversation {
            provider: PROVIDER,
            source_conversation_id: session_id,
            title,
            model,
            started_at: started_ms.and_then(ms_to_ts),
            messages,
            events,
            source_parent_id: None,
        })
    }
```

再在 `fn system_block(` 之前加四个辅助函数：

```rust
/// `arguments`（JSON 字符串）→ 解析后的值；不是合法 JSON 时原字符串放入。
fn parse_args(v: Option<&Value>) -> Value {
    match v {
        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.clone())),
        Some(Value::Object(o)) => Value::Object(o.clone()),
        Some(Value::Null) | None => serde_json::json!({}),
        Some(other) => other.clone(),
    }
}

/// 工具调用 →（事件类型，摘要，额外 payload 键）。
/// payload 键名对齐前端读取的键：入参 `input`、命令 `cmd`。
fn tool_event(name: &str, args: &Value) -> (EventType, String, Option<(&'static str, Value)>) {
    let arg = |key: &str| args.get(key).and_then(Value::as_str);
    match name {
        "Bash" => {
            let cmd = arg("command").unwrap_or("");
            let first = cmd.lines().next().unwrap_or_default().trim();
            let summary = if first.is_empty() {
                "（空命令）".to_string()
            } else {
                truncate_chars(first, 120)
            };
            (
                EventType::CommandStarted,
                summary,
                Some(("cmd", Value::String(cmd.to_string()))),
            )
        }
        "Read" => file_tool(EventType::FileRead, "读取", arg("file_path")),
        "Write" => file_tool(EventType::FileCreated, "写入", arg("file_path")),
        "Edit" => file_tool(EventType::FileUpdated, "修改", arg("file_path")),
        _ => {
            const SUBJECT_KEYS: &[&str] = &[
                "query", "url", "pattern", "skill", "toolName", "subject", "task_id",
            ];
            let subject = SUBJECT_KEYS
                .iter()
                .copied()
                .find_map(|k| arg(k).filter(|s| !s.trim().is_empty()));
            let summary = match subject {
                Some(s) => format!("调用 {name}: {}", truncate_chars(s.trim(), 80)),
                None => format!("调用 {name}"),
            };
            (EventType::ToolCallStarted, summary, None)
        }
    }
}

fn file_tool(
    event_type: EventType,
    verb: &str,
    path: Option<&str>,
) -> (EventType, String, Option<(&'static str, Value)>) {
    let path = path.unwrap_or_default();
    let summary = if path.is_empty() {
        verb.to_string()
    } else {
        format!("{verb} {}", truncate_chars(path, 80))
    };
    (event_type, summary, None)
}

/// 工具结果 `output` → 文本：`{text}`、字符串、`[{text}]` 块按序换行拼接。
fn output_text(output: Option<&Value>) -> String {
    match output {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(o)) => o
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(s) => s.clone(),
                other => other
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Some(other) if !other.is_null() => other.to_string(),
        _ => String::new(),
    }
}
```

- [ ] **Step 5: 运行测试，确认通过**

Run: `cargo test -p ch-adapter-workbuddy`
Expected: `test result: ok. 13 passed; 0 failed`

Run（旗标同 Task 2 Step 6）: `cargo clippy -p ch-adapter-workbuddy --all-targets -- <Global Constraints 里的 CLIPPY_FLAGS>`
Expected: 零告警

- [ ] **Step 6: 提交**

```bash
cargo fmt --all
git add crates/adapter-workbuddy
git commit -m "feat(adapter): workbuddy 工具调用配对——输出并入事件、命令与文件类映射"
```

---

### Task 4: 索引库与发现层

**Files:**
- Create: `crates/adapter-workbuddy/src/index.rs`
- Modify: `crates/adapter-workbuddy/src/lib.rs`（挂模块、对外导出、`parse_session`）、`crates/adapter-workbuddy/src/test_support.rs`
- Test: `crates/adapter-workbuddy/src/index.rs` 的 `mod tests`

**Interfaces:**
- Consumes: Task 2/3 的 `for_each_line`、`parse_line`、`nonblank_str`、`session_id_from_path`、`ms_to_ts`、`parse_file`、`AdapterResult`；`ch_adapter_sdk::open_readonly`。
- Produces:
  - `pub fn discover_sessions(root: impl AsRef<Path>) -> AdapterResult<Vec<DiscoveredSession>>`
  - `pub struct DiscoveredSession { pub session_id: String, pub title: String, pub title_from_index: bool, pub message_count: i64, pub created_at_ms: i64, pub file_path: String, pub size_bytes: u64, pub mtime_ms: Option<i64> }`
  - `pub fn parse_session(root: impl AsRef<Path>, file_path: impl AsRef<Path>) -> AdapterResult<RawConversation>`（Task 5 的命令层与 `source_table` 调用它）
  - 测试夹具 `test_support::{session_file, write_index, exec_index}`（经 `test-support` feature 对应用层开放）

- [ ] **Step 1: 加夹具**

`crates/adapter-workbuddy/src/test_support.rs` 末尾追加（`write_index` 的列顺序即 `rows` 里 VALUES 的顺序：`id, cwd, user_id, title, custom_title, model, created_at, updated_at, deleted_at, transport`）：

```rust
/// 在 `root/projects/` 下写一条最小会话（用户 + 助手），可选带文件内标题行。
pub fn session_file(root: &Path, id: &str, title_line: Option<&str>) -> PathBuf {
    let user = USER_TURN.replace("wb-1", id);
    let assistant = ASSISTANT.replace("wb-1", id);
    let title = title_line.map(|t| t.replace("wb-1", id));
    let mut lines = vec![user.as_str(), assistant.as_str()];
    if let Some(t) = title.as_deref() {
        lines.push(t);
    }
    write_session(&root.join("projects"), id, &lines)
}

/// 在 `root` 下造索引库（真实 `sessions` 表列的子集）。`rows` 是 INSERT 的 VALUES 部分，
/// 列序为 `id, cwd, user_id, title, custom_title, model, created_at, updated_at, deleted_at, transport`；
/// 空串表示只有表结构。
pub fn write_index(root: &Path, rows: &str) {
    std::fs::create_dir_all(root).expect("mkdir failed");
    exec_index(
        root,
        "CREATE TABLE sessions (
            id TEXT PRIMARY KEY,
            cwd TEXT NOT NULL,
            user_id TEXT NOT NULL,
            title TEXT,
            custom_title TEXT,
            model TEXT,
            status TEXT NOT NULL DEFAULT 'Pending',
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            deleted_at INTEGER,
            transport TEXT NOT NULL DEFAULT 'local'
         );",
    );
    if !rows.is_empty() {
        exec_index(root, &format!(
            "INSERT INTO sessions (id, cwd, user_id, title, custom_title, model, created_at, updated_at, deleted_at, transport) VALUES {rows};"
        ));
    }
}

/// 在 `root` 的索引库上执行任意 SQL（库不存在则新建）：测试里改标题、造表结构漂移。
pub fn exec_index(root: &Path, sql: &str) {
    let conn = rusqlite::Connection::open(root.join("workbuddy.db")).expect("open index");
    conn.execute_batch(sql).expect("exec sql");
}
```

- [ ] **Step 2: 写失败的测试**

新建 `crates/adapter-workbuddy/src/index.rs`，先只放测试模块：

```rust
#[cfg(test)]
mod tests {
    use crate::test_support::{AI_TITLE, ASSISTANT, USER_TURN, exec_index, session_file, write_index};
    use super::*;

    /// 索引行（10 列，列序见 `test_support::write_index`）。
    #[test]
    fn index_custom_title_wins_over_title_and_file() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let file = session_file(dir.path(), "wb-1", Some(AI_TITLE));
        write_index(
            dir.path(),
            "('wb-1','/Users/me/proj','u','索引标题','用户改名','custom-local:glm-5.4',1797215270000,1797215279000,NULL,'local')",
        );

        let raw = crate::parse_session(dir.path(), &file).expect("parse");
        assert_eq!(raw.title.as_deref(), Some("用户改名"), "custom_title 最优先");
        assert_eq!(raw.model.as_deref(), Some("custom-local:glm-5.4"), "模型以索引为准");
        assert_eq!(
            raw.started_at.map(|t| t.unix_timestamp_nanos() / 1_000_000),
            Some(1_797_215_270_000),
            "起始时间取索引 created_at"
        );

        let found = discover_sessions(dir.path()).expect("discover");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "用户改名");
        assert!(found[0].title_from_index);
        assert_eq!(found[0].message_count, 2, "用户 + 助手两条 message 行");
        assert_eq!(found[0].created_at_ms, 1_797_215_270_000);
        assert!(found[0].mtime_ms.is_some());
        assert!(found[0].file_path.ends_with("wb-1.jsonl"));
    }

    #[test]
    fn index_title_beats_file_title() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let file = session_file(dir.path(), "wb-1", Some(AI_TITLE));
        write_index(
            dir.path(),
            "('wb-1','/Users/me/proj','u','索引标题',NULL,NULL,1797215270000,1797215279000,NULL,'local')",
        );
        let raw = crate::parse_session(dir.path(), &file).expect("parse");
        assert_eq!(
            raw.title.as_deref(),
            Some("索引标题"),
            "custom_title 为空取 title，仍优先于文件内 ai-title"
        );
        assert_eq!(raw.model.as_deref(), Some("hy4-flash-free"), "索引没有模型时退回文件内模型");
    }

    #[test]
    fn deleted_session_is_not_discovered_but_still_parses() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let deleted = session_file(dir.path(), "wb-deleted", None);
        session_file(dir.path(), "wb-alive", None);
        write_index(
            dir.path(),
            "('wb-deleted','/Users/me/proj','u','已删会话',NULL,NULL,1797215270000,1797215279000,1791874668650,'local'),('wb-alive','/Users/me/proj','u','哨兵 -1 视为未删',NULL,NULL,1797215270000,1797215279000,-1,'local')",
        );

        let ids: Vec<String> = discover_sessions(dir.path())
            .expect("discover")
            .into_iter()
            .map(|s| s.session_id)
            .collect();
        assert_eq!(ids, vec!["wb-alive".to_string()], "软删除的不进发现结果；-1 哨兵视为未删");

        // 直连 parse 不做已删过滤（发现层已挡住）
        let raw = crate::parse_session(dir.path(), &deleted).expect("parse");
        assert_eq!(raw.title.as_deref(), Some("已删会话"));
    }

    #[test]
    fn missing_or_unreadable_index_falls_back_to_file() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let file = session_file(dir.path(), "wb-1", Some(AI_TITLE));

        // 没有索引库
        let raw = crate::parse_session(dir.path(), &file).expect("parse");
        assert_eq!(raw.title.as_deref(), Some("下载飞书知识库"));
        let found = discover_sessions(dir.path()).expect("discover");
        assert!(!found[0].title_from_index, "文件标题不参与改名比对");
        assert_eq!(found[0].created_at_ms, 1_797_215_279_838, "无索引时取首行 timestamp");

        // 索引库不是 SQLite（损坏 / 格式变化）
        std::fs::write(dir.path().join("workbuddy.db"), b"not a database").expect("write");
        let raw2 = crate::parse_session(dir.path(), &file).expect("parse");
        assert_eq!(raw2.title.as_deref(), Some("下载飞书知识库"));
        assert_eq!(discover_sessions(dir.path()).expect("discover").len(), 1);
    }

    #[test]
    fn index_without_optional_columns_still_works() {
        // 表结构漂移：没有 custom_title / model / deleted_at 列 → 标题取 title，模型退回文件
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let file = session_file(dir.path(), "wb-1", Some(AI_TITLE));
        exec_index(
            dir.path(),
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, created_at INTEGER);
             INSERT INTO sessions VALUES ('wb-1','漂移表里的标题',1797215270000);",
        );

        let raw = crate::parse_session(dir.path(), &file).expect("parse");
        assert_eq!(raw.title.as_deref(), Some("漂移表里的标题"));
        assert_eq!(raw.model.as_deref(), Some("hy4-flash-free"));
        let found = discover_sessions(dir.path()).expect("discover");
        assert_eq!(found[0].title, "漂移表里的标题");
        assert!(found[0].title_from_index);
    }

    #[test]
    fn zero_byte_and_sidecar_files_are_not_discovered() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let projects = dir.path().join("projects/Users-me-proj");
        std::fs::create_dir_all(&projects).expect("mkdir failed");
        std::fs::write(projects.join("empty.jsonl"), b"").expect("write");
        std::fs::write(projects.join("wb-1.acp-session.json"), b"{}").expect("write");
        std::fs::write(projects.join("wb-1.file-rollback.ndjson"), b"{}\n").expect("write");
        std::fs::write(projects.join("wb-1.jsonl"), format!("{USER_TURN}\n{ASSISTANT}")).expect("write");

        let ids: Vec<String> = discover_sessions(dir.path())
            .expect("discover")
            .into_iter()
            .map(|s| s.session_id)
            .collect();
        assert_eq!(ids, vec!["wb-1".to_string()], "空文件与 sidecar 不进发现结果");
    }

    /// 真实环境回归（手动跑）：本机 `~/.workbuddy` 存在时 discover + parse 全量会话。
    /// cargo test -p ch-adapter-workbuddy --lib -- --ignored real_workbuddy --show-output
    #[test]
    #[ignore = "依赖本机真实 ~/.workbuddy 数据，CI 不跑"]
    fn real_workbuddy_home_smoke() {
        let home = std::env::var("HOME").expect("HOME");
        let root = Path::new(&home).join(".workbuddy");
        assert!(root.join("projects").exists(), "本机没有 ~/.workbuddy/projects");
        let all = discover_sessions(&root).expect("discover failed");
        assert!(!all.is_empty(), "本机应有至少 1 个 WorkBuddy 会话");

        let mut messages = 0usize;
        let mut events = 0usize;
        for s in &all {
            let raw = crate::parse_session(&root, &s.file_path).expect("parse failed");
            println!(
                "session={} title={:?} from_index={} msgs={} events={} model={:?}",
                s.session_id,
                raw.title,
                s.title_from_index,
                raw.messages.len(),
                raw.events.len(),
                raw.model
            );
            assert!(!raw.title.unwrap_or_default().is_empty(), "标题不应为空: {}", s.session_id);
            for m in &raw.messages {
                assert!(
                    !m.text.as_deref().unwrap_or_default().trim_start().starts_with("<system-reminder"),
                    "正文不应以提醒块开头: {}",
                    s.session_id
                );
            }
            messages += raw.messages.len();
            events += raw.events.len();
        }
        println!("sessions={} messages={} events={}", all.len(), messages, events);
    }
}
```

在 `crates/adapter-workbuddy/src/lib.rs` 的 `mod test_support;` 之后加一行 `mod index;`，让模块参与编译。

- [ ] **Step 3: 运行测试，确认失败**

Run: `cargo test -p ch-adapter-workbuddy`
Expected: 编译失败（`discover_sessions`、`parse_session` 未定义；`super::*` 导入为空）

- [ ] **Step 4: 实现**

`crates/adapter-workbuddy/src/index.rs`：把下面的实现放在测试模块**之前**（同一个文件里，实现在上、Step 2 的测试模块在下）：

```rust
//! 会话索引（`<root>/workbuddy.db`）与发现层。
//!
//! `sessions` 表是标题 / 模型的权威来源：转录文件里不一定有标题，用户在 WorkBuddy
//! 里改过的名也只记在这里。库缺失 / 被锁 / 表结构变化时整体退回纯文件模式。

use super::{for_each_line, nonblank_str, parse_line, session_id_from_path, AdapterResult};
use ch_adapter_sdk::open_readonly;
use rusqlite::types::ValueRef;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `sessions` 表列名（按列名取值，缺列按空处理）。
const COL_ID: &str = "id";
const COL_TITLE: &str = "title";
const COL_CUSTOM_TITLE: &str = "custom_title";
const COL_MODEL: &str = "model";
const COL_CREATED_AT: &str = "created_at";
const COL_DELETED_AT: &str = "deleted_at";

/// `deleted_at` 表示「未删除」的哨兵值（云端会话行的约定；本地行为 NULL）。
const NOT_DELETED: i64 = -1;

/// 索引库读锁等待：应用运行期间库在持续写入，等不到就降级，不报错。
const INDEX_BUSY_WAIT: Duration = Duration::from_secs(1);

/// 发现的 WorkBuddy 会话。
#[derive(Debug, Clone)]
pub struct DiscoveredSession {
    pub session_id: String,
    /// 生效标题：索引库改名 > 索引库标题 > 文件内 `ai-title`；全无为空串。
    pub title: String,
    /// 标题是否取自索引库。auto_sync 的「源侧改名传播」只认这类标题：索引库
    /// 暂时读不到时标题会退回文件内的 `ai-title`，让它参与比对会把改过的名刷回去。
    pub title_from_index: bool,
    /// `message` 行数（面板展示用；子串计数，容许极小概率误报）。
    pub message_count: i64,
    /// Unix 毫秒：索引 `created_at` 优先，否则首行 `timestamp`。
    pub created_at_ms: i64,
    pub file_path: String,
    pub size_bytes: u64,
    /// 文件修改时间（Unix 毫秒）——「已导入」新鲜度判定用。
    pub mtime_ms: Option<i64>,
}

/// `sessions` 行里适配器关心的字段（缺列 / 空值按 None）。
#[derive(Debug, Clone, Default)]
pub(super) struct SessionMeta {
    /// 生效标题：`custom_title` 优先，其次 `title`（空白视为无）。
    pub(super) title: Option<String>,
    pub(super) model: Option<String>,
    pub(super) created_at_ms: Option<i64>,
    pub(super) deleted: bool,
}

/// 发现层的轻量扫描结果。
struct QuickInfo {
    file_title: Option<String>,
    first_ts_ms: Option<i64>,
    message_count: i64,
}

/// 列出 WorkBuddy 会话，按文件 mtime 降序。
/// `projects` 目录不存在返回空列表；索引库标记为已删除的会话不进入结果。
pub fn discover_sessions(root: impl AsRef<Path>) -> AdapterResult<Vec<DiscoveredSession>> {
    let root = root.as_ref();
    let mut files = Vec::new();
    scan_project_files(&root.join("projects"), &mut files);

    let index = session_index(root);
    let mut sessions = Vec::new();
    for f in files {
        let Ok(fs_meta) = std::fs::metadata(&f) else {
            continue;
        };
        if fs_meta.len() == 0 {
            continue; // 刚建还没写入的空文件
        }
        let Some(info) = quick_info(&f) else {
            continue; // 读不了的文件不进发现结果
        };
        let session_id = session_id_from_path(&f);
        if session_id.is_empty() {
            continue;
        }
        let meta = index.get(&session_id);
        if meta.is_some_and(|m| m.deleted) {
            continue; // WorkBuddy 侧已删除（转录文件仍在磁盘）
        }
        let (title, title_from_index) = effective_title(meta, info.file_title.as_deref());
        sessions.push(DiscoveredSession {
            session_id,
            title: title.unwrap_or_default(),
            title_from_index,
            message_count: info.message_count,
            created_at_ms: meta
                .and_then(|m| m.created_at_ms)
                .or(info.first_ts_ms)
                .unwrap_or(0),
            file_path: f.to_string_lossy().into_owned(),
            size_bytes: fs_meta.len(),
            mtime_ms: mtime_of(&fs_meta),
        });
    }
    sessions.sort_by_key(|s| std::cmp::Reverse(s.mtime_ms.unwrap_or(0)));
    Ok(sessions)
}

/// 只读加载会话索引。库缺失 / 被锁 / 没有 `sessions` 表 → 空表（纯文件模式）。
pub(super) fn session_index(root: &Path) -> HashMap<String, SessionMeta> {
    let mut index = HashMap::new();
    let Ok(conn) = open_readonly(root.join("workbuddy.db")) else {
        return index;
    };
    let _ = conn.busy_timeout(INDEX_BUSY_WAIT);
    let Ok(mut stmt) = conn.prepare("SELECT * FROM sessions") else {
        return index;
    };
    let Ok(rows) = stmt.query([]) else {
        return index;
    };
    for row in rows.flatten() {
        let text = |col: &str| {
            row.get_ref(col)
                .ok()
                .and_then(cell_text)
                .filter(|s| !s.trim().is_empty())
        };
        let Some(id) = text(COL_ID) else {
            continue;
        };
        index.insert(
            id,
            SessionMeta {
                title: text(COL_CUSTOM_TITLE).or_else(|| text(COL_TITLE)),
                model: text(COL_MODEL),
                created_at_ms: row.get_ref(COL_CREATED_AT).ok().and_then(cell_i64),
                deleted: matches!(
                    row.get_ref(COL_DELETED_AT).ok().and_then(cell_i64),
                    Some(ts) if ts != NOT_DELETED
                ),
            },
        );
    }
    index
}

/// 生效标题与来源：索引库标题优先，否则文件内标题。
pub(super) fn effective_title(
    meta: Option<&SessionMeta>,
    file_title: Option<&str>,
) -> (Option<String>, bool) {
    if let Some(t) = meta.and_then(|m| m.title.as_deref()) {
        return (Some(t.to_string()), true);
    }
    (file_title.map(String::from), false)
}

/// 轻量扫描：只解析标题相关行；消息数用子串计数（含 `"role"` 的行）。
fn quick_info(path: &Path) -> Option<QuickInfo> {
    let mut info = QuickInfo {
        file_title: None,
        first_ts_ms: None,
        message_count: 0,
    };
    for_each_line(path, |line| {
        if line.contains("\"ai-title\"") {
            if let Some(t) = parse_line(line).and_then(|v| nonblank_str(&v, "aiTitle")) {
                info.file_title = Some(t); // 后发覆盖先发
            }
        } else if line.contains("\"session-meta\"") && info.file_title.is_none() {
            info.file_title = parse_line(line).and_then(|v| {
                v.get("meta")?
                    .get("codebuddy.ai/sessionTitle")
                    .and_then(Value::as_array)
                    .and_then(|a| a.iter().rev().find_map(|s| nonblank_str(s, "aiTitle")))
            });
        }
        if info.first_ts_ms.is_none() {
            info.first_ts_ms = parse_line(line)
                .and_then(|v| v.get("timestamp").and_then(Value::as_i64));
        }
        if line.contains("\"role\"") {
            info.message_count += 1;
        }
    })
    .ok()?;
    Some(info)
}

/// 扫描 `<root>/projects/*/` 下一层的 `*.jsonl`（sidecar 不是 .jsonl）。
fn scan_project_files(projects: &Path, out: &mut Vec<PathBuf>) {
    let Ok(project_dirs) = std::fs::read_dir(projects) else {
        return;
    };
    for dir in project_dirs.flatten() {
        let dir = dir.path();
        if !dir.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&dir) else {
            continue;
        };
        for f in files.flatten() {
            let p = f.path();
            if p.is_file() && p.extension().and_then(|x| x.to_str()) == Some("jsonl") {
                out.push(p);
            }
        }
    }
}

fn mtime_of(meta: &std::fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
}

fn cell_text(v: ValueRef<'_>) -> Option<String> {
    match v {
        ValueRef::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Integer(i) => Some(i.to_string()),
        ValueRef::Null | ValueRef::Real(_) | ValueRef::Blob(_) => None,
    }
}

fn cell_i64(v: ValueRef<'_>) -> Option<i64> {
    match v {
        ValueRef::Integer(i) => Some(i),
        ValueRef::Null | ValueRef::Real(_) | ValueRef::Text(_) | ValueRef::Blob(_) => None,
    }
}
```

`crates/adapter-workbuddy/src/lib.rs` 两处改动。

(a) `mod index;` 那行替换为：

```rust
mod index;

pub use index::{discover_sessions, DiscoveredSession};
```

(b) 在 `fn parse_file` 之前加公开入口与元信息叠加函数：

```rust
/// 解析单条 WorkBuddy 会话。
///
/// `root` 是数据根目录（用来读索引库）：标题 / 模型 / 起始时间以索引库为准，
/// 索引库读不到时全部退回文件内信息。已删过滤在发现层做，这里不管。
pub fn parse_session(
    root: impl AsRef<Path>,
    file_path: impl AsRef<Path>,
) -> AdapterResult<RawConversation> {
    let mut raw = parse_file(file_path.as_ref())?;
    let index = index::session_index(root.as_ref());
    if let Some(meta) = index.get(&raw.source_conversation_id) {
        apply_meta(&mut raw, meta);
    }
    Ok(raw)
}

/// 把索引库元信息叠加到解析结果上。
fn apply_meta(raw: &mut RawConversation, meta: &index::SessionMeta) {
    let (title, _) = index::effective_title(Some(meta), raw.title.as_deref());
    if let Some(t) = title {
        raw.title = Some(t);
    }
    if meta.model.is_some() {
        raw.model.clone_from(&meta.model);
    }
    if let Some(ts) = meta.created_at_ms.and_then(ms_to_ts) {
        raw.started_at = Some(ts);
    }
}
```

- [ ] **Step 5: 运行测试，确认通过**

Run: `cargo test -p ch-adapter-workbuddy`
Expected: `test result: ok. 19 passed; 0 failed`（13 + 6；真实环境回归带 `#[ignore]` 不计入）

Run: `cargo clippy -p ch-adapter-workbuddy --all-targets -- <CLIPPY_FLAGS>`
Expected: 零告警

Run（真实环境回归，本机 `~/.workbuddy`）: `cargo test -p ch-adapter-workbuddy --lib -- --ignored real_workbuddy --show-output`
Expected: `test real_workbuddy_home_smoke ... ok`，输出末行形如 `sessions=40 messages=… events=…`，每行 `from_index=true` 占绝大多数。若 WorkBuddy 正在运行导致索引库读锁拿不到，会看到 `from_index=false`——这说明降级路径生效，不算失败；关掉 WorkBuddy 再跑一次确认索引路径。

- [ ] **Step 6: 提交**

```bash
cargo fmt --all
git add crates/adapter-workbuddy
git commit -m "feat(adapter): workbuddy 索引库与发现层——标题以索引为准、软删除过滤"
```

### Task 5: 应用层接线（命令 / `source_table` / 统计键）

**Files:**
- Modify: `apps/desktop/src-tauri/Cargo.toml`（依赖 + dev 依赖）、`apps/desktop/src-tauri/Cargo.lock`（随构建自动更新）
- Modify: `apps/desktop/src-tauri/src/commands/import.rs`（`import_from_sun` 之后加命令与 home 解析；`import_ctx`、`source_table`、统计键预置表各加一段；测试夹具与单测）
- Test: `apps/desktop/src-tauri/src/commands/import.rs` 的 `mod workbuddy_tests`

**Interfaces:**
- Consumes: `ch_adapter_workbuddy::{discover_sessions(root) -> AdapterResult<Vec<DiscoveredSession>>, parse_session(root, file_path) -> AdapterResult<RawConversation>}`（Task 4）；本文件既有的 `SourceSync`、`SourceItem`、`listing_title`、`imported_flag`、`import_ctx`、`import_raw_to_state`、`run_blocking`、`set_home`、`HOME_LOCK`。
- Produces（Task 6/7 依赖）:
  - `pub(crate) fn workbuddy_home() -> Result<String, String>`
  - `#[tauri::command] pub(crate) async fn list_workbuddy_sessions(state) -> Result<Vec<SourceSessionDto>, String>`
  - `#[tauri::command] pub(crate) async fn import_from_workbuddy(state, session_id: String) -> Result<ImportResultDto, String>`
  - auto_sync 输出键 `workbuddy_imported` / `workbuddy_skipped`，`new_counts.workbuddy`

- [ ] **Step 1: 加依赖**

`apps/desktop/src-tauri/Cargo.toml`：`ch-adapter-sun-harness = { path = "../../../crates/adapter-sun-harness" }` 之后加一行

```toml
ch-adapter-workbuddy = { path = "../../../crates/adapter-workbuddy" }
```

`[dev-dependencies]` 的 `fs_extra = "1"` 之后加两行（同一个 crate 在依赖里再声明一次并开 feature，只对测试构建生效）

```toml
# 应用层测试复用适配器的测试夹具（造 WorkBuddy 索引库），夹具单源
ch-adapter-workbuddy = { path = "../../../crates/adapter-workbuddy", features = ["test-support"] }
```

- [ ] **Step 2: 写失败的测试**

`apps/desktop/src-tauri/src/commands/import.rs`：在 `mod dsh_ext_tests` 之后、`mod backlog_e2e_tests` 之前插入测试模块。

```rust
/// WorkBuddy 接入 auto_sync：文件模式导入与幂等、索引库标题 / 软删除 / 改名传播、根目录解析。
#[cfg(test)]
mod workbuddy_tests {
    use super::*;
    use ch_daemon::{DaemonState, DaemonStateConfig};

    /// 一条 WorkBuddy 会话行的时间基准（Unix 毫秒）。
    const TS: i64 = 1_797_215_279_838;

    /// 清掉会让 WorkBuddy 根目录偏离临时 HOME 的环境变量（防本机环境泄漏进测试）。
    fn clear_workbuddy_env() {
        for key in [
            "WORKBUDDY_CONFIG_DIR",
            "CODEBUDDY_CONFIG_DIR",
            "WORKBUDDY_DATA_FOLDER_NAME",
        ] {
            std::env::remove_var(key);
        }
    }

    /// 在临时 HOME 下写一条 WorkBuddy 会话（真实行形态，内容脱敏）。
    /// `ai_title` 为 None 时文件里没有标题行。
    fn write_workbuddy_session(home: &std::path::Path, id: &str, ai_title: Option<&str>) {
        let dir = home.join(".workbuddy/projects/Users-me-proj");
        std::fs::create_dir_all(&dir).expect("mkdir failed");
        let mut lines = vec![format!(
            concat!(
                r#"{{"id":"m1-{id}","timestamp":{TS},"type":"message","role":"user","content":["#,
                r#"{{"type":"input_text","text":"<system-reminder data-role=\"user-context\">\n环境上下文\n</system-reminder>"}},"#,
                r#"{{"type":"input_text","text":"<user_query>提问 {id}</user_query>"}}],"#,
                r#""sessionId":"{id}","cwd":"/Users/me/proj"}}"#
            ),
            id = id,
            TS = TS
        )];
        lines.push(format!(
            r#"{{"id":"a1-{id}","timestamp":{},"type":"message","role":"assistant","content":[{{"type":"output_text","text":"回复 {id}"}}],"sessionId":"{id}"}}"#,
            TS + 1000
        ));
        if let Some(t) = ai_title {
            lines.push(format!(
                r#"{{"id":"t1-{id}","timestamp":{},"type":"ai-title","aiTitle":"{t}","sessionId":"{id}"}}"#,
                TS + 2000
            ));
        }
        std::fs::write(dir.join(format!("{id}.jsonl")), lines.join("\n")).expect("write failed");
    }

    fn conv_by_source(state: &DaemonState, sid: &str) -> ch_domain::Conversation {
        let repo = state.repo.lock().expect("repo lock");
        repo.find_conversation_by_source("prov_workbuddy", sid)
            .expect("query failed")
            .unwrap_or_else(|| panic!("conversation {sid} should exist"))
    }

    #[test]
    fn auto_sync_workbuddy_imports_and_is_idempotent() {
        let _lock = HOME_LOCK.lock().expect("home lock");
        let home = tempfile::TempDir::new().expect("tempdir failed");
        let _home_guard = set_home(home.path());
        clear_workbuddy_env();
        let data = tempfile::TempDir::new().expect("tempdir failed");
        let state = DaemonState::open(DaemonStateConfig {
            data_dir: data.path().to_path_buf(),
            ..Default::default()
        })
        .expect("state open");

        // 没有索引库：标题退回文件内 ai-title，再退回首条用户正文
        write_workbuddy_session(home.path(), "wb-titled", Some("文件里的 AI 标题"));
        write_workbuddy_session(home.path(), "wb-untitled", None);

        let v1 = auto_sync_inner(&state, None).expect("sync");
        assert_eq!(v1.get("workbuddy_imported"), Some(&serde_json::json!(2)));
        assert_eq!(v1.get("workbuddy_skipped"), Some(&serde_json::json!(0)));
        assert_eq!(
            conv_by_source(&state, "wb-titled").title.as_deref(),
            Some("文件里的 AI 标题")
        );
        assert_eq!(
            conv_by_source(&state, "wb-untitled").title.as_deref(),
            Some("提问 wb-untitled"),
            "无标题时取首条用户正文（提醒块已剥掉）"
        );

        // 幂等：重跑无新增
        let v2 = auto_sync_inner(&state, None).expect("sync 2");
        assert_eq!(v2.get("workbuddy_imported"), Some(&serde_json::json!(0)));
        assert_eq!(v2.get("workbuddy_skipped"), Some(&serde_json::json!(2)));

        // 列表口径：两条都已导入
        let ictx = import_ctx(&state);
        let sessions =
            ch_adapter_workbuddy::discover_sessions(home.path().join(".workbuddy")).expect("discover");
        assert_eq!(sessions.len(), 2);
        assert!(sessions
            .iter()
            .all(|s| imported_flag(&ictx, "prov_workbuddy", &s.session_id, s.mtime_ms)));
    }

    #[test]
    fn auto_sync_workbuddy_follows_index_title_and_rename() {
        let _lock = HOME_LOCK.lock().expect("home lock");
        let home = tempfile::TempDir::new().expect("tempdir failed");
        let _home_guard = set_home(home.path());
        clear_workbuddy_env();
        let data = tempfile::TempDir::new().expect("tempdir failed");
        let state = DaemonState::open(DaemonStateConfig {
            data_dir: data.path().to_path_buf(),
            ..Default::default()
        })
        .expect("state open");

        // A：文件内标题与索引库标题不同；B：转录还在，但 WorkBuddy 侧已删除
        write_workbuddy_session(home.path(), "wb-a", Some("文件里的 AI 标题"));
        write_workbuddy_session(home.path(), "wb-deleted", None);
        ch_adapter_workbuddy::test_support::write_index(
            &home.path().join(".workbuddy"),
            "('wb-a','/Users/me/proj','u','索引库标题',NULL,NULL,1,1,NULL,'local'),('wb-deleted','/Users/me/proj','u','已删会话',NULL,NULL,1,1,1791874668650,'local')",
        );

        let v1 = auto_sync_inner(&state, None).expect("sync");
        assert_eq!(
            v1.get("workbuddy_imported"),
            Some(&serde_json::json!(1)),
            "已删除的会话不导入"
        );
        let conv_a = conv_by_source(&state, "wb-a");
        assert_eq!(conv_a.title.as_deref(), Some("索引库标题"), "索引库标题优先于文件内标题");

        // 用户在 threadock 里自定义了标题
        {
            let repo = state.repo.lock().expect("repo lock");
            repo.set_user_title(&conv_a.id, Some("我的名字"))
                .expect("set user title");
        }

        // 源侧改名：只动索引库，转录文件 mtime 不变 → 走「跳过重解析」分支的 title sync
        ch_adapter_workbuddy::test_support::exec_index(
            &home.path().join(".workbuddy"),
            "UPDATE sessions SET custom_title = 'WorkBuddy 里改的名' WHERE id = 'wb-a';",
        );

        let v2 = auto_sync_inner(&state, None).expect("sync 2");
        assert_eq!(
            v2.get("workbuddy_imported"),
            Some(&serde_json::json!(0)),
            "转录未变不应重导入"
        );
        assert_eq!(v2.get("workbuddy_skipped"), Some(&serde_json::json!(1)));
        assert_eq!(v2.get("titles_synced"), Some(&serde_json::json!(1)), "索引库改名应传播");
        let conv_a2 = conv_by_source(&state, "wb-a");
        assert_eq!(conv_a2.title.as_deref(), Some("WorkBuddy 里改的名"));
        assert_eq!(conv_a2.user_title.as_deref(), Some("我的名字"), "threadock 侧自定义标题保留");
        assert_eq!(conv_a2.effective_title(), "我的名字");
    }

    #[test]
    fn workbuddy_root_resolution_order() {
        let _lock = HOME_LOCK.lock().expect("home lock");
        let home = tempfile::TempDir::new().expect("tempdir failed");
        let _home_guard = set_home(home.path());
        clear_workbuddy_env();
        let base = home.path().to_string_lossy().into_owned();

        assert_eq!(workbuddy_root(&base), format!("{base}/.workbuddy"), "缺省 ~/.workbuddy");
        assert_eq!(workbuddy_home().expect("home"), format!("{base}/.workbuddy"));
        std::env::set_var("WORKBUDDY_DATA_FOLDER_NAME", "wb-alt");
        assert_eq!(workbuddy_root(&base), format!("{base}/wb-alt"), "目录名可改");
        std::env::set_var("CODEBUDDY_CONFIG_DIR", "/tmp/cb");
        assert_eq!(workbuddy_root(&base), "/tmp/cb", "CODEBUDDY_CONFIG_DIR 次之");
        std::env::set_var("WORKBUDDY_CONFIG_DIR", "  /tmp/wb  ");
        assert_eq!(workbuddy_root(&base), "/tmp/wb", "WORKBUDDY_CONFIG_DIR 最高，且两端空白忽略");
        std::env::set_var("WORKBUDDY_CONFIG_DIR", "   ");
        assert_eq!(workbuddy_root(&base), "/tmp/cb", "空白值视为未设置");
        clear_workbuddy_env();
    }
}
```

- [ ] **Step 3: 运行测试，确认失败**

Run: `cd apps/desktop/src-tauri && cargo test workbuddy`
Expected: 编译失败——`use of unresolved module or unlinked crate ch_adapter_workbuddy`、`cannot find function workbuddy_root` 等（首次会先编译 Tauri 依赖，耗时数分钟）

- [ ] **Step 4: 实现**

都在 `apps/desktop/src-tauri/src/commands/import.rs`。

(a) `import_ctx` 的 provider 列表：`"prov_deepseek-harness",` 之后加一行（让它排在 `prov_codex` 之后的任意位置都行，保持列表末尾追加）

```rust
        "prov_workbuddy",
```

(b) `import_from_sun` 函数之后、`auto_sync` 的文档注释之前，插入：

```rust
/// 非空环境变量（空白视为未设置，两端空白忽略）。
fn env_dir(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
}

/// WorkBuddy 数据根目录（WorkBuddy 自身 `resolveConfigDir` 的规则）：
/// `$WORKBUDDY_CONFIG_DIR` → `$CODEBUDDY_CONFIG_DIR` → `~/($WORKBUDDY_DATA_FOLDER_NAME | .workbuddy)`。
/// `source_table` 传它的 home 参数，命令层传真实 HOME。
fn workbuddy_root(home: &str) -> String {
    env_dir("WORKBUDDY_CONFIG_DIR")
        .or_else(|| env_dir("CODEBUDDY_CONFIG_DIR"))
        .unwrap_or_else(|| {
            format!(
                "{home}/{}",
                env_dir("WORKBUDDY_DATA_FOLDER_NAME").unwrap_or_else(|| ".workbuddy".to_string())
            )
        })
}

pub(crate) fn workbuddy_home() -> Result<String, String> {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .map_err(|_| "no HOME".to_string())?;
    Ok(workbuddy_root(&home))
}

/// 列出 WorkBuddy 会话。
#[tauri::command]
pub(crate) async fn list_workbuddy_sessions(
    state: tauri::State<'_, DaemonState>,
) -> Result<Vec<SourceSessionDto>, String> {
    let home = workbuddy_home()?;
    let sessions = ch_adapter_workbuddy::discover_sessions(&home)
        .map_err(|e| format!("discover workbuddy: {e}"))?;
    let ictx = import_ctx(&state);
    Ok(sessions
        .into_iter()
        .map(|s| SourceSessionDto {
            imported: imported_flag(&ictx, "prov_workbuddy", &s.session_id, s.mtime_ms),
            session_id: s.session_id,
            title: s.title,
            detail: format!("{} 条消息", s.message_count),
            message_count: Some(s.message_count),
        })
        .collect())
}

/// 从 WorkBuddy 导入一条会话。
#[tauri::command]
pub(crate) async fn import_from_workbuddy(
    state: tauri::State<'_, DaemonState>,
    session_id: String,
) -> Result<ImportResultDto, String> {
    run_blocking(|| {
        let home = workbuddy_home()?;
        let sessions = ch_adapter_workbuddy::discover_sessions(&home)
            .map_err(|e| format!("discover workbuddy: {e}"))?;
        let session = sessions
            .into_iter()
            .find(|s| s.session_id == session_id)
            .ok_or_else(|| format!("session not found: {session_id}"))?;
        let raw = ch_adapter_workbuddy::parse_session(&home, &session.file_path)
            .map_err(|e| format!("parse workbuddy: {e}"))?;
        import_raw_to_state(&state, raw, Some("WorkBuddy"), session.mtime_ms)
    })
}
```

(c) `source_table`：Sun Harness 那段的 `out.push(SourceSync { … });` 之后、函数末尾的 `out` 之前，插入：

```rust
    // WorkBuddy：$WORKBUDDY_CONFIG_DIR|$CODEBUDDY_CONFIG_DIR|~/.workbuddy/projects 下 <cwd>/<id>.jsonl
    let wb_root = workbuddy_root(home);
    if mk(std::path::Path::new(&format!("{wb_root}/projects")).exists()) {
        let root = wb_root.clone();
        let root_for_parse = wb_root;
        out.push(SourceSync {
            provider_id: "prov_workbuddy",
            stat_key: "workbuddy",
            workspace: "WorkBuddy",
            // 文件 mtime 模型（同 Claude Code / Codex）：只有成功导入才记观察时间
            records_observed: false,
            discover: Box::new(move || {
                ch_adapter_workbuddy::discover_sessions(&root)
                    .map(|v| {
                        v.into_iter()
                            .map(|s| SourceItem {
                                src_ms: s.mtime_ms.unwrap_or(0),
                                observed_ms: s.mtime_ms,
                                session_id: s.session_id.clone(),
                                file_path: Some(s.file_path),
                                parent_id: None,
                                // 只有索引库给出的标题参与「源侧改名」比对：
                                // 索引库暂时读不到时标题会退回文件内的 ai-title，
                                // 让它参与比对会把用户改过的名刷回去
                                title: if s.title_from_index {
                                    listing_title(s.title)
                                } else {
                                    None
                                },
                            })
                            .collect()
                    })
                    .map_err(|e| e.to_string())
            }),
            parse: Box::new(move |it| {
                ch_adapter_workbuddy::parse_session(
                    &root_for_parse,
                    it.file_path.as_deref().unwrap_or_default(),
                )
                .map_err(|e| e.to_string())
            }),
        });
    }
```

(d) `auto_sync_inner_with` 里的统计键预置表：`("sun", (0, 0)),` 之后加一行

```rust
        ("workbuddy", (0, 0)),
```

- [ ] **Step 5: 运行测试，确认通过**

Run: `cd apps/desktop/src-tauri && cargo test workbuddy`
Expected: `test result: ok. 3 passed; 0 failed`（`auto_sync_workbuddy_imports_and_is_idempotent`、`auto_sync_workbuddy_follows_index_title_and_rename`、`workbuddy_root_resolution_order`；测试名过滤同时会匹配不到别的用例）

Run: `cd apps/desktop/src-tauri && cargo clippy --all-targets -- -D warnings`
Expected: 零告警

- [ ] **Step 6: 提交**

```bash
cd apps/desktop/src-tauri && cargo fmt --all && cd ../../..
git add apps/desktop/src-tauri/Cargo.toml apps/desktop/src-tauri/Cargo.lock apps/desktop/src-tauri/src/commands/import.rs
git commit -m "feat(import): workbuddy 列表/导入/auto_sync 接线"
```

---

### Task 6: 命令注册、空环境契约、API 文档

**Files:**
- Modify: `apps/desktop/src-tauri/src/lib.rs`（`generate_handler!` 列表 ~line 290、`auto_sync_empty_home_reports_all_sources` 的键数组 ~line 432）
- Modify: `apps/desktop/src-tauri/examples/typegen.rs`（命令清单）
- Modify（生成物）: `docs/api.md`

**Interfaces:**
- Consumes: Task 5 的 `list_workbuddy_sessions`、`import_from_workbuddy`（经 `commands/mod.rs` 的 `pub(crate) use import::*;` 以 `commands::*` 可见）。

- [ ] **Step 1: 注册命令并扩展空环境契约**

`apps/desktop/src-tauri/src/lib.rs` 的 `generate_handler!` 列表里，`import_from_sun,` 之后加两行：

```rust
            list_workbuddy_sessions,
            import_from_workbuddy,
```

`mod tests` 的 `auto_sync_empty_home_reports_all_sources` 里，键数组的 `"sun",` 之后加一行：

```rust
            "workbuddy",
```

- [ ] **Step 2: 运行守卫测试，确认失败**

Run: `cd apps/desktop/src-tauri && cargo test --lib api_doc_coverage`
Expected: FAIL——守卫报出 `list_workbuddy_sessions`、`import_from_workbuddy` 已注册但不在 `examples/typegen.rs` 清单里

- [ ] **Step 3: 补命令清单并再生文档**

`apps/desktop/src-tauri/examples/typegen.rs`：`("import_from_sun", "sessionId", "ImportResultDto"),` 之后加

```rust
        ("import_from_workbuddy", "sessionId", "ImportResultDto"),
```

`("list_sun_sessions", "", "SourceSessionDto[]"),` 之后加

```rust
        ("list_workbuddy_sessions", "", "SourceSessionDto[]"),
```

Run: `cd apps/desktop/src-tauri && cargo run --example typegen`
Expected: 末行 `✓ docs/api.md (… bytes, … commands, … daemon methods)`；`git diff --stat docs/api.md` 显示新增约 24 行（两条命令各一节）

- [ ] **Step 4: 运行相关测试，确认通过**

Run: `cd apps/desktop/src-tauri && cargo test --lib api_doc_coverage`
Expected: `test result: ok`

Run: `cd apps/desktop/src-tauri && cargo test --lib auto_sync_empty_home_reports_all_sources`
Expected: `ok`（输出里 `workbuddy_imported` 与 `workbuddy_skipped` 均为 0）

Run: `cd apps/desktop/src-tauri && cargo test --lib source_table_empty_home_is_empty`
Expected: `ok`

- [ ] **Step 5: 提交**

```bash
cd apps/desktop/src-tauri && cargo fmt --all && cd ../../..
git add apps/desktop/src-tauri/src/lib.rs apps/desktop/src-tauri/examples/typegen.rs docs/api.md
git commit -m "feat(app): workbuddy 命令注册与 API 文档再生"
```

---

### Task 7: Journey 端到端

**Files:**
- Modify: `apps/desktop/src-tauri/src/adapter_journeys.rs`（文件末尾追加）
- Test: `journey_workbuddy_import_to_detail`

**Interfaces:**
- Consumes: `ch_adapter_workbuddy::{discover_sessions, parse_session}` 与 `ch_adapter_workbuddy::test_support::write_index`（Task 4；夹具经 `test-support` feature 开放，Task 5 已在 dev 依赖里开启）、`crate::commands::{import_raw_to_state, get_conversation_detail}`。

- [ ] **Step 1: 写测试**

在 `apps/desktop/src-tauri/src/adapter_journeys.rs` 末尾追加：

```rust
/// 合成一个 WorkBuddy 会话：转录文件（三块用户消息 + 思考 + 工具配对）+ 索引库标题。
fn make_workbuddy_session(root: &std::path::Path) -> std::path::PathBuf {
    let dir = root.join("projects/Users-me-proj");
    std::fs::create_dir_all(&dir).expect("mkdir failed");
    let lines = [
        r#"{"id":"m1","timestamp":1797215279838,"type":"message","role":"user","content":[{"type":"input_text","text":"<system-reminder data-role=\"user-context\">\n<user_info>\nOS Version: darwin\n</user_info>\n</system-reminder>"},{"type":"input_text","text":"<user_query>跑一下测试</user_query>"}],"providerData":{"startsNewUserRequest":true},"sessionId":"wb-journey","cwd":"/Users/me/proj"}"#,
        r#"{"id":"r1","parentId":"m1","timestamp":1797215284615,"type":"reasoning","providerData":{"model":"hy4-flash-free"},"content":[],"rawContent":[{"type":"reasoning_text","text":"先看测试怎么跑。"}],"sessionId":"wb-journey","cwd":"/Users/me/proj"}"#,
        r#"{"id":"c1","parentId":"r1","timestamp":1797215284713,"type":"function_call","callId":"call_j1","name":"Bash","arguments":"{\"command\":\"cargo test -p app\"}","sessionId":"wb-journey","cwd":"/Users/me/proj"}"#,
        r#"{"id":"x1","parentId":"c1","timestamp":1797215284802,"type":"function_call_result","name":"Bash","callId":"call_j1","status":"completed","output":{"type":"text","text":"test result: ok. 3 passed"},"sessionId":"wb-journey","cwd":"/Users/me/proj"}"#,
        r#"{"id":"a1","parentId":"x1","timestamp":1797215286000,"type":"message","role":"assistant","status":"completed","providerData":{"model":"hy4-flash-free"},"content":[{"type":"output_text","text":"测试全绿。"}],"sessionId":"wb-journey","cwd":"/Users/me/proj"}"#,
        r#"{"id":"t1","timestamp":1797215287000,"type":"ai-title","aiTitle":"文件里的 AI 标题","sessionId":"wb-journey","cwd":"/Users/me/proj"}"#,
    ];
    let file = dir.join("wb-journey.jsonl");
    std::fs::write(&file, lines.join("\n")).expect("file I/O failed");
    // 索引库：标题以它为准
    ch_adapter_workbuddy::test_support::write_index(
        root,
        "('wb-journey','/Users/me/proj','u','WorkBuddy 会话标题',NULL,NULL,1797215270000,1797215287000,NULL,'local')",
    );
    file
}

/// 旅程：WorkBuddy 会话 → 发现 → 解析 → 入库 → 详情
/// （标题取索引库、正文已剥提醒、命令配对输出、思考与系统块可见）。
#[test]
fn journey_workbuddy_import_to_detail() {
    let app = tauri::test::mock_app();
    let dir = tempfile::TempDir::new().expect("tempdir");
    use tauri::Manager as _;
    let state = DaemonState::open(DaemonStateConfig {
        data_dir: dir.path().to_path_buf(),
        ..Default::default()
    })
    .expect("open state");
    app.manage(state);
    let state = app.state::<DaemonState>();

    // 1. 发现 + 解析
    let root = dir.path().join(".workbuddy");
    let session_file = make_workbuddy_session(&root);
    let found = ch_adapter_workbuddy::discover_sessions(&root).expect("discover workbuddy");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].title, "WorkBuddy 会话标题");
    assert!(found[0].title_from_index);
    let raw = ch_adapter_workbuddy::parse_session(&root, &session_file).expect("parse workbuddy session");
    assert_eq!(raw.title.as_deref(), Some("WorkBuddy 会话标题"), "索引库标题优先");
    assert_eq!(raw.messages.len(), 2, "user + assistant 正文各 1 条");
    assert_eq!(raw.messages[0].text.as_deref(), Some("跑一下测试"), "提醒块不进正文");
    assert_eq!(raw.events.len(), 3, "命令 1 条 + system_block 1 条 + thinking 1 条");

    // 2. 入库
    let dto = crate::commands::import_raw_to_state(&state, raw, Some("WorkBuddy"), None)
        .expect("import");
    let conv_id = dto.conversation_id.clone();

    // 3. 详情：标题 / provider / 命令输出 / 思考 / 系统块全链路可见
    let detail = tauri::async_runtime::block_on(crate::commands::get_conversation_detail(
        state.clone(),
        conv_id.clone(),
    ))
    .expect("detail");
    assert_eq!(detail.conversation.title.as_deref(), Some("WorkBuddy 会话标题"));
    assert_eq!(detail.conversation.provider, "workbuddy");
    assert_eq!(detail.messages.len(), 2);
    assert_eq!(
        detail.messages[0].content_text.as_deref(),
        Some("跑一下测试"),
        "入库后的正文不应带提醒块"
    );
    let cmd = detail
        .events
        .iter()
        .find(|e| e.event_type == "command_completed")
        .expect("bash 配对后应 Completed");
    assert!(
        cmd.payload_json.as_deref().unwrap_or_default().contains("3 passed"),
        "payload 应含配对输出"
    );
    assert!(
        detail.events.iter().any(|e| e.event_type == "thinking"),
        "思考过程应进详情（上下文插件展示用）"
    );
    assert!(
        detail.events.iter().any(|e| e.event_type == "system_block"),
        "提醒块应进详情（上下文插件展示用）"
    );
}
```

- [ ] **Step 2: 运行测试**

Run: `cd apps/desktop/src-tauri && cargo test --lib journey_workbuddy`
Expected: `test journey_workbuddy_import_to_detail ... ok`（本任务只加测试，被测链路在 Task 5 已实现；若失败，说明发现层或入库链路与设计不符，回到对应任务修）

- [ ] **Step 3: 提交**

```bash
cd apps/desktop/src-tauri && cargo fmt --all && cd ../../..
git add apps/desktop/src-tauri/src/adapter_journeys.rs
git commit -m "test(journey): workbuddy 入库到详情端到端"
```

### Task 8: 前端来源标识

前端并不调用按来源的列表 / 导入命令（那些只进 Tauri 命令表与 API 文档），所以要改的只有标签、配色、筛选项、文案和计数键。

**Files:**
- Modify: `apps/desktop/src/__tests__/pure.test.ts`（`sourceLabel` 用例）
- Modify: `apps/desktop/src/types.ts`（`sourceLabel` 映射 ~line 170）
- Modify: `apps/desktop/src/ops-types.ts`、`apps/desktop/src/OverviewCards.tsx`（两处同名的 `PROVIDER_META` 配色表）
- Modify: `apps/desktop/src/ConversationList.tsx`（来源 chips ~line 384、空态提示 ~line 610）
- Modify: `apps/desktop/src/App.tsx`（空态提示 ~line 1434）
- Modify: `apps/desktop/src/ImportMenu.tsx`（`NewCount` 接口）

**Interfaces:**
- Consumes: 后端 Provider 字符串 `"workbuddy"`（Task 1）、`sources_new_count` / auto_sync 输出键 `workbuddy`（Task 5）。
- Produces: `sourceLabel("workbuddy") === "WorkBuddy"`；`PROVIDER_META.workbuddy = { label: "WorkBuddy", color: "#f43f5e" }`。

- [ ] **Step 1: 写失败的测试**

`apps/desktop/src/__tests__/pure.test.ts` 的 `sourceLabel` 第一个用例里，`expect(sourceLabel("minimax-code")).toBe("MiniMax");` 之后加一行：

```ts
    expect(sourceLabel("workbuddy")).toBe("WorkBuddy");
```

- [ ] **Step 2: 运行测试，确认失败**

Run: `cd apps/desktop && npx vitest run src/__tests__/pure.test.ts`
Expected: FAIL——`expected "workbuddy" to be "WorkBuddy"`（未知来源原样返回）

- [ ] **Step 3: 实现**

`apps/desktop/src/types.ts`（`sourceLabel` 的映射表，`"sun-harness": "Sun",` 之后）：

```ts
    cursor: "Cursor", "minimax-code": "MiniMax", "deepseek-harness": "dsh", "sun-harness": "Sun", workbuddy: "WorkBuddy", opencode: "OpenCode", generic: t("导入"),
```

`apps/desktop/src/ops-types.ts` 与 `apps/desktop/src/OverviewCards.tsx`（两处 `PROVIDER_META`，`"sun-harness"` 那行之后各加一行；`#f43f5e` 与现有 7 个来源配色都不重复）：

```ts
  workbuddy: { label: "WorkBuddy", color: "#f43f5e" },
```

`apps/desktop/src/ConversationList.tsx`：

来源 chips 的元组（~line 384）改成

```tsx
  const providerChips = (["zcode", "claude-code", "cursor", "minimax-code", "codex", "deepseek-harness", "sun-harness", "workbuddy"] as const)
```

空态提示（~line 610）里的文案 `… / DeepSeek Harness / Sun Harness 里的历史对话拉进来` 改成

```tsx
          desc={<>点上方 <span className="hint"><Icon name="sync" size={11} />{t("同步")}</span> 按钮把 Cursor / Claude Code / ZCode / Codex / DeepSeek Harness / Sun Harness / WorkBuddy 里的历史对话拉进来</>}
```

`apps/desktop/src/App.tsx`（~line 1434）的文案 `… / Sun Harness 里的历史对话同步进来，统一管理。` 改成

```tsx
                    desc={<>把 Cursor / Claude Code / ZCode / Codex / DeepSeek Harness / Sun Harness / WorkBuddy 里的历史对话同步进来，统一管理。</>}
```

`apps/desktop/src/ImportMenu.tsx`（`NewCount` 接口，`sun?: number;` 之后）：

```ts
  workbuddy?: number;
```

- [ ] **Step 4: 运行检查，确认通过**

Run: `cd apps/desktop && npx vitest run src/__tests__/pure.test.ts`
Expected: `Tests  N passed`

Run: `cd apps/desktop && npx tsc --noEmit`
Expected: 无输出

Run: `cd apps/desktop && npm run lint`
Expected: 无输出（零错误）

- [ ] **Step 5: 提交**

```bash
git add apps/desktop/src
git commit -m "feat(ui): workbuddy 来源徽章/计数/文案"
```

---

### Task 9: README（EN + zh-CN）

README 共 8 种语言，EN 与 zh-CN 是权威版本，必须同步；其余翻译允许滞后。两份各改 5 处。

**Files:**
- Modify: `README.md`（line 10、105、218、253、387）
- Modify: `README.zh-CN.md`（line 10、98、206、239、370）

- [ ] **Step 1: 改英文 README**

`README.md`：

line 10 的来源清单追加 WorkBuddy：

```markdown
ZCode · Claude Code · Cursor · MiniMax Code · Codex · DeepSeek Harness · Sun Harness · WorkBuddy — normalizes them into a single searchable corpus,
```

line 105（适配器计数 9 → 10）：

```markdown
| 🔌 **10 read-only adapters** | ZCode · Claude Code · Cursor · MiniMax Code · Codex · DeepSeek Harness · Sun Harness · WorkBuddy · Markdown · JSONL — process-isolated, crash-safe |
```

line 218：

```markdown
- **Adapters** — ten adapters (markdown, jsonl, claude-code, zcode, cursor, minimax, codex, deepseek-harness, sun-harness, workbuddy) run as
```

line 253（目录树，`adapter-sun-harness/` 那行之后插入一行）：

```markdown
│   ├── adapter-workbuddy/ WorkBuddy adapter
```

line 387（致谢）：

```markdown
- The teams behind ZCode, Claude Code, Cursor, MiniMax Code, Codex, DeepSeek Harness, Sun Harness, and WorkBuddy for the underlying products
```

- [ ] **Step 2: 改中文 README**

`README.zh-CN.md`：

line 10：

```markdown
MiniMax Code · Codex · DeepSeek Harness · Sun Harness · WorkBuddy 等工具里的会话、工具调用、命令、Diff、Artifact 统一收集、标准化、
```

line 98：

```markdown
| 🔌 **10 个只读 Adapter** | ZCode · Claude Code · Cursor · MiniMax Code · Codex · DeepSeek Harness · Sun Harness · WorkBuddy · Markdown · JSONL —— 进程隔离,崩溃安全 |
```

line 206：

```markdown
- **Adapters** —— 十个适配器(markdown、jsonl、claude-code、zcode、cursor、minimax、codex、deepseek-harness、sun-harness、workbuddy)
```

line 239（目录树，`adapter-sun-harness/` 那行之后插入一行）：

```markdown
│   ├── adapter-workbuddy/ WorkBuddy Adapter
```

line 370：

```markdown
- ZCode · Claude Code · Cursor · MiniMax Code · Codex · DeepSeek Harness · Sun Harness · WorkBuddy 背后的团队
```

- [ ] **Step 3: 核对**

Run: `grep -c "WorkBuddy" README.md README.zh-CN.md`
Expected: 两个文件各 5

- [ ] **Step 4: 提交**

```bash
git add README.md README.zh-CN.md
git commit -m "docs(readme): workbuddy 接入（EN + zh-CN）"
```

---

### Task 10: 全量验证 + 本机真实数据 + 冒烟

本任务只验证，不改代码（除非验证暴露问题——那就回到对应任务修，再重跑本任务）。

- [ ] **Step 1: 全量 lint 预检**

Run: `scripts/precheck.sh lint`
Expected: `预检结果：通过 6 （全部通过 ✅）`

- [ ] **Step 2: 全量测试（Rust，两个 workspace）**

Run: `cargo test --workspace`
Expected: 所有 crate `test result: ok`，无 `FAILED`

Run: `cd apps/desktop/src-tauri && cargo test`
Expected: `test result: ok`，无 `FAILED`

- [ ] **Step 3: 全量测试（前端）**

Run: `cd apps/desktop && npm test`
Expected: vitest 全部通过

- [ ] **Step 4: 本机真实数据回归**

Run: `cargo test -p ch-adapter-workbuddy --lib -- --ignored real_workbuddy --show-output`
Expected: `test real_workbuddy_home_smoke ... ok`。记录输出末行的 `sessions=… messages=… events=…`（写进最终汇报）。逐行检查没有以 `from_index=false` 结尾的会话——如果有，说明那一刻索引库读锁没拿到，退回了文件模式：关掉 WorkBuddy 再跑一次确认。

- [ ] **Step 5: 冒烟（`tauri dev`）**

冒烟会让真实 app 库自动同步并导入 WorkBuddy 会话，所以先备份库。

Run: `pgrep -fl "Threadock|threadock" || echo "no running instance"`
Expected: 没有正在运行的 threadock 实例（有的话先让用户关掉——两个实例共用同一个库）

Run:

```bash
DB="$HOME/Library/Application Support/com.threadock.desktop/threadock.db"
cp "$DB" "/tmp/threadock-before-workbuddy-$(date +%Y%m%d%H%M%S).db" && ls -la /tmp/threadock-before-workbuddy-*.db | tail -1
```

Expected: 打印出备份文件（回滚手段：停掉 app 后用备份覆盖回去）

Run（后台）: `cd apps/desktop && npm run tauri dev > /tmp/threadock-tauri-dev.log 2>&1`
等待日志出现窗口启动、自动同步结束（首次要编译整个 app，约 5–10 分钟）。

Run: `sqlite3 -readonly "$HOME/Library/Application Support/com.threadock.desktop/threadock.db" "select count(*) from conversations where provider_id='prov_workbuddy'"`
Expected: 与 Step 4 的 `sessions=` 一致（本机约 40）

Run: `sqlite3 -readonly "$HOME/Library/Application Support/com.threadock.desktop/threadock.db" "select (select count(*) from messages m join conversations c on c.id=m.conversation_id where c.provider_id='prov_workbuddy' and m.content_text like '<system-reminder%') as leak, (select count(*) from events e join conversations c on c.id=e.conversation_id where c.provider_id='prov_workbuddy' and e.event_type='system_block') as blocks, (select count(*) from events e join conversations c on c.id=e.conversation_id where c.provider_id='prov_workbuddy' and e.event_type='thinking') as thinking"`
Expected: `leak = 0`（提醒块没有漏进正文），`blocks` 与 `thinking` 都大于 0

UI 检查（用 computer-use 技能读窗口的无障碍树；dev 二进制没有 bundle id，键盘与截图通道可能被拒，能读到元素就够）：会话列表顶部出现 `WorkBuddy` 来源筛选；点进去的一条 WorkBuddy 会话详情里能看到「命令」「思考过程」「系统注入」三类行。读不到就如实汇报「UI 未验证，仅验证到库内数据」。

收尾：结束 `tauri dev` 进程（`pkill -f "target/debug/Threadock"` 或 Ctrl-C 后台任务），并确认没有残留的 vite（`lsof -ti :1420` 为空）。

- [ ] **Step 6: 工作树干净**

Run: `git status --short && git log --oneline master..HEAD`
Expected: 工作树干净（冒烟若产生了未跟踪文件，逐个确认是不是构建产物，是就不提交）；`master..HEAD` 列出 spec 提交与本计划的 9 个任务提交

---

## 完成标准

- Task 1–9 的提交都在 `feature/workbuddy-adapter` 上，`master` 未动。
- `scripts/precheck.sh lint` 6 项全过；两个 Rust workspace 与前端的测试全绿。
- 本机真实数据回归通过，`tauri dev` 冒烟的库内数据符合预期（或如实汇报哪一步没验到）。
- **不做**：合并到 `master`、推送、打 tag、发版——这些需要用户另行确认。

## 实施偏离记录（2026-12-15）

实施中，计划里的代码有若干处无法原样编译或无法通过自己的测试，由实现者做了最小修正，并经逐任务审查核实。**以提交的代码为准**，本节记录与上文计划的差异，供后续维护对照。

### Task 2（`810ea9b`）

- `ms_to_ts`：`OffsetDateTime::from_unix_timestamp_nanos` 的入参是 `i128`，改为 `i128::from(ms.saturating_mul(1_000_000))`。
- `find_tag_open`：补显式生命周期 `<'a>`（返回的标签借用自入参切片）。
- `on_reasoning`：rawContent 的选取改为 `.filter(|v| v.as_array().is_some_and(|a| !a.is_empty())).or_else(|| rec.get("content"))`，语义不变。
- `split_reminders`：计划代码会把 `</system-reminder>` 结束标签漏进正文（`tag_span` 返回的是结束标签的起点）。改为消耗结束标签后再推进游标。
- `parse_file`：加了过渡性的 `#[allow(dead_code)]`，Task 4 的 `parse_session` 成为首个非测试调用方后已移除。
- 若干 pedantic clippy 修整（or-pattern 嵌套、match guard、`then_some`、`push`、`#[must_use]`）。

### Task 3（`ffd4481`）

- 顺带落地 Task 2 审查的两条遗留：修正 `tag_span` 的文档注释（返回的是结束标签的起点）；补 `<automation_system_reminder>` 剥离与「后发 `ai-title` 覆盖先发」两个测试。

### Task 4（`0e35096`）

- `session_index`：rusqlite 0.31 的 `Rows` 没有标准 `Iterator` 实现，`rows.flatten()` 改为 `while let Ok(Some(row)) = rows.next()`（遇行错误即止，保留已读部分）。
- `session_file` 夹具加 `#[must_use]`。
- 修复计划里 Task 3 `on_result` 的缺陷：配对成功后不清 `pending`，同一 `callId` 的第二条结果会二次合并（输出被覆盖，先前的 `status` / `error` 残留）。改为合并成功后 `pending.remove`（先到者胜，与孤立结果的忽略规则一致）并补测试。本机真实数据没有重复的结果行，属防御性加固。

### Task 5（`4b3b777`）与 Task 6（`0af2737`）

- 命令注册在 Task 6，所以 Task 5 的两条命令与 `workbuddy_home` 暂为死代码：两条命令加 `#[expect(dead_code)]`、`workbuddy_home` 加 `#[allow(dead_code)]`，Task 6 注册后已全部移除。

### Task 9（`63ed4a6`）

- 核对命令 `grep -c "WorkBuddy"` 期望 5 有误：「Adapters」一行按计划用小写 `workbuddy`（crate 名），区分大小写只能数到 4，`grep -ci` 为 5。编辑内容与计划一致。

### 测试计数

- 计划各 Step 里的测试数按原计划累计；实际因顺带补测而更多。最终：适配器 crate 24 通过 / 1 ignored，应用层 54 通过 / 10 ignored，前端 442 通过。

### 审查遗留，已在收尾提交 `test(workbuddy): 审查遗留……` 里处理

- 发现层排序加确定性平手规则（mtime 相同按 `session_id` 升序）。
- 补「索引库没有 `sessions` 表」的降级测试。
- 补「索引标题导入后索引库不可读 → 已存标题不被刷回」的回归测试。

### 审查遗留，按现状接受

- `tag_span` 以首个 `>` 定位起始标签的结束，属性值内含 `>` 会截断（真实数据不出现）。
- `for_each_line` 对超过 2 MB 的行先整行读入再跳过（限制的是解析，不是峰值内存）。
- 应用层的 `write_workbuddy_session` 与适配器的 `session_file` 是两份手工维护的会话行形态（计划如此；索引库夹具已单源）。
- `clear_workbuddy_env` 清掉机器上的 WorkBuddy 环境变量后不恢复（与既有 `SUN_HOME` 测试的做法一致）。
- journey 测试对 `thinking` / `system_block` 只断言存在。

### 真实数据观察（不在本次范围）

- 本机转录里出现了 spec 未覆盖的新行类型 `goal-result`（目标达成说明，约 1 KB 文本）与 `model-usage`（用量统计），目前按未知行类型忽略。
