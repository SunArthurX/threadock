//! 新版 Cursor Agent 会话（IDE 守护进程 / cursor-agent CLI·ACP）的发现与解析。
//!
//! ## 数据源
//!
//! Cursor 3.x 起 Agent 会话不再写进 `state.vscdb` 的 bubble，改为按内容寻址的
//! protobuf blob（sha256 标识）：
//!
//! - **IDE**：`~/.grok/agent-host-daemon/sessions/<会话 id>/`——`meta.json` 给标题 /
//!   更新时间 / 归档标记；`session.sqlite`（VS Code 风格的 `cursorDiskKV`）里
//!   `agentHost:turns:<十二位序号>` → 轮次 blob，`agentKv:blob:<sha256>` 存各层 blob
//! - **CLI / ACP**（含 Orca 等宿主经 ACP 驱动的会话）：
//!   `~/.cursor/acp-sessions/<id>/store.db` 与 `~/.cursor/chats/<工作区哈希>/<id>/store.db`
//!   ——`blobs(id, data)` 存 blob，`meta` 的 `0` 行是十六进制编码的 JSON，
//!   `latestRootBlobId` 指向 root blob
//!
//! ## 结构（2026-12 对真实库实测；官方没有公开 schema）
//!
//! ```text
//! root（protobuf）  f8 → 轮次引用 × n                         [仅 CLI / ACP 库]
//! 轮次              f1 → { f1 用户消息引用, f2 step 引用 × n }
//! 用户消息          f1 正文 · f2 消息 id · f9 注入原因码 · f25 创建毫秒
//! step              类型 = 顶层 {1, 2, 3} 之一：1 助手正文 · 2 工具调用 · 3 思考
//!   助手正文        f1 → { f1 正文, f2 起始毫秒, f3 结束毫秒, f4 消息 id }
//!   思考            f3 → { f1 正文（或指向正文的引用）, f3 起始毫秒, f4 结束毫秒 }
//!   工具调用        f2 → { <按工具各异的负载>, f57 callId, f59 起始毫秒, f60 结束毫秒 }
//! ```
//!
//! 工具的名字 / 入参 / 输出在 step 里没有统一字段（各工具负载结构不同），取自同一
//! 库里发给模型的上下文消息 JSON（`tool-call` / `tool-result`），按 `callId` 对上；
//! 对不上时工具名按负载字段号回退。模型名取上下文消息的
//! `providerOptions.cursor.modelName`（出现最多的）。
//!
//! 运行时注入的「用户」轮次（后台任务完成通知、goal 自动续跑等，带 `f9` 原因码）
//! 不是用户输入：保留为 `SystemBlock` 事件。单个 blob 损坏或形态不认识只跳过
//! 该 blob，不让整条会话失败。

use crate::proto::{is_ref, FieldValue, Message};
use crate::{truncate_chars, AdapterResult, CursorError, DiscoveredSession, SessionStore};
use ch_domain::{EventType, Provider, Role};
use ch_normalization::{RawConversation, RawEvent, RawMessage};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use time::OffsetDateTime;

// 轮次 blob：f1 → { f1 用户消息引用, f2 step 引用 × n }
const TURN_BODY: u32 = 1;
const TURN_USER: u32 = 1;
const TURN_STEP: u32 = 2;
// 用户消息
const USER_TEXT: u32 = 1;
const USER_ID: u32 = 2;
/// 注入原因码：出现即表示这一「用户」轮次是运行时注入的。
const USER_INJECTED_REASON: u32 = 9;
const USER_CREATED_AT: u32 = 25;
// step 类型（顶层字段号）
const STEP_TEXT: u32 = 1;
const STEP_TOOL: u32 = 2;
const STEP_THINKING: u32 = 3;
const STEP_KINDS: [u32; 3] = [STEP_TEXT, STEP_TOOL, STEP_THINKING];
// 助手正文：f2 起始毫秒；消息 id 在内层 f4 或 step 顶层 f4
const TEXT_BODY: u32 = 1;
const TEXT_STARTED_AT: u32 = 2;
const TEXT_ID: u32 = 4;
// 思考：f1 正文（或引用），f3 起始毫秒
const THINKING_TEXT: u32 = 1;
const THINKING_STARTED_AT: u32 = 3;
// 工具调用：f57 callId，f59 起始毫秒，f60 结束毫秒，其余字段是负载
const TOOL_CALL_ID: u32 = 57;
const TOOL_STARTED_AT: u32 = 59;
const TOOL_COMPLETED_AT: u32 = 60;
// CLI / ACP 库的 root blob：f8 → 轮次引用 × n
const ROOT_TURN: u32 = 8;
/// 发给模型的上下文消息 blob 的开头（`{"role":`）。
const CONTEXT_PREFIX: &[u8] = b"{\"role\":";

/// Cursor 3.x 的 IDE 会话（agent-host 守护进程），相对用户主目录。
pub(super) const DAEMON_SESSIONS: &str = ".grok/agent-host-daemon/sessions";
/// cursor-agent 经 ACP 驱动的会话库，相对用户主目录。
pub(super) const ACP_SESSIONS: &str = ".cursor/acp-sessions";
/// cursor-agent 交互式 CLI 的会话库（按工作区哈希再分一层），相对用户主目录。
pub(super) const CLI_CHATS: &str = ".cursor/chats";

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

fn ms_to_ts(ms: u64) -> Option<OffsetDateTime> {
    i64::try_from(ms)
        .ok()
        .and_then(|ms| OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000).ok())
}

