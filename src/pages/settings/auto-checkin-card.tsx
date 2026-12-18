import { createContext, useContext, useEffect, useState, type ReactNode } from "react";
import { CircleCheck, Loader2 } from "lucide-react";
import { toast } from "sonner";
import { Accordion } from "@/components/ui/accordion";
import { Button } from "@/components/ui/button";
import { CardContent } from "@/components/ui/card";
import { Switch } from "@/components/ui/switch";
import { TimePicker } from "@/components/ui/time-picker";
import { displayName } from "@/lib/account-display";
import * as api from "@/lib/api";
import type {
  AccountMeta,
  CheckinConfig,
  CheckinLog,
} from "@/lib/types";

import { accountVariant, variantSupportsCheckin, variantSupportsTravel } from "@/lib/variant";
import { DemoAction } from "@/components/demo-action";
import { KeepaliveNotices } from "@/components/keepalive-notices";
import { useAccountsStore } from "@/stores/accounts";
import { AutoTravelRow } from "./auto-travel-row";
import {
  CHECKIN_NUMBER_FIELDS,
  CHECKIN_SIGNIN_DEFAULT_KEYS,
  CheckinNumberKey,
  checkinWindowIssue,
  formatTime,
  logLabel,
  pickCheckinDefaults,
} from "./helpers";
import { AccordionSettingsRow, INSET_PANEL, PANEL_ROW, SettingsFieldRow, SettingsGroup } from "./rows";
import { RestoreDefaultsRow } from "./restore-defaults";
import { useConfigAutosave, type ConfigAutosaveController } from "./use-config-autosave";

/**
 * 签到 / 保活共用配置的控制器。
 *
 * `reload` 是共享版新增的一项：一键签到后要重读落盘配置，而读取动作现在挂在
 * `CheckinConfigScope` 上，卡片只能通过它触发。
 */
export interface CheckinConfigController extends ConfigAutosaveController<CheckinNumberKey, CheckinConfig> {
  /** 重新读取落盘配置（一键签到后刷新）。 */
  reload: () => Promise<void>;
}

const CheckinConfigContext = createContext<CheckinConfigController | null>(null);

/**
 * 「自动签到」与「保活与续期」两张卡共用的配置控制器（Q2 拆卡的前置条件）。
 *
 * # 为什么必须是**一个**控制器
 *
 * `api.saveAutoCheckinConfig` 是**整份配置写回**：`useConfigAutosave` 每次提交的都是
 * `{ ...savedRef.current, ...edits }`，而 `savedRef` 是**该控制器实例**最近一次确认落盘的
 * 快照。两张卡各自 `useConfigAutosave` 就会出现两份快照：A 卡把保活阈值从 5 改成 90 落盘后，
 * B 卡手里仍是 `keepalive_days: 5` 的旧快照，下一次改续期间隔时用它拼整份配置提交，
 * 90 被静默覆盖回 5，两边还都弹「已保存」。
 *
 * 因此控制器提升到两张卡的**共同祖先**（设置页主体），两张卡只消费同一份
 * draft / saved / 提交链。保活卡拿不到控制器时直接抛错，而不是默默退化成独立实例。
 */
