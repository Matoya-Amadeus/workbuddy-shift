import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";

import * as api from "@/lib/api";
import { displayName } from "@/lib/account-display";
import { type PersistedPreferenceOptions, usePersistedPreferenceState } from "@/lib/persisted-preference";
import { refreshResultToast } from "@/lib/refresh-result";
import { toolEntryEnabled, useSupportedTools } from "@/lib/supported-tools";
import type { AccountMeta, WbVariant } from "@/lib/types";
import type { OAuthLoggedInReport } from "@/components/oauth-login-dialog";
import {
  accountVariant,
  variantLabel,
  variantSupportsCheckin,
  variantSupportsTravel,
} from "@/lib/variant";
import { useAccountsStore } from "@/stores/accounts";

import { applyFrozenOrder, DEFAULT_SORT, isCreditReadyDependent, nextSortState, parseSort, serializeSort, shouldFreezeOrder, sortAccounts, type SortKey, type SortState } from "../ordering";
import { refreshActionCopy } from "../keepalive-cooldown";
import { refreshAfterCredentialWrite, refreshWroteCredentials } from "../credential-refresh";
import { applyOAuthLoginSuccess } from "../oauth-login-success";
import { useClientOpen } from "./use-client-open";
import { useCredentialConfig } from "./use-credential-config";
import { checkinResultDetail } from "@/lib/checkin-progress";
import { fetchTodayCheckinInfoMap, type CheckinSnapshot } from "../signals/fetch-maps";
import { useCheckinSignals } from "../signals/use-checkin-signals";
import { useClientStatusSignals } from "../signals/use-client-status-signals";
import { useRateLimitSignals } from "../signals/use-rate-limit-signals";
import { useTravelSignals } from "../signals/use-travel-signals";
import { useCompactMode } from "../use-compact-mode";

/**
 * 排序偏好：`accounts.sort` = `{"key":"name","dir":"asc|desc"}`。
 *
 * 国内版 / 国际版共享同一份偏好：用户按「自己关心的账号」排序，不按档位分别记住。
 * options 必须在模块级定义（对象引用稳定），否则订阅会反复重建。
 */
const SORT_PREFERENCE: PersistedPreferenceOptions<SortState> = {
  key: "accounts.sort",
  fallback: DEFAULT_SORT,
  parse: parseSort,
  serialize: serializeSort,
  eventName: "workbuddy-shift:accounts-sort-changed",
};

/**
 * 账号页的装配层：账号库、档位、信号 hooks 与所有动作集中在这里，
 * 页面只负责组合布局，网格与弹窗组件各自消费同一份控制器，避免 30+ 个 props 反复拼装。
 *
 * 信号 hooks 的入参形状保持不变（visibleAccounts / checkinAvailable / travelAvailable），
 * 账号页与账号卡片的判定仍以同一份快照为准。
 */
