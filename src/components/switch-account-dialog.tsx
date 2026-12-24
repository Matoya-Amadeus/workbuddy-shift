import { useEffect, useLayoutEffect, useMemo, useState } from "react";
import { CircleAlert, Loader2, TriangleAlert } from "lucide-react";
import { toast } from "sonner";

import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { DialogAutoHeight } from "@/components/ui/dialog-auto-height";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import {
  countLinkGroups,
  isDirectlySyncable,
  shouldPromptUnsynced,
  type SessionLinksMeta,
} from "@/components/session-link-shared";
import { SessionSyncSection } from "@/components/session-sync-section";
import { SwitchSyncSummary } from "@/components/switch-sync-summary";
import { SwitchUnsyncedGuard } from "@/components/switch-unsynced-guard";
import { CopyTab } from "@/components/switch-account-dialog/copy-tab";
import { LargeSessionConfirmDialog } from "@/components/switch-account-dialog/large-session-confirm-dialog";
import { needsConfirmOf } from "@/components/switch-account-dialog/large-session-confirm";
import { useLargeSessionConfirm } from "@/components/switch-account-dialog/use-large-session-confirm";
import { SwitchAccountPermissionAlert } from "@/components/switch-account-dialog/permission-alert";
import { notifySwitchResult } from "@/components/switch-account-dialog/result-notice";
import { SwitchProjectTab } from "@/components/switch-account-dialog/project-tab";
import { useSwitchProject, type SwitchProjectPlan } from "@/components/switch-account-dialog/project-selection";
import { TAB_TRIGGER_CLASS, tabCount } from "@/components/switch-account-tabs";
import * as api from "@/lib/api";
import { displayName } from "@/lib/account-display";
import { clientSwitchPrecheck, switchClientLoginAction } from "@/lib/renewal-switch-precheck";
import { toggleGroupSelection, toggleSessionSelection, toggleSetKey } from "@/lib/session-selection";
import { switchAccountSummary } from "@/lib/switch-account-summary";
import { isDefaultArchiveSyncEnabled } from "@/lib/sync-prefs";
import { useAuthPermissionGuard } from "@/hooks/use-auth-permission-guard";
import { useSwitchAccountProgress } from "@/hooks/use-switch-account-progress";
import { accountVariant, variantAppName } from "@/lib/variant";
import { useAccountsStore } from "@/stores/accounts";
import type {
  AccountMeta,
  AutomationTasksSummary,
  RenewalOwnershipReader,
  Session,
  SessionLinkPreviewGroup,
  SessionSyncSelection,
} from "@/lib/types";

interface Props {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** 目标账号 */
  account: AccountMeta | null;
  /** 续期所有权快照读取器：打开弹窗即预检「能否切到目标账号」，缺失时由执行闸门兜底。 */
  renewal?: RenewalOwnershipReader;
  /** 切换完成后刷新列表 */
  onDone?: () => void;
}

