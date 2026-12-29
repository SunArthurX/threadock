//! 测试夹具：新版 Cursor Agent 会话库（IDE 守护进程 / CLI·ACP）的构造器。
//! 适配器自己的测试和 threadock 应用的测试共用（`test-support` feature），
//! 夹具只在这里定义一份。字段号取自 2026-12 对真实库的实测（见 `agent.rs`）。

// 夹具的链式构造器全部有返回值，逐个标 `#[must_use]` 只是噪声
#![allow(clippy::must_use_candidate, clippy::return_self_not_must_use)]

use rusqlite::Connection;
use std::path::{Path, PathBuf};

/// 32 字节 blob 标识（模拟 sha256；首字节 0xE0 后接 0x00，不是合法 UTF-8）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlobId([u8; 32]);

impl BlobId {
    fn new(seq: u32) -> Self {
        let mut id = [0u8; 32];
        id[0] = 0xE0;
        id[28..].copy_from_slice(&seq.to_be_bytes());
        Self(id)
    }

    pub fn bytes(&self) -> [u8; 32] {
        self.0
    }

    pub fn hex(&self) -> String {
        use std::fmt::Write as _;
        self.0.iter().fold(String::new(), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
    }
}

/// protobuf 测试编码：varint 字段。
pub fn varint_field(field: u32, value: u64) -> Vec<u8> {
    let mut out = encode_varint(u64::from(field) << 3);
    out.extend(encode_varint(value));
    out
}

/// protobuf 测试编码：长度分隔字段。
pub fn bytes_field(field: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = encode_varint(u64::from(field) << 3 | 2);
    out.extend(encode_varint(payload.len() as u64));
    out.extend_from_slice(payload);
    out
}

fn encode_varint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let mut b = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            b |= 0x80;
        }
        out.push(b);
        if value == 0 {
            return out;
        }
    }
}

/// 一个 Agent 会话库的内容（写盘前可继续追加轮次）。
#[derive(Debug)]
pub struct AgentStore {
    title: String,
    blobs: Vec<(String, Vec<u8>)>,
    turn_refs: Vec<BlobId>,
    next_id: u32,
}

/// 构造中的一轮：用户消息已落，按序追加 step，结束时登记到轮次列表。
#[derive(Debug)]
pub struct Turn<'a> {
    store: &'a mut AgentStore,
    user: BlobId,
    steps: Vec<BlobId>,
}

impl AgentStore {
    pub fn new(title: &str) -> Self {
        Self {
            title: title.to_string(),
            blobs: Vec::new(),
            turn_refs: Vec::new(),
            next_id: 1,
        }
    }

    /// 存一个 blob，返回它的标识。
    pub fn put_blob(&mut self, data: Vec<u8>) -> BlobId {
        let id = BlobId::new(self.next_id);
        self.next_id += 1;
        self.blobs.push((id.hex(), data));
        id
    }

