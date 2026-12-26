import { toast } from "sonner";

import type { NeedsConfirmItem, SessionGroupClient, SessionSyncNotAttemptedItem, WbVariant } from "@/lib/types";
import { variantLabel } from "@/lib/variant";

/**
 * 会话同步结果 → 提示文案的纯函数。
 *
 * 从 `hooks/use-session-actions` 里抽出来的唯一原因是**可测**：原来这段判定内联在 hook 末尾、
 * 直接调用 sonner 的 `toast.*`，要断言「跨组成功说的是副本还是会话」「覆盖组数按实际条目去重」
 * 就只能挂载 React + mock 弹窗容器。现在判定与文案产出是纯的（`buildSyncToasts`），
 * 只有最后一步发送（`emitSyncToasts`）碰外部系统。
 *
 * 文案、判定顺序、tone 与抽取前**逐字一致**：这是用户可见的既有行为，本次重构不改。
 */

export type SyncToastTone = "success" | "warning" | "error" | "info";

/** 一条提示：`description` 缺省表示该提示只有标题（当前只有 info 空态如此）。 */
export interface SyncToast {
  tone: SyncToastTone;
  title: string;
  description?: string;
}

/**
 * 同步类报告的**公共子集**：单组同步、插件侧统一、批量安全快进与跨组批量同步共用一份口径。
 *
 * 字段与后端报告同构且全部可选，因此各个具体报告（`SessionGroupActionReport` /
 * `SessionGroupAllSafeReport` / 局部汇总对象）都能直接传进来，不需要先转换。
 */
export interface SyncToastReport {
  /** 会话条目：跨组汇总时每条都带 `groupId`，用于统计「实际覆盖了多少组」。 */
  synced?: { groupId?: string }[];
  skipped?: unknown[];
  errors?: { error: string }[];
  needsRecovery?: boolean;
  /**
   * ≥1GiB 大文件预检的待确认项（ISS-04）：非空表示本次有副本**尚未写入**，需用户确认后
   * 带 `confirmLargeSessions` 重跑。缺省（插件内核 / 旧后端）按空处理；不得把它当成空态。
   */
  needsConfirm?: NeedsConfirmItem[];
  /**
   * `needsRecovery` 为真时的细分口径（与切号对话框的 `sessionSync.recoveryKind` 同一契约）：
   *
   * - `"blocking"`：必须人工处理（关系表/操作日志损坏、中间产物被改动）；
   * - `"retryable"`：只剩可重试的未完成写入，下次同步会自动重试，不需要用户动手。
   *
   * 缺省按 `blocking` 处理：插件内核与旧后端没有该字段，保守起来宁可多弹一条 error，
   * 也不能把必须人工处理的现场说成「会自动重试」。
   */
  recoveryKind?: "blocking" | "retryable";
  temporaryFiles?: { reason: string }[];
  restartedVariants?: WbVariant[];
  restartedEditor?: boolean;
  editorError?: string;
  /** 报告所属客户端：重开提示要指名真正的宿主（JetBrains 不是 VS Code）。 */
  client?: SessionGroupClient;
  /** 跨组批量同步（issue #231）：本次涉及的组。有它时成功提示改说「副本 / 组」。 */
  groups?: { groupId: string; title: string; targetCount: number }[];
  /** 跨组批量同步：整组跳过的原因（最多展示 2 条，其余只报数量）。 */
  skippedGroups?: { groupId: string; title: string; reasonCode: string; message: string }[];
  /**
   * 跨组批量同步：因批次级问题**没有执行**的副本（不是失败）。
   *
   * 只出现「成功 N + 失败 M」时，中间那道差额（`notAttempted`）没有任何解释，用户会以为
   * 那部分副本悄悄消失了。这里只用于补一条 **info**，绝不参与失败计数；本模块只读 `message`，
   * 所以按 `Partial` 收（缺字段时给兜底说明，不为一条提示强行要求 core 的完整形状）。
   */
  notAttempted?: Partial<SessionSyncNotAttemptedItem>[];
}

/**
 * 把一次同步结果翻译成按展示顺序排列的提示列表。
 *
 * 顺序固定为：成功 → 单条跳过 → 整组跳过 → 未执行（info）→ 失败 → 待恢复 → 宿主重开失败 → 空态。
 * 空态只在「什么都没发生」时出现（成功/跳过/未执行/失败/待恢复都没有），否则会盖住真实结论。
 */
