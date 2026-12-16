import { useEffect, useState } from "react";
import { toast } from "sonner";

import { ProjectSyncPreview, defaultProjectChoices, requiresRemovalConfirmation, type ProjectChoices } from "@/components/project-sync-preview";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, DialogTrigger } from "@/components/ui/dialog";
import * as api from "@/lib/api";
import { displayName } from "@/lib/account-display";
import type { AccountMeta } from "@/lib/types";
import { accountVariant, variantLabel } from "@/lib/variant";
import type { WorkBuddyProject, WorkBuddyProjectPreview } from "@/lib/types/workbuddy-projects";
import { useAccountsStore } from "@/stores/accounts";
import {
  PROJECT_BATCH_LIMIT,
  batchPreviewReady,
  batchRequestOf,
  batchSummaryMessage,
  summarizeBatchResults,
  type ProjectBatchResult,
} from "./project-batch";

type ProjectsResult = { projects: WorkBuddyProject[]; error: string; loading: boolean };

function useProjects(accountId: string): ProjectsResult {
  const [result, setResult] = useState<{ accountId: string; projects: WorkBuddyProject[]; error: string } | null>(null);
  useEffect(() => {
    if (!accountId) return;
    let active = true;
    void api.listWorkBuddyProjects(accountId).then(
      (projects) => { if (active) setResult({ accountId, projects, error: "" }); },
      (error: unknown) => { if (active) setResult({ accountId, projects: [], error: api.asError(error) }); },
    );
    return () => { active = false; };
  }, [accountId]);
  if (result?.accountId === accountId) return { ...result, loading: false };
  return { projects: [], error: "", loading: Boolean(accountId) };
}

const selectClass = "w-full rounded-md border bg-background px-2 py-1.5 text-sm disabled:opacity-60";

/** 批量预览的一行：可执行（ready）/ 需单独确认（needsConfirm）/ 预览失败（error）。 */
type BatchPreviewRow =
  | { projectId: string; projectName: string; status: "ready"; preview: WorkBuddyProjectPreview; choices: ProjectChoices }
  | { projectId: string; projectName: string; status: "needsConfirm" | "error"; reason: string };

export function ProjectSyncDialog({ onDone }: { onDone: () => void }) {
  const accounts = useAccountsStore((store) => store.accounts);
  const [open, setOpen] = useState(false);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger asChild><Button variant="outline" size="sm">项目同步</Button></DialogTrigger>
      {open && <ProjectSyncContent accounts={accounts} onDone={onDone} close={() => setOpen(false)} />}
    </Dialog>
  );
}

