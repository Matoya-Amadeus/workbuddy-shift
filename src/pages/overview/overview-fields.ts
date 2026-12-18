/**
 * 总览页的字段级派生（R14 T02/T04）：一行的每个「格子」说什么。
 *
 * 从 `overview-model.ts` 拆出来的原因：单文件越过仓库的 500 行结构阈值
 * （`scripts/check-structure.mjs`）。拆分边界是**职责**——这里只回答「某个字段怎么显示」，
 * 不负责把它们组装成一行（那是 `buildOverviewRow` 的事）。
 *
 * 全部纯函数：入参是账号 / 快照 / `now`，出参是**展示就绪**的字符串，组件不再兜底。
 */

import { formatLastUsedAgo, lastUsedClientLabel } from "@/components/account-card/formatters";
import { formatElapsedSince, formatStatusClock } from "@/components/account-info/renewal-status";
import { classifyCreditFailure, type CreditFailureKind } from "@/lib/api/credit-failure";
import { EMPTY_TEXT, formatAmount, formatDateTime, isUsableTimestamp } from "@/lib/format";
import type { AccountMeta, CreditExpiry, TravelStatus, WbVariant } from "@/lib/types";
import { accountVariant } from "@/lib/variant";
import type { CreditFailureState } from "@/stores/accounts";

import { shortDate } from "./overview-activity";

const MINUTE_MS = 60_000;
const HOUR_MS = 3_600_000;
const DAY_MS = 86_400_000;

/** 到期细条的折算视窗：剩余天数按 30 天折算成条长（超过 30 天一律满格）。 */
const EXPIRY_BAR_WINDOW_DAYS = 30;
/** 细条最小可见比例：过期 / 只剩几小时时也要能看到一点红，而不是空槽。 */
const EXPIRY_BAR_MIN_RATIO = 0.04;

/** 到期列的展示态（决定文字色与细条颜色）。 */
export type ExpiryTone = "normal" | "soon" | "expired" | "unknown";

/** 积分位的展示态。 */
export type CreditTone = "normal" | "warning" | "danger" | "muted";

/** 第二行的「上次切号」段。 */
export interface LastUsedSegment {
  /** 「2 天前」/「从未」。 */
  text: string;
  /** 来源客户端（「VS Code 插件」）；无则 `null`。 */
  clientText: string | null;
  title: string | null;
  at: number | null;
}

/** 第二行的「今日签到」段（国际版没有这条能力，给「—」+ 说明）。 */
export interface CheckinSegment {
  text: string;
  tone: "ok" | "muted";
  title: string | null;
}

/** 官方客户端「当前登录账号」快照（`AppStatus`，按档位各一份）。 */
export interface OfficialCurrentAccount {
  /** 这份快照属于哪个档位；账号档位不同 → 无法判定（显示「—」）。 */
  variant: WbVariant;
  uid: string | null;
  email: string | null;
}

/** 官方客户端当前账号匹配：只有档位一致才能判定，否则 `null`（显示「—」）。 */
export function officialCurrentMatch(
  account: AccountMeta,
  current: OfficialCurrentAccount | null | undefined,
): boolean | null {
  if (!current) return null;
  if (accountVariant(account) !== current.variant) return null;
  const byUid = Boolean(current.uid && (account.uid === current.uid || account.id === current.uid));
  const byEmail = Boolean(current.email && account.email === current.email);
  return byUid || byEmail;
}

/** 手机号脱敏：`138****8888`（长度不足时只保留首尾，绝不显示成空串）。 */
function maskPhone(phone: string): string {
  const digits = phone.trim();
  if (digits.length <= 4) return digits;
  if (digits.length <= 7) return `${digits.slice(0, 1)}****${digits.slice(-2)}`;
  return `${digits.slice(0, 3)}****${digits.slice(-4)}`;
}

/**
 * 身份行（规格 #27）：邮箱脱敏优先，其次手机号，再次 `UID · ***后 6 位`。
 *
 * 为什么不用 `accountIdentity`：那个函数在无邮箱时回退成完整 `UID · <uid>`，
 * 而总览要求「手机号或 uid 后 6 位」——两者口径不同，硬改共享函数会动到账号卡片。
 */
