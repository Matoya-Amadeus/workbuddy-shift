/**
 * 账号总览页（`/overview`，R14 T02 整页重写：20 列表格 → 分组行列表 · 方案 A）。
 *
 * # 页面在回答什么
 *
 * 「每个账号还能撑多久、最近谁给它续过、下一步该做什么」。所以自上而下是：
 *
 * 1. **轮次条**：后台保活到底在不在跑、多久没跑了、频率是多少、「改频率 →」深链；
 * 2. **汇总 pill**（恒按全库）：需重登 / 7 天内到期 / 积分异常 / 共 N（全正常时补一个正反馈）；
 * 3. **筛选 + 排序**：全部 / 只看要处理的 / 国内版 / 国际版；6 种排序（持久化）；
 * 4. **需要处理**（默认展开、不可折叠）与**状态正常**（默认展开、可收起）两组行；
 * 5. 每行两行 + 仅异常行的建议行（结构见 `overview-table.tsx`）。
 *
 * # 只读 + 跳转
 *
 * 本页**没有任何写操作**：不改配置、不续期、不签到。普通单击整行或账号名**不跳转**，
 * Ctrl/⌘ + 单击账号名（或聚焦名称后按 Enter）走 `/?focus=<id>` 精准跳转（账号页负责切档位 + 滚动 + 高亮 2 秒 + 消费参数）。
 *
 * # 数据来源（规格 §3，不新造接口）
 *
 * - 账号 / 积分 / 积分失败：`useAccountsStore`（与账号页同一份 store，不重复拉取）；
 * - 手动 / 后台最近一次：T01 的 `getRefreshActivity()`；
 * - 保活开关 / 仅临期 / 排除名单：`getAutoCheckinConfig()`；
 * - 轮次条：`getKeepaliveState()`；
 * - 信封解密两开关 / 平台探测：`getCredentialConfig()`；
 * - 今日签到 / 旅行：`signals/fetch-maps`（只查国内版，国际版没有这两个接口）；
 * - 官方当前账号：store 的 `AppStatus.current`（跨档位无法判定 → 「—」）。
 *
 * 所有派生值走 `overview-model.ts` / `overview-status.ts` / `overview-sort.ts` 的纯函数，
 * 本文件只负责取数与摆放。
 */

import { useEffect, useMemo, useState } from "react";
import { Link, useNavigate } from "react-router-dom";

import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { useVisibleInterval } from "@/hooks/use-visible-interval";
import * as api from "@/lib/api";
import { usePersistedPreferenceState } from "@/lib/persisted-preference";
import type { CheckinConfig, CredentialConfig, KeepaliveStateSnapshot, TravelStatus } from "@/lib/types";
import { accountVariant } from "@/lib/variant";
import { fetchTodayCheckinInfoMap, fetchTravelMap } from "@/pages/accounts/signals/fetch-maps";
import { useAccountsStore } from "@/stores/accounts";

import { ACCOUNTS_PATH, accountFocusPath, buildOverviewRows, indexRefreshActivity } from "./overview-model";
import { OverviewSortPreference } from "./overview-prefs";
import { formatAgeText, OverviewRoundBar } from "./overview-round-bar";
import {
  filterOverviewRows,
  sortOverviewRows,
  summarizeOverview,
  type OverviewFilter,
} from "./overview-sort";
import { OverviewRowList } from "./overview-table";
import { OverviewToolbar } from "./overview-toolbar";

/** 相对时间（还剩几天 / 多久之前）每分钟推进一次：本页可能一直开着。 */
const CLOCK_TICK_MS = 60_000;

/** 轮次条与续期记录的刷新间隔：与保活状态页一致（扫描粒度 15 分钟，60 秒足够）。 */
const SNAPSHOT_POLL_MS = 60_000;

