import { describe, expect, it } from "vitest";

import type { AccountMeta, CreditExpiry } from "@/lib/types";
import type { CreditFailureState } from "@/stores/accounts";

import {
  ACCOUNTS_PATH,
  accountFocusPath,
  buildOverviewRow,
  buildOverviewRows,
  indexRefreshActivity,
  nameActivationFocuses,
  type OverviewRow,
} from "./overview-model";
import { classifyCreditFailure } from "@/lib/api/credit-failure";

const DAY = 86_400_000;
const HOUR = 3_600_000;
const NOW = 1_800_000_000_000;

/** 账号最小形状：只写用例关心的字段，其余按后端「字段缺失」处理。 */
function account(id: string, overrides: Partial<AccountMeta> = {}): AccountMeta {
  return {
    id,
    uid: `uid-${id}`,
    email: `${id}@example.com`,
    nickname: id,
    enterpriseName: null,
    expiresAt: null,
    refreshExpiresAt: null,
    refreshedAt: null,
    createdAt: null,
    needsRelogin: false,
    needsReloginReason: null,
    credentialKind: "plain",
    ...overrides,
  } as AccountMeta;
}

function credit(overrides: Partial<CreditExpiry> = {}): CreditExpiry {
  return { ok: true, totalRemaining: 1200, totalCapacity: 2000, resources: [], ...overrides } as CreditExpiry;
}

function failure(overrides: Partial<CreditFailureState> = {}): CreditFailureState {
  return {
    kind: "network",
    message: classifyCreditFailure(new Error("error sending request")).message,
    detail: "error sending request for url (https://example.invalid)",
    at: NOW - 60_000,
    attempts: 3,
    nextRetryAt: NOW + 120_000,
    ...overrides,
  };
}

/** 一行的徽标文案（断言用）。 */
function badgeTexts(row: OverviewRow): string[] {
  return row.badges.map((badge) => badge.text);
}

/** 递归收集一行的所有字符串（用来做「不出 NaN / undefined / 英文原文」体检）。 */
function allText(value: unknown, out: string[] = []): string[] {
  if (typeof value === "string") {
    out.push(value);
    return out;
  }
  if (Array.isArray(value)) {
    for (const item of value) allText(item, out);
    return out;
  }
  if (value && typeof value === "object") {
    for (const item of Object.values(value)) allText(item, out);
  }
  return out;
}

