import { useEffect, useRef, useState } from "react";
import { Loader2 } from "lucide-react";

import { AccountCard } from "@/components/account-card";
import {
  DecryptWriteHint,
  shouldShowDecryptWriteHint,
} from "@/components/account-card/decrypt-write-hint";
import { displayName } from "@/lib/account-display";
import type { AccountMeta, AppStatus, CheckinConfig } from "@/lib/types";
import { variantAppName, variantDownloadDomain } from "@/lib/variant";
import { cn } from "@/lib/utils";

import type { AccountsPageController } from "../hooks/use-accounts-page";
import type { RenewalOwnershipController } from "../hooks/use-renewal-ownership";
import { cardRenewalBadge, refreshAllowed, renewalCardPresentation } from "../renewal-ownership";
import { CreditFailureNotice } from "./credit-failure-notice";
import { RenewalNoticeBar } from "./renewal-notice-bar";
import { COLUMN_MIN_WIDTH, distribute, useColumnCount } from "./use-column-count";

function isWorkbuddyCurrent(account: AccountMeta, current: AppStatus["current"] | undefined): boolean {
  if (!current) return false;
  return Boolean(
    (current.uid && (account.uid === current.uid || account.id === current.uid)) ||
      (current.email && account.email === current.email),
  );
}

/** 首屏先渲染多少张卡；剩余的在滚动接近底部时分批追加（issue #80：1000 卡首屏不卡）。 */
const INITIAL_RENDER = 60;
const RENDER_STEP = 30;
/** 追加触发的提前量：离列表底部还有约 600px 就开始准备下一批。 */
const RENDER_MARGIN = "600px 0px";

/**
 * 渐进渲染 + 分批补积分。所有 Hook 都收在这个自定义 Hook 里，供组件在**任何 early return
 * 之前**无条件调用：账号页有加载态/空态两个提前返回，Hook 写在返回之后会违反
 * `rules-of-hooks`（上一版就是这样踩掉的）。
 */
function useProgressiveAccounts(
  orderedAccounts: AccountMeta[],
  ensureCredits: (ids: string[]) => Promise<void>,
) {
  const [renderLimit, setRenderLimit] = useState(INITIAL_RENDER);
  const sentinelRef = useRef<HTMLDivElement | null>(null);
  const renderedAccounts = orderedAccounts.slice(0, Math.min(renderLimit, orderedAccounts.length));
  const hasMore = renderedAccounts.length < orderedAccounts.length;

  /**
   * 滚出来的下一批卡片再补积分：首屏只补 80 个（见 use-accounts-page），这里负责追加批次。
   * 用 `requestedRenderLimit` 记住已经请求过的位置，避免 creditMap 每次更新都重发整批请求。
   */
  const requestedRenderLimit = useRef(0);
  useEffect(() => {
    if (renderLimit <= requestedRenderLimit.current) return;
    const ids = orderedAccounts
      .slice(requestedRenderLimit.current, renderLimit)
      .filter((account) => !account.needsRelogin)
      .map((account) => account.id);
    requestedRenderLimit.current = renderLimit;
    if (ids.length > 0) void ensureCredits(ids);
  }, [renderLimit, orderedAccounts, ensureCredits]);

  useEffect(() => {
    if (!hasMore) return;
    const node = sentinelRef.current;
    if (!node) return;
    if (typeof IntersectionObserver === "undefined") {
      // 老环境/测试：没有观察器就退化成全部渲染（功能优先，不静默丢账号）。
      setRenderLimit(orderedAccounts.length);
      return;
    }
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setRenderLimit((current) => Math.min(current + RENDER_STEP, orderedAccounts.length));
        }
      },
      { rootMargin: RENDER_MARGIN },
    );
    observer.observe(node);
    return () => observer.disconnect();
  }, [hasMore, orderedAccounts.length, renderLimit]);

  return { sentinelRef, renderedAccounts, hasMore };
}

