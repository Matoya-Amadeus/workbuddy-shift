import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { sessionActionLabels } from "@/lib/switch-account-summary";
import type { VscodeSession } from "@/lib/types";

import { buildGroups, SessionCopyTab } from "./session-copy-tab";

/**
 * 会话动作「用词落地」的最后一段：`title` 这一跳。
 *
 * 分工说明（重要）：
 * - 用词本身（VS Code「复制」/ IDE「迁移」）由 `sessionActionLabels` 决定，用例在
 *   `src/lib/switch-account-summary.test.ts`；
 * - 这份文件覆盖**标题真的渲染出来**（prop → markup）。此前开关标题是硬编码
 *   「复制会话到目标账号」，IDE 侧无论如何都显示「复制」；
 * - 弹窗本体（`client-switch-account-dialog.tsx`）无法在这里渲染：Radix `DialogContent`
 *   走 Portal，`renderToStaticMarkup` 下产出空串（实测 0 字节），因此「弹窗把
 *   `copyPanelTitle` 传给 `title`」这一跳靠单一调用点 + 评审保证，不谎称被用例覆盖。
 */
describe("SessionCopyTab", () => {
  const baseProps = {
    loading: false,
    hint: "提示",
    hasCopyable: true,
    enabled: false,
    onEnabledChange: () => {},
    groups: [],
    selected: new Set<string>(),
    onToggleSession: () => {},
    onToggleGroup: () => {},
    collapsed: new Set<string>(),
    onToggleCollapsed: () => {},
  };

  function render(title: string): string {
    return renderToStaticMarkup(createElement(SessionCopyTab, { ...baseProps, title }));
  }

  it("标题按传入值渲染（IDE 侧「迁移会话到目标账号」）", () => {
    const html = render(sessionActionLabels("codebuddy-ide").copyPanelTitle);
    expect(html).toContain("迁移会话到目标账号");
    expect(html).not.toContain("复制会话到目标账号");
    // 开关的无障碍名跟着标题走，读屏用户听到的也是「迁移」。
    expect(html).toContain('aria-label="迁移会话到目标账号"');
  });

  it("VS Code 侧仍是「复制会话到目标账号」", () => {
    const html = render(sessionActionLabels("vscode").copyPanelTitle);
    expect(html).toContain("复制会话到目标账号");
    expect(html).not.toContain("迁移");
  });

  it("不可处理时禁用开关并渲染告警态提示", () => {
    const html = renderToStaticMarkup(
      createElement(SessionCopyTab, {
        ...baseProps,
        title: "迁移会话到目标账号",
        hasCopyable: false,
        hint: "当前账号暂无可迁移的会话（无含正文的历史）",
      }),
    );
    expect(html).toContain("当前账号暂无可迁移的会话");
    expect(html).toContain("data-disabled");
  });
});

describe("buildGroups", () => {
  function session(overrides: Partial<VscodeSession> & { id: string }): VscodeSession {
    return {
      workspaceHash: "455fd57e000000000000000000000000",
      title: `会话 ${overrides.id}`,
      updatedAt: 1_700_000_000_000,
      type: "craft",
      hasHistory: true,
      ...overrides,
    };
  }

  it("新库会话有 spaceName 时显示真实空间名", () => {
    const groups = buildGroups([
      session({
        id: "a",
        store: "db",
        cwd: "F:\\myWorkspace\\TraeProjects\\workbuddy-shift",
        spaceId: "uri-v1:file:///F%3A/myWorkspace/TraeProjects/workbuddy-shift",
        spaceName: "workbuddy-shift",
      }),
    ]);

    expect(groups).toHaveLength(1);
    expect(groups[0].label).toBe("workbuddy-shift");
  });

  it("新库会话没有 spaceName 时回退 cwd 最后一段目录名", () => {
    const groups = buildGroups([
      session({ id: "a", store: "db", cwd: "F:\\myWorkspace\\JavBoss\\" }),
    ]);

    expect(groups[0].label).toBe("JavBoss");
  });

  it("旧目录树反查到真实目录名时显示目录名", () => {
    const groups = buildGroups([
      session({
        id: "old",
        workspaceHash: "9a471842000000000000000000000000",
        workspaceName: "JavBoss",
      }),
    ]);

    expect(groups[0].label).toBe("JavBoss");
  });

  it("旧目录树没有名称字段时仍按「工作区 #N」兜底", () => {
    const groups = buildGroups([
      session({ id: "old", workspaceHash: "9a471842000000000000000000000000", updatedAt: 10 }),
      session({ id: "new", workspaceHash: "455fd57e000000000000000000000000", updatedAt: 20 }),
    ]);

    expect(groups.map((group) => group.label)).toEqual(["工作区 #1", "工作区 #2"]);
    expect(groups.map((group) => group.hash.slice(0, 8))).toEqual(["455fd57e", "9a471842"]);
  });

  it("同组多条会话取第一条可用的真实名称", () => {
    const groups = buildGroups([
      session({
        id: "a",
        updatedAt: 20,
        store: "db",
        cwd: "F:\\myWorkspace\\TraeProjects\\workbuddy-shift",
        spaceName: null,
      }),
      session({
        id: "b",
        updatedAt: 10,
        store: "db",
        cwd: "F:\\myWorkspace\\TraeProjects\\workbuddy-shift",
        spaceName: "workbuddy-shift",
      }),
    ]);

    expect(groups).toHaveLength(1);
    expect(groups[0].label).toBe("workbuddy-shift");
  });

  it("spaceName 是客户端生成的临时空间名时过滤并回退「工作区 #1」（ISS-01）", () => {
    const groups = buildGroups([
      session({
        id: "a",
        store: "db",
        cwd: "",
        spaceName: "20261205145652-y1rm9lu9",
      }),
    ]);

    expect(groups).toHaveLength(1);
    expect(groups[0].label).toBe("工作区 #1");
  });

  it("spaceName 是真实项目名时原样显示（ISS-01）", () => {
    const groups = buildGroups([
      session({ id: "a", store: "db", cwd: "", spaceName: "真实项目" }),
    ]);

    expect(groups).toHaveLength(1);
    expect(groups[0].label).toBe("真实项目");
  });

  it("生成名 spaceName 被过滤后仍可从 cwd 末段找到真实目录名（ISS-01）", () => {
    const groups = buildGroups([
      session({
        id: "a",
        store: "db",
        cwd: "F:\\myWorkspace\\TraeProjects\\真实项目\\",
        spaceName: "20261205145652-y1rm9lu9",
      }),
    ]);

    expect(groups[0].label).toBe("真实项目");
  });
});
