import { Fragment, type ReactNode } from "react";
import {
  CalendarCheck2,
  CalendarDays,
  CalendarOff,
  Gauge,
  History,
  PlaneTakeoff,
  Star,
} from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { formatCheckinProgress } from "@/lib/checkin-progress";
import { cn } from "@/lib/utils";
import type {
  AccountMark,
  AccountMeta,
  CheckinConfig,
  CheckinSnapshot,
  CredentialConfig,
  RateLimitBorrowed,
  RateLimitEntry,
  TravelStatus,
} from "@/lib/types";

import { chipClass } from "./chip-class";
import { credentialChipState, reloginChipState } from "./credential-state";
import { keepaliveOverdueChip } from "./keepalive-overdue-chip";
import { refreshFailureChip } from "./refresh-failure-chip";
import {
  formatLastUsedAgo,
  formatRateLimitClock,
  formatRateLimitModelShort,
  formatRateLimitRemaining,
  jetbrainsTooltip,
  lastUsedAriaLabel,
  lastUsedClientLabel,
  travelTooltip,
  vscodeExtTooltip,
} from "./formatters";
import { AccountMarkChip } from "./mark-chip";
import { HiddenStatusChips } from "./overflow-chip";
import { selectCompactStatusChips, STATUS_PRIORITY, type StatusChipDescriptor } from "./status-selection";
import type { RenewalStatusInfo } from "./types";

// 兼容既有导入方（`credit-section.tsx` 仍从本模块取 chipClass）。
export { chipClass };

/**
 * 凭据相关文案的真实来源已挪到 `credential-state.ts`（R9-07：chip 按「有效读取能力」
 * 派生成两态，判定必须脱离渲染层才测得动）。这里保留 re-export，既有导入方不受影响。
 */
export {
  DECRYPTABLE_CREDENTIAL_HINT,
  DECRYPTABLE_CREDENTIAL_LABEL,
  ENCRYPTED_CREDENTIAL_HINT,
  ENCRYPTED_CREDENTIAL_LABEL,
  ENCRYPTED_CREDENTIAL_PROBE_FAILED_HINT,
  ENCRYPTED_CREDENTIAL_READ_OFF_HINT,
  RELOGIN_RECOVERY_HINT,
} from "./credential-state";

/**
 * 卡片头部的状态 chip 区：标记 / 企业版 / 签到 / 旅行 / 最近切换 / 限额 / 失效 /
 * 建议优先 / 多端在用。
 *
 * R5-05 起把「一串条件 JSX」重构成数据数组 `StatusChipDescriptor[]`：
 * - 非紧凑卡：全部渲染，顺序与改造前一致（视觉零变化）；
 * - 紧凑卡：按优先级只留 3 个槽位（标记钉住、永不收起），其余折叠成 `+N`，
 *   保证 340px 宽度下账号名可读、标记不被挤掉。
 */
