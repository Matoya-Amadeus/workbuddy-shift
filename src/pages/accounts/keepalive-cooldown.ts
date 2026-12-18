/**
 * 「续期」按钮的冷却状态机（R14 T18，纯函数）。
 *
 * # 为什么单独一层
 *
 * 冷却时机此前是错的：`onKeepaliveClick` 里先 `setCooldownSeconds(30)` 再开确认框，
 * 于是**打开确认框就进入冷却**——用户点「取消」后按钮仍然灰 30 秒，看起来像卡死。
 * 正确时机是「确认之后、请求真正发出」（`keepaliveBusy` 变 true）才开始冷却。
 *
 * 把「按钮此刻该长什么样」抽成纯函数，四条用例（打开 / 取消 / 确认 / 冷却中再确认）
 * 可以在 node 环境逐条钉住，不必为了验一个 disabled 去挂整页。
 *
 * # 优先级
 *
 * 「请求进行中」**高于**「冷却中」：冷却只是防连点的静默期，请求还没回来时按钮必须
 * 说「续期中…」而不是「N 秒后可再点」——后者会让用户以为请求已经结束。
 */

import { KEEPALIVE_CLICK_COOLDOWN_MS } from "./keepalive-now-result";

export type KeepaliveButtonPhase = "idle" | "running" | "cooling";

export interface KeepaliveButtonInput {
  /** 请求进行中（`keepaliveBusy`）。最高优先级。 */
  busy: boolean;
  /** 是否在 30 秒静默期内。 */
  coolingDown: boolean;
  /** 剩余秒数（仅 `coolingDown` 时有意义）。 */
  cooldownSeconds: number;
  /** 业务上不可点（当前档位没有可续期账号）。 */
  disabled: boolean;
  /** 其它批量动作进行中（如刷新积分），同样不能开确认框。 */
  otherBusy: boolean;
  /** 按钮上的范围文案：`当前档位（5 个账号）`。 */
  scopeLabel: string;
}

export interface KeepaliveButtonState {
  phase: KeepaliveButtonPhase;
  disabled: boolean;
  /** 按钮可见文案（不含范围）。 */
  label: string;
  /** 完整可访问名。 */
  ariaLabel: string;
}

export function keepaliveButtonState(input: KeepaliveButtonInput): KeepaliveButtonState {
  if (input.busy) {
    return { phase: "running", disabled: true, label: "续期中…", ariaLabel: "续期中…" };
  }
  if (input.coolingDown) {
    const seconds = Math.max(0, input.cooldownSeconds);
    return {
      phase: "cooling",
      disabled: true,
      label: `续期（${seconds} 秒）`,
      ariaLabel: `续期：${seconds} 秒后可再次点击`,
    };
  }
  return {
    phase: "idle",
    disabled: input.disabled || input.otherBusy,
    label: `续期${input.scopeLabel}`,
    ariaLabel: `续期${input.scopeLabel}`,
  };
}

/**
 * 刷新按钮的文案（R14 T17）：国内版会顺带签到，写「签到并刷新」才对得上实际行为；
 * 国际版没有签到接口，保持「刷新积分」。两档的成功提示标题同步。
 *
 * `refreshOnlyLabel` 是国内版次级动作「仅刷新积分」的菜单文案；国际版没有签到接口，
 * 该项不渲染，留空串占位。
 */
export function refreshActionCopy(variant: "cn" | "ai"): {
  visibleLabel: string;
  successTitle: string;
  refreshOnlyLabel: string;
  creditsDoneTitle: string;
} {
  // 积分先回来就提示一条；两档文案一致，避免在 hook 里硬编码第二份。
  // #119 起国际版签到已支持：两档主按钮都是「签到并刷新」，次级动作都是「仅刷新积分」。
  const creditsDoneTitle = "积分已刷新";
  void variant;
  return { visibleLabel: "签到并刷新", successTitle: "已签到并刷新", refreshOnlyLabel: "仅刷新积分", creditsDoneTitle };
}

/**
 * 冷却状态的**秒**口径（R14 T18 收尾）。
 *
 * 状态机按「秒」走钟（每秒 `-1`，文案写 `N 秒后可再次点击`），而冷却时长常量
 * `KEEPALIVE_CLICK_COOLDOWN_MS` 是毫秒。commit 77297b50 直接把毫秒写进秒状态，
 * 实机结果是按钮显示「续期（30000 秒）」、可点时间被推迟到 8 小时后（R14 现场复核发现）。
 *
 * 换算只在这里做一次，组件只负责 `setCooldownSeconds(clickCooldownSeconds())`：
 * 之后无论是调时长还是改文案，单位都只有一个来源。
 */
export function clickCooldownSeconds(totalMs: number = KEEPALIVE_CLICK_COOLDOWN_MS): number {
  if (!Number.isFinite(totalMs) || totalMs <= 0) return 0;
  return Math.ceil(totalMs / 1000);
}
