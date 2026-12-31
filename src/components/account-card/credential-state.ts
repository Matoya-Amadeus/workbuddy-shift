import type { AccountMeta, CredentialConfig } from "@/lib/types";

/**
 * 信封账号的凭据 chip 该说什么（R9-07）：按**有效读取能力**派生，而不是按 token 的存储形态。
 *
 * # 为什么需要这个模块
 *
 * R6-02 加「凭据已加密」时它是对的：那时候信封账号确实读不了明文，chip 是在替换一个
 * 更误导的「需重新登录」。R6-06 之后只读解密默认开启，信封账号的积分与官方用量已经
 * 走「读本机 live 凭据 → 内存解密 → 发请求」这条路 —— 积分都显示出来了，chip 还挂着
 * 「凭据已加密」，用户只能读成「这账号其实还是不能用」。
 *
 * chip 要回答的问题因此从「token 是什么形态」变成「**现在能不能读**」：
 * - 能读（只读解密开 + 平台探测没失败）→「按需解密」；
 * - 读不了 → 仍然是「凭据已加密」，但 tooltip 说清是**哪一种**读不了、该怎么修。
 *
 * # 为什么是纯函数
 *
 * 判定要同时看账号与全局配置，放进 `status-chips.tsx` 只能靠渲染测试覆盖；而该文件已在
 * ARCHITECTURE 的「>500 行」豁免表里，继续堆判定会让它更难拆。这里不 import React、
 * 不读后端，输入是账号与配置，输出是纯数据。
 */

/**
 * 「在账号菜单里点「重新登录」」——账号真的失效时**唯一**的恢复路径（R6-05 / R6-02 共用）。
 *
 * R14 T21：原位重登（R13 T1.4）上线后，恢复路径不再是「删号重扫」——那会让用户丢掉
 * 备注、标记与最近切号记录。账号卡片菜单里就有「重新登录」，写原位入口才和界面对得上。
 *
 * 只在这一处定义：失效提示、凭据 chip 的三种加密说明都要提它，各写一遍必然漂移。
 */
export const OAUTH_RELOGIN_RECOVERY = "在账号菜单里点「重新登录」";

/** 「需重新登录 / Token 已过期」chip 的 hover 说明（R6-05）。 */
export const RELOGIN_RECOVERY_HINT = `若客户端仍可正常使用，请${OAUTH_RELOGIN_RECOVERY}`;

/** 未确认的失效标记文案（改造前逐字一致，不新增任何词）。 */
export const RELOGIN_LABEL = "需重新登录";

/**
 * 已确认吊销的文案（Q24 收口）。
 *
 * 「已确认吊销」这四个字是**有据可依**的：后端只在 `needsReloginConfirmed` 为真时给它，
 * 而该标记来自服务端 12153 / `invalid_grant` 的确定性结论 —— 后台确实一次都不会再拿这张
 * 废票去重放（刷新、复核、重试入队三处闸门都看同一个判据）。它替用户回答了「为什么它一直
 * 挂在卡片上却从来没变好」：不是还在重试，是修不好了，只能重新登录。
 *
 * 括号里而不是逗号后：chip 宽度有限，括号让「需重新登录」这个已知词排在前面，窄卡上被
 * 截断时读者仍能看懂主干。
 */
export const RELOGIN_CONFIRMED_LABEL = "需重新登录（已确认吊销）";

/** Token 过期（还没到「需重新登录」）时的文案。 */
export const TOKEN_EXPIRED_LABEL = "Token 已过期";

/**
 * 已确认吊销的 hover 说明：**明确指出不会再自动重试**。
 *
 * 与未确认那档的说明必须不同，否则用户看不出「等一下可能会好」和「等多久都不会好」的
 * 区别 —— 这正是 Q24 之前卡片说不清的地方：「需重新登录」挂了三天，用户以为是网络问题。
 */
export const RELOGIN_CONFIRMED_HINT = `服务端已判该账号的登录状态失效，本工具已停止自动续期与重试（不会再试一次）；只有重新登录能恢复。若客户端仍可正常使用，请${OAUTH_RELOGIN_RECOVERY}`;

