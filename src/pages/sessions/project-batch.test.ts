import { describe, expect, it } from "vitest";

import { defaultProjectChoices } from "@/components/project-sync-preview";
import type { WorkBuddyProjectPreview } from "@/lib/types/workbuddy-projects";
import { batchPreviewReady, batchRequestOf, batchSummaryMessage, summarizeBatchResults } from "./project-batch";

const side = { account: { accountId: "a", variant: "cn" as const }, projectId: "project-a" };

function makePreview(overrides: Partial<WorkBuddyProjectPreview> = {}): WorkBuddyProjectPreview {
  return {
    previewToken: "preview-token-1",
    source: side,
    target: { ...side, projectId: "project-b" },
    projectName: "Project A",
    changes: [
      { field: "name", state: "sourceChanged", source: "New", target: "Old", removesBindings: false },
      { field: "instructions", state: "conflict", source: "A", target: "B", removesBindings: false },
      { field: "experts", resourceKey: "experts:market/expert", state: "sourceChanged", source: [], target: [{ id: "expert", name: "Expert", provider: "market" }], removesBindings: true },
    ],
    sessions: [
      { id: "legacy", title: "Legacy", cwd: "", hasHistory: true, targetProjectBound: false, targetSessionId: "legacy-copy" },
      { id: "bound", title: "Bound", cwd: "", hasHistory: true, targetProjectBound: true, targetSessionId: "bound-copy" },
    ],
    warnings: [],
    resumable: false,
    ...overrides,
  };
}

describe("project batch（ISS-07）", () => {
  it("batchRequestOf = previewToken + defaultProjectChoices", () => {
    const preview = makePreview();
    expect(batchRequestOf(preview)).toEqual({
      previewToken: "preview-token-1",
      ...defaultProjectChoices(preview),
    });
    // 默认安全选择：只选无移除绑定的 sourceChanged 项；需确认的专家解绑默认不选。
    expect(batchRequestOf(preview)).toEqual({
      previewToken: "preview-token-1",
      fields: ["name"],
      resourceKeys: [],
      sessionIds: ["legacy"],
      acknowledgedRemovals: false,
    });
  });

  it("batchPreviewReady：默认选择（safe）为 true，勾选 removesBindings 后为 false", () => {
    const preview = makePreview();
    expect(batchPreviewReady(preview)).toBe(true);
    const riskyChoices = {
      ...defaultProjectChoices(preview),
      resourceKeys: ["experts:market/expert"],
    };
    expect(batchPreviewReady(preview, riskyChoices)).toBe(false);
    // 批量路径不做逐项解除绑定确认：只要选中了 removesBindings 项就必须单独处理（由单项目预览确认）。
    expect(batchPreviewReady(preview, { ...riskyChoices, acknowledgedRemovals: true })).toBe(false);
  });

  it("summarizeBatchResults / batchSummaryMessage：全成功", () => {
    const results = [
      { name: "A", message: "已复制" },
      { name: "B", message: "已同步" },
    ];
    expect(summarizeBatchResults(results)).toEqual({ total: 2, okCount: 2, failedCount: 0, allOk: true });
    expect(batchSummaryMessage(results)).toBe("已批量处理 2 个项目，全部成功");
  });

  it("summarizeBatchResults / batchSummaryMessage：部分失败", () => {
    const results = [
      { name: "A", message: "已复制" },
      { name: "B", error: "云端超时" },
      { name: "C", message: "已同步" },
    ];
    expect(summarizeBatchResults(results)).toEqual({ total: 3, okCount: 2, failedCount: 1, allOk: false });
    expect(batchSummaryMessage(results)).toBe("已批量处理 3 个项目：成功 2 个、失败 1 个");
  });
});