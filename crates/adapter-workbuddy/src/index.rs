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
    sessions.sort_by(|a, b| {
        b.mtime_ms
            .unwrap_or(0)
            .cmp(&a.mtime_ms.unwrap_or(0))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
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
    let Ok(mut rows) = stmt.query([]) else {
        return index;
    };
    // rusqlite 的 Rows 是 FallibleStreamingIterator：while-let 逐行取，遇错即停（与 flatten 语义一致）
    while let Ok(Some(row)) = rows.next() {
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
            info.first_ts_ms =
                parse_line(line).and_then(|v| v.get("timestamp").and_then(Value::as_i64));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{
        exec_index, session_file, write_index, AI_TITLE, ASSISTANT, USER_TURN,
    };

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
        assert_eq!(
            raw.title.as_deref(),
            Some("用户改名"),
            "custom_title 最优先"
        );
        assert_eq!(
            raw.model.as_deref(),
            Some("custom-local:glm-5.4"),
            "模型以索引为准"
        );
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
        assert_eq!(
            raw.model.as_deref(),
            Some("hy4-flash-free"),
            "索引没有模型时退回文件内模型"
        );
    }

    #[test]
    fn deleted_session_is_not_discovered_but_still_parses() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let deleted = session_file(dir.path(), "wb-deleted", None);
        let _ = session_file(dir.path(), "wb-alive", None);
        write_index(
            dir.path(),
            "('wb-deleted','/Users/me/proj','u','已删会话',NULL,NULL,1797215270000,1797215279000,1791874668650,'local'),('wb-alive','/Users/me/proj','u','哨兵 -1 视为未删',NULL,NULL,1797215270000,1797215279000,-1,'local')",
        );

        let ids: Vec<String> = discover_sessions(dir.path())
            .expect("discover")
            .into_iter()
            .map(|s| s.session_id)
            .collect();
        assert_eq!(
            ids,
            vec!["wb-alive".to_string()],
            "软删除的不进发现结果；-1 哨兵视为未删"
        );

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
        assert_eq!(
            found[0].created_at_ms, 1_797_215_279_838,
            "无索引时取首行 timestamp"
        );

        // 索引库不是 SQLite（损坏 / 格式变化）
        std::fs::write(dir.path().join("workbuddy.db"), b"not a database").expect("write");
        let raw2 = crate::parse_session(dir.path(), &file).expect("parse");
        assert_eq!(raw2.title.as_deref(), Some("下载飞书知识库"));
        assert_eq!(discover_sessions(dir.path()).expect("discover").len(), 1);
    }

    #[test]
    fn equal_mtimes_are_ordered_by_session_id() {
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        // 先建 id 较大的文件，再建 id 较小的：旧实现是 read_dir 顺序上的稳定排序，
        // mtime 平手时结果取决于文件系统枚举顺序（本构造下创建序 ≠ id 序，能暴露非确定性）；
        // 新实现保证平手按 session_id 升序。
        let _ = session_file(dir.path(), "wb-2", None);
        let _ = session_file(dir.path(), "wb-1", None);
        // 把两个文件的 mtime 强制成同一固定毫秒（mtime_of 以毫秒返回），制造平手
        let fixed =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(1_797_215_279_838);
        for id in ["wb-1", "wb-2"] {
            // Windows 上设置修改时间要求句柄带写权限（只读打开会报 Access is denied）
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(
                    dir.path()
                        .join("projects")
                        .join("Users-me-proj")
                        .join(format!("{id}.jsonl")),
                )
                .expect("open session file");
            f.set_modified(fixed).expect("set_modified failed");
        }

        let ids: Vec<String> = discover_sessions(dir.path())
            .expect("discover")
            .into_iter()
            .map(|s| s.session_id)
            .collect();
        assert_eq!(
            ids,
            vec!["wb-1".to_string(), "wb-2".to_string()],
            "mtime 平手时按 session_id 升序，与创建顺序无关"
        );
    }

    #[test]
    fn index_without_sessions_table_degrades_to_file() {
        // 库存在但没有 sessions 表（整体结构漂移 / 另作他用）：索引整体不可用，
        // 退回纯文件模式——发现结果保留、标题取文件内 ai-title、title_from_index=false
        let dir = tempfile::TempDir::new().expect("tempdir failed");
        let file = session_file(dir.path(), "wb-1", Some(AI_TITLE));
        exec_index(dir.path(), "CREATE TABLE other (x);");
        assert!(
            dir.path().join("workbuddy.db").exists(),
            "exec_index 已建出合法的 SQLite 库"
        );

        let raw = crate::parse_session(dir.path(), &file).expect("parse");
        assert_eq!(
            raw.title.as_deref(),
            Some("下载飞书知识库"),
            "无 sessions 表时标题退回文件内 ai-title"
        );

        let found = discover_sessions(dir.path()).expect("discover");
        assert_eq!(found.len(), 1, "转录不应因索引缺表而丢失");
        assert!(!found[0].title_from_index, "标题不来自索引，不参与改名比对");
        assert_eq!(found[0].title, "下载飞书知识库");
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
        std::fs::write(
            projects.join("wb-1.jsonl"),
            format!("{USER_TURN}\n{ASSISTANT}"),
        )
        .expect("write");

        let ids: Vec<String> = discover_sessions(dir.path())
            .expect("discover")
            .into_iter()
            .map(|s| s.session_id)
            .collect();
        assert_eq!(
            ids,
            vec!["wb-1".to_string()],
            "空文件与 sidecar 不进发现结果"
        );
    }

    /// 真实环境回归（手动跑）：本机 `~/.workbuddy` 存在时 discover + parse 全量会话。
    /// cargo test -p ch-adapter-workbuddy --lib -- --ignored real_workbuddy --show-output
    #[test]
    #[ignore = "依赖本机真实 ~/.workbuddy 数据，CI 不跑"]
    fn real_workbuddy_home_smoke() {
        let home = std::env::var("HOME").expect("HOME");
        let root = Path::new(&home).join(".workbuddy");
        assert!(
            root.join("projects").exists(),
            "本机没有 ~/.workbuddy/projects"
        );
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
            assert!(
                !raw.title.unwrap_or_default().is_empty(),
                "标题不应为空: {}",
                s.session_id
            );
            for m in &raw.messages {
                assert!(
                    !m.text
                        .as_deref()
                        .unwrap_or_default()
                        .trim_start()
                        .starts_with("<system-reminder"),
                    "正文不应以提醒块开头: {}",
                    s.session_id
                );
            }
            messages += raw.messages.len();
            events += raw.events.len();
        }
        println!(
            "sessions={} messages={} events={}",
            all.len(),
            messages,
            events
        );
    }
}