export function AccountStatusChips({
  account,
  activeProductCount,
  autoCheckinAllowed,
  compact,
  creditPriority,
  credentialConfig,
  keepaliveConfig,
  now,
  onEditMark,
  rateLimits,
  rateLimitBorrowed,
  /** 续期状态的**纯信息**形态（ISS-08）：标题行 chip，tooltip 承载原因/恢复说明。 */
  renewalStatus,
  todayCheckedIn,
  checkinInfo,
  travelStatus,
}: {
  account: AccountMeta;
  /** 正在使用的客户端数量（≥2 且非紧凑时显示汇总 chip）。 */
  activeProductCount: number;
  autoCheckinAllowed?: boolean;
  compact: boolean;
  creditPriority?: boolean;
  /**
   * 凭据解密设置（R9-07）。`null` / 缺省 = 尚未加载或读取失败：信封账号维持
   * 「凭据已加密」，不因为没有配置就猜「按需解密」。
   */
  credentialConfig?: CredentialConfig | null;
  keepaliveConfig?: CheckinConfig | null;
  /** 限额倒计时的本地时钟（每秒推进）。 */
  now: number;
  /** 点击标记图标 → 打开标记对话框（有标记时才渲染图标）。 */
  onEditMark?: () => void;
  rateLimits?: RateLimitEntry[];
  rateLimitBorrowed?: RateLimitBorrowed | null;
  /**
   * 续期状态（ISS-08）：`cardRenewalBadge` 的 `action === null` 形态。
   *
   * 与「需重新登录」不是同一件事（那条说账号本身失效），与「凭据已加密」也不重复；
   * 因此单独出一个 chip，文案直接用后端状态的前端投影，不自创。
   */
  renewalStatus?: RenewalStatusInfo | null;
  todayCheckedIn?: boolean;
  /** 今日签到快照（#119）：tooltip 里展示本月累计天数与 3/7/14 天阶梯进度。 */
  checkinInfo?: CheckinSnapshot;
  travelStatus?: TravelStatus;
}) {
  const chips: StatusChipDescriptor[] = [];
  const checkinProgress = formatCheckinProgress(checkinInfo);
  const checkinTooltip = (base: string) =>
    checkinProgress ? `${base}；${checkinProgress}` : base;

  // 1）用户标记（R5-04）：永远排在状态区首位，且钉住不被 `+N` 收起。
  //    已过期的标记在这里被过滤掉（`activeMark`），但记录仍保留在账号库里。
  const mark = activeMarkOf(account, now);
  if (mark) {
    chips.push({
      key: "mark",
      priority: STATUS_PRIORITY.mark,
      pinned: true,
      detail: mark.text,
      node: <AccountMarkChip mark={mark} now={now} onEdit={onEditMark} />,
    });
  }

  // 2）企业版标注（issue #167）：身份属性优先于状态 chip。
  //    紧凑卡片单行头部放不下（会挤掉账号名），徽标改在积分区显示。
  if (!compact && account.isEnterprise) {
    chips.push({
      key: "enterprise",
      priority: STATUS_PRIORITY.enterprise,
      detail: "企业版",
      node: <Badge variant="secondary" className={chipClass}>企业版</Badge>,
    });
  }

  // 3）自动签到被关闭（配置状态）。
  if (autoCheckinAllowed === false) {
    chips.push({
      key: "autoCheckinOff",
      priority: STATUS_PRIORITY.autoCheckinOff,
      detail: "自动签到已关闭",
      node: statusIconChip({
        icon: <CalendarOff className="size-3.5" />,
        label: "自动签到已关闭",
        tooltip: checkinTooltip(
          `${todayCheckedIn === undefined ? "" : todayCheckedIn ? "今日已签到。" : "今日未签到。"}该账号已关闭自动签到，刷新时也会忽略，仍可手动签到`,
        ),
        variant: "secondary",
      }),
    });
  }

  // 4）今日签到状态。
  if (autoCheckinAllowed !== false && todayCheckedIn !== undefined) {
    chips.push(
      todayCheckedIn
        ? {
            key: "checkinDone",
            priority: STATUS_PRIORITY.checkinDone,
            detail: "今日已签到",
            node: statusIconChip({
              icon: <CalendarCheck2 className="size-3.5" />,
              label: "今日已签到",
              tooltip: checkinTooltip("今日已签到"),
              variant: "success",
            }),
          }
        : {
            key: "checkinPending",
            priority: STATUS_PRIORITY.checkinPending,
            detail: "今日未签到",
            node: statusIconChip({
              icon: <CalendarDays className="size-3.5" />,
              label: "今日未签到",
              tooltip: checkinTooltip("今日未签到"),
              variant: "secondary",
            }),
          },
    );
  }

  // 5）旅行状态（纯信息）。
  const travel = travelChip(travelStatus, compact);
  if (travel && travelStatus) {
    chips.push({
      key: "travel",
      priority: STATUS_PRIORITY.travel,
      detail: travelTooltip(travelStatus),
      node: travel,
    });
  }

  // 6）最近切换（issue #184）：本机最后一次把该账号切到某个客户端。
  //    没有任何记录（旧账号库 / 从未切换过）时**不渲染**，也不显示「从未」这类噪音。
  const lastUsed = lastUsedChip(account, now, compact);
  if (lastUsed) {
    chips.push({
      key: "lastUsed",
      priority: STATUS_PRIORITY.lastUsed,
      detail: lastUsed.label,
      node: lastUsed.node,
    });
  }

  // 7）模型限额（直接影响当前任务）。
  const limits = rateLimitInfo(rateLimits, now, rateLimitBorrowed);
  if (limits) {
    chips.push({
      key: "rateLimit",
      priority: STATUS_PRIORITY.rateLimit,
      detail: limits.summary,
      node: rateLimitChip(rateLimits, now, rateLimitBorrowed, compact),
    });
  }

  // 8）凭据形态（R6-02）/ 需重新登录 / Token 已过期。
  // R6-02：信封（加密）凭据的账号不是坏了，只是本工具读不到明文，历史上却被误标成
  // `needsRelogin`。这类账号改显示凭据 chip，不再显示「需重新登录」。
  // R9-07：信封账号的文案改由 `credentialChipState` 按**有效读取能力**派生 —— 只读解密
  // 开着且平台探测没失败时是「按需解密」，否则仍是「凭据已加密」并给出具体原因。
  // 槽位（`key` / `priority`）不变，紧凑卡的 `+N` 选择逻辑因此完全不受影响。
  const credential = credentialChipState(account, credentialConfig);
  if (credential) {
    chips.push({
      key: "credential",
      priority: STATUS_PRIORITY.credential,
      detail: credential.label,
      node: (
        <Badge variant="secondary" className={chipClass} title={credential.hint}>
          {credential.label}
        </Badge>
      ),
    });
    chips.push({
      key: "keepaliveUnavailable",
      priority: STATUS_PRIORITY.keepaliveUnavailable,
      detail: "无法自动保活",
      node: (
        <Badge
          variant="warning"
          className={chipClass}
          title="该账号使用客户端加密信封，后台无法自动续期；账号可能被上游回收。"
        >
          无法自动保活
        </Badge>
      ),
    });
  } else {
    // `credentialKind` 缺省（旧后端 / 旧快照）与 `plain` / `missing` 都走这里：行为与改造前一致。
    // Q24：文案与 hover 说明改由 `reloginChipState` 派生 —— 「已确认吊销」与「未确认」必须
    // 说得不一样：前者后台已经不会再重试一次（刷新 / 复核 / 重试入队三处闸门同源），
    // 用户看到同一句「需重新登录」根本分不出「等一下会自愈」和「等多久都不会好」。
    const relogin = reloginChipState(account, now);
    if (relogin) {
      chips.push({
        key: "relogin",
        priority: STATUS_PRIORITY.relogin,
        detail: relogin.label,
        node: (
          <Badge variant="warning" className={chipClass} title={relogin.hint}>
            {relogin.label}
          </Badge>
        ),
      });
    }
  }

  // 8.5）续期状态（ISS-08）：只在「不需要用户动作」时走 chip；需要动作的形态
  //      （claim / relogin）由卡内 `RenewalNoticeBar` 承载，两者互斥（见 `accounts-grid`）。
  //      这里不新增同义黄标：文案是「官方客户端正在使用 / 本机只读 / 官方客户端持有（可切回）/
  //      所有权待确认」，与上面的「需重新登录」「凭据已加密」语义不重叠。
  if (renewalStatus) {
    chips.push({
      key: "renewalStatus",
      priority: STATUS_PRIORITY.renewalStatus,
      detail: renewalStatus.label,
      node: (
        <Badge
          variant={renewalStatus.tone === "muted" ? "secondary" : renewalStatus.tone}
          className={chipClass}
          title={renewalStatus.detail ?? renewalStatus.label}
        >
          {renewalStatus.label}
        </Badge>
      ),
    });
  }

  // Q9：判据与文案都由 `keepaliveOverdueChip` 决定（到期为主、缺 `expiresAt` 才退化到闲置）；
  // 颜色跟着分级走：`danger`（<3 天 / 已过期）用红，`warning`（<keepalive_days）用黄。
  // 卡片这一段**不得**再自己算时间差，否则又会出现「卡片与托盘各说一套」。
  const keepaliveOverdue = keepaliveOverdueChip(account, keepaliveConfig, now);
  if (keepaliveOverdue) {
    chips.push({
      key: "keepaliveOverdue",
      priority: STATUS_PRIORITY.keepaliveOverdue,
      detail: keepaliveOverdue.label,
      node: (
        <Badge
          variant={keepaliveOverdue.level === "danger" ? "danger" : "warning"}
          className={chipClass}
          title={keepaliveOverdue.hint}
        >
          {keepaliveOverdue.label}
        </Badge>
      ),
    });
  }

  // 9）续期未保存（R13 T1.4）：后端 `refresh_failed_reason` 在卡片上的一句话。
  //    与上面「需重新登录」是两件事：账号多数时候仍然可用（原凭据还在，或新凭据已在内存），
  //    文案因此不写「失败」而写「未保存」，下一步也不强推重登。
  const refreshFailure = refreshFailureChip(account);
  if (refreshFailure) {
    chips.push({
      key: "refreshFailed",
      priority: STATUS_PRIORITY.refreshFailed,
      detail: refreshFailure.label,
      node: (
        <Badge variant="warning" className={chipClass} title={refreshFailure.hint}>
          {refreshFailure.label}
        </Badge>
      ),
    });
  }

  // 10）建议优先使用（有即将到期积分）。
  if (creditPriority) {
    chips.push({
      key: "creditPriority",
      priority: STATUS_PRIORITY.creditPriority,
      detail: "建议优先使用",
      node: (
        <Tooltip>
          <TooltipTrigger asChild>
            <Badge variant="warning" className={cn(chipClass, "px-1")} aria-label="建议优先">
              <Star className="size-3.5" />
            </Badge>
          </TooltipTrigger>
          <TooltipContent side="top">建议优先使用</TooltipContent>
        </Tooltip>
      ),
    });
  }

  // 11）多端在用汇总（非紧凑，纯信息）。
  if (!compact && activeProductCount >= 2) {
    chips.push({
      key: "multiTool",
      priority: STATUS_PRIORITY.multiTool,
      detail: `${activeProductCount} 个工具正在使用`,
      node: (
        <Badge variant="secondary" className={cn(chipClass, "text-muted-foreground")}>
          {activeProductCount} 个工具正在使用
        </Badge>
      ),
    });
  }

  // 非紧凑卡：全部渲染，不排序、不截断（与改造前视觉一致）。
  if (!compact) {
    return (
      <>
        {chips.map((chip) => (
          <Fragment key={chip.key}>{chip.node}</Fragment>
        ))}
      </>
    );
  }

  // 紧凑卡：3 槽 + `+N`。
  const { visible, hidden } = selectCompactStatusChips(chips);
  return (
    <>
      {visible.map((chip) => (
        <Fragment key={chip.key}>{chip.node}</Fragment>
      ))}
      {hidden.length > 0 && <HiddenStatusChips hidden={hidden} />}
    </>
  );
}

