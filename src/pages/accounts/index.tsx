import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useSearchParams } from "react-router-dom";
import { toast } from "sonner";

import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { KeepaliveNotices } from "@/components/keepalive-notices";
import { useKeepaliveStatus } from "@/hooks/use-keepalive-status";
import { useVisibleInterval } from "@/hooks/use-visible-interval";
import type { AccountMeta, WbVariant } from "@/lib/types";
import { accountVariant, variantLabel } from "@/lib/variant";
import { useAccountsStore } from "@/stores/accounts";

import { AccountsHeader } from "./components/accounts-header";
import { AccountDialogs } from "./components/account-dialogs";
import { AccountsGrid } from "./components/accounts-grid";
import { AccountListToolbar } from "./components/account-list-toolbar";
import { CliSetupAlert } from "./components/cli-setup-alert";
import { DailyActivityPanel } from "./components/daily-activity-panel";
import { KeepaliveNowConfirm } from "./components/keepalive-now-confirm";
import { KeepaliveNowPanel } from "./components/keepalive-now-panel";
import { NoWorkbuddyVariant } from "./components/no-workbuddy-variant";
import { RenewalMigrationPanel } from "./components/renewal-migration-panel";
import { RenewalStatusBanner } from "./components/renewal-status-banner";
import { useAccountsPage } from "./hooks/use-accounts-page";
import { useKeepaliveNow } from "./hooks/use-keepalive-now";
import { useRenewalOwnership } from "./hooks/use-renewal-ownership";
import { variantRenewalGate, renewalActionQueue } from "./renewal-ownership";
import { useDailyActivity } from "./signals/use-daily-activity";

/**
 * 定位高亮持续多久：2 秒后自动撤掉。
 *
 * 刻意**不做**永久选中态：高亮只回答「你要找的是这一张」，不表达「这个账号被选中了」。
 * 永久态会和卡片自己的状态色（需重登 / 到期 / 当前登录）抢视觉，而且离开再回来时
 * 用户会以为它还处于某个操作上下文里。
 */
const FOCUS_HIGHLIGHT_MS = 2_000;

interface FocusAccountOptions {
  /** 已解析好的 `?focus=<accountId>`（`null` = 没有该参数）。由页面层从 Router 取，见 `AccountsPage`。 */
  focusId: string | null;
  /** 把 `focus` 从地址栏消费掉（`replace`，不新增历史条目）。 */
  onConsume: () => void;
  /** 全量账号库（不是当前档位过滤后的列表）：跨档位定位要先靠它找到目标账号。 */
  accounts: AccountMeta[];
  /** 账号库是否在加载（决定「找不到」是真没有，还是还没读到）。 */
  loading: boolean;
  /** 当前实际生效的档位；`undefined` = 没有任何档位启用。 */
  effectiveVariant: WbVariant | undefined;
  /** 设置里启用的档位（切档位前必须确认目标档位是启用的）。 */
  availableVariants: readonly WbVariant[];
  setVariant: (variant: WbVariant) => void;
}

/**
 * 账号总览页跳过来的 `?focus=<accountId>` 落地点（Q29）。
 *
 * 四步，每一步都有**必须先做**的理由：
 *
 * 1. **先找账号**：找不到就明确提示「该账号不存在或已删除」，绝不静默 —— 用户从总览页
 *    点过来却停在页顶、什么都没发生，是最难自查的一种失败；
 * 2. **再对齐档位**：账号页只渲染当前档位的卡片，跨档位账号的锚点在 DOM 里根本不存在。
 *    所以先 `setVariant(该账号的档位)`，等 `effectiveVariant` 变化让这个 effect 再跑一遍
 *    才滚 —— 在同一轮里既切档位又滚动，滚的是「还没渲染出来的卡片」；
 * 3. **最后滚 + 高亮**：`scrollIntoView({block:'start'})` 配合卡片容器上的 `scroll-mt-8`
 *    （见 `accounts-grid.tsx`），高亮 2 秒后自动撤掉；
 * 4. **用完把 `focus` 从 URL 去掉**（`replace`，不污染历史）：否则刷新 / 返回时又会滚一次。
 *
 * `handledRef` 记已处理的 `focus` 值：账号库每 60 秒 reconcile 一次会让 effect 重跑，
 * 没有它就会在用户已经手动滚走之后又被拽回去。
 *
 * # 为什么 `focusId` 是入参而不是在这里读地址栏
 *
 * 「读地址 → 消费参数」交给页面层用 `useSearchParams`（Router 原生，BrowserRouter 与演示站点
 * 的 HashRouter 都成立 —— 后者把查询串放在 `#` 之后，直接读 `window.location.search` 会读空），
 * 本 hook 只做**不依赖 Router 的定位逻辑**：查找账号、对齐档位、滚动、计时高亮。这样它既能在
 * 真实页面里工作，也能被单测直接喂一个 `focusId` 驱动，不需要为了渲染一个纯展示页面而包 Router。
 *
 * @returns 需要高亮的账号 id（`null` = 无高亮）。
 */