export function CheckinConfigScope({ children }: { children: ReactNode }) {
  const autosave = useConfigAutosave<CheckinNumberKey, CheckinConfig>({
    save: api.saveAutoCheckinConfig,
    saveErrorMessage: "自动签到设置保存失败",
    numberFields: CHECKIN_NUMBER_FIELDS,
    enabledSuccessTitles: { on: "自动签到已开启", off: "自动签到已关闭" },
    /**
     * 落盘回包**不含 `defaults`**（那是 `get_*_config` 的增量字段，`save_*` 只回配置本体）。
     *
     * 不保留它的话，用户改完任何一个参数（哪怕只改一个数字）之后：`cfg.defaults` 变
     * `undefined` → 本卡与保活卡的字段级 ↺ 全部消失、「恢复默认」按钮变成禁用，直到下次
     * 重挂载才回来。这与自动轮换卡（`auto-rotate-card.tsx` 的同名字段）是同一个坑，
     * 处理方式保持一致：配置本体仍以回读值为准（失败回滚语义不变），只把 `defaults` 续上。
     */
    mergeAdopted: (saved, draft) => {
      const base = { ...saved, defaults: saved.defaults ?? draft?.defaults };
      // 落盘值回填显示：保留半填 / 非法时间段草稿，那是刻意不落盘的本地状态。
      return draft && checkinWindowIssue(draft.checkin_start, draft.checkin_end) !== null
        ? { ...base, checkin_start: draft.checkin_start, checkin_end: draft.checkin_end }
        : base;
    },
  });
  /**
   * 读一次落盘配置。
   *
   * 与拆卡前一致：只在挂载时读一次，之后靠 `reload()` / 事件驱动的重挂载刷新。
   * 读取挂在 Scope 而不是卡上，是因为搜索会把其中一张卡过滤掉——用户搜「续期」时
   * 只剩保活卡，配置也必须能加载出来。
   */
  async function loadConfig() {
    try {
      autosave.initialize(await api.getAutoCheckinConfig());
    } catch (e) {
      toast.error("自动签到配置加载失败", { description: api.asError(e) });
    }
  }

  useEffect(() => {
    void loadConfig();
  }, []);

  const controller: CheckinConfigController = {
    ...autosave,
    reload: loadConfig,
  };
  return <CheckinConfigContext.Provider value={controller}>{children}</CheckinConfigContext.Provider>;
}

/**
 * 取共享的签到 / 保活配置控制器。
 *
 * 缺少 `CheckinConfigScope` 时立刻抛错：静默返回一个独立控制器等于把
 * 「两张卡互相覆盖配置」的缺陷放回来，而那种覆盖在界面上完全看不出来。
 */
export function useCheckinConfig(): CheckinConfigController {
  const controller = useContext(CheckinConfigContext);
  if (!controller) {
    throw new Error("缺少 CheckinConfigScope：自动签到与保活卡必须在同一次 CheckinConfigScope 内渲染");
  }
  return controller;
}

export interface AccountToggleListProps {
  /** 逐账号开关只列出本卡适用的账号（签到卡已按档位过滤，保活卡是全量）。 */
  accounts: readonly AccountMeta[];
  /** 已排除的账号 id 集合：开关**开** = 参与。 */
  excludedIds: ReadonlySet<string>;
  /** 名单为空时的一句话（两张卡的空态原因不同，文案由调用方给）。 */
  emptyText: string;
  /** 行内状态词：被排除时显示（两张卡各用「已关闭」/「已排除」，与折叠行的计数同词）。 */
  excludedLabel: string;
  /** 无障碍标签后缀：`${账号名}${ariaSuffix}`。 */
  ariaSuffix: string;
  /** 切换一个账号的参与资格（调用方负责落盘）。 */
  onToggle: (account: AccountMeta, allowed: boolean) => void;
}

/**
 * 逐账号参与开关列表（「自动签到」与「保活与续期」两张卡共用）。
 *
 * 为什么抽成组件：两张卡的列表**行为完全相同**（一行一个开关、切换即落盘、行内带
 * 「已关闭 / 已排除」状态），只有名单来源、过滤规则与文案不同。抄两份的话，
 * 下一次改行高或无障碍标签就要改两处，而漏改的那一处没有任何门禁能发现
 * （渲染门禁只比对**行标题**，不看列表内部结构）。
 *
 * 只导出组件、不导出判定逻辑：名单与落盘仍由各自卡片持有（两份名单刻意独立，
 * 见 `keepalive-card.tsx` 的说明）。
 */
export function AccountToggleList({
  accounts,
  excludedIds,
  emptyText,
  excludedLabel,
  ariaSuffix,
  onToggle,
}: AccountToggleListProps) {
  if (accounts.length === 0) {
    return <p className="py-2 text-xs text-muted-foreground">{emptyText}</p>;
  }
  return (
    <>
      {accounts.map((account) => {
        const name = displayName(account);
        const participating = !excludedIds.has(account.id);
        return (
          <div
            key={account.id}
            className="flex min-w-0 items-center justify-between gap-3 border-b border-border/50 py-2.5 last:border-b-0"
          >
            <span className="flex min-w-0 flex-1 items-baseline gap-1.5">
              <span className="min-w-0 truncate text-xs leading-4" title={name}>
                {name}
              </span>
              {/* 行内状态：与折叠行的计数用同一个词，避免两套说法。 */}
              {!participating && (
                <span className="shrink-0 text-[10px] leading-4 text-muted-foreground">
                  {excludedLabel}
                </span>
              )}
            </span>
            <DemoAction>
              <Switch
                checked={participating}
                onCheckedChange={(allowed) => onToggle(account, allowed)}
                aria-label={`${name}${ariaSuffix}`}
              />
            </DemoAction>
          </div>
        );
      })}
    </>
  );
}

