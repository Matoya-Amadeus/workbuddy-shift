import { useSharedNow } from "@/lib/use-shared-clock";

import { TooltipProvider } from "@/components/ui/tooltip";
import { displayName } from "@/lib/account-display";
import { avatarTone } from "@/lib/avatar-tone";

import { AccountCardActions } from "./account-card/tool-actions";
import { AccountCardHeader } from "./account-card/header";
import { AccountCreditSection } from "./account-card/credit-section";
import type { AccountCardProps } from "./account-card/types";
import { AccountStatusChips } from "./account-card/status-chips";

export function AccountCard(props: AccountCardProps) {
  const {
    account,
    autoCheckinAllowed,
    codebuddyCliActive,
    codebuddyCnIdeActive,
    compact = false,
    creditPriority,
    keepaliveConfig,
    jetbrainsActive,
    rateLimits,
    rateLimitBorrowed,
    todayCheckedIn,
    todayCheckin,
    travelStatus,
    vscodeExtActive,
    workbuddyActive,
  } = props;
  /**
   * 限额图标与标记图标都要随时间自动消失，所以本地每秒走一次时钟：
   * - 限额：官方恢复时刻到了就消失（AC3）；
   * - 标记（R5-04）：`expiresAt` 到了就隐藏，「剩 32 分钟」也要自己走。
   *
   * 「最近切换」（issue #184）与保活倒计时是分钟粒度，走 60 秒桶。
   * 两种间隔都由 `useSharedNow` 共享：1000 张卡最多两个定时器，而不是每卡 1-3 个。
   * 只订阅真正需要的桶；普通卡片（无限额、无标记、无切号、无保活）不订阅。
   */
  const markExpiresAt = account.mark?.expiresAt ?? null;
  const needsFastClock = Boolean(rateLimits?.length) || markExpiresAt !== null;
  const lastUsedAt = account.lastUsedAt ?? null;
  const needsSlowClock =
    lastUsedAt !== null ||
    Boolean(keepaliveConfig && keepaliveConfig.keepalive_days > 0 && !account.needsRelogin);
  const now = useSharedNow(needsFastClock ? 1_000 : needsSlowClock ? 60_000 : null);
  const name = displayName(account);
  const avatarClass = avatarTone(name);
  const activeProductCount = [workbuddyActive, codebuddyCliActive, codebuddyCnIdeActive, vscodeExtActive, jetbrainsActive].filter(Boolean).length;

  return (
    <TooltipProvider>
      <article className="flex min-w-0 flex-col overflow-hidden rounded-[14px] border border-border bg-card shadow-[var(--shadow-card),inset_0_1px_0_var(--card-highlight)] transition-shadow hover:shadow-[var(--shadow-card)]">
        <AccountCardHeader
          {...props}
          name={name}
          avatarClass={avatarClass}
          statusChips={
            <AccountStatusChips
              account={account}
              activeProductCount={activeProductCount}
              autoCheckinAllowed={autoCheckinAllowed}
              compact={compact}
              creditPriority={creditPriority}
              credentialConfig={props.credentialConfig}
              keepaliveConfig={keepaliveConfig}
              now={now}
              onEditMark={props.onShowMark ? () => props.onShowMark?.(props.account) : undefined}
              rateLimits={rateLimits}
              rateLimitBorrowed={rateLimitBorrowed}
              renewalStatus={props.renewalStatus}
              todayCheckedIn={todayCheckedIn}
              checkinInfo={todayCheckin}
              travelStatus={travelStatus}
            />
          }
        />
        {props.decryptWriteHint ? (
          <div className={compact ? "px-3.5 pb-3 pt-2" : "px-5 pb-3 pt-1"}>{props.decryptWriteHint}</div>
        ) : null}
        {/* ISS-08：续期提示条在**卡内**（头部之后、积分区之前），只给内边距，
            浅色底与圆角由 `RenewalNoticeBar` 自己提供，不再形成「第二张卡」。 */}
        {props.renewalNotice ? (
          <div className={compact ? "px-3.5 pb-1 pt-1" : "px-5 pb-1 pt-1"}>{props.renewalNotice}</div>
        ) : null}
        <AccountCreditSection
          account={account}
          compact={compact}
          credit={props.credit}
          creditLoading={props.creditLoading}
          creditUpdatedAt={props.creditUpdatedAt}
          name={name}
        />
        {!compact && <AccountCardActions {...props} />}
      </article>
    </TooltipProvider>
  );
}
