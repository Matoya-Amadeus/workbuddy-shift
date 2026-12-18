import { describe, expect, it } from "vitest";

import { KEEPALIVE_CLICK_COOLDOWN_MS } from "./keepalive-now-result";
import { clickCooldownSeconds, keepaliveButtonState, refreshActionCopy } from "./keepalive-cooldown";

/**
 * R14 T18：冷却从「请求发出」开始，打开/取消确认框都不进入冷却。
 *
 * 四条用例对应验收里的四个动作；第 5 条锁「请求中优先于冷却文案」。
 */
describe("keepaliveButtonState：续期按钮的冷却状态机", () => {
  const base = { coolingDown: false, cooldownSeconds: 0, disabled: false, otherBusy: false };
  const scopeLabel = "当前档位（3 个账号）";

  it("打开确认框：不进入冷却，按钮仍可点（取消前不改状态）", () => {
    const state = keepaliveButtonState({ ...base, busy: false, scopeLabel });
    expect(state.phase).toBe("idle");
    expect(state.disabled).toBe(false);
  });

  it("取消确认框：按钮立即可用（这是旧实现的回归点）", () => {
    // 旧实现点开就走 `setCooldownSeconds(30)`，取消后这里会是 cooling+disabled。
    const state = keepaliveButtonState({ ...base, busy: false, scopeLabel });
    expect(state.disabled).toBe(false);
    expect(state.label).toBe(`续期${scopeLabel}`);
  });

  it("确认后请求发出：进入运行态，按钮置灰并显示「续期中…」", () => {
    const state = keepaliveButtonState({ ...base, busy: true, scopeLabel });
    expect(state.phase).toBe("running");
    expect(state.disabled).toBe(true);
    expect(state.label).toBe("续期中…");
  });

  it("冷却中再确认：请求中优先，仍显示「续期中…」而不是倒计时", () => {
    const state = keepaliveButtonState({
      ...base,
      busy: true,
      coolingDown: true,
      cooldownSeconds: 30,
      scopeLabel,
    });
    expect(state.phase).toBe("running");
    expect(state.label).toBe("续期中…");
    expect(state.ariaLabel).toBe("续期中…");
  });

  it("请求结束后的静默期：置灰并给剩余秒数，到期自动恢复", () => {
    const cooling = keepaliveButtonState({
      ...base,
      busy: false,
      coolingDown: true,
      cooldownSeconds: 17,
      scopeLabel,
    });
    expect(cooling.phase).toBe("cooling");
    expect(cooling.disabled).toBe(true);
    expect(cooling.label).toBe("续期（17 秒）");
    expect(cooling.ariaLabel).toBe("续期：17 秒后可再次点击");
  });
});

describe("clickCooldownSeconds：毫秒常量 → 秒状态", () => {
  /**
   * R14 实机复核抓到的真实缺陷（commit 77297b50）：组件把 `KEEPALIVE_CLICK_COOLDOWN_MS`
   * （30_000**毫秒**）直接写进按**秒**走钟的状态，按钮于是显示「续期（30000 秒）」，
   * 可点时间被推迟到 8 小时后。这条用例把单位换算钉在纯函数上，组件只负责调用。
   */
  it("默认取 KEEPALIVE_CLICK_COOLDOWN_MS，换算结果是 30 秒（不是 30000）", () => {
    expect(clickCooldownSeconds()).toBe(30);
    expect(clickCooldownSeconds(KEEPALIVE_CLICK_COOLDOWN_MS)).toBe(30);
  });

  it("非法 / 非正数按 0 处理，不会把按钮永久置于冷却", () => {
    expect(clickCooldownSeconds(Number.NaN)).toBe(0);
    expect(clickCooldownSeconds(0)).toBe(0);
    expect(clickCooldownSeconds(-1_000)).toBe(0);
  });

  it("不足 1 秒的零头向上取整，避免显示「0 秒」却还被禁用", () => {
    expect(clickCooldownSeconds(1)).toBe(1);
    expect(clickCooldownSeconds(29_500)).toBe(30);
  });
});

describe("refreshActionCopy：刷新按钮的两档文案", () => {
  it("国内版：签到并刷新 / 已签到并刷新 / 仅刷新积分 / 积分已刷新", () => {
    expect(refreshActionCopy("cn")).toEqual({
      visibleLabel: "签到并刷新",
      successTitle: "已签到并刷新",
      refreshOnlyLabel: "仅刷新积分",
      creditsDoneTitle: "积分已刷新",
    });
  });

  it("国际版（#119 起签到已支持）：与国内版一致，也有签到与仅刷新积分次级动作", () => {
    expect(refreshActionCopy("ai")).toEqual({
      visibleLabel: "签到并刷新",
      successTitle: "已签到并刷新",
      refreshOnlyLabel: "仅刷新积分",
      creditsDoneTitle: "积分已刷新",
    });
  });
});
