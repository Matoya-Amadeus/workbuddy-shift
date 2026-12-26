/**
 * 会话**关联 / 分组目录**契约：会话行、关联组成员与预览、正文读取诊断，以及
 * 按客户端分派的关联组目录（列表 / 详情 / 配对预览 / 统一计划 / 批量报告）。
 *
 * 从 `session.ts` 按域拆出（原文件已达 687 行、阈值 700，见 `docs/ARCHITECTURE.md` 豁免表）：
 * 这里描述的是「关联关系与分组现状」，写入动作的结果形状在 `session-copy.ts`。
 * 依赖方向单向：本文件可以引用 `session-copy.ts`（同步判定与报告条目是组报告的组成部分），
 * 反之不可，避免两个域互相纠缠。`session.ts` 仍是重导出桶，调用点的导入路径不变。
 */

import type { AccountMeta, WbVariant } from "./account";
import type {
  NeedsConfirmItem,
  SessionSyncMode,
  SessionSyncNotAttemptedItem,
  SessionSyncResultItem,
  SessionSyncSkippedItem,
  SessionSyncVerdict,
  TemporaryFileInfo,
} from "./session-copy";

export interface Session {
  id: string;
  title: string;
  cwd: string;
  updatedAt: number;
  hasHistory: boolean;
  /** WorkBuddy playground（侧栏「任务」）；缺省视为空间会话。 */
  isPlayground?: boolean;
  /**
   * 空间 id（WorkBuddy 5.x `sessions.space_id`）；老库不返回该字段。
   *
   * 分组键：有它按空间合组，没有则回退 `cwd` 最后一段（老库行为不变）。
   */
  spaceId?: string | null;
  /**
   * 空间真名（`spaces.name`）；空间行缺失或已删除时后端给 null，前端回退文件夹名。
   */
  spaceName?: string | null;
  /**
   * JetBrains 插件会话的**项目段**（`<uid>/JetBrains/<projectKey>/history/<bucket>/`）。
   *
   * 只有 JetBrains 会返回（VS Code / CodeBuddy IDE 的那一级恒为账号 uid，后端不返回，
   * 既有载荷逐字不变）：项目 key 是项目路径的 base64url，未打开项目时退化成账号 uid。
   * 同一会话可能同时出现在「无项目」与「项目」两个桶里，靠它区分。
   */
  projectKey?: string;
  /** 项目路径（由 `projectKey` 反解，解码不出来为空串）；仅 JetBrains 返回。 */
  projectPath?: string;
  projectId?: string;
}

/** 关联组成员（不含正文）：`state` 为 active 时才算该账号的有效成员。 */
export interface SessionLinkMember {
  memberId: string;
  uid: string;
  accountId: string | null;
  sessionId: string;
  state: "active" | "stale" | "superseded";
}

/** 关联组的预览项；`defaultChecked` 与 `availableModes` 是勾选权限的唯一来源。 */
export interface SessionLinkPreviewGroup {
  groupId: string;
  title: string;
  cwd: string;
  verdict: SessionSyncVerdict;
  /** 来源独有记录数（多重集差集，仅用于向用户解释）。 */
  extraA: number;
  /** 目标独有记录数（多重集差集，仅用于向用户解释）。 */
  extraB: number;
  common: number;
  defaultChecked: boolean;
  /**
   * 正文写入模式；为空且没有 `archiveAction` 时才不可勾选
   * （identical / ahead / unknown / 预览凭据不可用，但仅同步归档仍可勾选）。
   */
  availableModes: SessionSyncMode[];
  reason: string;
  /**
   * 仅同步生命周期状态（把目标对齐为已归档），正文零写入。
   * 由后端在生成预览时给出，不随用户勾选变化。
   */
  archiveAction?: "statusOnly";
  /** 记录数（不是消息数）：不可验证时 source/target 为 0、baseline 为 null。 */
  recordCount: { source: number; target: number; baseline: number | null };
  /**
   * 本次预览对正文做过的修复计数（缺省 = 后端未传，按「没有修复」处理）。
   *
   * 与 `recordCount` 配套：条数一样但「其中 1 处是合并来的」必须让用户看得见，否则
   * 合并前后的条数变化会被误读成内容被改。
   */
  contentRepairs?: SessionRepairSummary;
  /** 来源侧内容不可验证时的诊断（路径 + 行号）；缺省表示没有诊断或内容可读。 */
  contentDiagnostic?: SessionContentDiagnostic | null;
  source: SessionLinkMember | null;
  target: SessionLinkMember | null;
  /** 勾选时必须原样回传的预览凭据；缺失即不可勾选。 */
  previewToken?: string;
}

