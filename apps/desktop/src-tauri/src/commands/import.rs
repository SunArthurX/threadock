//! 导入域：手动导入、5 来源会话列表与单条导入、auto_sync 表驱动同步、
//! 单事务批量入库与索引提交。

use super::*;
use ch_daemon::DaemonState;
use ch_normalization::{normalize, RawConversation};
use std::path::Path;
use tauri::Emitter;

/// 导入一个会话文件（plan §8.3 流水线）。
/// 按扩展名自动选择 markdown/jsonl adapter。
#[tauri::command]
pub(crate) async fn import_file(
    state: tauri::State<'_, DaemonState>,
    path: String,
    workspace_name: Option<String>,
) -> Result<ImportResultDto, String> {
    // 文件读取 + zstd 归档 + 解析 + 批量入库 + 索引均为同步重活，移出 runtime worker 线程
    run_blocking(|| import_file_inner(&state, &path, workspace_name.as_deref()))
}

pub(crate) fn import_file_inner(
    state: &DaemonState,
    path: &str,
    workspace_name: Option<&str>,
) -> Result<ImportResultDto, String> {
    let path_ref = Path::new(path);

    // 1. 归档原始到 Raw Store
    let bytes = std::fs::read(path_ref).map_err(|e| io_err(e))?;
    let raw_store = state.raw_store.lock().map_err(|e| io_err(e))?;
    let raw_payload = raw_store.put(&bytes).map_err(|e| io_err(e))?;
    drop(raw_store);

    // 2. 解析（按扩展名）
    let raw = parse_by_extension(path_ref)?;
    let normalized = normalize(raw).map_err(|e| io_err(e))?;

    // 3. 入库：workspace 归并（复用 resolver）+ 单事务批量写（provider/会话/消息/事件一次提交）
    let repo = state.repo.lock().map_err(|e| import_err(e))?;
    let workspace_id = resolve_workspace(&repo, workspace_name, path_ref)?;

    let mut conv = normalized.conversation;
    conv.workspace_id = workspace_id.clone();
    conv.raw_payload_id = Some(raw_payload.hash);
    let conversation_id = repo
        .import_conversation_batch(
            &conv,
            &normalized.messages,
            &normalized.events,
            None,
            None,
            false,
        )
        .map_err(|e| storage_err(e))?;
    // 读取入库后的消息用于索引
    let messages = repo
        .list_messages(&conversation_id)
        .map_err(|e| storage_err(e))?;
    let conv_title = conv.effective_title().to_string();
    let provider = conv.provider;
    drop(repo);

    // 4. 同步 Tantivy 索引（plan §9.5）
    let idx = state.search_index.lock().map_err(|e| search_err(e))?;
    let mut writer = idx
        .writer(ch_search::index::DEFAULT_WRITER_HEAP)
        .map_err(|e| search_err(e))?;
    for m in &messages {
        let im = ch_search::index::IndexableMessage {
            message_id: m.id.clone(),
            conversation_id: conversation_id.clone(),
            provider,
            workspace_id: workspace_id.clone(),
            role: m.role,
            title: Some(conv_title.clone()),
            body: m.content_text.clone(),
            created_at: m.created_at,
        };
        idx.index_message(&mut writer, &im)
            .map_err(|e| search_err(e))?;
    }
    idx.commit(writer).map_err(|e| search_err(e))?;

    Ok(ImportResultDto {
        conversation_id,
        workspace_id,
        messages: normalized.messages.len(),
        events: normalized.events.len(),
        completeness: normalized.completeness.label().to_string(),
    })
}

/// 已导入判定上下文：存在集合 + 各 provider 新鲜度表。
pub(crate) struct ImportCtx {
    existing: std::collections::HashSet<(String, String)>,
    states: std::collections::HashMap<String, std::collections::HashMap<String, Option<i64>>>,
}

pub(crate) fn import_ctx(state: &DaemonState) -> ImportCtx {
    let repo = match state.repo.lock() {
        Ok(r) => r,
        Err(_) => {
            return ImportCtx {
                existing: Default::default(),
                states: Default::default(),
            }
        }
    };
    let existing = repo
        .list_conversation_sources()
        .unwrap_or_default()
        .into_iter()
        .collect();
    let mut states = std::collections::HashMap::new();
    for pid in [
        "prov_zcode",
        "prov_claude-code",
        "prov_cursor",
        "prov_minimax-code",
        "prov_codex",
        "prov_deepseek-harness",
        "prov_workbuddy",
    ] {
        if let Ok(m) = repo.import_state_map(pid) {
            states.insert(pid.to_string(), m);
        }
    }
    ImportCtx { existing, states }
}

/// 活跃宽限：源在近 N 分钟内更新过的会话（正在使用的 agent 会话文件
/// mtime 持续前移，observed 永远追不上）视为已导入，避免红点常亮、
/// 面板把活跃会话永远标为「未导入」。
pub(crate) const ACTIVE_GRACE_MS: i64 = 5 * 60 * 1000;

/// 「已导入」= 存在 且（源更新时间 ≤ 导入时观察时间 或 源处于活跃宽限期内）。
/// 面板 imported 标记、红点计数、菜单副标题共用本口径。
pub(crate) fn imported_flag(
    ctx: &ImportCtx,
    provider_id: &str,
    source_id: &str,
    src_ms: Option<i64>,
) -> bool {
    let up_to_date = ch_storage::Repository::is_up_to_date(
        ctx.states.get(provider_id).unwrap_or(&Default::default()),
        &ctx.existing,
        provider_id,
        source_id,
        src_ms,
    );
    if up_to_date {
        return true;
    }
    // 从未导入但当前源版本已尝试处理过（parse 失败/空会话记录的 observed
    // 恰等于当前 src_ms）：重复尝试只会重复失败，不计为「未导入」；
    // 源真正更新（src_ms 前移）后自动恢复为可导入。
    if let Some(Some(obs)) = ctx.states.get(provider_id).and_then(|m| m.get(source_id)) {
        if let Some(ms) = src_ms {
            if *obs == ms {
                return true;
            }
        }
    }
    // 已导入但 stale：若源更新发生在宽限期内（活跃会话正在写入），视同已导入
    if ctx
        .existing
        .contains(&(provider_id.to_string(), source_id.to_string()))
    {
        if let Some(ms) = src_ms {
            let now_ms = (ch_domain::now_utc() - time::OffsetDateTime::UNIX_EPOCH)
                .whole_milliseconds() as i64;
            if now_ms - ms <= ACTIVE_GRACE_MS {
                return true;
            }
        }
    }
    false
}

/// 列出 ZCode 会话。
#[tauri::command]
pub(crate) async fn list_zcode_sessions(
    state: tauri::State<'_, DaemonState>,
) -> Result<Vec<SourceSessionDto>, String> {
    let home = std::env::var("HOME").map_err(|_| "no HOME")?;
    let db_path = format!("{home}/.zcode/cli/db/db.sqlite");
    let sessions = ch_adapter_zcode::discover_sessions(&db_path)
        .map_err(|e| format!("discover zcode: {e}"))?;
    let ictx = import_ctx(&state);
    Ok(sessions
        .into_iter()
        .map(|s| SourceSessionDto {
            imported: imported_flag(&ictx, "prov_zcode", &s.session_id, Some(s.time_updated)),
            session_id: s.session_id,
            title: s.title,
            detail: s.directory,
            message_count: Some(s.message_count),
        })
        .collect())
}

/// 从 ZCode 导入一条会话。
#[tauri::command]
pub(crate) async fn import_from_zcode(
    state: tauri::State<'_, DaemonState>,
    session_id: String,
) -> Result<ImportResultDto, String> {
    run_blocking(|| {
        let home = std::env::var("HOME").map_err(|_| "no HOME")?;
        let db_path = format!("{home}/.zcode/cli/db/db.sqlite");
        let raw = ch_adapter_zcode::parse_session(&db_path, &session_id)
            .map_err(|e| format!("parse zcode: {e}"))?;
        let observed = ch_adapter_zcode::discover_sessions(&db_path)
            .ok()
            .and_then(|v| v.into_iter().find(|s| s.session_id == session_id))
            .map(|s| s.time_updated);
        import_raw_to_state(&state, raw, Some("ZCode"), observed)
    })
}

/// 列出 Claude Code 会话。
#[tauri::command]
pub(crate) async fn list_claude_code_sessions(
    state: tauri::State<'_, DaemonState>,
) -> Result<Vec<SourceSessionDto>, String> {
    let home = std::env::var("HOME").map_err(|_| "no HOME")?;
    let claude_home = format!("{home}/.claude");
    let sessions = ch_adapter_claude_code::discover_sessions(&claude_home)
        .map_err(|e| format!("discover claude code: {e}"))?;
    let ictx = import_ctx(&state);
    Ok(sessions
        .into_iter()
        .map(|s| SourceSessionDto {
            imported: imported_flag(&ictx, "prov_claude-code", &s.session_id, s.mtime_ms),
            session_id: s.session_id,
            title: s.project_dir.clone(),
            detail: format!("{} KB", s.size_bytes / 1024),
            message_count: None,
        })
        .collect())
}

/// 从 Claude Code 导入一条会话。
#[tauri::command]
pub(crate) async fn import_from_claude_code(
    state: tauri::State<'_, DaemonState>,
    session_id: String,
) -> Result<ImportResultDto, String> {
    run_blocking(|| {
        let home = std::env::var("HOME").map_err(|_| "no HOME")?;
        let claude_home = format!("{home}/.claude");
        let sessions = ch_adapter_claude_code::discover_sessions(&claude_home)
            .map_err(|e| format!("discover: {e}"))?;
        let session = sessions
            .into_iter()
            .find(|s| s.session_id == session_id)
            .ok_or_else(|| format!("session not found: {session_id}"))?;
        let raw = ch_adapter_claude_code::parse_session(&session.file_path)
            .map_err(|e| format!("parse: {e}"))?;
        import_raw_to_state(&state, raw, Some("Claude Code"), session.mtime_ms)
    })
}

/// Cursor 数据所在的主目录。Cursor 的会话分布在三处存储（旧版 `state.vscdb`、
/// Cursor 3.x 的 agent-host 守护进程库、cursor-agent CLI / ACP 库），发现入口是
/// `ch_adapter_cursor::discover_all`。
fn cursor_home() -> Result<String, String> {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .map_err(|_| "no HOME".to_string())
}

/// MiniMax runtime-state.sqlite 路径。
pub(crate) fn minimax_db_path() -> Result<String, String> {
    let home = std::env::var("HOME").map_err(|_| "no HOME")?;
    Ok(format!("{home}/.minimax/v2/sqlite/runtime-state.sqlite"))
}

/// 列出 Cursor 会话。
#[tauri::command]
pub(crate) async fn list_cursor_sessions(
    state: tauri::State<'_, DaemonState>,
) -> Result<Vec<SourceSessionDto>, String> {
    let home = cursor_home()?;
    let sessions = ch_adapter_cursor::discover_all(&home);
    let ictx = import_ctx(&state);
    Ok(sessions
        .into_iter()
        .map(|s| SourceSessionDto {
            imported: imported_flag(&ictx, "prov_cursor", &s.session_id, s.updated_at_ms),
            session_id: s.session_id,
            title: s.title,
            // 旧版会话计的是 bubble 数；Cursor 3.x / CLI 的 Agent 会话计的是轮数
            detail: match s.store {
                ch_adapter_cursor::SessionStore::Legacy => format!("{} 条消息", s.message_count),
                _ => format!("{} 轮对话", s.message_count),
            },
            message_count: Some(s.message_count as i64),
        })
        .collect())
}

/// 从 Cursor 导入一条会话。
#[tauri::command]
pub(crate) async fn import_from_cursor(
    state: tauri::State<'_, DaemonState>,
    session_id: String,
) -> Result<ImportResultDto, String> {
    run_blocking(|| {
        let home = cursor_home()?;
        let session = ch_adapter_cursor::discover_all(&home)
            .into_iter()
            .find(|s| s.session_id == session_id)
            .ok_or_else(|| format!("session not found: {session_id}"))?;
        let raw = ch_adapter_cursor::parse_session(&session.file_path, &session.session_id)
            .map_err(|e| format!("parse cursor: {e}"))?;
        import_raw_to_state(&state, raw, Some("Cursor"), session.updated_at_ms)
    })
}

