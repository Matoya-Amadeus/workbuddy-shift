import { describe, expect, it } from "vitest";

/**
 * ISS-05（issue #95）「仅刷新积分」入口的**源码级回归锁**。
 *
 * 沿用 `refresh-parallel.guard.test.ts` 的口径：本仓 vitest 是 `environment: "node"`、
 * 没有 jsdom / @testing-library，`useAccountsPage`（store + 多个信号 hooks + toast）挂不起来，
 * 真正能锁的只有纯逻辑与源码形状。这里锁四条语义：
 *
 * 1. 主按钮默认点击仍然走签到（`onRefreshCredits` 仍调 `checkinAll`）；
 * 2. 「仅刷新积分」分支不碰签到：不调 `checkinAll`、不改 `checkinAllRunning`，只刷积分；
 * 3. 工具栏次级入口禁用只看积分在途（`creditsRefreshing`），不看签到忙态 `busy`，
 *    文案取自 `refreshActionCopy`，两档均渲染（#119 起国际版也支持签到）；
 * 4. 主路径提示顺序：积分提示在 `creditsRun` 回来之后、签到整轮 notify 之前。
 */
const PAGE_SOURCE = (
  import.meta.glob("./hooks/use-accounts-page.ts", {
    query: "?raw",
    import: "default",
    eager: true,
  }) as Record<string, string>
)["./hooks/use-accounts-page.ts"];

const TOOLBAR_SOURCE = (
  import.meta.glob("./components/account-list-toolbar.tsx", {
    query: "?raw",
    import: "default",
    eager: true,
  }) as Record<string, string>
)["./components/account-list-toolbar.tsx"];

/** 次级入口的展示块（2026-12-11 从工具栏抽成独立组件，避免工具栏越过 500 行门禁）。 */
const MENU_SOURCE = (
  import.meta.glob("./components/refresh-only-menu.tsx", {
    query: "?raw",
    import: "default",
    eager: true,
  }) as Record<string, string>
)["./components/refresh-only-menu.tsx"];

function sliceBody(source: string, startMarker: string, endMarker: string): string {
  const start = source.indexOf(startMarker);
  expect(start).toBeGreaterThan(-1);
  const end = source.indexOf(endMarker, start);
  expect(end).toBeGreaterThan(start);
  return source.slice(start, end);
}

describe("ISS-05：仅刷新积分入口（源码级回归锁）", () => {
  it("主按钮默认点击仍走签到：onRefreshCredits 仍调 checkinAll", () => {
    const body = sliceBody(
      PAGE_SOURCE,
      "async function onRefreshCredits()",
      "\n  async function onRefreshCreditsOnly()",
    );
    expect(body).toContain("await api.checkinAll(");
  });

  it("仅刷新分支不碰签到：不调 checkinAll、不改 checkinAllRunning，只 await refreshCredits(ids)", () => {
    const body = sliceBody(
      PAGE_SOURCE,
      "async function onRefreshCreditsOnly()",
      "\n  function onSwitchCodebuddyCli",
    );
    expect(body).not.toContain("checkinAll");
    expect(body).not.toContain("checkinAllRunning");
    expect(body).toContain("const creditsRun = refreshCredits(ids);");
    expect(body).toContain("await creditsRun;");
  });

  it("工具栏次级入口：禁用只看积分在途、不看 busy；文案取 copy；两档均渲染", () => {
    // #119 起国际版也支持签到，主按钮同样会顺带签到，次级动作不再限定国内版。
    const start = TOOLBAR_SOURCE.indexOf("<RefreshOnlyMenu");
    expect(start).toBeGreaterThan(-1);
    const end = TOOLBAR_SOURCE.indexOf("/>", start);
    expect(end).toBeGreaterThan(start);
    const block = TOOLBAR_SOURCE.slice(start, end);
    // 次级按钮/菜单项的禁用表达式：只看刷新在途，签到整轮进行中仍可点。
    expect(block).toContain("<RefreshOnlyMenu");
    expect(block).toContain("disabled={refreshDisabled || creditsRefreshing}");
    expect(block).not.toContain("busy");
    // 文案单一来源（`refreshActionCopy`）在抽出去的展示块里。
    expect(MENU_SOURCE).toContain("refreshActionCopy(variant).refreshOnlyLabel");
    expect(MENU_SOURCE).toContain("disabled={disabled}");
  });

  it("提示顺序：积分提示在 creditsRun 回来之后、签到 notify 之前", () => {
    const body = sliceBody(
      PAGE_SOURCE,
      "async function onRefreshCredits()",
      "\n  async function onRefreshCreditsOnly()",
    );
    const creditsDone = body.indexOf("await creditsRun;");
    const toastAt = body.indexOf("toast.success(");
    const notifyAt = body.indexOf("notify(title,");
    expect(creditsDone).toBeGreaterThan(-1);
    expect(toastAt).toBeGreaterThan(creditsDone);
    expect(notifyAt).toBeGreaterThan(toastAt);
  });
});