    /// 起一轮用户输入。
    pub fn user_turn(&mut self, text: &str, message_id: &str, created_ms: i64) -> Turn<'_> {
        self.start_turn(text, message_id, created_ms, false)
    }

    /// 起一轮运行时注入的「用户」输入（后台任务通知 / goal 自动续跑）。
    pub fn injected_turn(&mut self, text: &str, message_id: &str, created_ms: i64) -> Turn<'_> {
        self.start_turn(text, message_id, created_ms, true)
    }

    fn start_turn(
        &mut self,
        text: &str,
        message_id: &str,
        created_ms: i64,
        injected: bool,
    ) -> Turn<'_> {
        let mut blob = bytes_field(1, text.as_bytes());
        blob.extend(bytes_field(2, message_id.as_bytes()));
        blob.extend(varint_field(4, 1));
        if injected {
            blob.extend(varint_field(9, 3));
            blob.extend(bytes_field(15, &bytes_field(1, "后台任务".as_bytes())));
        }
        blob.extend(varint_field(25, created_ms as u64));
        blob.extend(varint_field(26, created_ms as u64));
        let user = self.put_blob(blob);
        Turn {
            store: self,
            user,
            steps: Vec::new(),
        }
    }

    /// LLM 上下文里的一次工具调用与结果（`tool-call` / `tool-result` 消息）。
    pub fn context_tool(&mut self, call_id: &str, tool: &str, args: &str, result: &str) {
        self.context_tool_call(call_id, tool, args);
        self.context_tool_result(call_id, tool, result);
    }

    /// 只写上下文里的 `tool-call` 消息。
    pub fn context_tool_call(&mut self, call_id: &str, tool: &str, args: &str) {
        let call = format!(
            r#"{{"role":"assistant","content":[{{"type":"tool-call","toolCallId":"{call_id}","toolName":"{tool}","args":{args}}}]}}"#
        );
        self.put_blob(call.into_bytes());
    }

    /// 只写上下文里的 `tool-result` 消息。
    pub fn context_tool_result(&mut self, call_id: &str, tool: &str, result: &str) {
        let result = serde_json::to_string(result).expect("unexpected None");
        let out = format!(
            r#"{{"role":"tool","content":[{{"type":"tool-result","toolCallId":"{call_id}","toolName":"{tool}","result":{result}}}]}}"#
        );
        self.put_blob(out.into_bytes());
    }

    /// LLM 上下文里带模型名的助手消息（`providerOptions.cursor.modelName`）。
    pub fn context_model(&mut self, model: &str) {
        // blob 以 `{"role":` 开头（适配器按这个前缀筛上下文消息），所以手写 JSON 而不走 serde_json
        let msg = format!(
            r#"{{"role":"assistant","content":[{{"type":"text","text":"…","providerOptions":{{"cursor":{{"modelName":"{model}"}}}}}}]}}"#
        );
        self.put_blob(msg.into_bytes());
    }

    /// 写成 IDE 守护进程形态：`<sessions>/session_id/session.sqlite` + 同目录
    /// `meta.json`（目录名即会话 id，与真实布局一致），返回库路径。
    pub fn write_daemon(&self, sessions: &Path, session_id: &str, updated_ms: i64) -> PathBuf {
        let dir = sessions.join(session_id);
        std::fs::create_dir_all(&dir).expect("mkdir failed");
        let db = dir.join("session.sqlite");
        let conn = Connection::open(&db).expect("database connection failed");
        conn.execute_batch(
            "CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);
             CREATE TABLE cursorDiskKV (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);",
        )
        .expect("unexpected None");
        for (id, data) in &self.blobs {
            conn.execute(
                "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
                rusqlite::params![format!("agentKv:blob:{id}"), data],
            )
            .expect("unexpected None");
        }
        for (seq, turn_ref) in self.turn_refs.iter().enumerate() {
            conn.execute(
                "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
                rusqlite::params![format!("agentHost:turns:{seq:012}"), turn_ref.bytes()],
            )
            .expect("unexpected None");
        }
        conn.execute(
            "INSERT INTO ItemTable (key, value) VALUES ('agentHost:sessionManifest', ?1)",
            rusqlite::params![format!(
                r#"{{"manifestVersion":2,"sessionId":"{session_id}","listHeads":{{"turns":{}}}}}"#,
                self.turn_refs.len()
            )],
        )
        .expect("unexpected None");
        drop(conn);
        let meta = serde_json::json!({
            "schemaVersion": 1,
            "sessionId": session_id,
            "origin": "host-native",
            "createdAtMs": updated_ms,
            "updatedAtMs": updated_ms,
            "title": self.title,
            "isArchived": false,
            "workspacePaths": ["/Users/me/proj"],
        });
        std::fs::write(dir.join("meta.json"), meta.to_string()).expect("write failed");
        db
    }

    /// 把守护进程会话标记为已归档（Cursor 侧删除 / 归档）。`dir` 是会话目录。
    pub fn set_archived(dir: &Path) {
        let path = dir.join("meta.json");
        let mut meta: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read failed"))
                .expect("unexpected None");
        meta["isArchived"] = serde_json::Value::Bool(true);
        std::fs::write(path, meta.to_string()).expect("write failed");
    }

    /// 写成 CLI / ACP 形态：`<dir>/store.db`（`blobs` + 十六进制 JSON 的 `meta`），返回库路径。
    pub fn write_cli(&mut self, dir: &Path, agent_id: &str) -> PathBuf {
        std::fs::create_dir_all(dir).expect("mkdir failed");
        let mut root = bytes_field(9, b"file:///Users/me/proj");
        for turn_ref in &self.turn_refs {
            root.extend(bytes_field(8, &turn_ref.bytes()));
        }
        root.extend(bytes_field(22, b"cli"));
        root.extend(varint_field(26, 1_797_000_000_000));
        let root_ref = self.put_blob(root);
        let meta = serde_json::json!({
            "agentId": agent_id,
            "latestRootBlobId": root_ref.hex(),
            "name": self.title,
            "mode": "default",
            "isRunEverything": false,
            "createdAt": 1_797_000_000_000_i64,
            "blobEncryptionKey": "00",
        });
        let db = dir.join("store.db");
        let conn = Connection::open(&db).expect("database connection failed");
        conn.execute_batch(
            "CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB);
             CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);",
        )
        .expect("unexpected None");
        for (id, data) in &self.blobs {
            conn.execute(
                "INSERT INTO blobs (id, data) VALUES (?1, ?2)",
                rusqlite::params![id, data],
            )
            .expect("unexpected None");
        }
        let hex = meta
            .to_string()
            .bytes()
            .fold(String::new(), |mut out, byte| {
                use std::fmt::Write as _;
                let _ = write!(out, "{byte:02x}");
                out
            });
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('0', ?1)",
            rusqlite::params![hex],
        )
        .expect("unexpected None");
        drop(conn);
        db
    }
}