export default function OverviewPage() {
  const accounts = useAccountsStore((state) => state.accounts);
  const status = useAccountsStore((state) => state.status);
  const variant = useAccountsStore((state) => state.variant);
  const loading = useAccountsStore((state) => state.loading);
  const error = useAccountsStore((state) => state.error);
  const fetchAll = useAccountsStore((state) => state.fetchAll);
  const creditMap = useAccountsStore((state) => state.creditMap);
  const creditUpdatedAtMap = useAccountsStore((state) => state.creditUpdatedAtMap);
  const creditLoadingMap = useAccountsStore((state) => state.creditLoadingMap);
  const creditFailureMap = useAccountsStore((state) => state.creditFailureMap);
  const ensureCredits = useAccountsStore((state) => state.ensureCredits);

  /** 注入给纯函数的「现在」：所有相对时间都用它算，组件内不散落 `Date.now()`。 */
  const [now, setNow] = useState(() => Date.now());
  useVisibleInterval(() => setNow(Date.now()), CLOCK_TICK_MS);

  const [filter, setFilter] = useState<OverviewFilter>("all");
  const [sort, setSort] = usePersistedPreferenceState(OverviewSortPreference);
  /** 「状态正常」组是否收起：规格 §6 明确不持久化（下次打开还是展开）。 */
  const [normalCollapsed, setNormalCollapsed] = useState(false);

  const [config, setConfig] = useState<CheckinConfig | null>(null);
  const [copyState, setCopyState] = useState<KeepaliveStateSnapshot | null>(null);
  const [copyError, setCopyError] = useState<string | null>(null);
  const [activity, setActivity] = useState<Awaited<ReturnType<typeof api.getRefreshActivity>> | null>(null);
  const [credential, setCredential] = useState<CredentialConfig | null>(null);
  const [checkinMap, setCheckinMap] = useState<Record<string, boolean>>({});
  const [travelMap, setTravelMap] = useState<Record<string, TravelStatus>>({});
  const navigate = useNavigate();

  useEffect(() => {
    void fetchAll();
  }, [fetchAll]);

  const accountIds = useMemo(() => accounts.map((account) => account.id), [accounts]);
  // 与账号页同一条链路：只补「还没有积分数据」的账号，不重复打接口。
  useEffect(() => {
    if (accountIds.length === 0) return;
    void ensureCredits(accountIds);
  }, [accountIds, ensureCredits]);

  // 签到两档都查（#119 起国际版签到已支持）；旅行仍只有国内版有，国际版恒「—」。
  const cnAccountIds = useMemo(
    () => accounts.filter((account) => accountVariant(account) === "cn").map((account) => account.id),
    [accounts],
  );

  useEffect(() => {
    if (accountIds.length === 0) return;
    let cancelled = false;
    void fetchTodayCheckinInfoMap(accountIds, () => cancelled).then((next) => {
      if (cancelled || Object.keys(next).length === 0) return;
      setCheckinMap((prev) => {
        const merged = { ...prev };
        for (const [id, snapshot] of Object.entries(next)) merged[id] = snapshot.todayCheckedIn;
        return merged;
      });
    });
    return () => {
      cancelled = true;
    };
  }, [accountIds]);

  useEffect(() => {
    if (cnAccountIds.length === 0) return;
    let cancelled = false;
    void fetchTravelMap(cnAccountIds, () => cancelled).then((next) => {
      if (!cancelled && Object.keys(next).length > 0) setTravelMap((prev) => ({ ...prev, ...next }));
    });
    return () => {
      cancelled = true;
    };
  }, [cnAccountIds]);

  // 保活配置与信封解密开关：一次读够。读不到时相关字段保持 `null`，
  // 模型层按「配置未读到」处理（不猜「参与」、不猜「解密开着」）。
  useEffect(() => {
    let cancelled = false;
    void api
      .getAutoCheckinConfig()
      .then((next) => {
        if (!cancelled) setConfig(next);
      })
      .catch(() => {
        /* 配置读取失败：相关徽标 / 频率行显示「读取中 / —」，不猜 */
      });
    void api
      .getCredentialConfig()
      .then((next) => {
        if (!cancelled) setCredential(next);
      })
      .catch(() => {
        /* 凭据配置读取失败：信封账号按「解密开着」展示（与后端默认一致） */
      });
    return () => {
      cancelled = true;
    };
  }, []);

  /**
   * 轮次条 + 续期记录：只读快照，60 秒刷新一次（可见时才轮询）。
   *
   * 两者都是只读接口（`get_keepalive_state` 不触发轮次、`get_refresh_activity` 不写审计），
   * 所以轮询是安全的；读失败时保留上一次成功的数据，只在轮次条下方补一行灰字。
   */
  const loadSnapshots = useMemo(
    () => async () => {
      const [stateResult, activityResult] = await Promise.allSettled([
        api.getKeepaliveState(),
        api.getRefreshActivity(),
      ]);
      if (stateResult.status === "fulfilled") {
        setCopyState(stateResult.value);
        setCopyError(null);
      } else {
        setCopyError(api.asError(stateResult.reason));
      }
      if (activityResult.status === "fulfilled") setActivity(activityResult.value);
    },
    [],
  );
  useVisibleInterval(() => void loadSnapshots(), SNAPSHOT_POLL_MS, true, {
    onShow: () => void loadSnapshots(),
    onTick: () => void loadSnapshots(),
  });

  /**
   * 官方客户端「当前登录账号」快照。
   *
   * `status` 是按**当前档位**取的，所以只对同档位账号有判定意义；跨档位账号显示「—」
   * （不为它新增后端接口）。
   */
  const officialCurrent = useMemo(
    () =>
      status
        ? { variant, uid: status.current?.uid ?? null, email: status.current?.email ?? null }
        : null,
    [status, variant],
  );

  const activityMap = useMemo(() => indexRefreshActivity(activity), [activity]);
  const keepaliveExcludedIds = useMemo(
    () => (config ? new Set(config.keepalive_excluded_account_ids ?? []) : null),
    [config],
  );

  const rows = useMemo(
    () =>
      buildOverviewRows(
        accounts,
        { creditMap, creditFailureMap },
        now,
        {
          creditUpdatedAtMap,
          creditLoadingMap,
          checkinMap,
          travelMap,
          activityMap,
          keepaliveExcludedIds,
          keepaliveDays: config ? config.keepalive_days : null,
          keepaliveOnlyWhenDue: config ? config.keepalive_only_when_due : null,
          envelopeReadable: credential ? credential.decryptReadOnly : null,
          envelopeProbeFailed: credential?.platformProbe === "failed",
          officialCurrent,
        },
      ),
    [
      accounts,
      creditMap,
      creditFailureMap,
      creditUpdatedAtMap,
      creditLoadingMap,
      checkinMap,
      travelMap,
      activityMap,
      keepaliveExcludedIds,
      config,
      credential,
      officialCurrent,
      now,
    ],
  );

  // 汇总 pill 说的是**全库**：不受筛选影响，否则「共 N 个账号」会随筛选跳动。
  const summary = useMemo(() => summarizeOverview(rows), [rows]);
  const visibleRows = useMemo(
    () => sortOverviewRows(filterOverviewRows(rows, filter), sort),
    [rows, filter, sort],
  );

  const lastCycleText = useMemo(() => {
    const cycle = copyState?.lastCycle;
    if (!cycle) return null;
    return formatAgeText(cycle.ageMs);
  }, [copyState]);

  const empty = accounts.length === 0 && !loading;

  return (
    <div className="mx-auto w-full max-w-[1440px] px-4 py-6 sm:px-6 sm:py-7" data-overview-page>
      <header className="mb-3">
        <h1 className="text-[22px] font-semibold leading-8 tracking-tight">账号总览</h1>
        <p className="mt-1 max-w-2xl text-[12.5px] leading-5 text-muted-foreground">
          每个账号还能撑多久、最近谁给它续过、下一步该做什么。本页只读——
          <span className="mx-1 whitespace-nowrap">
            <kbd className="rounded-[5px] border border-border bg-card px-1 text-[11px]">Ctrl</kbd> + 单击账号名
          </span>
          可精准跳到该账号卡片；普通单击整行或账号名不跳转。
        </p>
      </header>

      {error && (
        <Alert variant="destructive" className="mb-3">
          <AlertTitle>加载失败</AlertTitle>
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      )}

      {empty ? (
        <div
          className="rounded-xl border border-dashed border-border/70 px-4 py-16 text-center"
          data-overview-empty="accounts"
        >
          <p className="text-sm font-medium text-foreground">还没有账号</p>
          <p className="mt-1 text-xs leading-5 text-muted-foreground">
            接入账号后，这里会给出每个账号还能撑多久、最近谁给它续过、下一步该做什么。
          </p>
          <div className="mt-4 flex flex-wrap items-center justify-center gap-2">
            <Button asChild size="sm">
              <Link to={ACCOUNTS_PATH}>OAuth 登录</Link>
            </Button>
            <Button asChild size="sm" variant="outline">
              <Link to={ACCOUNTS_PATH}>导入备份</Link>
            </Button>
          </div>
        </div>
      ) : (
        <>
          <OverviewRoundBar state={copyState} config={config} accountCount={accounts.length} error={copyError} />

          <OverviewToolbar
            summary={summary}
            filter={filter}
            onFilterChange={setFilter}
            sort={sort}
            onSortChange={setSort}
            lastCycleText={summary.needsAction === 0 ? lastCycleText : null}
          />

          <OverviewRowList
            rows={visibleRows}
            normalCollapsed={normalCollapsed}
            onToggleNormal={() => setNormalCollapsed((prev) => !prev)}
            onFocusAccount={(accountId) => navigate(accountFocusPath(accountId))}
            loading={loading}
            sort={sort}
          />
        </>
      )}
    </div>
  );
}