/** 切换账号弹窗：可勾选当前账号的会话复制到目标账号（路径 B）。 */
export function SwitchAccountDialog({ open, onOpenChange, account, renewal, onDone }: Props) {
  const [sessions, setSessions] = useState<Session[]>([]);
  const [loadingSessions, setLoadingSessions] = useState(false);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  /** 展开的节点：任务 / 空间 / 文件夹。默认全部收起。 */
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [busy, setBusy] = useState(false);
  const [loginPreparing, setLoginPreparing] = useState(false);
  const [error, setError] = useState("");
  const [currentUid, setCurrentUid] = useState<string | null>(null);
  /**
   * 当前登录账号启用中的「自动化」定时任务数（切号后会停止执行，客户端界面不提示）。
   * 读不到（未安装 / 老版本 / 无任务）时为 `null`，此时不渲染提示块。
   */
  const [automationTasks, setAutomationTasks] = useState<AutomationTasksSummary | null>(null);
  /** 勾选要同步的定时任务（ISS-05）：启用任务默认勾选，已暂停默认不勾；空集合 = 本次不同步任何任务。 */
  const [automationSelected, setAutomationSelected] = useState<Set<string>>(new Set());
  const [progress, setProgress] = useSwitchAccountProgress();
  /** 会话同步：勾选结果（默认值来自后端 defaultChecked）与预览组（结果反馈回显用）。 */
  const [syncSelections, setSyncSelections] = useState<SessionSyncSelection[]>([]);
  const [syncGroups, setSyncGroups] = useState<SessionLinkPreviewGroup[]>([]);
  /** 当前 tab：默认关联会话；不可用时回落到复制会话。 */
  const [tab, setTab] = useState<"links" | "copy" | "project">("links");
  /** 关联会话区块上报的状态：tab 徽标与常驻提示用。 */
  const [linksMeta, setLinksMeta] = useState<SessionLinksMeta | null>(null);
  /** 防遗忘拦截：本次弹窗内是否已确认过「不同步也切换」；只拦一次（ISS-11-B）。 */
  const [guardDismissed, setGuardDismissed] = useState(false);
  const [guardOpen, setGuardOpen] = useState(false);
  /**
   * 结构化失败（**数据驱动接入**）：只有后端真的给出 `failureKind` 时才渲染动作行，
   * 没有就整块不出现（不留空 div / 空 gap）。切号是本地文件操作、不经过 `http_request`，
   * 这条路径今天不会产生四档，所以这里不硬造按钮、也不改 switch 的宿主契约。
   * 文案仍走既有 `asError()` 口径（`needsPermission` 依赖它包含「无权限」）。
   */
  const [failure, setFailure] = useState<api.ApiFailure | null>(null);
  /**
   * 本次是否补齐新认领会话的归档（issue #61 方案 2）。
   *
   * 语义是「**本次**生效」：初值只由既有偏好决定预勾选状态，用户取消就本次不执行；
   * 偏好本身不被这里写回（那是设置页「切号时同步归档」的职责）。
   * 后端只对「获授权 + 确为本次新认领」的会话对生效，原本已关联的组不受影响。
   */
  const [archiveClaimed, setArchiveClaimed] = useState(false);
  // 大文件预检确认（ISS-04）：回执有待确认项时拦下，确认后带 confirm=true 重试。
  const large = useLargeSessionConfirm();

  const variant = accountVariant(account);
  const accountId = account?.id;
  const refreshRenewal = renewal?.refresh;
  // 逐客户端切号预检（只读，后端同源判定）：打开弹窗即禁用「确认切换」并显示准确原因，
  // 不再等点击后才在错误框里看到被拦；旧后端无该字段时 allowed=true，仍由执行闸门兜底。
  const switchPrecheck = clientSwitchPrecheck(
    accountId ? renewal?.map.get(accountId) : undefined,
    "workbuddy",
  );
  const loginAction = switchClientLoginAction("workbuddy");
  /**
   * 被拦时：先保存 WorkBuddy 当前账号的登录态快照，再退出当前登录并打开登录页，
   * 让用户用目标账号原生扫码登录一次（拿到独立授权，不碰 CodeBuddy IDE）。
   */
  async function openWorkbuddyForLogin() {
    if (!account) return;
    setLoginPreparing(true);
    setError("");
    try {
      const res = await api.prepareWorkbuddyLogin(account.id);
      toast.info(
        res.alreadyLoggedIn
          ? `WorkBuddy 已登录「${displayName(account)}」，已切换到前台。`
          : `已打开 WorkBuddy 登录页，请用「${displayName(account)}」扫码登录一次；${
              res.previousSnapshotSaved
                ? `原登录账号「${res.previousAccount || "已保存"}」的登录态已保存，可随时切回。`
                : "不会影响 CodeBuddy IDE 的登录状态。"
            }`,
      );
      onOpenChange(false);
    } catch (e) {
      setError(api.asError(e));
    } finally {
      setLoginPreparing(false);
    }
  }
  const accounts = useAccountsStore((store) => store.accounts);
  const [projectListVersion, setProjectListVersion] = useState(0);
  // 项目列表读「当前登录账号」；目标账号只用于预览/执行。两者不能混用。
  const sourceAccountId = useMemo(() => {
    if (!currentUid) return "";
    return accounts.find((item) => item.uid === currentUid && accountVariant(item) === variant)?.id ?? "";
  }, [accounts, currentUid, variant]);
  const switchProjects = useSwitchProject(sourceAccountId, open, projectListVersion);
  const [projectPlan, setProjectPlan] = useState<SwitchProjectPlan | null>(null);
  const [projectSelected, setProjectSelected] = useState(false);
  const [projectSelectionKey, setProjectSelectionKey] = useState(0);
  const ordinarySessions = useMemo(() => sessions.filter((session) => !session.projectId), [sessions]);
  const linksToSync = syncSelections.filter((selection) => !projectPlan?.syncGroupIds.has(selection.groupId));
  // 顶部摘要计数（ISS-11-A）：分档来自后端 verdict（由后端 versionStatus 判定得出），前端不另算状态。
  const linkCounts = countLinkGroups(syncGroups);
  const syncableCount = syncGroups.filter(isDirectlySyncable).length;
  const needsGuard = shouldPromptUnsynced(syncableCount, linksToSync.length);

  /** 确认入口：有可快进项却一项没勾时先拦一次；选择「仍然切换」后本次弹窗内不再打扰。 */
  function requestConfirm() {
    if (needsGuard && !guardDismissed) {
      setGuardOpen(true);
      return;
    }
    void doSwitch();
  }

  // 常驻错误提示里的权限引导：自检、跳系统设置与「无权限」自动轮询都在 hook 内。
  const { permCheck, setPermCheck, runPermissionCheck, openPermissionSettings } = useAuthPermissionGuard({
    open,
    error,
    variant,
    onError: setError,
  });

  // 立即打开弹框；首次绘制前重置旧内容，两个 tab 各自加载数据。
  useLayoutEffect(() => {
    if (!open || !accountId) return;
    let cancelled = false;
    setSelected(new Set());
    setExpanded(new Set());
    setPermCheck(null);
    setError("");
    setFailure(null);
    setSessions([]);
    setProjectPlan(null);
    setProjectSelected(false);
    setProjectSelectionKey((key) => key + 1);
    setProjectListVersion((version) => version + 1);
    setCurrentUid(null);
    setAutomationTasks(null);
    setAutomationSelected(new Set());
    setSyncSelections([]);
    setSyncGroups([]);
    setLinksMeta(null);
    setGuardDismissed(false);
    setGuardOpen(false);
    setTab("links");
    // 预勾选只看偏好；真正生效仍然取决于用户这一次有没有保留勾选。
    setArchiveClaimed(isDefaultArchiveSyncEnabled());
    setLoadingSessions(true);
    void api.listSessions(variant)
      .then((res) => {
        if (cancelled) return;
        setSessions(res.sessions);
        setCurrentUid(res.current);
      })
      .catch((e) => {
        if (!cancelled) setError(api.asError(e));
      })
      .finally(() => {
        if (!cancelled) setLoadingSessions(false);
      });
    // 关闭时只取消回写，保留内容到退出动画结束。
    return () => { cancelled = true; };
  }, [open, accountId, variant]);

  // 打开即重读所有权快照：预检结论必须反映最新状态（可能刚在客户端里登录或重登）。
  useEffect(() => {
    if (!open || !accountId) return;
    refreshRenewal?.();
  }, [open, accountId, refreshRenewal]);

  // 任务数只依赖「当前登录账号」：拿到 uid 后查一次，查不到就静默（不打扰切换）。
  useEffect(() => {
    if (!open || !currentUid) {
      setAutomationTasks(null);
      setAutomationSelected(new Set());
      return;
    }
    let cancelled = false;
    api
      .automationTasksSummary(currentUid)
      .then((summary) => {
        if (cancelled) return;
        // 只有暂停任务也要显示勾选列表（不能只看 count>0）。
        setAutomationTasks((summary.tasks?.length ?? 0) > 0 || summary.count > 0 ? summary : null);
        setAutomationSelected(
          new Set((summary.tasks ?? []).filter((task) => task.status === "ACTIVE").map((task) => task.id)),
        );
      })
      .catch(() => {
        if (!cancelled) {
          setAutomationTasks(null);
          setAutomationSelected(new Set());
        }
      });
    return () => { cancelled = true; };
  }, [open, currentUid]);

  function toggleSession(id: string) {
    setSelected((prev) => toggleSessionSelection(prev, id));
  }

  function toggleFolder(ids: string[]) {
    setSelected((prev) => toggleGroupSelection(prev, ids));
  }

  function toggleExpanded(key: string) {
    setExpanded((prev) => toggleSetKey(prev, key));
  }

  async function runSwitch(confirmLarge: boolean) {
    const requestedCopy = selected.size > 0;
    const requestedSync = linksToSync.length > 0;
    const requestedArchive = requestedCopy && archiveClaimed;
    const res = await api.switchAccount({
      accountId: account!.id,
      copySessionIds: requestedCopy ? [...selected] : undefined,
      // 勾选绑定预览凭据；执行前后端会重新校验，版本变化则跳过该项。
      syncSelections: requestedSync ? linksToSync : undefined,
      // 缺省不传 = 与改造前逐字等价（只认领、不归档）。
      archiveClaimed: requestedArchive ? true : undefined,
      // 大文件预检确认：确认框勾选后随重试请求传 true（ISS-04）。
      confirmLargeSessions: confirmLarge,
      // 勾选的定时任务（ISS-05）：开启同步且后端返回了任务清单时始终传（空数组也传）。
      automationTaskIds:
        automationTasks?.enabled && automationTasks.tasks ? [...automationSelected] : undefined,
    });
    const items = [...needsConfirmOf(res.sessionCopy), ...needsConfirmOf(res.sessionSync)];
    // 有待确认项：拦下并备好「带 confirm=true 重试」的闭包，等用户在确认框决定。
    if (large.inspect(items, () => void runSwitch(true))) return;
    // 结果提示按复制 / 同步 / 恢复 / 临时备份的顺序逐项提示（与原实现一致）。
    notifySwitchResult({ result: res, account: account!, sessions, syncGroups, requestedCopy, requestedSync });
    onOpenChange(false);
    onDone?.();
  }

  async function doSwitch() {
    if (!account || (projectSelected && !projectPlan) || !switchPrecheck.allowed) return;
    setBusy(true);
    setProgress("正在切换账号…");
    setError("");
    setFailure(null);
    /** 项目同步已成功时，后续切号失败要把「项目已落地」说清楚，避免用户以为整次操作都没生效。 */
    let projectApplied = false;
    try {
      if (projectPlan) {
        setProgress("正在同步项目…");
        const succeeded: string[] = [];
        const failed: { name: string; error: string }[] = [];
        for (const item of projectPlan.items) {
          try {
            const result = await api.applyWorkBuddyProject(item.request, account.id);
            succeeded.push(result.projectName || item.projectName);
          } catch (e) {
            failed.push({ name: item.projectName, error: api.asError(e) });
          }
        }
        if (failed.length > 0) {
          const okCount = succeeded.length;
          throw new Error(
            `项目批量同步未完成：${failed.map((f) => `${f.name}：${f.error}`).join("；")}${okCount ? `（已成功 ${okCount} 个）` : ""}；本次未切换账号。`,
          );
        }
        toast.success(`已批量同步 ${succeeded.length} 个项目`);
        projectApplied = true;
        setProjectSelected(false);
        setProjectPlan(null);
        setProjectSelectionKey((key) => key + 1);
      }
      await runSwitch(false);
    } catch (e) {
      setProjectPlan(null);
      // 文案口径逐字不变（`asError` 读 `message`），额外留一份结构给动作行。
      const message = api.asError(e);
      setError(projectApplied ? `项目已同步到目标账号，但切换失败：${message}` : message);
      setFailure(api.asFailure(e));
    } finally {
      setBusy(false);
      setProgress("");
    }
  }


  const copyCount = selected.size;
  const syncCount = linksToSync.length;
  /** 覆盖项数量：底部摘要据此提示风险。 */
  const overwriteCount = linksToSync.filter((item) => item.mode === "overwrite").length;
  const linksAvailable = linksMeta?.available ?? true;
  const { main: summaryMain, sub: summarySub } = switchAccountSummary({
    copyCount,
    syncCount,
    overwriteCount,
  });
  const needsPermission = error.includes("无权限");
  const sessionsEmpty = !loadingSessions && ordinarySessions.length === 0;
  const copyHint = loadingSessions
    ? "正在加载会话…"
    : error && sessionsEmpty
      ? "无法加载会话列表，暂不能复制"
      : sessionsEmpty
        ? currentUid
          ? "当前账号暂无普通会话"
          : "未检测到当前登录账号，无法列出会话"
        : "把当前账号勾选的会话复制给目标账号（复制后归属目标账号）；已经复制过并建立关联的不会重复复制，也不会把后续新内容带过去——要同步后续新聊天请用「关联会话」里的同步";

  // 关联 tab 不可用（国际版能力判定不通过）时回落到复制会话，避免停在空 tab。
  useEffect(() => {
    if (!linksAvailable && tab === "links") setTab("copy");
  }, [linksAvailable, tab]);

  // 「复制会话」tab 内容：勾选即意图，提交结果由底部摘要兜底确认。
  const copyTabContent = (
    <CopyTab
      loading={loadingSessions}
      sessions={ordinarySessions}
      empty={sessionsEmpty}
      hint={copyHint}
      currentUid={currentUid}
      selected={selected}
      expanded={expanded}
      busy={busy}
      archiveClaimed={archiveClaimed}
      onToggleSession={toggleSession}
      onToggleGroup={toggleFolder}
      onToggleExpanded={toggleExpanded}
      onArchiveChange={setArchiveClaimed}
    />
  );

  const projectTabContent = (
    <SwitchProjectTab
      targetAccountId={accountId ?? ""}
      sourceAccountId={sourceAccountId}
      currentUid={currentUid}
      busy={busy}
      loadingSessions={loadingSessions}
      loading={switchProjects.loading}
      error={switchProjects.error}
      data={switchProjects.data}
      selectionKey={projectSelectionKey}
      onRefresh={() => {
        setProjectPlan(null);
        setProjectSelected(false);
        setProjectSelectionKey((key) => key + 1);
        setProjectListVersion((version) => version + 1);
      }}
      onChange={(plan, selected) => {
        setProjectPlan(plan);
        setProjectSelected(selected);
      }}
    />
  );

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        showCloseButton={!busy}
        className="flex max-h-[min(90vh,calc(100vh-2rem))] min-w-0 flex-col gap-0 overflow-hidden p-0"
      >
        <DialogAutoHeight>
        <div className="flex max-h-[calc(min(90vh,100vh-2rem)-2px)] min-w-0 flex-col gap-4 p-6">
        <DialogHeader className="shrink-0">
          <DialogTitle>切换到「{account ? displayName(account) : "该账号"}」</DialogTitle>
          <DialogDescription>切换时将重启 {variantAppName(accountVariant(account))}。</DialogDescription>
        </DialogHeader>

        {busy && (
          <div className="absolute inset-0 z-50 flex flex-col items-center justify-center gap-3 rounded-lg bg-background/85 backdrop-blur-sm">
            <Loader2 className="size-8 animate-spin text-primary" />
            <p className="text-sm font-medium">{progress || "正在切换账号…"}</p>
            <p className="max-w-xs text-center text-xs text-muted-foreground">
              正在处理中，请勿关闭窗口
            </p>
          </div>
        )}

        {/* min-h-0：矮窗口下压缩本区而不是裁切页脚。列表按自身 max-h 滚动；矮窗口或权限大卡时 tab 内容区可滚，避免裁切。仅当常驻提示超过剩余空间时本层滚动。 */}
        <div className="flex min-h-0 flex-col gap-3 overflow-x-hidden overflow-y-auto">
          {/* 自动化定时任务：切号后源账号的任务不再执行，必须先告诉用户（只读提示，不写库）。 */}
          {automationTasks && (
            <Alert variant="warning" className="min-w-0 shrink-0">
              <TriangleAlert />
              <AlertTitle>
                {automationTasks.enabled
                  ? `将复制 ${automationTasks.count} 个定时任务到目标账号`
                  : `当前账号有 ${automationTasks.count} 个启用的定时任务`}
              </AlertTitle>
              <AlertDescription className="min-w-0 break-all">
                {automationTasks.enabled
                  ? "原任务会改为暂停（不删除）；含技能 / 连接器 / 空间引用的任务只提示、不复制，且需要勾选重启。"
                  : "切号后这些任务会停止执行，客户端不会提示。可在「设置 → 切号时同步定时任务」开启自动搬运。"}
                <span className="mt-1 block text-xs text-muted-foreground">
                  {automationTasks.names.join("、")}
                  {automationTasks.count > automationTasks.names.length
                    ? ` 等 ${automationTasks.count} 个`
                    : ""}
                </span>
                {automationTasks.enabled && (automationTasks.tasks?.length ?? 0) > 0 && (
                  <div className="mt-2 space-y-1">
                    <div className="max-h-40 space-y-1 overflow-y-auto rounded-md border border-border/60 p-2">
                      {automationTasks.tasks!.map((task) => (
                        <label key={task.id} className="flex cursor-pointer items-center gap-2 text-sm">
                          <input
                            type="checkbox"
                            checked={automationSelected.has(task.id)}
                            disabled={busy}
                            onChange={() =>
                              setAutomationSelected((prev) => toggleSetKey(prev, task.id))
                            }
                          />
                          <span className="min-w-0 break-all">
                            {task.name}（{task.status === "ACTIVE" ? "启用" : "已暂停"}）
                          </span>
                        </label>
                      ))}
                    </div>
                    <div className="text-xs text-muted-foreground">
                      取消勾选的任务本次不处理；暂停任务也可勾选
                    </div>
                  </div>
                )}
              </AlertDescription>
            </Alert>
          )}
          {/* 切号预检：打开即告知不可切的原因并禁用确认按钮（不再等点击后红框）。 */}
          {!switchPrecheck.allowed && (
            <Alert variant="warning" className="min-w-0 shrink-0">
              <TriangleAlert />
              <AlertTitle>暂时无法切换到「{account ? displayName(account) : "该账号"}」</AlertTitle>
              <AlertDescription className="min-w-0 break-all">
                {switchPrecheck.message || "当前状态不允许切到该客户端账号，请按提示处理后重试。"}
                {account && (
                  <div className="mt-3 space-y-1">
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      disabled={loginPreparing}
                      onClick={() => void openWorkbuddyForLogin()}
                    >
                      {loginPreparing ? "正在打开登录页…" : loginAction.label}
                    </Button>
                    <div className="text-xs text-muted-foreground">
                      会先保存当前 WorkBuddy 登录态再进入登录页；已登录的 CodeBuddy IDE 不受影响。
                    </div>
                  </div>
                )}
              </AlertDescription>
            </Alert>
          )}
          {/* 常驻提示区：切换错误 / 权限 / 关联检查失败不随 tab 切换隐藏。 */}
          <SwitchAccountPermissionAlert
            error={error}
            needsPermission={needsPermission}
            permCheck={permCheck}
            failure={failure}
            onOpenPermissionSettings={openPermissionSettings}
            onRunPermissionCheck={runPermissionCheck}
          />
          {linksMeta?.error && (
            <Alert variant="destructive" className="min-w-0 shrink-0">
              <CircleAlert />
              <AlertTitle>无法检查会话</AlertTitle>
              <AlertDescription className="min-w-0 break-all">{linksMeta.error}</AlertDescription>
            </Alert>
          )}
          {linksMeta?.storeStatus === "unavailable" && (
            <Alert variant="warning" className="min-w-0 shrink-0">
              <CircleAlert />
              <AlertTitle>同步记录不可用</AlertTitle>
              <AlertDescription className="min-w-0 break-all">
                {`${linksMeta.storeError || "原因未知"}；本次不会同步任何会话，请处理后重试。`}
              </AlertDescription>
            </Alert>
          )}

          {/* 顶部常驻摘要（ISS-11-A）：落后 / 分歧计数直接取预览结果，不新增接口。 */}
          {linksAvailable && linksMeta && !linksMeta.error && linksMeta.storeStatus !== "unavailable" && (
            <SwitchSyncSummary counts={linkCounts} droppedRemembered={linksMeta.droppedRemembered} />
          )}

          <Tabs
            value={tab}
            onValueChange={(value) => setTab(value as "links" | "copy" | "project")}
            className="flex min-h-0 flex-col gap-3 overflow-hidden"
          >
            <TabsList className="h-auto w-full shrink-0 justify-start gap-5 rounded-none border-b border-border bg-transparent p-0">
              {linksAvailable && (
                <TabsTrigger value="links" className={TAB_TRIGGER_CLASS}>
                  关联会话
                  {tabCount(linksMeta?.groupCount ?? 0)}
                </TabsTrigger>
              )}
              <TabsTrigger value="copy" className={TAB_TRIGGER_CLASS}>
                复制会话
                {tabCount(copyCount)}
              </TabsTrigger>
              <TabsTrigger value="project" className={TAB_TRIGGER_CLASS}>
                项目复制/同步
                {tabCount(switchProjects.data?.projects.length ?? 0)}
              </TabsTrigger>
            </TabsList>
            {/* forceMount：切换 tab 不得卸载其他内容，否则会重置关联、复制或项目预览选择。 */}
            {linksAvailable && (
              <TabsContent
                value="links"
                forceMount
                className="min-h-0 overflow-y-auto data-[state=inactive]:hidden data-[state=active]:animate-in data-[state=active]:fade-in-0 data-[state=active]:duration-150"
              >
                <SessionSyncSection
                  open={open}
                  account={account}
                  disabled={busy}
                  // WorkBuddy 侧默认勾选叠加「自动同步归档」偏好（#165 方案 3）。
                  autoArchiveDefault
                  onChange={(state) => {
                    setSyncSelections(state.selections);
                    setSyncGroups(state.groups);
                  }}
                  onMetaChange={setLinksMeta}
                />
              </TabsContent>
            )}
            <TabsContent
              value="copy"
              forceMount
              className="min-h-0 space-y-2 overflow-y-auto data-[state=inactive]:hidden data-[state=active]:animate-in data-[state=active]:fade-in-0 data-[state=active]:duration-150"
            >
              {copyTabContent}
            </TabsContent>
            <TabsContent
              value="project"
              forceMount
              className="min-h-0 overflow-y-auto data-[state=inactive]:hidden data-[state=active]:animate-in data-[state=active]:fade-in-0 data-[state=active]:duration-150"
            >
              {projectTabContent}
            </TabsContent>
          </Tabs>
        </div>

        <DialogFooter className="shrink-0 sm:justify-between">
          <div className="min-w-0 space-y-0.5">
            <div className="text-sm font-medium">
              {projectPlan
                ? projectPlan.items.length === 1
                  ? `项目「${projectPlan.items[0].projectName}」随本次切换处理`
                  : `${projectPlan.items.length} 个项目随本次切换处理（${projectPlan.items.slice(0, 3).map((item) => item.projectName).join("、")}${projectPlan.items.length > 3 ? " 等" : ""}）`
                : summaryMain}
            </div>
            {projectPlan && (copyCount > 0 || syncCount > 0) && <div className="text-xs text-muted-foreground">{summaryMain}</div>}
            {summarySub && <div className="text-xs text-muted-foreground">{summarySub}</div>}
            {projectSelected && !projectPlan && (
              <div className="text-xs text-warning">项目已选择，请先在「项目复制/同步」里点「预览项目」</div>
            )}
          </div>
          <div className="flex shrink-0 gap-2">
            <Button variant="outline" onClick={() => onOpenChange(false)} disabled={busy}>
              取消
            </Button>
            <Button
              onClick={requestConfirm}
              disabled={busy || !switchPrecheck.allowed || (projectSelected && !projectPlan)}
            >
              {busy ? "切换中…" : "确认切换"}
            </Button>
          </div>
        </DialogFooter>

        {/* 防遗忘拦截（ISS-11-B）：有可快进项却一项没勾时先确认一次；同一次弹窗内只拦一次。 */}
        <SwitchUnsyncedGuard
          open={guardOpen}
          count={syncableCount}
          onProceed={() => {
            setGuardDismissed(true);
            setGuardOpen(false);
            void doSwitch();
          }}
          onBack={() => setGuardOpen(false)}
        />
        </div>
        </DialogAutoHeight>
      </DialogContent>

      <LargeSessionConfirmDialog
        items={large.blocked?.items ?? null}
        busy={busy}
        onCancel={large.cancel}
        onConfirm={large.confirm}
      />
    </Dialog>
  );
}