impl Turn<'_> {
    /// 思考 step。
    pub fn thinking(mut self, text: &str, start_ms: i64, end_ms: i64) -> Self {
        let mut inner = bytes_field(1, text.as_bytes());
        inner.extend(varint_field(2, (end_ms - start_ms) as u64));
        inner.extend(varint_field(3, start_ms as u64));
        inner.extend(varint_field(4, end_ms as u64));
        self.push(bytes_field(3, &inner));
        self
    }

    /// 思考 step，正文过长时存成引用。
    pub fn thinking_by_ref(mut self, text: &str, start_ms: i64, end_ms: i64) -> Self {
        let text_ref = self.store.put_blob(text.as_bytes().to_vec());
        let mut inner = bytes_field(1, &text_ref.bytes());
        inner.extend(varint_field(3, start_ms as u64));
        inner.extend(varint_field(4, end_ms as u64));
        self.push(bytes_field(3, &inner));
        self
    }

    /// 助手正文 step。
    pub fn assistant(mut self, text: &str, start_ms: i64, end_ms: i64) -> Self {
        self.assistant_with_id(text, "", start_ms, end_ms);
        self
    }

    /// 助手正文 step（带消息 id）。
    pub fn assistant_with_id(&mut self, text: &str, message_id: &str, start_ms: i64, end_ms: i64) {
        let mut inner = bytes_field(1, text.as_bytes());
        inner.extend(varint_field(2, start_ms as u64));
        inner.extend(varint_field(3, end_ms as u64));
        if !message_id.is_empty() {
            inner.extend(bytes_field(4, message_id.as_bytes()));
        }
        self.push(bytes_field(1, &inner));
    }

    /// 工具调用 step：`payload_field` 是该工具在 `f2` 里的负载字段号。
    pub fn tool(mut self, payload_field: u32, call_id: &str, start_ms: i64, end_ms: i64) -> Self {
        let mut inner = bytes_field(payload_field, b"payload");
        inner.extend(bytes_field(57, call_id.as_bytes()));
        inner.extend(varint_field(59, start_ms as u64));
        inner.extend(varint_field(60, end_ms as u64));
        self.push(bytes_field(2, &inner));
        self
    }

    /// 工具调用 step，还没有完成时间（进行中 / 被打断）。
    pub fn tool_started(mut self, payload_field: u32, call_id: &str, start_ms: i64) -> Self {
        let mut inner = bytes_field(payload_field, b"payload");
        inner.extend(bytes_field(57, call_id.as_bytes()));
        inner.extend(varint_field(59, start_ms as u64));
        self.push(bytes_field(2, &inner));
        self
    }

    /// 原样放入一个 step blob（构造损坏 / 未知形态用）。
    pub fn raw_step(mut self, blob: Vec<u8>) -> Self {
        self.push(blob);
        self
    }
}

