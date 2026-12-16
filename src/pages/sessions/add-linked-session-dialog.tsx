import { useEffect, useRef, useState } from "react";
import { Link2, Loader2 } from "lucide-react";
import { toast } from "sonner";
import { Badge } from "@/components/ui/badge";
import { DemoAction } from "@/components/demo-action";
import { LargeSessionConfirmDialog } from "@/components/switch-account-dialog/large-session-confirm-dialog";
import { needsConfirmOf } from "@/components/switch-account-dialog/large-session-confirm";
import { SessionTreeList } from "@/components/session-tree";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, DialogTrigger } from "@/components/ui/dialog";
import { displayName } from "@/lib/account-display";
import * as api from "@/lib/api";
import { notifyFailure } from "@/lib/failure-notice";
import { toggleGroupSelection, toggleSessionSelection, toggleSetKey } from "@/lib/session-selection";
import {
  SESSION_USAGE_ATTRIBUTION,
  SESSION_USAGE_ATTRIBUTION_DETAIL,
  SESSION_USAGE_ATTRIBUTION_TOAST,
} from "@/lib/session-usage-copy";
import type {
  AccountMeta,
  NeedsConfirmItem,
  Session,
  SessionCopyPlan,
  SessionCopyPreview,
  SessionGroupClient,
  WbVariant,
} from "@/lib/types";
import { accountVariant, variantLabel } from "@/lib/variant";
import { useAccountsStore } from "@/stores/accounts";
import { LINKED_TREE_MIN_H } from "./constants";
import {
  linkedCopyBusyLabel,
  linkedCopyMigrateHint,
  linkedCopyPrimaryLabel,
  linkedCopySubmitSummary,
} from "./add-linked-copy-labels";
import { shouldAskToDrop, skippedLineNotes, type DamagedLineHint } from "./damaged-line-confirm";
import { SkipDamagedLineDialog } from "./skip-damaged-line-dialog";
import {
  linkedSessionAccountLabel,
  linkedSessionCopyFailureToast,
  linkedSessionCopyKind,
  linkedSessionEditorLabel,
  linkedSessionEmptySessionsHint,
  linkedSessionNeedsRestartPrecheck,
  linkedSessionScopesTargets,
  linkedSessionTargetHint,
  linkedSessionTargetOptions,
} from "./linked-session";
import {
  TARGET_RESULT_STATUS_LABEL,
  classifyWorkbuddyReport,
  clearTargets,
  failedTargetResult,
  invertTargets,
  mergeTargetResults,
  migrateDisabledReason,
  selectAllTargets,
  targetResultSummary,
  toggleTarget,
  type TargetCopyResult,
} from "./add-linked-targets";

/**
 * 右上角「新增关联会话」弹窗（与切号弹窗同构）：来源账号 → 会话树勾选 → 目标账号，
 * 一次提交全部勾选。会话树复用 `SessionTreeList`（任务平铺 / 空间按文件夹分组 / 组头三态勾选）。
 *
 * 四个客户端都开放这个入口，但后端入口分三类（见 `./linked-session`）：
 * - WorkBuddy 走 `copySessionsCross`（按账号档位选库，源与目标都可跨档）；
 * - CodeBuddy IDE 走 `copyLinkedSessions` + `variantScope`（两个 IDE 共用一棵会话树，
 *   档位决定关联命名空间；IDE 运行中直接拒绝，不参与「关闭并重开」）；
 * - VS Code / JetBrains 插件走 `copyLinkedSessions`，运行中需「关闭并重开宿主」授权。
 *
 * 三个入口都会在复制后建立关联：不做「只复制不建关联」的降级——关联断了用户会以为同步成功。
 */