/// 列出 MiniMax 会话。
#[tauri::command]
pub(crate) async fn list_minimax_sessions(
    state: tauri::State<'_, DaemonState>,
) -> Result<Vec<SourceSessionDto>, String> {
    let db = minimax_db_path()?;
    let sessions =
        ch_adapter_minimax::discover_sessions(&db).map_err(|e| format!("discover minimax: {e}"))?;
    let ictx = import_ctx(&state);
    Ok(sessions
        .into_iter()
        .map(|s| {
            let mut detail = format!("{} 消息", s.message_count);
            if !s.agent_name.is_empty() {
                detail = format!("{} · {detail}", s.agent_name);
            }
            SourceSessionDto {
                imported: imported_flag(
                    &ictx,
                    "prov_minimax-code",
                    &s.session_id,
                    Some(s.updated_at_ms),
                ),
                session_id: s.session_id,
                title: s.title,
                detail: if s.child_count > 0 {
                    format!("{detail} · {} 子任务", s.child_count)
                } else {
                    detail
                },
                message_count: Some(s.message_count),
            }
        })
        .collect())
}

/// 从 MiniMax 导入一条会话。
#[tauri::command]
pub(crate) async fn import_from_minimax(
    state: tauri::State<'_, DaemonState>,
    session_id: String,
) -> Result<ImportResultDto, String> {
    run_blocking(|| {
        let db = minimax_db_path()?;
        let raw = ch_adapter_minimax::parse_session(&db, &session_id)
            .map_err(|e| format!("parse minimax: {e}"))?;
        let observed = ch_adapter_minimax::discover_sessions(&db)
            .ok()
            .and_then(|v| v.into_iter().find(|s| s.session_id == session_id))
            .map(|s| s.updated_at_ms);
        import_raw_to_state(&state, raw, Some("MiniMax Code"), observed)
    })
}

/// Codex home 路径。
pub(crate) fn codex_home() -> Result<String, String> {
    let home = std::env::var("HOME").map_err(|_| "no HOME")?;
    Ok(format!("{home}/.codex"))
}

/// 列出 Codex 会话。
#[tauri::command]
pub(crate) async fn list_codex_sessions(
    state: tauri::State<'_, DaemonState>,
) -> Result<Vec<SourceSessionDto>, String> {
    let home = codex_home()?;
    let sessions =
        ch_adapter_codex::discover_sessions(&home).map_err(|e| format!("discover codex: {e}"))?;
    let ictx = import_ctx(&state);
    Ok(sessions
        .into_iter()
        .map(|s| SourceSessionDto {
            imported: imported_flag(&ictx, "prov_codex", &s.session_id, s.mtime_ms),
            session_id: s.session_id,
            title: s.title,
            detail: format!("{} KB", s.size_bytes / 1024),
            message_count: None,
        })
        .collect())
}

/// 从 Codex 导入一条会话。
#[tauri::command]
pub(crate) async fn import_from_codex(
    state: tauri::State<'_, DaemonState>,
    session_id: String,
) -> Result<ImportResultDto, String> {
    run_blocking(|| {
        let home = codex_home()?;
        let sessions = ch_adapter_codex::discover_sessions(&home)
            .map_err(|e| format!("discover codex: {e}"))?;
        let session = sessions
            .into_iter()
            .find(|s| s.session_id == session_id)
            .ok_or_else(|| format!("session not found: {session_id}"))?;
        let raw = ch_adapter_codex::parse_session(&session.file_path)
            .map_err(|e| format!("parse codex: {e}"))?;
        import_raw_to_state(&state, raw, Some("Codex"), session.mtime_ms)
    })
}

/// DeepSeek Harness (dsh) home 路径。
pub(crate) fn dsh_home() -> Result<String, String> {
    let home = std::env::var("HOME").map_err(|_| "no HOME")?;
    Ok(format!("{home}/.dsh"))
}

/// 列出 DeepSeek Harness 会话（面板只列顶层会话）。
#[tauri::command]
pub(crate) async fn list_deepseek_sessions(
    state: tauri::State<'_, DaemonState>,
) -> Result<Vec<SourceSessionDto>, String> {
    let home = dsh_home()?;
    let sessions = ch_adapter_deepseek_harness::discover_sessions(&home)
        .map_err(|e| format!("discover deepseek harness: {e}"))?;
    let ictx = import_ctx(&state);
    Ok(sessions
        .into_iter()
        .map(|s| SourceSessionDto {
            imported: imported_flag(&ictx, "prov_deepseek-harness", &s.session_id, s.mtime_ms),
            session_id: s.session_id,
            title: s.title,
            detail: format!("{} 条消息", s.message_count),
            message_count: Some(s.message_count),
        })
        .collect())
}

/// 从 DeepSeek Harness 导入一条会话。
#[tauri::command]
pub(crate) async fn import_from_deepseek(
    state: tauri::State<'_, DaemonState>,
    session_id: String,
) -> Result<ImportResultDto, String> {
    run_blocking(|| {
        let home = dsh_home()?;
        let sessions = ch_adapter_deepseek_harness::discover_all_sessions(&home)
            .map_err(|e| format!("discover deepseek harness: {e}"))?;
        let session = sessions
            .into_iter()
            .find(|s| s.session_id == session_id)
            .ok_or_else(|| format!("session not found: {session_id}"))?;
        let raw = ch_adapter_deepseek_harness::parse_session(&session.file_path)
            .map_err(|e| format!("parse deepseek harness: {e}"))?;
        import_raw_to_state(&state, raw, Some("DeepSeek Harness"), session.mtime_ms)
    })
}

/// Sun Harness (sun) home 路径：SUN_HOME 优先（sun 自身解析规则），缺省 ~/.sun。
pub(crate) fn sun_home() -> Result<String, String> {
    if let Ok(p) = std::env::var("SUN_HOME") {
        if !p.trim().is_empty() {
            return Ok(p);
        }
    }
    let home = std::env::var("HOME").map_err(|_| "no HOME")?;
    Ok(format!("{home}/.sun"))
}

/// 列出 Sun Harness 会话（面板只列顶层会话）。
#[tauri::command]
pub(crate) async fn list_sun_sessions(
    state: tauri::State<'_, DaemonState>,
) -> Result<Vec<SourceSessionDto>, String> {
    let home = sun_home()?;
    let sessions = ch_adapter_sun_harness::discover_sessions(&home)
        .map_err(|e| format!("discover sun harness: {e}"))?;
    let ictx = import_ctx(&state);
    Ok(sessions
        .into_iter()
        .map(|s| SourceSessionDto {
            imported: imported_flag(&ictx, "prov_sun-harness", &s.session_id, s.mtime_ms),
            session_id: s.session_id,
            title: s.title,
            detail: format!("{} 条消息", s.message_count),
            message_count: Some(s.message_count),
        })
        .collect())
}

/// 从 Sun Harness 导入一条会话。
#[tauri::command]
pub(crate) async fn import_from_sun(
    state: tauri::State<'_, DaemonState>,
    session_id: String,
) -> Result<ImportResultDto, String> {
    run_blocking(|| {
        let home = sun_home()?;
        let sessions = ch_adapter_sun_harness::discover_all_sessions(&home)
            .map_err(|e| format!("discover sun harness: {e}"))?;
        let session = sessions
            .into_iter()
            .find(|s| s.session_id == session_id)
            .ok_or_else(|| format!("session not found: {session_id}"))?;
        let raw = ch_adapter_sun_harness::parse_session(&session.file_path)
            .map_err(|e| format!("parse sun harness: {e}"))?;
        import_raw_to_state(&state, raw, Some("Sun Harness"), session.mtime_ms)
    })
}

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

/// WorkBuddy 根目录解析。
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

/// 启动时自动拉取 ZCode / Claude Code / Cursor / MiniMax 最新会话（plan §6.1 自动发现/同步）。
/// 返回导入统计。最多各导入 limit 个最新会话。
/// 若已有重置/同步在进行中，返回「同步中」标记（不阻塞 UI）。
#[tauri::command]
pub(crate) async fn auto_sync(
    state: tauri::State<'_, DaemonState>,
    app: tauri::AppHandle,
    limit: Option<usize>,
) -> Result<serde_json::Value, String> {
    let _guard = BusyGuard::acquire()?;
    // 同步重活（5 来源发现+解析+批量入库，可达数分钟）移出 runtime worker 线程；
    // 逐条导入进度经 "sync_progress" 事件推给前端顶部进度条
    run_blocking(move || {
        let mut emit = move |done: u64, total: u64, detail: &str| {
            let _ = app.emit(
                "sync_progress",
                serde_json::json!({
                    "current": done,
                    "total": total,
                    "detail": detail,
                    "finished": detail == "done",
                }),
            );
        };
        auto_sync_inner_with(&state, limit, &mut emit)
    })
}

/// 解析闭包类型别名（单来源会话 → RawConversation）。
type ParseFn<'a> =
    Box<dyn Fn(&SourceItem) -> Result<ch_normalization::RawConversation, String> + 'a>;

/// 单个来源会话的归一化描述（表驱动同步的统一中间形态）。
pub(crate) struct SourceItem {
    session_id: String,
    /// 源侧更新时间（毫秒）；0 = 源不提供（如旧版 Cursor 会话）。
    src_ms: i64,
    /// 传给 import_raw_inner 的观察时间（None = 源无可靠时间）。
    observed_ms: Option<i64>,
    /// 文件型来源（Claude Code / Codex / dsh）的会话文件路径。
    file_path: Option<String>,
    /// 子任务 → 主任务的父链（ZCode / MiniMax / dsh），用于 repair。
    parent_id: Option<String>,
    /// 发现阶段可得的源侧标题（Some = 来源提供真实标题，如 ZCode/MiniMax/dsh；
    /// None = 列表阶段无真实标题，如 Claude Code/Codex）。
    /// 跳过重解析的会话用它做「源侧是否改名」比对（title sync）。
    title: Option<String>,
}

/// 列表标题 → 可比对标题：空白视为「无标题」（避免把未命名会话刷成空串）。
fn listing_title(t: String) -> Option<String> {
    if t.trim().is_empty() {
        None
    } else {
        Some(t)
    }
}

/// 来源描述：发现 + 解析闭包，驱动统一同步循环（旧实现为 5 段复制粘贴）。
pub(crate) struct SourceSync<'a> {
    /// providers 表 id（如 prov_zcode）。
    provider_id: &'static str,
    /// 统计 JSON 键前缀（如 zcode → zcode_imported / zcode_skipped）。
    stat_key: &'static str,
    /// 归并用 workspace 显示名。
    workspace: &'static str,
    /// 是否把全部发现结果（含跳过）写回 import_state 观察表
    /// （ZCode / MiniMax 有子任务层级，需要观察表支撑增量判定）。
    records_observed: bool,
    /// 发现（含来源存在性检查；不存在返回空列表）。
    discover: Box<dyn FnOnce() -> Result<Vec<SourceItem>, String> + 'a>,
    /// 解析单个会话为 RawConversation。
    parse: ParseFn<'a>,
}