/** 卡片上应当展示的标记（已过期返回 null，与 `formatters.activeMark` 同语义）。 */
function activeMarkOf(account: AccountMeta, now: number): AccountMark | null {
  const mark = account.mark;
  if (!mark) return null;
  if (typeof mark.expiresAt === "number" && mark.expiresAt <= now) return null;
  return mark;
}

/**
 * 「最近切换」chip（issue #184）：显式相对时间 + hover 说明来源端。
 *
 * - 没有任何记录（`lastUsedAt` 缺失 / 非正数）返回 `null`：卡片上什么都不显示，
 *   不出现「从未切换」；
 * - 非紧凑卡：`⟳ 3 小时前`（图标 + 相对时间），hover 给「最近切换：3 小时前 · 来自 VS Code 插件」；
 * - 紧凑卡：只留图标，文案全部进 tooltip（账号名优先，不给纯信息 chip 让位）。
 *
 * `label` 是读屏与 `+N` tooltip 共用的纯文本，保证视觉与读屏拿到同一份信息。
 */
function lastUsedChip(
  account: AccountMeta,
  now: number,
  compact: boolean,
): { node: ReactNode; label: string } | null {
  const lastUsedAt = account.lastUsedAt;
  const ago = formatLastUsedAgo(lastUsedAt, now);
  // `ago` 为空即「从未记录」：徽标整体不渲染（`lastUsedAt` 的合法性由 `ago` 一并判定）。
  if (!ago || typeof lastUsedAt !== "number") return null;
  const label = lastUsedAriaLabel(lastUsedAt, now, account.lastUsedClient);
  const source = lastUsedClientLabel(account.lastUsedClient);
  const tooltip = source ? `最近切换：${ago} · 来自 ${source}` : `最近切换：${ago}`;

  if (compact) {
    return {
      label,
      node: statusIconChip({
        icon: <History className="size-3.5" />,
        label,
        tooltip,
        variant: "secondary",
        muted: true,
      }),
    };
  }

  return {
    label,
    node: (
      <Tooltip>
        <TooltipTrigger asChild>
          <Badge
            variant="secondary"
            className={cn(chipClass, "gap-1 px-1.5 text-muted-foreground")}
            aria-label={label}
          >
            <History className="size-3.5" aria-hidden="true" />
            {ago}
          </Badge>
        </TooltipTrigger>
        <TooltipContent side="top">{tooltip}</TooltipContent>
      </Tooltip>
    ),
  };
}

