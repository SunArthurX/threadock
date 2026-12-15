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

mod index;

pub use index::{discover_sessions, DiscoveredSession};

use ch_domain::{EventType, Provider, Role};
use ch_normalization::{RawConversation, RawEvent, RawMessage};
use serde_json::Value;
use std::collections::HashMap;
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

/// 纯文件解析：只看转录文件。坏行（崩溃留下的半截行）跳过。
fn parse_file(file_path: &Path) -> AdapterResult<RawConversation> {
    if !file_path.exists() {
        return Err(WorkBuddyError::NotFound(file_path.display().to_string()));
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
    /// 工具事件（按行序）。
    events: Vec<RawEvent>,
    /// 高保真上下文事件（thinking / system_block）：单独收集、最后整体追加，
    /// 让重导时存量事件序号稳定。
    context_events: Vec<RawEvent>,
    /// callId → `events` 下标（结果到达时并入）。
    pending: HashMap<String, usize>,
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
            "function_call" => self.on_call(rec, ts),
            "function_call_result" => self.on_result(rec),
            "ai-title" => {
                // ai-title 行后发覆盖先发
                if let Some(t) = nonblank_str(rec, "aiTitle") {
                    self.file_title = Some(t);
                }
            }
            // session-meta：只在没有 ai-title 行时兜底
            "session-meta" if self.file_title.is_none() => {
                self.file_title = session_title_of(rec)
                    .and_then(Value::as_array)
                    .and_then(|a| a.iter().rev().find_map(|s| nonblank_str(s, "aiTitle")));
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
        let status = rec
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("completed");
        if status != "completed" {
            content.insert("status".into(), Value::String(status.to_string()));
            if let Some(err) = rec.pointer("/providerData/error").filter(|e| !e.is_null()) {
                content.insert("error".into(), err.clone());
            }
        }
        self.messages.push(RawMessage {
            role: Role::Assistant,
            text: Some(text),
            content_json: (!content.is_empty()).then_some(Value::Object(content)),
            source_message_id: line_id(rec),
            created_at: ts,
        });
    }

    /// 思考过程 → `Thinking` 事件（全量保留）。
    fn on_reasoning(&mut self, rec: &Value, ts: Option<OffsetDateTime>) {
        // rawContent 非空数组则用之，否则退回 content（block_texts 内部再取数组）
        let raw = rec
            .get("rawContent")
            .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
            .or_else(|| rec.get("content"));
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
        let status = rec
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("completed");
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
        // 配对完成即出队：同一 callId 再来的结果走「无配对调用」忽略路径（先到者胜），
        // 不然重复结果会二次合并，残留上一次的 status / error 键
        self.pending.remove(&call_id);
    }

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
        let (body_start, close) = tag_span(text, open_at, tag);
        // `close` 是 `</tag>` 的起始偏移；块要含结束标签，游标越过整个结束标签
        let end =
            find_tag_close(text, body_start, tag).map_or(close, |p| p + format!("</{tag}>").len());
        rest.push_str(&text[cursor..open_at]);
        blocks.push(text[open_at..end].to_string());
        cursor = end;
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
    let body = if inners.is_empty() {
        text
    } else {
        joined.as_str()
    };
    body.trim().to_string()
}

/// `<tag …>` 的（正文起始偏移，`</tag>` 的起始偏移）。
/// 起始标签没有对应的结束标签时，第二个偏移是文本末尾。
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
fn find_tag_open<'a>(text: &str, from: usize, tags: &[&'a str]) -> Option<(usize, &'a str)> {
    let mut best: Option<(usize, &str)> = None;
    for tag in tags {
        let pattern = format!("<{tag}");
        let Some(off) = text[from..].find(&pattern).map(|p| from + p) else {
            continue;
        };
        let next = text[off + pattern.len()..].chars().next();
        let is_boundary = matches!(next, None | Some('>' | ' ' | '\t' | '\n' | '\r' | '/'));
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
        body.push('\n');
        body.push_str("[图片: ");
        body.push_str(label);
        body.push(']');
        out.push(serde_json::json!({
            "type": kind,
            "mime": mime,
            "size": meta.get("size"),
            "original_filename": meta.get("original_filename"),
        }));
    }
    out
}

/// `arguments`（JSON 字符串）→ 解析后的值；不是合法 JSON 时原字符串放入。
fn parse_args(v: Option<&Value>) -> Value {
    match v {
        Some(Value::String(s)) => {
            serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.clone()))
        }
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
    rec.get("timestamp")
        .and_then(Value::as_i64)
        .and_then(ms_to_ts)
}

fn ms_to_ts(ms: i64) -> Option<OffsetDateTime> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms.saturating_mul(1_000_000))).ok()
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