/// 5 个来源的同步描述表（home = 用户主目录）。
pub(crate) fn source_table(home: &str) -> Vec<SourceSync<'_>> {
    let mk = |exists: bool| -> bool { exists };
    let mut out: Vec<SourceSync> = Vec::new();

    // ZCode：SQLite 直读，discover_all 含子任务（parent 链）
    let zcode_db = format!("{home}/.zcode/cli/db/db.sqlite");
    if mk(std::path::Path::new(&zcode_db).exists()) {
        let db = zcode_db.clone();
        let db2 = zcode_db;
        out.push(SourceSync {
            provider_id: "prov_zcode",
            stat_key: "zcode",
            workspace: "ZCode",
            records_observed: true,
            discover: Box::new(move || {
                ch_adapter_zcode::discover_all_sessions(&db)
                    .map(|v| {
                        v.into_iter()
                            .map(|s| SourceItem {
                                src_ms: s.time_updated,
                                observed_ms: Some(s.time_updated),
                                session_id: s.session_id.clone(),
                                file_path: None,
                                parent_id: s.parent_id,
                                title: listing_title(s.title),
                            })
                            .collect()
                    })
                    .map_err(|e| e.to_string())
            }),
            parse: Box::new(move |it| {
                ch_adapter_zcode::parse_session(&db2, &it.session_id).map_err(|e| e.to_string())
            }),
        });
    }

    // Claude Code：projects 目录下 JSONL（mtime 即源更新时间）
    let claude_home = format!("{home}/.claude");
    if mk(std::path::Path::new(&claude_home).join("projects").exists()) {
        let ch = claude_home;
        out.push(SourceSync {
            provider_id: "prov_claude-code",
            stat_key: "claude_code",
            workspace: "Claude Code",
            records_observed: false,
            discover: Box::new(move || {
                ch_adapter_claude_code::discover_sessions(&ch)
                    .map(|v| {
                        v.into_iter()
                            .map(|s| SourceItem {
                                session_id: s.session_id,
                                src_ms: s.mtime_ms.unwrap_or(0),
                                observed_ms: s.mtime_ms,
                                file_path: Some(s.file_path.to_string_lossy().into_owned()),
                                parent_id: None,
                                // 列表阶段只有项目目录名，无会话真实标题（aiTitle 在 parse 阶段）
                                title: None,
                            })
                            .collect()
                    })
                    .map_err(|e| e.to_string())
            }),
            parse: Box::new(move |it| {
                ch_adapter_claude_code::parse_session(it.file_path.as_deref().unwrap_or_default())
                    .map_err(|e| e.to_string())
            }),
        });
    }

    // Cursor：旧版 state.vscdb + Cursor 3.x 的 agent-host 守护进程会话 + cursor-agent
    // CLI / ACP 会话。会话分散在三处，各平台路径解析都在适配器里
    if mk(ch_adapter_cursor::has_local_data(Path::new(home))) {
        let home = home.to_string();
        out.push(SourceSync {
            provider_id: "prov_cursor",
            stat_key: "cursor",
            workspace: "Cursor",
            // Agent 会话有源侧更新时间（库文件 mtime 模型）：只有成功导入才记观察时间；
            // 旧版 state.vscdb 会话源侧没有更新时间，沿用导入一次即最新
            records_observed: false,
            discover: Box::new(move || {
                Ok(ch_adapter_cursor::discover_all(&home)
                    .into_iter()
                    .map(|s| SourceItem {
                        session_id: s.session_id,
                        src_ms: s.updated_at_ms.unwrap_or(0),
                        observed_ms: s.updated_at_ms,
                        file_path: Some(s.file_path),
                        parent_id: None,
                        // 只有源侧会话名参与「源侧改名」比对；旧版会话没有会话名时
                        // 发现结果是占位串，让它参与会把兜底标题刷掉
                        title: listing_title(s.source_title.unwrap_or_default()),
                    })
                    .collect())
            }),
            parse: Box::new(move |it| {
                ch_adapter_cursor::parse_session(
                    it.file_path.as_deref().unwrap_or_default(),
                    &it.session_id,
                )
                .map_err(|e| e.to_string())
            }),
        });
    }

    // MiniMax：runtime-state.sqlite，discover_all 含子任务（parent 链）
    let mm_db = format!("{home}/.minimax/v2/sqlite/runtime-state.sqlite");
    if mk(std::path::Path::new(&mm_db).exists()) {
        let db = mm_db.clone();
        let db2 = mm_db;
        out.push(SourceSync {
            provider_id: "prov_minimax-code",
            stat_key: "minimax",
            workspace: "MiniMax Code",
            records_observed: true,
            discover: Box::new(move || {
                ch_adapter_minimax::discover_all_sessions(&db)
                    .map(|v| {
                        v.into_iter()
                            .map(|s| SourceItem {
                                session_id: s.session_id.clone(),
                                src_ms: s.updated_at_ms,
                                observed_ms: Some(s.updated_at_ms),
                                file_path: None,
                                parent_id: s.parent_session_id,
                                title: listing_title(s.title),
                            })
                            .collect()
                    })
                    .map_err(|e| e.to_string())
            }),
            parse: Box::new(move |it| {
                ch_adapter_minimax::parse_session(&db2, &it.session_id).map_err(|e| e.to_string())
            }),
        });
    }

    // Codex (ChatGPT CLI/Desktop)：~/.codex/sessions 下 JSONL
    if mk(std::path::Path::new(&format!("{home}/.codex/sessions")).exists()) {
        let codex_root = format!("{home}/.codex");
        out.push(SourceSync {
            provider_id: "prov_codex",
            stat_key: "codex",
            workspace: "Codex",
            records_observed: false,
            discover: Box::new(move || {
                ch_adapter_codex::discover_sessions(&codex_root)
                    .map(|v| {
                        v.into_iter()
                            .map(|s| SourceItem {
                                session_id: s.session_id,
                                src_ms: s.mtime_ms.unwrap_or(0),
                                observed_ms: s.mtime_ms,
                                file_path: Some(s.file_path),
                                parent_id: None,
                                // 列表标题是占位（"Codex 会话 (N KB)"），不可比对
                                title: None,
                            })
                            .collect()
                    })
                    .map_err(|e| e.to_string())
            }),
            parse: Box::new(move |it| {
                ch_adapter_codex::parse_session(it.file_path.as_deref().unwrap_or_default())
                    .map_err(|e| e.to_string())
            }),
        });
    }

    // DeepSeek Harness (dsh)：~/.dsh/sessions 下 session.jsonl(.zstd)
    if mk(std::path::Path::new(&format!("{home}/.dsh/sessions")).exists()) {
        let dsh_root = format!("{home}/.dsh");
        out.push(SourceSync {
            provider_id: "prov_deepseek-harness",
            stat_key: "deepseek",
            workspace: "DeepSeek Harness",
            records_observed: true,
            discover: Box::new(move || {
                ch_adapter_deepseek_harness::discover_all_sessions(&dsh_root)
                    .map(|v| {
                        v.into_iter()
                            .map(|s| SourceItem {
                                session_id: s.session_id.clone(),
                                src_ms: s.mtime_ms.unwrap_or(0),
                                observed_ms: s.mtime_ms,
                                file_path: Some(s.file_path),
                                parent_id: s.parent_id,
                                title: listing_title(s.title),
                            })
                            .collect()
                    })
                    .map_err(|e| e.to_string())
            }),
            parse: Box::new(move |it| {
                ch_adapter_deepseek_harness::parse_session(
                    it.file_path.as_deref().unwrap_or_default(),
                )
                .map_err(|e| e.to_string())
            }),
        });
    }

    // Sun Harness：$SUN_HOME|~/.sun/sessions 下平铺 <id>.jsonl（或 <id>/session.jsonl）
    let sun_root = std::env::var("SUN_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("{home}/.sun"));
    if mk(std::path::Path::new(&format!("{sun_root}/sessions")).exists()) {
        let root = sun_root;
        out.push(SourceSync {
            provider_id: "prov_sun-harness",
            stat_key: "sun",
            workspace: "Sun Harness",
            records_observed: true,
            discover: Box::new(move || {
                ch_adapter_sun_harness::discover_all_sessions(&root)
                    .map(|v| {
                        v.into_iter()
                            .map(|s| SourceItem {
                                session_id: s.session_id.clone(),
                                src_ms: s.mtime_ms.unwrap_or(0),
                                observed_ms: s.mtime_ms,
                                file_path: Some(s.file_path),
                                parent_id: s.parent_id,
                                title: listing_title(s.title),
                            })
                            .collect()
                    })
                    .map_err(|e| e.to_string())
            }),
            parse: Box::new(move |it| {
                ch_adapter_sun_harness::parse_session(it.file_path.as_deref().unwrap_or_default())
                    .map_err(|e| e.to_string())
            }),
        });
    }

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
    out
}

/// auto_sync 实现：按 [`source_table`] 表驱动拉取各来源最新会话。
/// 性能要点：
/// - 幂等检查用一次性加载的 HashSet（旧版每会话全表扫描 → 卡顿根因之一）
/// - 已导入但缺主子链路的旧数据，用 repair_parents_batch 补上
/// - limit 默认 500（覆盖全部会话；旧版 50 导致 MiniMax/ZCode 大量子任务丢失）
#[tracing::instrument(skip_all, level = "info")]
#[cfg(test)] // 命令层走带事件上报的 _with 版本；此无进度壳仅供单测
pub(crate) fn auto_sync_inner(
    state: &DaemonState,
    limit: Option<usize>,
) -> Result<serde_json::Value, String> {
    auto_sync_inner_with(state, limit, &mut |_, _, _| {})
}

