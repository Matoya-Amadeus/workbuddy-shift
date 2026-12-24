/**
 * 切号弹窗的逐客户端预检（只读纯函数）。
 *
 * 结论完全来自后端 `renewal_ownership_snapshot` 条目的 `switch[client]`（core 与切号执行时
 * 的前置闸共用同一只读判定）：前端不根据 owner/holder 自行推导能不能切。
 *
 * 旧后端不下发 `switch` 字段（或快照尚未加载）时返回 `allowed=true, known=false`：
 * 不提前禁用按钮，保持原有「点击后由后端闸门报错」的行为，避免升级前端后把旧后端的可切
 * 账号误禁用。
 */

import type { RenewalAccountOwnership, RenewalSwitchClient } from "@/lib/types";

/** 切号弹窗打开时的逐客户端预检结论。 */
export interface ClientSwitchPrecheck {
  /** 是否可切。旧后端未下发预检结论时恒为 `true`（不提前禁用，由后端执行时兜底）。 */
  allowed: boolean;
  /** 后端给出的可直接展示原因（仅不可切时有值）。 */
  message: string | null;
  /** 后端是否真的下发了该客户端的预检结论。 */
  known: boolean;
}

export function clientSwitchPrecheck(
  entry: RenewalAccountOwnership | undefined,
  client: RenewalSwitchClient,
): ClientSwitchPrecheck {
  const check = entry?.switch?.[client];
  if (!check) return { allowed: true, message: null, known: false };
  return { allowed: check.allowed === true, message: check.message ?? null, known: true };
}

/** 「在客户端中登录该账号」按钮的目标客户端（与 `openClient` 的 kind 同字面量）。 */
export type SwitchClientOpenKind = "workbuddy" | "codebuddy-ide";

/** 切号被预检拦截时给用户的「去对应客户端原生登录一次」按钮动作。 */
export interface SwitchClientLoginAction {
  kind: SwitchClientOpenKind;
  label: string;
}

export function switchClientLoginAction(client: RenewalSwitchClient): SwitchClientLoginAction {
  return client === "workbuddy"
    ? { kind: "workbuddy", label: "在 WorkBuddy 中登录该账号" }
    : { kind: "codebuddy-ide", label: "在 CodeBuddy IDE 中登录该账号" };
}

/** 打开 / 聚焦客户端（`useClientOpen().onOpenClient` 兼容；返回是否真的已打开/聚焦）。 */
export type SwitchClientOpener = (kind: SwitchClientOpenKind) => Promise<boolean>;