function useFocusAccount({
  focusId,
  onConsume,
  accounts,
  loading,
  effectiveVariant,
  availableVariants,
  setVariant,
}: FocusAccountOptions): string | null {
  const [highlightId, setHighlightId] = useState<string | null>(null);
  const handledRef = useRef<string | null>(null);
  const highlightTimer = useRef<number | undefined>(undefined);
  /** 布局稳定后补滚的定时器（见下面 `align` 的说明）。 */
  const alignTimers = useRef<number[]>([]);

  useEffect(() => {
    if (!focusId) {
      // 参数被清掉后复位，允许下一次跳转再次处理（同一个账号点两次也要能定位）。
      handledRef.current = null;
      return;
    }
    if (handledRef.current === focusId) return;
    // 账号库还没读到：此时「找不到」不成立，也没有卡片可滚，等下一轮。
    if (loading && accounts.length === 0) return;

    const account = accounts.find((item) => item.id === focusId);
    if (!account) {
      handledRef.current = focusId;
      toast.error("该账号不存在或已删除", {
        description: "它可能已被删除，或来自另一个账号库（本机 / 沙箱）。",
      });
      onConsume();
      return;
    }

    const targetVariant = accountVariant(account);
    if (effectiveVariant !== targetVariant) {
      if (!availableVariants.includes(targetVariant)) {
        handledRef.current = focusId;
        toast.info(`该账号属于${variantLabel(targetVariant)}，但该档位未启用`, {
          description: "到「设置 → 支持工具」打开对应档位后再试。",
        });
        onConsume();
        return;
      }
      // 切档位：等 `effectiveVariant` 变化后这个 effect 会再跑一次，那时才滚动。
      setVariant(targetVariant);
      return;
    }

    handledRef.current = focusId;
    /**
     * 对齐到卡片顶部。
     *
     * 为什么要滚三次：账号页的内容是**陆续长出来的**（积分失败提示条、保活提醒、CLI 提示、
     * 每日活跃面板都在数据回来后插入），第一次滚动时页面往往还只有半屏内容，
     * `scrollIntoView` 会被「最大可滚距离」夹住（实测 scrollTop 只到 24，卡片停在视口底边）；
     * 等这些块挂上来，卡片又被推下去了。所以按 rAF → 400ms → 1000ms 各对齐一次：
     * 已经贴住顶部时 `scrollIntoView` 是空操作，不会出现来回抖动。
     */
    const align = () => {
      if (typeof document === "undefined") return;
      const element = document.getElementById(`account-${focusId}`);
      if (!element) return;
      element.scrollIntoView({ behavior: "smooth", block: "start" });
    };
    window.requestAnimationFrame(align);
    alignTimers.current = [
      window.setTimeout(align, 400),
      window.setTimeout(align, 1_000),
    ];
    setHighlightId(focusId);
    window.clearTimeout(highlightTimer.current);
    highlightTimer.current = window.setTimeout(() => setHighlightId(null), FOCUS_HIGHLIGHT_MS);
    onConsume();
  }, [
    focusId,
    onConsume,
    accounts,
    loading,
    effectiveVariant,
    availableVariants,
    setVariant,
  ]);

  // 卸载时清定时器：避免对已卸载组件 setState / 滚动一个已经不在的卡片。
  useEffect(
    () => () => {
      window.clearTimeout(highlightTimer.current);
      for (const timer of alignTimers.current) window.clearTimeout(timer);
    },
    [],
  );

  return highlightId;
}

