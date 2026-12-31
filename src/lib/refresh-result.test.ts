import { describe, expect, it } from "vitest";

import type { AccountMeta } from "@/lib/types";

import { REFRESH_OUTCOME, refreshResultToast } from "./refresh-result";

/**
 * 「立即续期」结果提示（Q8-2）—— 逐条钉住「哪一支算成功」。
 *
 * 最重要的一条：`kept_plaintext` / `skipped_encrypted` **不是成功**。core 在这两支里一个
 * 请求都没发、账号库一个字节都没写、`refreshedAt` / `expiresAt` 一个都没推进；此前前端只看
 * `needsRelogin` 就落进 `else` 分支弹「Token 已刷新」，用户点完以为有效期往后推了。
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
    ...overrides,
  };
}

/** 固定时刻，避开本地时区差异带来的快照抖动。 */
const EXPIRES_AT = new Date("2026-12-31T10:00:00+08:00").getTime();

describe("refreshResultToast：真刷新的两支", () => {
  it("refreshed：成功 + 带新到期时间", () => {
    const notice = refreshResultToast(
      account(),
      account({ refreshOutcome: REFRESH_OUTCOME.refreshed, expiresAt: EXPIRES_AT }),
    );
    expect(notice.level).toBe("success");
    expect(notice.title).toBe("已续期");
    expect(notice.description).toContain("测试账号");
    expect(notice.description).toContain("2026");
    expect(notice.description).toContain("有效期至");
  });

  it("adopted：采用客户端刚写入的凭据，同样算成功（凭据确实是新的）", () => {
    const notice = refreshResultToast(
      account(),
      account({ refreshOutcome: REFRESH_OUTCOME.adopted, expiresAt: EXPIRES_AT }),
    );
    expect(notice.level).toBe("success");
    expect(notice.description).toContain("有效期至");
  });

  it("没有可用 expiresAt：退化成「有效期已更新」，不显示 1970 年", () => {
    const notice = refreshResultToast(
      account(),
      account({ refreshOutcome: REFRESH_OUTCOME.refreshed, expiresAt: 0 }),
    );
    expect(notice.level).toBe("success");
    expect(notice.description).toContain("有效期已更新");
    expect(notice.description).not.toContain("1970");
  });

  it("旧后端（没有 refreshOutcome）：行为与改造前一致，仍是成功提示", () => {
    const notice = refreshResultToast(account(), account());
    expect(notice.level).toBe("success");
    expect(notice.title).toBe("已续期");
  });
});

describe("refreshResultToast：一条请求都没发的两支（Q8 核心）", () => {
  it("kept_plaintext：提示「无需手动续期」，绝不能报成功", () => {
    const notice = refreshResultToast(
      account({ expiresAt: EXPIRES_AT }),
      account({ refreshOutcome: REFRESH_OUTCOME.keptPlaintext, expiresAt: EXPIRES_AT }),
    );
    expect(notice.level).toBe("info");
    expect(notice.title).toBe("无需手动续期");
    expect(notice.description).toContain("没有发出请求");
    // 关键反证：不得出现「续期成功 / 已续期」这类字样。
    expect(notice.title).not.toContain("已续期");
    expect(notice.description).not.toContain("有效期至");
  });

  it("skipped_encrypted：同样是「无需手动续期」，不是失败也不是成功", () => {
    const notice = refreshResultToast(
      account(),
      account({ refreshOutcome: REFRESH_OUTCOME.skippedEncrypted }),
    );
    expect(notice.level).toBe("info");
    expect(notice.title).toBe("无需手动续期");
  });

  it("active_client（Q23）：不代续期，指向客户端菜单", () => {
    const notice = refreshResultToast(
      account(),
      account({ refreshOutcome: REFRESH_OUTCOME.activeClient }),
    );
    expect(notice.level).toBe("info");
    expect(notice.description).toContain("官方客户端");
  });

  it("skipped_at_rest：临时副本不续期", () => {
    const notice = refreshResultToast(
      account(),
      account({ refreshOutcome: REFRESH_OUTCOME.skippedAtRest }),
    );
    expect(notice.level).toBe("info");
    expect(notice.description).toContain("临时副本");
  });
});