export function statusIconChip({
  icon,
  label,
  tooltip,
  variant,
  count,
  muted,
}: {
  icon: ReactNode;
  label: string;
  tooltip: ReactNode;
  variant: "secondary" | "success" | "warning" | "danger";
  /** 数量角标；≤1 时不显示（单个受限模型不需要角标）。 */
  count?: number;
  /** 置灰（未激活状态，如「未旅行」）：图标与角标一起使用 muted 前景色。 */
  muted?: boolean;
}) {
  const badge = count != null && count > 1;
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Badge
          variant={variant}
          className={cn(chipClass, "px-1", badge && "gap-0.5", muted && "text-muted-foreground")}
          aria-label={label}
        >
          {icon}
          {badge ? (
            <span
              aria-hidden="true"
              className="flex h-3 min-w-3 items-center justify-center rounded-full bg-warning px-0.5 text-[9px] font-semibold leading-none tabular-nums text-white"
            >
              {count}
            </span>
          ) : null}
        </Badge>
      </TooltipTrigger>
      <TooltipContent side="top">{tooltip}</TooltipContent>
    </Tooltip>
  );
}

function travelIconChip({
  label,
  tooltip,
  variant,
  muted,
}: {
  label: string;
  tooltip: string;
  variant: "secondary" | "success";
  muted?: boolean;
}) {
  return statusIconChip({ icon: <PlaneTakeoff className="size-3.5" />, label, tooltip, variant, muted });
}