export default function AccountsPage() {
  const page = useAccountsPage();
  const keepalive = useKeepaliveStatus();
  /**
   * 手动续期跟随**当前档位**（Q19）：`page.accounts` 是全量账号库，页面只展示一个档位，
   * 手动入口的作用范围必须与用户看得见的列表一致 —— 否则在「国内版」页点续期会把
   * 国际版账号的凭据也换掉。传 `undefined`（档位还没定）时后端仍按全量处理。
   */
  const keepaliveNow = useKeepaliveNow(
    page.accounts,
    page.refreshingCredits || page.checkinAllRunning,
    page.effectiveVariant,
  );
  /**
   * 续期所有权快照（只读）：设备角色 + 每账号 owner/allowed。
   *
   * 本页所有「立即续期 / 续期当前档位」按钮的禁用与原因**只**从这里取
   * （后端 `allowed` + 设备角色），不根据账号字段或本机进程猜。快照读取失败时
   * `variantRenewalGate` 会 fail closed 禁用工具栏入口，状态条给出重试。
   */
  const renewal = useRenewalOwnership();
  /**
   * ISS-10（issue #100）：迁移期「逐个处理」面板的开关。
   *
   * 只有"真的存在需要用户动手的账号"才给入口（队列来自 `cardRenewalBadge`，与卡片同源），
   * 正常账号（owner=shift 且放行）永远算不进队列，所以这次改动对已恢复的用户界面零变化。
   */
  const [migrationGuideOpen, setMigrationGuideOpen] = useState(false);
  const renewalActionQueueItems = useMemo(
    () => renewalActionQueue(renewal.role, page.visibleAccounts, renewal.map),
    [renewal.role, renewal.map, page.visibleAccounts],
  );
  const renewalGate = useMemo(
    () =>
      // 演示 / 截图模式没有后端，也没有真实续期可拦截：沿用工具栏既有行为，不因
      // 「读不到所有权快照」把按钮置灰（真实环境仍然 fail closed）。
      page.demoMode
        ? { disabled: false, reason: null, blockedCount: 0, total: 0 }
        : variantRenewalGate(
            renewal.role,
            renewal.snapshot,
            page.visibleAccounts.map((account) => account.id),
          ),
    [page.demoMode, renewal.role, renewal.snapshot, page.visibleAccounts],
  );
  const reconcileAccounts = useAccountsStore((state) => state.reconcileAccounts);
  // 桌面与 WebUI 都重读账号元数据，使已打开的页面跟进后台续期结果。
  // 60s 轮询在账号多/磁盘忙时可能超过一个间隔；上一轮没结束就跳过本轮，避免请求叠加。
  const reconcileInFlight = useRef(false);
  useVisibleInterval(
    () => {
      if (reconcileInFlight.current) return;
      reconcileInFlight.current = true;
      void reconcileAccounts()
        .catch(() => {})
        .finally(() => {
          reconcileInFlight.current = false;
        });
    },
    60_000,
    true,
    { onShow: () => {} },
  );
  // 每日活跃的状态独立于账号页控制器：它只服务工具栏入口与下方的结果面板，
  // 且只由用户点按钮（+ 确认框）触发，不与签到/刷新共享任何状态。
  const dailyActivity = useDailyActivity();
  /**
   * #119 起官方「每日活跃」奖励已停发、由每日签到取代：国际版界面不再展示该入口
   * （按钮 / 确认框 / 结果面板一并收起），`daily-activity` 模块与后端代码保留以便恢复。
   */
  const dailyActivityAvailable = false;
  /**
   * 本档位里被「保活独立排除名单」命中、点工具栏「续期」会被跳过的账号数（Q5）。
   *
   * **必须与 `keepaliveCount` 同源**：按钮文案是「续期当前档位（N 个账号，已跳过 M 个）」
   * （`M = 0` 时省掉后半句），N 是候选数、M 是其中会被跳过的那部分（`N >= M`）。
   * 所以两个数都只数**当前档位**：
   * 分母用 `page.visibleAccounts.length`（就是 `keepaliveCount` 的来源），分子从同一批里筛。
   * 若一个按全库、一个按档位，会出现「（3 个账号，已跳过 5 个）」这种自相矛盾的文案。
   *
   * 名单来自设置页的 `keepalive_excluded_account_ids`（与签到的 `excluded_account_ids`
   * 是两份独立名单）；配置未加载时按「没有排除」处理，与后端默认一致。
   */
  const keepaliveExcludedCount = useMemo(() => {
    const excluded = new Set(keepalive.config?.keepalive_excluded_account_ids ?? []);
    if (excluded.size === 0) return 0;
    return page.visibleAccounts.filter((account) => excluded.has(account.id)).length;
  }, [keepalive.config, page.visibleAccounts]);
  /**
   * 账号总览页（Q29）跳转落地：`/?focus=<accountId>` → 对齐档位 → 滚到卡片 → 高亮 2 秒。
   *
   * 地址栏这一层走 Router 的 `useSearchParams`（而不是自己读 `window.location`）：演示站点
   * 用的是 `HashRouter`，查询串在 `#` 后面，`window.location.search` 是空的；`setSearchParams`
   * 也把「消费掉参数」交给路由，不会再出现「路由记着 `?focus=`、地址栏已经没了」的错位。
   * 定位/滚动/高亮的判据全部在 `useFocusAccount` 里，本组件只负责取值与消费。
   */
  const [searchParams, setSearchParams] = useSearchParams();
  const focusId = searchParams.get("focus");
  const consumeFocusParam = useCallback(() => {
    setSearchParams(
      (previous) => {
        const next = new URLSearchParams(previous);
        next.delete("focus");
        return next;
      },
      { replace: true },
    );
  }, [setSearchParams]);
  const highlightAccountId = useFocusAccount({
    focusId,
    onConsume: consumeFocusParam,
    accounts: page.accounts,
    loading: page.loading,
    effectiveVariant: page.effectiveVariant,
    availableVariants: page.availableVariants,
    setVariant: page.setVariant,
  });

  return (
    /*
      窄屏（<640px）把左右内边距从 24px 收到 16px：侧栏收成图标栏后内容区 319px，
      再留 48px 内边距就只剩 271px，工具栏那一排按钮会紧贴右边缘。桌面窗口最小 720px，
      `sm:px-8` 照旧，外观零变化。
    */
    <div className="mx-auto w-full max-w-[1180px] px-4 py-8 sm:px-8 sm:py-9">
      <AccountsHeader
        variant={page.effectiveVariant ?? "cn"}
        availableVariants={page.availableVariants}
        onVariantChange={page.setVariant}
        status={page.status}
        clientStatus={page.clientStatus}
        enabledTools={page.enabledTools}
        onOpenClient={page.onOpenClient}
        openingKinds={page.openingKinds}
        onRefreshClient={page.onRefreshClient}
        accountCount={page.visibleAccounts.length}
        onAdd={() => page.setOauthOpen(true)}
        onImport={() => page.setImportOpen(true)}
        onExport={() => page.setExportOpen(true)}
        onEncryptedImported={() => void page.fetchAll()}
      />

      {/* T08/T09/T10：顶部续期状态条（只读 / 迁移期 / 官方客户端持有 / 结果未知 / 已吊销）。 */}
      <RenewalStatusBanner
        controller={renewal}
        // 与页面列表 / 待办队列同档位口径：只统计当前档位的账号。
        variant={page.effectiveVariant ?? undefined}
        // 演示模式没有后端：不给队列入口，保持截图态与改动前一致。
        guide={
          page.demoMode
            ? undefined
            : {
                remaining: renewalActionQueueItems.length,
                open: migrationGuideOpen,
                onToggle: () => setMigrationGuideOpen((open) => !open),
              }
        }
      />
      {migrationGuideOpen && !page.demoMode && renewalActionQueueItems.length > 0 ? (
        <RenewalMigrationPanel
          accounts={page.visibleAccounts}
          renewal={renewal}
          onRelogin={page.setReloginTarget}
          onClose={() => setMigrationGuideOpen(false)}
        />
      ) : null}

      {/*
        两个 WorkBuddy 档位都没在设置里启用时，页面没有可展示的账号维度：
        给空态 + 设置入口，而不是留下一个永远为空的列表。
      */}
      {page.availableVariants.length === 0 ? (
        <NoWorkbuddyVariant />
      ) : (
        <>
          {page.error && (
            <Alert variant="destructive" className="mb-4">
              <AlertTitle>加载失败</AlertTitle>
              <AlertDescription>{page.error}</AlertDescription>
            </Alert>
          )}

          <CliSetupAlert
            status={page.codebuddyCli}
            installing={page.installingCodebuddyCli}
            onInstall={() => void page.onInstallCodebuddyCli()}
          />

          <KeepaliveNotices
            config={keepalive.config}
            startupEnabled={keepalive.startupEnabled}
            className="mt-4 rounded-lg border border-warning/40 px-4 py-3"
          />

          {/*
            `mt-7` → `mt-10`：说明文字与「账号」小标题之间原本只有 28px，视觉上跟同一段
            内容挨在一起，看不出「这里是列表的开始」。加大到 40px 后，页头（标题+说明）
            与账号列表成为两段，扫读时先看到"这是哪个页面"、再看到"这里是账号列表"。
          */}
          <section className="mt-10 min-w-0" aria-labelledby="accounts-list-title">
            <AccountListToolbar
              variant={page.effectiveVariant ?? "cn"}
              accountCount={page.visibleAccounts.length}
              accountTypeLabel={page.accountTypeLabel}
              compact={page.compact}
              onToggleCompact={page.toggleCompact}
              busy={page.refreshingCredits || page.checkinAllRunning}
              refreshDisabled={page.visibleAccounts.length === 0}
              refreshLabel={page.refreshCreditsLabel}
              creditsRefreshing={page.refreshingCredits}
              onRefreshOnly={() => void page.onRefreshCreditsOnly()}
              keepaliveBusy={keepaliveNow.state.running}
              keepaliveDisabled={page.visibleAccounts.length === 0 || renewalGate.disabled}
              keepaliveBlockedReason={
                page.visibleAccounts.length === 0 ? null : renewalGate.reason
              }
              keepaliveCount={page.visibleAccounts.length}
              keepaliveExcludedCount={keepaliveExcludedCount}
              onKeepaliveNow={keepaliveNow.request}
              demoMode={page.demoMode}
              onRefresh={() => void page.onRefreshCredits()}
              sort={page.sort}
              onSortChange={page.onSortChange}
              rateLimitEnabled={page.rateLimitEnabled}
              dailyActivityBusy={dailyActivity.state.running}
              dailyActivityAvailable={dailyActivityAvailable}
              dailyActivityDisabled={page.accounts.length === 0}
              onRunDailyActivity={dailyActivity.request}
            />
            {/*
              没有可跑账号、或当前不在国际版界面时按钮已不渲染：确认框与结果面板用同一个
              `dailyActivityAvailable` 一并收掉，避免「按钮藏了但面板还挂在页面上」。
              任务进行中切到国内版只是**隐藏**这一块，不取消后台任务；切回国际版时结果仍在。
            */}
            {dailyActivityAvailable && (
              <DailyActivityPanel accounts={page.accounts} controller={dailyActivity} />
            )}
            {/*
              手动续期：按钮只开确认框，请求只挂在「开始」上（误点等于整库凭据轮换）。
              确认框常驻渲染、开关由控制器持有，避免「关掉按钮就丢掉半开的确认框」。
            */}
            <KeepaliveNowConfirm
              accounts={page.accounts}
              variant={page.effectiveVariant ?? "cn"}
              controller={keepaliveNow}
            />
            {/* 续期结果常驻在工具栏下方（不进 toast）：用户要能逐账号核对跳过原因。 */}
            <KeepaliveNowPanel
              accounts={page.accounts}
              state={keepaliveNow.state}
              onDismiss={keepaliveNow.dismiss}
            />
            <AccountsGrid
              page={page}
              keepaliveConfig={keepalive.config}
              renewal={renewal}
              highlightAccountId={highlightAccountId}
            />
          </section>
        </>
      )}

      <AccountDialogs page={page} keepaliveConfig={keepalive.config} renewal={renewal} />
    </div>
  );
}