/// 带进度回调的同步实现：每导入成功 1 条回调 (done, total, 当前来源名)。
fn auto_sync_inner_with(
    state: &DaemonState,
    limit: Option<usize>,
    progress: &mut dyn FnMut(u64, u64, &str),
) -> Result<serde_json::Value, String> {
    CANCEL_SYNC.store(false, std::sync::atomic::Ordering::SeqCst);
    let mut cancelled = false;
    let mut total_planned: u64 = 0;
    let mut done_planned: u64 = 0;
    // 红点口径的导入判定快照（含活跃宽限）；本轮导入不回写，尾部按快照-成功数得出剩余
    let sync_ctx = import_ctx(state);
    let mut new_counts = serde_json::Map::new();
    let mut new_total: u64 = 0;
    // 默认 2000 覆盖多数用户；显式传 0 = 无限（用于全量重导）
    // 真正的 `lim` 在下方"existing/istate 加载后"根据"是否全空库"再决定
    let raw_lim = limit.unwrap_or(2000);

    let home = std::env::var("HOME").map_err(|_| "no HOME")?;

    // 全部导入完成后一次性提交索引（单 writer 单 commit，性能关键路径）
    let mut pending_index: Vec<ch_search::index::IndexableMessage> = Vec::new();

    // 一次性加载已导入集合 + 新鲜度表（增量导入：stale 会话也要重导入新消息）
    type SrcKey = (String, String);
    let (existing, istate): (
        std::collections::HashSet<SrcKey>,
        std::collections::HashMap<SrcKey, i64>,
    ) = {
        let repo = state.repo.lock().map_err(|e| storage_err(e))?;
        let sources = repo
            .list_conversation_sources()
            .map_err(|e| storage_err(e))?;
        let mut set = std::collections::HashSet::new();
        let mut state_map = std::collections::HashMap::new();
        for (pid, sid) in sources {
            set.insert((pid.clone(), sid.clone()));
            state_map.insert((pid, sid), 0); // 默认 0 = 未知，视为 stale
        }
        // 覆盖已知 observed_ms
        for src in source_table(&home) {
            if let Ok(m) = repo.import_state_map(src.provider_id) {
                for (sid, obs) in m {
                    if let Some(v) = obs {
                        state_map.insert((src.provider_id.to_string(), sid), v);
                    }
                }
            }
        }
        (set, state_map)
    };

    // 标题表：跳过分支比对「源侧是否改名」（title sync）
    let title_map: std::collections::HashMap<SrcKey, Option<String>> = state
        .repo
        .lock()
        .map_err(|e| storage_err(e))?
        .list_conversation_source_titles()
        .unwrap_or_default();

    // stale = 源更新时间 > 导入时观察时间 → 有新消息，需重导入（增量）
    let is_stale = |pid: &str, sid: &str, src_ms: i64| -> bool {
        match istate.get(&(pid.to_string(), sid.to_string())) {
            Some(&obs) => src_ms > obs,
            None => true, // 无记录 = 从未导入过
        }
    };

    // 全空库（existing + istate 都空）→ 第一次同步，忽略 limit 一次到位
    // 修 round 24 复盘事故：用户报告"按时间重置后 zcode 少了 142 条，重新点击导入才解决"
    // 根因：autoSync limit=500 截断，zcode 642 个会话只导 500，剩下的永远进不了 import_state
    // 下一轮又被算"未导入"重试，但仍被 limit 挡住——必须靠手动单条 import 才能补完
    let lim = if existing.is_empty() && istate.is_empty() {
        tracing::info!("全空库首次同步：取消 limit 限制，确保一次到位");
        usize::MAX
    } else {
        raw_lim
    };

    // ── 统一同步循环（旧实现为 5 段结构相同的复制粘贴）───────────────────
    // 每 5 个新导入让出 1ms，给 UI 查询抢锁窗口（消除锁饿死卡顿）
    // 全部来源的统计键预置为 0（输出契约与旧版一致：来源不存在也输出 0 计数）
    let mut stats: std::collections::BTreeMap<&'static str, (u32, u32)> = [
        ("zcode", (0, 0)),
        ("claude_code", (0, 0)),
        ("cursor", (0, 0)),
        ("minimax", (0, 0)),
        ("codex", (0, 0)),
        ("deepseek", (0, 0)),
        ("sun", (0, 0)),
        ("workbuddy", (0, 0)),
    ]
    .into_iter()
    .collect();
    // 源侧标题改名传播计数（跨来源累计，输出为 titles_synced）
    let mut titles_synced: u64 = 0;
    for src in source_table(&home) {
        let items = match (src.discover)() {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(provider = src.provider_id, error = %e, "discover failed");
                stats.insert(src.stat_key, (0, 0));
                continue;
            }
        };
        // 预估本轮待导入量（进度条 total）：与下方判定同口径，配额内取小
        let pending_total: u64 = items
            .iter()
            .filter(|it| {
                let key = (src.provider_id.to_string(), it.session_id.clone());
                !existing.contains(&key) || is_stale(src.provider_id, &it.session_id, it.src_ms)
            })
            .count()
            .min(lim) as u64;
        total_planned += pending_total;
        // 剩余未导入（红点口径=imported_flag 含活跃宽限与失败版本跳过）：
        // 用导入前快照统计，本轮成功数稍后扣减——同步完成即可带回精确计数，
        // 前端免去第二次全量 discover（重置/同步后计数瞬时刷新）
        let needs_full: u64 = items
            .iter()
            .filter(|it| {
                !imported_flag(&sync_ctx, src.provider_id, &it.session_id, Some(it.src_ms))
            })
            .count() as u64;
        let mut ok = 0u32;
        let mut skip = 0u32;
        let mut imported_count = 0u32;
        let mut repairs: Vec<(String, String)> = Vec::new();
        let mut observed: Vec<(String, Option<i64>)> = Vec::new();
        // 源侧标题改名（跳过重解析的会话也要跟随源标题；user_title 保留优先）
        let mut title_syncs: Vec<(String, String)> = Vec::new();
        // 配额语义修复（2026-08-15 真实事故）：lim 只限「本轮新导入」条数，
        // 已最新的跳过不占额度。旧实现 take(lim) 按更新时间降序截断——
        // 源 641 条 / 库 506 条时，未导入的 135 条永远排在尾部轮不到，
        // 表现为「增量同步没同步 / 红点永不灭」。
        for item in items {
            if src.records_observed {
                observed.push((item.session_id.clone(), Some(item.src_ms)));
            }
            if CANCEL_SYNC.load(std::sync::atomic::Ordering::SeqCst) {
                cancelled = true;
                break;
            }
            let key = (src.provider_id.to_string(), item.session_id.clone());
            if existing.contains(&key) && !is_stale(src.provider_id, &item.session_id, item.src_ms)
            {
                if let Some(parent) = item.parent_id {
                    repairs.push((item.session_id.clone(), parent));
                }
                // 源侧标题比对：discovery 给出真实标题且与库内 title 不一致 → 收集改名
                if let Some(src_title) = item.title.as_ref() {
                    let changed = match title_map.get(&key) {
                        Some(Some(stored)) => stored != src_title,
                        _ => true,
                    };
                    if changed {
                        title_syncs.push((item.session_id.clone(), src_title.clone()));
                    }
                }
                skip += 1;
                continue;
            }
            // 本轮导入配额已满：剩余新会话留到下一轮（observed/repair 继续收集）
            if imported_count >= lim as u32 {
                continue;
            }
            match (src.parse)(&item) {
                Ok(raw) => {
                    match import_raw_inner(state, raw, Some(src.workspace), item.observed_ms, false)
                    {
                        Ok(o) => {
                            pending_index.extend(o.indexable);
                            ok += 1;
                            imported_count += 1;
                            done_planned += 1;
                            progress(done_planned, total_planned, src.workspace);
                            if imported_count.is_multiple_of(5) {
                                std::thread::sleep(std::time::Duration::from_millis(1));
                            }
                        }
                        Err(e) => {
                            // 空会话（NoMessages）等失败：记录当前源版本为已观察，
                            // 不再每轮重试/计入红点；源真正更新后会再试。
                            tracing::warn!(session = %item.session_id, error = %e, "import skipped");
                            if let Ok(repo) = state.repo.lock() {
                                let _ = repo.record_import_states(
                                    src.provider_id,
                                    &[(item.session_id.clone(), Some(item.src_ms))],
                                );
                            }
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(session = %item.session_id, error = %e, "parse skipped");
                    if let Ok(repo) = state.repo.lock() {
                        let _ = repo.record_import_states(
                            src.provider_id,
                            &[(item.session_id.clone(), Some(item.src_ms))],
                        );
                    }
                }
            }
        }
        // 跳过的子任务补主子链路（单事务批量）
        if !repairs.is_empty() {
            if let Ok(repo) = state.repo.lock() {
                if let Err(e) = repo.repair_parents_batch(src.provider_id, &repairs) {
                    tracing::warn!(error = %e, "repair parents failed");
                }
            }
        }
        // 源侧标题改名传播：批量刷新 title（user_title 不在 UPDATE 列，自定义重命名
        // 仍以 effective_title 优先展示），并用新 effective_title 重建这些会话的
        // 搜索索引文档（index_message 按 message_id 先删后插，幂等替换）
        if !title_syncs.is_empty() {
            let sids: Vec<String> = title_syncs.iter().map(|(s, _)| s.clone()).collect();
            if let Ok(repo) = state.repo.lock() {
                match repo.sync_source_titles_batch(src.provider_id, &title_syncs) {
                    Ok(n) => {
                        titles_synced += n as u64;
                        tracing::info!(
                            provider = src.provider_id,
                            count = n,
                            "source titles synced"
                        );
                    }
                    Err(e) => tracing::warn!(error = %e, "sync source titles failed"),
                }
                if let Ok(convs) = repo.conversations_by_source_ids(src.provider_id, &sids) {
                    for c in convs {
                        let Ok(msgs) = repo.list_messages(&c.id) else {
                            continue;
                        };
                        let title = c.effective_title().to_string();
                        pending_index.extend(msgs.iter().map(|m| {
                            ch_search::index::IndexableMessage {
                                message_id: m.id.clone(),
                                conversation_id: c.id.clone(),
                                provider: c.provider,
                                workspace_id: c.workspace_id.clone(),
                                role: m.role,
                                title: Some(title.clone()),
                                body: m.content_text.clone(),
                                created_at: m.created_at,
                            }
                        }));
                    }
                }
            }
        }
        if src.records_observed {
            if let Ok(repo) = state.repo.lock() {
                if let Err(e) = repo.record_import_states(src.provider_id, &observed) {
                    tracing::warn!(error = %e, "record import states failed (stale 会话将重复导入)");
                }
            }
        }
        stats.insert(src.stat_key, (ok, skip));
        let remaining = needs_full.saturating_sub(u64::from(ok));
        new_counts.insert(src.stat_key.to_string(), serde_json::json!(remaining));
        new_total += remaining;
    }

    // 索引统一提交：整轮同步只有 1 次 tantivy commit
    commit_index(state, &pending_index)?;
    progress(done_planned, total_planned, "done");

    // 记录同步时间戳（持久化，供节流与展示）
    if let Ok(repo) = state.repo.lock() {
        let now_ms = (ch_domain::now_utc() - time::OffsetDateTime::UNIX_EPOCH).whole_milliseconds();
        if let Err(e) = repo.set_setting("last_conv_sync_ms", &now_ms.to_string()) {
            tracing::warn!(error = %e, "persist last_conv_sync_ms failed");
        }
    }

    // 输出键与旧版完全一致（前端契约不变）+ 新增 new_counts（红点/菜单计数瞬时刷新）
    // + titles_synced（源侧改名传播计数，附加键，前端可忽略）
    let mut map = serde_json::Map::new();
    map.insert("cancelled".into(), serde_json::json!(cancelled));
    map.insert("new_counts".into(), serde_json::Value::Object(new_counts));
    map.insert("new_total".into(), serde_json::json!(new_total));
    map.insert("titles_synced".into(), serde_json::json!(titles_synced));
    for (key, (ok, skip)) in stats {
        map.insert(format!("{key}_imported"), serde_json::json!(ok));
        map.insert(format!("{key}_skipped"), serde_json::json!(skip));
    }
    Ok(serde_json::Value::Object(map))
}

/// 导入产出：DTO + 待索引消息（索引延后统一提交）。
pub(crate) struct ImportOutcome {
    dto: ImportResultDto,
    indexable: Vec<ch_search::index::IndexableMessage>,
}

/// 通用导入（不含索引）：RawConversation → DaemonState。
/// 性能：单事务批量写入（每会话一次 fsync），大幅降低主锁占用 → UI 不卡。
/// `replace_content`：全保真重导用——事务内先清空该会话旧消息/事件再写，
/// 适配器解析形态变化（thinking 成事件/注入消息改判）导致序号移动时不残留旧行。
pub(crate) fn import_raw_inner(
    state: &DaemonState,
    raw: RawConversation,
    workspace_name: Option<&str>,
    observed_updated_ms: Option<i64>,
    replace_content: bool,
) -> Result<ImportOutcome, String> {
    let provider = raw.provider;
    let raw_bytes = serde_json::to_vec(&raw).map_err(|e| storage_err(e))?;
    let raw_store = state.raw_store.lock().map_err(|e| io_err(e))?;
    let raw_payload = raw_store.put(&raw_bytes).map_err(|e| io_err(e))?;
    drop(raw_store);

    let normalized = normalize(raw).map_err(|e| io_err(e))?;

    // 挂 raw_payload + 单事务入库
    let mut conv = normalized.conversation.clone();
    conv.raw_payload_id = Some(raw_payload.hash);
    let repo = state.repo.lock().map_err(|e| storage_err(e))?;
    let conversation_id = repo
        .import_conversation_batch(
            &conv,
            &normalized.messages,
            &normalized.events,
            workspace_name,
            observed_updated_ms,
            replace_content,
        )
        .map_err(|e| storage_err(e))?;
    let workspace_id = conv.workspace_id.clone();
    let messages = repo
        .list_messages(&conversation_id)
        .map_err(|e| storage_err(e))?;
    // 索引标题用「入库后的 effective_title」：重新导入时 upsert 保留了库内
    // user_title，回读可避免索引标题被源标题覆盖（与列表/详情展示口径一致）
    let conv_title = repo
        .get_conversation(&conversation_id)
        .ok()
        .flatten()
        .map(|c| c.effective_title().to_string())
        .unwrap_or_else(|| conv.effective_title().to_string());
    drop(repo);

    // 构建待索引消息（调用方决定何时提交：单条立即，批量最后一次性）
    let indexable = messages
        .iter()
        .map(|m| ch_search::index::IndexableMessage {
            message_id: m.id.clone(),
            conversation_id: conversation_id.clone(),
            provider,
            workspace_id: workspace_id.clone(),
            role: m.role,
            title: Some(conv_title.clone()),
            body: m.content_text.clone(),
            created_at: m.created_at,
        })
        .collect();

    Ok(ImportOutcome {
        dto: ImportResultDto {
            conversation_id,
            workspace_id,
            messages: normalized.messages.len(),
            events: normalized.events.len(),
            completeness: normalized.completeness.label().to_string(),
        },
        indexable,
    })
}