/// 内容寻址 blob 的读取端。
enum Blobs<'a> {
    /// 守护进程 `session.sqlite`：`cursorDiskKV` 的 `agentKv:blob:<sha256>`
    /// （兼容带 `|<长度>|blob` 后缀的键）。
    Kv(&'a Connection),
    /// CLI / ACP `store.db`：`blobs` 表。
    Table(&'a Connection),
}

impl Blobs<'_> {
    fn get(&self, id: &[u8]) -> AdapterResult<Option<Vec<u8>>> {
        match self {
            Self::Kv(conn) => {
                let prefix = format!("agentKv:blob:{}", hex(id));
                Ok(conn
                    .query_row(
                        "SELECT value FROM cursorDiskKV WHERE key = ?1 OR (key >= ?2 AND key < ?3)",
                        rusqlite::params![prefix, format!("{prefix}|"), format!("{prefix}}}")],
                        |r| crate::kv_value_bytes(r, 0),
                    )
                    .optional()?)
            }
            Self::Table(conn) => Ok(conn
                .query_row(
                    "SELECT data FROM blobs WHERE id = ?1",
                    rusqlite::params![hex(id)],
                    |r| r.get::<_, Vec<u8>>(0),
                )
                .optional()?),
        }
    }

    /// 逐条处理发给模型的上下文消息（`{"role": …` 开头的 JSON blob）。长会话的
    /// 上下文消息可上百 MB，边读边处理、不整体驻留内存。
    fn each_context_blob(&self, mut handle: impl FnMut(&[u8])) -> AdapterResult<()> {
        use rusqlite::types::ValueRef;
        let mut visit = |row: &rusqlite::Row<'_>| -> rusqlite::Result<()> {
            if let ValueRef::Blob(bytes) | ValueRef::Text(bytes) = row.get_ref(0)? {
                handle(bytes);
            }
            Ok(())
        };
        match self {
            Self::Kv(conn) => {
                let mut stmt = conn.prepare(
                    "SELECT value FROM cursorDiskKV
                     WHERE key >= 'agentKv:blob:' AND key < 'agentKv:blob;'
                       AND substr(CAST(value AS BLOB), 1, 8) = ?1",
                )?;
                let mut rows = stmt.query(rusqlite::params![CONTEXT_PREFIX])?;
                while let Some(row) = rows.next()? {
                    visit(row)?;
                }
            }
            Self::Table(conn) => {
                let mut stmt = conn.prepare(
                    "SELECT data FROM blobs WHERE substr(CAST(data AS BLOB), 1, 8) = ?1",
                )?;
                let mut rows = stmt.query(rusqlite::params![CONTEXT_PREFIX])?;
                while let Some(row) = rows.next()? {
                    visit(row)?;
                }
            }
        }
        Ok(())
    }
}

/// LLM 上下文里的一次工具调用：名字 / 入参来自 `tool-call`，输出来自 `tool-result`。
#[derive(Debug)]
struct ToolCall {
    tool: String,
    args: Value,
    output: Option<String>,
}

/// 按调用 id 索引的工具上下文，外加各模型出现的次数。
#[derive(Debug, Default)]
struct ToolContext {
    calls: HashMap<String, ToolCall>,
    models: HashMap<String, usize>,
}

impl ToolContext {
    /// 扫描库里的全部上下文消息，建调用索引、统计模型名。
    fn load(blobs: &Blobs<'_>) -> AdapterResult<Self> {
        let mut ctx = Self::default();
        blobs.each_context_blob(|data| ctx.absorb(data))?;
        Ok(ctx)
    }

    /// 吸收一条上下文消息；不是合法 JSON 的 blob 直接忽略。
    fn absorb(&mut self, data: &[u8]) {
        let Ok(msg @ Value::Object(_)) = serde_json::from_slice::<Value>(data) else {
            return;
        };
        let Some(Value::Array(parts)) = msg.get("content") else {
            return;
        };
        for part in parts {
            let call_id = part.get("toolCallId").and_then(Value::as_str);
            let tool = || part.get("toolName").and_then(Value::as_str);
            match part.get("type").and_then(Value::as_str) {
                Some("tool-call") => {
                    let (Some(call_id), Some(tool)) = (call_id, tool()) else {
                        continue;
                    };
                    let call = self
                        .calls
                        .entry(call_id.to_string())
                        .or_insert_with(|| ToolCall {
                            tool: String::new(),
                            args: Value::Null,
                            output: None,
                        });
                    // blob 按哈希序扫描，结果可能先于调用到达：调用带来工具名与入参
                    call.tool = tool.to_string();
                    call.args = part.get("args").cloned().unwrap_or(Value::Null);
                }
                Some("tool-result") => {
                    let Some(call_id) = call_id else {
                        continue;
                    };
                    let output = match part.get("result") {
                        Some(Value::String(s)) => Some(s.clone()),
                        Some(other) if !other.is_null() => Some(other.to_string()),
                        _ => None,
                    };
                    let call = self
                        .calls
                        .entry(call_id.to_string())
                        .or_insert_with(|| ToolCall {
                            tool: tool().unwrap_or_default().to_string(),
                            args: Value::Null,
                            output: None,
                        });
                    // 流式写入会留下同一次调用的多个中间版本：保留最长的输出
                    if output.as_ref().is_some_and(|o| {
                        call.output.as_ref().is_none_or(|prev| o.len() > prev.len())
                    }) {
                        call.output = output;
                    }
                }
                _ => {}
            }
            // 模型名在思考分段上，在正文分段上则挂在消息级
            let model = part
                .pointer("/providerOptions/cursor/modelName")
                .or_else(|| msg.pointer("/providerOptions/cursor/modelName"))
                .and_then(Value::as_str)
                .filter(|m| !m.trim().is_empty());
            if let Some(model) = model {
                *self.models.entry(model.to_string()).or_default() += 1;
            }
        }
    }