describe("A 到期与续期", () => {
  it("#1 剩余 ≥7 天：无徽标、正常组、不给建议", () => {
    const row = buildOverviewRow(account("a", { expiresAt: NOW + 25 * DAY }), credit(), undefined, NOW);
    expect(row.expiryText).toBe("还剩 25 天");
    expect(row.expiryTone).toBe("normal");
    expect(row.expiryDate).toBeDefined();
    expect(row.badges).toHaveLength(0);
    expect(row.severity).toBe("normal");
    expect(row.needsAction).toBe(false);
    expect(row.suggestion).toBeNull();
  });

  it("#2 0<剩余<保活阈值：琥珀徽标「还剩 N 天到期」，不给建议（后台会自动续）", () => {
    const row = buildOverviewRow(account("b", { expiresAt: NOW + 2 * DAY }), credit(), undefined, NOW, {
      keepaliveDays: 7,
    });
    expect(badgeTexts(row)).toEqual(["还剩 2 天到期"]);
    expect(row.badges[0].tone).toBe("warning");
    expect(row.expiryTone).toBe("soon");
    expect(row.severity).toBe("expiring");
    expect(row.suggestion).toBeNull();
    expect(row.expiringWithin7Days).toBe(true);
  });

  it("#3 已过期：红色徽标 + 「先在官方客户端确认…」", () => {
    const row = buildOverviewRow(account("c", { expiresAt: NOW - 2 * DAY }), credit(), undefined, NOW);
    expect(badgeTexts(row)).toEqual(["已过期 2 天"]);
    expect(row.badges[0].tone).toBe("danger");
    expect(row.expiryTone).toBe("expired");
    expect(row.suggestion?.text).toContain("先在官方客户端确认还能用");
    expect(row.expiringWithin7Days).toBe(false);
  });

  it("#4 已确认吊销：红「需重新登录 + 已确认吊销」，建议写明自动续期已停止", () => {
    const row = buildOverviewRow(
      account("d", { needsRelogin: true, needsReloginConfirmed: true }),
      credit(),
      undefined,
      NOW,
    );
    expect(badgeTexts(row)).toEqual(["需重新登录", "已确认吊销"]);
    expect(row.severity).toBe("revoked");
    expect(row.suggestion?.tone).toBe("danger");
    expect(row.suggestion?.text).toContain("自动续期已停止");
    expect(row.needsAction).toBe(true);
  });

  it("#4 建议行同时给出「自动重试已停」这个根因（规格 §4 原句）", () => {
    const row = buildOverviewRow(
      account("d2", { needsRelogin: true, needsReloginConfirmed: true }),
      credit(),
      undefined,
      NOW,
    );
    expect(row.suggestion?.text).toContain("自动重试已停");
  });

  it("#5 未确认需重登：灰徽标，不写成「已确认」", () => {
    const row = buildOverviewRow(account("e", { needsRelogin: true }), credit(), undefined, NOW);
    expect(badgeTexts(row)).toEqual(["需重新登录"]);
    expect(row.badges[0].tone).toBe("neutral");
    expect(row.severity).toBe("relogin");
    expect(row.suggestion?.text).toContain("仍返回 12153 再重新登录");
  });

  it("#6 缺少刷新凭据：红徽标 + 「只能重新登录」", () => {
    const row = buildOverviewRow(account("f", { credentialKind: "missing" }), credit(), undefined, NOW);
    expect(badgeTexts(row)).toEqual(["缺少刷新凭据"]);
    expect(row.severity).toBe("credential");
    expect(row.suggestion?.text).toBe("自动续期做不到：只能重新登录。");
  });
});

describe("到期单位统一（总览页按天，<24 小时才用小时）", () => {
  it("47 小时写「还剩 2 天」，不再出现「还剩 47 小时」", () => {
    const row = buildOverviewRow(account("h47", { expiresAt: NOW + 47 * HOUR }), credit(), undefined, NOW);
    expect(row.expiryText).toBe("还剩 2 天");
  });

  it("整天数不因几分钟漂移掉一天（24 天 → 「还剩 24 天」，不是 23）", () => {
    const row = buildOverviewRow(
      account("d24", { expiresAt: NOW + 24 * DAY - 3 * 60_000 }),
      credit(),
      undefined,
      NOW,
    );
    expect(row.expiryText).toBe("还剩 24 天");
  });

  it("不足 24 小时才退到小时；不足 1 小时退到分钟，且不会出现「还剩 0 分钟」", () => {
    expect(buildOverviewRow(account("h20", { expiresAt: NOW + 20 * HOUR }), credit(), undefined, NOW).expiryText).toBe(
      "还剩 20 小时",
    );
    expect(buildOverviewRow(account("h30", { expiresAt: NOW + 30 * 60_000 }), credit(), undefined, NOW).expiryText).toBe(
      "还剩 30 分钟",
    );
    expect(buildOverviewRow(account("h0", { expiresAt: NOW + 1_000 }), credit(), undefined, NOW).expiryText).toBe(
      "还剩 1 分钟",
    );
  });

  it("过期侧同样按天：≥1 天「已过期 N 天」，不足一天给小时", () => {
    expect(
      buildOverviewRow(account("e3", { expiresAt: NOW - 3 * DAY }), credit(), undefined, NOW).expiryText,
    ).toBe("已过期 3 天");
    expect(
      buildOverviewRow(account("e12", { expiresAt: NOW - 12 * HOUR }), credit(), undefined, NOW).expiryText,
    ).toBe("已过期 12 小时");
  });

  it("临期徽标复用同一口径（徽标不再出现小时与天混排）", () => {
    const row = buildOverviewRow(account("b47", { expiresAt: NOW + 47 * HOUR }), credit(), undefined, NOW, {
      keepaliveDays: 7,
    });
    expect(badgeTexts(row)).toEqual(["还剩 2 天到期"]);
    expect(row.expiryText).toBe("还剩 2 天");
  });
});