function ProjectSyncContent({
  accounts, onDone, close,
}: {
  accounts: AccountMeta[];
  onDone: () => void;
  close: () => void;
}) {
  const [sourceAccountId, setSourceAccount] = useState("");
  const [targetAccountId, setTargetAccount] = useState("");
  const [selectedProjectIds, setSelectedProjectIds] = useState<Set<string>>(new Set());
  const [limitNotice, setLimitNotice] = useState("");
  const [targetProjectId, setTargetProject] = useState("");
  const [preview, setPreview] = useState<WorkBuddyProjectPreview | null>(null);
  const [choices, setChoices] = useState<ProjectChoices | null>(null);
  const [batchRows, setBatchRows] = useState<BatchPreviewRow[]>([]);
  const [batchResults, setBatchResults] = useState<ProjectBatchResult[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const source = accounts.find((account) => account.id === sourceAccountId);
  const targets = accounts.filter((account) => account.id !== sourceAccountId && accountVariant(account) === accountVariant(source));
  const sourceProjects = useProjects(sourceAccountId);
  const targetProjects = useProjects(targetAccountId);
  const selectedCount = selectedProjectIds.size;
  const singleProjectId = selectedCount === 1 ? [...selectedProjectIds][0] : "";
  const readyRows = batchRows.filter((row): row is Extract<BatchPreviewRow, { status: "ready" }> => row.status === "ready");
  const sourceProjectName = (projectId: string) =>
    sourceProjects.projects.find((project) => project.projectId === projectId)?.name || projectId;

  function resetPreview() {
    setError("");
    setPreview(null);
    setChoices(null);
    setBatchRows([]);
    setBatchResults([]);
  }

  function toggleProject(projectId: string) {
    const next = new Set(selectedProjectIds);
    setLimitNotice("");
    if (next.has(projectId)) {
      next.delete(projectId);
    } else if (next.size >= PROJECT_BATCH_LIMIT) {
      setLimitNotice(`一次最多选择 ${PROJECT_BATCH_LIMIT} 个项目`);
      return;
    } else {
      next.add(projectId);
    }
    setSelectedProjectIds(next);
    resetPreview();
  }

  async function loadPreview() {
    if (busy || !sourceAccountId || !singleProjectId || !targetAccountId) return;
    resetPreview();
    setBusy(true);
    try {
      const result = await api.previewWorkBuddyProject({
        sourceAccountId, sourceProjectId: singleProjectId, targetAccountId,
        ...(targetProjectId ? { targetProjectId } : {}),
      });
      setChoices(defaultProjectChoices(result));
      setPreview(result);
    } catch (failure) {
      setError(api.asError(failure));
    } finally {
      setBusy(false);
    }
  }

  /** 多项目批量预览：顺序请求（不并发），单条失败不影响其它项目。 */
  async function loadBatchPreview() {
    if (busy || !sourceAccountId || selectedCount < 2 || !targetAccountId) return;
    resetPreview();
    setBusy(true);
    const rows: BatchPreviewRow[] = [];
    try {
      for (const projectId of selectedProjectIds) {
        const projectName = sourceProjectName(projectId);
        try {
          const result = await api.previewWorkBuddyProject({
            sourceAccountId, sourceProjectId: projectId, targetAccountId,
          });
          const defaultChoices = defaultProjectChoices(result);
          if (batchPreviewReady(result, defaultChoices)) {
            rows.push({ projectId, projectName: result.projectName || projectName, status: "ready", preview: result, choices: defaultChoices });
          } else {
            rows.push({ projectId, projectName: result.projectName || projectName, status: "needsConfirm", reason: "需单独选择该项目确认解除绑定" });
          }
        } catch (failure) {
          rows.push({ projectId, projectName, status: "error", reason: api.asError(failure) });
        }
        setBatchRows([...rows]);
      }
    } finally {
      setBusy(false);
    }
  }

  async function apply() {
    if (busy || !preview || !choices) return;
    setError("");
    setBusy(true);
    try {
      const result = await api.applyWorkBuddyProject({ previewToken: preview.previewToken, ...choices });
      toast.success(`项目「${result.projectName}」已${result.created ? "复制" : "同步"}`, {
        description: `已归入 ${result.sessionsBound} 条会话，追加同步 ${result.sessionsSynced} 条。`,
      });
      onDone();
      close();
    } catch (failure) {
      setError(api.asError(failure));
      setPreview(null);
      setChoices(null);
    } finally {
      setBusy(false);
    }
  }

  /** 批量执行：顺序逐项执行，单条失败继续下一个；结束后留在弹窗里展示逐项结果。 */
  async function applyBatch() {
    // 已执行过就不再允许重复提交：预览凭据虽由后端校验，但 UI 不能给二次点击的机会（会重复写云端）。
    if (busy || readyRows.length === 0 || batchResults.length > 0) return;
    setError("");
    setBusy(true);
    const results: ProjectBatchResult[] = [];
    try {
      for (const item of readyRows) {
        try {
          const result = await api.applyWorkBuddyProject(batchRequestOf(item.preview));
          results.push({
            name: result.projectName || item.projectName,
            message: `${result.created ? "已复制" : "已同步"}，归入 ${result.sessionsBound} 条会话，追加同步 ${result.sessionsSynced} 条`,
          });
        } catch (failure) {
          results.push({ name: item.projectName, error: api.asError(failure) });
        }
        setBatchResults([...results]);
      }
      const summary = summarizeBatchResults(results);
      const message = batchSummaryMessage(results);
      if (summary.allOk) toast.success(message);
      else toast.warning(message);
      onDone();
    } finally {
      setBusy(false);
    }
  }

  return (
    <DialogContent
      className="flex max-h-[90vh] min-w-0 flex-col sm:max-w-xl"
      showCloseButton={!busy}
      onEscapeKeyDown={(event) => { if (busy) event.preventDefault(); }}
      onInteractOutside={(event) => { if (busy) event.preventDefault(); }}
    >
      <DialogHeader>
        <DialogTitle>WorkBuddy 项目同步</DialogTitle>
        <DialogDescription>将原生项目、专家、技能和已选会话复制或同步到同档位账号；可一次选择多个项目批量处理。</DialogDescription>
      </DialogHeader>
      <div className="min-h-0 space-y-3 overflow-auto">
        <div className="grid gap-3 sm:grid-cols-2">
          <label className="space-y-1 text-sm">
            <span>来源账号</span>
            <select className={selectClass} value={sourceAccountId} disabled={busy} onChange={(event) => {
              setSourceAccount(event.currentTarget.value);
              setTargetAccount("");
              setSelectedProjectIds(new Set());
              setLimitNotice("");
              setTargetProject("");
              resetPreview();
            }}>
              <option value="">选择来源账号</option>
              {accounts.map((account) => <option key={account.id} value={account.id}>{displayName(account)} · {variantLabel(accountVariant(account))}</option>)}
            </select>
          </label>
          <label className="space-y-1 text-sm">
            <span>目标账号</span>
            <select className={selectClass} value={targetAccountId} disabled={busy || !source} onChange={(event) => {
              setTargetAccount(event.currentTarget.value);
              setTargetProject("");
              resetPreview();
            }}>
              <option value="">选择目标账号</option>
              {targets.map((account) => <option key={account.id} value={account.id}>{displayName(account)}</option>)}
            </select>
          </label>
        </div>
        <div className="space-y-1 text-sm">
          <div className="flex items-center justify-between gap-2">
            <span>来源项目（可多选）</span>
            <span className="text-xs text-muted-foreground">已选 {selectedCount} / {PROJECT_BATCH_LIMIT}</span>
          </div>
          <div className="max-h-48 space-y-1 overflow-auto rounded-md border p-2">
            {!source ? (
              <p className="text-muted-foreground">先选择来源账号。</p>
            ) : sourceProjects.loading ? (
              <p className="text-muted-foreground">正在读取项目…</p>
            ) : sourceProjects.projects.length === 0 ? (
              <p className="text-muted-foreground">该账号下没有 WorkBuddy 原生项目。</p>
            ) : (
              sourceProjects.projects.map((project) => (
                <label key={project.projectId} className="flex cursor-pointer items-center gap-2">
                  <Checkbox
                    checked={selectedProjectIds.has(project.projectId)}
                    disabled={busy}
                    onCheckedChange={() => toggleProject(project.projectId)}
                  />
                  <span className="min-w-0 break-all">{project.name}</span>
                </label>
              ))
            )}
          </div>
          {limitNotice && <p role="alert" className="text-xs text-danger">{limitNotice}</p>}
        </div>
        <label className="block space-y-1 text-sm">
          <span>目标项目</span>
          <select className={selectClass} value={targetProjectId} disabled={busy || !targetAccountId || targetProjects.loading || selectedCount !== 1} onChange={(event) => {
            setTargetProject(event.currentTarget.value);
            resetPreview();
          }}>
            <option value="">{targetProjects.loading ? "正在读取项目…" : "沿用关联，首次新建"}</option>
            {targetProjects.projects.filter((project) => project.projectId !== singleProjectId).map((project) => (
              <option key={project.projectId} value={project.projectId}>{project.name}</option>
            ))}
          </select>
          {selectedCount >= 2 && (
            <span className="block text-xs text-muted-foreground">多个项目按各自已有关联自动匹配；没有关联时会为每个项目新建目标项目</span>
          )}
        </label>
        {[...new Set([sourceProjects.error, targetProjects.error, error].filter(Boolean))].map((message) => (
          <p key={message} role="alert" className="text-sm text-danger">{message}</p>
        ))}
        {selectedCount === 1 && preview && choices && <ProjectSyncPreview preview={preview} choices={choices} onChange={setChoices} disabled={busy} />}
        {batchRows.length > 0 && (
          <div className="space-y-1.5 text-sm">
            <p className="font-medium">批量预览结果</p>
            <div className="divide-y rounded-md border">
              {batchRows.map((row) => (
                <div key={row.projectId} className="space-y-0.5 p-2.5">
                  {row.status === "ready" ? (
                    <>
                      <p className="break-all font-medium">
                        {row.projectName} → {row.preview.target ? "将同步到已有目标项目（沿用关联）" : "将新建目标项目"}
                      </p>
                      <p className="text-xs text-muted-foreground">
                        设置项 {row.choices.fields.length + row.choices.resourceKeys.length}、会话 {row.choices.sessionIds.length} 条
                      </p>
                    </>
                  ) : (
                    <p className={`break-all ${row.status === "needsConfirm" ? "text-warning" : "text-danger"}`}>
                      {row.projectName}：{row.reason}
                    </p>
                  )}
                </div>
              ))}
            </div>
          </div>
        )}
        {batchResults.length > 0 && (
          <div className="space-y-1.5 text-sm">
            <p className="font-medium">批量执行结果</p>
            <div className="divide-y rounded-md border">
              {batchResults.map((item) => (
                <p key={item.name} className={`break-all p-2 ${item.error ? "text-danger" : "text-success-foreground"}`}>
                  {item.error ? `${item.name}：失败 —— ${item.error}` : `${item.name}：成功${item.message ? `（${item.message}）` : ""}`}
                </p>
              ))}
            </div>
          </div>
        )}
      </div>
      <DialogFooter>
        <Button variant="outline" onClick={close} disabled={busy}>关闭</Button>
        {selectedCount >= 2 ? (
          <Button variant={batchRows.length ? "outline" : "default"} disabled={busy || !targetAccountId} onClick={() => void loadBatchPreview()}>
            {busy ? "处理中…" : batchRows.length ? "刷新批量预览" : "批量预览"}
          </Button>
        ) : (
          <Button variant={preview ? "outline" : "default"} disabled={busy || !singleProjectId || !targetAccountId} onClick={() => void loadPreview()}>
            {busy ? "处理中…" : preview ? "刷新预览" : "预览项目"}
          </Button>
        )}
        {selectedCount === 1 && preview && choices && (
          <Button
            disabled={busy || (requiresRemovalConfirmation(preview, choices) && !choices.acknowledgedRemovals)}
            onClick={() => void apply()}
          >确认{preview.target ? "同步" : "复制"}</Button>
        )}
        {selectedCount >= 2 && batchRows.length > 0 && (
          <Button
            disabled={busy || readyRows.length === 0 || batchResults.length > 0}
            onClick={() => void applyBatch()}
          >
            {busy ? "处理中…" : batchResults.length > 0 ? "批量执行完成" : "确认批量执行"}
          </Button>
        )}
      </DialogFooter>
    </DialogContent>
  );
}