/** 关联会话预览：`supported` 为 false（或 storeStatus 为 unsupported）时不展示同步区块。 */
export interface SessionLinksPreview {
  supported: boolean;
  storeStatus: "ready" | "missing" | "unavailable" | "unsupported";
  storeError?: string;
  sourceUid: string;
  targetUid: string;
  /** 跨档预览时带两侧档位；同档预览不出现这两个字段。 */
  sourceVariant?: WbVariant;
  targetVariant?: WbVariant;
  groups: SessionLinkPreviewGroup[];
}

/**
 * 正文读取失败的可操作诊断（issue #45）。
 *
 * 与 `reason` 里的字符串是互补关系：字符串保持「第 N 行的格式无法识别（…）」的既有骨架，
 * 本结构补上「文件在哪、哪一行、那一行长什么样」，用户因此能自己去修文件。
 */
export interface SessionContentDiagnostic {
  /** 与不可验证状态同一句原因（含列号、字节数、是否末行）。 */
  reason: string;
  /** 正文文件绝对路径（「在文件夹中显示」的目标）。 */
  path: string;
  /** 坏行行号（1-based）。 */
  line: number;
  /** 解析器列号；非解析失败（空行等）时为 1。 */
  column: number;
  /** 该行字节数（不是字符数）。 */
  bytes: number;
  /** 该行前若干字符；控制字符已由后端转义。 */
  excerpt: string;
  /** 是否为最后一个非空行（末行截断与中间行损坏处置不同）。 */
  isLast: boolean;
}

/**
 * 一次读取做过的修复计数：`merged` 是跨行合并处数（无损），`dropped` 是跳过行数（有损）。
 *
 * 两者分开计数，是因为文案与可接受程度完全不同：合并只是排版还原，跳过失了记录。
 */
export interface SessionRepairSummary {
  merged: number;
  dropped: number;
}

/** 一条被显式跳过的坏行（复制报告与操作日志回显）。 */
export interface SessionDroppedLine {
  line: number;
  bytes: number;
  excerpt: string;
}

// ---------------------------------------------------------------------------
// Client-scoped session group directory
// ---------------------------------------------------------------------------

export type SessionGroupClient = "workbuddy" | "codebuddyIde" | "vscodeExt" | "jetbrains";

export type SessionGroupStatus = "latest" | "behind" | "diverge" | "missing" | "unknown";

export type SessionMemberVersionStatus = SessionGroupStatus | "stale" | "superseded";

