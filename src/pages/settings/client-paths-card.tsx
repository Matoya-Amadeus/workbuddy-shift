import { useCallback, useEffect, useMemo, useState } from "react";
import { FolderOpen, RotateCcw, TriangleAlert } from "lucide-react";
import { toast } from "sonner";

import { Button } from "@/components/ui/button";
import { CardContent } from "@/components/ui/card";
import * as api from "@/lib/api";
import {
  CLIENT_PATH_ROWS,
  expectedExeNameForDirectory,
  installerPathFromDirectory,
  type ClientPathRow,
} from "@/lib/client-paths";
import type {
  ClientPathSlotView,
  ClientPathsOverview,
  ClientPathSource,
} from "@/lib/types";

import { SettingsGroup } from "./rows";

/**
 * 「客户端路径」卡（issue #74 / T12）。
 *
 * 为什么需要手动指定：自动探测是按「进程 → 缓存 → 注册表 → 快捷方式 → 常见目录」猜，
 * 装在 `D:\绿色软件\…`、盘符根或改过名的目录、且注册表没有条目的机器上全部落空。
 * 这里让用户直接指认四类客户端的安装位置，保存后**立即生效**（写进本机
 * `client_paths.json`，不进设置包——换机后那台机器的路径几乎一定不同）。
 *
 * 三条交互约定：
 * - **失效不阻断**：手动路径指向丢失文件时后端静默回退自动探测，这里只标黄提示；
 * - **文件名不像要二次确认**：选了 `SomethingElse.exe` 时后端不写盘，卡片里就地弹
 *   一行确认（「文件名不像 …，仍要使用吗？」），确认后才带 `force` 重发；
 * - **行锚点**：每行有 `client-paths-<slot>` 的 id，账号页「打开失败 → 选择安装位置」
 *   直接落到对应那一行（见 `@/lib/client-paths` 的 `clientPathSettingsHref`）。
 */

/** 来源档位的中文标签（后端只给稳定状态码，文案在前端）。 */
const SOURCE_LABELS: Record<ClientPathSource, string> = {
  manual: "手动指定",
  process: "运行中的进程",
  cache: "上次的缓存",
  registry: "注册表",
  shortcut: "开始菜单 / 桌面快捷方式",
  scan: "常见目录扫描",
  auto: "自动检测",
};

/** 「已检测到」那一行的说明；找不到时给出与探测链一致的提示。 */
function resolvedText(view: ClientPathSlotView | undefined, row: ClientPathRow): string {
  if (!view) return "读取中…";
  if (!view.resolvedPath) {
    return `未检测到 ${row.expectedName}，可手动指定安装位置`;
  }
  const source = view.resolvedSource ? SOURCE_LABELS[view.resolvedSource] : "自动检测";
  return `${view.resolvedPath}（来源：${source}）`;
}

/** 一次待确认的写入：文件名不像该客户端程序，等用户点「仍要使用」。 */
interface PendingConfirm {
  slot: ClientPathRow["slot"];
  path: string;
  message: string;
}