describe("B 凭据形态", () => {
  it("#7 明文凭据不占位", () => {
    const row = buildOverviewRow(account("g", { credentialKind: "plain" }), credit(), undefined, NOW);
    expect(row.badges).toHaveLength(0);
  });

  it("#8 信封 + 只读解密开：「按需解密」，并说明签到需另开写解密", () => {
    const row = buildOverviewRow(account("h", { credentialKind: "envelope" }), credit(), undefined, NOW, {
      envelopeReadable: true,
    });
    expect(badgeTexts(row)).toEqual(["按需解密"]);
    expect(row.badges[0].tone).toBe("info");
    expect(row.suggestion?.text).toContain("写解密");
  });

  it("#9 信封 + 只读解密关：积分「—」必须解释成「没开解密」并给设置路径", () => {
    const row = buildOverviewRow(account("i", { credentialKind: "envelope" }), undefined, undefined, NOW, {
      envelopeReadable: false,
    });
    expect(badgeTexts(row)).toEqual(["凭据已加密"]);
    expect(row.creditText).toBe("积分 —");
    expect(row.suggestion?.text).toContain("不是查不到，是没开解密");
    expect(row.suggestion?.action?.href).toBe("/settings#settings-credential");
  });

  it("#10 信封 + 平台探测失败：「本机无法解密」，不建议去开开关", () => {
    const row = buildOverviewRow(account("j", { credentialKind: "envelope" }), undefined, undefined, NOW, {
      envelopeReadable: true,
      envelopeProbeFailed: true,
    });
    expect(badgeTexts(row)).toEqual(["本机无法解密"]);
    expect(row.badges[0].tone).toBe("warning");
    expect(row.suggestion?.text).toContain("在本机客户端查看");
  });

  it("#11 临时解密副本（refresh_outcome=skipped_at_rest）", () => {
    const row = buildOverviewRow(
      account("k", { credentialKind: "envelope", refreshOutcome: "skipped_at_rest" }),
      undefined,
      undefined,
      NOW,
      { envelopeReadable: true },
    );
    expect(badgeTexts(row)).toContain("临时解密副本");
    expect(row.suggestion?.text).toContain("等它变完整或重新登录");
  });
});

describe("C 官方客户端", () => {
  const cnCurrent = { variant: "cn" as const, uid: "uid-l", email: null };

  it("#12 当前登录 + 保活开着：「官方客户端在用」+「自动续期暂停」，正向文案", () => {
    const row = buildOverviewRow(account("l"), credit(), undefined, NOW, {
      officialCurrent: cnCurrent,
      keepaliveDays: 7,
    });
    expect(badgeTexts(row)).toEqual(["官方客户端在用", "自动续期暂停"]);
    expect(row.badges[0].tone).toBe("info");
    expect(row.suggestion?.text).toBe("官方会自己续；别在这时手动续（会互相作废）。");
    expect(row.needsAction).toBe(false);
  });

  it("#13 保活关闭时只说「当前在用」，不说「暂停」", () => {
    const row = buildOverviewRow(account("l"), credit(), undefined, NOW, {
      officialCurrent: cnCurrent,
      keepaliveDays: 0,
    });
    expect(badgeTexts(row)).toContain("当前在用");
    expect(badgeTexts(row)).not.toContain("自动续期暂停");
    expect(row.needsAction).toBe(false);
  });

  it("#14 读不到官方凭据：灰徽标 + 「稍后自动再试」", () => {
    const row = buildOverviewRow(account("n", { refreshOutcome: "skipped_live_unreadable" }), credit(), undefined, NOW);
    expect(badgeTexts(row)).toContain("读不到官方凭据");
    expect(row.suggestion?.text).toBe("稍后自动再试，不用管。");
    expect(row.needsAction).toBe(false);
  });

  it("#12 refresh_outcome=active_client：即使 AppStatus 未知也说「官方客户端在用」", () => {
    const row = buildOverviewRow(
      account("m", { refreshOutcome: "active_client" }),
      credit(),
      undefined,
      NOW,
      { officialCurrent: null, keepaliveDays: 7 },
    );
    expect(badgeTexts(row)).toEqual(["官方客户端在用", "自动续期暂停"]);
    expect(row.severity).toBe("official");
    expect(row.suggestion?.text).toContain("官方会自己续");
    expect(row.needsAction).toBe(false);
  });

  it("#12 + #13 同时命中：不重复上屏同一句「官方客户端在用」", () => {
    const row = buildOverviewRow(account("m2", { refreshOutcome: "active_client" }), credit(), undefined, NOW, {
      officialCurrent: { variant: "cn", uid: "uid-m2", email: null },
      keepaliveDays: 7,
    });
    const texts = badgeTexts(row);
    expect(texts.filter((text) => text === "官方客户端在用")).toHaveLength(1);
    expect(texts).toEqual(["官方客户端在用", "自动续期暂停", "当前在用"]);
    expect(row.needsAction).toBe(false);
  });
});

