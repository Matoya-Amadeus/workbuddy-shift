import { useEffect, useRef, useState } from "react";
import { FileUp, Loader2 } from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import * as api from "@/lib/api";
import { DEFAULT_VARIANT, variantLabel } from "@/lib/variant";
import type { ImportPreviewAccount, ImportProbeResult, ImportResult, WbVariant } from "@/lib/types";

import {
  describeImportProgress,
  EmptyImportNotice,
  ImportErrorAlert,
  previewSummary,
  readFailureMessage,
} from "./import-accounts-dialog-feedback";

/**
 * 探活结论区一次最多渲染多少条。
 *
 * 导入 11 个账号时列表还能看，几百个就会把弹窗撑成一整屏；超出折叠成
 * 「显示全部 N 条」按钮，用户要排查时再展开。
 */
const PROBE_LIST_LIMIT = 20;

/**
 * 文件读取超时阈值：`readAsText` 在文件被占用、OneDrive / 网络位置占位时可能一直不回调，
 * 挂 15 秒后主动 `abort()`，落到与 `onerror` 同一套错误分支。
 */
const IMPORT_READ_TIMEOUT_MS = 15_000;

interface Props {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** 导入完成后回调（参数为导入结果计数，附所选账号中的加密凭据数）。 */
  onImported?: (result: {
    imported: number;
    skipped: number;
    overwritten: number;
    encrypted: number;
  }) => void;
  /** 当前档位；仅用于文案，导入结果按文件内各账号自身的档位归类。 */
  variant?: WbVariant;
}

/**
 * 导入预览账号展示名（脱敏展示：昵称/邮箱/uid）。
 * 只接受字符串：旧后端可能把信封对象透传进来，渲染对象会触发 React error #31（白屏）。
 */
export function previewLabel(a: ImportPreviewAccount): string {
  const asLabel = (v: unknown) => (typeof v === "string" ? v : "");
  return asLabel(a.nickname) || asLabel(a.email) || asLabel(a.uid) || `第 ${a.index + 1} 项`;
}

/**
 * 探活条目的展示名：昵称 → 邮箱 → uid → 账号 id 前 8 位 → 文件内序号。
 *
 * 逐级回退的理由与 [`previewLabel`] 相同（对象字段一律当空），但多一层 id：
 * 探活条目来自**导入后的账号记录**，第三方号池的备份可能只有 id 没有昵称/邮箱，
 * 这时「前 8 位 id」仍能让用户对上文件里的那一行。
 */
function probeLabel(p: ImportProbeResult): string {
  const asLabel = (v: unknown) => (typeof v === "string" ? v.trim() : "");
  return (
    asLabel(p.nickname) ||
    asLabel(p.email) ||
    asLabel(p.uid) ||
    asLabel(p.accountId).slice(0, 8) ||
    `第 ${p.index + 1} 项`
  );
}

/**
 * 探活结论汇总（纯函数，便于单测）：失效 / 未知 / 有效 三个计数。
 *
 * 只认三个已知取值：后端将来新增状态时按「未知」以外的值忽略，不会被算进
 * 「全部有效」——否则一个新状态就能把警告块吞掉。
 */
export function probeCounts(probes: readonly ImportProbeResult[]): {
  invalid: number;
  unknown: number;
  valid: number;
} {
  let invalid = 0;
  let unknown = 0;
  let valid = 0;
  for (const probe of probes) {
    if (probe.status === "invalid") invalid += 1;
    else if (probe.status === "unknown") unknown += 1;
    else if (probe.status === "valid") valid += 1;
  }
  return { invalid, unknown, valid };
}

/**
 * 从对话框状态算出 `api.importAccounts` 的三个实参。
 *
 * 第三参 `skipProbe` 就是「跳过有效性检查（离线导入）」：勾选即 `true`，后端会
 * 完全跳过探活（不联网、不产生任何请求），行为与 Q25 改造前逐字一致。
 *
 * 为什么单独抽成纯函数：本工程的 Vitest 跑在 **node** 环境（`vitest.config.ts`），
 * 没有 DOM，而 Radix `DialogContent` 走 Portal、`renderToStaticMarkup` 下产出空串，
 * 「勾选复选框 → 传参」这一跳无法在组件级断言。抽出来后它至少是被用例钉住的，
 * 而不是只靠评审看代码。
 */
export function importAccountsArgs(
  fileText: string,
  selected: Iterable<number>,
  skipProbe: boolean,
): [string, number[], boolean] {
  return [fileText, [...selected], skipProbe];
}

/**
 * 导入结果里的探活结论区（Q25）。
 *
 * 数据源是 `ImportResult.probes`：每个账号一条 `{ status, httpStatus, reason }`，
 * 不含 token。三种形态：
 * - 全部有效 → 一行绿色「N 个账号凭据有效」，不出现警告块；
 * - 有失效 / 未知 → 警告块：先给两句汇总（失效 = 需重新登录；未知 = 未能探活），
 *   再逐账号列出，最多 [`PROBE_LIST_LIMIT`] 条，超出折叠；
 * - 没有探活结论（跳过检查 / 加密导入 / 旧后端）→ 不渲染任何东西。
 *
 * 刻意**不**把结论塞进 toast：一次导入可能有十几个失效账号，toast 会被挤成一团
 * 且会自动消失，用户来不及核对。
 */
