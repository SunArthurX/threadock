//! Threadock 桌面应用后端。
//!
//! 通过嵌入 DaemonState（plan §8.2 单点写者）访问数据层；应用入口 [`run`]。
//! 具体命令按域拆分在 [`commands`]（会话浏览 / 导入 / 治理 / 审计 / 导出）。

#![allow(clippy::redundant_closure)]

mod commands;
use commands::*;

use ch_daemon::{DaemonState, DaemonStateConfig};
use tauri::{Emitter, Manager};

// ── Tauri commands ──────────────────────────────────────────────────────

// ── Cursor / MiniMax 真实来源导入 ──────────────────────────────────────

// ── CodeAgentOps：指标采集与聚合查询（plan codeagent-ops M2）──────────

// ── M5：预算设置 ───────────────────────────────────────────────────────

// ── M10-M12：健康度 / 延迟 / Token 浪费 ────────────────────────────────

// ── M5：定价模型 ───────────────────────────────────────────────────────

// ── 应用启动 ────────────────────────────────────────────────────────────

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // dev 模式跑裸二进制、无 bundle icns，Dock 只会显示系统通用图标；
            // 运行时直接设 NSApplication 图标补上（发布包自带 icns，不走这段）
            #[cfg(all(target_os = "macos", debug_assertions))]
            {
                use objc2_app_kit::{NSApplication, NSImage};
                use objc2_foundation::{MainThreadMarker, NSData};

                if let Some(mtm) = MainThreadMarker::new() {
                    let png = include_bytes!("../icons/icon-1024x1024.png");
                    // SAFETY: bytes 指向编译期内嵌的静态 PNG，指针与长度始终有效
                    let applied = unsafe {
                        let data = NSData::initWithBytes_length(
                            mtm.alloc::<NSData>(),
                            png.as_ptr() as *const _,
                            png.len(),
                        );
                        NSImage::initWithData(mtm.alloc::<NSImage>(), &data).map(|icon| {
                            NSApplication::sharedApplication(mtm)
                                .setApplicationIconImage(Some(&icon));
                        })
                    };
                    match applied {
                        Some(_) => eprintln!("[dock-icon] dev Dock 图标已设置 ({}B)", png.len()),
                        None => eprintln!("[dock-icon] 设置失败：PNG 解码返回 None"),
                    }
                } else {
                    eprintln!("[dock-icon] 设置失败：不在主线程");
                }
            }

            // 日志：导入失败等 warn 输出到 stderr（此前静默，事故排查困难）
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::INFO)
                .with_target(false)
                .init();

            // 数据库放在 app data 目录（plan §9.6 布局）
            let data_dir = app
                .path()
                .app_data_dir()
                .expect("app data dir should be available");
            std::fs::create_dir_all(&data_dir).expect("create data dir");
            // 嵌入 DaemonState（plan §8.2 单点写者），统一持有 repo + search_index + raw_store
            let daemon_state = DaemonState::open(DaemonStateConfig {
                data_dir: data_dir.clone(),
                ..Default::default()
            })
            .expect("open daemon state");
            app.manage(daemon_state);

            // 索引 schema 迁移：旧索引缺 created_at_ms（时间倒序排序键）→
            // 后台全量重建灌回（一次性；期间搜索拿不到索引锁会短暂等待）
            {
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    let state = handle.state::<DaemonState>();
                    let outdated = state
                        .search_index
                        .lock()
                        .map(|idx| !idx.has_time_field())
                        .unwrap_or(false);
                    if outdated {
                        tracing::info!("旧版搜索索引 schema，后台全量重建中……");
                        match rebuild_index_inner(&state, &mut |_| {}) {
                            Ok(n) => tracing::info!("索引迁移完成：重灌 {n} 条消息"),
                            Err(e) => {
                                tracing::warn!("索引迁移失败（设置→存储→重建索引 可重试）：{e}")
                            }
                        }
                    }
                });
            }
            // MiniMax v2 元数据列化迁移：适配器改列优先后，一次性全量重导修正
            // 存量标题/父子关系（「分析前端页面数量」等 27 个会话标题被首条
            // 消息兜底顶替）。app_settings 标记只跑一次。
            {
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    let state = handle.state::<DaemonState>();
                    let done =
                        state.read_repo.lock().ok().and_then(|repo| {
                            repo.get_setting("minimax_col_migration").ok().flatten()
                        });
                    if done.is_none() {
                        tracing::info!("MiniMax 元数据列化迁移：全量重导中……");
                        match minimax_reimport_all(&state) {
                            Ok(n) => {
                                tracing::info!("MiniMax 重导完成：{n} 个会话");
                                if let Ok(repo) = state.repo.lock() {
                                    let _ = repo.set_setting("minimax_col_migration", "1");
                                }
                            }
                            Err(e) => {
                                tracing::warn!("MiniMax 重导失败（下次启动重试）：{e}")
                            }
                        }
                    }
                });
            }
            // Codex 注入过滤补全 + Claude Code 标题兜底：适配器修复后，一次性
            // 重导修正存量标题（codex 5 个被 <external_codex_apps_open_page>
            // 等注入事件顶替、claude-code 无 aiTitle 的会话显示「(无标题)」）。
            // app_settings 标记只跑一次。
            {
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    let state = handle.state::<DaemonState>();
                    let done = state.read_repo.lock().ok().and_then(|repo| {
                        repo.get_setting("title_fallback_migration").ok().flatten()
                    });
                    if done.is_none() {
                        tracing::info!("标题兜底迁移：codex/claude-code 存量标题重导中……");
                        match title_fallback_reimport_all(&state) {
                            Ok(n) => {
                                tracing::info!("标题兜底迁移完成：重导 {n} 个会话");
                                if let Ok(repo) = state.repo.lock() {
                                    let _ = repo.set_setting("title_fallback_migration", "1");
                                }
                            }
                            Err(e) => {
                                tracing::warn!("标题兜底迁移失败（下次启动重试）：{e}")
                            }
                        }
                    }
                });
            }
            // dsh 外部导入镜像清理：dsh 的 session-import 把 ZCode/Codex 等
            // 外部会话以 `ext-*` 镜像进 ~/.dsh，早期 dsh adapter 误将镜像导入
            // 为 dsh 会话（重复 + 错误归属）。适配器已在发现层排除；此处删除
            // 存量（本体由各来源 adapter 导入，不受影响）。app_settings 标记只跑一次。
            {
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    let state = handle.state::<DaemonState>();
                    let done =
                        state.read_repo.lock().ok().and_then(|repo| {
                            repo.get_setting("dsh_ext_import_cleanup").ok().flatten()
                        });
                    if done.is_none() {
                        match dsh_ext_cleanup(&state) {
                            Ok(n) => {
                                if n > 0 {
                                    tracing::info!("dsh 外部镜像清理：删除 {n} 条错误归属会话");
                                }
                                if let Ok(repo) = state.repo.lock() {
                                    let _ = repo.set_setting("dsh_ext_import_cleanup", "1");
                                }
                            }
                            Err(e) => {
                                tracing::warn!("dsh 外部镜像清理失败（下次启动重试）：{e}")
                            }
                        }
                    }
                });
            }
            // 全保真上下文回填：适配器升级（thinking/系统块事件化 + 放开 4096
            // 输出截断 + Claude 钩子附件去重 + Codex .jsonl.zst 补发现）后，
            // 一次性 replace 重导全部变更源会话，把历史对话被截断/被丢弃的
            // 上下文补齐。进度走 sync_progress 事件（顶部进度条）；完成后整库
            // 重建 tantivy 索引（replace 删除旧消息行 → 旧文档失效）。
            // app_settings 标记在全部完成后才写，中途退出下次启动续跑。
            {
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    let state = handle.state::<DaemonState>();
                    let done =
                        state.read_repo.lock().ok().and_then(|repo| {
                            repo.get_setting("full_fidelity_backfill").ok().flatten()
                        });
                    if done.is_none() {
                        tracing::info!(
                            "全保真上下文回填：全源重导中（thinking/完整输出/系统块）……"
                        );
                        let emit_handle = handle.clone();
                        let result = full_fidelity_backfill(&state, |done, total, detail| {
                            let _ = emit_handle.emit(
                                "sync_progress",
                                serde_json::json!({
                                    "current": done,
                                    "total": total,
                                    "detail": format!("补全上下文 {detail}"),
                                    "finished": false,
                                }),
                            );
                        });
                        match result {
                            Ok((ok, failed)) => {
                                tracing::info!("全保真回填完成：重导 {ok} 个会话（失败 {failed}）");
                                match rebuild_index_inner(&state, &mut |_| {}) {
                                    Ok(n) => tracing::info!("全保真回填：索引重建 {n} 条消息"),
                                    Err(e) => tracing::warn!(
                                        "全保真回填索引重建失败（设置→存储→重建索引 可重试）：{e}"
                                    ),
                                }
                                if let Ok(repo) = state.repo.lock() {
                                    let _ = repo.set_setting("full_fidelity_backfill", "1");
                                }
                                let _ = handle.emit(
                                    "sync_progress",
                                    serde_json::json!({
                                        "current": 1,
                                        "total": 1,
                                        "detail": "done",
                                        "finished": true,
                                    }),
                                );
                            }
                            Err(e) => tracing::warn!("全保真回填失败（下次启动重试）：{e}"),
                        }
                    }
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            live_tasks,
            live_transcript,
            list_workspaces,
            list_conversations,
            list_conversations_by_date,
            list_conversations_by_dir,
            list_child_conversations,
            list_messages,
            list_events,
            event_payload_full,
            conversation_context_usage,
            conversation_digest,
            get_conversation_detail,
            terminal_spawn,
            terminal_write,
            terminal_resize,
            terminal_kill,
            extract_knowledge,
            knowledge_get_stored,
            llm_extract_status,
            knowledge_xref,
            llm_config_get,
            llm_config_set,
            llm_test_connection,
            search,
            search_grouped,
            search_tree_hits,
            prompt_reuse_search,
            import_file,
            list_zcode_sessions,
            import_from_zcode,
            list_claude_code_sessions,
            import_from_claude_code,
            list_cursor_sessions,
            import_from_cursor,
            list_minimax_sessions,
            import_from_minimax,
            list_codex_sessions,
            import_from_codex,
            list_deepseek_sessions,
            import_from_deepseek,
            list_sun_sessions,
            import_from_sun,
            list_workbuddy_sessions,
            import_from_workbuddy,
            ops_sync,
            ops_overview,
            ops_by_provider,
            ops_by_model,
            ops_timeseries,
            ops_tool_toplist,
            ops_risky_calls,
            assets_sync,
            assets_list,
            automations_sync,
            automations_list,
            ops_cost_by_dir,
            ops_cache_stats,
            ops_anomalies,
            ops_agent_health,
            ops_latency_stats,
            ops_token_waste,
            ops_agent_benchmark,
            ops_weekly_report,
            get_conversation_by_source,
            audit_scan,
            audit_export_html,
            policy_list,
            policy_upsert,
            policy_delete,
            budget_get,
            budget_set,
            ops_month_usage,
            ops_pricing_get,
            ops_pricing_set,
            ops_cost_recalc,
            auto_sync,
            reset_all_data,
            cancel_sync,
            export_conversation,
            save_text_file,
            read_text_file,
            read_image_file,
            set_favorite,
            set_user_title,
            list_all_tags,
            get_conversation_note,
            set_conversation_note,
            add_tag,
            list_tags,
            app_setting_get,
            app_setting_set,
            ops_month_projection,
            ops_cache_trend,
            audit_scan_conversation,
            audit_finding_set_state,
            audit_finding_restore,
            audit_finding_states,
            governance_log_list,
            storage_stats,
            gc_raw_store,
            retention_apply,
            weekly_report_auto,
            set_archived,
            delete_conversation,
            restore_conversation,
            hard_delete_conversation,
            available_providers,
            rebuild_search_index,
            sources_new_count,
            ops_usage_summary,
            activity_stats,
            projects_overview,
            recent_user_prompts,
            list_reports,
            read_report,
            knowledge_extract_all,
            knowledge_base_list,
            backup_create,
            backup_restore,
            reset_range,
            reset_range_preview,
            reset_range_bounds,
            write_clipboard,
            saved_search_list,
            saved_search_upsert,
            saved_search_delete,
            workspace_merge,
            workspace_split,
            workspace_rename,
            workspace_source_links,
            conversation_raw,
            open_source_app,
            resume_command,
            resume_in_terminal,
            handoff_targets,
            handoff_conversations,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Threadock");
}