/// 统一提交索引：一个 writer 一次 commit（批量同步的关键性能路径，
/// 旧路径每会话一次 commit，500 会话 = 500 次 segment 落盘）。
pub(crate) fn commit_index(
    state: &DaemonState,
    docs: &[ch_search::index::IndexableMessage],
) -> Result<(), String> {
    if docs.is_empty() {
        return Ok(());
    }
    let idx = state.search_index.lock().map_err(|e| search_err(e))?;
    let mut writer = idx
        .writer(ch_search::index::DEFAULT_WRITER_HEAP)
        .map_err(|e| search_err(e))?;
    for im in docs {
        idx.index_message(&mut writer, im)
            .map_err(|e| search_err(e))?;
    }
    idx.commit(writer).map_err(|e| search_err(e))?;
    Ok(())
}

/// dsh「外部导入镜像」存量清理（一次性迁移用）：dsh 的 session-import 会把
/// ZCode / Codex / Claude Code 等外部会话以 `ext-<provider>-<原id>` 镜像进
/// ~/.dsh/sessions。这些会话的本体由各自来源 adapter 导入；dsh adapter 早期
/// 版本曾把镜像整体导入为 dsh 会话（重复 + 错误归属——如 ZCode 的「参考炉石
/// 传说优化」会话被标成 dsh）。适配器已在发现层排除镜像；本迁移删除存量。
pub(crate) fn dsh_ext_cleanup(state: &DaemonState) -> Result<usize, String> {
    let repo = state.repo.lock().map_err(|e| storage_err(e))?;
    let n = repo
        .delete_conversations_by_source_prefix("prov_deepseek-harness", "ext-")
        .map_err(|e| storage_err(e))?;
    if n > 0 {
        tracing::info!(
            count = n,
            "dsh 外部导入镜像清理完成（本体保留在各来源 provider 下）"
        );
    }
    Ok(n)
}

/// 通用导入：RawConversation → DaemonState（repo + search_index + raw_store）。
/// MiniMax 全量重导（一次性迁移用）：适配器元数据改列优先读取后，
/// 修正存量会话的标题 / 父子关系（upsert 覆盖 title，user_title 保留）。
/// 失败逐条继续（warn 留痕），返回成功数。
pub(crate) fn minimax_reimport_all(state: &DaemonState) -> Result<usize, String> {
    let db = minimax_db_path()?;
    let sessions = ch_adapter_minimax::discover_all_sessions(&db)
        .map_err(|e| format!("discover minimax: {e}"))?;
    let mut ok = 0usize;
    for s in &sessions {
        let raw = match ch_adapter_minimax::parse_session(&db, &s.session_id) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(session = %s.session_id, error = %e, "minimax 重导跳过");
                continue;
            }
        };
        match import_raw_to_state(state, raw, Some("MiniMax Code"), Some(s.updated_at_ms)) {
            Ok(_) => ok += 1,
            Err(e) => tracing::warn!(session = %s.session_id, error = %e, "minimax 重导失败"),
        }
    }
    Ok(ok)
}

/// 全保真上下文回填（一次性迁移，app_settings 标记 `full_fidelity_backfill`）：
/// 适配器升级（thinking/系统块成事件 + 放开 4096 输出截断 + Claude 钩子附件
/// 去重 + 图片 base64 剥离 + Codex .jsonl.zst 补发现）后，把变更源的全部会话
/// 按 replace 模式重导一遍，历史对话的完整上下文自动补齐。Cursor 适配器无
/// 变化，跳过。失败逐条继续（warn 留痕，库内存量保留）。
/// 返回 (成功数, 失败数)。整轮处于 bulk 模式（摘 FTS 删除触发器，残留最后
/// 一次扫清）；tantivy 索引由调用方在完成后整库重建（replace 删除旧消息行 →
/// 旧文档 id 失效，重建一次性纠正）。
pub(crate) fn full_fidelity_backfill(
    state: &DaemonState,
    mut progress: impl FnMut(usize, usize, &str),
) -> Result<(usize, usize), String> {
    let home = std::env::var("HOME").map_err(|_| "no HOME".to_string())?;
    // bulk 模式：contentless FTS5 逐行删是全索引扫描，replace 每会话摘/建
    // 触发器 3000 次仍然太慢——整轮摘一次，结束时一次扫清残留
    {
        let repo = state.repo.lock().map_err(|e| storage_err(e))?;
        repo.begin_bulk_message_reload()
            .map_err(|e| storage_err(e))?;
    }
    let mut ok = 0usize;
    let mut failed = 0usize;
    for src in source_table(&home) {
        if src.provider_id == "prov_cursor" {
            continue; // 适配器无变化，无需重导
        }
        let items = match (src.discover)() {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(provider = src.provider_id, error = %e, "全保真回填发现失败");
                continue;
            }
        };
        for item in &items {
            let raw = match (src.parse)(item) {
                Ok(r) => r,
                Err(_e) => {
                    failed += 1;
                    continue; // 空会话/解析失败：保留库内存量，不打断整轮
                }
            };
            match import_raw_inner(state, raw, Some(src.workspace), item.observed_ms, true) {
                Ok(_) => {
                    ok += 1;
                    if ok.is_multiple_of(5) {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
                Err(e) => {
                    failed += 1;
                    tracing::warn!(session = %item.session_id, error = %e, "全保真回填重导失败");
                }
            }
            progress(ok, ok + failed, src.workspace);
        }
    }
    // 无论循环如何：退出 bulk 模式 + 重建触发器 + 扫清 FTS 残留
    {
        let repo = state.repo.lock().map_err(|e| storage_err(e))?;
        repo.end_bulk_message_reload().map_err(|e| storage_err(e))?;
    }
    Ok((ok, failed))
}

/// Codex 注入过滤补全 + Claude Code 标题兜底后的存量重导（一次性迁移用）：
/// 只修库内标题缺失（claude-code 无 aiTitle 的会话此前是「(无标题)」）或被
/// Codex 注入标签顶替（如 `<external_codex_apps_open_page>…`）的会话——
/// 走 auto_sync 改名传播同款轻路径（批量 UPDATE title + 重建这些会话的
/// 索引文档、整轮单次 commit），不逐条重导消息（1338 条 × 全量导入过慢）。
/// `user_title` 不在 UPDATE 列，自定义重命名保留。返回修正数。
pub(crate) fn title_fallback_reimport_all(state: &DaemonState) -> Result<usize, String> {
    let home = std::env::var("HOME").map_err(|_| "no HOME".to_string())?;
    // 库内 (provider, source_id) → title：标题正常的会话直接跳过
    let stored = {
        let repo = state.repo.lock().map_err(|e| storage_err(e))?;
        repo.list_conversation_source_titles()
            .map_err(|e| storage_err(e))?
    };
    let needs_fix = |provider_id: &str, sid: &str| {
        stored
            .get(&(provider_id.to_string(), sid.to_string()))
            .is_none_or(|t| {
                t.as_deref().is_none_or(|t| {
                    let t = t.trim();
                    t.is_empty() || ch_adapter_codex::is_injected_context(t)
                })
            })
    };

    // (provider_id, workspace, (session_id, file_path)[])：发现 + 过滤 + 解析出标题
    let mut fixed_total = 0usize;
    let mut pending_index: Vec<ch_search::index::IndexableMessage> = Vec::new();
    for (provider_id, root, subdir) in [
        ("prov_codex", format!("{home}/.codex"), "sessions"),
        ("prov_claude-code", format!("{home}/.claude"), "projects"),
    ] {
        if !Path::new(&root).join(subdir).exists() {
            continue;
        }
        // 发现 → 逐条解析出适配器推导的新标题（失败/空标题跳过留痕）
        let mut title_syncs: Vec<(String, String)> = Vec::new();
        let discovered: Result<Vec<(String, String)>, String> = if provider_id == "prov_codex" {
            ch_adapter_codex::discover_sessions(&root)
                .map(|v| {
                    v.into_iter()
                        .map(|s| (s.session_id, s.file_path))
                        .collect::<Vec<_>>()
                })
                .map_err(|e| e.to_string())
        } else {
            ch_adapter_claude_code::discover_sessions(&root)
                .map(|v| {
                    v.into_iter()
                        .map(|s| (s.session_id, s.file_path.to_string_lossy().into_owned()))
                        .collect::<Vec<_>>()
                })
                .map_err(|e| e.to_string())
        };
        match discovered {
            Ok(items) => {
                for (session_id, file_path) in items {
                    if !needs_fix(provider_id, &session_id) {
                        continue;
                    }
                    let parsed: Result<RawConversation, String> = if provider_id == "prov_codex" {
                        ch_adapter_codex::parse_session(&file_path).map_err(|e| e.to_string())
                    } else {
                        ch_adapter_claude_code::parse_session(&file_path).map_err(|e| e.to_string())
                    };
                    match parsed {
                        Ok(raw) => {
                            if let Some(title) = raw.title.filter(|t| !t.trim().is_empty()) {
                                title_syncs.push((session_id, title));
                            }
                        }
                        Err(e) => {
                            tracing::warn!(session = %session_id, error = %e, "标题修复跳过")
                        }
                    }
                }
            }
            Err(e) => {
                tracing::warn!(provider = provider_id, error = %e, "标题修复发现失败");
                continue;
            }
        }

        // 批量刷新 title + 用新 effective_title 重建这些会话的索引文档
        if title_syncs.is_empty() {
            continue;
        }
        let repo = state.repo.lock().map_err(|e| storage_err(e))?;
        match repo.sync_source_titles_batch(provider_id, &title_syncs) {
            Ok(n) => {
                fixed_total += n;
                tracing::info!(provider = provider_id, count = n, "存量标题修复完成");
            }
            Err(e) => {
                tracing::warn!(provider = provider_id, error = %e, "存量标题修复失败");
                continue;
            }
        }
        let sids: Vec<String> = title_syncs.iter().map(|(s, _)| s.clone()).collect();
        if let Ok(convs) = repo.conversations_by_source_ids(provider_id, &sids) {
            for c in convs {
                let Ok(msgs) = repo.list_messages(&c.id) else {
                    continue;
                };
                let title = c.effective_title().to_string();
                pending_index.extend(msgs.iter().map(|m| ch_search::index::IndexableMessage {
                    message_id: m.id.clone(),
                    conversation_id: c.id.clone(),
                    provider: c.provider,
                    workspace_id: c.workspace_id.clone(),
                    role: m.role,
                    title: Some(title.clone()),
                    body: m.content_text.clone(),
                    created_at: m.created_at,
                }));
            }
        }
    }

    // 索引统一提交：整轮迁移只有 1 次 tantivy commit
    commit_index(state, &pending_index)?;
    Ok(fixed_total)
}

pub(crate) fn import_raw_to_state(
    state: &DaemonState,
    raw: RawConversation,
    workspace_name: Option<&str>,
    observed_updated_ms: Option<i64>,
) -> Result<ImportResultDto, String> {
    let outcome = import_raw_inner(state, raw, workspace_name, observed_updated_ms, false)?;
    commit_index(state, &outcome.indexable)?;
    Ok(outcome.dto)
}

/// 按扩展名选择 adapter（plan §10.5）。
pub(crate) fn parse_by_extension(path: &Path) -> Result<RawConversation, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jsonl" | "ndjson" => ch_adapter_jsonl::parse_file(path).map_err(|e| storage_err(e)),
        _ => ch_adapter_markdown::parse_file(path).map_err(|e| storage_err(e)),
    }
}

