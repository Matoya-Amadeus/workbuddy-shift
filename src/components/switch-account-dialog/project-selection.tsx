import { useEffect, useState } from "react";
import { ProjectSyncPreview, defaultProjectChoices, requiresRemovalConfirmation, type ProjectChoices } from "@/components/project-sync-preview";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import * as api from "@/lib/api";
import type { ProjectApplyRequest, WorkBuddyProject, WorkBuddyProjectPreview } from "@/lib/types/workbuddy-projects";
import { PROJECT_BATCH_LIMIT, batchPreviewReady } from "@/pages/sessions/project-batch";

export type SwitchProjectList = { sourceAccountId: string; projects: WorkBuddyProject[] };

export interface SwitchProjectPlanItem {
  projectId: string;
  projectName: string;
  request: ProjectApplyRequest;
}

export interface SwitchProjectPlan {
  items: SwitchProjectPlanItem[];
  syncGroupIds: Set<string>;
}

export function useSwitchProject(sourceAccountId: string | undefined, enabled: boolean, refreshKey: number) {
  const [result, setResult] = useState<{
    sourceAccountId: string;
    refreshKey: number;
    data: SwitchProjectList | null;
    error: string;
  } | null>(null);
  useEffect(() => {
    if (!sourceAccountId || !enabled) return;
    let active = true;
    void api.listSwitchWorkBuddyProjects(sourceAccountId).then(
      (data) => { if (active) setResult({ sourceAccountId, refreshKey, data, error: "" }); },
      (failure: unknown) => {
        if (active) setResult({ sourceAccountId, refreshKey, data: null, error: api.asError(failure) });
      },
    );
    return () => { active = false; };
  }, [enabled, refreshKey, sourceAccountId]);
  const current = result
    && result.sourceAccountId === sourceAccountId
    && result.refreshKey === refreshKey
    ? result
    : null;
  return {
    data: current?.data ?? null,
    error: current?.error ?? "",
    loading: Boolean(enabled && sourceAccountId && !current),
  };
}

type PreviewRow = {
  projectId: string;
  projectName: string;
  status: "ready" | "needsConfirm" | "error";
  preview?: WorkBuddyProjectPreview;
  choices?: ProjectChoices;
  reason?: string;
};

const NEEDS_CONFIRM_REASON = "需单独选择该项目确认解除绑定";

function planOf(rows: PreviewRow[]): SwitchProjectPlan {
  const ready = rows.filter(
    (row): row is PreviewRow & { preview: WorkBuddyProjectPreview; choices: ProjectChoices } =>
      row.status === "ready" && Boolean(row.preview) && Boolean(row.choices),
  );
  const items: SwitchProjectPlanItem[] = ready.map(({ projectId, preview, choices }) => ({
    projectId,
    projectName: preview.projectName,
    request: { previewToken: preview.previewToken, ...choices },
  }));
  const syncGroupIds = new Set(
    ready.flatMap(({ preview, choices }) =>
      preview.sessions.flatMap((session) =>
        session.sync?.availableMode === "fastForward" && choices.sessionIds.includes(session.id)
          ? [session.sync.groupId]
          : [],
      ),
    ),
  );
  return { items, syncGroupIds };
}