    /// 出现最多的模型名。
    fn model(&self) -> Option<String> {
        self.models
            .iter()
            .max_by_key(|(_, count)| **count)
            .map(|(model, _)| model.clone())
    }
}

/// 逐轮解码会话内容。
struct Decoder<'a> {
    blobs: &'a Blobs<'a>,
    ctx: &'a ToolContext,
    messages: Vec<RawMessage>,
    events: Vec<RawEvent>,
    /// 最早一条用户消息的创建时间。
    started_at: Option<OffsetDateTime>,
}

impl Decoder<'_> {
    fn run(&mut self, turns: Vec<Vec<u8>>) -> AdapterResult<()> {
        for turn_ref in turns {
            let Some(turn) = self.blobs.get(&turn_ref)? else {
                continue; // 引用悬空：这一轮整体缺失
            };
            let Some(body) = Message::parse(&turn).and_then(|m| m.nested(TURN_BODY)) else {
                continue;
            };
            for (field, value) in body.fields() {
                match (*field, value) {
                    (TURN_USER, FieldValue::Bytes(id)) if is_ref(id) => self.on_user(id)?,
                    (TURN_STEP, FieldValue::Bytes(id)) if is_ref(id) => self.on_step(id)?,
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn on_user(&mut self, id: &[u8]) -> AdapterResult<()> {
        let Some(blob) = self.blobs.get(id)? else {
            return Ok(());
        };
        let Some(user) = Message::parse(&blob) else {
            return Ok(());
        };
        let Some(text) = user
            .text(USER_TEXT)
            .map(str::trim)
            .filter(|t| !t.is_empty())
        else {
            return Ok(());
        };
        let created_at = user.varint(USER_CREATED_AT).and_then(ms_to_ts);
        let source_id = user
            .text(USER_ID)
            .map(String::from)
            .or_else(|| Some(hex(id)));
        if user.has(USER_INJECTED_REASON) {
            self.events.push(RawEvent {
                event_type: EventType::SystemBlock,
                summary: Some(truncate_chars(text, 100)),
                payload_json: Some(json!({ "block": text, "kind": "system_notification" })),
                source_event_id: source_id,
                created_at,
            });
            return Ok(());
        }
        if let Some(at) = created_at {
            self.started_at = Some(self.started_at.map_or(at, |earliest| earliest.min(at)));
        }
        self.messages.push(RawMessage {
            role: Role::User,
            text: Some(text.to_string()),
            content_json: None,
            source_message_id: source_id,
            created_at,
        });
        Ok(())
    }

    fn on_step(&mut self, id: &[u8]) -> AdapterResult<()> {
        let Some(blob) = self.blobs.get(id)? else {
            return Ok(());
        };
        let Some(step) = Message::parse(&blob) else {
            return Ok(());
        };
        // 类型字段恰好一个；一个都没有或同时出现多个都是没见过的形态
        let mut kinds = STEP_KINDS.into_iter().filter(|kind| step.has(*kind));
        let (Some(kind), None) = (kinds.next(), kinds.next()) else {
            return Ok(());
        };
        let Some(inner) = step.nested(kind) else {
            return Ok(());
        };
        match kind {
            STEP_TEXT => {
                self.on_text(&inner, &step, id);
                Ok(())
            }
            STEP_THINKING => self.on_thinking(&inner, id),
            _ => {
                self.on_tool(&inner);
                Ok(())
            }
        }
    }

    fn on_text(&mut self, inner: &Message<'_>, step: &Message<'_>, id: &[u8]) {
        let Some(text) = inner
            .text(TEXT_BODY)
            .map(str::trim)
            .filter(|t| !t.is_empty())
        else {
            return;
        };
        self.messages.push(RawMessage {
            role: Role::Assistant,
            text: Some(text.to_string()),
            content_json: None,
            source_message_id: step
                .text(TEXT_ID)
                .or_else(|| inner.text(TEXT_ID))
                .map(String::from)
                .or_else(|| Some(hex(id))),
            created_at: inner.varint(TEXT_STARTED_AT).and_then(ms_to_ts),
        });
    }

    fn on_thinking(&mut self, inner: &Message<'_>, id: &[u8]) -> AdapterResult<()> {
        // 正文直接内联；过长时存成指向另一个 blob 的引用
        let text = match inner.bytes(THINKING_TEXT) {
            Some(bytes) if is_ref(bytes) => self
                .blobs
                .get(bytes)?
                .and_then(|blob| String::from_utf8(blob).ok()),
            Some(bytes) => std::str::from_utf8(bytes).ok().map(String::from),
            None => None,
        };
        let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
            return Ok(());
        };
        self.events.push(RawEvent {
            event_type: EventType::Thinking,
            summary: Some(truncate_chars(text.trim(), 100)),
            payload_json: Some(json!({ "thinking": text })),
            source_event_id: Some(hex(id)),
            created_at: inner.varint(THINKING_STARTED_AT).and_then(ms_to_ts),
        });
        Ok(())
    }

    fn on_tool(&mut self, inner: &Message<'_>) {
        let call_id = inner.text(TOOL_CALL_ID);
        let payload_field = inner
            .fields()
            .iter()
            .find(|(field, _)| ![TOOL_CALL_ID, TOOL_STARTED_AT, TOOL_COMPLETED_AT].contains(field))
            .map(|(field, _)| *field);
        self.events.push(tool_event(
            call_id.and_then(|id| self.ctx.calls.get(id)),
            payload_field,
            call_id,
            inner.varint(TOOL_STARTED_AT),
            inner.varint(TOOL_COMPLETED_AT),
        ));
    }

    fn into_conversation(
        self,
        session_id: &str,
        title: Option<String>,
    ) -> AdapterResult<RawConversation> {
        if self.messages.is_empty() && self.events.is_empty() {
            return Err(CursorError::Empty(session_id.to_string()));
        }
        let title = title.filter(|t| !t.trim().is_empty()).or_else(|| {
            self.messages
                .iter()
                .find(|m| m.role == Role::User)
                .and_then(|m| m.text.as_deref())
                .map(|t| truncate_chars(t.trim(), 60))
        });
        Ok(RawConversation {
            provider: Provider::Cursor,
            source_conversation_id: session_id.to_string(),
            title,
            model: self.ctx.model(),
            started_at: self.started_at,
            messages: self.messages,
            events: self.events,
            source_parent_id: None,
        })
    }
}

/// 工具调用 step → 事件。名字 / 入参 / 输出优先取上下文消息；上下文里没有这次
/// 调用时，工具名按负载字段号回退、不带入参和输出。
fn tool_event(
    call: Option<&ToolCall>,
    payload_field: Option<u32>,
    call_id: Option<&str>,
    started_ms: Option<u64>,
    completed_ms: Option<u64>,
) -> RawEvent {
    let (tool, input) = match call {
        Some(call) => effective_tool(&call.tool, &call.args),
        None => (
            payload_field.map_or_else(|| "Cursor tool".to_string(), static_tool_name),
            Value::Null,
        ),
    };
    let summary = tool_summary(&tool, &input);
    let mut payload = json!({ "tool": tool, "input": input });
    if let Some(cmd) = input.get("command").and_then(Value::as_str) {
        payload["cmd"] = Value::String(cmd.to_string());
    }
    if let Some(output) = call.and_then(|c| c.output.as_deref()) {
        payload["output"] = Value::String(output.to_string());
    }
    if let (Some(started), Some(completed)) = (started_ms, completed_ms) {
        if let Some(duration) = completed.checked_sub(started) {
            payload["duration_ms"] = Value::from(duration);
        }
    }
    let event_type = match (tool.as_str(), completed_ms.is_some()) {
        ("Shell", true) => EventType::CommandCompleted,
        ("Shell", false) => EventType::CommandStarted,
        ("Read", _) => EventType::FileRead,
        ("Write", _) => EventType::FileCreated,
        ("StrReplace" | "Edit", _) => EventType::FileUpdated,
        (_, true) => EventType::ToolCallCompleted,
        (_, false) => EventType::ToolCallStarted,
    };
    RawEvent {
        event_type,
        summary: Some(summary),
        payload_json: Some(payload),
        source_event_id: call_id.map(String::from),
        created_at: started_ms.and_then(ms_to_ts),
    }
}

/// `CallDynamicTool` 的真实目标是入参里的 `namespace.toolName`，真正的入参是 `arguments`。
fn effective_tool(tool: &str, args: &Value) -> (String, Value) {
    match (
        tool == "CallDynamicTool",
        args.get("namespace").and_then(Value::as_str),
        args.get("toolName").and_then(Value::as_str),
    ) {
        (true, Some(namespace), Some(name)) => (
            format!("{namespace}.{name}"),
            args.get("arguments").cloned().unwrap_or(Value::Null),
        ),
        _ => (tool.to_string(), args.clone()),
    }
}

/// 负载字段号 → 工具名（上下文里对不上时的回退）。字段号是拿真实库的工具 step
/// 与同库上下文消息按 callId 对照标定的。
fn static_tool_name(payload_field: u32) -> String {
    match payload_field {
        1 => "Shell",
        4 => "Glob",
        5 => "Grep",
        8 => "Read",
        12 => "Edit",
        9 | 15 | 42 | 70 | 71 => "CallDynamicTool",
        44 => "GetDynamicTools",
        other => return format!("Cursor tool #{other}"),
    }
    .to_string()
}

/// 工具调用摘要。payload 键名对齐前端读取的键：入参 `input`、命令 `cmd`。
fn tool_summary(tool: &str, input: &Value) -> String {
    let arg = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
    };
    match tool {
        "Shell" => arg("command").map_or_else(
            || generic_call(tool, input),
            |cmd| truncate_chars(cmd.lines().next().unwrap_or_default().trim(), 120),
        ),
        "Read" => file_summary("读取", arg("path")).unwrap_or_else(|| generic_call(tool, input)),
        "Write" => file_summary("写入", arg("path")).unwrap_or_else(|| generic_call(tool, input)),
        "StrReplace" | "Edit" => {
            file_summary("修改", arg("path")).unwrap_or_else(|| generic_call(tool, input))
        }
        _ => generic_call(tool, input),
    }
}

fn file_summary(verb: &str, path: Option<&str>) -> Option<String> {
    path.map(|path| format!("{verb} {}", truncate_chars(path, 80)))
}

/// 「调用 <工具>: <对象>」；入参里没有可当对象的字段时只有工具名。
fn generic_call(tool: &str, input: &Value) -> String {
    const SUBJECT_KEYS: &[&str] = &[
        "query",
        "url",
        "pattern",
        "glob_pattern",
        "skill",
        "toolName",
        "subject",
        "task_id",
    ];
    let subject = SUBJECT_KEYS.iter().find_map(|key| {
        input
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(|s| truncate_chars(s.trim(), 80))
    });
    match subject {
        Some(subject) => format!("调用 {tool}: {subject}"),
        None => format!("调用 {tool}"),
    }
}

/// 是否 CLI / ACP 形态的库（有 `blobs` 表）。
pub(crate) fn is_cli_store(conn: &Connection) -> bool {
    table_exists(conn, "blobs")
}

fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        rusqlite::params![table],
        |r| r.get::<_, i64>(0),
    )
    .is_ok_and(|n| n > 0)
}