export interface SessionGroupSummary {
  key: string;
  client: SessionGroupClient;
  variantScope: WbVariant | null;
  groupId: string;
  groupVariant: WbVariant;
  title: string;
  projectLabel: string;
  latestActivityAt: number;
  /**
   * 卡片摘要：最近一条用户消息（没有用户消息时取助手消息），约 120 字。
   *
   * 只下发 1 条以控制列表载荷；`null` / 缺省 = 正文里没有可读消息（前端不占位）。
   * 老后端没有该字段：按「没有摘要」处理，卡片不渲染摘要行。
   */
  excerpt?: string | null;
  memberCount: number;
  activeMemberCount: number;
  /**
   * 组内 `versionStatus === "behind"` 的成员数（「跨组安全批量同步」的候选副本数）。
   *
   * 老后端没有该字段：消费方按 0 处理（`selectSyncAllCandidates` 已用 `?? 0`），
   * 只影响确认框里的副本数，不影响能否同步。
   */
  behindMemberCount?: number;
  accountNames: string[];
  summaryStatus: SessionGroupStatus;
  summaryText: string;
  safeSourceMemberId: string | null;
  hasSafeSource: boolean;
  /**
   * 代表副本的内容条数（列表卡「N 条内容」）；`null` / 缺省 = 无法确认。
   *
   * 与 `summaryStatus` 互补：状态说「一致 / 待同步」，条数说「一共多少条」，
   * 修复计数再说「其中几处是合并来的」——三者都来自同一份正文。
   */
  recordCount?: number | null;
  /**
   * 组内代表副本的修复计数（列表卡摘要用）；缺省 = 没有修复或后端未传。
   *
   * 列表卡与组详情必须给出同一句「N 条内容（M 处已合并）」，所以计数随摘要一起下发。
   */
  contentRepairs?: SessionRepairSummary;
  /** 组内内容不可验证时的诊断（列表卡直接给出路径与行号）；缺省表示没有。 */
  contentDiagnostic?: SessionContentDiagnostic | null;
}

export interface SessionGroupMemberDetail {
  memberId: string;
  accountId: string | null;
  uid: string;
  sessionId: string;
  accountName: string;
  variant: WbVariant;
  linkState: "active" | "stale" | "superseded";
  versionStatus: SessionMemberVersionStatus;
  title: string;
  projectLabel: string;
  updatedAt: number;
  recordCount: number | null;
  contentPreview?: { speaker: string; text: string }[];
  /**
   * 内容状态。`damaged` 表示「读得出但部分损坏」：正文可读但有多处被合并或跳过，
   * 条数仍可确认；`unavailable` 才是「无法确认」。
   */
  contentState: "ready" | "damaged" | "missing" | "unavailable";
  reason: string;
  canBeSource: boolean;
  /**
   * 本次读取的修复计数；缺省（老后端）按「没有修复」处理。
   *
   * 三处视图（列表 / 详情 / 同步预览）必须用同一份计数与同一套文案，否则会出现
   * 「列表说有损坏、详情说无法确认」这类自相矛盾的提示。
   */
  contentRepairs?: SessionRepairSummary;
  /** 内容不可验证时的诊断（路径 + 行号 + 脱敏摘要）；缺省表示后端没有给出。 */
  contentDiagnostic?: SessionContentDiagnostic | null;
}

export interface SessionGroupList {
  client: SessionGroupClient;
  variantScope: WbVariant | null;
  storeStatus: "missing" | "ready" | "unavailable";
  storeError?: string;
  /**
   * 被列表隐藏的失效组数量（组内所有成员的会话行都已失效）。
   *
   * 老后端没有该字段：缺省按 0 处理。列表为空时仍要靠它触达「清理失效关联组」。
   */
  deadGroupCount?: number;
  /**
   * 清理会被拒绝的原因（`null` = 可以清理）。
   *
   * 后端用**同一次判定**产出：只要非空，「清理失效关联组」点下去必然整次失败（例如某个
   * 账号的会话索引读不全）。前端据此禁用入口并展示原因，而不是让用户白点一次。
   * 老后端没有该字段：缺省按「没有阻塞」处理。
   */
  pruneBlocked?: string | null;
  groups: SessionGroupSummary[];
}

/**
 * 清理失效关联组的回报。
 *
 * `dryRun: true` 表示「将要删除」（不写盘），`false` 表示已经写盘；
 * `removedGroups` / `removedMembers` 只统计受影响的关联关系，不涉及任何会话内容。
 */
export interface SessionGroupPruneReport {
  dryRun: boolean;
  removedGroups: number;
  removedMembers: number;
  groupIds: string[];
}

/** 「修复同步记录」的结果：只摘失效基线，不动会话内容。 */
export interface SessionLinkRepairReport {
  fixedPairs: number;
  remainingGroups: number;
}