/** 自动签到配置 + 一键签到 + 日志（含自动旅行行）。 */
export function AutoCheckinCard() {
  /** 自动旅行与自动签到同卡，按档位决定是否渲染该行（国际版无成长中心）。 */
  const variant = useAccountsStore((s) => s.variant);
  const accounts = useAccountsStore((s) => s.accounts);
  const fetchAll = useAccountsStore((s) => s.fetchAll);
  const autosave = useCheckinConfig();
  const { cfg } = autosave;
  /**
   * 手风琴展开的面板：参数区 / 逐账号开关 / 签到日志。
   *
   * 用 multiple 而非 single：三块内容彼此独立，用户可能同时对照参数与账号名单。
   */
  const [openSections, setOpenSections] = useState<string[]>([]);
  const logsOpen = openSections.includes("logs");
  const [logs, setLogs] = useState<CheckinLog[] | null>(null);
  const [logsError, setLogsError] = useState("");
  const [busy, setBusy] = useState(false);

  // 账号列表来自全局 store：为空时补拉一次（只取状态与账号，不拉积分）。
  useEffect(() => {
    if (accounts.length === 0) void fetchAll();
  }, [accounts.length, fetchAll]);

  // 日志懒加载：展开时才请求，每次展开重新拉取；收起态无可见列表，不请求。
  useEffect(() => {
    if (!logsOpen) return;
    let cancelled = false;
    void loadLogs(() => cancelled);
    return () => {
      cancelled = true;
    };
  }, [logsOpen]);

  /**
   * 时间段：先只改本地显示；仅「两端都填且 start < end」或「两端都清空」才落盘。
   * 半填 / 非法组合不写盘（后端把这种窗口当「不限制」，写盘会让下一轮对全部账号发起签到）。
   */
  function onWindowChange(key: "checkin_start" | "checkin_end", value: string) {
    const current = autosave.draft();
    const saved = autosave.saved();
    if (!current || !saved) return;
    const next = { ...current };
    next[key] = value;
    autosave.updateDraft(next);
    if (checkinWindowIssue(next.checkin_start, next.checkin_end) !== null) return;
    if (next.checkin_start === saved.checkin_start && next.checkin_end === saved.checkin_end) return;
    autosave.enqueueSave(
      { checkin_start: next.checkin_start, checkin_end: next.checkin_end },
      next.checkin_start
        ? { title: "签到时间段已保存", description: `${next.checkin_start} 至 ${next.checkin_end}` }
        : { title: "已清除签到时间段限制" },
    );
  }

  /**
   * 「恢复默认」：参数取自后端回包里的 `defaults`，前端不硬编码任何默认值。
   *
   * 只回填**本卡负责**的字段（签到时间段 + 参与名单）：保活参数搬到了「保活与续期」卡，
   * 若这里整份回填，签到卡里的按钮会顺手改掉保活阈值——正是 Q2 要消除的混淆。
   * 提交仍走同一条落盘链（`updateDraft` 即时回显 + `enqueueSave` 串行提交），
   * 因此回滚、失败提示行为与手改参数完全一致。
   */
  function restoreDefaults() {
    const current = autosave.draft();
    const patch = pickCheckinDefaults(cfg?.defaults, CHECKIN_SIGNIN_DEFAULT_KEYS);
    if (!current || Object.keys(patch).length === 0) return;
    autosave.updateDraft({ ...current, ...patch });
    autosave.enqueueSave(patch, { title: "已恢复默认参数" });
  }

  /** 「清除」按钮：两端清空属完整语义，立即落盘。 */
  function clearWindow() {
    const current = autosave.draft();
    const saved = autosave.saved();
    if (!current || !saved) return;
    autosave.updateDraft({ ...current, checkin_start: "", checkin_end: "" });
    if (!saved.checkin_start && !saved.checkin_end) return;
    autosave.enqueueSave(
      { checkin_start: "", checkin_end: "" },
      { title: "已清除签到时间段限制" },
    );
  }

  async function loadLogs(isCancelled?: () => boolean) {
    setLogsError("");
    try {
      const res = await api.getCheckinLogs();
      if (!isCancelled?.()) setLogs(res.logs);
    } catch (e) {
      if (isCancelled?.()) return;
      setLogs(null);
      setLogsError(api.asError(e));
    }
  }

  async function checkinAllNow() {
    if (busy || autosave.saving) return;
    setBusy(true);
    try {
      const res = await api.checkinAll();
      if (res.status === "skipped" && res.reason === "already_running") {
        toast.error("签到任务正在进行，请稍后再试");
        return;
      }
      const ok = res.accounts.filter((a) => a.result === "success").length;
      const already = res.accounts.filter((a) => a.result === "already").length;
      const err = res.accounts.filter((a) => a.result === "error").length;
      const skipped = res.accounts.filter(
        (a) => a.result === "skipped" && a.reason === "auto_checkin_disabled",
      ).length;
      const detail = res.accounts
        .filter((a) => a.result === "error")
        .map((a) => `${a.email}（${a.error}）`)
        .join("；");
      const text = `签到完成：成功 ${ok}，已签 ${already}，失败 ${err}，已忽略 ${skipped} 个关闭自动签到的账号${detail ? `。${detail}` : ""}`;
      const allFailed = res.accounts.length > 0 && err === res.accounts.length;
      const allSkippedOrUnavailable =
        res.accounts.length === 0 || (ok === 0 && already === 0 && err === 0);
      if (allFailed) toast.error(text);
      else if (allSkippedOrUnavailable) toast.info(text);
      else toast.success(text);
      void autosave.reload();
      if (logsOpen) void loadLogs();
    } catch (e) {
      toast.error("签到失败", { description: api.asError(e) });
    } finally {
      setBusy(false);
    }
  }

  /**
   * 逐账号开关：切换即落盘，提交最新一份名单。
   *
   * 与参数编辑共用同一条提交链，名单从当前显示草稿派生（连续切换不会互相覆盖），
   * 失败由提交链统一回滚并提示。
   */
  function onAutoCheckinChange(account: AccountMeta, allowed: boolean) {
    const current = autosave.draft();
    if (!current) return;
    const excluded = new Set(current.excluded_account_ids ?? []);
    if (allowed) excluded.delete(account.id);
    else excluded.add(account.id);
    const next = [...excluded];
    autosave.updateDraft({ ...current, excluded_account_ids: next });
    autosave.enqueueSave({ excluded_account_ids: next });
  }

  /**
   * 国际版（WorkBuddy AI）自动签到独立开关（#119）：默认关闭，打开后国际版账号才参与
   * 后台自动签到轮次与「今日全部已签到」进度；手动签到不受影响。
   */
  function onToggleAiEnabled(next: boolean) {
    const current = autosave.draft();
    if (!current) return;
    autosave.updateDraft({ ...current, ai_enabled: next });
    autosave.enqueueSave(
      { ai_enabled: next },
      next ? { title: "国际版自动签到已开启" } : { title: "国际版自动签到已关闭" },
    );
  }

  /** 逐账号开关只列出当前参与自动签到的档位（#119 起国际版需先打开独立开关才列出）。 */
  const aiEnabled = cfg?.ai_enabled === true;
  const checkinAccounts = accounts.filter(
    (account) =>
      variantSupportsCheckin(accountVariant(account)) &&
      (accountVariant(account) !== "ai" || aiEnabled),
  );
  /** 因国际版自动签到开关关闭而未列出的国际版账号数。 */
  const aiHiddenCount = accounts.filter((account) => accountVariant(account) === "ai").length;
  const excludedIds = new Set(cfg?.excluded_account_ids ?? []);
  const excludedCount = checkinAccounts.filter((account) => excludedIds.has(account.id)).length;
  const windowIssue = cfg ? checkinWindowIssue(cfg.checkin_start, cfg.checkin_end) : null;

  return (
    <SettingsGroup
      id="settings-auto-checkin"
      title="自动签到"
    >
      <CardContent className="space-y-0 p-0">
        <KeepaliveNotices config={cfg} className="px-4 py-3 text-xs" />
        <Accordion type="multiple" value={openSections} onValueChange={setOpenSections}>
          {cfg ? (
            <>
              <AccordionSettingsRow
                value="params"
                label="启用自动签到"
                description="为允许自动签到的账号核验状态并补签；可在下方按账号关闭。关闭本开关不影响后台保活。"
                actions={
                  <>
                    <DemoAction>
                      <Switch
                        aria-label="启用自动签到"
                        checked={cfg.enabled}
                        onCheckedChange={autosave.onToggleEnabled}
                      />
                    </DemoAction>
                    <DemoAction>
                      <Button size="sm" variant="outline" onClick={checkinAllNow} disabled={busy || autosave.saving}>
                        {busy ? <Loader2 className="animate-spin" /> : <CircleCheck />}全部立即签到
                      </Button>
                    </DemoAction>
                  </>
                }
              >
                <div className={INSET_PANEL}>
                  <SettingsFieldRow
                    className={PANEL_ROW}
                    label="签到时间段"
                    description={
                      <>
                        留空为不限制。设置后每天在窗口内随机时刻自动签到。
                        <span className="mt-0.5 block">需 App 在窗口附近运行才能按时执行。</span>
                      </>
                    }
                  >
                    <div className="flex min-w-0 w-full flex-col items-end gap-1 sm:w-auto">
                      <div className="flex min-w-0 w-full flex-wrap items-center justify-end gap-2 sm:w-auto">
                        <DemoAction className="min-w-0 flex-1 sm:flex-none">
                          <TimePicker
                            className="min-w-0 flex-1 sm:flex-none"
                            value={cfg.checkin_start}
                            hourLabel="签到开始时间（小时）"
                            minuteLabel="签到开始时间（分钟）"
                            onChange={(v) => onWindowChange("checkin_start", v)}
                          />
                        </DemoAction>
                        <span className="shrink-0 text-xs text-muted-foreground">至</span>
                        <DemoAction className="min-w-0 flex-1 sm:flex-none">
                          <TimePicker
                            className="min-w-0 flex-1 sm:flex-none"
                            value={cfg.checkin_end}
                            hourLabel="签到结束时间（小时）"
                            minuteLabel="签到结束时间（分钟）"
                            onChange={(v) => onWindowChange("checkin_end", v)}
                          />
                        </DemoAction>
                        {(cfg.checkin_start || cfg.checkin_end) && (
                          <DemoAction>
                            <Button
                              size="sm"
                              variant="ghost"
                              className="shrink-0"
                              onClick={clearWindow}
                            >
                              清除
                            </Button>
                          </DemoAction>
                        )}
                      </div>
                      {windowIssue && (
                        <p className="text-xs leading-4 text-warning">{windowIssue}</p>
                      )}
                    </div>
                  </SettingsFieldRow>

                  {/* 保活阈值 / 续期间隔 / 惰性刷新三行与「启动时检查一次，之后按配置的
                      检查间隔运行」的说明已迁到「保活与续期」卡（Q2）：它们由保活阈值单独
                      控制，与「启用自动签到」开关无关，同卡并列会被当成签到总开关的一部分。 */}
                  {/* 国际版自动签到独立开关（#119）：默认关闭，打开后国际版账号才进入自动轮次。 */}
                  <SettingsFieldRow
                    className={PANEL_ROW}
                    label="国际版（WorkBuddy AI）自动签到"
                    description={
                      <>
                        默认关闭。打开后国际版账号才参与后台自动签到轮次与「今日全部已签到」进度；
                        手动签到、状态与累计天数展示不受此开关影响。
                      </>
                    }
                    htmlFor="auto-checkin-ai-switch"
                  >
                    <DemoAction>
                      <Switch
                        id="auto-checkin-ai-switch"
                        aria-label="国际版（WorkBuddy AI）自动签到"
                        checked={aiEnabled}
                        disabled={autosave.saving}
                        onCheckedChange={(next) => onToggleAiEnabled(next)}
                      />
                    </DemoAction>
                  </SettingsFieldRow>
                  <RestoreDefaultsRow
                    description="把签到时间段与参与名单恢复为出厂默认（保活参数在「保活与续期」卡里恢复）。"
                    disabled={autosave.saving || !cfg.defaults}
                    onRestore={restoreDefaults}
                  />
                </div>
              </AccordionSettingsRow>

              {/* 逐账号开关：切换即落盘，与参数编辑共用同一条提交链。
                  标题必须与开关语义一致（开 = 参与）：数据层存的是排除名单
                  `excluded_account_ids`，之前标题从模型反推成「不参与」，与
                  `checked={!excluded}` 恰好相反（第三轮第 12 条）。 */}
              <AccordionSettingsRow
                value="excluded"
                label="参与自动签到的账号"
                description="关闭后，后台轮次、刷新积分与全部立即签到都会跳过该账号；仍可在账号卡片进行单账号手动签到。本名单只影响签到，与「参与保活的账号」无关。"
                actions={
                  excludedCount > 0 ? (
                    <span className="shrink-0 text-xs tabular-nums text-muted-foreground">
                      已关闭 {excludedCount} 个
                    </span>
                  ) : undefined
                }
              >
                <div className={INSET_PANEL}>
                  <AccountToggleList
                    accounts={checkinAccounts}
                    excludedIds={excludedIds}
                    excludedLabel="已关闭"
                    ariaSuffix="参与自动签到"
                    emptyText={
                      accounts.length === 0
                        ? "尚未添加账号，添加后可按账号选择是否参与自动签到"
                        : aiHiddenCount > 0 && !aiEnabled
                          ? `暂无可参与自动签到的账号：其中 ${aiHiddenCount} 个国际版账号需先打开上方「国际版自动签到」开关`
                          : "没有可参与自动签到的账号"
                    }
                    onToggle={onAutoCheckinChange}
                  />
                </div>
              </AccordionSettingsRow>
            </>
          ) : (
            <p className="px-4 py-3 text-sm text-muted-foreground sm:px-5">加载配置中…</p>
          )}

          {/* 成长中心（派猫猫旅行）仅国内版开放：国际版不渲染该行，也不请求其配置。
              行本身独立于签到配置的加载状态，签到配置读取失败也不影响开关。 */}
          {variantSupportsTravel(variant) ? <AutoTravelRow /> : null}

          <AccordionSettingsRow
            value="logs"
            label="签到日志"
            description="保留最近 30 天；本机明文保存，可能含账号昵称。"
            divider={false}
          >
            <div className={INSET_PANEL}>
              {logsError ? (
                <p className="py-2 text-xs text-danger">{logsError}</p>
              ) : !logs ? (
                <p className="py-2 text-xs text-muted-foreground">正在读取…</p>
              ) : logs.length === 0 ? (
                <p className="py-2 text-xs text-muted-foreground">暂无签到记录</p>
              ) : (
                <div className="max-h-64 overflow-y-auto pr-1">
                  {[...logs].reverse().map((l, i) => {
                    const tone = logLabel(l.result);
                    return (
                      <div
                        key={i}
                        className="flex items-center justify-between border-b border-border/50 py-2 text-xs last:border-b-0"
                      >
                        <div className="min-w-0 flex-1 truncate">
                          <span className="font-medium">{l.email}</span>
                          {l.error && <span className="text-danger">（{l.error}）</span>}
                        </div>
                        <div className="ml-2 flex shrink-0 items-center gap-2">
                          <span
                            className={
                              tone.tone === "error"
                                ? "text-danger"
                                : tone.tone === "warning"
                                  ? "text-warning"
                                  : "text-success"
                            }
                          >
                            {tone.text}
                          </span>
                          <span className="text-muted-foreground">{formatTime(l.ts)}</span>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          </AccordionSettingsRow>
        </Accordion>
      </CardContent>
    </SettingsGroup>
  );
}