describe("D 积分", () => {
  it("#15 成功：「1,200 积分 · 1 个包」", () => {
    const row = buildOverviewRow(
      account("o"),
      credit({
        resources: [
          { packageCode: "a", packageName: "A", total: 10, remaining: 5, used: 5, status: 1, expireAt: null, expired: false, expiringSoon: false },
          { packageCode: "b", packageName: "B", total: 10, remaining: 0, used: 10, status: 1, expireAt: null, expired: false, expiringSoon: false },
        ],
      } as Partial<CreditExpiry>),
      undefined,
      NOW,
    );
    expect(row.creditText).toBe("1,200 积分 · 1 个包");
    expect(row.creditTone).toBe("normal");
    expect(row.creditFailed).toBe(false);
  });

  it("#16 不限量：显示「不限量」，排序值高于任何数值", () => {
    const row = buildOverviewRow(account("p"), credit({ unlimited: true, totalRemaining: null }), undefined, NOW);
    expect(row.creditText).toBe("不限量");
    expect(row.creditValue).toBe(Number.POSITIVE_INFINITY);
  });

  it("#17 从未成功：从「—」带原因，并归入需要处理", () => {
    const row = buildOverviewRow(account("q"), undefined, undefined, NOW);
    expect(row.creditText).toBe("积分 — · 还没有成功查过");
    expect(row.severity).toBe("credit");
    expect(row.suggestion?.text).toContain("还没有成功查过积分");
  });

  it("#18 网络失败：行内只给短标签，完整结论与下次重试进 tooltip 与建议行", () => {
    const row = buildOverviewRow(account("r"), undefined, failure(), NOW);
    // 一整句中文结论塞进行内会被挤成「网络连接失败，正在自动…」，看起来像多出一个徽标，
    // 所以行内只留「哪儿坏了」，完整结论在悬停与建议行里各给一次。
    expect(row.creditText).toBe("积分异常");
    expect(row.creditTitle).toContain("网络连接失败，正在自动重试");
    expect(row.creditTitle).toContain("再试");
    expect(row.creditTone).toBe("warning");
    expect(row.suggestion?.text).toContain("网络连接失败，正在自动重试");
    expect(row.suggestion?.text).toContain("已失败 3 次");
    expect(row.suggestion?.text).toContain("再试");
  });

  it("#19 401：行内「积分 401」+ 红色，结论写「不再自动重试」", () => {
    const row = buildOverviewRow(
      account("s"),
      undefined,
      failure({ kind: "unauthorized", message: "登录状态异常，需要重新登录", nextRetryAt: 0 }),
      NOW,
    );
    expect(row.creditText).toBe("积分 401");
    expect(row.creditTone).toBe("danger");
    expect(row.creditTitle).toContain("登录状态异常，需要重新登录");
    expect(row.suggestion?.text).toContain("登录状态异常，需要重新登录");
    expect(row.suggestion?.text).toContain("不再自动重试");
  });

  it("#20 5xx：琥珀短标签 + 稍后重试（含下次重试时刻）", () => {
    const row = buildOverviewRow(
      account("t"),
      undefined,
      failure({ kind: "server", message: "服务暂时不可用，稍后重试" }),
      NOW,
    );
    expect(row.creditText).toBe("积分异常");
    expect(row.creditTone).toBe("warning");
    expect(row.creditTitle).toContain("服务暂时不可用，稍后重试 · ");
    expect(row.creditTitle).toMatch(/\d{2}\/\d{2} \d{2}:\d{2} 再试/);
    // 原始英文错误串只进 tooltip，不上屏（建议行里不能出现）。
    expect(row.creditTitle).toContain("原始错误");
    expect(row.suggestion?.text).toMatch(/^服务暂时不可用，稍后重试（\d{2}\/\d{2} \d{2}:\d{2} 再试）。$/);
  });

  it("积分失败不占徽标：徽标仍是 0 个（否则一行里会多出一个被截断的「第三个徽标」）", () => {
    const row = buildOverviewRow(account("nf"), undefined, failure(), NOW);
    expect(row.badges).toHaveLength(0);
    expect(row.needsAction).toBe(true);
    expect(row.severity).toBe("credit");
  });

  it("封顶：已吊销 + 信封 + 积分失败也只给 2 个徽标 + 「+N」", () => {
    const row = buildOverviewRow(
      account("cap", {
        needsRelogin: true,
        needsReloginConfirmed: true,
        credentialKind: "envelope",
        refreshOutcome: "skipped_at_rest",
      }),
      undefined,
      failure(),
      NOW,
      { envelopeReadable: true },
    );
    // 徽标候选 4 个（需重新登录 / 已确认吊销 / 按需解密 / 临时解密副本），组件只截前 2 个。
    expect(row.badges.length).toBeGreaterThan(2);
    expect(row.badges.map((badge) => badge.text)).not.toContain("积分异常");
  });

  it("首次查询在途时说「查询中…」而不是「—」", () => {
    const row = buildOverviewRow(account("u"), undefined, undefined, NOW, { creditLoadingMap: { u: true } });
    expect(row.creditText).toBe("积分 查询中…");
    expect(row.severity).toBe("normal");
  });
});

