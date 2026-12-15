//! Adapter 修复轮集成旅程：Codex JS 工具桥会话走完整命令层链路——
//! 解析 → 标准化 → 入库 → 详情（事件挂到对应消息 + payload 带输出）→
//! 规则知识提取消费事件。与 e2e/llm 旅程互补：这里验证的是
//! 「修好的 Adapter 数据进库后在 GUI 后端可见什么」。

#![cfg(test)]

use ch_daemon::{DaemonState, DaemonStateConfig};
use ch_domain::EventType;

/// 合成一个新 schema 的 Codex 会话文件（JS 工具桥 + 输出 + wait 噪音）。
fn make_codex_session(dir: &std::path::Path) -> std::path::PathBuf {
    let f = dir.join("rollout-2026-08-20T10-00-00-integration.jsonl");
    let lines = [
        r#"{"timestamp":"2026-08-20T10:00:00.000Z","type":"session_meta","payload":{"id":"it-codex-1","cwd":"/tmp/proj"}}"#,
        r#"{"timestamp":"2026-08-20T10:00:01.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"审计图片素材库"}]}}"#,
        // JS 工具桥：exec + 输出配对
        r#"{"timestamp":"2026-08-20T10:00:03.000Z","type":"response_item","payload":{"type":"custom_tool_call","name":"exec","call_id":"cA","input":"const r=await tools.exec_command({cmd:\"printf 'Prompt entries: '; rg -c '.' prompts.md\",\"workdir\":\"/tmp/proj\"});text(r.output);"}}"#,
        r#"{"timestamp":"2026-08-20T10:00:05.000Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"cA","output":[{"type":"input_text","text":"Prompt entries: 520"}]}}"#,
        // wait 噪音（应被滤除）
        r#"{"timestamp":"2026-08-20T10:00:06.000Z","type":"response_item","payload":{"type":"function_call","name":"wait","arguments":"{}","call_id":"cW"}}"#,
        // 助手总结消息
        r#"{"timestamp":"2026-08-20T10:00:08.000Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"审计完成：520 条 prompt 全部就绪。"}]}}"#,
    ];
    std::fs::write(&f, lines.join("\n")).expect("file I/O failed");
    f
}

/// 旅程：JS 桥会话 → 入库 → 详情事件可读 + 挂在消息下 → 提取正常。
#[test]
fn journey_codex_js_bridge_import_to_detail() {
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

    // 1. 解析（修复后的 Adapter）
    let session_file = make_codex_session(dir.path());
    let raw = ch_adapter_codex::parse_session(&session_file).expect("parse codex session");
    assert_eq!(raw.events.len(), 1, "wait 噪音滤除后应只剩 exec 事件");

    // 2. 入库（命令层同款标准化 + 批量导入 + 索引提交）
    let dto =
        crate::commands::import_raw_to_state(&state, raw, Some("Codex"), None).expect("import");
    let conv_id = dto.conversation_id.clone();

    // 3. 详情：事件类型、摘要、payload 输出全链路可见
    let detail = tauri::async_runtime::block_on(crate::commands::get_conversation_detail(
        state.clone(),
        conv_id.clone(),
    ))
    .expect("detail");
    assert_eq!(detail.events.len(), 1);
    let ev = &detail.events[0];
    assert_eq!(
        ev.event_type, "command_completed",
        "输出配对后应为 Completed"
    );
    assert!(
        ev.summary
            .as_deref()
            .unwrap()
            .starts_with("printf 'Prompt entries"),
        "摘要应是命令本身：{:?}",
        ev.summary
    );
    assert!(
        ev.payload_json
            .as_deref()
            .unwrap()
            .contains("Prompt entries: 520"),
        "payload 应含配对输出"
    );

    // 4. 消息归属：user 消息（seq 较小）应挂该事件（GUI eventGrouping 同规则）
    let user_msg = detail
        .messages
        .iter()
        .find(|m| m.role == "user")
        .expect("user message");
    let assistant_msg = detail
        .messages
        .iter()
        .find(|m| m.role == "assistant")
        .expect("assistant message");
    // 事件时间在 user 之后、assistant 之前 → GUI 归属规则会挂到 user 名下
    //（归属按时间戳：序号是消息/事件两条独立流，不作依据）
    let ev_at = ev.created_at_ms.expect("event timestamp");
    assert!(ev_at > user_msg.created_at_ms.expect("user ts"));
    assert!(ev_at < assistant_msg.created_at_ms.expect("assistant ts"));

    // 5. 规则知识提取仍消费事件（命令进 commands 列表）
    let k = tauri::async_runtime::block_on(crate::commands::extract_knowledge_with(
        &state, None, conv_id, None,
    ))
    .expect("rule extract");
    assert!(
        k.commands.iter().any(|c| c.contains("printf")),
        "命令事件应进入知识提取的 commands：{:?}",
        k.commands
    );
}