export function ImportProbeReport({ probes }: { probes: readonly ImportProbeResult[] }) {
  const [expanded, setExpanded] = useState(false);
  const { invalid, unknown, valid } = probeCounts(probes);
  if (probes.length === 0) return null;

  const problems = probes.filter((p) => p.status === "invalid" || p.status === "unknown");
  if (problems.length === 0) {
    return (
      <p className="rounded-lg border border-success-border bg-success-soft px-3 py-2 text-xs text-success">
        {valid} 个账号凭据有效。
      </p>
    );
  }

  const shown = expanded ? problems : problems.slice(0, PROBE_LIST_LIMIT);
  return (
    <div
      className="space-y-2 rounded-lg border border-warning-border bg-warning-soft px-3 py-2 text-xs"
      data-import-probe-report
    >
      {invalid > 0 && (
        <p className="font-medium text-danger">
          {invalid} 个账号的凭据已失效，需重新登录（仍已导入）。
        </p>
      )}
      {unknown > 0 && (
        <p className="text-warning-foreground">
          {unknown} 个账号未能探活（网络或加密凭据），建议稍后手动刷新确认。
        </p>
      )}
      <ul className="space-y-1">
        {shown.map((probe) => (
          <li key={probe.index} className="flex min-w-0 items-center gap-2">
            <span className="min-w-0 flex-1 truncate" title={probeLabel(probe)}>
              {probeLabel(probe)}
            </span>
            {probe.status === "invalid" ? (
              <Badge variant="danger">需重新登录</Badge>
            ) : (
              <Badge variant="warning">未探活</Badge>
            )}
          </li>
        ))}
      </ul>
      {!expanded && problems.length > PROBE_LIST_LIMIT && (
        <button
          type="button"
          className="cursor-pointer text-primary hover:underline"
          onClick={() => setExpanded(true)}
        >
          显示全部 {problems.length} 条
        </button>
      )}
    </div>
  );
}