export function travelChip(status: TravelStatus | undefined, compact = false) {
  if (!status) return null;
  // 紧凑卡片：只保留「正在旅行 / 已结束」这类有信息量的状态；「未旅行」「无 Buddy」
  // 是多数账号的常态，留着只会和账号名、限额 chip 争宽度。
  if (compact && (status.label === "untraveled" || status.label === "no-buddy")) return null;
  switch (status.label) {
    case "no-buddy":
      return <Badge variant="secondary" className={cn(chipClass, "text-muted-foreground")}>无 Buddy</Badge>;
    case "traveling":
      return travelIconChip({ label: travelTooltip(status), tooltip: travelTooltip(status), variant: "secondary" });
    case "finished":
      return travelIconChip({ label: travelTooltip(status), tooltip: travelTooltip(status), variant: "success" });
    case "untraveled":
    default:
      // 未旅行是多数账号的常态：只留置灰图标，文案交给 tooltip。
      return travelIconChip({ label: "未旅行", tooltip: "未旅行", variant: "secondary", muted: true });
  }
}

/** 来源标签（与后端 `limits::payload::source_label` 同一套取值）。 */
const SOURCE_LABELS: Record<string, string> = {
  "workbuddy-cn": "WorkBuddy",
  "workbuddy-ai": "WorkBuddy 国际版",
  "codebuddy-cli": "CodeBuddy CLI",
  "codebuddy-ide": "CodeBuddy IDE",
  "codebuddy-cn-ide": "CodeBuddy CN IDE",
  "vscode-ext": "VS Code 插件",
};