#[cfg(test)]
mod tests {
    use super::test_support::{
        AI_TITLE, ASSISTANT, ASSISTANT_INTERRUPTED, BASH_CALL, BASH_RESULT, DEFER_CALL,
        DEFER_RESULT, EDIT_CALL, EDIT_RESULT, ORPHAN_RESULT, READ_CALL, READ_RESULT, TASK_NOTE,
        THINKING, USER_TURN,
    };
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
        assert_eq!(
            raw.messages.len(),
            2,
            "提醒块移出消息流后：用户 + 助手各 1 条"
        );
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
        assert_eq!(
            str_of(raw.events[0].payload_json.as_ref(), "/kind").as_deref(),
            Some("system-reminder")
        );
        assert!(str_of(raw.events[0].payload_json.as_ref(), "/block")
            .unwrap_or_default()
            .starts_with("<system-reminder data-role=\"user-context\">"));
        assert_eq!(
            raw.events[0].source_event_id.as_deref(),
            Some("m1#reminder-0")
        );
        assert_eq!(
            raw.events[1].source_event_id.as_deref(),
            Some("m1#reminder-1")
        );
        assert_eq!(raw.events[2].event_type, EventType::Thinking);
        assert_eq!(
            str_of(raw.events[2].payload_json.as_ref(), "/thinking").as_deref(),
            Some("用户想下载知识库，先看目录。")
        );

        assert_eq!(
            raw.title.as_deref(),
            Some("下载飞书知识库"),
            "ai-title 行是文件侧标题"
        );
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
        assert_eq!(
            raw.messages[0].text.as_deref(),
            Some("直接提问"),
            "没有 user_query 时正文是去掉提醒后的剩余文本"
        );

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
        assert!(!raw.messages[0]
            .text
            .as_deref()
            .unwrap_or_default()
            .contains("blob_path"));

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
        assert_eq!(
            str_of(Some(cj), "/error/message").as_deref(),
            Some("Interrupted by user")
        );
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
            &[
                r#"{"id":"u1","timestamp":1797215312135,"type":"context-usage","contextTokens":40298}"#,
            ],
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

    #[test]
    fn tool_calls_pair_with_results() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let raw = parse_lines(
            dir.path(),
            &[
                USER_TURN,
                THINKING,
                BASH_CALL,
                BASH_RESULT,
                EDIT_CALL,
                EDIT_RESULT,
                ORPHAN_RESULT,
                DEFER_CALL,
                DEFER_RESULT,
                READ_CALL,
                READ_RESULT,
                ASSISTANT,
            ],
        );

        // 事件顺序：4 个工具事件按行序在前，上下文事件（2 个提醒块 + thinking）追加在末尾
        assert_eq!(raw.events.len(), 7);
        assert_eq!(
            raw.events[0].event_type,
            EventType::CommandCompleted,
            "配对后升格 Completed"
        );
        assert_eq!(raw.events[0].summary.as_deref(), Some("git status --short"));
        assert_eq!(raw.events[0].source_event_id.as_deref(), Some("c1"));
        let bash = raw.events[0].payload_json.as_ref();
        assert_eq!(str_of(bash, "/tool").as_deref(), Some("Bash"));
        assert_eq!(str_of(bash, "/cmd").as_deref(), Some("git status --short"));
        assert_eq!(str_of(bash, "/output").as_deref(), Some(" M src/lib.rs"));
        assert_eq!(
            str_of(bash, "/input/description").as_deref(),
            Some("看状态"),
            "入参整体进 input"
        );

        assert_eq!(raw.events[1].event_type, EventType::FileUpdated);
        assert_eq!(
            raw.events[1].summary.as_deref(),
            Some("修改 /Users/me/proj/src/lib.rs")
        );
        assert_eq!(
            str_of(raw.events[1].payload_json.as_ref(), "/output").as_deref(),
            Some("The file has been updated.")
        );

        assert_eq!(
            raw.events[2].event_type,
            EventType::ToolCallCompleted,
            "泛化工具配对后升格 Completed"
        );
        assert_eq!(
            raw.events[2].summary.as_deref(),
            Some("调用 DeferExecuteTool: list_installed_plugins"),
            "摘要取内层工具名"
        );
        let defer = raw.events[2].payload_json.as_ref();
        assert_eq!(
            str_of(defer, "/output").as_deref(),
            Some("cancelled"),
            "数组形态的 output 取各块 text"
        );
        assert_eq!(
            str_of(defer, "/status").as_deref(),
            Some("incomplete"),
            "未完成的结果带状态"
        );
        assert_eq!(
            str_of(defer, "/error/message").as_deref(),
            Some("cancelled by user")
        );

        assert_eq!(raw.events[3].event_type, EventType::FileRead);
        assert_eq!(
            raw.events[3].summary.as_deref(),
            Some("读取 /Users/me/proj/b.rs")
        );
        assert_eq!(raw.events[4].event_type, EventType::SystemBlock);
        assert_eq!(raw.events[5].event_type, EventType::SystemBlock);
        assert_eq!(raw.events[6].event_type, EventType::Thinking);