/// 是否守护进程会话库：`ItemTable` 里有 `agentHost:sessionManifest`（会话清单，
/// 每个库都有，不随有没有轮次变化）。
pub(crate) fn is_daemon_session(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT 1 FROM ItemTable WHERE key = 'agentHost:sessionManifest' LIMIT 1",
        [],
        |_| Ok(()),
    )
    .is_ok()
}

fn daemon_turns(conn: &Connection) -> AdapterResult<Vec<Vec<u8>>> {
    let mut stmt = conn.prepare(
        "SELECT value FROM cursorDiskKV WHERE key >= 'agentHost:turns:' AND key < 'agentHost:turns;' ORDER BY key",
    )?;
    let turns = stmt
        .query_map([], |r| crate::kv_value_bytes(r, 0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(turns)
}

fn daemon_title(session_dir: &Path) -> Option<String> {
    let meta = std::fs::read_to_string(session_dir.join("meta.json")).ok()?;
    let meta: Value = serde_json::from_str(&meta).ok()?;
    nonblank(meta.get("title").and_then(Value::as_str))
}

/// 解析 IDE 守护进程会话库（`session.sqlite`）里的那条会话。
pub(crate) fn parse_daemon(
    conn: &Connection,
    session_dir: &Path,
    session_id: &str,
) -> AdapterResult<RawConversation> {
    let blobs = Blobs::Kv(conn);
    let ctx = ToolContext::load(&blobs)?;
    let mut decoder = Decoder {
        blobs: &blobs,
        ctx: &ctx,
        messages: Vec::new(),
        events: Vec::new(),
        started_at: None,
    };
    decoder.run(daemon_turns(conn)?)?;
    decoder.into_conversation(session_id, daemon_title(session_dir))
}

/// CLI / ACP 库 `meta` 表 `0` 行里适配器关心的字段。
struct StoreMeta {
    agent_id: String,
    name: String,
    root_hex: String,
}

/// 读 `meta` 的 `0` 行：十六进制编码的 JSON（读不了 / 对不上形态即无法解析）。
fn store_meta(conn: &Connection) -> AdapterResult<StoreMeta> {
    let unreadable =
        |detail: String| CursorError::UnsupportedLayout(format!("store meta: {detail}"));
    let raw: rusqlite::types::Value = conn
        .query_row("SELECT value FROM meta WHERE key = '0'", [], |r| r.get(0))
        .map_err(|e| unreadable(e.to_string()))?;
    let text = match raw {
        rusqlite::types::Value::Text(s) => decode_hex_or_plain(s),
        rusqlite::types::Value::Blob(b) => String::from_utf8_lossy(&b).into_owned(),
        _ => String::new(),
    };
    let meta: Value = serde_json::from_str(&text).map_err(|e| unreadable(e.to_string()))?;
    let field = |key: &str| {
        meta.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
    };
    Ok(StoreMeta {
        agent_id: field("agentId").ok_or_else(|| unreadable("missing agentId".into()))?,
        name: field("name").unwrap_or_default(),
        root_hex: field("latestRootBlobId")
            .ok_or_else(|| unreadable("missing latestRootBlobId".into()))?,
    })
}

/// 库 `meta` 行把 JSON 存成十六进制文本；也接受直接的 JSON。
fn decode_hex_or_plain(s: String) -> String {
    let is_hex = !s.starts_with('{')
        && s.len().is_multiple_of(2)
        && s.bytes().all(|b| b.is_ascii_hexdigit());
    if !is_hex {
        return s;
    }
    hex_bytes(&s)
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or(s)
}

/// 十六进制文本 → 字节；不是合法十六进制或不是偶数长度时返回 None。
fn hex_bytes(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    hex.as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            std::str::from_utf8(pair)
                .ok()
                .and_then(|p| u8::from_str_radix(p, 16).ok())
        })
        .collect()
}