export interface SessionGroupDetail extends SessionGroupSummary {
  members: SessionGroupMemberDetail[];
  addTargets: AccountMeta[];
  divergence?: {
    commonMemberIds: string[];
    /**
     * 共同旧版的条数（比较口径，与「是不是共同旧版的前缀」同一个口径）。
     *
     * 只在已判定分歧的组上下发；正常组**没有** `divergence` 键，载荷零增长。
     * 老后端没有该字段：缺省按「未知条数」处理，前端不显示条数那一句。
     */
    commonLines?: number | null;
    branches: string[][];
    /**
     * 与 `branches` **按下标一一对应**：每条独立分支比共同旧版多几条。
     *
     * 为什么是平行数组而不是把 `branches` 换成对象数组：`branches` 是既有稳定契约
     * （`string[][]`，详情、演示数据都按字符串数组消费），改形状属于契约迁移；
     * 平行数组既能给出条数，又不会让老消费方拿到不同结构。缺省 = 老后端。
     */
    branchExtraLines?: number[];
  };
}

/**
 * 一个成员相对「共同旧版」多出的记录（`get_group_divergence_diff`，issue #75）。
 *
 * 只读快照：条数来自组详情同一次判定，`records` 是**按需**重读正文得到的逐条内容。
 * `records` 最多 20 条、每条 500 字，超出时 `truncated` 为真；共同旧版本人恒为 0 条。
 */
export interface SessionGroupDivergenceDiff {
  client: SessionGroupClient;
  groupId: string;
  memberId: string;
  /** 该成员是否就是共同旧版（此时没有任何「多出的记录」）。 */
  isCommonBase: boolean;
  /** 该成员所在分支的下标；共同旧版为 `null`。 */
  branchIndex: number | null;
  /** 共同旧版的条数（比较口径）。 */
  commonLines: number;
  /** 本份比共同旧版多几条。 */
  extraLines: number;
  /** 多出的记录；没有逐条可展开时为空数组（原因见 `reason`）。 */
  records: { speaker: string; text: string }[];
  /** 是否因为条数 / 单条字数上限被截断。 */
  truncated: boolean;
  /** 逐条记录不可用的原因（例如该客户端正文按消息分文件存放）。 */
  reason?: string;
}

export interface SessionGroupPairPreview {
  client: SessionGroupClient;
  variantScope: WbVariant | null;
  groupId: string;
  sourceMemberId: string;
  targetMemberId: string;
  verdict: SessionSyncVerdict;
  availableModes: SessionSyncMode[];
  previewToken: string | null;
  reason: string;
  recordCount: { source: number; target: number; baseline: number | null } | null;
  extraTargetCount: number;
}

/** One read-only plan for making every active copy match a chosen group member. */
export interface SessionGroupUnifyPlan {
  client: SessionGroupClient;
  groupId: string;
  sourceMemberId: string;
  sourceName: string;
  targets: {
    memberId: string;
    accountName: string;
    preview: SessionGroupPairPreview | null;
    error: string | null;
  }[];
}

/** A client-reported current login, matched by stable UID or saved account ID. */
export interface SessionGroupCurrentAccount {
  variant?: WbVariant;
  uid?: string | null;
  accountId?: string | null;
  running?: boolean;
}

/**
 * 「跨组安全批量同步」的跳过项（`skipped` / `skippedGroups` 共用一套判定口径）。
 *
 * 跨组汇总后每条都带 `groupId`；`targetMemberId` 只在「单个副本复核后不再快进」时出现
 * （整组跳过用 `reasonCode` 说明原因，没有目标成员）。
 */