/// workspace 归并（复用 identity-resolver，plan §4.3）。
pub(crate) fn resolve_workspace(
    repo: &ch_storage::Repository,
    name: Option<&str>,
    path: &Path,
) -> Result<Option<String>, String> {
    let Some(name) = name else {
        return Ok(None);
    };
    let parent_path = path.parent().map(|p| p.to_string_lossy().into_owned());
    let mut candidate = ch_identity_resolver::SourceWorkspaceCandidate::new(name);
    candidate.canonical_path = parent_path;

    let known: Vec<_> = repo
        .list_workspaces()
        .map_err(|e| storage_err(e))?
        .into_iter()
        .map(|ws| ch_identity_resolver::IdentityKey {
            workspace_id: ws.id,
            display_name: ws.display_name,
            manifest_id: None,
            git_remote: ws.git_remote,
            git_common_dir: ws.git_common_dir,
            canonical_path: ws.canonical_path,
            filesystem_id: None,
        })
        .collect();

    let resolution = ch_identity_resolver::resolve(&candidate, &known);
    match resolution {
        ch_identity_resolver::Resolution::AutoMerge(m) => Ok(Some(m.workspace_id)),
        ch_identity_resolver::Resolution::NeedsConfirmation {
            candidate: Some(m), ..
        } => Ok(Some(m.workspace_id)),
        _ => {
            let mut ws = ch_domain::Workspace::new(name);
            ws.canonical_path = path.parent().map(|p| p.to_string_lossy().into_owned());
            let id = repo.upsert_workspace(&ws).map_err(|e| storage_err(e))?;
            Ok(Some(id))
        }
    }
}

/// 各来源「未导入新内容」计数（导入按钮红点数据源）。
///
/// 判定口径与列表页一致（imported_flag：未导入或源有更新 = 新）。
/// discover 全量但只读不写，属于同步级别的重活 → run_blocking。
#[tauri::command]
pub(crate) async fn sources_new_count(
    state: tauri::State<'_, DaemonState>,
) -> Result<serde_json::Value, String> {
    run_blocking(move || sources_new_count_inner(&state))
}

fn sources_new_count_inner(state: &DaemonState) -> Result<serde_json::Value, String> {
    let home = std::env::var("HOME").map_err(|_| "no HOME".to_string())?;
    let ctx = import_ctx(state);
    let mut map = serde_json::Map::new();
    let mut total = 0u64;
    for src in source_table(&home) {
        let items = match (src.discover)() {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(provider = src.provider_id, error = %e, "discover failed");
                continue;
            }
        };
        // 与面板/菜单同口径（imported_flag 含活跃宽限）
        let n = items
            .iter()
            .filter(|it| !imported_flag(&ctx, src.provider_id, &it.session_id, Some(it.src_ms)))
            .count() as u64;
        map.insert(src.stat_key.to_string(), serde_json::json!(n));
        total += n;
    }
    map.insert("total".into(), serde_json::json!(total));
    Ok(serde_json::Value::Object(map))
}

/// HOME 环境变量互斥：改动 HOME 的测试必须串行（cargo 默认并行）。
/// 跨模块共享（lib.rs 的 auto_sync 空环境测试同样改 HOME）。
#[cfg(test)]
pub(crate) static HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// RAII：临时切换 HOME 并在退出时恢复。
#[cfg(test)]
pub(crate) struct HomeGuard(String);

#[cfg(test)]
impl Drop for HomeGuard {
    fn drop(&mut self) {
        std::env::set_var("HOME", &self.0);
    }
}

#[cfg(test)]
pub(crate) fn set_home(dir: &std::path::Path) -> HomeGuard {
    let prev = std::env::var("HOME").unwrap_or_default();
    std::env::set_var("HOME", dir);
    HomeGuard(prev)
}

#[cfg(test)]
mod new_count_tests {
    use super::*;

    #[test]
    fn sources_new_count_empty_home_is_zero() {
        // 空环境：无来源可发现 → total = 0（红点灭）
        let _lock = HOME_LOCK.lock().expect("home lock");
        let state = DaemonState::open_in_memory().expect("state open");
        let dir = tempfile::TempDir::new().expect("tempdir creation failed");
        let _home = set_home(dir.path());
        let v = sources_new_count_inner(&state).expect("count");
        assert_eq!(v.get("total"), Some(&serde_json::json!(0)));
    }
}

/// Cursor 三处存储的端到端回归（2026-12 用户报告「最近 Cursor 收集的数据明显少了」）：
/// 旧版 `state.vscdb` 的分块会话头、Cursor 3.x 的 agent-host 守护进程会话、
/// cursor-agent CLI / ACP 会话都应经 auto_sync 入库，且幂等、能跟着源增量更新。
#[cfg(test)]
mod cursor_sync_tests {
    use super::*;
    use ch_adapter_cursor::test_support::{AgentStore, LegacySession};
    use ch_daemon::{DaemonState, DaemonStateConfig};
    use ch_domain::{Conversation, Event, EventType, Message};

    /// Agent 会话夹具的创建时间基准（Unix 毫秒）。
    const TS: i64 = 1_797_000_000_000;