/// root blob 里的轮次引用，按会话内顺序。
fn cli_turns(blobs: &Blobs<'_>, meta: &StoreMeta) -> AdapterResult<Vec<Vec<u8>>> {
    let unsupported = || CursorError::UnsupportedLayout("store root".to_string());
    let root_id = hex_bytes(&meta.root_hex).ok_or_else(unsupported)?;
    let root = blobs.get(&root_id)?.ok_or_else(unsupported)?;
    let root = Message::parse(&root).ok_or_else(unsupported)?;
    Ok(root
        .fields()
        .iter()
        .filter(|(field, _)| *field == ROOT_TURN)
        .filter_map(|(_, value)| match value {
            FieldValue::Bytes(id) if is_ref(id) => Some(id.to_vec()),
            _ => None,
        })
        .collect())
}

/// 解析 CLI / ACP 库（`store.db`）里的那条会话。
pub(crate) fn parse_cli(conn: &Connection, session_id: &str) -> AdapterResult<RawConversation> {
    let blobs = Blobs::Table(conn);
    let meta = store_meta(conn)?;
    if meta.agent_id != session_id {
        return Err(CursorError::NotFound(session_id.to_string()));
    }
    let ctx = ToolContext::load(&blobs)?;
    let mut decoder = Decoder {
        blobs: &blobs,
        ctx: &ctx,
        messages: Vec::new(),
        events: Vec::new(),
        started_at: None,
    };
    decoder.run(cli_turns(&blobs, &meta)?)?;
    decoder.into_conversation(session_id, nonblank(Some(&meta.name)))
}

fn nonblank(text: Option<&str>) -> Option<String> {
    text.filter(|t| !t.trim().is_empty()).map(String::from)
}