export function identityText(account: AccountMeta): string {
  const email = (account.email ?? "").trim();
  if (email) {
    const [local, domain] = email.split("@");
    if (!domain) return email;
    return `${local.slice(0, 1)}${"*".repeat(Math.max(3, local.length - 1))}@${domain}`;
  }
  const phone = (account.phoneNumber ?? "").trim();
  if (phone) return maskPhone(phone);
  const uid = (account.uid ?? "").trim();
  if (uid) return `UID · ***${uid.slice(-6)}`;
  const id = (account.id ?? "").trim();
  return id ? `ID · ***${id.slice(-6)}` : "身份未知";
}

/** 用户标记：`expiresAt` 已过的标记不显示（规格 #26），记录保留但不上屏。 */
export function markText(account: AccountMeta, now: number): string | null {
  const mark = account.mark;
  if (!mark) return null;
  const text = mark.text?.trim() ?? "";
  if (!text) return null;
  if (isUsableTimestamp(mark.expiresAt) && mark.expiresAt <= now) return null;
  return text;
}

/**
 * 到期文字：未知时给「到期时间未知」，绝不出现 NaN / 1970。
 *
 * # 单位口径（与账号卡片的 `formatExpiryRemaining` 不同，刻意不共用）
 *
 * 总览页的到期列**统一按天**：≥1 天一律「还剩 N 天」，只有 <24 小时才退到小时 / 分钟。
 * 卡片那边 48 小时以下就用小时（「还剩 47 小时」），两页并排看时同一账号会一会儿按天
 * 一会儿按小时，读起来像两个不同的到期时间。
 *
 * # 天数 = 本地日历日差（与 `shortDate` 同源，ISS-13）
 *
 * 天数不算毫秒差：先把两个时刻归零到**本地日期分量**（年 / 月 / 日），再按日相减。这样
 * 同一个 MM/DD 永远配同一个数字，不会出现「同一天两个时刻一个 27 天一个 28 天」，也不会
 * 出现「相邻两天都挂 27 天」。跨 DST 当天一天是 23h / 25h，毫秒除法会偏 ±1 天；归零到
 * 分量后按 UTC 零点做差，恒为整 24h，夏令时不会来回翻。
 *
 * 实算反例（基准 12/10 03:21）：
 *
 * | 到期时刻 | 旧四舍五入（毫秒 / 天） | 本地日历日差（正确） |
 * | --- | --- | --- |
 * | 01/05 20:00 | 还剩 27 天 | 还剩 26 天 |
 * | 01/06 08:00 | 还剩 27 天 | 还剩 27 天 |
 * | 01/06 20:00 | 还剩 28 天 | 还剩 27 天 |
 *
 * 过期侧同理：≥1 天「已过期 N 天」，不足一天才给小时（「已过期 12 小时」）。
 */
export function expiryText(expiresAt: number | null, now: number): string {
  if (expiresAt === null) return "到期时间未知";
  const remainingMs = expiresAt - now;
  if (!Number.isFinite(remainingMs)) return "到期时间未知";
  if (remainingMs <= 0) {
    const expiredMs = -remainingMs;
    if (expiredMs < DAY_MS) return `已过期 ${Math.max(1, Math.floor(expiredMs / HOUR_MS))} 小时`;
    const expiredDays = Math.max(1, -localCalendarDayDiff(expiresAt, now));
    return `已过期 ${expiredDays} 天`;
  }
  if (remainingMs < DAY_MS) {
    const hours = Math.floor(remainingMs / HOUR_MS);
    if (hours >= 1) return `还剩 ${hours} 小时`;
    // 不足一小时：向下取整到分钟，但至少「还剩 1 分钟」（不能出现「还剩 0 分钟」）。
    return `还剩 ${Math.max(1, Math.floor(remainingMs / MINUTE_MS))} 分钟`;
  }
  const days = localCalendarDayDiff(expiresAt, now);
  return `还剩 ${Math.max(1, days)} 天`;
}

/** 本地日期分量拼成的 UTC 零点毫秒：跨 DST / 闰日都按分量归零，不碰本地 23h / 25h 的一天。 */
function localDayUtc(ts: number): number {
  const date = new Date(ts);
  return Date.UTC(date.getFullYear(), date.getMonth(), date.getDate());
}

/**
 * 本地日历日差：到期日 - 今天，单位「天」。
 *
 * 先归零到本地日期分量再做差；UTC 零点之间恒为整 24h，避免夏令时当天 23h / 25h 让
 * 毫秒除法偏 ±1 天。与 `shortDate` 取的是同一套本地日期分量。
 */
