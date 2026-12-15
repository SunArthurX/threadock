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
#[must_use]
pub fn write_session(projects: &Path, id: &str, lines: &[&str]) -> PathBuf {
    let dir = projects.join("Users-me-proj");
    std::fs::create_dir_all(&dir).expect("mkdir failed");
    let path = dir.join(format!("{id}.jsonl"));
    std::fs::write(&path, lines.join("\n")).expect("write failed");
    path
}