export function useAccountsPage() {
  const {
    accounts,
    variant,
    setVariant,
    status,
    loading,
    error,
    fetchAll,
    refreshStatus,
    deleteAccount,
    creditMap,
    creditLoadingMap,
    creditUpdatedAtMap,
    refreshingCredits,
    ensureCredits,
    refreshCredits,
    forgetCreditFailure,
  } = useAccountsStore();
  const [oauthOpen, setOauthOpen] = useState(false);
  /**
   * 「重新登录」弹窗的目标账号（R13 T1.4；null=关闭）。
   *
   * 与 `oauthOpen`（添加账号）是两个独立弹窗实例：两者共用 `OAuthLoginDialog` 组件，
   * 差别只在是否带 `reloginAccountId` —— 重登把凭据写回这条记录，添加则按 uid 合并。
   */
  const [reloginTarget, setReloginTarget] = useState<AccountMeta | null>(null);
  const [exportOpen, setExportOpen] = useState(false);
  const [importOpen, setImportOpen] = useState(false);
  const [switchAccount, setSwitchAccount] = useState<AccountMeta | null>(null);
  /** 「账号信息」弹框目标账号（查看信息 / 编辑备注 / 选择显示字段）。 */
  const [infoTarget, setInfoTarget] = useState<AccountMeta | null>(null);
  /** 「账号标记」弹框目标账号（R5-04；卡片图标与「…」菜单共用）。 */
  const [markTarget, setMarkTarget] = useState<AccountMeta | null>(null);
  const [codebuddyCliSwitchingId, setCodebuddyCliSwitchingId] = useState<string | null>(null);
  /** CodeBuddy IDE 切换弹窗目标（null=关闭）；切换与可选会话复制/同步在弹窗内完成。 */
  const [codebuddyIdeSwitchAccount, setCodebuddyIdeSwitchAccount] = useState<AccountMeta | null>(null);
  /** VS Code 扩展切换弹窗目标（null=关闭）；切换与可选会话复制在弹窗内完成。 */
  const [vscodeSwitchAccount, setVscodeSwitchAccount] = useState<AccountMeta | null>(null);
  /** JetBrains 切换弹窗目标（null=关闭）；切换与目标 IDE 选择在弹窗内完成。 */
  const [jetbrainsSwitchTarget, setJetbrainsSwitchTarget] = useState<AccountMeta | null>(null);
  const [installingCodebuddyCli, setInstallingCodebuddyCli] = useState(false);
  /** 刷新按钮触发的批量签到进行中 */
  const [checkinAllRunning, setCheckinAllRunning] = useState(false);
  /** 接入/升级 CLI helper 确认框 */
  const [installConfirmOpen, setInstallConfirmOpen] = useState(false);
  /** 切换 CodeBuddy CLI 确认目标（null=关闭） */
  const [cliSwitchTarget, setCliSwitchTarget] = useState<AccountMeta | null>(null);
  /** 删除账号确认目标（null=关闭） */
  const [deleteTarget, setDeleteTarget] = useState<AccountMeta | null>(null);

  const enabledTools = useSupportedTools();
  /**
   * 可切换的档位：只看「设置 → 支持工具」里的两个 WorkBuddy 开关。
   *
   * 页头据此决定要不要渲染档位切换条：只启用一个档位时切换条没有意义（切过去是空列表），
   * 两个都没启用时整页显示空态并给出设置入口，而不是硬塞一个档位。
   */
  const availableVariants = useMemo(
    () =>
      (["cn", "ai"] as WbVariant[]).filter((item) =>
        toolEntryEnabled(enabledTools, item === "ai" ? "workbuddyAi" : "workbuddy"),
      ),
    [enabledTools],
  );
  /**
   * 实际生效的档位：当前档位被关掉时回落到第一个启用的档位。
   *
   * 用它（而不是存储里的 `variant`）派生账号列表与能力判定，否则关掉开关后页面会停在一个
   * 空列表上，用户以为账号丢了。`variant` 本身不改写：重新打开开关仍回到原来那一档。
   */
  const effectiveVariant = availableVariants.includes(variant) ? variant : availableVariants[0];
  const visibleAccounts = useMemo(
    () => accounts.filter((account) => accountVariant(account) === effectiveVariant),
    [accounts, effectiveVariant],
  );
  const checkinAvailable = effectiveVariant ? variantSupportsCheckin(effectiveVariant) : false;
  const travelAvailable = effectiveVariant ? variantSupportsTravel(effectiveVariant) : false;
  const [compact, toggleCompact] = useCompactMode();
  /** 排序偏好（localStorage `accounts.sort`）：九项单选 + 同一项再点反转。 */
  const [sort, setSort] = usePersistedPreferenceState(SORT_PREFERENCE);
  /** 点击某个维度：非当前项切到该维度（用其默认方向），当前项只翻转方向。 */
  const onSortChange = useCallback(
    (key: SortKey) => setSort(nextSortState(sort, key)),
    [sort, setSort],
  );

  const { checkinMap, checkinInfoMap, setCheckinInfoMap, excludedCheckinIds, autoCheckinSettled } =
    useCheckinSignals({
      visibleAccounts,
      checkinAvailable,
    });
  const { travelMap, autoTravelEnabled, loadTravelMap } = useTravelSignals({
    visibleAccounts,
    travelAvailable,
  });
  const { rateLimitMap, rateLimitBorrowedMap, rateLimitEnabled } = useRateLimitSignals();
  const {
    codebuddyCli,
    codebuddyCnIde,
    vscodeExt,
    jetbrains,
    refreshCodebuddyCliStatus,
    refreshCodebuddyCnIdeStatus,
    refreshVscodeExtStatus,
    refreshJetbrainsStatus,
  } = useClientStatusSignals({
    variant: effectiveVariant ?? "cn",
    accountsLength: accounts.length,
    enabledTools,
  });

  /**
   * 凭据解密设置（R6-06 收尾）：账号页只用它判断「是否要提示打开写解密」。
   * 读取是异步且失败静默的，配置未到时 `config` 为 `null`，卡片网格照常渲染。
   */
  const credentialConfig = useCredentialConfig();

  useEffect(() => {
    void fetchAll();
  }, [fetchAll]);

  // 只给首屏这一批尚未缓存的账号拉积分；1000 个账号全量补拉会把 3 并发的积分池占满几十秒，
  // 首屏卡片反而一直停在「积分查询中」。剩余账号由网格滚到下一批时再补（见 accounts-grid）。
  useEffect(() => {
    if (!visibleAccounts.length) return;
    // `needsRelogin` 的账号本来就没有可用凭据，查积分只会再吃一次 401；跳过它，
    // 首屏的 3 并发池才不会被这类必失败请求占住。
    void ensureCredits(
      visibleAccounts
        .slice(0, 80)
        .filter((account) => !account.needsRelogin)
        .map((account) => account.id),
    );
  }, [visibleAccounts, ensureCredits]);

  /** 刷新按钮的可访问名：两档都会顺带签到（#119 起国际版签到已支持）。 */
  const refreshCreditsLabel = checkinAvailable
    ? "刷新全部账号积分并签到（仅在签到时间段内签到；忽略已关闭自动签到的账号）"
    : "刷新全部账号积分";

  /** 导出完成提示（含安全提醒）。 */
  function onExported(count: number) {
    const text = `已导出 ${count} 个账号。文件含登录 token，等同密码，请勿上传网盘或发送给他人。`;
    toast.success("导出成功", { description: text });
  }

  /**
   * 导入完成提示：计数 + token 可能过期提醒（含加密凭据能力限制），并刷新列表。
   *
   * 「0 个成功」必须是警告而不是成功：一份全 `enc:v1:` 的第三方号池文件会整份跳过，
   * 若仍弹「导入成功」，用户会以为凭证已经在库里，然后对着账号列表找不到东西。
   */
  function onImported(result: {
    imported: number;
    skipped: number;
    overwritten: number;
    encrypted: number;
  }) {
    void fetchAll();
    if (result.imported === 0) {
      const reason =
        result.skipped > 0
          ? `跳过 ${result.skipped} 个：多为第三方加密池密文或缺少凭据。`
          : "文件里没有可导入的账号。";
      toast.warning("没有导入任何账号", {
        description: `${reason}请让对方导出「完整凭证」（明文 access_token / refresh_token）后重试。`,
      });
      return;
    }
    const overwriteText = result.overwritten > 0 ? `（覆盖 ${result.overwritten} 个）` : "";
    const encryptedText =
      result.encrypted > 0
        ? `其中 ${result.encrypted} 个为加密凭据，仅可用于切换，签到/积分不可用。`
        : "";
    const text = `已导入 ${result.imported} 个${overwriteText}，跳过 ${result.skipped} 个。${encryptedText}token 可能已过期，切换后可能需要重新登录。`;
    toast.success("导入成功", { description: text });
  }

  function onDelete(account: AccountMeta) {
    // 桌面 App（Tauri WebView）不支持 window.confirm，改用 Dialog 确认
    setDeleteTarget(account);
  }

  /**
   * 登录成功（凭据已写回）后的账号页收尾（Q27）。
   *
   * `OAuthLoginDialog` 的两条路径（添加账号 / 原位重登）都回调这里，原因见
   * {@link applyOAuthLoginSuccess}：卡片上的「需重新登录」、续期时间、上一代凭据的积分
   * 失败记录全都来自账号库快照，不重读就会停在旧快照上，用户得手动点一次全量刷新。
   *
   * 刻意只复用 `fetchAll`（`get_accounts` + `get_status`）：**不**走 `onRefreshCredits`
   * ——那条路径会连带签到与整库积分强刷，与「刚登录完」没有因果关系。
   */
  /**
   * 「凭据写回后要补的刷新」的唯一装配点（Q27）。
   *
   * 两个入口共享同一份依赖：重登成功回调（`onOAuthLoggedIn`）与单账号「立即续期」成功
   * （`onRefresh`）。实现本体在 `../credential-refresh`，这里只是把页面既有的入口接上：
   * - `reloadAccounts` = `fetchAll`（`get_accounts` + `get_status`，页面原有的加载入口）；
   * - `refreshAccountCredits` = `refreshCredits([id])`（`onCheckin` 用的同一条链路，
   *   只刷这一个账号、不碰签到）；
   * - `forgetCreditFailure` = store 里「丢掉上一代凭据的失败记录」。
   */
  const credentialRefreshEffects = useMemo(
    () => ({
      reloadAccounts: fetchAll,
      refreshAccountCredits: (accountId: string) => refreshCredits([accountId]),
      forgetCreditFailure,
    }),
    [fetchAll, refreshCredits, forgetCreditFailure],
  );

  /**
   * 登录成功（凭据已写回）后的账号页收尾（Q27）。
   *
   * `OAuthLoginDialog` 的两条路径（添加账号 / 原位重登）都回调这里，原因见
   * {@link applyOAuthLoginSuccess}：卡片上的「需重新登录」、续期时间、上一代凭据的积分
   * 失败记录全都来自账号库快照，不重读就会停在旧快照上，用户得手动点一次全量刷新。
   *
   * 刷新复用 `credentialRefreshEffects`：**不**走 `onRefreshCredits`
   * ——那条路径会连带签到与整库积分强刷，与「刚登录完」没有因果关系。
   */
  const onOAuthLoggedIn = useCallback(
    (report: OAuthLoggedInReport) =>
      applyOAuthLoginSuccess(report, {
        ...credentialRefreshEffects,
        closeRelogin: () => setReloginTarget(null),
        notify: (notice) => toast[notice.level](notice.title, { description: notice.description }),
      }),
    [credentialRefreshEffects],
  );

  async function confirmDelete() {
    if (!deleteTarget) return;
    const target = deleteTarget;
    setDeleteTarget(null);
    try {
      await deleteAccount(target.id);
      toast.success("账号已删除");
    } catch (e) {
      toast.error("删除失败", { description: api.asError(e) });
    }
  }

  async function onCheckin(account: AccountMeta) {
    try {
      const res = await api.checkin(account.id);
      const label =
        res.result === "success"
          ? typeof res.credit === "number"
            ? `签到成功 +${res.credit} 积分`
            : "签到成功"
          : res.result === "already"
            ? "今天已签到"
            : "签到失败";
      // 结果提示带本次积分（含阶梯奖励）与本月累计 / 阶梯进度（#119，字段全部来自回包）。
      const description = checkinResultDetail(displayName(account), res);
      if (res.result === "error" || res.result === "inactive") toast.error(label, { description });
      else toast.success(label, { description });
      // 手动签到已完成状态核验，直接使用回执，避免为已关闭账号再触发展示查询。
      if (res.result === "success" || res.result === "already") {
        setCheckinInfoMap((prev) => {
          const base = prev[account.id];
          const next: CheckinSnapshot = { ...(base ?? { todayCheckedIn: true }), todayCheckedIn: true };
          if (res.active !== undefined) next.active = res.active;
          if (res.dailyCredit !== undefined) next.dailyCredit = res.dailyCredit;
          if (res.todayCredit !== undefined) next.todayCredit = res.todayCredit;
          if (res.totalCredits !== undefined) next.totalCredits = res.totalCredits;
          if (res.cumulativeDays !== undefined) next.cumulativeDays = res.cumulativeDays;
          if (res.streakDays !== undefined) next.streakDays = res.streakDays;
          if (res.bonusCredit !== undefined) next.bonusCredit = res.bonusCredit;
          if (res.tomorrowCredit !== undefined) next.tomorrowCredit = res.tomorrowCredit;
          if (res.milestones !== undefined) next.milestones = res.milestones;
          return { ...prev, [account.id]: next };
        });
      }
      void fetchAll();
      // 签到成功/已签到会带来积分变动，force 刷新该账号积分
      if (res.result !== "error") void refreshCredits([account.id]);
    } catch (e) {
      toast.error("签到失败", { description: api.asError(e) });
    }
  }

  async function onRefresh(account: AccountMeta) {
    try {
      // Q8：单账号「立即续期」。结果提示的判定全部收敛在 `refreshResultToast`
      // （纯函数，单测逐支断言）：这里只负责调用与刷新列表。
      //
      // 关键点：`refreshOutcome` 为 `kept_plaintext` / `skipped_encrypted` 时后端**一个请求
      // 都没发、一个时间戳都没推进**，绝不能落进成功分支（那正是 Q9 第 4 条的假成功）。
      const res = await api.refreshAccountToken(account.id);
      const notice = refreshResultToast(account, res);
      toast[notice.level](notice.title, { description: notice.description });
      /*
        Q27：真的换到新凭据时，光重读账号库还不够——这个账号的积分也要复查一次。
        上一代凭据留下的 401（「登录状态异常，需要重新登录」）`retryable = false`，
        自动重试永远不会来，不在这里补一发就会一直挂在卡片上，直到用户手动点全量刷新。

        凭据**没换**的形态（`kept_plaintext` / `skipped_encrypted` / 抢不到锁 / 落盘失败…）
        只重读元数据：拿旧 token 去查积分只会再吃一次 401，白白多一条失败记录。
      */
      if (refreshWroteCredentials(res)) {
        await refreshAfterCredentialWrite(account.id, credentialRefreshEffects);
      } else {
        void fetchAll();
      }
    } catch (e) {
      toast.error("续期失败", { description: api.asError(e) });
    }
  }

  /** 刷新附带的签到遵守账号开关与签到时间段；所有账号照常刷新积分，提示实际忽略/未到时间段数量。 */
  async function onRefreshCredits() {
    if (!visibleAccounts.length || refreshingCredits || checkinAllRunning) return;
    setCheckinAllRunning(true);
    const ids = visibleAccounts.map((account) => account.id);
    let summary = "";
    let notify = toast.success;
    let title = refreshActionCopy(effectiveVariant ?? "cn").successTitle;
    // 积分刷新**立刻发起、不等签到**：签到整轮可能跑几十秒（逐账号打接口 + 401 重试），
    // 串行等它跑完再发积分请求，卡片会先整页无反应、最后才一起变（`credit-section.tsx`
    // 的逐张回显只在 `refreshCredits` 开始之后才生效）。并行发起后，卡片先回来的先换。
    // 提前挂空 catch：签到分支若提前抛错，不能让这条 Promise 变成 unhandled rejection。
    const creditsRun = refreshCredits(ids);
    creditsRun.catch(() => {});
    try {
      if (checkinAvailable) {
        try {
          const res = await api.checkinAll(effectiveVariant ?? "cn", true);
          const entries = res.accounts ?? [];
          const success = entries.filter((e) => e.result === "success").length;
          const already = entries.filter((e) => e.result === "already").length;
          const failed = entries.filter((e) => e.result === "error").length;
          const inactive = entries.filter((e) => e.inactive === true || e.result === "inactive").length;
          const skipped = entries.filter((e) => e.result === "skipped" && e.reason === "auto_checkin_disabled").length;
          const outsideWindow = entries.filter((e) => e.result === "skipped" && e.reason === "outside_checkin_window").length;
          const parts: string[] = [];
          if (success > 0) parts.push(`${success} 个签到成功`);
          if (already > 0) parts.push(`${already} 个已签到`);
          if (inactive > 0) parts.push(`${inactive} 个未开放签到`);
          if (failed > 0) parts.push(`${failed} 个失败`);
          if (skipped > 0) parts.push(`已忽略 ${skipped} 个关闭自动签到的账号`);
          if (outsideWindow > 0) parts.push(`${outsideWindow} 个未到签到时间段`);
          summary = res.status === "skipped" && res.reason === "already_running"
            ? "签到任务正在进行，本次仅刷新积分"
            : parts.length > 0 ? parts.join("，") : "无账号需要签到";
          const allFailed = entries.length > 0 && failed === entries.length;
          const allSkippedOrInactive =
            res.status === "skipped" ||
            entries.length === 0 ||
            (success === 0 && already === 0 && failed === 0);
          if (allFailed) {
            notify = toast.error;
            title = "积分已刷新，签到出现错误";
          } else if (allSkippedOrInactive) {
            notify = toast.info;
          }
          // 只重查实际处理过的账号状态；被跳过的账号本次未发请求，状态保持未知。
          const next = await fetchTodayCheckinInfoMap(
            entries.filter((e) => e.result !== "skipped").map((e) => e.accountId),
          );
          if (Object.keys(next).length > 0) {
            setCheckinInfoMap((prev) => ({ ...prev, ...next }));
          }
          // 签到**成功**会改积分：上面那轮并行刷新可能在签到落账前就回来了，
          // 这里只补刷真正签到成功的账号（`already` / 失败 / 跳过都不改积分）。
          // 乱序由 `claimCreditRequest` 兜住：更晚发起的这次会让先前那轮响应直接作废。
          const checkedIn = entries
            .filter((e) => e.result === "success")
            .map((e) => e.accountId);
          if (checkedIn.length > 0) await refreshCredits(checkedIn);
        } catch (e) {
          notify = toast.error;
          title = "积分已刷新，签到出现错误";
          summary = api.asError(e);
        }
      }
      await creditsRun;
      // 积分先回来就先提示，不等签到整轮跑完（issue #95）；签到结果单独再给一条。
      toast.success(refreshActionCopy(effectiveVariant ?? "cn").creditsDoneTitle);
      if (autoTravelEnabled) await loadTravelMap(ids);
      notify(title, { description: summary || undefined });
    } finally {
      setCheckinAllRunning(false);
    }
  }

  /**
   * 仅刷新积分（ISS-05，issue #95）：只刷本档位可见账号的积分，**不**调 `checkinAll`、
   * 也不改 `checkinAllRunning`。`refreshCredits` 自带在途去重与序号保护，重复点击安全；
   * 签到整轮进行中这个入口仍然可点。
   */
  async function onRefreshCreditsOnly() {
    if (!visibleAccounts.length || refreshingCredits) return;
    const ids = visibleAccounts.map((account) => account.id);
    const creditsRun = refreshCredits(ids);
    creditsRun.catch(() => {});
    await creditsRun;
    if (autoTravelEnabled) await loadTravelMap(ids);
    toast.success(refreshActionCopy(effectiveVariant ?? "cn").creditsDoneTitle);
  }

  function onSwitchCodebuddyCli(account: AccountMeta) {
    if (codebuddyCliSwitchingId !== null) return;
    setCliSwitchTarget(account);
  }

  async function confirmSwitchCodebuddyCli() {
    const account = cliSwitchTarget;
    if (!account || codebuddyCliSwitchingId !== null) return;
    setCliSwitchTarget(null);
    setCodebuddyCliSwitchingId(account.id);
    const toastId = toast.loading("正在切换 CodeBuddy CLI…", {
      description: `正在将默认账号设为 ${displayName(account)}`,
    });
    try {
      // 后端一律先关闭正在运行的 CLI 再写状态（closeRunningCli 入参已废弃）。
      const result = await api.switchCodebuddyCliAccount(account.id);
      await refreshCodebuddyCliStatus();
      toast.success("CodeBuddy CLI 默认账号已更新", {
        id: toastId,
        description: `${displayName(account)}：${result.message || "配置已更新"}`,
      });
    } catch (error) {
      toast.error("CodeBuddy CLI 切换失败", {
        id: toastId,
        description: api.asError(error),
      });
    } finally {
      setCodebuddyCliSwitchingId(null);
    }
  }

  function onSwitchCodebuddyCnIde(account: AccountMeta) {
    if (codebuddyIdeSwitchAccount !== null) return;
    // 国内版与国际版共用同一弹窗（关联会话 / 复制会话两个 tab），只有数据源与切换接口按档位分流；
    // 弹窗本身承担确认职责（不勾选时行为与一键切换一致），不再另设轻量确认框。
    setCodebuddyIdeSwitchAccount(account);
  }

  function onInstallCodebuddyCli() {
    // 桌面 App（Tauri WebView）不支持 window.confirm，改用 Dialog 确认
    setInstallConfirmOpen(true);
  }

  async function confirmInstallCodebuddyCli() {
    setInstallConfirmOpen(false);
    setInstallingCodebuddyCli(true);
    try {
      const result = await api.installCodebuddyCliHelper();
      toast.success("CodeBuddy CLI 接入已更新", { description: result.message });
      await refreshCodebuddyCliStatus();
    } catch (error) {
      toast.error("CodeBuddy CLI 接入失败", { description: api.asError(error) });
    } finally {
      setInstallingCodebuddyCli(false);
    }
  }

  // R9-10：页头三个图标的打开 / 聚焦 / 重检（状态、toast、延迟刷新都在 use-client-open 里）。
  const { openingKinds, onOpenClient, onRefreshClient } = useClientOpen({ variant, refreshStatus, refreshCodebuddyCnIdeStatus, refreshCodebuddyCliStatus });

  const current = status?.current;
  /**
   * 卡片顺序：按当前排序偏好计算。
   *
   * 「最近更新」用的是 `creditUpdatedAtMap`（卡片右下「18:33 更新」的同一时间戳），
   * 「额度恢复时间」用的是限额台账里尚未恢复的最近 `resetAt`。
   */
  const sorted = useMemo(
    () =>
      sortAccounts(visibleAccounts, sort, {
        creditMap,
        creditLoadingMap,
        creditUpdatedAtMap,
        rateLimitMap,
      }),
    [visibleAccounts, sort, creditMap, creditLoadingMap, creditUpdatedAtMap, rateLimitMap],
  );

  /**
   * 刷新期间冻结卡片顺序，避免点「刷新」的瞬间整页跳回后端顺序。
   *
   * 判据与重排都在 `./ordering` 的纯函数里（`shouldFreezeOrder` / `applyFrozenOrder`），
   * 这里只负责记住「上一次就绪时的顺序」并在就绪时更新它。
   */
  const frozenOrderRef = useRef<string[] | null>(null);
  const orderedAccounts = useMemo(() => {
    const currentIds = visibleAccounts.map((account) => account.id);
    if (sorted.ready) {
      frozenOrderRef.current = sorted.ordered.map((account) => account.id);
      return sorted.ordered;
    }
    // 不依赖积分就绪的维度（名称 / 最近更新 / 最后使用…）本来就稳定：清掉快照，
    // 免得用户切回积分类维度时拿到一个陈旧顺序。
    if (!isCreditReadyDependent(sort.key)) {
      frozenOrderRef.current = null;
      return sorted.ordered;
    }
    if (!shouldFreezeOrder(sorted.ready, sort.key, frozenOrderRef.current, currentIds)) {
      return sorted.ordered;
    }
    return applyFrozenOrder(visibleAccounts, frozenOrderRef.current ?? []) ?? sorted.ordered;
  }, [sorted, sort.key, visibleAccounts]);
  const priorityAccountId = sorted.priorityAccountId;

  return {
    // 账号库与档位
    accounts,
    visibleAccounts,
    variant,
    /** 当前实际生效的档位（`variant` 被开关关掉时为第一个启用的档位）。 */
    effectiveVariant,
    /** 可切换的档位列表：只有一项时页头不渲染切换条。 */
    availableVariants,
    setVariant,
    status,
    loading,
    error,
    current,
    fetchAll,
    creditMap,
    creditLoadingMap,
    creditUpdatedAtMap,
    refreshingCredits,
    ensureCredits,
    // 页面能力开关与信号
    checkinAvailable,
    travelAvailable,
    enabledTools,
    compact,
    toggleCompact,
    /** 信封账号的写解密引导（配置为 null 时网格不渲染提示）。 */
    credentialConfig,
    sort,
    onSortChange,
    checkinMap,
    /** 账号 id → 今日签到快照（含累计天数 / 阶梯奖励，卡片进度展示用）。 */
    checkinInfoMap,
    excludedCheckinIds,
    autoCheckinSettled,
    travelMap,
    autoTravelEnabled,
    rateLimitMap,
    rateLimitBorrowedMap,
    rateLimitEnabled,
    clientStatus: { codebuddyCli, codebuddyCnIde, vscodeExt, jetbrains },
    codebuddyCli,
    codebuddyCnIde,
    vscodeExt,
    jetbrains,
    refreshCodebuddyCliStatus,
    refreshCodebuddyCnIdeStatus,
    refreshVscodeExtStatus,
    refreshJetbrainsStatus,
    // 派生展示值
    refreshCreditsLabel,
    accountTypeLabel: variantLabel(variant),
    demoMode: api.isDemoMode(),
    cliCurrentAccountId: codebuddyCli?.activeAccountId,
    cnIdeCurrentAccountId: codebuddyCnIde?.activeAccountId,
    vscodeExtCurrentAccountId: vscodeExt?.activeAccountId,
    jetbrainsCurrentAccountId: jetbrains?.activeAccountId,
    codebuddyUsesSettingsEnv: codebuddyCli?.authMode === "settings-env",
    orderedAccounts,
    priorityAccountId,
    // 弹窗开关
    oauthOpen,
    setOauthOpen,
    reloginTarget,
    setReloginTarget,
    exportOpen,
    setExportOpen,
    importOpen,
    setImportOpen,
    switchAccount,
    setSwitchAccount,
    infoTarget,
    setInfoTarget,
    markTarget,
    setMarkTarget,
    codebuddyCliSwitchingId,
    codebuddyIdeSwitchAccount,
    setCodebuddyIdeSwitchAccount,
    vscodeSwitchAccount,
    setVscodeSwitchAccount,
    jetbrainsSwitchTarget,
    setJetbrainsSwitchTarget,
    installingCodebuddyCli,
    checkinAllRunning,
    installConfirmOpen,
    setInstallConfirmOpen,
    cliSwitchTarget,
    setCliSwitchTarget,
    deleteTarget,
    setDeleteTarget,
    // 动作
    onExported,
    onImported,
    /**
     * 登录成功回调（Q27）：`OAuthLoginDialog` 的 `onLoggedIn` 直接接它。
     * 页面不再需要用户手动点全量刷新来同步重登后的卡片状态。
     */
    onOAuthLoggedIn,
    onDelete,
    confirmDelete,
    onCheckin,
    onRefresh,
    onRefreshCredits,
    /** 仅刷新积分：不触发签到、不改动签到忙态（ISS-05）。 */
    onRefreshCreditsOnly,
    /**
     * 单账号积分刷新（Q18）：账号信息弹窗的「刷新积分」快捷动作。
     *
     * 只刷这一个账号、不触发签到，走的是与卡片同一条 `refreshCredits` 链路；
     * 弹窗不自己调 `api.*`，避免出现第二套加载/失败处理。
     */
    onRefreshAccountCredits: (account: AccountMeta) => refreshCredits([account.id]),
    onSwitchCodebuddyCli,
    confirmSwitchCodebuddyCli,
    onSwitchCodebuddyCnIde,
    onInstallCodebuddyCli,
    confirmInstallCodebuddyCli,
    // R9-10：页头三个状态图标的打开 / 重新探测动作（见 `use-client-open`）
    onOpenClient,
    onRefreshClient,
    openingKinds,
  };
}

export type AccountsPageController = ReturnType<typeof useAccountsPage>;