export interface SessionGroupAllSafeSkippedItem {
  groupId: string;
  targetMemberId?: string;
  status?: "skipped";
  verdict?: SessionSyncVerdict | null;
  /**
   * `detailFailed` / `noSafeSource` / `noBehind` / `unverifiable`（整组）/
   * `previewFailed` / `recheckNotFastForward`（单目标）。
   *
   * - `noBehind`：组内副本状态全部确定，确实没有待同步的副本（**不是**「判不了」）；
   * - `unverifiable`：组内有副本缺可验证的配对基线（`versionStatus == unknown`），
   *   无法自动判定先后 —— 需要用户打开该组人工确认，不能显示成「已是最新」。
   */
  reasonCode: string;
  message: string;
}

/**
 * 跨组安全批量同步报告（issue #231）。
 *
 * `groups` 为本次涉及的组与目标数，`skippedGroups` 为整组跳过的原因；`synced` / `skipped` /
 * `errors` 是跨组汇总，条目内一律带 `groupId` 便于回溯。编辑器生命周期由后端统一收口：
 * 全程只关 / 开一次宿主，`restartedEditor` 表示本次确实由工具关闭并重开成功。
 */
export interface SessionGroupAllSafeReport {
  client: SessionGroupClient;
  variantScope: WbVariant | null;
  groups: { groupId: string; title: string; targetCount: number }[];
  /** 整组跳过：`reasonCode` 见 `SessionGroupAllSafeSkippedItem`（含 `noBehind` / `unverifiable`）。 */
  skippedGroups: { groupId: string; title: string; reasonCode: string; message: string }[];
  synced: SessionSyncResultItem[];
  skipped: SessionGroupAllSafeSkippedItem[];
  /** 逐目标的失败；`targetMemberId` / `reasonCode` 由 core 汇总时补上（旧后端可能缺）。 */
  errors: { groupId?: string; targetMemberId?: string; reasonCode?: string; error: string }[];
  /**
   * 因**批次级**问题没有执行的副本（`reasonCode: "batchAborted"`）：它们是「没跑」，不是
   * 「跑了但失败」，一个字节都没被写过，因此必须与 `errors` 分开计数。
   *
   * core 侧现在恒给 `[]`；这里设为可选 + 前端按空数组兜底，兼容不返回该字段的旧后端。
   */
  notAttempted?: SessionSyncNotAttemptedItem[];
  needsRecovery: boolean;
  /**
   * 待恢复现场的细分口径（与 `SessionSyncReport.recoveryKind` 同一契约，聚合层原样透传）：
   * `"blocking"` 必须人工处理、`"retryable"` 下次同步会自动重试。缺省按 `blocking` 处理
   * （插件内核与旧后端没有该字段）。
   */
  recoveryKind?: "blocking" | "retryable";
  temporaryFiles: TemporaryFileInfo[];
  restartedEditor?: boolean;
  /** 写入已完成但宿主未能自动重新打开（无 `errors` 数组时用它兜底）。 */
  editorError?: string;
  /** ≥1GB 待确认项：本次尚未写入，确认后带 `confirmLargeSessions` 重跑（ISS-04）。 */
  needsConfirm?: NeedsConfirmItem[];
}

export interface SessionGroupActionReport {
  client: SessionGroupClient;
  groupId: string;
  sourceMemberId?: string;
  targetMemberId?: string;
  synced: SessionSyncResultItem[];
  skipped: SessionSyncSkippedItem[];
  errors: { groupId?: string; error: string }[];
  needsRecovery?: boolean;
  /** 见 `SessionGroupAllSafeReport.recoveryKind`：缺省按 `blocking` 保守回退。 */
  recoveryKind?: "blocking" | "retryable";
  temporaryFiles?: TemporaryFileInfo[];
  restartedVariants?: WbVariant[];
  /** 插件侧：本次由 workbuddy-shift 关闭并成功重开了 VS Code。 */
  restartedEditor?: boolean;
  /** 插件侧：写入已完成但 VS Code 未能自动重新打开（无 `errors` 数组的入口用它兜底）。 */
  editorError?: string;
  /** ≥1GB 待确认项：仅在存在时下发，前端据此弹确认框（ISS-04）。 */
  needsConfirm?: NeedsConfirmItem[];
}
