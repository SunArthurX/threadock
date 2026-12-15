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

/// 在 `<projects>/<cwd 编码>/` 下写一条会话，返回文件路径。
#[must_use]
pub fn write_session(projects: &Path, id: &str, lines: &[&str]) -> PathBuf {
    let dir = projects.join("Users-me-proj");
    std::fs::create_dir_all(&dir).expect("mkdir failed");
    let path = dir.join(format!("{id}.jsonl"));
    std::fs::write(&path, lines.join("\n")).expect("write failed");
    path
}

/// 在 `root/projects/` 下写一条最小会话（用户 + 助手），可选带文件内标题行。
#[must_use]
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
        exec_index(
            root,
            &format!(
                "INSERT INTO sessions (id, cwd, user_id, title, custom_title, model, created_at, updated_at, deleted_at, transport) VALUES {rows};"
            ),
        );
    }
}

/// 在 `root` 的索引库上执行任意 SQL（库不存在则新建）：测试里改标题、造表结构漂移。
pub fn exec_index(root: &Path, sql: &str) {
    let conn = rusqlite::Connection::open(root.join("workbuddy.db")).expect("open index");
    conn.execute_batch(sql).expect("exec sql");
}