function localCalendarDayDiff(expiresAt: number, now: number): number {
  return Math.round((localDayUtc(expiresAt) - localDayUtc(now)) / DAY_MS);
}

/** 细条比例：剩余天数 / 30 天，夹在 [4%, 100%]；过期给 4%（看得见的一小截红）。 */
export function expiryRatio(expiresAt: number | null, now: number): number | null {
  if (expiresAt === null) return null;
  const remainingMs = expiresAt - now;
  if (!Number.isFinite(remainingMs)) return null;
  if (remainingMs <= 0) return EXPIRY_BAR_MIN_RATIO;
  const ratio = remainingMs / (EXPIRY_BAR_WINDOW_DAYS * DAY_MS);
  return Math.min(1, Math.max(EXPIRY_BAR_MIN_RATIO, ratio));
}

/**
 * 凭据状态优先的展示结论（ISS-12）。
 *
 * - `revoked`：`needsReloginConfirmed === true`，后端已按确定性判据（12153 / `invalid_grant`
 *   吊销前缀、或缺 RT 且确无明文）确认吊销；
 * - `pending`：`needsRelogin === true` 但未确认——可能只是网络 / 5xx，不能写死「已失效」；
 * - `normal`：没有重登标记，按到期时间正常展示。
 */
export type CredentialExpiryState = "revoked" | "pending" | "normal";

/** 由账号状态派生凭据展示态；`needsReloginConfirmed` 缺省（旧后端）按未确认处理。 */
export function credentialExpiryState(account: AccountMeta): CredentialExpiryState {
  if (account.needsRelogin === true) {
    return account.needsReloginConfirmed === true ? "revoked" : "pending";
  }
  return "normal";
}

/**
 * 到期列 tooltip（ISS-12 状态优先 + 语义澄清）。
 *
 * - 这是**本地记录**的凭据到期时间，不是实时有效性；原始 `expiresAt` 保留在记录里不清空；
 * - 已确认吊销：「因凭据已吊销不再有效」；未确认：「凭据状态待确认，暂不按该时间判断」；
 * - `lastCheckedAt` 有值才附「最近检查：…」；缺失等于「不知道」，不编造时间；
 * - 「积分 401」是取数失败，与凭据失效是两件事，这里不合并判断。
 *
 * `relative` 是正常态下的倒计时文案（「还剩 24 天」）；吊销 / 待确认态不传，避免 tooltip
 * 又把倒计时带回上屏。
 */
export function expiryTitle(
  state: CredentialExpiryState,
  expiresAt: number | null,
  relative: string | null,
  lastCheckedAt: number | null | undefined,
  now: number,
): string | null {
  const dateText =
    expiresAt === null ? "账号库里没有记录到期时间" : `上次记录的到期时间为 ${shortDate(expiresAt)}`;
  const parts: string[] = [`本地记录的凭据到期时间：${dateText}`];
  if (state === "revoked") {
    parts.push("因凭据已吊销不再有效");
  } else if (state === "pending") {
    parts.push("凭据状态待确认，暂不按该时间判断（可能是网络或服务暂时异常）");
  } else if (relative) {
    parts.push(relative);
  }
  const checked = formatElapsedSince(lastCheckedAt, now);
  if (checked !== null) parts.push(`最近检查：${checked}`);
  return parts.join(" · ");
}

/** 积分失败的重试短语：`12/05 21:41 再试` / `不再自动重试`。 */
export function creditRetryText(failure: CreditFailureState | undefined): string | null {
  if (!failure) return null;
  if (!isUsableTimestamp(failure.nextRetryAt)) return "不再自动重试";
  return `${formatDateTime(failure.nextRetryAt)} 再试`;
}

/** 积分的展示结论（文字 + 语气 + 是否失败 + 排序值）。 */
export interface CreditDisplay {
  /**
   * 行内**短标签**：`积分异常` / `积分 401` / `1,680 积分 · 2 个包` / `积分 —`。
   *
   * 失败时这里**只放「哪儿坏了」**：完整结论（「登录状态异常，需要重新登录」这类一整句）
   * 会在 1080 档被挤成「登录状态异常，需要重新…」，看起来像一个被截断的第三个徽标，
   * 用户反而读不到结论。完整句进 `title`（悬停）与建议行（总能看全）。
   */
  text: string;
  tone: CreditTone;
  /** 悬停全文（失败时的完整中文结论 + 下次重试时刻 + 原始错误）；`null` = 不需要。 */
  title: string | null;
  failed: boolean;
  value: number | null;
  /** 从未成功查到过（且没有失败记录、不在查询中）。 */
  never: boolean;
}