impl Turn<'_> {
    /// 结束这一轮：写入轮次 blob 并登记到轮次列表。
    pub fn finish(self) {
        let mut inner = bytes_field(1, &self.user.bytes());
        for step in &self.steps {
            inner.extend(bytes_field(2, &step.bytes()));
        }
        let turn_ref = self.store.put_blob(bytes_field(1, &inner));
        self.store.turn_refs.push(turn_ref);
    }

    fn push(&mut self, blob: Vec<u8>) {
        let id = self.store.put_blob(blob);
        self.steps.push(id);
    }
}

/// 旧版 `state.vscdb` 里的一条会话（composer）。
#[derive(Debug, Clone)]
pub struct LegacySession {
    pub id: String,
    /// `composerHeaders` 里的 LLM 会话名。
    pub name: String,
    /// (正文, 创建时间 ISO 8601)；下标偶数是用户、奇数是助手。
    bubbles: Vec<(String, String)>,
}

impl LegacySession {
    pub fn new(id: &str, name: &str) -> Self {
        Self {
            id: id.to_string(),
            name: name.to_string(),
            bubbles: Vec::new(),
        }
    }

    /// 追加一条消息（用户 / 助手按先后交替）。
    pub fn say(mut self, text: &str, created_at: &str) -> Self {
        self.bubbles
            .push((text.to_string(), created_at.to_string()));
        self
    }
}

/// 在 `home` 下写一个旧版 `state.vscdb`：会话头按 `chunk_size` 条一块分存到
/// `composerConvHeaders`（2026-10-28 起的形态），返回库路径。
pub fn write_legacy_state(home: &Path, sessions: &[LegacySession], chunk_size: usize) -> PathBuf {
    let db = ch_domain::config::cursor_db_path(home);
    std::fs::create_dir_all(db.parent().expect("unexpected None")).expect("mkdir failed");
    let conn = Connection::open(&db).expect("database connection failed");
    conn.execute_batch(
        "CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB);
         CREATE TABLE composerHeaders (composerId TEXT PRIMARY KEY, value TEXT);",
    )
    .expect("unexpected None");
    let put = |key: String, json: &serde_json::Value| {
        conn.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
            rusqlite::params![key, json.to_string()],
        )
        .expect("unexpected None");
    };
    for session in sessions {
        let headers: Vec<serde_json::Value> = session
            .bubbles
            .iter()
            .enumerate()
            .map(|(i, _)| {
                serde_json::json!({
                    "bubbleId": format!("b{i}"),
                    "type": if i % 2 == 0 { 1 } else { 2 },
                    "grouping": {"hasText": true}
                })
            })
            .collect();
        let chunk_count = headers.len().div_ceil(chunk_size);
        for (chunk, part) in headers.chunks(chunk_size).enumerate() {
            put(
                format!("composerConvHeaders:{}:{chunk:06}", session.id),
                &serde_json::json!(part),
            );
        }
        put(
            format!("composerData:{}", session.id),
            &serde_json::json!({
                "composerId": session.id,
                "name": session.name,
                "fullConversationHeadersOnly": [],
                "headerLog": {
                    "chunkSize": chunk_size,
                    "chunkCount": chunk_count,
                    "count": headers.len(),
                    "generation": "gen-1"
                }
            }),
        );
        for (i, (text, created_at)) in session.bubbles.iter().enumerate() {
            put(
                format!("bubbleId:{}:b{i}", session.id),
                &serde_json::json!({
                    "bubbleId": format!("b{i}"),
                    "type": if i % 2 == 0 { 1 } else { 2 },
                    "text": text,
                    "createdAt": created_at
                }),
            );
        }
        conn.execute(
            "INSERT INTO composerHeaders (composerId, value) VALUES (?1, ?2)",
            rusqlite::params![
                session.id,
                serde_json::json!({"composerId": session.id, "name": session.name}).to_string()
            ],
        )
        .expect("unexpected None");
    }
    drop(conn);
    db
}