const sourceLabelOf = (source?: string) =>
  source ? (SOURCE_LABELS[source] ?? "其它客户端") : null;

interface RateLimitInfo {
  /** 完整描述：`+N` 的 detail 与 `aria-label` 共用，保证两处文案一致。 */
  summary: string;
  /** 紧凑卡文案（只给时刻）：`限额至 明天 08:57`。 */
  compact: string;
  /** 常规卡文案（带模型短名）：`sonnet-4-5 · 明天 08:57 恢复`。 */
  full: string;
  /** 逐条的完整描述（tooltip 正文）。 */
  lines: string[];
  /** 受限模型条数（>1 时徽标带角标）。 */
  count: number;
  borrowed: RateLimitBorrowed | null;
}

/**
 * 限额的纯文本摘要。
 *
 * ISS-11（issue #101）改了两处判定，都是「用户看不到时间」的成因：
 *
 * 1. **自有记录优先**。`borrowed` 原本只要账号有非 vscode 来源就产出，于是
 *    「本账号就是被这台客户端限流」也会走兜底分支，文案变成「WorkBuddy 限流至 …」
 *    「来自 WorkBuddy 的记录」（像在指别处），而且顶掉了能显示模型名的自有记录。
 *    现在只有**该账号一条自有记录都没有**时才用兜底（VS Code 无自有记录的原始场景）。
 * 2. **卡面给出时刻**。紧凑模式默认开启，过去这里只产出一个无文字的 Gauge 图标，
 *    重置时刻藏在 tooltip 里 —— 用户「关掉弹窗就不知道几点恢复」正是这个原因。
 */
function rateLimitInfo(
  limits: RateLimitEntry[] | undefined,
  now: number,
  borrowed?: RateLimitBorrowed | null,
): RateLimitInfo | null {
  const active = (limits ?? [])
    .filter((limit) => Number.isFinite(limit.resetAt) && limit.resetAt > now)
    .sort((left, right) => left.resetAt - right.resetAt);
  const activeBorrowed =
    active.length === 0 && borrowed && Number.isFinite(borrowed.resetAt) && borrowed.resetAt > now
      ? borrowed
      : null;
  if (active.length === 0 && !activeBorrowed) return null;
  const lines = active.map((limit) => {
    const source = sourceLabelOf(limit.source);
    return `${limit.model ?? "未知模型"} · ${formatRateLimitRemaining(limit.resetAt, now)}（${formatRateLimitClock(limit.resetAt, now)}）${source ? ` · 来自${source}` : ""}`;
  });
  if (activeBorrowed) {
    const clock = formatRateLimitClock(activeBorrowed.resetAt, now);
    // 文案用**真实来源**（WorkBuddy / WorkBuddy 国际版 / CodeBuddy CLI…），不再笼统说
    // 「其它客户端」：用户看到 WorkBuddy 桌面端限流却写着「其它客户端」会以为是误报。
    return {
      summary: `${activeBorrowed.sourceLabel} 限流至 ${clock}`,
      compact: `限流至 ${clock}`,
      full: `${activeBorrowed.sourceLabel} 限流至 ${clock}`,
      lines,
      count: 0,
      borrowed: activeBorrowed,
    };
  }
  // 多模型时取**最早恢复**的那条上卡面（「我现在该用哪个账号」的直接答案），
  // 其余进 tooltip，条数用角标表示（D29）。
  const earliest = active[0];
  const clock = formatRateLimitClock(earliest.resetAt, now);
  const model = formatRateLimitModelShort(earliest.model);
  // 紧凑卡只留时钟、不写「限额至」：340px 宽、还要和 3~4 个操作图标共用一行，
  // 11 个字会把账号名挤成「软件学…」（实测）。语义由 Gauge 图标 + warning 配色承担，
  // 完整说明在 tooltip。
  const compactLabel = clock;
  return {
    summary: `模型限额：${lines.join("；")}`,
    compact: compactLabel,
    // 顺序是**时刻在前、模型在后**（D28 要求常规卡带模型）：这一行在常规卡里只分到
    // 半行宽（与右侧水印共用），从左到右截断时先切模型、保住时刻 —— 反之会截成
    // 「sonnet-4-5 · 明天 08:…」，把用户唯一想要的信息吃掉（实测）。
    full: model ? `${clock} 恢复 · ${model}` : `限额至 ${clock}`,
    lines,
    count: active.length,
    borrowed: null,
  };
}