export function buildSyncToasts(report: SyncToastReport, targetName?: string): SyncToast[] {
  const toasts: SyncToast[] = [];
  const synced = report.synced?.length ?? 0;
  const skipped = report.skipped?.length ?? 0;
  const errors = report.errors ?? [];
  const groups = report.groups ?? [];
  const skippedGroups = report.skippedGroups ?? [];
  const notAttempted = report.notAttempted ?? [];
  const needsConfirm = report.needsConfirm ?? [];
  const editorLabel = report.client === "jetbrains" ? "JetBrains IDE" : "VS Code";
  const restartHint = report.restartedVariants?.length
    ? `，已重新打开 ${report.restartedVariants.map(variantLabel).join("、")}`
    : report.restartedEditor ? `，已重新打开 ${editorLabel}` : "";
  if (synced > 0) {
    const isBatch = groups.length > 0;
    // 覆盖组数按**实际同步成功的条目**去重统计：`groups` 是准备阶段的清单，不等于真正写过的
    // 组——批次级问题会让后面的目标进 `notAttempted`，那些组一个字节都没被写。
    const coveredGroups = new Set(
      (report.synced ?? []).flatMap((item) => (item.groupId ? [item.groupId] : [])),
    ).size || groups.length;
    const headline = targetName
      ? `已同步到「${targetName}」`
      : isBatch ? `已同步 ${synced} 个副本` : `已同步 ${synced} 个会话`;
    const detail = isBatch ? `覆盖 ${coveredGroups} 个组${restartHint}` : `完成 ${synced} 项${restartHint}`;
    toasts.push({ tone: "success", title: headline, description: detail });
  }
  if (skipped > 0) {
    // 逐组给后端 reasonCode 对应的文案（ISS-07-A）：不只说「已跳过」；组名优先取报告 groups 里的标题。
    const skippedItems = (report.skipped ?? []) as { groupId?: string; message?: string }[];
    const groupTitleOf = (groupId?: string) =>
      report.groups?.find((group) => group.groupId === groupId)?.title ?? groupId ?? "未知会话";
    const skipReasons = skippedItems
      .filter((item) => item.message)
      .slice(0, 2)
      .map((item) => `${groupTitleOf(item.groupId)}：${item.message}`);
    toasts.push({
      tone: "warning",
      title: `有 ${skipped} 项跳过`,
      description: skipReasons.length > 0
        ? skipReasons.join("；")
        : "预览过期或复核后不再符合安全条件的项不会计为成功。",
    });
  }
  if (skippedGroups.length > 0) {
    // 整组跳过：前两条给具体原因，其余只报数量（toast 里塞不下一屏）。
    const reasons = skippedGroups.slice(0, 2).map((item) => `${item.title || item.groupId}：${item.message}`);
    const rest = skippedGroups.length > 2 ? `；另有 ${skippedGroups.length - 2} 个组跳过` : "";
    toasts.push({
      tone: "warning",
      title: `跳过 ${skippedGroups.length} 个组`,
      description: `${reasons.join("；")}${rest}`,
    });
  }
  if (notAttempted.length > 0) {
    // 「没执行」不是「失败」：这些副本一个字节都没被写过。只报「成功 N + 失败 M」时，
    // 中间那道差额没有任何解释（issue #62），所以单独给一条 info，并保留 core 给的原因。
    const reasons = [
      ...new Set(
        notAttempted
          .map((item) => item.message)
          .filter((message): message is string => Boolean(message)),
      ),
    ];
    toasts.push({
      tone: "info",
      title: `${notAttempted.length} 个副本未执行（不是失败）`,
      description: reasons.length
        ? reasons.join("；")
        : "前序目标遇到批次级问题，这些副本没有被改动；处理完前面的问题后可重试。",
    });
  }
  if (errors.length > 0) {
    toasts.push({
      tone: "error",
      title: "部分会话同步失败",
      description: errors.map((item) => item.error).join("；"),
    });
  }
  if (report.needsRecovery) {
    // 判定不变（`needsRecovery` 仍为真就说明现场没收敛），但等级按后端的细分口径走：
    // 「下次同步会自动重试」的写入不该弹红色告警。缺省（含插件内核 / 旧后端）仍按
    // `blocking` 保守回退——只有后端明确说 retryable 才降为 info。
    const retryable = report.recoveryKind === "retryable";
    toasts.push({
      tone: retryable ? "info" : "error",
      title: retryable ? "有写入会在下次同步自动完成" : "会话操作待恢复",
      description: retryable
        ? report.temporaryFiles?.map((item) => item.reason).join("；") ||
          "上次有一项写入还没完成，下次同步会自动重试"
        : report.temporaryFiles?.map((item) => item.reason).join("；") || "已保留恢复所需材料。",
    });
  }
  if (report.editorError) {
    toasts.push({
      tone: "warning",
      title: `${editorLabel} 未能自动重新打开`,
      description: report.editorError,
    });
  }
  if (needsConfirm.length > 0) {
    // 大文件预检待确认：这不是失败也不是「没东西可同步」——副本尚未写入，等用户在确认框
    // 决定（点「仍然继续」才带 `confirmLargeSessions=true` 重跑）。没有确认入口的场景
    // （例如跨组批量）至少要把「需要确认」说清楚，不能落进下面的空态。
    toasts.push({
      tone: "warning",
      title: `有 ${needsConfirm.length} 个大体积副本需要确认后同步`,
      description: "这些会话达到大文件预检阈值，本次尚未写入；确认后才能继续。",
    });
  }
  if (
    synced === 0 &&
    skipped === 0 &&
    skippedGroups.length === 0 &&
    notAttempted.length === 0 &&
    errors.length === 0 &&
    needsConfirm.length === 0 &&
    !report.needsRecovery
  ) {
    toasts.push({ tone: "info", title: "当前没有需要同步的副本" });
  }
  return toasts;
}

/**
 * 发送提示：与抽取前的行为一致（逐条 `toast[tone]`，有 `description` 才带选项对象）。
 *
 * 这是本模块唯一触碰外部系统的地方，hook 只需要调它一次。
 */
export function emitSyncToasts(report: SyncToastReport, targetName?: string): void {
  for (const item of buildSyncToasts(report, targetName)) {
    toast[item.tone](item.title, item.description ? { description: item.description } : undefined);
  }
}