export function AddLinkedSessionDialog({ client, variantScope, disabled, onDone, requestRestartConfirm, prefill, onPrefillConsumed }: {
  client: SessionGroupClient;
  /** 仅 CodeBuddy IDE 使用：当前页面选中的档位（其余客户端忽略）。 */
  variantScope?: WbVariant;
  disabled: boolean;
  onDone: () => void;
  /** 插件侧运行中：请求页面统一的「关闭并重开」确认框；用户确认后执行 `run`。 */
  requestRestartConfirm: (actionLabel: string, run: () => Promise<void>) => void;
  /**
   * 外部预填（issue #3 的「重新复制并重建关联」用）：非空时自动打开弹窗并预选来源 / 目标账号；
   * `null` / 省略 = 走原有的手动路径（点页头按钮打开）。
   *
   * 只预选账号，**不预选会话**：复制哪几个会话必须由用户自己勾选，这里不替他决定。
   */
  prefill?: { sourceAccountId: string; targetAccountId: string } | null;
  /** 弹窗关闭时通知调用方清空预填，避免下一次手动打开还带着上一次的账号。 */
  onPrefillConsumed?: () => void;
}) {
  const accounts = useAccountsStore((state) => state.accounts);
  const [open, setOpen] = useState(false);
  const [sourceAccountId, setSourceAccountId] = useState("");
  /** 目标账号勾选集合（ISS-08）：WorkBuddy 可多选，按勾选顺序逐目标复制；其余客户端单选。 */
  const [targetAccountIds, setTargetAccountIds] = useState<string[]>([]);
  const [sessions, setSessions] = useState<Session[]>([]);
  const [sessionsLoading, setSessionsLoading] = useState(false);
  const [sessionsError, setSessionsError] = useState("");
  /** 插件侧数据目录：`null` = 未找到（与「该账号无会话」区分）；`undefined` = 返回未携带该字段。 */
  const [dataRoot, setDataRoot] = useState<string | null | undefined>(undefined);
  /** 勾选 / 展开集合由调用方持有（会话树契约），执行时一次提交全部勾选。 */
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [busy, setBusy] = useState(false);
  /**
   * 账本写入失败（可显式忽略）：`count` 是可忽略的会话数。
   * 忽略是**不可逆**选择——副本永久不含用量与中断记录，不做后台补写，所以必须点一次确认。
   */
  const [auxBlocked, setAuxBlocked] = useState<{ count: number; retryTargetId?: string } | null>(null);
  /** 逐目标回执（ISS-08）：每个目标一份独立结果，失败项可单独重试。 */
  const [targetResults, setTargetResults] = useState<TargetCopyResult[]>([]);
  /**
   * 「同时复制工作记忆（MEMORY.md）」（issue #209）：**按操作勾选、默认不勾**。
   * 不勾时后端连源文件都不读，报告里也不会出现 `memory` 字段。
   */
  const [copyMemory, setCopyMemory] = useState(false);
  /**
   * 复制 / 迁移预览（issue #59）：后端判定"这次会复用还是新增"以及逐条能否迁移。
   *
   * `null` = 还没有可展示的判定（未选目标 / 未勾选 / 插件客户端不适用 / 预览失败）。
   * 预览只读且**不阻断**复制：拿不到判定时仍可照旧复制，后端执行时会逐条再校验。
   */
  const [copyPreview, setCopyPreview] = useState<SessionCopyPreview | null>(null);
  /** 预览请求代号：勾选变化很快，晚到的旧结果不得覆盖新判定。 */
  const previewRequestId = useRef(0);
  /**
   * 用户逐条勾选「迁移」的会话（默认空 = 只复制）。
   *
   * 只有 `migration.allowed` 的项能进这个集合：预览变化时按最新判定重建，绝不让一个
   * 已经变成"待核验"的会话继续留在迁移勾选里。
   */
  const [migrateIds, setMigrateIds] = useState<Set<string>>(new Set());
  /**
   * 「跳过坏行」的二次确认（方案 T1d 第 3 条）：`null` = 没有待确认项。
   *
   * 只有后端诊断能被 `parseDamagedLine` 解析出**行号 + 该行字节数**且不是末行时才置位；
   * 解析不出来就不弹框（保持原来的错误提示），宁可少一个入口也不要误导用户去丢数据。
   * `retry` 是「同一次复制 + dropDamagedLines」的闭包，取消时直接丢弃、不发任何请求。
   */
  const [dropConfirm, setDropConfirm] = useState<{ hint: DamagedLineHint; retry: () => void } | null>(null);
  /**
   * 大文件预检二次确认（ISS-04）：`null` = 没有待确认项。
   *
   * 回执有待确认项时拦下，`retry` 是「同一次复制 + confirmLargeSessions=true」的闭包；
   * 取消时直接丢弃、不发第二次请求。
   */
  const [largeConfirm, setLargeConfirm] = useState<{ items: NeedsConfirmItem[]; retry: () => void } | null>(null);
  const requestId = useRef(0);
  /** 复制请求代号。关窗换代后，晚到的结果不得再关闭或改写当前这次弹窗。 */
  const copyRequestId = useRef(0);
  // WorkBuddy 国际版暂不支持会话复制（ISS-04）：国际版账号不出现在来源/目标候选中。
  const hasWorkbuddyAiAccount = client === "workbuddy" && accounts.some((account) => accountVariant(account) === "ai");
  const workbuddyAccounts = client === "workbuddy"
    ? accounts.filter((account) => accountVariant(account) !== "ai")
    : accounts;
  const sourceAccount = workbuddyAccounts.find((account) => account.id === sourceAccountId) ?? null;
  // 单选/旧流程沿用「第一个勾选目标」作为预览与插件接口的入参；多选时它只是展示用途。
  const targetAccountId = targetAccountIds[0] ?? "";
  const targetAccount = workbuddyAccounts.find((account) => account.id === targetAccountId) ?? null;
  const kind = linkedSessionCopyKind(client);
  /** 只有 WorkBuddy 的 `copySessionsCross` 走前端多目标循环；插件 / IDE 接口仍是单目标。 */
  const multiTargetCapable = kind === "workbuddy";
  /** 多选目标时迁移禁用：迁移会把会话从来源移除，多目标语义不成立。 */
  const migrateLockedReason = migrateDisabledReason(targetAccountIds.length);
  // 目标候选：排除来源账号；WorkBuddy 排除国际版账号；CodeBuddy IDE 下再按当前档位收窄
  // （跨档登记会建到另一个档位的组里，用户在刚刷新的列表里将看不到这个组）。其余客户端
  // 不按档位过滤。WorkBuddy 的过滤在 linkedSessionTargetOptions 内统一处理。
  const targetOptions = linkedSessionTargetOptions(workbuddyAccounts, {
    client,
    sourceAccountId,
    variantScope,
  });
  /** 目标账号区的说明：没有可用目标账号时必须给原因（选择器此时是禁用的）。 */
  const targetHint = linkedSessionTargetHint({
    client,
    sourceAccountId,
    targetCount: targetOptions.length,
    variantScope,
    hasWorkbuddyAiAccount,
  });
  /** 宿主名（成功提示 / 重开失败提示里要指名是哪个客户端）。 */
  const editorLabel = linkedSessionEditorLabel(client);
  /** 弹窗文案用：来源账号的客户端称呼。 */
  const clientAccountLabel = linkedSessionAccountLabel(client);
  /** 本次复制请求要带上的档位：只有 CodeBuddy IDE 需要，其余客户端不传（后端会拒绝多余档位）。 */
  const copyVariantScope = linkedSessionScopesTargets(client) ? variantScope : undefined;

  async function loadSessions(account: AccountMeta) {
    const id = ++requestId.current;
    setSessionsLoading(true);
    setSessionsError("");
    try {
      const result = await api.listAccountSessions(account.id, client);
      if (requestId.current !== id) return;
      // 插件会话没有工作目录概念（只有 workspaceHash）：补空 cwd，交给会话树平铺展示。
      setSessions(result.sessions.map((session) => ({ ...session, cwd: session.cwd ?? "" })));
      setDataRoot(result.dataRoot);
    } catch (error) {
      if (requestId.current !== id) return;
      setSessions([]);
      setSessionsError(api.asError(error));
    } finally {
      if (requestId.current === id) setSessionsLoading(false);
    }
  }
  // 换来源账号：作废在途请求，勾选 / 展开 / 目标账号全部重来，源会话按新账号重新加载。
  function changeSource(id: string) {
    setSourceAccountId(id);
    setTargetAccountIds([]);
    setTargetResults([]);
    setSessions([]);
    setSessionsError("");
    setSelected(new Set());
    setExpanded(new Set());
    // 换来源账号 = 换一批会话：预览判定与迁移勾选全部作废（旧 id 在新来源里没有意义）。
    setCopyPreview(null);
    setMigrateIds(new Set());
    requestId.current += 1;
    setSessionsLoading(false);
    const account = workbuddyAccounts.find((item) => item.id === id);
    if (account) void loadSessions(account);
  }
  // 预填消费：账号库与读取函数每次渲染都会变，用 ref 取最新值——把它们放进依赖会让
  // 「复制后刷新账号库」把用户已经改过的来源 / 目标覆盖回去。依赖只留 `prefill`
  // （它变成非空 = 有一次新的预填请求）。
  const accountsRef = useRef(workbuddyAccounts);
  accountsRef.current = workbuddyAccounts;
  const loadSessionsRef = useRef(loadSessions);
  loadSessionsRef.current = loadSessions;
  useEffect(() => {
    if (!prefill) return;
    // 与手动打开同一套复位：作废在途请求、清空勾选，再按预填项落座。
    requestId.current += 1;
    copyRequestId.current += 1;
    setSessionsLoading(false);
    setBusy(false);
    setSessions([]);
    setSessionsError("");
    setSelected(new Set());
    setExpanded(new Set());
    setCopyMemory(false);
    setCopyPreview(null);
    setMigrateIds(new Set());
    setTargetResults([]);
    setSourceAccountId(prefill.sourceAccountId);
    setTargetAccountIds(prefill.targetAccountId ? [prefill.targetAccountId] : []);
    setOpen(true);
    const account = accountsRef.current.find((item) => item.id === prefill.sourceAccountId);
    if (account) void loadSessionsRef.current(account);
  }, [prefill]);
  function blockDismissWhileBusy(event: { preventDefault: () => void }) {
    // 遮罩写明执行中不可关闭；只藏关闭按钮挡不住 Esc 和点遮罩。
    if (busy) event.preventDefault();
  }
  /** 关闭弹窗并消费预填：预填只对「这一次」打开有效，下次手动打开回到干净状态。 */
  function closeAndConsume() {
    requestId.current += 1;
    setSessionsLoading(false);
    setOpen(false);
    onPrefillConsumed?.();
  }
  function openChange(next: boolean) {
    if (!next) {
      if (busy) return;
      // 关闭时作废在途的会话读取和复制回写：晚到结果不得写回下一次打开。
      copyRequestId.current += 1;
      closeAndConsume();
      return;
    }
    // 重新打开回到干净状态：来源 / 目标 / 勾选都重选，不复用上一次的会话列表。
    requestId.current += 1;
    copyRequestId.current += 1;
    setSessionsLoading(false);
    setBusy(false);
    setSourceAccountId("");
    setTargetAccountIds([]);
    setTargetResults([]);
    setSessions([]);
    setSessionsError("");
    setSelected(new Set());
    setExpanded(new Set());
    // 换来源账号 = 换一份工作记忆：勾选状态回到默认（不勾），避免误带上一份记忆。
    setCopyMemory(false);
    setCopyPreview(null);
    setMigrateIds(new Set());
    setOpen(true);
  }
  function toggleSession(id: string) {
    // 执行期间锁定已勾选会话：中途变更会让各目标复制到的内容不一致。
    if (busy) return;
    setSelected((prev) => toggleSessionSelection(prev, id));
  }
  function toggleMigrate(id: string) {
    if (busy || migrateLockedReason) return;
    setMigrateIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }
  function toggleTargetSelection(accountId: string) {
    if (busy) return;
    setTargetAccountIds((prev) =>
      multiTargetCapable ? toggleTarget(prev, accountId) : [accountId],
    );
  }
  /**
   * 拉一次复制预览（只读）。
   *
   * 只对 WorkBuddy 生效：插件侧走 `copyLinkedSessions`，既没有"复用还是新增"的判定，
   * 也没有迁移能力。勾选集合、来源或目标任一变化都重算，用户看到的就是最新现场。
   */
  useEffect(() => {
    const id = ++previewRequestId.current;
    if (!open || client !== "workbuddy" || !sourceAccountId || !targetAccountId || selected.size === 0) {
      setCopyPreview(null);
      setMigrateIds(new Set());
      return;
    }
    void api
      .previewSessionCopy(targetAccountId, [...selected], sourceAccountId)
      .then((preview) => {
        if (previewRequestId.current !== id) return;
        setCopyPreview(preview);
        const allowed = new Set(
          preview.items.filter((item) => item.migration.allowed).map((item) => item.id),
        );
        setMigrateIds((prev) => new Set([...prev].filter((sid) => allowed.has(sid))));
      })
      .catch(() => {
        if (previewRequestId.current !== id) return;
        // 预览失败不阻断复制：只是不展示判定与迁移入口（执行时后端仍逐条校验）。
        setCopyPreview(null);
        setMigrateIds(new Set());
      });
  }, [open, client, sourceAccountId, targetAccountId, selected]);
  // 多选目标时迁移在语义上不成立：已有迁移勾选全部作废，避免被带进下一轮请求。
  useEffect(() => {
    if (targetAccountIds.length > 1) setMigrateIds(new Set());
  }, [targetAccountIds]);
  function toggleGroup(ids: string[]) {
    if (busy) return;
    setSelected((prev) => toggleGroupSelection(prev, ids));
  }
  function toggleExpanded(key: string) {
    setExpanded((prev) => toggleSetKey(prev, key));
  }
  /** 预检：按客户端各自的判定决定是否要「关闭并重开」宿主（失败按不需要处理，后端仍有实时判定兜底）。 */
  async function pluginNeedsRestart(): Promise<boolean> {
    try {
      if (client === "jetbrains") {
        return (await api.jetbrainsRestartPrecheck([targetAccountId])).required === true;
      }
      return (await api.vscodeRestartPrecheck([targetAccountId])).required === true;
    } catch {
      return false;
    }
  }
  async function copyAndLink() {
    if (!sourceAccount || targetAccountIds.length === 0 || sourceAccount.id === targetAccountId || selected.size === 0 || busy) return;
    if (kind === "workbuddy") {
      await copyAndLinkWorkbuddy();
      return;
    }
    if (kind === "codebuddyIde") {
      // IDE 不参与「关闭并重开」：运行中时后端直接拒绝并给原因，前端不加确认框。
      await copyAndLinkEditor(false);
      return;
    }
    // 插件侧运行中的写入会被宿主覆盖：先走页面统一的确认框授权「关闭并重开」。
    if (linkedSessionNeedsRestartPrecheck(client) && (await pluginNeedsRestart())) {
      requestRestartConfirm("关闭并复制", () => copyAndLinkEditor(true));
      return;
    }
    await copyAndLinkEditor(false);
  }
  /**
   * 编辑器 / IDE 侧的「复制 + 建立关联」（`copyLinkedSessions`）。
   *
   * `restart` 只有插件侧会传 true（已获用户授权）；CodeBuddy IDE 忽略该参数。
   */
  async function copyAndLinkEditor(restart: boolean) {
    if (!sourceAccount || !targetAccountId || sourceAccount.id === targetAccountId || selected.size === 0 || busy) return;
    const copyId = ++copyRequestId.current;
    setBusy(true);
    try {
      const report = await api.copyLinkedSessions({
        client,
        variantScope: copyVariantScope,
        sourceAccountId: sourceAccount.id,
        targetAccountId,
        sessionIds: [...selected],
        restart,
      });
      const targetName = targetAccount ? displayName(targetAccount) : "目标账号";
      const status = String(report.status);
      const skipped = Array.isArray(report.skipped) ? report.skipped : [];
      const copiedCount = (report.report as { copied?: unknown[] } | undefined)?.copied?.length ?? 0;
      if (status === "linked") {
        toast.success(`已复制 ${copiedCount} 个会话到「${targetName}」并建立关联`, report.restartedEditor ? { description: `已重新打开 ${editorLabel}` } : undefined);
      } else if (status === "copiedUnlinked") {
        // 只复制成功、关联没建成：必须说清「要手动处理」，否则用户会以为同步已经生效。
        toast.warning("会话已复制，但没有建立关联", { description: JSON.stringify(report.linkErrors ?? []) });
      } else {
        const failure = linkedSessionCopyFailureToast(typeof report.error === "string" ? report.error : "");
        toast.error(failure.title, failure.description ? { description: failure.description } : undefined);
      }
      if (skipped.length > 0) toast.info(`有 ${skipped.length} 个会话因内容缺失被跳过`, { description: skipped.map((item) => item.error).join("；") });
      if (report.editorError) toast.warning(`${editorLabel} 未能自动重新打开`, { description: report.editorError });
      // 关窗换代后，结果已经提示过；不要把新打开的弹窗关掉，也不要清掉新一次执行的 busy。
      if (copyRequestId.current !== copyId) {
        if (status === "linked") onDone();
        return;
      }
      if (status === "linked") {
        closeAndConsume();
        onDone();
      }
    } catch (error) {
      // 换代后也要报失败：请求已经发出，静默会让用户以为没执行。
      // 异常路径优先用结构化提示：带上宿主下发的「下一步」与错误码（ISS-05）。
      notifyFailure("复制并关联失败", error);
    } finally {
      if (copyRequestId.current === copyId) setBusy(false);
    }
  }
  async function copyAndLinkWorkbuddy(ignoreAux = false, dropDamagedLines = false) {
    await runWorkbuddyTargets(targetAccountIds, { ignoreAux, dropDamagedLines });
  }

  /**
   * 按所选目标顺序逐目标调用 `copySessionsCross`（ISS-08，前端循环，零契约改动）。
   *
   * 每个目标独立回执：成功 / 跳过 / 失败分开记；某个目标抛错或整次失败都不阻断其余目标。
   * 坏行确认、账本忽略兜底、失败项单独重试都通过 `[targetId]` 闭包回到本函数，只重试
   * 那一个目标。
   */
  async function runWorkbuddyTargets(
    targetIds: string[],
    opts: { ignoreAux?: boolean; dropDamagedLines?: boolean; confirmLarge?: boolean },
  ) {
    if (!sourceAccount || targetIds.length === 0 || selected.size === 0 || busy) return;
    const copyId = ++copyRequestId.current;
    setBusy(true);
    setAuxBlocked(null);
    // 从既有回执继续：失败项单独重试时，其余目标的报告保留不动。
    let results = targetResults;
    let blockedByConfirm = false;
    let blockedByAux = false;

    for (const targetId of targetIds) {
      if (copyRequestId.current !== copyId) return;
      const targetAccount = workbuddyAccounts.find((item) => item.id === targetId) ?? null;
      const targetName = targetAccount ? displayName(targetAccount) : "目标账号";
      try {
        const report = await api.copySessionsCross(
          sourceAccount.id,
          targetId,
          [...selected],
          opts.ignoreAux,
          copyMemory,
          opts.dropDamagedLines,
          [...migrateIds],
          opts.confirmLarge,
        );
        // 大文件预检待确认项：拦下并备好「带 confirm=true 重试」的闭包，等用户在确认框决定。
        const largeItems = needsConfirmOf(report);
        if (largeItems.length > 0) {
          blockedByConfirm = true;
          setLargeConfirm({
            items: largeItems,
            retry: () => void runWorkbuddyTargets([targetId], { ...opts, confirmLarge: true }),
          });
          continue;
        }
        const outcome = classifyWorkbuddyReport(report);
        const { copied, alreadyLinked, migrated, recovered, errors } = outcome;

        // 拦路的坏行：只有本次**没有**带跳过开关时才问一次。带过开关还失败说明问题不在
        // 这一行（例如跳过之后记录数仍对不上），继续问只会变成死循环。
        const dropHit = shouldAskToDrop(errors.map((item) => item.error), opts.dropDamagedLines ?? false);
        if (dropHit) {
          blockedByConfirm = true;
          setDropConfirm({
            hint: dropHit,
            retry: () =>
              void runWorkbuddyTargets([targetId], { ignoreAux: opts.ignoreAux, dropDamagedLines: true }),
          });
        }
        // 同一份报告可能同时含已复制、已迁移、已存在与失败项：各分支各自提示，互不隐藏。
        if (copied > 0) toast.success(`已复制 ${copied} 个会话到「${targetName}」并建立关联`);
        if (migrated > 0) {
          toast.success(`已迁移 ${migrated} 个会话到「${targetName}」`, {
            description: "迁移后原账号不再显示这些会话（内容是同一份，没有复制出第二份）。",
          });
        }
        if (alreadyLinked > 0) toast.info(`「${targetName}」已存在 ${alreadyLinked} 个会话的副本，未重复复制`);
        if (errors.length > 0 && !dropHit) {
          const allFailed = copied === 0 && alreadyLinked === 0 && migrated === 0;
          toast.error(allFailed ? "复制失败" : "部分会话复制失败", {
            description: errors
              .map((item) => `${sessions.find((session) => session.id === item.id)?.title || item.id}：${item.error}`)
              .join("；"),
          });
        }
        // 有损跳过的记账：复制成功也要说清「已跳过第 N 行（M 字节）」，否则等于把损失藏起来。
        const skippedLines = skippedLineNotes(report);
        if (skippedLines.length > 0) {
          toast.warning("已跳过无法解析的行", { description: skippedLines.join("；") });
        }
        // 恢复重放补完的会话不会出现在 copied 里：不说明的话用户会以为「仍然复制」没生效。
        if (recovered > 0) toast.success(`已补完 ${recovered} 个会话的复制`);
        if (opts.ignoreAux && copied + recovered > 0) {
          toast.info("本次复制未带用量与中断记录", { description: SESSION_USAGE_ATTRIBUTION_TOAST });
        }
        // 账本写入失败是唯一带「显式忽略」出口的失败：不在报告层吞掉，摆在弹窗里让用户选。
        if (report.canIgnoreAux) {
          blockedByAux = true;
          setAuxBlocked({ count: report.auxFailed?.length ?? errors.length, retryTargetId: targetId });
        }
        if (report.needsRecovery) toast.error("会话操作待恢复", { description: "已保留恢复所需材料。" });
        // 工作记忆是增强数据：只在勾选时才出现在报告里，失败也只提示，不影响复制结果。
        if (report.memory) {
          if (report.memory.skippedReason) {
            toast.warning("工作记忆没有同步", { description: report.memory.skippedReason });
          } else if (report.memory.appendedLines > 0) {
            toast.info(`已向「${targetName}」追加 ${report.memory.appendedLines} 行工作记忆`);
          }
        }
        if (copied === 0 && alreadyLinked === 0 && migrated === 0 && recovered === 0 && errors.length === 0 && !report.needsRecovery) {
          toast.error("复制并关联失败", report.error ? { description: report.error } : undefined);
        }
        results = mergeTargetResults(results, [{ targetAccountId: targetId, ...outcome }]);
      } catch (error) {
        const message = api.asError(error);
        const hint = shouldAskToDrop([message], opts.dropDamagedLines ?? false);
        if (hint) {
          blockedByConfirm = true;
          setDropConfirm({
            hint,
            retry: () =>
              void runWorkbuddyTargets([targetId], { ignoreAux: opts.ignoreAux, dropDamagedLines: true }),
          });
        } else {
          // 换代后也要报失败：请求已经发出，静默会让用户以为没执行。
          notifyFailure(`复制到「${targetName}」失败`, error);
        }
        results = mergeTargetResults(results, [failedTargetResult(targetId, message)]);
      }
      if (copyRequestId.current === copyId) setTargetResults(results);
    }

    if (copyRequestId.current !== copyId) return;
    setBusy(false);
    const anyFailed = results.some((result) => result.status === "failed");
    // 有待确认的「跳过坏行」或账本忽略兜底时先不关：确认框 / 兜底面板要压在同一个上下文上。
    if (!anyFailed && !blockedByConfirm && !blockedByAux) {
      closeAndConsume();
      onDone();
    }
  }

  /** 单独重试某个失败目标（其余目标的回执保留不动）。 */
  function retryTarget(targetId: string) {
    void runWorkbuddyTargets([targetId], {});
  }
  // 页脚摘要固定带目标账号名：摘要随勾选数与目标变化，执行前就能确认去向。
  // 勾了迁移就是**破坏性语义**（源账号不再显示），摘要与主按钮都改称「迁移」——
  // 否则勾选框的唯一可见差异就是陷阱（文案见 ./add-linked-copy-labels）。
  const migrateCount = migrateIds.size;
  const migrateHint = linkedCopyMigrateHint(migrateCount);
  const targetLabel =
    multiTargetCapable && targetAccountIds.length > 1
      ? `${targetAccountIds.length} 个目标账号`
      : targetAccount
        ? displayName(targetAccount)
        : "";
  const summarySub = !sourceAccount
    ? "先选择来源账号"
    : targetAccountIds.length === 0
      ? "再选择目标账号"
      : selected.size > 0
        ? linkedCopySubmitSummary(targetLabel, migrateCount)
        : `勾选要复制到「${targetLabel}」的会话`;
  return <>
    <Dialog open={open} onOpenChange={openChange}>
    <span className="inline-flex">
      <DialogTrigger asChild>
        <Button size="sm" className="shrink-0 bg-brand text-brand-foreground hover:bg-brand/90" disabled={disabled} title="新增关联会话"><Link2 />新增关联会话</Button>
      </DialogTrigger>
    </span>
    <DialogContent showCloseButton={!busy} onEscapeKeyDown={blockDismissWhileBusy} onPointerDownOutside={blockDismissWhileBusy} onInteractOutside={blockDismissWhileBusy} className="flex max-h-[min(90vh,calc(100vh-2rem))] min-w-0 flex-col overflow-hidden">
      <DialogHeader className="shrink-0">
        <DialogTitle>新增关联会话</DialogTitle>
        <DialogDescription>选择一个来源账号的会话，复制到目标账号并建立关联。{client === "codebuddyIde" ? "复制前请先完全退出 CodeBuddy IDE。" : ""}</DialogDescription>
      </DialogHeader>
      {busy && <div className="absolute inset-0 z-50 flex flex-col items-center justify-center gap-3 rounded-lg bg-background/85 backdrop-blur-sm">
        <Loader2 className="size-8 animate-spin text-primary" />
        <p className="text-sm font-medium">{linkedCopyBusyLabel(migrateCount)}</p>
        <p className="max-w-xs text-center text-xs text-muted-foreground">正在处理中，请勿关闭窗口</p>
      </div>}
      <div className="flex min-h-0 flex-col gap-3 overflow-x-hidden overflow-y-auto">
        <div className="min-w-0 space-y-1.5"><p className="text-xs font-medium">来源账号</p>
          <Select value={sourceAccountId} onValueChange={changeSource} disabled={busy}>
            <SelectTrigger size="sm" className="w-full min-w-0 bg-background text-xs" aria-label="选择来源账号"><SelectValue placeholder={`选择${clientAccountLabel}`} /></SelectTrigger>
            <SelectContent>{workbuddyAccounts.map((account) => <SelectItem key={account.id} value={account.id} className="text-xs">{displayName(account)} · {variantLabel(accountVariant(account))}</SelectItem>)}</SelectContent>
          </Select>
          {workbuddyAccounts.length === 0 && <p className="text-xs text-muted-foreground">账号库里还没有{clientAccountLabel}。</p>}
          {hasWorkbuddyAiAccount && (
            <p className="text-xs text-muted-foreground">WorkBuddy 国际版暂不支持会话复制，国际版账号不会出现在候选中。</p>
          )}
        </div>
        <div className="min-w-0 space-y-1.5"><p className="text-xs font-medium">来源会话</p>
          {!sourceAccountId
            ? <p className={`flex items-center justify-center px-3 text-center text-sm text-muted-foreground ${LINKED_TREE_MIN_H}`}>先选择来源账号，再从会话树里勾选要复制的会话。</p>
            : sessionsLoading
              ? <div className={`flex items-center justify-center gap-2 text-sm text-muted-foreground ${LINKED_TREE_MIN_H}`}><Loader2 className="animate-spin" />正在读取会话…</div>
              : sessionsError
                ? <div role="alert" className={`flex flex-col items-center justify-center gap-2 px-3 text-center ${LINKED_TREE_MIN_H}`}><p className="text-sm text-danger">{sessionsError}</p><Button variant="outline" size="sm" onClick={() => { if (sourceAccount) void loadSessions(sourceAccount); }}>重试</Button></div>
                : sessions.length === 0
                  ? <p className={`flex items-center justify-center px-3 text-center text-sm text-muted-foreground ${LINKED_TREE_MIN_H}`}>{linkedSessionEmptySessionsHint({ client, dataRoot })}</p>
                  : <SessionTreeList
                    sessions={sessions}
                    selected={selected}
                    expanded={expanded}
                    onToggleSession={toggleSession}
                    onToggleGroup={toggleGroup}
                    onToggleExpanded={toggleExpanded}
                    className={`max-h-[min(22rem,45vh)] overflow-y-auto pr-1 ${LINKED_TREE_MIN_H}`}
                  />}
        </div>
        {auxBlocked && <div role="alert" className="rounded-md border border-danger/40 bg-danger/5 p-2.5 text-xs">
          <p className="font-medium text-danger">有 {auxBlocked.count} 个会话的用量记录没能写入</p>
          <p className="mt-1 text-muted-foreground">可以仍然复制，但副本不带用量与中断记录：{SESSION_USAGE_ATTRIBUTION}，<span className="font-medium text-foreground">之后不会自动补上</span>。</p>
          <Button variant="outline" size="sm" className="mt-2" onClick={() => void runWorkbuddyTargets(auxBlocked.retryTargetId ? [auxBlocked.retryTargetId] : targetAccountIds, { ignoreAux: true })} disabled={busy}>仍然复制（不带用量与中断记录）</Button>
        </div>}
        {targetResults.length > 0 && (
          <div className="min-w-0 space-y-1.5">
            <p className="text-xs font-medium">逐目标回执</p>
            <ul className="max-h-[min(10rem,28vh)] space-y-1.5 overflow-y-auto pr-1">
              {targetResults.map((result) => {
                const account = workbuddyAccounts.find((item) => item.id === result.targetAccountId);
                return (
                  <li key={result.targetAccountId} className="flex items-start gap-2 rounded-md border border-border/50 p-2 text-xs">
                    <Badge variant="secondary">{TARGET_RESULT_STATUS_LABEL[result.status]}</Badge>
                    <div className="min-w-0 flex-1">
                      <div className="truncate font-medium">{account ? displayName(account) : result.targetAccountId}</div>
                      <div className="text-muted-foreground">{targetResultSummary(result)}</div>
                      {result.errors.length > 0 ? (
                        <div className="text-danger">
                          {result.errors.map((item) => `${sessions.find((session) => session.id === item.id)?.title || item.id}：${item.error}`).join("；")}
                        </div>
                      ) : null}
                    </div>
                    {result.status === "failed" && (
                      <Button size="sm" variant="outline" disabled={busy} onClick={() => retryTarget(result.targetAccountId)}>重试</Button>
                    )}
                  </li>
                );
              })}
            </ul>
          </div>
        )}
        <div className="min-w-0 space-y-1.5">
          <div className="flex items-center justify-between gap-2">
            <p className="text-xs font-medium">目标账号</p>
            {multiTargetCapable && targetOptions.length > 0 && (
              <div className="flex items-center gap-2 text-[11px] text-muted-foreground">
                <button type="button" className="hover:text-foreground" disabled={busy || !sourceAccountId} onClick={() => setTargetAccountIds(selectAllTargets(targetOptions))}>全选</button>
                <button type="button" className="hover:text-foreground" disabled={busy || !sourceAccountId} onClick={() => setTargetAccountIds(invertTargets(targetOptions, targetAccountIds))}>反选</button>
                <button type="button" className="hover:text-foreground" disabled={busy || !sourceAccountId} onClick={() => setTargetAccountIds(clearTargets())}>清空</button>
                <span className="tabular-nums">已选 {targetAccountIds.length} 个</span>
              </div>
            )}
          </div>
          {targetOptions.length === 0 ? (
            /* 没有可用目标账号时选择器是禁用的，必须在这里说清原因（否则用户只看到灰掉的控件）。 */
            <p className="text-xs text-muted-foreground">{targetHint}</p>
          ) : (
            <ul className="max-h-[min(10rem,28vh)] space-y-1 overflow-y-auto pr-1">
              {targetOptions.map((account) => {
                const checked = targetAccountIds.includes(account.id);
                return (
                  <li key={account.id}>
                    <label className={`flex items-center gap-2 rounded-md py-1 text-xs ${busy || !sourceAccountId ? "opacity-60" : ""}`}>
                      <Checkbox
                        checked={checked}
                        disabled={busy || !sourceAccountId}
                        onCheckedChange={() => toggleTargetSelection(account.id)}
                        aria-label={`复制到 ${displayName(account)}`}
                      />
                      <span className="min-w-0 flex-1 truncate">{displayName(account)} · {variantLabel(accountVariant(account))}</span>
                    </label>
                  </li>
                );
              })}
            </ul>
          )}
          {!multiTargetCapable && sourceAccountId && targetOptions.length > 0 && (
            <p className="text-xs text-muted-foreground">该客户端每次只能复制到一个目标账号。</p>
          )}
        </div>
        {/* 复制 / 迁移预览（issue #59）：把"这次会复用还是新增""能不能迁移"摊在提交按钮之前。 */}
        {copyPreview && copyPreview.supported && copyPreview.items.length > 0 && (
          <div className="min-w-0 space-y-1.5">
            <p className="text-xs font-medium">这次会怎样</p>
            <p className="text-xs text-muted-foreground">{copyPlanSummary(copyPreview.summary)}</p>
            <ul className="max-h-[min(10rem,28vh)] space-y-1 overflow-y-auto pr-1">
              {copyPreview.items.map((item) => (
                <li key={item.id} className="flex min-w-0 items-start gap-2 text-xs">
                  <span className={COPY_PLAN_CLASS[item.plan]}>{COPY_PLAN_LABEL[item.plan]}</span>
                  <span className="min-w-0 flex-1">
                    <span className="block truncate font-medium">{item.title}</span>
                    <span className="block text-muted-foreground">{item.reason}</span>
                  </span>
                  {item.migration.allowed && (
                    <label className="flex shrink-0 items-center gap-1 text-xs">
                      <Checkbox
                        checked={migrateIds.has(item.id)}
                        disabled={busy || migrateLockedReason !== null}
                        onCheckedChange={() => toggleMigrate(item.id)}
                        aria-label={`迁移「${item.title}」到目标账号`}
                      />
                      <span>迁移</span>
                    </label>
                  )}
                </li>
              ))}
            </ul>
            {migrateLockedReason ? (
              <p className="text-xs text-warning">{migrateLockedReason}</p>
            ) : copyPreview.summary.migratable > 0 ? (
              <p className="text-xs text-warning">
                勾选「迁移」的会话会搬到目标账号：<span className="font-medium">迁移后原账号不再显示它</span>
                （不勾则照旧复制，两边各留一份）。
              </p>
            ) : null}
          </div>
        )}
        <div className="min-w-0 space-y-1.5"><p className="text-xs font-medium">附加内容</p>
          <label className="flex min-w-0 items-start gap-2 text-xs">
            <Checkbox
              className="mt-0.5"
              checked={copyMemory}
              disabled={busy || client !== "workbuddy" || !sourceAccountId || targetAccountIds.length === 0}
              onCheckedChange={(state) => setCopyMemory(state === true)}
              aria-label="同时复制工作记忆（MEMORY.md）"
            />
            <span className="min-w-0">
              <span className="font-medium">同时复制工作记忆（MEMORY.md）</span>
              <span className="mt-0.5 block text-muted-foreground">
                把来源账号积累的长期偏好搬到目标账号：<span className="font-medium text-foreground">只追加目标里没有的行，不覆盖目标已有内容</span>。默认不勾。
              </span>
            </span>
          </label>
        </div>
        {/* R6-08：用量归属是**静态说明**，不再给「连账本一起复制 / 不带用量」这类选项——
            后端复制路径已默认不搬 `session_usage`，让用户选只会造出与后端不一致的预期。 */}
        <div className="min-w-0 space-y-1.5">
          <p className="text-xs font-medium">用量与消耗</p>
          <SessionUsageAttributionNote />
        </div>
      </div>
      <DialogFooter className="shrink-0 sm:justify-between">
        <div className="min-w-0 space-y-0.5">
          <div className="text-sm font-medium">已选 {selected.size} 个会话</div>
          <div className="text-xs text-muted-foreground">{summarySub}{migrateHint && <span className="text-warning"> · {migrateHint}</span>}</div>
        </div>
        <div className="flex shrink-0 gap-2">
          <Button variant="outline" onClick={() => openChange(false)} disabled={busy}>取消</Button>
          <DemoAction><Button onClick={() => void copyAndLink()} disabled={busy || !sourceAccount || targetAccountIds.length === 0 || sourceAccount.id === targetAccountId || selected.size === 0}>{busy ? <Loader2 className="animate-spin" /> : <Link2 />}{busy ? "处理中…" : linkedCopyPrimaryLabel(migrateCount)}</Button></DemoAction>
        </div>
      </DialogFooter>
    </DialogContent>
    </Dialog>
    {/* 「跳过坏行」的二次确认：默认焦点在「取消」上，Esc / 点遮罩 / 关窗都等于取消，
        取消只清状态、不发任何请求（`retry` 闭包直接丢弃）。 */}
    <SkipDamagedLineDialog
      hint={dropConfirm?.hint ?? null}
      busy={busy}
      onCancel={() => setDropConfirm(null)}
      onConfirm={() => {
        const pending = dropConfirm;
        setDropConfirm(null);
        pending?.retry();
      }}
    />
    <LargeSessionConfirmDialog
      items={largeConfirm?.items ?? null}
      busy={busy}
      onCancel={() => setLargeConfirm(null)}
      onConfirm={() => {
        const pending = largeConfirm;
        setLargeConfirm(null);
        pending?.retry();
      }}
    />
  </>;
}

