import { useState } from "react";
import { toast } from "sonner";

import * as api from "@/lib/api";
import { notifyFailure } from "@/lib/failure-notice";
import { needsConfirmOf } from "@/components/switch-account-dialog/large-session-confirm";
import { useLargeSessionConfirm } from "@/components/switch-account-dialog/use-large-session-confirm";
import type {
  NeedsConfirmItem,
  SessionGroupClient,
  SessionGroupMemberDetail,
  SessionGroupPruneReport,
  SessionGroupSummary,
  SessionSyncMode,
  WbVariant,
} from "@/lib/types";

// 同步结果的提示文案在 `../notify`（纯函数 + 单测）：这里只负责在动作结束后发一次。
import { emitSyncToasts } from "../notify";
import type { SyncToastReport } from "../notify";
import { runBatchDelete } from "../batch-delete";
import { attemptPrune, pruneFailureDescription, runPrune } from "../prune";
import { restartPrecheckClient } from "../restart";
import { remainingBranchesAfterUnify, remainingBranchesToast } from "../unify-scope";
import { selectSyncAllCandidates } from "../sync-all";
import type { SyncAllCandidateGroup, SyncAllCandidates } from "../sync-all";
import type { SessionDetailController } from "./use-session-detail";

export interface SessionActionsController {
  actionBusy: boolean;
  restartPrompt: { actionLabel: string; run: () => Promise<void> } | null;
  setRestartPrompt: (prompt: { actionLabel: string; run: () => Promise<void> } | null) => void;
  deleteTarget: SessionGroupSummary | null;
  setDeleteTarget: (target: SessionGroupSummary | null) => void;
  /** 批量删除的待确认目标（选中组的 id）：非空即打开「删除所选」二次确认框。 */
  deleteBatchTarget: string[] | null;
  setDeleteBatchTarget: (target: string[] | null) => void;
  /** dry-run 统计结果：非空即打开「清理失效关联组」二次确认框。 */
  pruneTarget: SessionGroupPruneReport | null;
  setPruneTarget: (target: SessionGroupPruneReport | null) => void;
  /** 跨组批量同步的候选：非空即打开确认框（`null` = 未在确认）。 */
  syncAllTarget: SyncAllCandidates | null;
  setSyncAllTarget: (target: SyncAllCandidates | null) => void;
  /** 大文件预检待确认项（ISS-04）：非空即打开五要素确认框，确认后带 `confirmLargeSessions` 重跑。 */
  largeConfirmItems: NeedsConfirmItem[] | null;
  confirmLargeSessions: () => void;
  cancelLargeSessions: () => void;
  prepareUnify: (source: SessionGroupMemberDetail) => Promise<void>;
  confirmUnify: () => Promise<void>;
  syncSafeBatch: () => Promise<void>;
  requestSyncAll: (groups: readonly SyncAllCandidateGroup[]) => void;
  confirmSyncAll: () => Promise<void>;
  addMember: () => Promise<void>;
  confirmRestart: () => Promise<void>;
  unlinkMember: (member: SessionGroupMemberDetail) => Promise<void>;
  deleteGroup: () => Promise<void>;
  /** 打开批量删除确认框（选中 0 个时只提示，不弹「0 个组」的空框）。 */
  requestDeleteGroups: (groupIds: readonly string[]) => void;
  confirmDeleteGroups: () => Promise<void>;
  requestPrune: () => Promise<void>;
  confirmPrune: () => Promise<void>;
}

interface Options {
  client: SessionGroupClient;
  scope: WbVariant | undefined;
  /**
   * 清理被阻塞的原因（列表载荷的 `pruneBlocked`，`null` = 可清理）。
   *
   * 入口按钮已经据此禁用，这里再拦一次是为了「按钮还没重渲染就被点到」的竞态：
   * 后端一定会整次拒绝，先请求只会做一次无用的 dry-run 并制造一条误导性的失败提示。
   */
  pruneBlocked?: string | null;
  selectedGroupId: string | null;
  setSelectedGroupId: (id: string | null) => void;
  closeDetail: () => void;
  detail: SessionDetailController;
  reloadGroups: () => Promise<void>;
  /** 乐观更新：批量删除成功后先把这些组从本地列表里摘掉（`useSessionGroups`）。 */
  removeGroups: (groupIds: readonly string[]) => void;
  /** 批量删除成功后清空页面上的选中态（并退出选择模式）。 */
  clearSelection: () => void;
}

