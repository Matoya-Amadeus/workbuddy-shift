import { describe, expect, it } from "vitest";

import type { AccountMeta, CredentialConfig } from "@/lib/types";

import {
  credentialChipState,
  DECRYPTABLE_CREDENTIAL_HINT,
  DECRYPTABLE_CREDENTIAL_LABEL,
  ENCRYPTED_CREDENTIAL_HINT,
  ENCRYPTED_CREDENTIAL_LABEL,
  ENCRYPTED_CREDENTIAL_PROBE_FAILED_HINT,
  ENCRYPTED_CREDENTIAL_READ_OFF_HINT,
  RELOGIN_CONFIRMED_LABEL,
  RELOGIN_LABEL,
  RELOGIN_RECOVERY_HINT,
  RELOGIN_SESSION_REVOKED_LABEL,
  reloginChipState,
  TOKEN_EXPIRED_LABEL,
} from "./credential-state";

/**
 * 信封账号凭据 chip 的状态派生（R9-07）—— 讨论稿状态表的五条逐条钉住。
 *
 * 纯函数，不需要渲染：`status-chips.test.ts` 证明「推导结果真的渲染出来了」，
 * 这里证明「推导本身对」。两套测试都不引 jsdom。
 */

function account(overrides: Partial<AccountMeta> = {}): AccountMeta {
  return {
    id: "acc-1",
    uid: "u-1",
    email: "user@example.com",
    nickname: "测试账号",
    enterpriseName: null,
    expiresAt: null,
    refreshExpiresAt: null,
    refreshedAt: null,
    createdAt: null,
    needsRelogin: false,
    needsReloginReason: null,
    credentialKind: "envelope",
    ...overrides,
  };
}

function config(overrides: Partial<CredentialConfig> = {}): CredentialConfig {
  return {
    decryptReadOnly: true,
    decryptWrite: false,
    firstPromptShown: true,
    platformProbe: "unknown",
    platformProbeVersion: "",
    ...overrides,
  };
}

describe("credentialChipState：五态（R9-07 状态表）", () => {
  it("① envelope + 只读开 + probe 非 failed → 按需解密", () => {
    for (const probe of ["unknown", "ok"] as const) {
      const state = credentialChipState(account(), config({ platformProbe: probe }));
      expect(state, `platformProbe=${probe}`).toEqual({
        label: DECRYPTABLE_CREDENTIAL_LABEL,
        hint: DECRYPTABLE_CREDENTIAL_HINT,
        reason: "decryptable",
      });
    }
  });

  it("② envelope + 只读关 → 凭据已加密 + 去设置开启的路径", () => {
    const state = credentialChipState(account(), config({ decryptReadOnly: false }));
    expect(state).toEqual({
      label: ENCRYPTED_CREDENTIAL_LABEL,
      hint: ENCRYPTED_CREDENTIAL_READ_OFF_HINT,
      reason: "read-off",
    });
  });

  it("③ envelope + probe failed → 凭据已加密 + 本机不可用", () => {
    const state = credentialChipState(account(), config({ platformProbe: "failed" }));
    expect(state).toEqual({
      label: ENCRYPTED_CREDENTIAL_LABEL,
      hint: ENCRYPTED_CREDENTIAL_PROBE_FAILED_HINT,
      reason: "probe-failed",
    });
  });

  it("④ 配置未加载（null / undefined）→ 凭据已加密 + 通用说明，绝不猜「按需解密」", () => {
    for (const missing of [null, undefined] as const) {
      const state = credentialChipState(account(), missing);
      expect(state).toEqual({
        label: ENCRYPTED_CREDENTIAL_LABEL,
        hint: ENCRYPTED_CREDENTIAL_HINT,
        reason: "config-missing",
      });
    }
  });

  it("⑤ plain / missing / 缺省 → 不出凭据 chip（走改造前的重新登录逻辑）", () => {
    for (const kind of ["plain", "missing", undefined] as const) {
      expect(credentialChipState(account({ credentialKind: kind }), config())).toBeNull();
    }
  });
});

