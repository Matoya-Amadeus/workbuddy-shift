import { useEffect, useState } from "react";
import { FileUp, Loader2 } from "lucide-react";
import { toast } from "sonner";

import { ImportProbeReport } from "@/components/import-accounts-dialog";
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
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import * as api from "@/lib/api";
import { MIN_PASSWORD_LENGTH, importSummary, submitEncryptedImport } from "@/lib/encrypted-backup";
import type { ImportResult } from "@/lib/types";

interface Props {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** 导入完成回调（后端返回的新增/覆盖/跳过计数），由页面用来刷新账号列表。 */
  onImported?: (report: ImportResult) => void;
}

/**
 * 加密导入弹框（issue #186）：选加密备份文件 → 输入口令 → 后端解密并合并。
 *
 * 与「导入备份」的区别：加密文件是**整份**账号集，因此没有预览勾选环节，
 * 合并语义完全一样（按 uid 去重覆盖、保留本地展示字段、缺 id 补齐）。
 *
 * T23：与「导入备份」同口径地做**只读探活**——后端在写库前对每个账号发一次请求
 * （绝不刷新、绝不重试），结论逐账号展示（`ImportProbeReport`）。勾选「跳过有效性检查」
 * 则一个请求都不发，行为与改造前逐字一致；失效账号**照样导入**（只标记、不拦截）。
 *
 * 口令输入框 `type="password"`，不回显；提交中禁用按钮。口令不足 8 位时
 * `submitEncryptedImport` 直接返回 `invalid`，不会发起任何请求。
 */
export function EncryptedImportDialog({ open, onOpenChange, onImported }: Props) {
  const [filePath, setFilePath] = useState("");
  const [password, setPassword] = useState("");
  const [skipProbe, setSkipProbe] = useState(false);
  const [busy, setBusy] = useState(false);
  const [picking, setPicking] = useState(false);
  const [error, setError] = useState("");
  const [report, setReport] = useState<ImportResult | null>(null);

  useEffect(() => {
    if (open) {
      setFilePath("");
      setPassword("");
      setSkipProbe(false);
      setBusy(false);
      setPicking(false);
      setError("");
      setReport(null);
    }
  }, [open]);

  async function chooseFile() {
    if (busy || picking) return;
    setPicking(true);
    setError("");
    try {
      const path = await api.openFileDialog({
        title: "选择加密备份",
        multiple: false,
        directory: false,
        filters: [{ name: "加密备份", extensions: ["json"] }],
      });
      if (path) {
        setFilePath(path);
        // 换文件就清掉上一次的导入摘要，避免"新选的文件 + 旧结果"同时展示。
        setReport(null);
      }
    } catch (e) {
      setError(api.asError(e));
    } finally {
      setPicking(false);
    }
  }

  async function doImport() {
    if (busy || !filePath) return;
    setBusy(true);
    setError("");
    setReport(null);
    try {
      const outcome = await submitEncryptedImport(password, {
        // 文件已在上一步选定：这里只是把已有路径交给流程，保证"校验没过不发请求"仍成立。
        pickPath: async () => filePath || null,
        // 第三参由弹窗自己决定（跳过探活 = 离线导入），纯逻辑层不需要知道这个开关。
        run: (path, secret) => api.importAccountsEncrypted(path, secret, skipProbe),
      });
      switch (outcome.status) {
        case "invalid":
          setError(outcome.error);
          return;
        case "canceled":
          return;
        case "failed":
          setError(api.asError(outcome.error));
          return;
        case "done": {
          setReport(outcome.report);
          setPassword("");
          toast.success("导入成功", { description: importSummary(outcome.report) });
          onImported?.(outcome.report);
          return;
        }
      }
    } catch (e) {
      setError(api.asError(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="min-w-0 overflow-x-hidden">
        <DialogHeader>
          <DialogTitle>导入加密备份</DialogTitle>
          <DialogDescription>
            选择本工具导出的加密备份文件，输入导出时设置的口令。
          </DialogDescription>
        </DialogHeader>

        <div className="space-y-2">
          <div className="flex items-center gap-2">
            <Button variant="outline" onClick={() => void chooseFile()} disabled={busy || picking}>
              {picking ? <Loader2 className="animate-spin" /> : <FileUp />}
              选择文件
            </Button>
            {filePath && <span className="truncate text-xs text-muted-foreground">{filePath}</span>}
          </div>

          <Label htmlFor="encrypted-import-password">备份口令</Label>
          <Input
            id="encrypted-import-password"
            type="password"
            autoComplete="current-password"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            placeholder={`至少 ${MIN_PASSWORD_LENGTH} 位`}
            disabled={busy}
          />
          <p className="text-xs leading-5 text-muted-foreground">
            口令只用于本机解密，不会上传。口令错误或文件损坏时不会导入任何账号。
          </p>

          {/* T23：与「导入备份」同一个开关。放在口令之后、错误提示之前：用户先确认凭证，
              再决定要不要联网校验——勾上就一个请求都不发。 */}
          {!report && (
            <div className="space-y-1 rounded-md border px-3 py-2">
              <label className="flex cursor-pointer items-center gap-2 text-sm">
                <input
                  type="checkbox"
                  className="size-4 accent-primary"
                  checked={skipProbe}
                  disabled={busy}
                  onChange={(e) => setSkipProbe(e.target.checked)}
                />
                跳过有效性检查（离线导入）
              </label>
              <p className="text-[11px] leading-4 text-muted-foreground">
                不联网、不产生任何请求；导入的账号仅作资料记录，不会自动续期、也不能用于切号；要使用需重新登录（OAuth）或完成安全交接。
              </p>
            </div>
          )}
        </div>

        {/* T23：导入期间的分阶段说明。
            「进度可感」不是进度条：解密与逐账号探活在**同一个** IPC/HTTP 调用里完成
            （不为它新增路由，也不让 core 为进度改签名——明文导入共用那条实现），
            所以界面无从知道"第几个"。这里如实交代正在做哪几件事、以及为什么可能
            要等十几秒，让用户在 50 个账号时不会以为卡死；按钮同时禁用，避免重复提交。 */}
        {busy && (
          <Alert>
            <AlertTitle>正在导入</AlertTitle>
            <AlertDescription className="space-y-1">
              <span className="block">
                先解密备份，再逐账号校验一次有效性（每个账号恰好 1 次只读请求，不刷新
                token、不重试），最后合并写入账号库。
              </span>
              <span className="block text-xs">
                账号较多时（例如 50 个）需要数十秒；期间界面可以正常操作，校验结论不会阻止导入。
              </span>
            </AlertDescription>
          </Alert>
        )}

        {error && (
          <Alert variant="destructive">
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        )}

        {report && (
          <Alert>
            <AlertTitle>导入完成</AlertTitle>
            <AlertDescription className="space-y-1">
              <span className="block">{importSummary(report)}</span>
              <span className="block text-xs">token 可能已过期，切换后可能需要重新登录。</span>
            </AlertDescription>
          </Alert>
        )}

        {/* 逐账号探活结论（与「导入备份」同一份组件、同一套口径）。 */}
        {report && <ImportProbeReport probes={report.probes ?? []} />}

        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)} disabled={busy}>
            {report ? "完成" : "取消"}
          </Button>
          {!report && (
            <Button onClick={() => void doImport()} disabled={busy || !filePath}>
              {busy ? <Loader2 className="animate-spin" /> : null}
              {busy ? "正在导入…" : "导入"}
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