/**
 * 5.14.2：服务端明确确认该账号的登录会话已被移除（session_revoked）时的文案。
 *
 * 与「已确认吊销」同样不再自动重试，但把原因说清楚：通常是在官方「登录设备管理」里被
 * 移除，或在其他端退出登录，而不是凭据无故失效。缺省该细分时保持旧文案不变。
 */
export const RELOGIN_SESSION_REVOKED_LABEL = "需重新登录（会话已被移除）";

export const RELOGIN_SESSION_REVOKED_HINT = `服务端已确认该账号的登录会话被移除（已在其他端退出或被移出登录设备），本工具已停止自动续期与重试；只有重新登录能恢复。若客户端仍可正常使用，请${OAUTH_RELOGIN_RECOVERY}`;

/** `reloginChipState` 的结论；`label` 由它唯一决定，便于单测逐个钉住。 */
export type ReloginChipReason =
  | "confirmed-revoked"
  | "confirmed-session-revoked"
  | "unconfirmed"
  | "expired";

export interface ReloginChipState {
  label:
    | typeof RELOGIN_CONFIRMED_LABEL
    | typeof RELOGIN_SESSION_REVOKED_LABEL
    | typeof RELOGIN_LABEL
    | typeof TOKEN_EXPIRED_LABEL;
  hint: string;
  reason: ReloginChipReason;
}

/**
 * 「需重新登录 / Token 已过期」chip 的状态派生（Q24）；该 chip 不该出现时返回 `null`。
 *
 * 判定顺序与理由：
 *
 * 1. `needsRelogin && needsReloginConfirmed` → 「需重新登录（已确认吊销）」；
 * 2. `needsRelogin` 但未确认 → 「需重新登录」（改造前行为，保留一次自愈机会的那一档）；
 * 3. 尚未到「需重新登录」但 `expiresAt` 已过 → 「Token 已过期」；
 * 4. 其余 → `null`（不渲染）。
 *
 * `needsReloginConfirmed` 缺省（旧后端 / 旧快照）按 `false` 处理：**不能**退化成「带标记
 * 就是已确认吊销」，那会让老宿主的账号白白少掉一次自动自愈的机会。
 */
export function reloginChipState(
  account: AccountMeta,
  now: number,
): ReloginChipState | null {
  if (account.needsRelogin) {
    if (account.needsReloginConfirmed === true) {
      return account.needsReloginKind === "session_revoked"
        ? {
            label: RELOGIN_SESSION_REVOKED_LABEL,
            hint: RELOGIN_SESSION_REVOKED_HINT,
            reason: "confirmed-session-revoked",
          }
        : {
            label: RELOGIN_CONFIRMED_LABEL,
            hint: RELOGIN_CONFIRMED_HINT,
            reason: "confirmed-revoked",
          };
    }
    return { label: RELOGIN_LABEL, hint: RELOGIN_RECOVERY_HINT, reason: "unconfirmed" };
  }
  if (typeof account.expiresAt === "number" && account.expiresAt < now) {
    return {
      label: TOKEN_EXPIRED_LABEL,
      hint: RELOGIN_RECOVERY_HINT,
      reason: "expired",
    };
  }
  return null;
}

/** 信封（加密）凭据账号的 chip 文案（R6-02）：读不到明文时用它。 */
export const ENCRYPTED_CREDENTIAL_LABEL = "凭据已加密";

/**
 * 能按需解密时的 chip 文案（R9-07）。
 *
 * 只用「按需」两个字交代了范围：解密发生在用到的那一刻、在本机内存里，凭据本身仍是信封。
 */
export const DECRYPTABLE_CREDENTIAL_LABEL = "按需解密";

/**
 * 「按需解密」的 hover 说明。
 *
 * 必须点明**写操作要另外开**：只读解密只管积分与官方用量，用户看到「按需解密」很容易
 * 以为签到 / 旅行也通了（那需要 `decryptWrite`，默认关闭）。
 */
export const DECRYPTABLE_CREDENTIAL_HINT =
  "凭据以加密信封保存；积分与官方用量按需在本机内存解密。签到、旅行等写操作需在设置中另开「写解密」";