/**
 * 账号卡片网格：加载态、空态（区分国内版 / 国际版文案）与卡片列表。
 *
 * 卡片 props 全部来自账号页控制器，保证与弹窗、工具栏共用同一份状态快照。
 */
export function AccountsGrid({
  page,
  keepaliveConfig,
  renewal,
  highlightAccountId = null,
}: {
  page: AccountsPageController;
  keepaliveConfig: CheckinConfig | null;
  /** 后端所有权快照控制器：账号卡的续期状态徽标与「立即续期」禁用都来自它。 */
  renewal: RenewalOwnershipController;
  /**
   * 需要临时高亮的账号 id（Q29：从「账号总览」点行跳过来时的定位提示）。
   *
   * 只负责画一圈强调环，2 秒后由调用方撤掉；网格本身不持有这个状态，
   * 也不表达「选中」语义（账号没有选中态）。
   */
  highlightAccountId?: string | null;
}) {
  const {
    loading,
    visibleAccounts,
    orderedAccounts,
    variant,
    compact,
    credentialConfig,
    checkinAvailable,
    checkinMap,
    checkinInfoMap,
    autoCheckinSettled,
    excludedCheckinIds,
    autoTravelEnabled,
    travelMap,
    rateLimitEnabled,
    rateLimitMap,
    rateLimitBorrowedMap,
    creditMap,
    creditLoadingMap,
    creditUpdatedAtMap,
    priorityAccountId,
    enabledTools,
    current,
    codebuddyCli,
    codebuddyCliSwitchingId,
    codebuddyCnIde,
    codebuddyIdeSwitchAccount,
    vscodeExt,
    vscodeSwitchAccount,
    jetbrains,
    jetbrainsSwitchTarget,
    cliCurrentAccountId,
    cnIdeCurrentAccountId,
    vscodeExtCurrentAccountId,
    jetbrainsCurrentAccountId,
  } = page;

  // 无条件调用（加载态/空态两个 early return 之前），否则 rules-of-hooks 会报错。
  const { sentinelRef, renderedAccounts, hasMore } = useProgressiveAccounts(
    orderedAccounts,
    page.ensureCredits,
  );

  // ISS-06：按容器宽度分列（1~3 列）。分列后 DOM 为列优先（D12 已接受，详见 use-column-count）。
  // 用 callback ref：加载态 / 空态 early return 时网格还没挂上，RefObject 挂不住观察器。
  const [gridNodeRef, columnCount] = useColumnCount(
    compact ? COLUMN_MIN_WIDTH.compact : COLUMN_MIN_WIDTH.regular,
  );

  if (loading && visibleAccounts.length === 0) {
    return (
      <div className="flex items-center gap-2 py-16 text-sm text-muted-foreground">
        <Loader2 className="animate-spin" />
        加载账号…
      </div>
    );
  }

  if (visibleAccounts.length === 0) {
    return (
      <div className="rounded-xl border border-dashed px-4 py-16 text-center text-sm text-muted-foreground">
        {variant === "ai" ? (
          <>
            <p>暂无国际版账号。</p>
            <p className="mt-2 text-xs leading-5">
              点击上方「OAuth 登录」添加账号；本机已登录的账号也请一并添加，以便随时切回。
              切换前请确认本机已安装 {variantAppName(variant)}（客户端下载域名 {variantDownloadDomain(variant)}）。
            </p>
          </>
        ) : (
          "暂无账号。点击上方「OAuth 登录」接入账号；本机已登录的账号也请一并添加，以便随时切回。"
        )}
      </div>
    );
  }

  /**
   * 信封账号的「打开写解密」首次引导（R6-06 收尾）。
   *
   * 只取**展示顺序里的第一张**信封账号，避免 N 张卡各弹一个相同的提示；
   * 配置未加载 / 已提示过 / 写解密已开启时 `find` 直接落空，不渲染任何东西。
   * 提示通过 `AccountCard` 的 `decryptWriteHint` 槽渲染在**该卡片内部**（头部之后、积分区
   * 之前），不占网格行、不做全页横幅。
   */
  const decryptHintAccount = orderedAccounts.find((account) =>
    shouldShowDecryptWriteHint(account, credentialConfig.config),
  );

  return (
    <>
      {/* 多账号同时失败时只出一条聚合提示（Q17）：避免整页红色，卡片只留轻量角标。 */}
      <CreditFailureNotice />
      <div
        ref={gridNodeRef}
        className="grid min-w-0 items-start gap-5"
        style={{ gridTemplateColumns: `repeat(${columnCount}, minmax(0, 1fr))` }}
      >
        {/* 不再让同排卡片等高：compact 卡片没有底部操作栏，等高时内容短的那张会在卡片
            内部留出一大片空白（2026-12-10 实机截图：完成安全交接后徽标消失，卡片变成空壳）。
            自然高度带来的轻微参差比「空壳卡片」更可接受。ISS-06 起改为列内独立堆叠：
            每列一个 flex 容器，同行最高卡不再决定同列短卡下方的留白。 */}
        {distribute(renderedAccounts, columnCount).map((column, columnIndex) => (
          <div key={columnIndex} className="flex min-w-0 flex-col gap-5">
            {column.map((account) => {
              /* 该账号的续期闸门结论：**只**看后端 allowed + 设备角色（见 refreshAllowed）。
                 为 false 时把 onRefresh 摘掉，卡片菜单里的「立即续期」随之禁用；
                 原因与恢复动作由卡片内的两种形态说明（都来自后端 owner 状态，ISS-08）：
                 信息态 → 标题行 chip，动作态 → 卡内提示条，二者互斥。 */
              const renewalEntry = renewal.map.get(account.id);
              const canRefresh = refreshAllowed(renewal.role, renewalEntry);
              const renewalBadge = cardRenewalBadge(
                renewal.role,
                renewalEntry,
                account.credentialKind,
              );
              const renewalPresentation = renewalCardPresentation(renewalBadge);
              return (
              /* 锚点容器（Q29）：账号总览页点一行会跳到 `/?focus=<id>`，账号页按这个 id 滚动定位。
                 包一层 div 而不是给 AccountCard 加 prop：卡片结构不动，`[&>article]:flex-1` 保证
                 article 仍撑满整格（同排卡片高度一致，与改造前一致）。 */
              <div
                key={account.id}
                id={`account-${account.id}`}
                style={{ contentVisibility: "auto", containIntrinsicSize: "auto 372px" }}
                className={cn(
                  "flex min-w-0 flex-col scroll-mt-8",
                  // 定位高亮（Q29）：只在 `?focus=` 落地后的 2 秒内出现，`ring-offset-*` 让强调环
                  // 与卡片自己的描边分开，不改变卡片本身的任何状态色。
                  highlightAccountId === account.id &&
                    "rounded-[14px] ring-2 ring-primary ring-offset-2 ring-offset-background",
                )}
              >
              <AccountCard
                account={account}
                compact={compact}
                onDelete={page.onDelete}
                onSwitch={page.setSwitchAccount}
                onShowInfo={page.setInfoTarget}
                onShowMark={page.setMarkTarget}
                onCheckin={checkinAvailable ? page.onCheckin : undefined}
                onRefresh={canRefresh ? page.onRefresh : undefined}
                onRelogin={page.setReloginTarget}
                todayCheckedIn={checkinMap[account.id]}
                todayCheckin={checkinInfoMap[account.id]}
                autoCheckinAllowed={checkinAvailable && autoCheckinSettled ? !excludedCheckinIds.has(account.id) : undefined}
                travelStatus={autoTravelEnabled ? travelMap[account.id] : undefined}
                rateLimits={rateLimitEnabled ? rateLimitMap[account.id] : undefined}
                rateLimitBorrowed={rateLimitEnabled ? rateLimitBorrowedMap[account.id] : undefined}
                credit={creditMap[account.id]}
                creditLoading={creditLoadingMap[account.id]}
                creditUpdatedAt={creditUpdatedAtMap[account.id]}
                creditPriority={account.id === priorityAccountId}
                // R9-07：信封账号的 chip 按「有效读取能力」显示，判据是这份全局配置。
                credentialConfig={credentialConfig.config}
                keepaliveConfig={keepaliveConfig}
                // ISS-08：信息态 → 标题行 chip；动作态 → 卡内提示条（二者由同一个徽标分流，互斥）。
                renewalStatus={renewalPresentation.status}
                renewalNotice={
                  renewalPresentation.notice ? (
                    <RenewalNoticeBar
                      account={account}
                      badge={renewalPresentation.notice}
                      claiming={renewal.claimingId === account.id}
                      onClaim={renewal.claim}
                      onRelogin={page.setReloginTarget}
                    />
                  ) : undefined
                }
                workbuddyActive={enabledTools.workbuddy && isWorkbuddyCurrent(account, current)}
                codebuddyCliConfigured={codebuddyCli?.configured && !codebuddyCli.migrationRequired && !codebuddyCli.syncPending && !codebuddyCli.syncInProgress}
                codebuddyCliActive={enabledTools.codebuddyCli && account.id === cliCurrentAccountId}
                codebuddyCliBusy={codebuddyCliSwitchingId !== null}
                onSwitchCodebuddyCli={page.onSwitchCodebuddyCli}
                codebuddyCliLoading={codebuddyCliSwitchingId === account.id}
                codebuddyCnIdeAvailable={Boolean(codebuddyCnIde?.installed)}
                codebuddyCnIdeActive={enabledTools.codebuddyIde && account.id === cnIdeCurrentAccountId}
                codebuddyCnIdeBusy={codebuddyIdeSwitchAccount !== null}
                onSwitchCodebuddyCnIde={page.onSwitchCodebuddyCnIde}
                vscodeExtInstalled={Boolean(vscodeExt?.installed)}
                vscodeExtExtensionInstalled={Boolean(vscodeExt?.extensionInstalled)}
                vscodeExtAvailable={Boolean(vscodeExt?.installed && vscodeExt?.extensionInstalled)}
                vscodeExtActive={enabledTools.vscodeExt && account.id === vscodeExtCurrentAccountId}
                vscodeExtBusy={vscodeSwitchAccount !== null}
                onSwitchVscodeExt={page.setVscodeSwitchAccount}
                jetbrainsInstalled={Boolean(jetbrains?.installed)}
                jetbrainsPluginInstalled={Boolean(jetbrains?.pluginInstalled)}
                jetbrainsAvailable={Boolean(jetbrains?.installed && jetbrains?.pluginInstalled)}
                jetbrainsActive={enabledTools.jetbrains && account.id === jetbrainsCurrentAccountId}
                jetbrainsBusy={jetbrainsSwitchTarget !== null}
                onSwitchJetbrains={page.setJetbrainsSwitchTarget}
                enabledTools={enabledTools}
                featuresDisabled={false}
                decryptWriteHint={
                  decryptHintAccount?.id === account.id ? (
                    <DecryptWriteHint
                      accountName={displayName(account)}
                      compact={compact}
                      busy={credentialConfig.saving}
                      onEnable={credentialConfig.enableWriteDecrypt}
                      onDismiss={credentialConfig.dismissFirstPrompt}
                    />
                  ) : undefined
                }
              />
              </div>
              );
            })}
          </div>
        ))}
      </div>
      {hasMore ? (
        <div ref={sentinelRef} aria-hidden="true" className="h-px w-full" data-accounts-sentinel />
      ) : null}
    </>
  );
}
