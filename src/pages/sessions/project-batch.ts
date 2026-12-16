import { defaultProjectChoices, requiresRemovalConfirmation, type ProjectChoices } from "@/components/project-sync-preview";
import type { ProjectApplyRequest, WorkBuddyProjectPreview } from "@/lib/types/workbuddy-projects";

/** 一次批量最多勾选的项目数（两个入口共用）。 */
export const PROJECT_BATCH_LIMIT = 20;

export function batchRequestOf(preview: WorkBuddyProjectPreview): ProjectApplyRequest {
  return { previewToken: preview.previewToken, ...defaultProjectChoices(preview) };
}

export function batchPreviewReady(
  preview: WorkBuddyProjectPreview,
  choices: ProjectChoices = defaultProjectChoices(preview),
): boolean {
  return !requiresRemovalConfirmation(preview, choices);
}

/** 批量执行单条结果：成功带 message，失败带 error。 */
export interface ProjectBatchResult {
  name: string;
  message?: string;
  error?: string;
}

export interface ProjectBatchSummary {
  total: number;
  okCount: number;
  failedCount: number;
  allOk: boolean;
}

export function summarizeBatchResults(results: readonly ProjectBatchResult[]): ProjectBatchSummary {
  const failedCount = results.filter((item) => Boolean(item.error)).length;
  const okCount = results.length - failedCount;
  return { total: results.length, okCount, failedCount, allOk: failedCount === 0 && results.length > 0 };
}

/** 批量执行结束后的 toast 文案（全成功 success，有失败 warning）。 */
export function batchSummaryMessage(results: readonly ProjectBatchResult[]): string {
  const { total, okCount, failedCount, allOk } = summarizeBatchResults(results);
  return allOk
    ? `已批量处理 ${total} 个项目，全部成功`
    : `已批量处理 ${total} 个项目：成功 ${okCount} 个、失败 ${failedCount} 个`;
}