/**
 * 「凭据已加密」的默认说明（配置未加载 / 读取失败时用它，与 R6-02 原文一致）。
 *
 * 配置没读到就**不能**断言「读不了」：这种时候只能给出两条通用路径，等配置到了再细分。
 */
export const ENCRYPTED_CREDENTIAL_HINT = `可用本机客户端凭据读取，或${OAUTH_RELOGIN_RECOVERY}`;

/** 只读解密开关关着时的说明：这是用户自己能改的一步，所以直接写路径。 */
export const ENCRYPTED_CREDENTIAL_READ_OFF_HINT =
  "在 设置 → 凭据解密 开启只读解密后，才能查询积分与官方用量";

/** 平台探测明确失败时的说明：本机解不了，换机器或重新登录才有用。 */
export const ENCRYPTED_CREDENTIAL_PROBE_FAILED_HINT =
  `本机平台无法自动解密；请在客户端查看，或${OAUTH_RELOGIN_RECOVERY}`;

/**
 * 判定依据。
 *
 * 单测与后续调参要靠它区分「同一个文案、不同原因」：三种 `encrypted-*` 的 chip 文字
 * 完全一样，只有 hint 与可操作性不同。
 */
export type CredentialChipReason =
  | "decryptable"
  | "read-off"
  | "probe-failed"
  | "config-missing";

export interface CredentialChipState {
  /** 展示文案：只可能是两个常量之一（两态 chip，形态不变）。 */
  label: typeof DECRYPTABLE_CREDENTIAL_LABEL | typeof ENCRYPTED_CREDENTIAL_LABEL;
  /** hover 说明，逐种原因不同。 */
  hint: string;
  /** 为什么是这个文案。 */
  reason: CredentialChipReason;
}

/**
 * 信封账号的凭据 chip 状态；**非信封账号返回 `null`**（不渲染该 chip）。
 *
 * 判定顺序与理由（顺序会影响 `read-off` 与 `probe-failed` 同时成立时的结论）：
 *
 * 1. 非 `envelope` → `null`。`plain` / `missing` / 缺省（旧后端、旧快照）完全走改造前
 *    的「需重新登录 / Token 已过期」逻辑，本模块不参与；
 * 2. 配置未加载（`config == null`，含读取失败）→ 「凭据已加密」+ 通用说明。配置是增强，
 *    首屏不得因为**还没读到**就误判成「按需解密」；
 * 3. `platformProbe === "failed"` → 「凭据已加密」+ 本机不可用说明。**排在只读开关之前**：
 *    平台解不了的时候，让用户去打开只读开关是死路（打开也解不了），先说真话；
 *    探测为 `unknown` 不算失败 —— 那只是「还没验过」，首次使用时会验，Windows 读取侧
 *    还把 `unknown` 归一成 `ok`；
 * 4. `decryptReadOnly !== true` → 「凭据已加密」+ 去设置开启的路径；
 * 5. 其余 → 「按需解密」。写开关不单独出 chip：后端 `resolve_credential_config` 保证
 *    「写开则读必开」，读写差异写在 hint 里。
 */
export function credentialChipState(
  account: AccountMeta,
  config: CredentialConfig | null | undefined,
): CredentialChipState | null {
  if (account.credentialKind !== "envelope") return null;

  if (!config) {
    return {
      label: ENCRYPTED_CREDENTIAL_LABEL,
      hint: ENCRYPTED_CREDENTIAL_HINT,
      reason: "config-missing",
    };
  }

  if (config.platformProbe === "failed") {
    return {
      label: ENCRYPTED_CREDENTIAL_LABEL,
      hint: ENCRYPTED_CREDENTIAL_PROBE_FAILED_HINT,
      reason: "probe-failed",
    };
  }

  if (config.decryptReadOnly !== true) {
    return {
      label: ENCRYPTED_CREDENTIAL_LABEL,
      hint: ENCRYPTED_CREDENTIAL_READ_OFF_HINT,
      reason: "read-off",
    };
  }

  return {
    label: DECRYPTABLE_CREDENTIAL_LABEL,
    hint: DECRYPTABLE_CREDENTIAL_HINT,
    reason: "decryptable",
  };
}