    /// 把文件修改时间固定到指定毫秒：Agent 会话库的新鲜度判定看库文件 mtime。
    fn set_mtime(path: &std::path::Path, at_ms: i64) {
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

    fn conv_by_source(state: &DaemonState, sid: &str) -> Conversation {
        let repo = state.repo.lock().expect("repo lock");
        repo.find_conversation_by_source("prov_cursor", sid)
            .expect("query failed")
            .unwrap_or_else(|| panic!("conversation {sid} should exist"))
    }

    fn messages_of(state: &DaemonState, conv_id: &str) -> Vec<Message> {
        state
            .repo
            .lock()
            .expect("repo lock")
            .list_messages(conv_id)
            .expect("query failed")
    }

    fn events_of(state: &DaemonState, conv_id: &str) -> Vec<Event> {
        state
            .repo
            .lock()
            .expect("repo lock")
            .list_events(conv_id)
            .expect("query failed")
    }

    /// Cursor 3.x IDE 会话：一轮提问 → 思考 → 助手正文 → 一次 Shell 调用。
    fn ide_store() -> AgentStore {
        let mut store = AgentStore::new("题库补全");
        store.context_tool("call-1", "Shell", r#"{"command":"ls banks"}"#, "java basic");
        store
            .user_turn("/goal 给我丰富题库", "m1", TS)
            .thinking("先看现有题库。", TS + 10, TS + 500)
            .assistant("我先看一下目录。", TS + 500, TS + 900)
            .tool(1, "call-1", TS + 1000, TS + 1500)
            .finish();
        store
    }

    /// cursor-agent CLI / ACP 会话（Orca 等宿主驱动）：`turns` 轮一问一答。
    fn acp_store(turns: usize) -> AgentStore {
        let mut store = AgentStore::new("可行性评估");
        for i in 0..turns {
            let at = TS + 10_000 + i as i64 * 1000;
            store
                .user_turn(&format!("ACP 提问 {i}"), &format!("a{i}"), at)
                .assistant(&format!("ACP 回答 {i}"), at + 100, at + 200)
                .finish();
        }
        store
    }

    #[test]
    fn auto_sync_cursor_imports_all_three_stores_and_follows_updates() {
        let _lock = HOME_LOCK.lock().expect("home lock");
        let home = tempfile::TempDir::new().expect("tempdir failed");
        let _home_guard = set_home(home.path());
        let data = tempfile::TempDir::new().expect("tempdir failed");
        let state = DaemonState::open(DaemonStateConfig {
            data_dir: data.path().to_path_buf(),
            ..Default::default()
        })
        .expect("state open");

        // 旧版 state.vscdb：会话头分块存放
        ch_adapter_cursor::test_support::write_legacy_state(
            home.path(),
            &[LegacySession::new("legacy-chunked", "知识库工具优化")
                .say("旧版提问", "2026-10-28T08:35:11.161Z")
                .say("旧版回答", "2026-10-28T08:35:13.621Z")],
            1,
        );
        let ide_db = ide_store().write_daemon(
            &home.path().join(".grok/agent-host-daemon/sessions"),
            "ide-1",
            TS + 2000,
        );
        let acp_dir = home.path().join(".cursor/acp-sessions/acp-1");
        let acp_db = acp_store(1).write_cli(&acp_dir, "acp-1");
        set_mtime(&ide_db, TS + 2000);
        set_mtime(&acp_db, TS + 20_000);

        let v1 = auto_sync_inner(&state, None).expect("sync");
        assert_eq!(v1.get("cursor_imported"), Some(&serde_json::json!(3)));
        assert_eq!(v1.get("cursor_skipped"), Some(&serde_json::json!(0)));

        let legacy = conv_by_source(&state, "legacy-chunked");
        assert_eq!(legacy.title.as_deref(), Some("知识库工具优化"));
        assert_eq!(
            messages_of(&state, &legacy.id).len(),
            2,
            "分块会话头解析得出消息"
        );

        let ide = conv_by_source(&state, "ide-1");
        assert_eq!(ide.title.as_deref(), Some("题库补全"));
        let ide_messages = messages_of(&state, &ide.id);
        assert_eq!(
            ide_messages.len(),
            2,
            "用户提问 + 助手正文；思考与工具调用是事件"
        );
        assert_eq!(
            ide_messages[0].content_text.as_deref(),
            Some("/goal 给我丰富题库")
        );
        let events = events_of(&state, &ide.id);
        assert_eq!(
            events
                .iter()
                .filter(|e| e.event_type == EventType::Thinking)
                .count(),
            1
        );
        let shell = events
            .iter()
            .find(|e| e.event_type == EventType::CommandCompleted)
            .expect("shell event");
        assert_eq!(shell.summary.as_deref(), Some("ls banks"));
        assert_eq!(
            shell
                .payload_json
                .as_ref()
                .and_then(|p| p["output"].as_str()),
            Some("java basic")
        );

        let acp = conv_by_source(&state, "acp-1");
        assert_eq!(acp.title.as_deref(), Some("可行性评估"));
        assert_eq!(messages_of(&state, &acp.id).len(), 2);

        // 幂等：源没变，全部跳过
        let v2 = auto_sync_inner(&state, None).expect("sync 2");
        assert_eq!(v2.get("cursor_imported"), Some(&serde_json::json!(0)));
        assert_eq!(v2.get("cursor_skipped"), Some(&serde_json::json!(3)));

        // 列表口径：三条都已导入
        let ictx = import_ctx(&state);
        let sessions = ch_adapter_cursor::discover_all(home.path());
        assert_eq!(sessions.len(), 3);
        assert!(sessions.iter().all(|s| imported_flag(
            &ictx,
            "prov_cursor",
            &s.session_id,
            s.updated_at_ms
        )));

        // 增量：ACP 会话继续（库更新）→ 只重导它，新的一轮追加进来
        std::fs::remove_file(&acp_db).expect("remove store");
        let acp_db = acp_store(2).write_cli(&acp_dir, "acp-1");
        set_mtime(&acp_db, TS + 40_000);
        let v3 = auto_sync_inner(&state, None).expect("sync 3");
        assert_eq!(v3.get("cursor_imported"), Some(&serde_json::json!(1)));
        assert_eq!(v3.get("cursor_skipped"), Some(&serde_json::json!(2)));
        assert_eq!(
            messages_of(&state, &acp.id).len(),
            4,
            "追加的一轮入库，原有消息不动"
        );
    }

    /// 旧版会话的占位标题（源侧没有会话名）不能通过「源侧改名」同步刷进库：
    /// 那会把解析时用首条用户消息兜底的标题覆盖成「Cursor 会话 (N 条消息)」。
    #[test]
    fn sync_keeps_stored_title_when_source_has_no_name() {
        let _lock = HOME_LOCK.lock().expect("home lock");
        let home = tempfile::TempDir::new().expect("tempdir failed");
        let _home_guard = set_home(home.path());
        let data = tempfile::TempDir::new().expect("tempdir failed");
        let state = DaemonState::open(DaemonStateConfig {
            data_dir: data.path().to_path_buf(),
            ..Default::default()
        })
        .expect("state open");
        ch_adapter_cursor::test_support::write_legacy_state(
            home.path(),
            &[LegacySession::new("unnamed-1", "")
                .say("没有会话名的提问", "2026-10-28T08:35:11.161Z")],
            256,
        );

        auto_sync_inner(&state, None).expect("sync");
        assert_eq!(
            conv_by_source(&state, "unnamed-1").title.as_deref(),
            Some("没有会话名的提问")
        );
        auto_sync_inner(&state, None).expect("sync 2");
        assert_eq!(
            conv_by_source(&state, "unnamed-1").title.as_deref(),
            Some("没有会话名的提问"),
            "占位标题不参与改名同步"
        );
    }
}

/// 源侧标题改名传播（title sync）回归：dsh 会话在源侧重命名后，
/// 即使 mtime 未前移（staleness 跳过重解析），threadock 侧 title 也应跟随；
/// 用户自定义重命名（user_title）永远保留并以 effective_title 优先展示。
#[cfg(test)]
mod title_sync_tests {
    use super::*;
    use ch_daemon::{DaemonState, DaemonStateConfig};

    /// 把会话文件 mtime 固定到指定时刻（同一测试内共用一个时刻，
    /// 保证第二次同步「不 stale」走跳过分支而非重导入）。
    fn freeze_mtime(file: &std::path::Path, at: std::time::SystemTime) {
        let f = std::fs::File::options()
            .write(true)
            .open(file)
            .expect("open for mtime");
        f.set_times(std::fs::FileTimes::new().set_modified(at))
            .expect("set mtime");
    }

    fn write_dsh_session(
        home: &std::path::Path,
        sid: &str,
        title: &str,
        at: std::time::SystemTime,
    ) {
        let dir = home.join(".dsh/sessions/-tmp-proj").join(sid);
        std::fs::create_dir_all(&dir).expect("mkdir failed");
        let file = dir.join("session.jsonl");
        let lines = format!(
            concat!(
                r#"{{"type":"session","version":0,"id":"{sid}","createdAt":1788601901335,"delegationDepth":0}}"#,
                "\n",
                r#"{{"type":"session/title","seq":2,"time":1788601902997,"data":{{"title":"{title}","messageSeqs":[1],"source":{{"kind":"fallback"}}}}}}"#,
                "\n",
                r#"{{"type":"user/message","seq":1,"time":1788601902996,"data":{{"content":[{{"type":"text","text":"内容 {sid}"}}],"role":"user","id":"m-{sid}-1"}}}}"#,
                "\n",
                r#"{{"type":"assistant/message","seq":3,"time":1788601903709,"data":{{"message":{{"role":"assistant","content":[{{"type":"text","text":"回复 {sid}"}}],"source":{{"kind":"model","provider":"p","model":"deepseek-v4-flash"}},"id":"m-{sid}-2"}}}}}}"#,
            ),
            sid = sid,
            title = title,
        );
        std::fs::write(&file, lines).expect("write session failed");
        freeze_mtime(&file, at);
    }

    fn conv_by_source(state: &DaemonState, sid: &str) -> ch_domain::Conversation {
        let repo = state.repo.lock().expect("repo lock");
        repo.find_conversation_by_source("prov_deepseek-harness", sid)
            .expect("query failed")
            .unwrap_or_else(|| panic!("conversation {sid} should exist"))
    }

    #[test]
    fn sync_propagates_source_rename_preserving_user_title() {
        let _lock = HOME_LOCK.lock().expect("home lock");
        let home = tempfile::TempDir::new().expect("tempdir failed");
        let _home_guard = set_home(home.path());
        let data = tempfile::TempDir::new().expect("tempdir failed");
        let state = DaemonState::open(DaemonStateConfig {
            data_dir: data.path().to_path_buf(),
            ..Default::default()
        })
        .expect("state open");

        // 第一次同步：导入两个 dsh 会话（A 将设自定义重命名，B 保持默认）
        let frozen_at = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
        write_dsh_session(home.path(), "session-a", "原始标题A", frozen_at);
        write_dsh_session(home.path(), "session-b", "原始标题B", frozen_at);
        let v1 = auto_sync_inner(&state, None).expect("first sync");
        assert_eq!(v1.get("deepseek_imported"), Some(&serde_json::json!(2)));
        assert_eq!(v1.get("titles_synced"), Some(&serde_json::json!(0)));

        // 用户在 threadock 给 A 自定义重命名
        let conv_a = conv_by_source(&state, "session-a");
        {
            let repo = state.repo.lock().expect("repo lock");
            repo.set_user_title(&conv_a.id, Some("我的自定义名"))
                .expect("set user title");
        }

        // 源侧把 A、B 都重命名（mtime 冻结回同一时刻 → staleness 判定跳过重解析）
        write_dsh_session(home.path(), "session-a", "源侧新标题A", frozen_at);
        write_dsh_session(home.path(), "session-b", "源侧新标题B", frozen_at);

        let v2 = auto_sync_inner(&state, None).expect("second sync");
        assert_eq!(
            v2.get("deepseek_imported"),
            Some(&serde_json::json!(0)),
            "mtime 未变不应重导入"
        );
        assert_eq!(
            v2.get("titles_synced"),
            Some(&serde_json::json!(2)),
            "两条源侧改名都应传播"
        );

        // B（无自定义）：title 跟随源侧
        let conv_b = conv_by_source(&state, "session-b");
        assert_eq!(conv_b.title.as_deref(), Some("源侧新标题B"));
        assert_eq!(conv_b.user_title, None);
        assert_eq!(conv_b.effective_title(), "源侧新标题B");

        // A（有自定义）：title 仍跟随源侧刷新，但展示以自定义优先
        let conv_a2 = conv_by_source(&state, "session-a");
        assert_eq!(
            conv_a2.title.as_deref(),
            Some("源侧新标题A"),
            "源标题应同步"
        );
        assert_eq!(
            conv_a2.user_title.as_deref(),
            Some("我的自定义名"),
            "自定义重命名必须保留"
        );
        assert_eq!(conv_a2.effective_title(), "我的自定义名");

        // 第三次同步：标题未再变化 → 不产生新的传播
        let v3 = auto_sync_inner(&state, None).expect("third sync");
        assert_eq!(v3.get("titles_synced"), Some(&serde_json::json!(0)));
    }

    /// 源侧真正更新（mtime 前移）时走重导入路径：upsert 本就覆盖 title、
    /// 保留 user_title；titles_synced 不重复计数（该路径不算改名传播）。
    #[test]
    fn stale_reimport_refreshes_title_via_upsert() {
        let _lock = HOME_LOCK.lock().expect("home lock");
        let home = tempfile::TempDir::new().expect("tempdir failed");
        let _home_guard = set_home(home.path());
        let data = tempfile::TempDir::new().expect("tempdir failed");
        let state = DaemonState::open(DaemonStateConfig {
            data_dir: data.path().to_path_buf(),
            ..Default::default()
        })
        .expect("state open");

        let frozen_at = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
        write_dsh_session(home.path(), "session-c", "旧标题C", frozen_at);
        assert!(
            auto_sync_inner(&state, None)
                .expect("first sync")
                .get("deepseek_imported")
                == Some(&serde_json::json!(1))
        );
        let conv = conv_by_source(&state, "session-c");
        {
            let repo = state.repo.lock().expect("repo lock");
            repo.set_user_title(&conv.id, Some("自定义C"))
                .expect("set user title");
        }

        // 源侧重命名 + mtime 前移到「现在」（stale → 重解析 → upsert 覆盖 title）
        let file = home
            .path()
            .join(".dsh/sessions/-tmp-proj/session-c/session.jsonl");
        let content = std::fs::read_to_string(&file)
            .expect("read failed")
            .replace("旧标题C", "新标题C（源侧更新）");
        std::fs::write(&file, content).expect("write failed");

        let v = auto_sync_inner(&state, None).expect("second sync");
        assert_eq!(
            v.get("deepseek_imported"),
            Some(&serde_json::json!(1)),
            "stale 应重导入"
        );
        let conv2 = conv_by_source(&state, "session-c");
        assert_eq!(conv2.title.as_deref(), Some("新标题C（源侧更新）"));
        assert_eq!(
            conv2.user_title.as_deref(),
            Some("自定义C"),
            "重导入也必须保留 user_title"
        );
        assert_eq!(conv2.effective_title(), "自定义C");
    }
}

/// dsh 外部导入镜像（session-import）回归：镜像不进发现结果、不被同步导入；
/// 存量误导入数据由 dsh_ext_cleanup 清理（原生会话保留）。
#[cfg(test)]
mod dsh_ext_tests {
    use super::*; // HOME_LOCK / set_home 已上移到模块顶层（pub(crate)）
    use ch_daemon::{DaemonState, DaemonStateConfig};

    fn write_session(home: &std::path::Path, dir_name: &str, marker: bool) {
        let dir = home.join(".dsh/sessions/-tmp-proj").join(dir_name);
        std::fs::create_dir_all(&dir).expect("mkdir failed");
        let marker_line = r#"{"type":"session-import/source","seq":1,"time":1788607545294,"data":{"provider":"zcode","sourceId":"sess_orig","sourcePath":"/x/.zcode/cli/db/db.sqlite"}}"#;
        let lines = format!(
            concat!(
                r#"{{"type":"session","version":0,"id":"{id}","createdAt":1788601901335,"delegationDepth":0}}"#,
                "\n",
                r#"{{"type":"session/title","seq":2,"time":1788601902997,"data":{{"title":"{title}","messageSeqs":[1],"source":{{"kind":"fallback"}}}}}}"#,
                "\n",
                r#"{{"type":"user/message","seq":1,"time":1788601902996,"data":{{"content":[{{"type":"text","text":"内容"}}],"role":"user","id":"m-1"}}}}"#,
            ),
            id = dir_name,
            title = if marker {
                "外部镜像标题"
            } else {
                "原生会话标题"
            },
        );
        let body = if marker {
            // 镜像：来源事件插在会话头之后（真实布局：seq 0 请求头、seq 1 来源事件）
            let mut l: Vec<String> = lines.split('\n').map(String::from).collect();
            l.insert(1, marker_line.to_string());
            l.join("\n")
        } else {
            lines
        };
        std::fs::write(dir.join("session.jsonl"), body).expect("write failed");
    }

    #[test]
    fn sync_skips_ext_mirrors_and_cleanup_removes_legacy() {
        let _lock = HOME_LOCK.lock().expect("home lock");
        let home = tempfile::TempDir::new().expect("tempdir failed");
        let _home_guard = set_home(home.path());
        let data = tempfile::TempDir::new().expect("tempdir failed");
        let state = DaemonState::open(DaemonStateConfig {
            data_dir: data.path().to_path_buf(),
            ..Default::default()
        })
        .expect("state open");

        // 原生会话 + 两类外部镜像（ext-zcode 目录、无前缀但带来源事件的异常文件）
        write_session(home.path(), "session-native", false);
        write_session(home.path(), "ext-zcode-sess_orig", true);
        write_session(home.path(), "session-odd-marker", true);

        let v = auto_sync_inner(&state, None).expect("sync");
        assert_eq!(
            v.get("deepseek_imported"),
            Some(&serde_json::json!(1)),
            "只导入原生会话"
        );
        {
            let repo = state.repo.lock().expect("repo lock");
            let mirrors: Vec<String> = repo
                .list_conversation_sources()
                .expect("sources")
                .into_iter()
                .filter(|(pid, _)| pid == "prov_deepseek-harness")
                .map(|(_, sid)| sid)
                .collect();
            assert_eq!(mirrors, vec!["session-native".to_string()]);
        }

        // 存量清理：模拟早期版本已误导入的镜像行 → dsh_ext_cleanup 删除、原生保留
        {
            let repo = state.repo.lock().expect("repo lock");
            let mut ext = ch_domain::Conversation::new(
                ch_domain::Provider::DeepSeekHarness,
                "ext-zcode-sess_legacy",
            );
            ext.title = Some("误导入的镜像".into());
            repo.upsert_conversation(&ext).expect("upsert failed");
            repo.record_import_states(
                "prov_deepseek-harness",
                &[("ext-zcode-sess_legacy".into(), Some(1))],
            )
            .expect("record");
        }
        let n = dsh_ext_cleanup(&state).expect("cleanup");
        assert_eq!(n, 1, "存量镜像应被清理");
        {
            let repo = state.repo.lock().expect("repo lock");
            let sources: Vec<String> = repo
                .list_conversation_sources()
                .expect("sources")
                .into_iter()
                .filter(|(pid, _)| pid == "prov_deepseek-harness")
                .map(|(_, sid)| sid)
                .collect();
            assert_eq!(
                sources,
                vec!["session-native".to_string()],
                "清理后只剩原生会话"
            );
            assert!(
                !repo
                    .import_state_map("prov_deepseek-harness")
                    .expect("state")
                    .contains_key("ext-zcode-sess_legacy"),
                "镜像 import_state 一并清理"
            );
        }
    }

    /// 合成 sun 会话（写入临时 ~/.sun/sessions）。
    fn write_sun_session(sessions_dir: &std::path::Path, id: &str, imported: bool) {
        let mut meta = format!(
            r#"{{"seq":0,"ts":"2026-11-07T06:54:02.180Z","type":"session/meta","id":"{id}","title":"sun 会话 {id}","mode":"coding","cwd":"/tmp/p","model":"qwen/qwen-flash","createdAt":"2026-11-07T06:54:02.180Z""#
        );
        if imported {
            meta.push_str(r#","importedThrough":3"#);
        }
        meta.push('}');
        let body = format!(
            "{meta}\n{{\"seq\":1,\"ts\":\"2026-11-07T06:54:02.239Z\",\"type\":\"user/message\",\"text\":\"你好\",\"source\":\"user\"}}\n"
        );
        std::fs::write(sessions_dir.join(format!("{id}.jsonl")), body).expect("write failed");
    }

    /// sun 接入 auto_sync：原生会话导入、importedThrough 镜像排除、重跑幂等。
    #[test]
    fn auto_sync_sun_imports_and_skips_mirrors() {
        let _lock = HOME_LOCK.lock().expect("home lock");
        let home = tempfile::TempDir::new().expect("tempdir failed");
        let _home_guard = set_home(home.path());
        // SUN_HOME 优先级高于 HOME：清掉以防本机环境泄漏进测试
        std::env::remove_var("SUN_HOME");
        let data = tempfile::TempDir::new().expect("tempdir failed");
        let state = DaemonState::open(DaemonStateConfig {
            data_dir: data.path().to_path_buf(),
            ..Default::default()
        })
        .expect("state open");

        let sessions = home.path().join(".sun/sessions");
        std::fs::create_dir_all(&sessions).expect("mkdir failed");
        write_sun_session(&sessions, "20261107-01native", false);
        write_sun_session(&sessions, "20261107-02mirror", true);

        let v = auto_sync_inner(&state, None).expect("sync");
        assert_eq!(
            v.get("sun_imported"),
            Some(&serde_json::json!(1)),
            "只导入原生会话"
        );
        // 幂等：重跑无新增
        let v2 = auto_sync_inner(&state, None).expect("sync2");
        assert_eq!(v2.get("sun_imported"), Some(&serde_json::json!(0)));
        // 镜像不入库
        let repo = state.repo.lock().expect("repo lock");
        let sun: Vec<String> = repo
            .list_conversation_sources()
            .expect("sources")
            .into_iter()
            .filter(|(pid, _)| pid == "prov_sun-harness")
            .map(|(_, sid)| sid)
            .collect();
        assert_eq!(sun, vec!["20261107-01native".to_string()]);
    }
}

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
        let sessions = ch_adapter_workbuddy::discover_sessions(home.path().join(".workbuddy"))
            .expect("discover");
        assert_eq!(sessions.len(), 2);
        assert!(sessions.iter().all(|s| imported_flag(
            &ictx,
            "prov_workbuddy",
            &s.session_id,
            s.mtime_ms
        )));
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
        assert_eq!(
            conv_a.title.as_deref(),
            Some("索引库标题"),
            "索引库标题优先于文件内标题"
        );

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
        assert_eq!(
            v2.get("titles_synced"),
            Some(&serde_json::json!(1)),
            "索引库改名应传播"
        );
        let conv_a2 = conv_by_source(&state, "wb-a");
        assert_eq!(conv_a2.title.as_deref(), Some("WorkBuddy 里改的名"));
        assert_eq!(
            conv_a2.user_title.as_deref(),
            Some("我的名字"),
            "threadock 侧自定义标题保留"
        );
        assert_eq!(conv_a2.effective_title(), "我的名字");
    }

    /// 索引库暂时不可读（被删 / 损坏）时，发现层标题兜底为文件内 ai-title；
    /// 该兜底（title_from_index=false）绝不参与改名比对——否则会把用户在
    /// WorkBuddy 里改过的名刷回成 AI 标题（反刷回规则，见 SourceSync discover 的门控）。
    #[test]
    fn auto_sync_workbuddy_keeps_stored_title_when_index_unreadable() {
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

        let root = home.path().join(".workbuddy");
        // 文件内 AI 标题 ≠ 索引库标题
        write_workbuddy_session(home.path(), "wb-a", Some("文件里的 AI 标题"));
        ch_adapter_workbuddy::test_support::write_index(
            &root,
            "('wb-a','/Users/me/proj','u','索引库标题',NULL,NULL,1,1,NULL,'local')",
        );

        // 1. 首次导入：取索引库标题
        let v1 = auto_sync_inner(&state, None).expect("sync");
        assert_eq!(v1.get("workbuddy_imported"), Some(&serde_json::json!(1)));
        assert_eq!(
            conv_by_source(&state, "wb-a").title.as_deref(),
            Some("索引库标题"),
            "索引库标题优先于文件内标题"
        );

        // 2. 源侧改名仍生效（前置条件，与改名传播测试一致）
        ch_adapter_workbuddy::test_support::exec_index(
            &root,
            "UPDATE sessions SET custom_title = 'WorkBuddy 里改的名' WHERE id = 'wb-a';",
        );
        let v2 = auto_sync_inner(&state, None).expect("sync 2");
        assert_eq!(
            v2.get("titles_synced"),
            Some(&serde_json::json!(1)),
            "索引库改名应传播"
        );
        assert_eq!(
            conv_by_source(&state, "wb-a").title.as_deref(),
            Some("WorkBuddy 里改的名")
        );

        // 3. 索引库变得不可读（删库）：转录 mtime 未变 → 跳过分支；
        //    发现层标题退回文件内 ai-title，但 title_from_index=false → title: None
        std::fs::remove_file(root.join("workbuddy.db")).expect("remove index");
        let v3 = auto_sync_inner(&state, None).expect("sync 3");
        assert_eq!(
            v3.get("workbuddy_imported"),
            Some(&serde_json::json!(0)),
            "转录未变不应重导入"
        );
        assert_eq!(v3.get("workbuddy_skipped"), Some(&serde_json::json!(1)));
        assert_eq!(
            v3.get("titles_synced"),
            Some(&serde_json::json!(0)),
            "索引不可读时兜底标题不得参与改名比对"
        );

        // 4. 关键断言：已存的改名仍在——若去掉 title_from_index 门控，
        //    兜底 ai-title 会经 title sync 把库里标题覆盖回「文件里的 AI 标题」
        assert_eq!(
            conv_by_source(&state, "wb-a").title.as_deref(),
            Some("WorkBuddy 里改的名"),
            "索引不可读时已存标题不得被文件内 ai-title 刷回"
        );
    }

    #[test]
    fn workbuddy_root_resolution_order() {
        let _lock = HOME_LOCK.lock().expect("home lock");
        let home = tempfile::TempDir::new().expect("tempdir failed");
        let _home_guard = set_home(home.path());
        clear_workbuddy_env();
        let base = home.path().to_string_lossy().into_owned();

        assert_eq!(
            workbuddy_root(&base),
            format!("{base}/.workbuddy"),
            "缺省 ~/.workbuddy"
        );
        assert_eq!(
            workbuddy_home().expect("home"),
            format!("{base}/.workbuddy")
        );
        std::env::set_var("WORKBUDDY_DATA_FOLDER_NAME", "wb-alt");
        assert_eq!(
            workbuddy_root(&base),
            format!("{base}/wb-alt"),
            "目录名可改"
        );
        std::env::set_var("CODEBUDDY_CONFIG_DIR", "/tmp/cb");
        assert_eq!(
            workbuddy_root(&base),
            "/tmp/cb",
            "CODEBUDDY_CONFIG_DIR 次之"
        );
        std::env::set_var("WORKBUDDY_CONFIG_DIR", "  /tmp/wb  ");
        assert_eq!(
            workbuddy_root(&base),
            "/tmp/wb",
            "WORKBUDDY_CONFIG_DIR 最高，且两端空白忽略"
        );
        std::env::set_var("WORKBUDDY_CONFIG_DIR", "   ");
        assert_eq!(workbuddy_root(&base), "/tmp/cb", "空白值视为未设置");
        clear_workbuddy_env();
    }
}

#[cfg(test)]
mod backlog_e2e_tests {
    use super::*;
    use ch_daemon::{DaemonState, DaemonStateConfig};