/**
 * 限额徽标：**图标 + 文字**（两种卡片形态都是），文字就是恢复时刻。
 *
 * 不复用 `statusIconChip`：那条路径只在 `aria-label`/tooltip 里保留文案，图标本身无字，
 * 这正是 issue #101 的问题（用户不 hover 就永远看不到「几点恢复」）。
 */
function rateLimitBadge({
  label,
  summary,
  tooltip,
  count,
}: {
  label: string;
  summary: string;
  tooltip: ReactNode;
  count?: number;
}) {
  const badge = count != null && count > 1;
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Badge
          variant="warning"
          className={cn(chipClass, "max-w-full gap-1 px-1.5")}
          aria-label={summary}
        >
          <Gauge className="size-3.5 shrink-0" aria-hidden="true" />
          <span className="truncate">{label}</span>
          {badge ? (
            <span
              aria-hidden="true"
              className="flex h-3 min-w-3 shrink-0 items-center justify-center rounded-full bg-warning px-0.5 text-[9px] font-semibold leading-none tabular-nums text-white"
            >
              {count}
            </span>
          ) : null}
        </Badge>
      </TooltipTrigger>
      <TooltipContent side="top">{tooltip}</TooltipContent>
    </Tooltip>
  );
}

export function rateLimitChip(
  limits: RateLimitEntry[] | undefined,
  now: number,
  borrowed?: RateLimitBorrowed | null,
  /** 紧凑卡片空间不足：文案只留时刻，模型名进 tooltip（D28）。 */
  compact = false,
) {
  const info = rateLimitInfo(limits, now, borrowed);
  if (!info) return null;
  const { summary, compact: compactLabel, full, lines, count, borrowed: activeBorrowed } = info;

  // 13-B：VS Code 无自有记录时才给「兜底提示」，不把其它客户端的模型限额冒充成 VS Code 的。
  if (activeBorrowed) {
    return rateLimitBadge({
      label: compact ? compactLabel : full,
      summary,
      tooltip: (
        <span className="flex flex-col gap-0.5 text-[11px] leading-4">
          <span>来自 {activeBorrowed.sourceLabel} 的记录；当前客户端用到同一账号/模型时可能同样受限。</span>
          {lines.map((line) => (
            <span key={line}>{line}</span>
          ))}
        </span>
      ),
    });
  }
  return rateLimitBadge({
    label: compact ? compactLabel : full,
    summary,
    // 多模型时会有多行，字号比全局 TooltipContent（text-xs）再小一号。
    tooltip: (
      <span className="flex flex-col gap-0.5 text-[11px] leading-4">
        {lines.map((line) => (
          <span key={line}>{line}</span>
        ))}
      </span>
    ),
    count,
  });
}

export { jetbrainsTooltip, vscodeExtTooltip };
