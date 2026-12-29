//! Cursor Adapter，对应 plan §10.5「Cursor」。
//!
//! ## 数据源
//!
//! Cursor 本地有三处会话存储，形态随版本更迭：
//!
//! 1. **旧版 IDE 会话**——VS Code 风格的 `SQLite` 库
//!    `~/Library/Application Support/Cursor/User/globalStorage/state.vscdb`，
//!    表 `cursorDiskKV(key TEXT PRIMARY KEY, value BLOB)`（2026-12 之前的会话
//!    仍在这里）。`value` 的实际存储类型随 Cursor 版本漂移：旧版 BLOB、新版 TEXT
//!    （JSON 字符串）——读取统一走 [`kv_value_bytes`] 兼容两种形态。
//!
//!    关键 key 体系：
//!    - `composerData:<conversationId>` → 对话索引 JSON，含字段 `composerId`、
//!      `fullConversationHeadersOnly[]`（每个 bubble 有 `bubbleId`、
//!      `type`（1=用户 / 2=助手）、`grouping`）；2026-10-28 起会话头改为分块存到
//!      `composerConvHeaders:<conversationId>:<块号>`，这里只剩 `headerLog` 计数
//!    - `bubbleId:<conversationId>:<bubbleId>` → 单条消息 JSON，含
//!      `text`（正文）、`createdAt`（ISO 8601）、`type`
//!    - `composerHeaders` 表（`composerId` 主键 + `value` 列存会话头 JSON，含 LLM
//!      生成的会话 `name`）——标题优先取该表，表不存在时回退
//!
//! 2. **Cursor 3.x 的 IDE 会话**——agent-host 守护进程的
//!    `~/.grok/agent-host-daemon/sessions/<会话 id>/session.sqlite`，见 [`agent`]
//! 3. **cursor-agent CLI / ACP 会话**——`~/.cursor/acp-sessions/*/store.db` 与
//!    `~/.cursor/chats/*/*/store.db`，见 [`agent`]
//!
//! 后两类是按内容寻址的 protobuf blob，官方没有公开 schema；字段语义来自 2026-12
//! 对真实库的实测，解码对单个损坏 / 不认识的 blob 只跳过不中断。
//!
//! ## 能力
//!
//! - [`discover_sessions`]：列出 `state.vscdb` 里的会话
//! - [`discover_all`]：列出本机三处存储的全部会话（同一会话以旧版库为准）
//! - [`parse_session`]：按发现结果给的存储文件解析单条会话

/// 新版 Cursor Agent 会话库的测试夹具；`test-support` feature 让应用层测试也能用（夹具单源）。
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

mod agent;
mod proto;

use ch_domain::{EventType, Provider, Role};
use ch_normalization::{RawConversation, RawEvent, RawMessage};
use rusqlite::Connection;
use std::path::Path;
use thiserror::Error;

pub type AdapterResult<T> = std::result::Result<T, CursorError>;

#[derive(Debug, Error)]
pub enum CursorError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("conversation not found: {0}")]
    NotFound(String),

    #[error("conversation {0} has no messages")]
    Empty(String),

    #[error("unsupported Cursor agent store layout: {0}")]
    UnsupportedLayout(String),
}

pub const ADAPTER_ID: &str = "cursor";
pub const PROVIDER: Provider = Provider::Cursor;

/// 会话所在的存储。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStore {
    /// 旧版 `state.vscdb` 里的 IDE 会话（bubble JSON）。
    Legacy,
    /// Cursor 3.x 的 IDE 会话：agent-host 守护进程的 `session.sqlite`。
    AgentHost,
    /// cursor-agent CLI / ACP 会话：`store.db`。
    AgentCli,
}

/// 发现的 Cursor 会话。
#[derive(Debug, Clone)]
pub struct DiscoveredSession {
    pub session_id: String,
    /// 面板显示标题；源侧没有会话名时是占位串。
    pub title: String,
    /// 旧版会话：bubble 数；Agent 会话：轮数。
    pub message_count: usize,
    /// 首条消息时间（ISO 字符串）。
    pub created_at: Option<String>,
    /// 会话所在的存储文件，原样传给 [`parse_session`]。
    pub file_path: String,
    /// 源侧更新时间（Unix 毫秒）；旧版 `state.vscdb` 会话源侧不提供 → None。
    pub updated_at_ms: Option<i64>,
    /// 源侧真实标题（「源侧改名」同步用）；占位标题不算。
    pub source_title: Option<String>,
    pub store: SessionStore,
}

impl DiscoveredSession {
    /// Agent 会话（守护进程 / CLI·ACP 库）：`message_count` 是轮数。
    fn agent(
        session_id: String,
        source_title: Option<String>,
        turns: usize,
        db: &Path,
        updated_at_ms: Option<i64>,
        store: SessionStore,
    ) -> Self {
        let title = source_title
            .clone()
            .unwrap_or_else(|| format!("Cursor 会话 ({turns} 轮对话)"));
        Self {
            session_id,
            title,
            message_count: turns,
            created_at: None,
            file_path: db.to_string_lossy().into_owned(),
            updated_at_ms,
            source_title,
            store,
        }
    }
}