/** 导入账号弹框：选 JSON 文件 → 后端解析预览 → 勾选账号 → 导入合并。 */
export function ImportAccountsDialog({
  open,
  onOpenChange,
  onImported,
  variant = DEFAULT_VARIANT,
}: Props) {
  const fileInputRef = useRef<HTMLInputElement>(null);
  const [fileName, setFileName] = useState("");
  const [fileSize, setFileSize] = useState(0);
  const [fileText, setFileText] = useState("");
  const [preview, setPreview] = useState<ImportPreviewAccount[]>([]);
  const [selected, setSelected] = useState<Set<number>>(new Set());
  const [parsing, setParsing] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  /** Q25：跳过有效性检查（离线导入），默认不勾 = 探活开。 */
  const [skipProbe, setSkipProbe] = useState(false);
  /** 导入结果（含逐账号探活结论）；非空即「已导入，等待用户看完再关窗」。 */
  const [result, setResult] = useState<(ImportResult & { encrypted: number }) | null>(null);
  /** 读取超时定时器句柄；`onload` / `onerror` / `onabort` / 卸载时统一清理。 */
  const readTimerRef = useRef<number | null>(null);

  const clearReadTimer = () => {
    if (readTimerRef.current !== null) {
      window.clearTimeout(readTimerRef.current);
      readTimerRef.current = null;
    }
  };

  useEffect(() => {
    if (open) {
      clearReadTimer();
      setFileName("");
      setFileSize(0);
      setFileText("");
      setPreview([]);
      setSelected(new Set());
      setParsing(false);
      setBusy(false);
      setError("");
      setSkipProbe(false);
      setResult(null);
    }
  }, [open]);

  // 卸载时兜底清理超时定时器，避免组件销毁后回调碰已卸载状态。
  useEffect(() => () => clearReadTimer(), []);

  function chooseFile() {
    fileInputRef.current?.click();
  }

  function onFileChange(e: React.ChangeEvent<HTMLInputElement>) {
    const file = e.target.files?.[0];
    // 清空 value，允许再次选择同一文件
    e.target.value = "";
    if (!file) return;

    // 先把文件名与解析态摆到界面上：reader 回调迟迟不来时（文件被占用 / 网络占位），
    // 用户至少能看到「选到了哪个文件、正在解析」，不会像旧版本那样整窗静默。
    setFileName(file.name);
    setFileSize(file.size);
    setFileText("");
    setPreview([]);
    setSelected(new Set());
    setError("");
    setParsing(true);

    const reader = new FileReader();
    const fail = (reason: string) => {
      clearReadTimer();
      setParsing(false);
      setError(readFailureMessage(reason));
    };
    reader.onerror = () => fail(reader.error?.message ?? "读取出错");
    reader.onabort = () => fail("读取超时或被中止");
    reader.onload = () => {
      clearReadTimer();
      const text = String(reader.result ?? "");
      setFileText(text);
      api
        .previewImportAccounts(text)
        .then((res) => {
          setPreview(res.accounts);
          setSelected(new Set(res.accounts.map((a) => a.index)));
        })
        .catch((err) => {
          setPreview([]);
          setSelected(new Set());
          setError(api.asError(err));
        })
        .finally(() => setParsing(false));
    };
    readTimerRef.current = window.setTimeout(() => reader.abort(), IMPORT_READ_TIMEOUT_MS);
    reader.readAsText(file);
  }

  const allSelected = preview.length > 0 && selected.size === preview.length;

  function toggleAll() {
    setSelected(allSelected ? new Set() : new Set(preview.map((a) => a.index)));
  }

  function toggle(index: number) {
    setSelected((prev) => {
      const next = new Set(prev);
      if (next.has(index)) next.delete(index);
      else next.add(index);
      return next;
    });
  }

  async function doImport() {
    if (busy || parsing || !fileText || selected.size === 0) return;
    setBusy(true);
    setError("");
    try {
      // 所选账号中的加密凭据数：随导入结果上报，供宿主附加能力限制提醒。
      const encrypted = preview.filter((a) => selected.has(a.index) && a.encrypted).length;
      const [text, indexes, skip] = importAccountsArgs(fileText, selected, skipProbe);
      const res = await api.importAccounts(text, indexes, skip);
      // 父级提示（toast）语义不变：仍然先回调，列表照旧刷新。
      onImported?.({
        imported: res.imported,
        skipped: res.skipped,
        overwritten: res.overwritten,
        encrypted,
      });
      // Q25：不再立即关窗 —— 探活结论要留在对话框里给用户看（toast 装不下逐账号结论）。
      setResult({ ...res, encrypted });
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
          <DialogTitle>导入账号</DialogTitle>
          <DialogDescription>
            选择 JSON 文件，勾选要导入的账号。
            {variant === "ai" &&
              `备份中的国内版与国际版账号按各自档位归类，不随当前${variantLabel(variant)}改变。`}
          </DialogDescription>
        </DialogHeader>

        <input
          ref={fileInputRef}
          type="file"
          accept=".json,application/json"
          className="hidden"
          onChange={onFileChange}
        />

        <div className="flex items-center gap-2">
          <Button variant="outline" onClick={chooseFile} disabled={busy}>
            <FileUp />
            选择文件
          </Button>
        </div>

        {fileName && (
          <p className="truncate text-xs text-muted-foreground">
            {fileName} · {fileSize} B · {describeImportProgress(fileText, parsing)}
          </p>
        )}

        {parsing && (
          <div className="flex items-center gap-2 py-4 text-sm text-muted-foreground">
            <Loader2 className="animate-spin" /> 正在解析…
          </div>
        )}

        {!result && !parsing && preview.length > 0 && (
          <>
            <div className="flex items-center justify-between text-sm">
              <span className="text-muted-foreground">
                {previewSummary(preview.length, selected.size)}
              </span>
              <button type="button" className="cursor-pointer text-primary hover:underline" onClick={toggleAll}>
                {allSelected ? "取消全选" : "全选"}
              </button>
            </div>
            <div className="max-h-56 space-y-1 overflow-y-auto pr-1">
              {preview.map((a) => (
                <label
                  key={a.index}
                  className="flex cursor-pointer items-center gap-3 rounded-md border px-3 py-2 hover:bg-accent/50"
                >
                  <input
                    type="checkbox"
                    className="size-4 accent-primary"
                    checked={selected.has(a.index)}
                    onChange={() => toggle(a.index)}
                  />
                  <span className="min-w-0 flex-1 truncate text-sm">{previewLabel(a)}</span>
                  {a.foreignEncrypted ? (
                    // 第三方号池的 `enc:v1:` 密文：本机解不开，导入会整条跳过 —— 优先于其它徽标，
                    // 否则用户只会看到「缺少 token」，然后去猜是不是文件选错了。
                    <Badge
                      variant="danger"
                      title="第三方加密池密文，需在对方工具导出明文完整凭证后重试"
                    >
                      加密池密文
                    </Badge>
                  ) : a.encrypted ? (
                    <Badge variant="secondary">加密凭据</Badge>
                  ) : (
                    !a.hasToken && <Badge variant="outline">缺少 token</Badge>
                  )}
                </label>
              ))}
            </div>
            {/* Q25：离线导入开关。放在勾选区之后、错误提示之前，用户先看到「要导入谁」再决定要不要联网探活。 */}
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
          </>
        )}

        {!result && !parsing && !error && fileName && preview.length === 0 && <EmptyImportNotice />}

        {result && <ImportProbeReport probes={result.probes ?? []} />}

        {error && <ImportErrorAlert message={error} />}

        <DialogFooter>
          {result ? (
            <Button onClick={() => onOpenChange(false)}>完成</Button>
          ) : (
            <>
              <Button variant="outline" onClick={() => onOpenChange(false)} disabled={busy}>
                取消
              </Button>
              <Button onClick={doImport} disabled={busy || parsing || selected.size === 0}>
                {busy ? "导入中…" : "导入勾选账号"}
              </Button>
            </>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