/// 合成一个 DeepSeek Harness (dsh) 会话文件（标题演进 + bash 输出配对 + 未知工具降级）。
fn make_dsh_session(dir: &std::path::Path) -> std::path::PathBuf {
    let session_dir = dir.join("session-dsh-journey");
    std::fs::create_dir_all(&session_dir).expect("mkdir failed");
    let f = session_dir.join("session.jsonl");
    let lines = [
        r#"{"type":"session","version":0,"id":"session-dsh-journey","createdAt":1788601901335,"cwd":"/tmp/proj","delegationDepth":0}"#,
        r#"{"type":"session/title","seq":2,"time":1788601902997,"data":{"title":"初始标题","messageSeqs":[1],"source":{"kind":"fallback"}}}"#,
        r#"{"type":"user/message","seq":1,"time":1788601902996,"data":{"content":[{"type":"text","text":"跑一下测试"}],"role":"user","id":"dm-1"},"surfaceOp":"append"}"#,
        r#"{"type":"assistant/message","seq":3,"time":1788601903709,"data":{"message":{"role":"assistant","content":[{"type":"reasoning","text":"思考"},{"type":"text","text":"先跑 cargo test。"}],"source":{"kind":"model","provider":"deepseek-official","model":"deepseek-v4-flash"},"id":"dm-2"}}}"#,
        r#"{"type":"tool/call","seq":4,"time":1788602305674,"data":{"turn":2,"step":1,"callId":"cd1","name":"bash","arguments":"{\"command\":\"cargo test -p app\",\"workdir\":\"/tmp/proj\"}"}}"#,
        r#"{"type":"tool/result","seq":5,"time":1788602305833,"data":{"turn":2,"step":1,"message":{"source":{"kind":"tool","callId":"cd1"},"content":[{"type":"tool-result","toolCallId":"cd1","content":[{"type":"text","text":"test result: ok. 3 passed"}]}]}}}"#,
        r#"{"type":"tool/call","seq":6,"time":1788602400000,"data":{"turn":3,"step":1,"callId":"cd2","name":"mystery_tool","arguments":"{\"x\":1}"}}"#,
        r#"{"type":"session/title","seq":7,"time":1788602500000,"data":{"title":"源侧重命名","messageSeqs":[],"source":{"kind":"user"}}}"#,
    ];
    std::fs::write(&f, lines.join("\n")).expect("file I/O failed");
    f
}

/// 旅程：dsh 会话 → 入库 → 详情（标题取最后 title 事件、命令配对输出、未知工具降级）。
#[test]
fn journey_deepseek_harness_import_to_detail() {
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

    // 1. 解析
    let session_file = make_dsh_session(dir.path());
    let raw = ch_adapter_deepseek_harness::parse_session(&session_file).expect("parse dsh session");
    assert_eq!(
        raw.title.as_deref(),
        Some("源侧重命名"),
        "最后的 title 事件（含手动重命名）生效"
    );
    // 全保真：助手消息里的 reasoning 块转成 thinking 事件（追加在事件列表
    // 末尾，保证存量事件序号稳定），故工具事件 2 条 + thinking 1 条 = 3
    assert_eq!(
        raw.events.len(),
        3,
        "bash + 未知工具各 1 个事件，另加 1 条 thinking 事件"
    );
    assert_eq!(
        raw.events
            .iter()
            .filter(|e| e.event_type == EventType::Thinking)
            .count(),
        1,
        "reasoning 块应转成 1 条 thinking 事件"
    );

    // 2. 入库
    let dto = crate::commands::import_raw_to_state(&state, raw, Some("DeepSeek Harness"), None)
        .expect("import");
    let conv_id = dto.conversation_id.clone();

    // 3. 详情：标题 / provider / 命令完成 / 未知工具降级全链路可见
    let detail = tauri::async_runtime::block_on(crate::commands::get_conversation_detail(
        state.clone(),
        conv_id.clone(),
    ))
    .expect("detail");
    assert_eq!(detail.conversation.title.as_deref(), Some("源侧重命名"));
    assert_eq!(detail.conversation.provider, "deepseek-harness");
    assert_eq!(
        detail.events.len(),
        3,
        "详情事件 = 2 工具事件 + 1 thinking 事件"
    );
    assert!(
        detail.events.iter().any(|e| e.event_type == "thinking"),
        "thinking 事件应进详情（上下文插件展示用）"
    );
    let cmd = detail
        .events
        .iter()
        .find(|e| e.event_type == "command_completed")
        .expect("bash 事件配对输出后应 Completed");
    assert!(
        cmd.payload_json.as_deref().unwrap().contains("3 passed"),
        "payload 应含配对输出"
    );
    assert!(
        detail
            .events
            .iter()
            .any(|e| e.event_type == "tool_call_started"
                && e.payload_json.as_deref().unwrap().contains("mystery_tool")),
        "未知工具应降级为 ToolCallStarted 并保留原始名"
    );
}

