import { formatFullDateTime } from "./format";
import type { AccountMeta } from "./types/account";

/**
 * 「立即续期」结果的用户提示（Q8-2）。
 *
 * # 为什么单独一个纯函数模块
 *
 * 一次单账号续期有**九种**收尾形态（见 `AccountMeta.refreshOutcome` 的词表），其中只有
 * `refreshed` 与 `adopted` 真的换到了新凭据；`kept_plaintext` / `skipped_encrypted` 两支
 * **一个请求都没发、一个时间戳都没推进**。此前前端只看 `needsRelogin`：
 * 于是这两支落进 `else` 分支，弹出「Token 已刷新」——用户点完以为有效期往后推了，
 * 实际账号库一个字节都没变（Q9 第 4 条与 Q8 同批修的就是这个假成功）。
 *
 * 判定要能被单测直接断言（不需要渲染 React、不需要 mock sonner），因此这里是纯函数：
 * 输入「点按钮时的账号 + 后端回来那一条 meta」，输出 `{ level, title, description }`。
 * 调用方（`use-accounts-page`）只负责把它交给 `toast[level]`。
 */

/** 提示级别；与 sonner 的四个方法一一对应（`info` 留给「本来就不需要动手」的形态）。 */
export type RefreshToastLevel = "success" | "info" | "warning" | "error";

export interface RefreshResultToast {
  level: RefreshToastLevel;
  /** 一句话标题：用户在 toast 里第一眼看到的东西。 */
  title: string;
  /** 补充说明：账号名 + 有效期 / 原因 / 下一步。 */
  description: string;
}

/** 后端「诊断词表」里本模块需要单独解释的取值（其余取值按缺省处理）。 */
export const REFRESH_OUTCOME = {
  refreshed: "refreshed",
  adopted: "adopted",
  keptPlaintext: "kept_plaintext",
  skippedEncrypted: "skipped_encrypted",
  persistFailed: "persist_failed",
  skippedAtRest: "skipped_at_rest",
  skippedLiveUnreadable: "skipped_live_unreadable",
  skippedCredentialLock: "skipped_credential_lock",
  activeClient: "active_client",
} as const;

/** 账号显示名（与卡片同口径：备注 > 昵称 > 邮箱 > 手机号 > uid > id）。 */
function displayNameOf(account: AccountMeta): string {
  const candidates = [
    account.note,
    account.nickname,
    account.email,
    account.phoneNumber,
    account.uid,
    account.id,
  ];
  for (const value of candidates) {
    if (typeof value === "string" && value.trim()) return value.trim();
  }
  return "该账号";
}

/** 「有效期至 …」；没有可用时间戳时退化成「有效期已更新」，不显示 1970 年。 */
function expiryText(meta: AccountMeta): string {
  const formatted = formatFullDateTime(meta.expiresAt ?? null, "");
  return formatted ? `有效期至 ${formatted}` : "有效期已更新";
}

/**
 * 后端「拿到新凭据但没落盘」时，`refreshFailureReason` 已经是给人看的完整句子
 * （`persist_failure_message` / `HINT` 后缀都在后端）。前端不拼接、不改写，只搬。
 */
function persistFailureDescription(meta: AccountMeta, name: string): string {
  const reason = meta.refreshFailureReason?.trim();
  return reason
    ? `${name}：${reason}`
    : `${name}：新凭据已拿到，但没能写入账号库。请检查磁盘空间与账号库文件权限后重试。`;
}

/**
 * 单账号「立即续期」的提示内容；**永远**返回一条（不存在「静默成功」）。
 *
 * 判定顺序（顺序就是优先级，改之前先想清楚哪一种说法更该出现）：
 *
 * 1. `needsReloginConfirmed === true` → 失败 + 「已确认吊销」：后台已经不再重试，
 *    能做的只有重新登录，不能给任何「稍后自动重试」的暗示；
 * 2. `needsRelogin`（未确认）→ 失败 + 需重新登录（含后端原因）；
 * 3. `refreshSkipped` → 警告：抢不到凭据写入锁，一个字都没写（issue #202）；
 * 4. `refreshOutcome` 逐个分支（见下方注释）；
 * 5. 其余（含**旧后端没有 `refreshOutcome`**）→ 成功 + 有效期：改造前的行为，
 *    老宿主上必须保持逐字不变，否则「升级前端但没升级 core」会变成一片假警告。
 */