describe("E 保活策略", () => {
  it("#21 保活关闭：灰徽标 + 给设置跳转，且不再报「临期」", () => {
    const row = buildOverviewRow(account("v", { expiresAt: NOW + 2 * DAY }), credit(), undefined, NOW, {
      keepaliveDays: 0,
    });
    expect(badgeTexts(row)).toEqual(["自动续期已关闭"]);
    expect(row.severity).toBe("keepalive");
    expect(row.expiryTone).toBe("normal");
    expect(row.suggestion?.action?.href).toBe("/settings#settings-keepalive");
    expect(row.needsAction).toBe(true);
  });

  it("#22 已排除：说明单账号「立即续期」仍可用", () => {
    const row = buildOverviewRow(account("w"), credit(), undefined, NOW, {
      keepaliveDays: 7,
      keepaliveExcludedIds: new Set(["w"]),
    });
    expect(badgeTexts(row)).toEqual(["已排除（不参与后台续期）"]);
    expect(row.suggestion?.text).toContain("「立即续期」仍可用");
    expect(row.needsAction).toBe(false);
  });

  it("#23 仅临期续期：灰徽标「到期才续」，不给闲置提醒", () => {
    const row = buildOverviewRow(account("x"), credit(), undefined, NOW, {
      keepaliveDays: 7,
      keepaliveOnlyWhenDue: true,
    });
    expect(badgeTexts(row)).toEqual(["到期才续"]);
    expect(row.suggestion).toBeNull();
    expect(row.needsAction).toBe(false);
  });
});

