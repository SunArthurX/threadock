// 右键菜单「复制原始 Session ID」：复制来源工具自己的会话标识（source_conversation_id）。
import { beforeEach, describe, expect, it, vi } from "vitest";
import { buildConvMenuItems } from "../ConvMenu";
import type { Conversation } from "../types";

const copyMock = vi.fn();
vi.mock("../clipboard", () => ({ copyToClipboard: (text: string) => copyMock(text) }));
vi.mock("../toast", () => ({ showToast: vi.fn() }));

const conv = (id: string, source: string): Conversation => ({
  id, provider: "claude-code", source_conversation_id: source,
  title: `标题 ${id}`, user_title: null, status: null, model: null, completeness_score: null,
  workspace_id: null, started_at_ms: null, updated_at_ms: null, source_parent_id: null, child_count: 0,
});

const args = (c: Conversation, conversations: Conversation[], selectedIds: Set<string>) => ({
  conv: c, x: 10, y: 10, scope: "all" as const, pinned: new Set<string>(),
  onTogglePin: vi.fn(), selectedIds, conversations, openTagInput: vi.fn(),
});

const item = (c: Conversation, conversations: Conversation[], selectedIds: Set<string>) =>
  buildConvMenuItems(args(c, conversations, selectedIds)).find((i) => i.label.includes("原始 Session ID"))!;

describe("右键菜单：复制原始 Session ID", () => {
  beforeEach(() => {
    copyMock.mockReset();
    copyMock.mockResolvedValue({ ok: true });
  });

  it("单条：复制 source_conversation_id（如 Claude Code 的 sessionId），不是 threadock 内部 id", async () => {
    const c = conv("internal-1", "9d1f-claude-session-uuid");
    item(c, [c], new Set()).onClick();
    await vi.waitFor(() => expect(copyMock).toHaveBeenCalledWith("9d1f-claude-session-uuid"));
  });

  it("多选：每个选中会话一行，按选中集合顺序", async () => {
    const a = conv("a", "src-a");
    const b = conv("b", "src-b");
    item(a, [a, b], new Set(["a", "b"])).onClick();
    await vi.waitFor(() => expect(copyMock).toHaveBeenCalledWith("src-a\nsrc-b"));
  });

  it("来源 ID 为空时回退 threadock 内部 id（与 ⌘D 一致）", async () => {
    const c = conv("internal-9", "");
    item(c, [c], new Set()).onClick();
    await vi.waitFor(() => expect(copyMock).toHaveBeenCalledWith("internal-9"));
  });

  it("「已删除」视图不出现该项（与「复制标题」一致）", () => {
    const c = conv("internal-1", "src-1");
    const labels = buildConvMenuItems({ ...args(c, [c], new Set()), scope: "deleted" }).map((i) => i.label);
    expect(labels.some((l) => l.includes("原始 Session ID"))).toBe(false);
  });

  it("多选里已不在列表中的会话被跳过，只复制仍存在的", async () => {
    const a = conv("a", "src-a");
    item(a, [a], new Set(["a", "gone"])).onClick();
    await vi.waitFor(() => expect(copyMock).toHaveBeenCalledWith("src-a"));
  });
});