/// 只读打开 Cursor 的库（plan §10.1：只读快照原则）。Cursor 运行期间库在持续
/// 写入：等锁 2 秒，等不到就报错，由调用方跳过这一轮。
fn open_db(db_path: impl AsRef<Path>) -> AdapterResult<Connection> {
    let conn = ch_adapter_sdk::open_readonly(db_path)?;
    let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
    Ok(conn)
}

/// 库文件的修改时间（Unix 毫秒）；WAL 模式下最新的写入可能还在 `-wal` 里，
/// 取两者较晚者。
fn store_mtime_ms(db: &Path) -> Option<i64> {
    let mtime = |path: &Path| {
        path.metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
    };
    let mut wal = db.as_os_str().to_os_string();
    wal.push("-wal");
    mtime(db).max(mtime(Path::new(&wal)))
}

/// `cursorDiskKV.value` 兼容读：新版 Cursor 把 JSON 以 **TEXT** 存储（真实库
/// 实测 composerData/bubbleId 全为 text），旧版为 BLOB——SQLite 列无强类型，
/// 统一转字节，两种形态都能解析（Null/数字等异常形态回空串，由调用方
/// 的 JSON 解析兜底跳过）。
fn kv_value_bytes(r: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<Vec<u8>> {
    match r.get::<_, rusqlite::types::Value>(idx)? {
        rusqlite::types::Value::Text(s) => Ok(s.into_bytes()),
        rusqlite::types::Value::Blob(b) => Ok(b),
        rusqlite::types::Value::Null => Ok(Vec::new()),
        rusqlite::types::Value::Integer(i) => Ok(i.to_string().into_bytes()),
        rusqlite::types::Value::Real(f) => Ok(f.to_string().into_bytes()),
    }
}

/// 新版 Cursor 的 `composerHeaders` 表：composerId → 会话头 JSON 里的
/// LLM 生成会话名（`name`）。表不存在（旧版库）返回空 Map，调用方回退。
fn composer_names(conn: &Connection) -> AdapterResult<std::collections::HashMap<String, String>> {
    let mut names = std::collections::HashMap::new();
    let has_table: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='composerHeaders'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .is_ok_and(|n| n > 0);
    if !has_table {
        return Ok(names);
    }
    let mut stmt = conn.prepare("SELECT composerId, value FROM composerHeaders")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, kv_value_bytes(r, 1)?)))?;
    for row in rows {
        let (composer_id, value) = row?;
        let Ok(obj) = serde_json::from_slice::<serde_json::Value>(&value) else {
            continue;
        };
        if let Some(name) = obj.get("name").and_then(|v| v.as_str()) {
            if !name.trim().is_empty() {
                names.insert(composer_id, name.trim().to_string());
            }
        }
    }
    Ok(names)
}

/// 列出 Cursor 所有会话（按首条消息时间降序，无时间的排最后）。
pub fn discover_sessions(db_path: impl AsRef<Path>) -> AdapterResult<Vec<DiscoveredSession>> {
    let conn = open_db(&db_path)?;
    // 取所有 composerData:<id> key
    let mut stmt = conn.prepare(
        "SELECT key, value FROM cursorDiskKV WHERE key LIKE 'composerData:%' AND key != 'composerData:empty-state-draft'",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, kv_value_bytes(r, 1)?)))?;

    let mut sessions = Vec::new();
    let names = composer_names(&conn)?;
    for row in rows {
        let (key, value) = row?;
        let session_id = key
            .strip_prefix("composerData:")
            .unwrap_or(&key)
            .to_string();
        let obj: serde_json::Value = serde_json::from_slice(&value).unwrap_or_default();
        let bubble_count = header_count(&obj);

        // 标题：composerHeaders 表的 LLM 会话名是源侧真实标题；没有时用占位
        // （占位不参与「源侧改名」同步）。首条用户消息文本多数 composerData 不含，
        // 由 parse 兜底。
        let source_title = names.get(&session_id).cloned();
        let title = source_title
            .clone()
            .unwrap_or_else(|| format!("Cursor 会话 ({bubble_count} 条消息)"));
        sessions.push(DiscoveredSession {
            session_id,
            title,
            message_count: bubble_count,
            created_at: None,
            file_path: db_path.as_ref().to_string_lossy().into_owned(),
            // state.vscdb 不提供源侧更新时间
            updated_at_ms: None,
            source_title,
            store: SessionStore::Legacy,
        });
    }
    // 按消息数降序（粗排，没有时间信息）
    sessions.sort_by_key(|s| std::cmp::Reverse(s.message_count));
    Ok(sessions)
}