describe("credentialChipState：边界与顺序", () => {
  it("只读关且 probe failed：先说「本机不可用」（让用户去开只读开关是死路）", () => {
    const state = credentialChipState(
      account(),
      config({ decryptReadOnly: false, platformProbe: "failed" }),
    );
    expect(state?.reason).toBe("probe-failed");
  });

  it("写解密开着但只读关（后端会归一，理论上不会出现）：仍按只读判定", () => {
    const state = credentialChipState(
      account(),
      config({ decryptReadOnly: false, decryptWrite: true }),
    );
    expect(state?.label).toBe(ENCRYPTED_CREDENTIAL_LABEL);
    expect(state?.reason).toBe("read-off");
  });

  it("写解密开关不影响 chip 文案：读开 + 写开仍是「按需解密」，差异只在 hint", () => {
    const withWrite = credentialChipState(account(), config({ decryptWrite: true }));
    const readOnly = credentialChipState(account(), config({ decryptWrite: false }));
    expect(withWrite).toEqual(readOnly);
  });

  it("信封账号即使被标了 needsRelogin，也不改变凭据 chip 的判定", () => {
    const flagged = credentialChipState(
      account({ needsRelogin: true, needsReloginReason: "缺少 refresh token" }),
      config({ platformProbe: "ok" }),
    );
    expect(flagged?.reason).toBe("decryptable");
  });

  it("只有两个文案：任何状态都不会出现第三种 chip 文字", () => {
    const states = [
      credentialChipState(account(), config()),
      credentialChipState(account(), config({ decryptReadOnly: false })),
      credentialChipState(account(), config({ platformProbe: "failed" })),
      credentialChipState(account(), null),
    ];
    const labels = new Set(states.map((state) => state?.label));
    expect(labels).toEqual(
      new Set([DECRYPTABLE_CREDENTIAL_LABEL, ENCRYPTED_CREDENTIAL_LABEL]),
    );
  });
});

/**
 * 「需重新登录 / 已确认吊销 / Token 已过期」的状态派生（Q24）。
 *
 * 三档必须由**同一个函数**给出：卡片 chip 与续期 toast（`lib/refresh-result.ts`）如果各判
 * 一次「是不是已确认吊销」，就会出现「卡片说已确认吊销、toast 说稍后会自动重试」这种
 * 自相矛盾的提示 —— 用户只能蒙。
 */
describe("reloginChipState（Q24）", () => {
  const NOW = 1_800_000_000_000;

  it("无标记且未过期：不渲染该 chip", () => {
    expect(reloginChipState(account(), NOW)).toBeNull();
    expect(reloginChipState(account({ expiresAt: NOW + 1_000 }), NOW)).toBeNull();
  });

  it("未确认的标记：仍是改造前那句「需重新登录」", () => {
    const state = reloginChipState(account({ needsRelogin: true }), NOW);
    expect(state?.label).toBe(RELOGIN_LABEL);
    expect(state?.reason).toBe("unconfirmed");
    expect(state?.hint).toBe(RELOGIN_RECOVERY_HINT);
  });

  it("已确认吊销：文案点明吊销，说明点明「不再重试」", () => {
    const state = reloginChipState(
      account({ needsRelogin: true, needsReloginConfirmed: true }),
      NOW,
    );
    expect(state?.label).toBe(RELOGIN_CONFIRMED_LABEL);
    expect(state?.reason).toBe("confirmed-revoked");
    expect(state?.hint).toContain("已停止自动续期与重试");
    expect(state?.hint).toContain("重新登录");
  });

  it("needsReloginConfirmed 缺省（旧后端）不得升级成「已确认吊销」", () => {
    const state = reloginChipState(account({ needsRelogin: true }), NOW);
    expect(state?.reason).toBe("unconfirmed");
  });

  it("服务端确认 session_revoked：细分文案说明会话已被移除，旧确认吊销文案不变", () => {
    const state = reloginChipState(
      account({
        needsRelogin: true,
        needsReloginConfirmed: true,
        needsReloginKind: "session_revoked",
      }),
      NOW,
    );
    expect(state?.label).toBe(RELOGIN_SESSION_REVOKED_LABEL);
    expect(state?.reason).toBe("confirmed-session-revoked");
    expect(state?.hint).toContain("会话被移除");
    expect(state?.hint).toContain("重新登录");
  });

  it("Token 过期但还没被标失效：文案回到「Token 已过期」", () => {
    const state = reloginChipState(account({ expiresAt: NOW - 1 }), NOW);
    expect(state?.label).toBe(TOKEN_EXPIRED_LABEL);
    expect(state?.reason).toBe("expired");
  });

  it("标记优先于过期：两者同时成立时按吊销说法", () => {
    const state = reloginChipState(
      account({ expiresAt: NOW - 1, needsRelogin: true, needsReloginConfirmed: true }),
      NOW,
    );
    expect(state?.label).toBe(RELOGIN_CONFIRMED_LABEL);
  });
});
