# 右键「复制原始 Session ID」实施计划

**Goal:** 会话右键菜单新增「复制原始 Session ID」，复制来源工具自己的会话标识，各来源通用。

**Spec:** `docs/superpowers/specs/2026-12-16-copy-source-session-id-design.md`

**Tech Stack:** React + TypeScript（`apps/desktop`，npm），vitest + testing-library。

所有命令在仓库根目录 `/Users/sunqingguang/Downloads/06.code/threadock` 执行，另有说明的除外。

---

### Task 1: 右键菜单项、英文词典、测试与 README

**Files:**
- Modify: `apps/desktop/src/ConvMenu.tsx`（菜单构建函数）
- Modify: `apps/desktop/src/i18n.en.ts`（英文词典）
- Modify: `apps/desktop/src/__tests__/SearchResultsPanel.test.tsx`（两处菜单项枚举）
- Create: `apps/desktop/src/__tests__/convMenuSessionId.test.tsx`
- Modify: `README.md`、`README.zh-CN.md`（右键菜单动作清单）

- [ ] **Step 1: 写失败的测试**

新建 `apps/desktop/src/__tests__/convMenuSessionId.test.tsx`：

```tsx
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
});
```

- [ ] **Step 2: 运行测试，确认失败**

Run: `cd apps/desktop && npx vitest run src/__tests__/convMenuSessionId.test.tsx`
Expected: 前三个用例 FAIL（找不到菜单项，`onClick` of `undefined`）；第四个用例通过

- [ ] **Step 3: 实现**

`apps/desktop/src/ConvMenu.tsx`：`import { showToast } from "./toast";` 之后加一行

```ts
import { copyToClipboard } from "./clipboard";
```

`buildConvMenuItems` 里「复制标题」那个 `items.push({ … group: 2 });` 之后、「交接」之前插入：

```ts
    items.push({
      icon: "🆔",
      label: isMulti ? t("复制 {__0__} 个原始 Session ID", { __0__: targetCount }) : t("复制原始 Session ID"),
      onClick: () => {
        // 原始 Session ID = 来源工具自己的会话标识（如 Claude Code 的 sessionId）；
        // 缺失时回退 threadock 内部 id，与 ⌘D 快捷键一致。多选时每行一个。
        const ids = targetIds.flatMap((id) => {
          const target = id === c.id ? c : conversations.find((x) => x.id === id);
          return target ? [target.source_conversation_id || target.id] : [];
        });
        void copyToClipboard(ids.join("\n")).then((r) => {
          if (r.ok) {
            showToast(
              isMulti
                ? t("✓ 已复制 {__0__} 个原始 Session ID", { __0__: ids.length })
                : t("✓ 已复制原始 Session ID：{__0__}", { __0__: ids[0] ?? "" }),
              "info",
              1800,
            );
          } else showToast(`✗ 复制失败：${r.error ?? t("未知错误")}`, "error", 2500);
        });
      },
      group: 2,
    });
```

`apps/desktop/src/i18n.en.ts`：`"复制标题": "Copy title",` 之后加四行

```ts
  "复制原始 Session ID": "Copy original session ID",
  "复制 {__0__} 个原始 Session ID": "Copy {__0__} original session IDs",
  "✓ 已复制原始 Session ID：{__0__}": "✓ Original session ID copied: {__0__}",
  "✓ 已复制 {__0__} 个原始 Session ID": "✓ {__0__} original session IDs copied",
```

`apps/desktop/src/__tests__/SearchResultsPanel.test.tsx` 两处枚举，都在 `"复制标题"` 之后加 `"复制原始 Session ID"`：

- 第 115 行附近的 `for (const expected of [...])` 列表
- 第 186 行附近的 `toEqual([...])` 精确列表

README 两份权威版本的右键菜单动作清单（列表当前已漏「复制标题」，一并补全）：

- `README.md`（约第 152 行）：`context menu (favorite / archive / pin / tag / delete)` →
  `context menu (favorite / archive / pin / tag / copy title / copy original session ID / delete)`
- `README.zh-CN.md`（约第 141 行）：`搜索左栏右键菜单(收藏 / 归档 / 置顶 / 加标签 / 删除)` →
  `搜索左栏右键菜单(收藏 / 归档 / 置顶 / 加标签 / 复制标题 / 复制原始 Session ID / 删除)`

- [ ] **Step 4: 运行检查，确认通过**

Run: `cd apps/desktop && npx vitest run src/__tests__/convMenuSessionId.test.tsx src/__tests__/SearchResultsPanel.test.tsx src/__tests__/i18n.test.ts`
Expected: 全部通过

Run: `cd apps/desktop && npx tsc --noEmit` 与 `npm run lint`
Expected: 无输出

Run: `cd apps/desktop && npm test`
Expected: 43 个文件、446 个用例通过（基线 42 / 442，新增一个文件 4 个用例）

- [ ] **Step 5: 提交**

```bash
git add apps/desktop/src/ConvMenu.tsx apps/desktop/src/i18n.en.ts apps/desktop/src/__tests__/SearchResultsPanel.test.tsx apps/desktop/src/__tests__/convMenuSessionId.test.tsx README.md README.zh-CN.md
git commit -m "feat(ui): 右键菜单支持复制原始 Session ID"
```

---

## 完成标准

- 右键任意会话（含搜索结果左栏）可见「复制原始 Session ID」，点击后剪贴板为该会话的来源会话标识；多选时每行一个。
- 前端全量测试、`tsc`、eslint、i18n 覆盖率通过。