/// 合成一个 Sun Harness 会话文件（标题演进 + bash 输出配对 + systemPrompt 保留）。
fn make_sun_session(dir: &std::path::Path) -> std::path::PathBuf {
    let f = dir.join("20261107-01journey.jsonl");
    let lines = [
        r#"{"seq":0,"ts":"2026-11-07T06:54:02.180Z","type":"session/meta","id":"20261107-01journey","title":"初始标题","mode":"coding","cwd":"/tmp/proj","model":"qwen/qwen-flash","createdAt":"2026-11-07T06:54:02.180Z"}"#,
        r#"{"seq":1,"ts":"2026-11-07T06:54:02.239Z","type":"user/message","text":"跑一下测试","source":"user"}"#,
        r#"{"seq":2,"ts":"2026-11-07T06:54:02.360Z","type":"request/header","model":"qwen/qwen-flash","systemPrompt":"You are sun-harness."}"#,
        r#"{"seq":3,"ts":"2026-11-07T06:54:03.597Z","type":"assistant/message","text":"","toolCalls":[{"id":"call_j1","name":"bash","arguments":"{\"command\":\"cargo test -p app\"}"}],"usage":{"inputTokens":100,"outputTokens":5},"model":"qwen/qwen-flash"}"#,
        r#"{"seq":4,"ts":"2026-11-07T06:54:03.600Z","type":"tool/result","callId":"call_j1","name":"bash","output":"test result: ok. 3 passed","isError":false,"durationMs":1200}"#,
        r#"{"seq":5,"ts":"2026-11-07T06:54:04.000Z","type":"assistant/message","text":"测试全绿。","toolCalls":[],"usage":{"inputTokens":10,"outputTokens":2},"model":"qwen/qwen-flash"}"#,
        r#"{"seq":6,"ts":"2026-11-07T06:55:00.000Z","type":"session/title","title":"源侧重命名"}"#,
    ];
    std::fs::write(&f, lines.join("\n")).expect("file I/O failed");
    f
}

/// 旅程：sun 会话 → 入库 → 详情（标题取最后 title 事件、命令配对输出、系统块保留）。
#[test]
fn journey_sun_harness_import_to_detail() {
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

    // 1. 解析：标题 / 消息 / 事件
    let session_file = make_sun_session(dir.path());
    let raw = ch_adapter_sun_harness::parse_session(&session_file).expect("parse sun session");
    assert_eq!(
        raw.title.as_deref(),
        Some("源侧重命名"),
        "最后的 title 事件生效"
    );
    assert_eq!(raw.messages.len(), 2, "user + assistant 正文各 1 条");
    assert_eq!(raw.events.len(), 2, "bash 1 条 + 末尾 systemPrompt 1 条");

    // 2. 入库
    let dto = crate::commands::import_raw_to_state(&state, raw, Some("Sun Harness"), None)
        .expect("import");
    let conv_id = dto.conversation_id.clone();

    // 3. 详情：标题 / provider / 命令完成 / 系统块全链路可见
    let detail = tauri::async_runtime::block_on(crate::commands::get_conversation_detail(
        state.clone(),
        conv_id.clone(),
    ))
    .expect("detail");
    assert_eq!(detail.conversation.title.as_deref(), Some("源侧重命名"));
    assert_eq!(detail.conversation.provider, "sun-harness");
    let cmd = detail
        .events
        .iter()
        .find(|e| e.event_type == "command_completed")
        .expect("bash 配对后应 Completed");
    assert!(
        cmd.payload_json.as_deref().unwrap().contains("3 passed"),
        "payload 应含配对输出"
    );
    assert!(
        detail.events.iter().any(|e| e.event_type == "system_block"),
        "systemPrompt 系统块应进详情（上下文插件展示用）"
    );
}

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
    let raw =
        ch_adapter_workbuddy::parse_session(&root, &session_file).expect("parse workbuddy session");
    assert_eq!(
        raw.title.as_deref(),
        Some("WorkBuddy 会话标题"),
        "索引库标题优先"
    );
    assert_eq!(raw.messages.len(), 2, "user + assistant 正文各 1 条");
    assert_eq!(
        raw.messages[0].text.as_deref(),
        Some("跑一下测试"),
        "提醒块不进正文"
    );
    assert_eq!(
        raw.events.len(),
        3,
        "命令 1 条 + system_block 1 条 + thinking 1 条"
    );

    // 2. 入库
    let dto =
        crate::commands::import_raw_to_state(&state, raw, Some("WorkBuddy"), None).expect("import");
    let conv_id = dto.conversation_id.clone();

    // 3. 详情：标题 / provider / 命令输出 / 思考 / 系统块全链路可见
    let detail = tauri::async_runtime::block_on(crate::commands::get_conversation_detail(
        state.clone(),
        conv_id.clone(),
    ))
    .expect("detail");
    assert_eq!(
        detail.conversation.title.as_deref(),
        Some("WorkBuddy 会话标题")
    );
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
        cmd.payload_json
            .as_deref()
            .unwrap_or_default()
            .contains("3 passed"),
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
