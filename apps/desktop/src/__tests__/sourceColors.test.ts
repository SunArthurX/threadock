// 来源配色契约：颜色表（PROVIDER_META）里的每个来源都必须有对应的 CSS 徽章配色与主题变量，
// 否则会话列表 / 搜索结果里的来源徽章会没有颜色（v1.9.0 时 Sun 与 WorkBuddy 就漏过）。
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { PROVIDER_META } from "../ops-types";

const css = readFileSync(join(process.cwd(), "src/styles.css"), "utf-8");

describe("来源配色契约", () => {
  it("颜色表里的每个来源都有主题变量与徽章样式", () => {
    for (const key of Object.keys(PROVIDER_META)) {
      expect(css, `styles.css 缺少 --c-${key}`).toContain(`--c-${key}:`);
      expect(css, `styles.css 缺少 .badge.source.${key}`).toContain(`.badge.source.${key}`);
    }
  });

  it("通用语义样式用语义色，不借用来源色变量", () => {
    // 成功提示 / 同步完成 / 新鲜度等语义样式必须用 --c-green，
    // 这样调整某个来源的颜色不会连带改变它们
    for (const selector of [
      ".toast-success .toast-icon {",
      ".toast-success {",
      ".sync-status.done .dot {",
      ".freshness-fresh {",
      ".status-cell.status-sync.done {",
    ]) {
      const line = css.split("\n").find((l) => l.startsWith(selector));
      expect(line, `styles.css 找不到规则 ${selector}`).toBeDefined();
      expect(line, `${selector} 应使用 var(--c-green)`).toContain("var(--c-green)");
    }
  });
});