// ── 命令层测试（此前为 0 覆盖）──────────────────────────────────────────

#[cfg(test)]
mod e2e_journeys;

#[cfg(test)]
mod llm_journeys;

#[cfg(test)]
mod adapter_journeys;

#[cfg(test)]
mod api_doc_coverage;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_table_empty_home_is_empty() {
        // HOME 指向空目录：5 个来源都不存在 → 空描述表
        let dir = tempfile::TempDir::new().expect("tempdir creation failed");
        let home = dir.path().to_string_lossy().into_owned();
        assert!(source_table(&home).is_empty());
    }

    #[test]
    fn auto_sync_empty_home_reports_all_sources() {
        // 空环境完整跑一轮：全部来源 0 导入 0 跳过，JSON 键与旧版逐键一致（前端契约）
        // HOME 属进程级全局：与其他改 HOME 的同步测试互斥串行
        let _lock = commands::HOME_LOCK.lock().expect("home lock");
        let state = DaemonState::open_in_memory().expect("state open");
        let dir = tempfile::TempDir::new().expect("tempdir creation failed");
        std::env::set_var("HOME", dir.path());
        let v = auto_sync_inner(&state, None).expect("auto sync");
        assert_eq!(v.get("cancelled"), Some(&serde_json::json!(false)));
        for k in [
            "zcode",
            "claude_code",
            "cursor",
            "minimax",
            "codex",
            "deepseek",
            "sun",
            "workbuddy",
        ] {
            assert_eq!(
                v.get(format!("{k}_imported")),
                Some(&serde_json::json!(0)),
                "{k}_imported"
            );
            assert_eq!(
                v.get(format!("{k}_skipped")),
                Some(&serde_json::json!(0)),
                "{k}_skipped"
            );
        }
    }

    #[test]
    fn import_file_inner_roundtrip() {
        // 手动导入命令的最小闭环：markdown → 单事务入库 → 可查询
        let state = DaemonState::open_in_memory().expect("state open");
        let dir = tempfile::TempDir::new().expect("tempdir creation failed");
        let md = dir.path().join("s.md");
        std::fs::write(
            &md,
            "# 会话标题\n\n## User\n\n你好\n\n## Assistant\n\n世界\n",
        )
        .expect("file I/O failed");
        let r = import_file_inner(
            &state,
            md.to_str().expect("unexpected None"),
            Some("测试ws"),
        )
        .expect("import");
        assert!(r.messages >= 2, "should import 2+ messages");
        let repo = state.read_repo.lock().expect("mutex poisoned");
        assert_eq!(repo.count_conversations().expect("SQL execution failed"), 1);
        // 导入幂等：同文件再导一次仍是 1 条会话（内容 hash 去重）
        drop(repo);
        import_file_inner(
            &state,
            md.to_str().expect("unexpected None"),
            Some("测试ws"),
        )
        .expect("re-import");
        let repo = state.read_repo.lock().expect("mutex poisoned");
        assert_eq!(repo.count_conversations().expect("SQL execution failed"), 1);
    }
}