        // 孤立结果（没有配对的调用）忽略
        assert!(raw
            .events
            .iter()
            .all(|e| str_of(e.payload_json.as_ref(), "/output").as_deref() != Some("?")));
    }

    /// 同一 callId 的重复结果只并入第一次（先到者胜）；不产生额外事件，也不残留旧键。
    #[test]
    fn duplicate_result_for_same_call_id_is_ignored() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let call = r#"{"id":"c1","timestamp":1797215284713,"type":"function_call","callId":"call_dup","name":"Bash","arguments":"{\"command\":\"dup\"}","sessionId":"wb-1"}"#;
        let first = r#"{"id":"x1","timestamp":1797215284802,"type":"function_call_result","name":"Bash","callId":"call_dup","status":"completed","output":{"type":"text","text":"A"},"sessionId":"wb-1"}"#;
        let second = r#"{"id":"x2","timestamp":1797215284803,"type":"function_call_result","name":"Bash","callId":"call_dup","status":"completed","output":{"type":"text","text":"B"},"sessionId":"wb-1"}"#;
        let raw = parse_lines(dir.path(), &[USER_TURN, call, first, second, ASSISTANT]);

        // 1 个工具事件 + 2 个提醒块；重复结果不产生额外事件
        assert_eq!(raw.events.len(), 3);
        let bash = &raw.events[0];
        assert_eq!(bash.event_type, EventType::CommandCompleted);
        assert_eq!(
            str_of(bash.payload_json.as_ref(), "/output").as_deref(),
            Some("A"),
            "重复结果忽略，先到者胜"
        );
        assert_eq!(
            str_of(bash.payload_json.as_ref(), "/cmd").as_deref(),
            Some("dup"),
            "其余 payload 键不受重复结果影响"
        );
        assert!(
            bash.payload_json
                .as_ref()
                .is_some_and(|p| p.get("status").is_none()),
            "重复结果不应留下 status 残键"
        );
    }

    #[test]
    fn generic_tool_summary_and_unpaired_calls() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let no_subject = r#"{"id":"c9","timestamp":1797215286000,"type":"function_call","callId":"call_w","name":"widget_guidelines","arguments":"{\"modules\":[\"charts\"]}","sessionId":"wb-1"}"#;
        let empty_bash = r#"{"id":"c8","timestamp":1797215286100,"type":"function_call","callId":"call_empty","name":"Bash","arguments":"{\"command\":\"\"}","sessionId":"wb-1"}"#;
        let unparsable_args = r#"{"id":"c7","timestamp":1797215286200,"type":"function_call","callId":"call_r","name":"Read","arguments":"not json","sessionId":"wb-1"}"#;
        let raw = parse_lines(
            dir.path(),
            &[
                USER_TURN,
                no_subject,
                empty_bash,
                unparsable_args,
                ASSISTANT,
            ],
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
            raw.events[2]
                .payload_json
                .as_ref()
                .and_then(|p| p.get("input")),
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

    /// 提醒标签之二：automation_system_reminder 同样剥出为 SystemBlock 事件。
    #[test]
    fn automation_system_reminder_is_stripped_as_system_block() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let line = r#"{"id":"m1","timestamp":1797215279838,"type":"message","role":"user","content":[{"type":"input_text","text":"<automation_system_reminder>\n定时任务到点了\n</automation_system_reminder><user_query>继续刚才的事</user_query>"}],"sessionId":"wb-1"}"#;
        let raw = parse_lines(dir.path(), &[line, ASSISTANT]);

        // 块从正文剥出，提问保留
        assert_eq!(raw.messages[0].text.as_deref(), Some("继续刚才的事"));
        assert_eq!(raw.events.len(), 1);
        assert_eq!(raw.events[0].event_type, EventType::SystemBlock);
        assert_eq!(
            str_of(raw.events[0].payload_json.as_ref(), "/kind").as_deref(),
            Some("system-reminder")
        );
        assert!(
            str_of(raw.events[0].payload_json.as_ref(), "/block")
                .unwrap_or_default()
                .starts_with("<automation_system_reminder>"),
            "块原文保留（含标签）"
        );
    }

    /// 文件内的 ai-title 行：后发覆盖先发。
    #[test]
    fn later_ai_title_overrides_earlier() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let first = r#"{"id":"t1","timestamp":1797215280408,"type":"ai-title","aiTitle":"旧标题","sessionId":"wb-1"}"#;
        let second = r#"{"id":"t2","timestamp":1797215281408,"type":"ai-title","aiTitle":"新标题","sessionId":"wb-1"}"#;
        let raw = parse_lines(dir.path(), &[USER_TURN, first, second, ASSISTANT]);
        assert_eq!(
            raw.title.as_deref(),
            Some("新标题"),
            "后发的 ai-title 覆盖先发的"
        );
    }
}