export function refreshResultToast(
  account: AccountMeta,
  meta: AccountMeta,
): RefreshResultToast {
  // 账号名取**点按钮时**那一份（`account`）：后端回来的 meta 里 display 字段可能已经被
  // 官方资料更新，但用户在 toast 里认的是他刚点的那个名字。
  const name = displayNameOf(account);

  if (meta.needsReloginConfirmed === true) {
    if (meta.needsReloginKind === "session_revoked") {
      return {
        level: "error",
        title: "需重新登录（会话已被移除）",
        description: `${name}：服务端已确认该账号的登录会话被移除（已在其他端退出或被移出登录设备），本工具已停止自动续期与重试。请在该账号卡片菜单里选「重新登录」。`,
      };
    }
    return {
      level: "error",
      title: "需重新登录（已确认吊销）",
      description: `${name}：服务端已确认该账号的登录状态失效，本工具已停止自动续期与重试。请在该账号卡片菜单里选「重新登录」。`,
    };
  }
  if (meta.needsRelogin) {
    const reason = meta.needsReloginReason?.trim();
    return {
      level: "error",
      title: "续期失败",
      description: `${name}：需重新登录${reason ? `（${reason}）` : ""}`,
    };
  }
  if (meta.refreshSkipped) {
    return {
      level: "warning",
      title: "稍后重试（未写入任何凭据）",
      description: meta.refreshSkippedReason?.trim() || `${name}：这次没有写入任何凭据，请稍后重试。`,
    };
  }

  switch (meta.refreshOutcome) {
    // 旧后端（`refreshOutcome` 缺省）：**必须**保持改造前的结论（成功 + 有效期），
    // 否则「升级前端、没升级 core」的用户会看到满屏「本次未续期」的假警告。
    case undefined:
    // 真的换了新凭据：带上新到期时间，用户点完能立刻确认「续上了」。
    case REFRESH_OUTCOME.refreshed:
    case REFRESH_OUTCOME.adopted:
      return {
        level: "success",
        title: "已续期",
        description: `${name} · ${expiryText(meta)}`,
      };
    // 客户端掌管这一切：本工具**没发请求、没改账号库**，所以绝不能报成功。
    // 给 `info` 而不是 `warning`：这不是异常，是设计如此（R6-01 / R6-02）。
    case REFRESH_OUTCOME.keptPlaintext:
    case REFRESH_OUTCOME.skippedEncrypted:
      return {
        level: "info",
        title: "无需手动续期",
        description: `${name}：该账号由官方客户端维护登录状态，本工具不代为续期，这次没有发出请求、也没有改动账号。`,
      };
    case REFRESH_OUTCOME.activeClient:
      return {
        level: "info",
        title: "无需手动续期",
        description: `${name}：该账号正在官方客户端里使用，自动续期会让两边的登录状态互相顶掉；请用客户端菜单里的续期。`,
      };
    case REFRESH_OUTCOME.skippedAtRest:
      return {
        level: "info",
        title: "该副本不支持续期",
        description: `${name}：这是「按需读取」用的临时副本，续期会轮换掉客户端手里的令牌。`,
      };
    case REFRESH_OUTCOME.persistFailed:
      return {
        level: "error",
        title: "续期成功但未保存",
        description: persistFailureDescription(meta, name),
      };
    case REFRESH_OUTCOME.skippedLiveUnreadable:
      return {
        level: "warning",
        title: "稍后重试（文件正被占用）",
        description: `${name}：客户端的登录文件正在被写入，这次没有续期；等客户端空闲后重试即可。`,
      };
    case REFRESH_OUTCOME.skippedCredentialLock:
    default:
      // `refreshSkipped` 已在上面处理；走到这里的是未知取值（更新版 core 新增了词表）：
      // 按「没拿到新凭据的事实」保守提示，绝不谎报成功。
      return {
        level: "warning",
        title: "本次未续期",
        description: `${name}：这次没有拿到新凭据，账号保持原样。可稍后重试「立即续期」。`,
      };
  }
}