/// 会话库目录名（末级）即会话 id。
fn dir_session_id(path: &Path) -> Option<String> {
    path.file_name().and_then(|n| n.to_str()).map(String::from)
}

/// 发现 IDE 守护进程会话：`<home>/.grok/agent-host-daemon/sessions/<会话 id>/`。
/// 源侧已归档的和还没有任何轮次的不进结果；单个库读不了只跳过它自己。
pub(crate) fn discover_daemon(home: &Path) -> Vec<DiscoveredSession> {
    let Ok(entries) = std::fs::read_dir(home.join(DAEMON_SESSIONS)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for dir in entries.flatten().map(|e| e.path()) {
        let db = dir.join("session.sqlite");
        let Some(session_id) = dir_session_id(&dir).filter(|_| db.is_file()) else {
            continue;
        };
        let Ok(meta) = std::fs::read_to_string(dir.join("meta.json")) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<DaemonMeta>(&meta) else {
            continue;
        };
        if meta.is_archived {
            continue;
        }
        let Ok(conn) = crate::open_db(&db) else {
            continue;
        };
        let turns = daemon_turns(&conn).map_or(0, |turns| turns.len());
        if turns == 0 {
            continue;
        }
        let title = nonblank(meta.title.as_deref());
        // 更新时间：meta 记录的与库文件（含 WAL）的修改时间取较晚者
        let updated_at_ms = [meta.updated_at_ms, crate::store_mtime_ms(&db)]
            .into_iter()
            .flatten()
            .max();
        out.push(DiscoveredSession::agent(
            session_id,
            title,
            turns,
            &db,
            updated_at_ms,
            SessionStore::AgentHost,
        ));
    }
    out
}

/// `meta.json` 里适配器关心的字段。
#[derive(serde::Deserialize)]
struct DaemonMeta {
    title: Option<String>,
    #[serde(rename = "updatedAtMs")]
    updated_at_ms: Option<i64>,
    #[serde(rename = "isArchived", default)]
    is_archived: bool,
}

/// 发现 cursor-agent CLI / ACP 会话：`<home>/.cursor/acp-sessions/<id>/store.db` 与
/// `<home>/.cursor/chats/<工作区哈希>/<id>/store.db`。没有任何轮次的库不进结果。
pub(crate) fn discover_cli(home: &Path) -> Vec<DiscoveredSession> {
    let mut out = Vec::new();
    for db in cli_store_paths(home) {
        let Ok(conn) = crate::open_db(&db) else {
            continue;
        };
        let Ok(meta) = store_meta(&conn) else {
            continue;
        };
        let blobs = Blobs::Table(&conn);
        let Ok(turns) = cli_turns(&blobs, &meta) else {
            continue;
        };
        if turns.is_empty() {
            continue;
        }
        // ACP 库旁边的 meta.json 有会话标题；CLI 聊天库只有 store 内的 name
        let title = acp_title(&db).or_else(|| nonblank(Some(&meta.name)));
        let updated_at_ms = crate::store_mtime_ms(&db);
        out.push(DiscoveredSession::agent(
            meta.agent_id,
            title,
            turns.len(),
            &db,
            updated_at_ms,
            SessionStore::AgentCli,
        ));
    }
    out
}

/// 全部 CLI / ACP 会话库路径：`acp-sessions/<id>/store.db` 与 `chats/<工作区哈希>/<id>/store.db`。
fn cli_store_paths(home: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(dirs) = std::fs::read_dir(home.join(ACP_SESSIONS)) {
        paths.extend(dirs.flatten().map(|e| e.path().join("store.db")));
    }
    if let Ok(workspaces) = std::fs::read_dir(home.join(CLI_CHATS)) {
        for workspace in workspaces.flatten().map(|e| e.path()) {
            if let Ok(sessions) = std::fs::read_dir(&workspace) {
                paths.extend(sessions.flatten().map(|e| e.path().join("store.db")));
            }
        }
    }
    paths.into_iter().filter(|p| p.is_file()).collect()
}

/// ACP 库旁边 `meta.json` 的 `title`。
fn acp_title(store_db: &Path) -> Option<String> {
    let meta = std::fs::read_to_string(store_db.with_file_name("meta.json")).ok()?;
    let meta: Value = serde_json::from_str(&meta).ok()?;
    nonblank(meta.get("title").and_then(Value::as_str))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_session;
    use crate::test_support::AgentStore;
    use ch_domain::{EventType, Provider, Role};

    const T0: i64 = 1_797_000_000_000;

    #[allow(clippy::unnecessary_wraps)] // 与被测的 Option<时间> 字段直接比较
    fn ts(ms: i64) -> Option<OffsetDateTime> {
        Some(
            OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
                .expect("unexpected None"),
        )
    }

    /// 贴近真实的一段会话：用户提问 → 思考 → 助手正文 → Shell → Read →（无上下文
    /// 记录的）Grep；随后一轮运行时注入通知 → 助手正文。
    fn sample_store() -> AgentStore {
        let mut store = AgentStore::new("修复登录 bug");
        store.context_tool(
            "call-1",
            "Shell",
            r#"{"command":"cargo test --quiet\nsecond line","description":"跑测试","working_directory":"/Users/me/proj"}"#,
            "Exit code: 0\n\nok",
        );
        store.context_tool(
            "call-2",
            "Read",
            r#"{"path":"/Users/me/proj/src/lib.rs","limit":100}"#,
            "fn main() {}",
        );
        store.context_model("grok-4.7-xhigh-fast");
        store
            .user_turn("  修一下登录 bug ", "msg-1", T0)
            .thinking("先看登录相关代码。", T0 + 10, T0 + 500)
            .assistant("我来看看。", T0 + 500, T0 + 900)
            .tool(1, "call-1", T0 + 1000, T0 + 4000)
            .tool(8, "call-2", T0 + 4000, T0 + 4100)
            .tool(5, "call-3", T0 + 4200, T0 + 4300)
            .finish();
        store
            .injected_turn(
                "<system_notification>任务已完成</system_notification>",
                "msg-2",
                T0 + 60_000,
            )
            .assistant("好的，继续。", T0 + 60_100, T0 + 60_500)
            .finish();
        store
    }

    fn dialog(raw: &RawConversation) -> Vec<(Role, &str)> {
        raw.messages
            .iter()
            .map(|m| (m.role, m.text.as_deref().unwrap_or_default()))
            .collect()
    }

    fn event_types(raw: &RawConversation) -> Vec<EventType> {
        raw.events.iter().map(|e| e.event_type).collect()
    }

    /// 两种存储形态（IDE 守护进程 / CLI·ACP）解码结果必须一致，且符合实测约定。
    fn assert_sample(raw: &RawConversation) {
        assert_eq!(raw.provider, Provider::Cursor);
        assert_eq!(raw.title.as_deref(), Some("修复登录 bug"));
        assert_eq!(raw.model.as_deref(), Some("grok-4.7-xhigh-fast"));
        assert_eq!(raw.started_at, ts(T0), "起始时间 = 首条用户消息的创建时间");
        assert_eq!(
            dialog(raw),
            [
                (Role::User, "修一下登录 bug"),
                (Role::Assistant, "我来看看。"),
                (Role::Assistant, "好的，继续。"),
            ],
            "注入通知不进消息流；正文去首尾空白"
        );
        assert_eq!(raw.messages[0].source_message_id.as_deref(), Some("msg-1"));
        assert_eq!(raw.messages[0].created_at, ts(T0));
        assert_eq!(raw.messages[1].created_at, ts(T0 + 500));

        assert_eq!(
            event_types(raw),
            [
                EventType::Thinking,
                EventType::CommandCompleted,
                EventType::FileRead,
                EventType::ToolCallCompleted,
                EventType::SystemBlock,
            ],
            "事件按 step 顺序"
        );
        let thinking = &raw.events[0];
        assert_eq!(
            thinking
                .payload_json
                .as_ref()
                .and_then(|p| p["thinking"].as_str()),
            Some("先看登录相关代码。")
        );
        assert_eq!(thinking.created_at, ts(T0 + 10));

        let shell = &raw.events[1];
        assert_eq!(shell.summary.as_deref(), Some("cargo test --quiet"));
        assert_eq!(shell.source_event_id.as_deref(), Some("call-1"));
        assert_eq!(shell.created_at, ts(T0 + 1000));
        assert_eq!(
            shell.payload_json.as_ref().map(|p| &p["cmd"]),
            Some(&serde_json::json!("cargo test --quiet\nsecond line"))
        );
        assert_eq!(
            shell.payload_json.as_ref().map(|p| &p["output"]),
            Some(&serde_json::json!("Exit code: 0\n\nok"))
        );
        assert_eq!(
            shell.payload_json.as_ref().map(|p| &p["duration_ms"]),
            Some(&serde_json::json!(3000))
        );

        let read = &raw.events[2];
        assert_eq!(
            read.summary.as_deref(),
            Some("读取 /Users/me/proj/src/lib.rs")
        );
        assert_eq!(
            read.payload_json
                .as_ref()
                .and_then(|p| p.pointer("/input/path")),
            Some(&serde_json::json!("/Users/me/proj/src/lib.rs"))
        );
        assert_eq!(
            read.payload_json.as_ref().map(|p| &p["output"]),
            Some(&serde_json::json!("fn main() {}"))
        );

        // 上下文里没有这次调用：工具名按负载字段号回退（5 = Grep），无入参 / 输出
        let grep = &raw.events[3];
        assert_eq!(grep.summary.as_deref(), Some("调用 Grep"));
        assert_eq!(
            grep.payload_json.as_ref().map(|p| &p["tool"]),
            Some(&serde_json::json!("Grep"))
        );
        assert!(grep
            .payload_json
            .as_ref()
            .is_none_or(|p| p.get("output").is_none()));

        let block = &raw.events[4];
        assert_eq!(
            block.summary.as_deref(),
            Some("<system_notification>任务已完成</system_notification>")
        );
        assert_eq!(
            block.payload_json.as_ref().map(|p| &p["kind"]),
            Some(&serde_json::json!("system_notification"))
        );
        assert_eq!(block.created_at, ts(T0 + 60_000));
    }

    #[test]
    fn daemon_session_decodes_dialog_thinking_and_tools() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let db = sample_store().write_daemon(dir.path(), "sess-1", T0 + 70_000);
        let raw = parse_session(&db, "sess-1").expect("parse failed");
        assert_eq!(raw.source_conversation_id, "sess-1");
        assert_sample(&raw);
    }

    #[test]
    fn cli_store_decodes_from_root() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let db = sample_store().write_cli(dir.path(), "agent-1");
        let raw = parse_session(&db, "agent-1").expect("parse failed");
        assert_eq!(raw.source_conversation_id, "agent-1");
        assert_sample(&raw);
    }

    #[test]
    fn dynamic_tool_call_uses_namespace_and_name() {
        let mut store = AgentStore::new("计划");
        store.context_tool(
            "call-dyn",
            "CallDynamicTool",
            r#"{"arguments":{"todos":[{"id":"a","content":"梳理","status":"in_progress"}]},"namespace":"cursor","toolName":"CreateGoal"}"#,
            r#"{"result":"ok"}"#,
        );
        store
            .user_turn("开始", "m1", T0)
            .tool(9, "call-dyn", T0 + 10, T0 + 20)
            .finish();
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let db = store.write_daemon(dir.path(), "dyn-1", T0 + 100);
        let raw = parse_session(&db, "dyn-1").expect("parse failed");
        assert_eq!(raw.events.len(), 1);
        assert_eq!(raw.events[0].event_type, EventType::ToolCallCompleted);
        assert_eq!(
            raw.events[0].summary.as_deref(),
            Some("调用 cursor.CreateGoal")
        );
        let payload = raw.events[0]
            .payload_json
            .as_ref()
            .expect("unexpected None");
        assert_eq!(payload["tool"], "cursor.CreateGoal");
        assert_eq!(
            payload.pointer("/input/todos/0/content"),
            Some(&serde_json::json!("梳理"))
        );
        assert_eq!(payload["output"], r#"{"result":"ok"}"#);
        // 没有带模型名的上下文消息：model 留空而不是瞎填
        assert!(raw.model.is_none());
    }

    #[test]
    fn tool_call_without_completion_time_is_a_started_event() {
        let mut store = AgentStore::new("进行中");
        store
            .user_turn("开始", "m1", T0)
            .assistant("执行中。", T0 + 10, T0 + 20)
            .tool_started(1, "call-run", T0 + 30)
            .finish();
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let db = store.write_daemon(dir.path(), "run-1", T0 + 100);
        let raw = parse_session(&db, "run-1").expect("parse failed");
        assert_eq!(event_types(&raw), [EventType::CommandStarted]);
        assert_eq!(
            raw.events[0].summary.as_deref(),
            Some("调用 Shell"),
            "无上下文时 Shell 没有命令文本可展示"
        );
        assert!(raw.events[0]
            .payload_json
            .as_ref()
            .is_none_or(|p| p.get("duration_ms").is_none()));
    }

    #[test]
    fn malformed_and_unknown_steps_are_skipped() {
        let mut store = AgentStore::new("脏数据");
        store
            .user_turn("开始", "m1", T0)
            .raw_step(b"\xff\xff\xff garbage".to_vec())
            .raw_step(crate::test_support::bytes_field(7, b"unknown step kind"))
            .thinking("仍然解得出来。", T0 + 10, T0 + 20)
            .finish();
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let db = store.write_daemon(dir.path(), "dirty-1", T0 + 100);
        let raw = parse_session(&db, "dirty-1").expect("parse failed");
        assert_eq!(
            event_types(&raw),
            [EventType::Thinking],
            "损坏 / 未知形态的 step 跳过，不影响其余"
        );
    }

    #[test]
    fn thinking_text_may_be_stored_as_a_reference() {
        let mut store = AgentStore::new("长思考");
        store
            .user_turn("开始", "m1", T0)
            .thinking_by_ref("Summarize for the user. 22 left.", T0 + 10, T0 + 20)
            .finish();
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let db = store.write_daemon(dir.path(), "think-1", T0 + 100);
        let raw = parse_session(&db, "think-1").expect("parse failed");
        assert_eq!(event_types(&raw), [EventType::Thinking]);
        assert_eq!(
            raw.events[0]
                .payload_json
                .as_ref()
                .and_then(|p| p["thinking"].as_str()),
            Some("Summarize for the user. 22 left.")
        );
    }

    #[test]
    fn session_without_turns_is_empty() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let daemon = AgentStore::new("空").write_daemon(dir.path(), "empty-daemon", T0);
        assert!(matches!(
            parse_session(&daemon, "empty-daemon"),
            Err(CursorError::Empty(_))
        ));
        let cli = AgentStore::new("空").write_cli(dir.path(), "empty-cli");
        assert!(matches!(
            parse_session(&cli, "empty-cli"),
            Err(CursorError::Empty(_))
        ));
    }

    /// 回归（真实 IDE 会话发现）：上下文 blob 按哈希序扫描，`tool-result` 可能先于
    /// `tool-call` 入库——后来到达的调用不能丢，入参要补进已有记录。
    #[test]
    fn tool_call_arriving_after_its_result_still_gets_args() {
        let mut store = AgentStore::new("乱序上下文");
        store.context_tool_result("call-late", "Read", "fn main() {}");
        store.context_tool_call(
            "call-late",
            "Read",
            r#"{"path":"/Users/me/proj/src/lib.rs"}"#,
        );
        store
            .user_turn("开始", "m1", T0)
            .tool(8, "call-late", T0 + 10, T0 + 20)
            .finish();
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let db = store.write_daemon(dir.path(), "late-1", T0 + 100);
        let raw = parse_session(&db, "late-1").expect("parse failed");
        assert_eq!(event_types(&raw), [EventType::FileRead]);
        assert_eq!(
            raw.events[0].summary.as_deref(),
            Some("读取 /Users/me/proj/src/lib.rs")
        );
        let payload = raw.events[0]
            .payload_json
            .as_ref()
            .expect("unexpected None");
        assert_eq!(
            payload.pointer("/input/path"),
            Some(&serde_json::json!("/Users/me/proj/src/lib.rs"))
        );
        assert_eq!(payload["output"], "fn main() {}");
    }

    #[test]
    fn session_title_falls_back_to_first_user_message() {
        let mut store = AgentStore::new("");
        store
            .user_turn("这个标题会从首条用户消息回退得到", "m1", T0)
            .finish();
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let db = store.write_daemon(dir.path(), "untitled-1", T0);
        let raw = parse_session(&db, "untitled-1").expect("parse failed");
        assert_eq!(
            raw.title.as_deref(),
            Some("这个标题会从首条用户消息回退得到")
        );
    }
}