/**
 * 预览分类的中文标签与配色。
 *
 * 后端只下发稳定枚举（`reuse` / `expected_new` / `needs_review`），文案与配色由前端决定：
 * 「待核验」一律用告警色，避免用户把它读成"没问题"。
 */
const COPY_PLAN_LABEL: Record<SessionCopyPlan, string> = {
  reuse: "复用",
  expected_new: "新增",
  needs_review: "待核验",
};

const COPY_PLAN_CLASS: Record<SessionCopyPlan, string> = {
  reuse: "shrink-0 rounded border border-success-border bg-success-soft px-1.5 py-0.5 text-success-foreground",
  expected_new: "shrink-0 rounded border border-primary-border bg-primary-soft px-1.5 py-0.5 text-primary-soft-foreground",
  needs_review: "shrink-0 rounded border border-warning-border bg-warning-soft px-1.5 py-0.5 text-warning",
};

/**
 * 预览汇总的一句话摘要（页脚与预览区共用同一份口径）。
 *
 * 只列出非零项：三条全为 0 时返回空串，调用方据此不渲染这一行。
 */
export function copyPlanSummary(summary: SessionCopyPreview["summary"]): string {
  const total = summary.reuse + summary.expectedNew + summary.needsReview;
  if (total === 0) return "";
  const parts = [
    summary.reuse > 0 ? `复用 ${summary.reuse}` : "",
    summary.expectedNew > 0 ? `新增 ${summary.expectedNew}` : "",
    summary.needsReview > 0 ? `待核验 ${summary.needsReview}` : "",
  ].filter((part) => part !== "");
  return `共 ${total} 条：${parts.join(" · ")}`;
}

/**
 * 「共消耗」归属的静态说明（R6-08）：复制前就把口径说清，复制后用户看到副本的
 * 「共消耗」是 0 或偏少时才不会以为丢了数据。
 *
 * 单独导出是为了让单测能直接渲染这段文案（弹窗关闭状态下 `DialogContent` 不挂载，
 * 无法通过渲染整个弹窗来断言）。文案本体来自 `@/lib/session-usage-copy`。
 */
export function SessionUsageAttributionNote() {
  return <p className="text-xs text-muted-foreground">{SESSION_USAGE_ATTRIBUTION_DETAIL}</p>;
}
