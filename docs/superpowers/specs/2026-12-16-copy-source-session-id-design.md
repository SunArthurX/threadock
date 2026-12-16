# 右键「复制原始 Session ID」设计

日期：2026-12-16 · 状态：已实施（同日，分支 `feature/workbuddy-adapter`）

## 背景与目标

threadock 里的每条会话都保存着来源工具自己的会话标识 `source_conversation_id`——
Claude Code 的 sessionId（`claude --resume <id>` 用的就是它）、Codex 的 rollout id、
Cursor 的 composer id、WorkBuddy 的转录 id 等。此前唯一的入口是 ⌘D 快捷键，且只作用于
当前选中的会话。目标：在会话右键菜单里加「复制原始 Session ID」，各来源通用。

## 设计

- **位置**：`ConvMenu.tsx` 的 `buildConvMenuItems`，紧跟「复制标题」之后、同一分组。
  普通列表（`ConversationList`）与搜索结果左栏（`SearchResultsPanel`）共用这个构建函数，
  两处行为一致。与「复制标题」相同，只在非「已删除」视图出现。
- **复制内容**：`source_conversation_id`；为空时回退 threadock 内部会话 id（与 ⌘D 一致）。
- **多选**：对全部选中会话各复制一行，按选中集合的顺序。
- **反馈**：toast 显示复制到的 ID（单条）或条数（多选）；失败提示与 ⌘D 相同。
- **实现**：复用既有 `copyToClipboard`（Tauri 下经 Rust 命令 `write_clipboard`）。
- **i18n**：中文为 key，新增 4 条文案同步补进英文词典（覆盖率测试要求）。

## 不做

- 不在详情页的消息上另加右键菜单；不改 ⌘D；不改后端。

## 测试与验收

- `ConvMenu` 单测：单条复制来源 ID、多选逐行、来源 ID 为空时回退内部 id、「已删除」视图无此项。
- 既有的菜单项枚举测试（`SearchResultsPanel.test.tsx`）同步加入新项。
- i18n 覆盖率测试、`tsc --noEmit`、eslint、全量前端测试通过。