/** 积分失败档位 → 行内短标签（≤4 个汉字，永不触发省略号）。 */
export function creditShortLabel(kind: CreditFailureKind): string {
  // 401 / 403 是唯一需要用户立刻动手的那一档，标签里点明状态码，不必悬停就知道去重登。
  if (kind === "unauthorized") return "积分 401";
  return "积分异常";
}

/** 失败态的悬停全文（完整结论 + 重试时刻 + 原始错误串）。 */
function creditFailureTitle(message: string, retry: string | null, detail: string | null): string {
  const head = retry ? `${message} · ${retry}` : message;
  return detail ? `${head}（原始错误：${detail}）` : head;
}

/**
 * 积分位文案（规格 §4 D 的 6 种情况）。
 *
 * 顺序有意义：失败记录 > 上次结果失败 > 成功 > 信封未解密 > 查询中 > 从未成功。
 * 信封那档必须排在「从未成功」之前——否则会把「没开解密」说成「还没有查过」，
 * 用户会一直点刷新却永远查不到（#9 的原始缺口）。
 */
export function creditDisplay(
  credit: CreditExpiry | undefined,
  failure: CreditFailureState | undefined,
  loading: boolean,
  envelopeBlocked: boolean,
): CreditDisplay {
  if (failure) {
    const retry = creditRetryText(failure);
    return {
      text: creditShortLabel(failure.kind),
      tone: failure.kind === "unauthorized" ? "danger" : "warning",
      title: creditFailureTitle(failure.message, retry, failure.detail ?? null),
      failed: true,
      value: null,
      never: false,
    };
  }
  if (credit && credit.ok === false) {
    const info = classifyCreditFailure(credit.error ?? "积分查询失败");
    return {
      text: creditShortLabel(info.kind),
      tone: info.kind === "unauthorized" ? "danger" : "warning",
      title: creditFailureTitle(info.message, null, info.detail || null),
      failed: true,
      value: null,
      never: false,
    };
  }
  if (credit?.ok === true) {
    if (credit.unlimited) {
      return {
        text: "不限量",
        tone: "normal",
        title: null,
        failed: false,
        value: Number.POSITIVE_INFINITY,
        never: false,
      };
    }
    const total = typeof credit.totalRemaining === "number" ? credit.totalRemaining : null;
    const packages = (credit.resources ?? []).filter((resource) => (resource.remaining ?? 0) > 0).length;
    return {
      text: `${formatAmount(total)} 积分 · ${packages} 个包`,
      tone: "normal",
      title: null,
      failed: false,
      value: total,
      never: false,
    };
  }
  if (envelopeBlocked) {
    return {
      text: "积分 —",
      tone: "muted",
      title: "没开只读解密，本工具读不到该账号的积分",
      failed: false,
      value: null,
      never: false,
    };
  }
  if (loading) {
    return { text: "积分 查询中…", tone: "muted", title: null, failed: false, value: null, never: false };
  }
  return {
    text: "积分 — · 还没有成功查过",
    tone: "muted",
    title: null,
    failed: false,
    value: null,
    never: true,
  };
}

/** 第二行的「今日签到」段：两档都支持签到（#119 起国际版已支持），给出「已签 / 未签 / —」。 */
export function checkinSegment(
  _account: AccountMeta,
  checkedIn: boolean | undefined,
  _travel: TravelStatus | undefined,
): CheckinSegment {
  if (checkedIn === true) return { text: "已签", tone: "ok", title: "今日已签到" };
  if (checkedIn === false) return { text: "未签", tone: "muted", title: "今日未签到" };
  return { text: EMPTY_TEXT, tone: "muted", title: "签到状态还没查到" };
}

/** 第二行的「上次切号」段。 */
export function lastUsedSegment(account: AccountMeta, now: number): LastUsedSegment {
  const at = isUsableTimestamp(account.lastUsedAt) ? account.lastUsedAt : null;
  if (at === null) return { text: "从未", clientText: null, title: null, at: null };
  return {
    text: formatLastUsedAgo(at, now) ?? "从未",
    clientText: lastUsedClientLabel(account.lastUsedClient) ?? null,
    title: formatStatusClock(at),
    at,
  };
}