describe("F 身份与边界", () => {
  it("#25 企业版：标记与企业名", () => {
    const row = buildOverviewRow(
      account("y", { isEnterprise: true, enterpriseName: "示例企业" }),
      credit(),
      undefined,
      NOW,
    );
    expect(row.enterprise).toBe(true);
    expect(row.enterpriseName).toBe("示例企业");
  });

  it("#26 用户标记：过期的标记不显示", () => {
    const alive = buildOverviewRow(
      account("z", {
        mark: { text: "即将限额", color: "warning", createdAt: NOW - DAY, expiresAt: NOW + DAY },
      }),
      credit(),
      undefined,
      NOW,
    );
    const expired = buildOverviewRow(
      account("z2", {
        mark: { text: "即将限额", color: "warning", createdAt: NOW - 2 * DAY, expiresAt: NOW - DAY },
      }),
      credit(),
      undefined,
      NOW,
    );
    expect(alive.mark).toBe("即将限额");
    expect(expired.mark).toBeNull();
  });

  it("#27 无邮箱：回退手机号脱敏，再回退 uid 后 6 位", () => {
    const withPhone = buildOverviewRow(
      account("aa", { email: null, phoneNumber: "13812345678" }),
      credit(),
      undefined,
      NOW,
    );
    const withUid = buildOverviewRow(account("bb", { email: null, uid: "abcdef123456" }), credit(), undefined, NOW);
    expect(withPhone.identity).toBe("138****5678");
    expect(withUid.identity).toBe("UID · ***123456");
  });

  it("#28 到期时间未知：不画条、不报逾期、不出现 NaN", () => {
    const row = buildOverviewRow(account("cc"), credit(), undefined, NOW);
    expect(row.expiryText).toBe("到期时间未知");
    expect(row.expiryRatio).toBeNull();
    expect(row.expiryDate).toBeNull();
    expect(row.expiryTone).toBe("unknown");
    const text = allText(row).join(" ");
    expect(text).not.toMatch(/NaN|undefined|Invalid Date|1970/);
  });
});

describe("第二行三段", () => {
  it("无审计记录时两段都写「无记录」，不写「从未」", () => {
    const row = buildOverviewRow(account("dd"), credit(), undefined, NOW);
    expect(row.manual.when).toBe("无记录");
    expect(row.manual.result).toBe("无记录");
    expect(row.auto.when).toBe("无记录");
  });

  it("手动成功 / 后台跳过（原因来自审计）逐条翻译", () => {
    const row = buildOverviewRow(account("ee"), credit(), undefined, NOW, {
      activityMap: {
        ee: {
          accountId: "ee",
          lastManual: { at: NOW - 2 * DAY, outcome: "refreshed", reason: null },
          lastAuto: { at: NOW - 3_600_000, outcome: "skipped_envelope", reason: "加密信封不改库" },
        },
      },
    });
    expect(row.manual.result).toBe("成功");
    expect(row.manual.when).toBe("2 天前");
    expect(row.auto.result).toBe("跳过（加密信封不改库）");
  });

  it("失败（已吊销）来自后端原因，不二次翻译", () => {
    const row = buildOverviewRow(account("ff"), credit(), undefined, NOW, {
      activityMap: {
        ff: {
          accountId: "ff",
          lastManual: { at: NOW - 60_000, outcome: "revoked", reason: "已吊销" },
          lastAuto: null,
        },
      },
    });
    expect(row.manual.result).toBe("失败（已吊销）");
    expect(row.manual.tone).toBe("bad");
  });

  it("上次切号：从未 / 带来源客户端", () => {
    const never = buildOverviewRow(account("gg"), credit(), undefined, NOW);
    const switched = buildOverviewRow(
      account("hh", { lastUsedAt: NOW - 3 * 3_600_000, lastUsedClient: "vscode" }),
      credit(),
      undefined,
      NOW,
    );
    expect(never.lastUsed.text).toBe("从未");
    expect(switched.lastUsed.clientText).toBe("VS Code 插件");
  });

  it("今日签到：两档都按真实状态显示（#119 起国际版签到已支持）", () => {
    const cn = buildOverviewRow(account("ii"), credit(), undefined, NOW, { checkinMap: { ii: true } });
    const ai = buildOverviewRow(account("jj", { variant: "ai" }), credit(), undefined, NOW, {
      checkinMap: { jj: false },
    });
    expect(cn.checkin.text).toBe("已签");
    expect(cn.checkin.tone).toBe("ok");
    expect(ai.checkin.text).toBe("未签");
    expect(ai.checkin.tone).toBe("muted");
    expect(ai.checkin.title).toBe("今日未签到");
  });
});

