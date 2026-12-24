import { describe, expect, it } from "vitest";

import type { RenewalAccountOwnership } from "@/lib/types";

import { clientSwitchPrecheck, switchClientLoginAction } from "./renewal-switch-precheck";

function entry(over?: Partial<RenewalAccountOwnership>): RenewalAccountOwnership {
  return {
    accountId: "acc",
    owner: "official_client",
    holder: "codebuddy_ide",
    generation: 1,
    allowed: false,
    reason: "official_client_owned",
    recovery: null,
    updatedAt: 1,
    ...over,
  } as RenewalAccountOwnership;
}

describe("clientSwitchPrecheck", () => {
  it("旧后端没有 switch 字段：不提前禁用（由执行闸门兜底）", () => {
    expect(clientSwitchPrecheck(entry(), "workbuddy")).toEqual({
      allowed: true,
      message: null,
      known: false,
    });
  });

  it("快照未加载（entry 缺失）：不提前禁用", () => {
    expect(clientSwitchPrecheck(undefined, "codebuddy_ide")).toEqual({
      allowed: true,
      message: null,
      known: false,
    });
  });

  it("后端判定不可切：原样采信 allowed 与 message", () => {
    const message =
      "该账号当前由 CodeBuddy IDE 持有，WorkBuddy 中尚未登录该账号：请在 WorkBuddy 中打开登录页，用该账号扫码登录一次。";
    const result = clientSwitchPrecheck(
      entry({
        switch: {
          workbuddy: { allowed: false, message },
          codebuddy_ide: { allowed: true, message: null },
        },
      }),
      "workbuddy",
    );
    expect(result).toEqual({ allowed: false, message, known: true });
  });

  it("workbuddy 与 codebuddy_ide 各自独立判定", () => {
    const item = entry({
      switch: {
        workbuddy: { allowed: false, message: "请在 WorkBuddy 中登录该账号一次" },
        codebuddy_ide: { allowed: true, message: null },
      },
    });
    expect(clientSwitchPrecheck(item, "workbuddy").allowed).toBe(false);
    expect(clientSwitchPrecheck(item, "codebuddy_ide")).toEqual({
      allowed: true,
      message: null,
      known: true,
    });
  });

  it("只有另一端的预检结论时：本端按未下发处理（不误禁用）", () => {
    const item = entry({
      switch: { workbuddy: { allowed: false, message: "x" } },
    });
    expect(clientSwitchPrecheck(item, "codebuddy_ide")).toEqual({
      allowed: true,
      message: null,
      known: false,
    });
  });

  it("被拦时的引导按钮：WorkBuddy / CodeBuddy IDE 各自对应的打开目标与文案", () => {
    expect(switchClientLoginAction("workbuddy")).toEqual({
      kind: "workbuddy",
      label: "在 WorkBuddy 中登录该账号",
    });
    expect(switchClientLoginAction("codebuddy_ide")).toEqual({
      kind: "codebuddy-ide",
      label: "在 CodeBuddy IDE 中登录该账号",
    });
  });
});