export function ClientPathsCard() {
  const [overview, setOverview] = useState<ClientPathsOverview | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  /** 正在读盘的 slot（保存 / 恢复时禁用该行按钮，避免连点写两次）。 */
  const [busySlot, setBusySlot] = useState<string | null>(null);
  const [confirm, setConfirm] = useState<PendingConfirm | null>(null);
  /** 网页版（没有文件对话框）时逐行的手动输入值；桌面版不用它。 */
  const [drafts, setDrafts] = useState<Record<string, string>>({});

  const load = useCallback(async (): Promise<void> => {
    try {
      const data = await api.getClientPaths();
      setOverview(data);
      setLoadError(null);
    } catch (e) {
      // 读失败不把整张卡变成错误态：行标题与按钮仍可用（写操作会给出自己的错误）。
      setLoadError(api.asError(e));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const views = useMemo(() => {
    const map = new Map<string, ClientPathSlotView>();
    for (const view of overview?.slots ?? []) map.set(view.slot, view);
    return map;
  }, [overview]);

  /** WebUI 没有系统文件对话框：只保留「恢复自动检测」，并说清原因。 */
  const dialogAvailable = !api.isWebui();

  /**
   * 提交一个手动路径；`force = false` 时先看后端是否要求二次确认。
   *
   * 顺序固定：先 confirm 再 save，绝不「先信前端猜的文件名」——文件名规则只在 core 一处。
   */
  const submit = useCallback(
    async (row: ClientPathRow, path: string, force: boolean): Promise<void> => {
      if (!path.trim()) return;
      setBusySlot(row.slot);
      try {
        const result = await api.saveClientPath(row.slot, path.trim(), force);
        if (!result.saved && result.needsConfirm) {
          setConfirm({
            slot: row.slot,
            path: path.trim(),
            message: result.message ?? "文件名不像该客户端的程序，仍要使用吗？",
          });
          return;
        }
        setConfirm(null);
        toast.success(`已保存 ${row.label} 的安装位置`);
        await load();
      } catch (e) {
        // 硬错误（相对路径 / 不存在 / 是目录）由 core 给中文说明，原样展示。
        toast.error(`保存 ${row.label} 的安装位置失败`, { description: api.asError(e) });
      } finally {
        setBusySlot(null);
      }
    },
    [load],
  );

  const pickFile = useCallback(
    async (row: ClientPathRow): Promise<void> => {
      try {
        const picked = await api.openFileDialog({
          title: `选择 ${row.label} 的程序`,
          // Windows 上按扩展名过滤掉无关文件；macOS 的 `.app` 是包，不做过滤。
          filters:
            api.desktopPlatform() === "windows"
              ? [{ name: row.expectedName, extensions: ["exe"] }]
              : undefined,
        });
        if (!picked) return;
        await submit(row, picked, false);
      } catch (e) {
        toast.error("打开文件选择失败", { description: api.asError(e) });
      }
    },
    [submit],
  );

  const pickDirectory = useCallback(
    async (row: ClientPathRow): Promise<void> => {
      try {
        const picked = await api.openDirectoryDialog({ title: `选择 ${row.label} 的安装目录` });
        if (!picked) return;
        // 目录对话框只给目录：拼上该客户端的程序名再交给 core 校验（规则在 core 一处）。
        // 旧版安装目录（CodeBuddy / CodeBuddy CN）里仍是旧程序名，交给 helper 判定。
        const path = installerPathFromDirectory(
          picked,
          expectedExeNameForDirectory(row, picked),
          api.desktopPlatform() === "macos" ? "/" : "\\",
        );
        await submit(row, path, false);
      } catch (e) {
        toast.error("打开目录选择失败", { description: api.asError(e) });
      }
    },
    [submit],
  );

  const reset = useCallback(
    async (row: ClientPathRow): Promise<void> => {
      setBusySlot(row.slot);
      try {
        await api.resetClientPath(row.slot);
        toast.success(`${row.label} 已恢复自动检测`);
        await load();
      } catch (e) {
        toast.error(`恢复 ${row.label} 的自动检测失败`, { description: api.asError(e) });
      } finally {
        setBusySlot(null);
      }
    },
    [load],
  );

  return (
    <SettingsGroup id="settings-client-paths" title="客户端路径">
      <CardContent className="space-y-0 p-0">
        <p className="px-4 pb-2 text-xs leading-5 text-muted-foreground/75 sm:px-5">
          自动探测找不到客户端（装在非常规目录、便携版、注册表没有条目）时，在这里直接指认安装位置。
          只影响本机，不随设置包换机；保存后立即生效。
        </p>
        {CLIENT_PATH_ROWS.map((row, index) => {
          const view = views.get(row.slot);
          const stale = view?.manualState === "stale";
          const busy = busySlot === row.slot;
          const pending = confirm?.slot === row.slot ? confirm : null;
          return (
            <div
              key={row.slot}
              id={`client-paths-${row.slot}`}
              /*
               * `scroll-mt-24`：这一行是账号页「选择安装位置」与 `#client-paths-<slot>`
               * 深链的落点，留出 sticky 顶栏的高度，跳过来不会只看到半行。
               */
              className={`scroll-mt-24 border-b border-border/50 px-4 py-3 sm:px-5 ${
                index === CLIENT_PATH_ROWS.length - 1 ? "border-b-0" : ""
              }`}
            >
              <div className="flex min-w-0 flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
                <div className="min-w-0">
                  <div className="text-[13px] font-medium leading-4">{row.label}</div>
                  <p className="mt-1 break-all text-xs leading-4 text-muted-foreground/75">
                    当前：{resolvedText(view, row)}
                  </p>
                </div>
                <div className="flex shrink-0 flex-wrap items-center gap-2">
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    disabled={busy || !dialogAvailable}
                    title={dialogAvailable ? "选择一个程序文件" : "网页版无法打开系统文件对话框"}
                    onClick={() => void pickFile(row)}
                  >
                    <FolderOpen aria-hidden />
                    选择文件
                  </Button>
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    disabled={busy || !dialogAvailable}
                    title={dialogAvailable ? "选择一个安装目录" : "网页版无法打开系统目录对话框"}
                    onClick={() => void pickDirectory(row)}
                  >
                    <FolderOpen aria-hidden />
                    选择文件夹
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    disabled={busy || (view?.manualState ?? "unset") === "unset"}
                    onClick={() => void reset(row)}
                  >
                    <RotateCcw aria-hidden />
                    恢复自动检测
                  </Button>
                </div>
              </div>
              {!dialogAvailable ? (
                /*
                 * 网页版的退路：没有系统文件对话框，但同机的用户仍可能想改这个值
                 * （常见场景是 SSH / 局域网访问自己的机器）。给一个直接粘贴路径的输入框，
                 * 校验规则与对话框路径完全相同——都交给 core，前端不自己判。
                 */
                <form
                  className="mt-2 flex min-w-0 flex-wrap items-center gap-2"
                  onSubmit={(event) => {
                    event.preventDefault();
                    void submit(row, drafts[row.slot] ?? "", false);
                  }}
                >
                  <input
                    aria-label={`${row.label} 的安装位置`}
                    className="min-w-0 flex-1 rounded-md border border-border/60 bg-background px-2 py-1 text-xs leading-5"
                    placeholder={`例如 ${row.expectedName} 的完整路径`}
                    value={drafts[row.slot] ?? ""}
                    onChange={(event) =>
                      setDrafts((current) => ({ ...current, [row.slot]: event.target.value }))
                    }
                  />
                  <Button type="submit" size="sm" variant="outline" disabled={busy}>
                    保存路径
                  </Button>
                </form>
              ) : null}
              {stale && view?.manualMessage ? (
                <p className="mt-2 flex items-start gap-1.5 rounded-md border border-warning-border bg-warning-soft px-2 py-1 text-[11px] leading-4 text-warning-foreground">
                  <TriangleAlert className="mt-0.5 size-3.5 shrink-0" aria-hidden />
                  <span>{view.manualMessage}</span>
                </p>
              ) : null}
              {pending ? (
                <div className="mt-2 rounded-md border border-warning-border bg-warning-soft px-2 py-1.5 text-[11px] leading-4 text-warning-foreground">
                  <p className="break-all">{pending.message}</p>
                  <div className="mt-1.5 flex flex-wrap items-center gap-2">
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      disabled={busy}
                      onClick={() => {
                        setConfirm(null);
                        void submit(row, pending.path, true);
                      }}
                    >
                      仍要使用
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      disabled={busy}
                      onClick={() => setConfirm(null)}
                    >
                      取消
                    </Button>
                  </div>
                </div>
              ) : null}
            </div>
          );
        })}
        {loadError ? (
          <div className="flex flex-wrap items-center gap-2 px-4 pb-3 text-xs leading-4 text-muted-foreground sm:px-5">
            <span>读取客户端路径失败：{loadError}</span>
            <Button type="button" size="sm" variant="ghost" onClick={() => void load()}>
              重试
            </Button>
          </div>
        ) : null}
        {!dialogAvailable ? (
          <p className="px-4 pb-3 text-[11px] leading-4 text-muted-foreground/75 sm:px-5">
            网页版无法打开系统文件对话框：可在桌面版中选择，或手动编辑数据目录下的
            client_paths.json。
          </p>
        ) : null}
      </CardContent>
    </SettingsGroup>
  );
}