describe("文案体检：30 种状态的组合里不出现机器痕迹", () => {
  const rows = buildOverviewRows(
    [
      account("t1", { expiresAt: NOW + 30 * DAY }),
      account("t2", { expiresAt: NOW + DAY }),
      account("t3", { expiresAt: NOW - DAY }),
      account("t4", { needsRelogin: true, needsReloginConfirmed: true }),
      account("t5", { needsRelogin: true }),
      account("t6", { credentialKind: "missing" }),
      account("t7", { credentialKind: "envelope" }),
      account("t8", { variant: "ai", refreshOutcome: "skipped_live_unreadable" }),
      account("t9", { refreshOutcome: "skipped_at_rest" }),
    ],
    { creditMap: { t1: credit() }, creditFailureMap: { t2: failure() } },
    NOW,
    {
      keepaliveDays: 7,
      envelopeReadable: false,
      envelopeProbeFailed: true,
      checkinMap: { t1: false },
      officialCurrent: { variant: "cn", uid: "uid-t4", email: null },
    },
  );

  it("不出现 NaN / undefined / Invalid Date，也不把英文枚举直接上屏", () => {
    const text = rows.flatMap((row) => allText(row)).join(" ");
    expect(text).not.toMatch(/NaN|undefined|Invalid Date/);
    for (const raw of ["refreshed", "skipped_at_rest", "skipped_live_unreadable", "credentialKind"]) {
      expect(text).not.toContain(raw);
    }
  });

  it("每行的徽标都能截出主徽标（严重度与徽标一致性）", () => {
    for (const row of rows) {
      if (row.severity === "normal") {
        expect(row.badges).toHaveLength(0);
      } else if (row.severity === "credit") {
        // 积分异常刻意不占徽标：短标签在行内积分位，完整句在建议行（见 `overview-fields`）。
        expect(row.badges).toHaveLength(0);
        expect(row.creditText.length).toBeLessThanOrEqual(6);
      } else {
        expect(row.badges.length).toBeGreaterThan(0);
      }
    }
  });
});

describe("跳转与索引", () => {
  it("Ctrl/⌘ 单击与键盘 Enter 才精准跳转；普通单击不再跳账号页", () => {
    expect(accountFocusPath("abc")).toBe("/?focus=abc");
    expect(accountFocusPath("a b&c")).toBe("/?focus=a%20b%26c");
    expect(ACCOUNTS_PATH).toBe("/");
    // 普通鼠标单击（无修饰键、detail >= 1）不触发跳转。
    expect(nameActivationFocuses({})).toBe(false);
    expect(nameActivationFocuses({ detail: 1 })).toBe(false);
    // Ctrl/⌘ + 单击。
    expect(nameActivationFocuses({ ctrlKey: true, detail: 1 })).toBe(true);
    expect(nameActivationFocuses({ metaKey: true, detail: 1 })).toBe(true);
    // 键盘 Enter 合成的 click：detail 为 0。
    expect(nameActivationFocuses({ detail: 0 })).toBe(true);
  });

  it("T01 回包按账号 id 建索引；缺失 / 空快照给空索引", () => {
    const index = indexRefreshActivity({
      accounts: [
        {
          accountId: "a1",
          lastManual: null,
          lastAuto: { at: NOW, outcome: "refreshed", reason: null },
        },
      ],
    });
    expect(Object.keys(index)).toEqual(["a1"]);
    expect(indexRefreshActivity(null)).toEqual({});
    expect(indexRefreshActivity({ accounts: [] })).toEqual({});
  });
});