    /// 真实环境回归（手动跑）：拷贝真实 app 库 + 真实 HOME 源，
    /// 验证配额修复后积压的未导入会话能被消化。
    /// cargo test --lib backlog -- --ignored --nocapture
    #[test]
    #[ignore = "依赖本机真实 ~/.zcode 数据与 app 库副本，CI 不跑"]
    fn sync_consumes_backlog_on_real_copy() {
        let app_db = std::path::PathBuf::from(std::env::var("HOME").expect("unexpected None"))
            .join("Library/Application Support/com.threadock.desktop/threadock.db");
        if !app_db.exists() {
            panic!("本机无真实 app 库，跳过语义不适用");
        }
        let dir = tempfile::TempDir::new().expect("tempdir creation failed");
        std::fs::copy(&app_db, dir.path().join("threadock.db")).expect("file I/O failed");
        let state = DaemonState::open(DaemonStateConfig {
            data_dir: dir.path().to_path_buf(),
            ..Default::default()
        })
        .expect("state open");

        let before = sources_new_count_inner(&state).expect("count before");
        // 带进度回调：断言单调不减、最终 done、current==total
        let mut events: Vec<(u64, u64, String)> = Vec::new();
        let v = auto_sync_inner_with(&state, None, &mut |done, total, detail| {
            events.push((done, total, detail.to_string()));
        })
        .expect("sync");
        let after = sources_new_count_inner(&state).expect("count after");
        assert!(!events.is_empty(), "至少应有一次进度回报");
        assert_eq!(
            events.last().expect("unexpected None").2,
            "done",
            "最后一条必须是完成回报"
        );
        for w in events.windows(2) {
            assert!(w[1].0 >= w[0].0, "进度 current 必须单调不减");
            assert!(w[1].1 >= w[0].1, "total 只随来源发现递增（渐进预估）");
        }
        let (d, t, _) = events.last().expect("unexpected None");
        assert!(*d <= *t, "完成时 current 不得超过 total（失败导入会小于）");
        // 同步返回值自带剩余计数（红点瞬时刷新数据源），应与独立计数一致
        assert!(v.get("new_counts").is_some(), "new_counts 必须存在");
        let nt = v
            .get("new_total")
            .and_then(|x| x.as_u64())
            .expect("new_total");
        let after_total = after.get("total").and_then(|x| x.as_u64()).unwrap_or(0);
        assert_eq!(nt, after_total, "new_total 应与独立计数 total 一致");
        println!("before={before}");
        println!("sync={v}");
        println!("after={after}");
        let before_total = before.get("total").and_then(|t| t.as_u64()).unwrap_or(0);
        let after_total = after.get("total").and_then(|t| t.as_u64()).unwrap_or(0);
        let imported = v
            .get("zcode_imported")
            .and_then(|t| t.as_u64())
            .unwrap_or(0);
        // 有积压时本轮必须消化（不再被 take(lim) 截断挡住）
        if before_total > 0 {
            assert!(
                imported > 0,
                "backlog {before_total} 存在时本轮必须导入，实际 {imported}"
            );
            assert!(
                after_total < before_total,
                "未导入计数必须下降: {before_total} -> {after_total}"
            );
        }
    }
}