/**
 * 关联会话的写操作：统一、批量同步、添加副本、取消关联与删除整组。
 *
 * 每个动作都先做上下文/预览方案校验，再调用 API，成功后在动作内部刷新列表与详情；
 * 失败统一 toast，避免把原始错误抛到页面层。
 */
export function useSessionActions({
  client,
  scope,
  pruneBlocked,
  selectedGroupId,
  setSelectedGroupId,
  closeDetail,
  detail,
  reloadGroups,
  removeGroups,
  clearSelection,
}: Options): SessionActionsController {
  const [actionBusy, setActionBusy] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<SessionGroupSummary | null>(null);
  /** 批量删除的待确认 id 列表（确认框打开时非空）。 */
  const [deleteBatchTarget, setDeleteBatchTarget] = useState<string[] | null>(null);
  const [pruneTarget, setPruneTarget] = useState<SessionGroupPruneReport | null>(null);
  /** 跨组批量同步的候选（确认框打开时非空）。 */
  const [syncAllTarget, setSyncAllTarget] = useState<SyncAllCandidates | null>(null);
  /** 插件侧「宿主运行中」的确认框：确认后执行 run（带 restart），取消则丢弃。 */
  const [restartPrompt, setRestartPrompt] = useState<{ actionLabel: string; run: () => Promise<void> } | null>(null);
  /** 大文件预检确认状态机（ISS-04）：待确认项 + 「带 confirmLargeSessions 重跑」的闭包。 */
  const large = useLargeSessionConfirm();

  /**
   * 预检：本次写入是否需要「关闭并重开」宿主。
   *
   * 两个插件型客户端各有自己的判定入口（不能共用一条）：VS Code 只在「目标账号含当前登录账号」
   * 时需要关闭；JetBrains 只要还有装了插件且在运行的实例就必须关闭（IDEA / PyCharm 共用数据目录）。
   * 探测失败按「不需要」处理：后端在各写入口仍有实时判定兜底，不会误关编辑器。
   */
  async function needsEditorRestart(targetAccountIds: string[]): Promise<boolean> {
    const kind = restartPrecheckClient(client);
    if (!kind) return false;
    try {
      if (kind === "jetbrains") {
        return (await api.jetbrainsRestartPrecheck(targetAccountIds)).required === true;
      }
      return (await api.vscodeRestartPrecheck(targetAccountIds)).required === true;
    } catch {
      return false;
    }
  }

  async function prepareUnify(source: SessionGroupMemberDetail) {
    await detail.prepareUnify(source, actionBusy);
  }

  async function confirmUnify() {
    const plan = detail.unifyPlan;
    const currentDetail = detail.detail;
    if (!plan || !currentDetail || plan.client !== client || plan.groupId !== currentDetail.groupId || actionBusy) return;
    const actions = plan.targets.flatMap((target) => {
      const preview = target.preview;
      if (!preview || preview.verdict === "identical") return [];
      const mode: SessionSyncMode | undefined = ["fastForward", "overwrite", "unifyOverwrite"].find(
        (candidate) => preview.availableModes.includes(candidate as SessionSyncMode),
      ) as SessionSyncMode | undefined;
      return mode && preview.previewToken && preview.client === client && preview.groupId === plan.groupId
        && preview.sourceMemberId === plan.sourceMemberId && preview.targetMemberId === target.memberId
        ? [{ target, preview, mode }] : [];
    });
    if (plan.targets.some((target) => target.error || !target.preview
      || target.preview.client !== client || target.preview.groupId !== plan.groupId
      || target.preview.sourceMemberId !== plan.sourceMemberId || target.preview.targetMemberId !== target.memberId
      || (target.preview.verdict !== "identical" && !actions.some((action) => action.target.memberId === target.memberId)))) return;
    detail.setUnifyPlan(null);
    setActionBusy(true);
    try {
      if ((client === "workbuddy" || client === "vscodeExt" || client === "jetbrains") && actions.length > 0) {
        // 插件侧：按客户端各自的预检决定是否需要关闭/重开（统一确认框已提前告知）。
        const targetAccountIds = actions
          .map(({ target }) => currentDetail.members.find((member) => member.memberId === target.memberId)?.accountId)
          .filter((id): id is string => Boolean(id));
        const restart = client !== "workbuddy" && (await needsEditorRestart(targetAccountIds));
        const report = await api.syncSessionGroupUnify({
          client, groupId: plan.groupId, sourceMemberId: plan.sourceMemberId,
          targets: actions.map(({ target, preview, mode }) => ({ targetMemberId: target.memberId, previewToken: preview.previewToken!, mode })),
          ...(restart ? { restart: true } : {}),
        });
        emitSyncToasts(report);
      } else {
        // 逐目标串行调用，把结果汇总成与单组报告同形的一份（`SyncToastReport` 是它的公共子集）。
        const combined: Required<Pick<SyncToastReport, "synced" | "skipped" | "errors" | "needsRecovery" | "needsConfirm">> = { synced: [], skipped: [], errors: [], needsRecovery: false, needsConfirm: [] };
        for (const { target, preview, mode } of actions) {
          try {
            const report = await api.syncSessionGroupPair({
              client, groupId: plan.groupId, sourceMemberId: plan.sourceMemberId, targetMemberId: target.memberId,
              previewToken: preview.previewToken!, mode, variantScope: scope,
            });
            combined.synced.push(...report.synced);
            combined.skipped.push(...report.skipped);
            combined.errors.push(...report.errors);
            combined.needsConfirm.push(...(report.needsConfirm ?? []));
            combined.needsRecovery ||= Boolean(report.needsRecovery);
            if (report.needsRecovery) break;
          } catch (error) {
            combined.errors.push({ error: `${target.accountName}：${api.asError(error)}` });
            break;
          }
        }
        emitSyncToasts(combined);
      }
      // 统一是**有方向的覆盖**：判不出先后 / 暂时不可写的副本不会被改动。动作结束后
      // 用刷新后的详情再算一次「还剩哪些独立分支」，把它们如实说出来（issue #75 / T09）——
      // 否则用户看到一部分账号一致、另一部分仍有独有记录，无法判断是没做完还是本就不该动。
      const next = await detail.reloadSelectedGroup();
      const remaining = next ? remainingBranchesAfterUnify(next, plan.sourceMemberId) : [];
      const remainingCopy = remainingBranchesToast(remaining);
      if (remainingCopy) toast.info(remainingCopy);
    } catch (error) {
      toast.error("统一会话内容失败", { description: api.asError(error) });
    } finally {
      setActionBusy(false);
    }
  }
  async function syncSafeBatch() {
    const currentDetail = detail.detail;
    if (!currentDetail?.safeSourceMemberId || actionBusy) return;
    // 插件侧：写入目标含当前登录账号时才会被运行中的 VS Code 覆盖，先确认「关闭并重开」再执行。
    const targetAccountIds = (currentDetail.members ?? [])
      .filter((member) => member.linkState === "active" && member.versionStatus === "behind")
      .map((member) => member.accountId)
      .filter((id): id is string => Boolean(id));
    if (await needsEditorRestart(targetAccountIds)) {
      setRestartPrompt({ actionLabel: "关闭并同步", run: () => runSafeBatch(true) });
      return;
    }
    await runSafeBatch(false);
  }

  async function runSafeBatch(restart: boolean, confirmLarge = false) {
    const currentDetail = detail.detail;
    if (!currentDetail?.safeSourceMemberId || actionBusy) return;
    setActionBusy(true);
    try {
      const report = await api.syncSessionGroupSafeBatch(
        client,
        currentDetail.groupId,
        scope,
        restart,
        confirmLarge,
      );
      // 大文件预检待确认（ISS-04/#111）：拦下并备好「带 confirmLargeSessions=true 重跑」的闭包；
      // 用户确认才发第二次请求，取消不发请求、不写任何内容。
      if (large.inspect(needsConfirmOf(report), () => void runSafeBatch(restart, true))) {
        return;
      }
      emitSyncToasts(report);
    } catch (error) {
      notifyFailure("批量同步失败", error);
    } finally {
      // 失败/待确认也刷新一次详情：服务端重新计算后目标可能已不在落后集合，停留在旧快照会让
      // 用户再点一次（#111 候选 2）。刷新失败不掩盖主错误、不弹两次错。
      try {
        await detail.reloadSelectedGroup();
      } catch {
        // 详情刷新失败由下一次打开详情自然重试
      }
      setActionBusy(false);
    }
  }

  /**
   * 打开「跨组安全批量同步」确认框。
   *
   * 只把 `behind` 组放进候选（纯逻辑在 `../sync-all`）：没有候选时直接提示，不弹一个
   * 「0 个组」的确认框 —— 那只会让用户以为按钮坏了。
   *
   * 「无法判定先后」的组同样不在候选里，但提示必须把它们数出来：否则用户只知道「没有需要
   * 同步的组」，不知道有几个组其实是**判不了**（issue #62），也就不会去打开它确认。
   */
  function requestSyncAll(groups: readonly SyncAllCandidateGroup[]) {
    if (actionBusy) return;
    const candidates = selectSyncAllCandidates(groups);
    if (candidates.groupCount === 0) {
      toast.info("没有需要同步的会话组", {
        description:
          candidates.unverifiableGroupCount > 0
            ? `有 ${candidates.unverifiableGroupCount} 个组无法判定先后（副本缺少可验证的配对基线或正文读不出），请打开这些组人工确认；其余关联组都已是最新。`
            : "当前客户端的关联组都已是最新，或存在分歧需要打开该组手动选择保留哪一份。",
      });
      return;
    }
    setSyncAllTarget(candidates);
  }

  /**
   * 确认跨组批量同步：插件侧带 `restart`（确认框已告知会关闭并重开），其余客户端不带。
   *
   * 后端逐组重算来源并复核、只做安全快进，编辑器生命周期全程只关 / 开一次；这里只负责把
   * 结果讲清楚（成功、跳过原因、失败与待恢复）并刷新列表与已打开的详情。
   */
  async function runSyncAll(target: SyncAllCandidates, confirmLarge: boolean) {
    setActionBusy(true);
    try {
      const restart = client === "vscodeExt" || client === "jetbrains";
      const report = await api.syncAllSessionGroupsSafe(
        client,
        target.groupIds,
        scope,
        restart,
        confirmLarge,
      );
      if (large.inspect(needsConfirmOf(report), () => void runSyncAll(target, true))) {
        // 待确认时先收起跨组确认框，避免两层模态框重叠；确认后直接用捕获的 target 重跑。
        setSyncAllTarget(null);
        return;
      }
      emitSyncToasts(report);
      setSyncAllTarget(null);
      await reloadGroups();
      if (detail.detail) await detail.reloadSelectedGroup();
    } catch (error) {
      // 失败时保留确认框，方便直接重试（后端在失败路径上不写入半条记录）。
      notifyFailure("跨组同步失败", error);
    } finally {
      setActionBusy(false);
    }
  }

  async function confirmSyncAll() {
    const target = syncAllTarget;
    if (!target || actionBusy) return;
    await runSyncAll(target, false);
  }

  async function addMember() {
    const currentDetail = detail.detail;
    if (!currentDetail || !detail.sourceMemberId || !detail.addTargetId || actionBusy) return;
    if (await needsEditorRestart([detail.addTargetId])) {
      setRestartPrompt({ actionLabel: "关闭并复制", run: () => runAddMember(true) });
      return;
    }
    await runAddMember(false);
  }

  async function runAddMember(restart: boolean) {
    const currentDetail = detail.detail;
    if (!currentDetail || !detail.sourceMemberId || !detail.addTargetId || actionBusy) return;
    setActionBusy(true);
    try {
      const report = await api.addSessionGroupMember({
        client,
        groupId: currentDetail.groupId,
        sourceMemberId: detail.sourceMemberId,
        targetAccountId: detail.addTargetId,
        variantScope: scope,
        restart,
      });
      if (report.status === "linked") toast.success("已复制并添加到关联组", report.restartedEditor ? { description: "已重新打开 VS Code" } : undefined);
      else if (report.status === "alreadyLinked") toast.info("该账号已在关联组中");
      else if (report.status === "copiedUnlinked") toast.warning("会话已复制，但没有建立关联", { description: JSON.stringify(report.linkErrors ?? []) });
      else toast.error("添加关联账号失败");
      if (report.editorError) toast.warning("VS Code 未能自动重新打开", { description: report.editorError });
      await detail.reloadSelectedGroup();
    } catch (error) {
      toast.error("添加关联账号失败", { description: api.asError(error) });
    } finally {
      setActionBusy(false);
    }
  }

  /** 确认框「关闭并继续」：执行动作，结束后关闭确认框（失败由动作内部 toast）。 */
  async function confirmRestart() {
    const prompt = restartPrompt;
    if (!prompt || actionBusy) return;
    try {
      await prompt.run();
    } finally {
      setRestartPrompt(null);
    }
  }

  async function unlinkMember(member: SessionGroupMemberDetail) {
    if (actionBusy) {
      const error = new Error("请等待当前操作完成");
      toast.error("取消关联失败", { description: error.message });
      throw error;
    }
    const currentDetail = detail.detail;
    if (!currentDetail || currentDetail.client !== client || currentDetail.groupId !== selectedGroupId) {
      const error = new Error("会话组已变化，请刷新后重试");
      toast.error("取消关联失败", { description: error.message });
      throw error;
    }
    const groupId = currentDetail.groupId;
    setActionBusy(true);
    try {
      const report = await api.unlinkSessionGroupMember({
        client,
        groupId,
        memberId: member.memberId,
        variantScope: scope,
      });
      if (report.status === "groupRemoved") {
        toast.success("已取消关联，该会话组已无成员，已删除");
        // 组已删除，再拉详情只会得到「不存在」。关掉弹窗并只刷新列表。
        closeDetail();
        setSelectedGroupId(null);
        await reloadGroups();
      } else {
        toast.success(`已取消「${member.accountName}」的关联`);
        await detail.reloadSelectedGroup();
      }
    } catch (error) {
      toast.error("取消关联失败", { description: api.asError(error) });
      throw error;
    } finally {
      setActionBusy(false);
    }
  }

  /** 删除整个会话组：组内所有成员一起解除关联，只解除管理关系，不删除会话内容。 */
  async function deleteGroup() {
    const group = deleteTarget;
    if (!group || actionBusy) return;
    setActionBusy(true);
    try {
      const report = await api.deleteSessionGroup({ client, groupId: group.groupId, variantScope: scope });
      toast.success(`已删除「${group.title}」的关联`, { description: `共解除 ${report.removed} 个账号的关联，账号内的会话内容不受影响` });
      setDeleteTarget(null);
      if (group.groupId === selectedGroupId) {
        closeDetail();
        setSelectedGroupId(null);
      }
      await reloadGroups();
    } catch (error) {
      // 失败时保留确认框，方便直接重试。
      toast.error("删除关联失败", { description: api.asError(error) });
    } finally {
      setActionBusy(false);
    }
  }

  /**
   * 打开「删除所选」确认框。
   *
   * 0 个时不弹空确认框（那只会让用户以为按钮坏了），直接说明要怎么开始选。
   */
  function requestDeleteGroups(groupIds: readonly string[]) {
    if (actionBusy) return;
    if (groupIds.length === 0) {
      toast.info("还没有选中会话组", { description: "先勾选要解除关联的组，再点「删除所选」。" });
      return;
    }
    setDeleteBatchTarget([...groupIds]);
  }

  /**
   * 确认批量删除：一次性提交整批，成功后**乐观移除**并只刷新一次。
   *
   * 为什么不再每组刷一次：issue #54 里 50 多个组逐个删，每次都要重写整份关联主表、再整表
   * 重拉一次列表，用户要等很久。后端现在整批一次锁、一次写盘（`delete_groups`），回报里
   * 直接给出被删的 id；这里先按回报把本地列表摘干净，再发**一次**刷新补齐 `deadGroupCount`
   * / `pruneBlocked` 这类列表外计数——那一次刷新不 `await`：大库重拉要几十秒，确认框不该卡住。
   */
  async function confirmDeleteGroups() {
    const groupIds = deleteBatchTarget;
    if (!groupIds || groupIds.length === 0 || actionBusy) return;
    setActionBusy(true);
    try {
      const outcome = await runBatchDelete(groupIds, {
        request: (ids) => api.deleteSessionGroups({ client, groupIds: ids, variantScope: scope }),
        removeGroups,
        clearSelection,
        reloadGroups,
      });
      // 失败时列表与选中都没动：保留确认框，用户再点一次就是一次全新的、不写盘的请求。
      if (outcome.status === "failed") {
        toast.error("批量删除关联失败", { description: api.asError(outcome.error) });
        return;
      }
      if (outcome.status === "skipped") {
        setDeleteBatchTarget(null);
        return;
      }
      const { report } = outcome;
      setDeleteBatchTarget(null);
      if (selectedGroupId && report.deleted.includes(selectedGroupId)) {
        closeDetail();
        setSelectedGroupId(null);
      }
      if (report.deleted.length > 0) {
        toast.success(`已删除 ${report.deleted.length} 个关联组的关联`, {
          description: `共解除 ${report.removed} 个账号的关联，账号内的会话内容不受影响`,
        });
      } else {
        toast.info("没有可删除的关联组", { description: "选中的组可能已在别处删除，列表已刷新。" });
      }
      if (report.notFound.length > 0) {
        toast.info(`另有 ${report.notFound.length} 个组已不存在`, {
          description: "它们可能已在别处删除，其余组已按预期解除关联。",
        });
      }
    } finally {
      setActionBusy(false);
    }
  }

  /**
   * 检查有多少失效关联组（`dryRun` 只统计不写盘）。
   *
   * 数量为 0 时直接提示、不弹确认框：让用户对着「0 组」点一次「确认清理」没有意义。
   * 数量 > 0 时把 dry-run 结果存下来，确认框文案与「确认后真删」都用这一份。
   *
   * 被阻塞（`pruneBlocked` 非空）时**不发任何请求**：后端会用同一条原因整次拒绝，
   * 这里直接把原因讲清楚，入口本身也已经禁用。
   */
  async function requestPrune() {
    if (actionBusy) return;
    setActionBusy(true);
    try {
      const attempt = await attemptPrune({
        blockedReason: pruneBlocked,
        request: (dryRun) => api.pruneSessionGroups({ client, variantScope: scope, dryRun }),
      });
      if (attempt.status === "blocked") {
        toast.warning("暂时无法清理失效关联组", { description: attempt.reason });
        return;
      }
      if (attempt.status === "empty") {
        toast.info("没有失效的关联组", { description: "组内会话都还在，无需清理。" });
        return;
      }
      setPruneTarget(attempt.report);
    } catch (error) {
      // 后端的拒绝原因原样透传（例如「无法判定 VS Code 插件账号 X 的会话，已取消清理」）。
      toast.error("检查失效关联组失败", { description: pruneFailureDescription(api.asError(error)) });
    } finally {
      setActionBusy(false);
    }
  }

  /** 确认清理：`dryRun: false` 真删（后端写盘前会备份关联记录）。 */
  async function confirmPrune() {
    const target = pruneTarget;
    if (!target || actionBusy) return;
    setActionBusy(true);
    try {
      const { report, reloadError } = await runPrune(
        (dryRun) => api.pruneSessionGroups({ client, variantScope: scope, dryRun }),
        reloadGroups,
      );
      toast.success(`已清理 ${report.removedGroups} 组失效关联`, {
        description: `共解除 ${report.removedMembers} 个账号副本的关联，账号内的会话内容不受影响`,
      });
      setPruneTarget(null);
      // 只有被清理的组正好是当前详情时才关闭详情：其余情况保留用户正在看的组。
      if (selectedGroupId && report.groupIds.includes(selectedGroupId)) {
        closeDetail();
        setSelectedGroupId(null);
      }
      // 刷新失败只补一条独立提示：清理已经落盘，不能改写「已清理」的结论。
      if (reloadError) {
        toast.warning("列表刷新失败，请手动刷新查看最新列表", {
          description: api.asError(reloadError),
        });
      }
    } catch (error) {
      // 失败时保留确认框，方便直接重试（后端失败不写盘，重试是安全的）。
      // 拒绝原因（哪个账号、为什么无法判定）必须原样显示，不能吞成泛化的「清理失败」。
      toast.error("清理失效关联组失败", { description: pruneFailureDescription(api.asError(error)) });
    } finally {
      setActionBusy(false);
    }
  }

  return {
    actionBusy,
    restartPrompt,
    setRestartPrompt,
    deleteTarget,
    setDeleteTarget,
    deleteBatchTarget,
    setDeleteBatchTarget,
    pruneTarget,
    setPruneTarget,
    syncAllTarget,
    setSyncAllTarget,
    largeConfirmItems: large.blocked?.items ?? null,
    confirmLargeSessions: large.confirm,
    cancelLargeSessions: large.cancel,
    prepareUnify,
    confirmUnify,
    syncSafeBatch,
    requestSyncAll,
    confirmSyncAll,
    addMember,
    confirmRestart,
    unlinkMember,
    deleteGroup,
    requestDeleteGroups,
    confirmDeleteGroups,
    requestPrune,
    confirmPrune,
  };
}