describe("refreshResultToast：失败与「没写成」", () => {
  it("已确认吊销（Q24）：明说已停止自动重试，只指向重新登录", () => {
    const notice = refreshResultToast(
      account(),
      account({
        needsRelogin: true,
        needsReloginConfirmed: true,
        needsReloginReason: "续期被拒（code=12153）：invalid_grant",
      }),
    );
    expect(notice.level).toBe("error");
    expect(notice.title).toBe("需重新登录（已确认吊销）");
    expect(notice.description).toContain("已停止自动续期与重试");
    expect(notice.description).toContain("重新登录");
  });

  it("session_revoked 细分：标题说明会话已被移除，不改变其他已确认吊销文案", () => {
    const notice = refreshResultToast(
      account(),
      account({
        needsRelogin: true,
        needsReloginConfirmed: true,
        needsReloginKind: "session_revoked",
        needsReloginReason: "续期被拒（code=401）：Unauthorized（服务端确认会话已被移除）",
      }),
    );
    expect(notice.level).toBe("error");
    expect(notice.title).toBe("需重新登录（会话已被移除）");
    expect(notice.description).toContain("会话被移除");
  });

  it("未确认的标记：失败 + 后端原因（改造前行为不变）", () => {
    const notice = refreshResultToast(
      account(),
      account({ needsRelogin: true, needsReloginReason: "续期被拒（code=12153）" }),
    );
    expect(notice.level).toBe("error");
    expect(notice.title).toBe("续期失败");
    expect(notice.description).toContain("续期被拒");
  });

  it("refreshSkipped（抢不到凭据写入锁）：警告，绝不落进成功", () => {
    const notice = refreshResultToast(
      account(),
      account({
        refreshSkipped: "credential_lock_busy",
        refreshSkippedReason: "另一个操作正在写凭据，这次没有续期",
      }),
    );
    expect(notice.level).toBe("warning");
    expect(notice.description).toContain("没有续期");
  });

  it("persist_failed：拿到新凭据但没落盘 → 错误 + 后端原文", () => {
    const notice = refreshResultToast(
      account(),
      account({
        refreshOutcome: REFRESH_OUTCOME.persistFailed,
        refreshFailureReason: "续期成功但写入账号库失败：磁盘已满",
      }),
    );
    expect(notice.level).toBe("error");
    expect(notice.title).toBe("续期成功但未保存");
    expect(notice.description).toContain("磁盘已满");
  });

  it("skipped_live_unreadable：警告，稍后重试", () => {
    const notice = refreshResultToast(
      account(),
      account({ refreshOutcome: REFRESH_OUTCOME.skippedLiveUnreadable }),
    );
    expect(notice.level).toBe("warning");
    expect(notice.title).toContain("稍后重试");
    expect(notice.description).toContain("正在被写入");
  });

  it("未知的 refreshOutcome（更新版 core）：保守提示，不谎报成功", () => {
    const notice = refreshResultToast(
      account(),
      account({ refreshOutcome: "some_future_value" }),
    );
    expect(notice.level).toBe("warning");
    expect(notice.title).toBe("本次未续期");
  });
});

describe("refreshResultToast：账号名", () => {
  it("优先用点按钮那一刻的名字（备注 > 昵称），而不是后端可能已改写的名字", () => {
    const notice = refreshResultToast(
      account({ note: "主力号", nickname: "旧昵称" }),
      account({ nickname: "官方新昵称", refreshOutcome: REFRESH_OUTCOME.refreshed }),
    );
    expect(notice.description).toContain("主力号");
    expect(notice.description).not.toContain("官方新昵称");
  });

  it("全空时给「该账号」兜底，不出现空字符串", () => {
    const blank = account({
      note: null,
      nickname: "",
      email: null,
      phoneNumber: null,
      uid: null,
      id: "",
    });
    const notice = refreshResultToast(blank, account({ refreshOutcome: REFRESH_OUTCOME.refreshed }));
    expect(notice.description.startsWith("该账号")).toBe(true);
  });
});