/// 列出本机全部 Cursor 会话：旧版 `state.vscdb` + agent-host 守护进程会话 +
/// cursor-agent CLI / ACP 会话。
///
/// 按源侧更新时间降序，没有时间信息的旧版会话排在后面（保持按消息数降序）。
/// Cursor 升级时把旧版会话复制进了守护进程库：同一条会话两处都有时以旧版库
/// 为准（当时的完整记录），只出一次。单个库读不了只跳过它自己，不让整次发现失败。
pub fn discover_all(home: impl AsRef<Path>) -> Vec<DiscoveredSession> {
    let home = home.as_ref();
    let mut sessions = Vec::new();
    let legacy_db = ch_domain::config::cursor_db_path(home);
    if legacy_db.exists() {
        match discover_sessions(&legacy_db) {
            Ok(legacy) => sessions.extend(legacy),
            Err(e) => tracing::warn!(error = %e, "Cursor state.vscdb 读取失败，跳过"),
        }
    }
    // 旧版库里的会话只要解析得出内容就不再用守护进程库里的副本
    let daemon = agent::discover_daemon(home);
    let covered: std::collections::HashSet<String> = sessions
        .iter()
        .filter(|s| s.message_count > 0)
        .map(|s| s.session_id.clone())
        .collect();
    for session in daemon {
        if covered.contains(&session.session_id) {
            continue;
        }
        // 旧版库里只剩空壳（源侧清理过）时让位给守护进程库里的副本
        sessions.retain(|legacy| legacy.session_id != session.session_id);
        sessions.push(session);
    }
    sessions.extend(agent::discover_cli(home));
    sessions.sort_by(|a, b| {
        b.updated_at_ms
            .unwrap_or(0)
            .cmp(&a.updated_at_ms.unwrap_or(0))
            .then_with(|| b.message_count.cmp(&a.message_count))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    sessions
}

/// 本机是否有 Cursor 的会话数据：旧版 `state.vscdb` 或任一 Agent 会话目录存在。
/// 没有时发现必然为空，调用方据此决定要不要把 Cursor 列为一个来源。
pub fn has_local_data(home: impl AsRef<Path>) -> bool {
    let home = home.as_ref();
    ch_domain::config::cursor_db_path(home).exists()
        || [
            agent::DAEMON_SESSIONS,
            agent::ACP_SESSIONS,
            agent::CLI_CHATS,
        ]
        .iter()
        .any(|dir| home.join(dir).is_dir())
}

/// composer 的 bubble 数：内联 `fullConversationHeadersOnly` 优先，为空时取
/// `headerLog.count`（分块形态，见 [`conversation_headers`]）。
fn header_count(composer: &serde_json::Value) -> usize {
    let inline = composer
        .get("fullConversationHeadersOnly")
        .and_then(serde_json::Value::as_array);
    if let Some(headers) = inline.filter(|h| !h.is_empty()) {
        return headers.len();
    }
    composer
        .pointer("/headerLog/count")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as usize
}

/// composer 的会话头（保持会话内的先后顺序）。
///
/// 旧版 Cursor 把会话头整体内联在 `composerData.fullConversationHeadersOnly`；
/// 2026-10-28 起改为按 `headerLog.chunkSize` 条一块分存到
/// `composerConvHeaders:<会话>:<六位块号>`，`composerData` 里只剩 `headerLog`
/// 计数。分块按块号升序拼接；遇到缺失的块即止（撞上写入中途的快照时返回
/// 已读到的部分，不把后半段错位拼上来）。
fn conversation_headers(
    conn: &Connection,
    conversation_id: &str,
    composer: &serde_json::Value,
) -> Vec<serde_json::Value> {
    if let Some(headers) = composer
        .get("fullConversationHeadersOnly")
        .and_then(serde_json::Value::as_array)
        .filter(|h| !h.is_empty())
    {
        return headers.clone();
    }
    let chunk_count = composer
        .pointer("/headerLog/chunkCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let mut headers = Vec::new();
    for chunk in 0..chunk_count {
        let key = format!("composerConvHeaders:{conversation_id}:{chunk:06}");
        let value = conn.query_row(
            "SELECT value FROM cursorDiskKV WHERE key = ?1",
            rusqlite::params![&key],
            |r| kv_value_bytes(r, 0),
        );
        let Ok(part) = value else {
            break;
        };
        match serde_json::from_slice::<Vec<serde_json::Value>>(&part) {
            Ok(mut part) => headers.append(&mut part),
            Err(_) => break,
        }
    }
    headers
}

/// 解析单条 Cursor 会话。`db_path` 是发现结果给出的存储文件（见
/// [`DiscoveredSession::file_path`]）：旧版 `state.vscdb` 按 bubble JSON 解析，
/// 新版 Agent 会话库按 [`agent`] 的约定解码。
pub fn parse_session(
    db_path: impl AsRef<Path>,
    conversation_id: &str,
) -> AdapterResult<RawConversation> {
    let db_path = db_path.as_ref();
    let conn = open_db(db_path)?;
    let has_composer = conn
        .query_row(
            "SELECT 1 FROM cursorDiskKV WHERE key = ?1",
            rusqlite::params![format!("composerData:{conversation_id}")],
            |_| Ok(()),
        )
        .is_ok();
    if has_composer {
        return parse_legacy(&conn, conversation_id);
    }
    if agent::is_cli_store(&conn) {
        return agent::parse_cli(&conn, conversation_id);
    }
    if agent::is_daemon_session(&conn) {
        let session_dir = db_path.parent().unwrap_or(Path::new(""));
        if session_dir.file_name().and_then(|n| n.to_str()) != Some(conversation_id) {
            return Err(CursorError::NotFound(conversation_id.to_string()));
        }
        return agent::parse_daemon(&conn, session_dir, conversation_id);
    }
    parse_legacy(&conn, conversation_id)
}

/// 旧版 `state.vscdb` 会话：读取它的所有 bubble，提取文本与工具事件。
#[allow(clippy::too_many_lines)] // 解析主函数：JSON 展开与领域装配一体
fn parse_legacy(conn: &Connection, conversation_id: &str) -> AdapterResult<RawConversation> {
    // 1. 读 composerData 拿 bubble 列表
    let composer_key = format!("composerData:{conversation_id}");
    let value: Vec<u8> = conn
        .query_row(
            "SELECT value FROM cursorDiskKV WHERE key = ?1",
            rusqlite::params![&composer_key],
            |r| kv_value_bytes(r, 0),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => {
                CursorError::NotFound(conversation_id.to_string())
            }
            other => other.into(),
        })?;
    let composer: serde_json::Value = serde_json::from_slice(&value)?;
    let headers = conversation_headers(conn, conversation_id, &composer);

    if headers.is_empty() {
        return Err(CursorError::Empty(conversation_id.to_string()));
    }

    // 2. 逐个 bubble 读内容
    let mut messages = Vec::new();
    let mut events = Vec::new();
    // 注入气泡单独收集、最后追加在工具事件之后（重导时存量事件序号稳定）
    let mut blocks = Vec::new();
    let mut started_at: Option<time::OffsetDateTime> = None;

    for h in &headers {
        let bubble_id = h.get("bubbleId").and_then(|v| v.as_str()).unwrap_or("");
        if bubble_id.is_empty() {
            continue;
        }
        let type_num = h
            .get("type")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        let bubble_key = format!("bubbleId:{conversation_id}:{bubble_id}");

        let bubble_value: Vec<u8> = match conn.query_row(
            "SELECT value FROM cursorDiskKV WHERE key = ?1",
            rusqlite::params![&bubble_key],
            |r| kv_value_bytes(r, 0),
        ) {
            Ok(v) => v,
            Err(rusqlite::Error::QueryReturnedNoRows) => continue,
            Err(e) => return Err(e.into()),
        };
        let bubble: serde_json::Value = serde_json::from_slice(&bubble_value).unwrap_or_default();

        // 时间
        let created_at = bubble
            .get("createdAt")
            .and_then(|v| v.as_str())
            .and_then(parse_iso);

        // 文本
        let text = bubble.get("text").and_then(|v| v.as_str()).unwrap_or("");
        let grouping = h.get("grouping");

        // role: type 1 = user, 2 = assistant
        let role = if type_num == 1 {
            Role::User
        } else {
            Role::Assistant
        };

        // 只在 hasText / isShortPlainText 时把文本当作正文，避免纯 thinking / tool 噪声
        let has_text = grouping
            .and_then(|g| g.get("hasText"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let is_plain = grouping
            .and_then(|g| g.get("isShortPlainText"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);

        if !text.is_empty() && (has_text || is_plain || type_num == 1) {
            if is_simulated(grouping) || is_simulated(Some(&bubble)) {
                // 后台任务完成通知等运行时注入的「用户」气泡：不是用户输入
                blocks.push(system_block(text, bubble_id, created_at));
            } else {
                if let Some(at) = created_at {
                    // 分块会话头以追加序存放，注入气泡可能排在最前：取最早的消息时间
                    started_at = Some(started_at.map_or(at, |earliest| earliest.min(at)));
                }
                messages.push(RawMessage {
                    role,
                    text: Some(text.to_string()),
                    content_json: None,
                    source_message_id: Some(bubble_id.to_string()),
                    created_at,
                });
            }
        }

        // 工具调用 → 事件
        let cap_type = grouping
            .and_then(|g| g.get("capabilityType"))
            .and_then(serde_json::Value::as_i64);
        if let Some(ct) = cap_type {
            if ct == 15 {
                // toolFormerTool
                let tool = grouping
                    .and_then(|g| g.get("toolFormerTool"))
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(0);
                events.push(RawEvent {
                    event_type: EventType::ToolCallStarted,
                    summary: Some(format!("Cursor tool #{tool}")),
                    payload_json: Some(bubble.clone()),
                    source_event_id: Some(bubble_id.to_string()),
                    created_at,
                });
            }
        }
    }

    if messages.is_empty() && events.is_empty() {
        return Err(CursorError::Empty(conversation_id.to_string()));
    }

    // 标题：新版 composerHeaders 表的 LLM 会话名（源侧真实标题）优先，
    // 回退首条用户消息前 60 字
    let fallback_title = messages
        .iter()
        .find(|m| m.role == Role::User)
        .and_then(|m| m.text.as_deref())
        .map(|t| {
            let t = t.trim();
            if t.chars().count() <= 60 {
                t.to_string()
            } else {
                t.chars().take(60).collect::<String>() + "…"
            }
        });
    let title = composer_names(conn)?
        .get(conversation_id)
        .cloned()
        .or(fallback_title);

    events.append(&mut blocks);
    Ok(RawConversation {
        provider: PROVIDER,
        source_conversation_id: conversation_id.to_string(),
        title,
        model: Some("cursor".into()),
        started_at,
        messages,
        events,
        source_parent_id: None,
    })
}

/// 是否运行时注入的气泡（`isSimulatedMsg`，会话头 grouping 与 bubble 本体都可能带）。
fn is_simulated(v: Option<&serde_json::Value>) -> bool {
    v.and_then(|v| v.get("isSimulatedMsg"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// 注入气泡原文 → `SystemBlock` 事件。
fn system_block(text: &str, bubble_id: &str, created_at: Option<time::OffsetDateTime>) -> RawEvent {
    RawEvent {
        event_type: EventType::SystemBlock,
        summary: Some(truncate_chars(text.trim(), 100)),
        payload_json: Some(serde_json::json!({ "block": text, "kind": "system_notification" })),
        source_event_id: Some(bubble_id.to_string()),
        created_at,
    }
}

/// 按字符截断，超长加省略号。
fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max).collect();
        format!("{cut}…")
    }
}

/// 解析 ISO 8601 时间戳（如 `2026-04-28T08:41:38.027Z`）。
fn parse_iso(s: &str) -> Option<time::OffsetDateTime> {
    time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use std::path::PathBuf;

    /// 构造一个模拟的 Cursor state.vscdb。
    fn make_test_db(dir: &Path) -> std::path::PathBuf {
        let db = dir.join("state.vscdb");
        let conn = Connection::open(&db).expect("database connection failed");
        conn.execute_batch("CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB);")
            .expect("unexpected None");

        // 一个 composerData + 2 个 bubble（用户 + 助手）
        let composer = serde_json::json!({
            "composerId": "conv1",
            "fullConversationHeadersOnly": [
                {"bubbleId": "b1", "type": 1, "grouping": {"hasText": true}},
                {"bubbleId": "b2", "type": 2, "grouping": {"hasText": true, "isShortPlainText": true}}
            ]
        });
        conn.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES ('composerData:conv1', ?1)",
            rusqlite::params![serde_json::to_vec(&composer).expect("unexpected None")],
        )
        .expect("unexpected None");

        let b1 = serde_json::json!({
            "bubbleId": "b1",
            "type": 1,
            "text": "帮我写个函数",
            "createdAt": "2026-04-28T08:41:38.027Z"
        });
        conn.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES ('bubbleId:conv1:b1', ?1)",
            rusqlite::params![serde_json::to_vec(&b1).expect("unexpected None")],
        )
        .expect("unexpected None");

        let b2 = serde_json::json!({
            "bubbleId": "b2",
            "type": 2,
            "text": "好的，这是函数实现：fn foo() {}",
            "createdAt": "2026-04-28T08:41:40.000Z"
        });
        conn.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES ('bubbleId:conv1:b2', ?1)",
            rusqlite::params![serde_json::to_vec(&b2).expect("unexpected None")],
        )
        .expect("unexpected None");
        drop(conn);
        db
    }

    #[test]
    fn discover_finds_composer() {
        let dir = tempfile::TempDir::new().expect("tempdir creation failed");
        let db = make_test_db(dir.path());
        let sessions = discover_sessions(&db).expect("unexpected None");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, "conv1");
        assert_eq!(sessions[0].message_count, 2);
    }

    #[test]
    fn parse_extracts_messages_and_time() {
        let dir = tempfile::TempDir::new().expect("tempdir creation failed");
        let db = make_test_db(dir.path());
        let raw = parse_session(&db, "conv1").expect("parse failed");
        assert_eq!(raw.provider, Provider::Cursor);
        assert_eq!(raw.messages.len(), 2);
        assert_eq!(raw.messages[0].role, Role::User);
        assert!(raw.messages[0]
            .text
            .as_deref()
            .expect("unexpected None")
            .contains("帮我写个函数"));
        assert_eq!(raw.messages[1].role, Role::Assistant);
        assert!(raw.started_at.is_some());
        // 标题取自首条用户消息
        assert_eq!(raw.title.as_deref(), Some("帮我写个函数"));
    }

    #[test]
    fn not_found_errors() {
        let dir = tempfile::TempDir::new().expect("tempdir creation failed");
        let db = make_test_db(dir.path());
        assert!(matches!(
            parse_session(&db, "nope"),
            Err(CursorError::NotFound(_))
        ));
    }

    /// 回归（2026-10 真实库发现）：新版 Cursor 的 cursorDiskKV.value 以
    /// TEXT（JSON 字符串）存储而非 BLOB——旧读取按 Vec<u8> 强转在第一行
    /// 就报 "Invalid column type Text"，发现/解析全挂。
    #[test]
    fn text_stored_values_are_supported() {
        let dir = tempfile::TempDir::new().expect("tempdir creation failed");
        let db = dir.path().join("state.vscdb");
        let conn = Connection::open(&db).expect("database connection failed");
        conn.execute_batch("CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB);")
            .expect("unexpected None");
        let composer = serde_json::json!({
            "composerId": "t1",
            "fullConversationHeadersOnly": [
                {"bubbleId": "tb1", "type": 1, "grouping": {"hasText": true}}
            ]
        });
        // String 绑定 → SQLite 存为 TEXT（新版形态）
        conn.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES ('composerData:t1', CAST(?1 AS TEXT))",
            rusqlite::params![serde_json::to_string(&composer).expect("unexpected None")],
        )
        .expect("unexpected None");
        let bubble = serde_json::json!({
            "bubbleId": "tb1",
            "type": 1,
            "text": "TEXT 形态的会话",
            "createdAt": "2026-10-12T08:00:00.000Z"
        });
        conn.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES ('bubbleId:t1:tb1', CAST(?1 AS TEXT))",
            rusqlite::params![serde_json::to_string(&bubble).expect("unexpected None")],
        )
        .expect("unexpected None");
        drop(conn);

        let sessions = discover_sessions(&db).expect("discover failed on TEXT-stored values");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, "t1");
        let raw = parse_session(&db, "t1").expect("parse failed on TEXT-stored values");
        assert_eq!(raw.title.as_deref(), Some("TEXT 形态的会话"));
    }

    /// 分块会话头形态的库（2026-10-28 起的 Cursor 形态），夹具见 `test_support`。
    fn make_chunked_db(dir: &Path) -> std::path::PathBuf {
        test_support::write_legacy_state(
            dir,
            &[test_support::LegacySession::new("chunked-1", "分块会话")
                .say("第一问", "2026-10-28T08:35:11.161Z")
                .say("第一答", "2026-10-28T08:35:13.621Z")
                .say("第二问", "2026-10-28T09:40:00.000Z")],
            2,
        )
    }

    /// 回归（2026-12 真实库发现）：2026-10-28 起 Cursor 把会话头搬出
    /// `fullConversationHeadersOnly`，改为 `composerConvHeaders` 分块存放，
    /// `composerData` 里只留 `headerLog` 计数——旧读取把这类会话当成空的，
    /// 发现列表计 0 条、解析报 Empty，10/28 之后的 IDE 会话全部静默丢失。
    #[test]
    fn chunked_headers_are_discovered_and_parsed() {
        let dir = tempfile::TempDir::new().expect("tempdir creation failed");
        let db = make_chunked_db(dir.path());

        let sessions = discover_sessions(&db).expect("discover failed");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, "chunked-1");
        assert_eq!(
            sessions[0].message_count, 3,
            "分块会话头按 headerLog.count 计数"
        );
        assert_eq!(sessions[0].title, "分块会话");

        let raw = parse_session(&db, "chunked-1").expect("parse failed");
        let texts: Vec<&str> = raw
            .messages
            .iter()
            .map(|m| m.text.as_deref().unwrap_or_default())
            .collect();
        assert_eq!(
            texts,
            ["第一问", "第一答", "第二问"],
            "按块号顺序拼接会话头"
        );
        assert_eq!(raw.messages[0].role, Role::User);
        assert_eq!(raw.messages[1].role, Role::Assistant);
        assert_eq!(raw.title.as_deref(), Some("分块会话"));
        // 起始时间取最早的消息时间（composerData 无 headerLog 时亦然）
        let started = raw.started_at.expect("started_at");
        assert_eq!(
            started,
            parse_iso("2026-10-28T08:35:11.161Z").expect("unexpected None")
        );
    }

    /// 运行时注入的「用户」气泡（后台任务完成通知等，`isSimulatedMsg`）不是用户
    /// 输入：不进消息流，保留为 SystemBlock 事件（口径同 WorkBuddy 的 isMeta）。
    #[test]
    fn simulated_user_bubbles_become_system_blocks() {
        let dir = tempfile::TempDir::new().expect("tempdir creation failed");
        let db = dir.path().join("state.vscdb");
        let conn = Connection::open(&db).expect("database connection failed");
        conn.execute_batch("CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB);")
            .expect("unexpected None");
        conn.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES ('composerData:sim-1', ?1)",
            rusqlite::params![
                serde_json::json!({
                    "composerId": "sim-1",
                    "fullConversationHeadersOnly": [
                        {"bubbleId": "n1", "type": 1, "grouping": {"hasText": true, "isSimulatedMsg": true}},
                        {"bubbleId": "u1", "type": 1, "grouping": {"hasText": true}}
                    ]
                })
                .to_string()
            ],
        )
        .expect("unexpected None");
        for (bid, text) in [
            (
                "n1",
                "<system_notification>任务已完成</system_notification>",
            ),
            ("u1", "真实提问"),
        ] {
            conn.execute(
                "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
                rusqlite::params![
                    format!("bubbleId:sim-1:{bid}"),
                    serde_json::json!({"bubbleId": bid, "type": 1, "text": text}).to_string()
                ],
            )
            .expect("unexpected None");
        }
        drop(conn);

        let raw = parse_session(&db, "sim-1").expect("parse failed");
        assert_eq!(raw.messages.len(), 1, "注入气泡不进消息流");
        assert_eq!(raw.messages[0].text.as_deref(), Some("真实提问"));
        assert_eq!(raw.messages[0].role, Role::User);
        let blocks: Vec<_> = raw
            .events
            .iter()
            .filter(|e| e.event_type == EventType::SystemBlock)
            .collect();
        assert_eq!(blocks.len(), 1);
        assert!(
            blocks[0]
                .payload_json
                .as_ref()
                .and_then(|p| p.get("block"))
                .and_then(|b| b.as_str())
                .is_some_and(|b| b.contains("任务已完成")),
            "注入气泡原文保留在 SystemBlock 里"
        );
    }

    /// 把文件修改时间固定到指定毫秒（发现结果按更新时间排序，测试里不能依赖挂钟）。
    fn set_mtime(path: &Path, at_ms: i64) {
        let file = std::fs::File::options()
            .write(true)
            .open(path)
            .expect("open for mtime");
        file.set_times(
            std::fs::FileTimes::new().set_modified(
                std::time::UNIX_EPOCH + std::time::Duration::from_millis(at_ms as u64),
            ),
        )
        .expect("set mtime");
    }

    /// 旧版库里的会话：每条 `bubbles` 条消息（夹具见 `test_support`）。
    fn write_legacy(home: &Path, sessions: &[(&str, &str, usize)]) -> PathBuf {
        let sessions: Vec<test_support::LegacySession> = sessions
            .iter()
            .map(|(id, name, bubbles)| {
                let mut session = test_support::LegacySession::new(id, name);
                for i in 0..*bubbles {
                    session = session.say(&format!("第 {i} 问"), "2026-10-09T08:00:00.000Z");
                }
                session
            })
            .collect();
        test_support::write_legacy_state(home, &sessions, 256)
    }

    fn one_turn_store(title: &str) -> test_support::AgentStore {
        let mut store = test_support::AgentStore::new(title);
        store
            .user_turn("提问", "m1", 1_797_000_000_000)
            .assistant("回复", 1_797_000_000_100, 1_797_000_000_200)
            .finish();
        store
    }

    fn ids(sessions: &[DiscoveredSession]) -> Vec<&str> {
        sessions.iter().map(|s| s.session_id.as_str()).collect()
    }

    /// 三处存储的发现：旧版库 + 守护进程库 + CLI·ACP 库。守护进程库里与旧版库
    /// 重复的会话（Cursor 升级时复制过去的）只出一次且以旧版库为准；源侧已归档
    /// 和还没有轮次的会话不进结果；按源侧更新时间降序，没有时间信息的旧版会话在最后。
    #[test]
    fn discover_all_merges_three_stores_newest_first() {
        let home = tempfile::TempDir::new().expect("tempdir failed");
        let home = home.path();
        write_legacy(
            home,
            &[
                ("legacy-big", "旧版大会话", 9),
                ("legacy-small", "旧版小会话", 2),
                ("migrated-1", "迁移副本", 4),
            ],
        );

        let sessions_root = home.join(".grok/agent-host-daemon/sessions");
        let ide_db =
            one_turn_store("IDE 新会话").write_daemon(&sessions_root, "ide-1", 1_797_000_100_000);
        one_turn_store("迁移副本").write_daemon(&sessions_root, "migrated-1", 1_797_000_200_000);
        let archived_db =
            one_turn_store("已归档").write_daemon(&sessions_root, "archived-1", 1_797_000_300_000);
        test_support::AgentStore::set_archived(archived_db.parent().expect("unexpected None"));
        test_support::AgentStore::new("空").write_daemon(
            &sessions_root,
            "no-turns-1",
            1_797_000_400_000,
        );

        let acp_dir = home.join(".cursor/acp-sessions/acp-1");
        let acp_db = one_turn_store("store 里的名字").write_cli(&acp_dir, "acp-1");
        std::fs::write(
            acp_dir.join("meta.json"),
            r#"{"schemaVersion":1,"cwd":"/Users/me/proj","title":"ACP 会话"}"#,
        )
        .expect("write failed");
        test_support::AgentStore::new("空")
            .write_cli(&home.join(".cursor/chats/abc/chat-empty"), "chat-empty");
        set_mtime(&acp_db, 1_797_000_900_000);
        set_mtime(&ide_db, 1_797_000_500_000);

        let sessions = discover_all(home);
        assert_eq!(
            ids(&sessions),
            ["acp-1", "ide-1", "legacy-big", "migrated-1", "legacy-small"],
            "更新时间降序；旧版会话按消息数排在有时间的会话之后；归档 / 无轮次 / 迁移副本不重复"
        );
        let acp = &sessions[0];
        assert_eq!(acp.store, SessionStore::AgentCli);
        assert_eq!(
            acp.title, "ACP 会话",
            "ACP 库旁边的 meta.json 标题优先于 store 内的 name"
        );
        assert_eq!(acp.message_count, 1, "Agent 会话的计数是轮数");
        assert_eq!(acp.updated_at_ms, Some(1_797_000_900_000));
        assert_eq!(acp.file_path, acp_db.to_string_lossy());
        let ide = &sessions[1];
        assert_eq!(ide.store, SessionStore::AgentHost);
        assert_eq!(ide.title, "IDE 新会话");
        assert_eq!(ide.source_title.as_deref(), Some("IDE 新会话"));
        assert_eq!(
            ide.file_path,
            ide_db.to_string_lossy(),
            "file_path 指向会话所在的库，可直接传给 parse_session"
        );
        let migrated = &sessions[3];
        assert_eq!(
            migrated.store,
            SessionStore::Legacy,
            "与旧版库重复的会话以旧版库为准"
        );
        assert_eq!(migrated.title, "迁移副本");
        assert_eq!(migrated.message_count, 4);
        assert_eq!(migrated.updated_at_ms, None, "旧版库不提供源侧更新时间");

        // 发现结果逐条可解析
        for s in &sessions {
            parse_session(&s.file_path, &s.session_id).expect("parse failed");
        }
    }

    /// 旧版库里的会话已经没有内容（Cursor 清理后只剩空壳）时，改用守护进程库里的副本。
    #[test]
    fn discover_all_prefers_daemon_copy_when_legacy_is_hollow() {
        let home = tempfile::TempDir::new().expect("tempdir failed");
        let home = home.path();
        write_legacy(home, &[("migrated-1", "空壳", 0)]);
        let sessions_root = home.join(".grok/agent-host-daemon/sessions");
        one_turn_store("守护进程里的副本").write_daemon(
            &sessions_root,
            "migrated-1",
            1_797_000_100_000,
        );

        let sessions = discover_all(home);
        assert_eq!(ids(&sessions), ["migrated-1"]);
        assert_eq!(sessions[0].store, SessionStore::AgentHost);
        assert_eq!(sessions[0].title, "守护进程里的副本");
    }

    /// 「本机有没有 Cursor 数据」与三处存储的实际位置一致：任一存在即为真，全无为假。
    #[test]
    fn has_local_data_tracks_the_three_stores() {
        let empty = tempfile::TempDir::new().expect("tempdir failed");
        assert!(
            !has_local_data(empty.path()),
            "空 HOME 下没有任何 Cursor 数据"
        );

        for dir in [
            ".grok/agent-host-daemon/sessions",
            ".cursor/acp-sessions",
            ".cursor/chats",
        ] {
            let home = tempfile::TempDir::new().expect("tempdir failed");
            std::fs::create_dir_all(home.path().join(dir)).expect("mkdir failed");
            assert!(has_local_data(home.path()), "{dir}");
        }

        let home = tempfile::TempDir::new().expect("tempdir failed");
        let db = ch_domain::config::cursor_db_path(home.path());
        std::fs::create_dir_all(db.parent().expect("unexpected None")).expect("mkdir failed");
        std::fs::write(&db, []).expect("write failed");
        assert!(has_local_data(home.path()), "旧版 state.vscdb");
    }

    /// 没装 Cursor / 没有任何数据时发现为空，不报错。
    #[test]
    fn discover_all_without_cursor_data_is_empty() {
        let home = tempfile::TempDir::new().expect("tempdir failed");
        assert!(discover_all(home.path()).is_empty());
    }

    /// 单个库损坏只跳过它自己，其余存储照常发现。
    #[test]
    fn discover_all_skips_unreadable_stores() {
        let home = tempfile::TempDir::new().expect("tempdir failed");
        let home = home.path();
        let legacy = write_legacy(home, &[("legacy-1", "旧版会话", 3)]);
        std::fs::write(&legacy, b"not a sqlite file").expect("write failed");
        let sessions_root = home.join(".grok/agent-host-daemon/sessions");
        let ide_db =
            one_turn_store("IDE 会话").write_daemon(&sessions_root, "ide-1", 1_797_000_100_000);
        std::fs::write(&ide_db, b"not a sqlite file").expect("write failed");
        one_turn_store("坏库").write_cli(&home.join(".cursor/acp-sessions/broken"), "broken-1");
        std::fs::write(
            home.join(".cursor/acp-sessions/broken/store.db"),
            b"not a sqlite file",
        )
        .expect("write failed");
        let good =
            one_turn_store("好库").write_cli(&home.join(".cursor/acp-sessions/good"), "good-1");

        let sessions = discover_all(home);
        assert_eq!(ids(&sessions), ["good-1"]);
        assert_eq!(sessions[0].file_path, good.to_string_lossy());
    }

    /// 回归（2026-10 真实库发现）：新版 Cursor 另有 composerHeaders 表
    /// （value = 会话头 JSON，含 LLM 生成的 `name`）——发现列表与解析标题
    /// 都应优先用它；旧版库无此表时回退旧路径不受影响。
    #[test]
    fn composer_headers_table_name_takes_precedence() {
        let dir = tempfile::TempDir::new().expect("tempdir creation failed");
        let db = dir.path().join("state.vscdb");
        let conn = Connection::open(&db).expect("database connection failed");
        conn.execute_batch(
            "CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB);
             CREATE TABLE composerHeaders (composerId TEXT PRIMARY KEY, workspaceId TEXT, createdAt INTEGER, lastUpdatedAt INTEGER, isArchived INTEGER, isSubagent INTEGER, recency INTEGER, checkpointAt INTEGER, subagentTypeName TEXT, value TEXT);",
        )
        .expect("unexpected None");
        let composer = serde_json::json!({
            "composerId": "n1",
            "fullConversationHeadersOnly": [
                {"bubbleId": "nb1", "type": 1, "grouping": {"hasText": true}}
            ]
        });
        conn.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES ('composerData:n1', ?1)",
            rusqlite::params![serde_json::to_vec(&composer).expect("unexpected None")],
        )
        .expect("unexpected None");
        let bubble = serde_json::json!({
            "bubbleId": "nb1", "type": 1, "text": "首条用户消息",
            "createdAt": "2026-10-12T09:00:00.000Z"
        });
        conn.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES ('bubbleId:n1:nb1', ?1)",
            rusqlite::params![serde_json::to_vec(&bubble).expect("unexpected None")],
        )
        .expect("unexpected None");
        conn.execute(
            "INSERT INTO composerHeaders (composerId, value) VALUES ('n1', ?1)",
            rusqlite::params![serde_json::to_string(&serde_json::json!({
                "type": "head", "composerId": "n1", "name": "Project optimization analysis",
                "createdAt": 1_791_530_487_614_i64
            }))
            .expect("unexpected None")],
        )
        .expect("unexpected None");
        drop(conn);

        let sessions = discover_sessions(&db).expect("unexpected None");
        assert_eq!(sessions.len(), 1);
        assert_eq!(
            sessions[0].title, "Project optimization analysis",
            "发现列表用 composerHeaders 的 LLM 会话名"
        );
        let raw = parse_session(&db, "n1").expect("parse failed");
        assert_eq!(
            raw.title.as_deref(),
            Some("Project optimization analysis"),
            "解析标题源侧会话名优先，首条用户消息仅兜底"
        );
    }
}