export function SwitchProjectSelection({
  target, data, busy, onChange,
}: {
  target: string;
  data: SwitchProjectList;
  busy: boolean;
  onChange: (plan: SwitchProjectPlan | null, required: boolean) => void;
}) {
  const [selectedIds, setSelectedIds] = useState<Set<string>>(new Set());
  const [limitNotice, setLimitNotice] = useState("");
  const [rows, setRows] = useState<PreviewRow[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");
  const selectedCount = selectedIds.size;

  function clearResults() {
    setError("");
    setRows([]);
  }

  function toggleProject(projectId: string) {
    const next = new Set(selectedIds);
    setLimitNotice("");
    if (next.has(projectId)) {
      next.delete(projectId);
    } else if (next.size >= PROJECT_BATCH_LIMIT) {
      setLimitNotice(`一次最多选择 ${PROJECT_BATCH_LIMIT} 个项目`);
      return;
    } else {
      next.add(projectId);
    }
    setSelectedIds(next);
    clearResults();
    onChange(null, next.size > 0);
  }

  function emit(nextRows: PreviewRow[]) {
    const orderedIds = data.projects.filter((project) => selectedIds.has(project.projectId)).map((project) => project.projectId);
    const allReady = orderedIds.length > 0
      && orderedIds.length === nextRows.length
      && nextRows.every((row) => row.status === "ready" && row.preview && row.choices);
    onChange(allReady ? planOf(nextRows) : null, true);
  }

  /** 顺序预览所有选中项目（不并发）；单条失败/需确认只影响该项目。 */
  async function showPreview() {
    if (selectedCount === 0) return;
    const ordered = data.projects.filter((project) => selectedIds.has(project.projectId));
    setLoading(true);
    setError("");
    setRows([]);
    onChange(null, true);
    const collected: PreviewRow[] = [];
    try {
      for (const project of ordered) {
        try {
          const result = await api.previewWorkBuddyProject({
            sourceAccountId: data.sourceAccountId,
            sourceProjectId: project.projectId,
            targetAccountId: target,
          });
          const defaultChoices = defaultProjectChoices(result);
          const ready = batchPreviewReady(result, defaultChoices);
          collected.push({
            projectId: project.projectId,
            projectName: result.projectName || project.name,
            status: ready ? "ready" : "needsConfirm",
            preview: result,
            choices: defaultChoices,
            reason: ready ? undefined : NEEDS_CONFIRM_REASON,
          });
        } catch (failure) {
          collected.push({
            projectId: project.projectId,
            projectName: project.name,
            status: "error",
            reason: api.asError(failure),
          });
        }
        setRows([...collected]);
      }
      emit(collected);
    } finally {
      setLoading(false);
    }
  }

  /** 单个项目：用户在 ProjectSyncPreview 里改勾选/确认解除绑定时重算是否可随本次切换执行。 */
  function changeSingleChoices(row: PreviewRow, selected: ProjectChoices) {
    if (!row.preview) return;
    const ready = !requiresRemovalConfirmation(row.preview, selected) || selected.acknowledgedRemovals;
    const nextRows = rows.map((item) => item.projectId === row.projectId
      ? { ...item, choices: selected, status: (ready ? "ready" : "needsConfirm") as PreviewRow["status"], reason: ready ? undefined : NEEDS_CONFIRM_REASON }
      : item);
    setRows(nextRows);
    emit(nextRows);
  }

  const singleRow = selectedCount === 1 ? rows.find((row) => selectedIds.has(row.projectId) && row.preview) : undefined;

  return <section className="space-y-2 rounded-md border p-2.5 text-sm">
    <div className="flex items-center justify-between gap-2">
      <span className="font-medium">同时复制或同步项目（可多选）</span>
      <span className="text-xs text-muted-foreground">已选 {selectedCount} / {PROJECT_BATCH_LIMIT}</span>
    </div>
    <div className="max-h-48 space-y-1 overflow-auto rounded-md border p-2">
      {data.projects.map((item) => (
        <label key={item.projectId} className="flex cursor-pointer items-center gap-2">
          <Checkbox
            checked={selectedIds.has(item.projectId)}
            disabled={busy || loading}
            onCheckedChange={() => toggleProject(item.projectId)}
          />
          <span className="min-w-0 break-all">{item.name}</span>
        </label>
      ))}
    </div>
    {limitNotice && <p role="alert" className="text-xs text-danger">{limitNotice}</p>}
    {selectedCount > 0 && (
      <Button type="button" variant="outline" size="sm" disabled={busy || loading} onClick={() => void showPreview()}>
        {loading ? "读取项目中…" : rows.length ? (selectedCount === 1 ? "刷新项目预览" : "刷新批量预览") : (selectedCount === 1 ? "预览项目" : "批量预览")}
      </Button>
    )}
    {error && <p role="alert" className="text-xs text-danger">{error}</p>}
    {rows.length > 0 && (
      <div className="divide-y rounded-md border text-xs">
        {rows.map((row) => (
          <div key={row.projectId} className="space-y-0.5 p-2">
            {row.status === "ready" && row.preview && row.choices ? (
              <p className="break-all font-medium">
                {row.projectName}：{row.preview.target ? "将同步" : "将新建"}；设置项 {row.choices.fields.length + row.choices.resourceKeys.length}、会话 {row.choices.sessionIds.length}
              </p>
            ) : (
              <p className={`break-all ${row.status === "needsConfirm" ? "text-warning" : "text-danger"}`}>
                {row.projectName}：{row.reason}
              </p>
            )}
          </div>
        ))}
      </div>
    )}
    {singleRow?.preview && singleRow.choices && (
      <ProjectSyncPreview
        preview={singleRow.preview}
        choices={singleRow.choices}
        disabled={busy || loading}
        onChange={(selected) => changeSingleChoices(singleRow, selected)}
      />
    )}
  </section>;
}