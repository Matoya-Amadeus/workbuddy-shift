import { useCallback, useRef, useState } from "react";
import { useNavigate } from "react-router-dom";
import { toast } from "sonner";

import * as api from "@/lib/api";
import { clientPathSettingsHref, clientPathSlotFor } from "@/lib/client-paths";
import { DEMO_UNAVAILABLE_MESSAGE } from "@/lib/demo-mode";
import type { AppStatus, OpenClientKind, WbVariant } from "@/lib/types";
import { variantAppName, variantCodebuddyIdeName } from "@/lib/variant";
import { useAccountsStore } from "@/stores/accounts";

import {
  beginOpening,
  EMPTY_OPENING_KINDS,
  endOpening,
  type OpeningKinds,
} from "./opening-kinds";

/**
 * R9-10：账号页页头三个状态图标的「打开 / 聚焦 / 重新探测」动作。
 *
 * 从 `use-accounts-page` 拆出来，只负责这一件事：判定「是否已安装」、按图标分别记录
 * 「正在打开」（`openingKinds` 是**集合**，一个图标在打开时不会锁住另外两个）、
 * 成功 / 失败 toast，以及启动后延迟刷新让图标跟上。
 *
 * 状态用 `useRef` + `useState` 两份：ref 是同一 tick 内的幂等守卫（连点同一个图标只发一次
 * 请求），state 只负责渲染。跨图标并发是允许的（不同客户端互不影响）。
 */

/** 启动 / 聚焦成功后延迟刷新，让「运行中」图标跟上（不阻塞按钮解锁）。 */
const REFRESH_AFTER_OPEN_MS = 1500;

/** 客户端展示名（按当前档位；CLI 无档位）。 */
export function clientLabel(kind: OpenClientKind, variant: WbVariant): string {
  switch (kind) {
    case "workbuddy":
      return variantAppName(variant);
    case "codebuddy-ide":
      return variantCodebuddyIdeName(variant);
    case "codebuddy-cli":
      return "CodeBuddy CLI";
  }
}

/**
 * 「WorkBuddy 装了没」的唯一判据（issue #73 / T14）。
 *
 * 状态接口的 `appPath` 改成**只读缓存**之后，就不能再拿「appPath 非空」当安装判据了：
 * 缓存没建立时它会合法地为空。后端为此新增 `installed`（一次 `stat`，毫秒级）。
 * 旧后端 / 演示数据没有这个字段（`undefined`）时回退到旧判据，行为不变。
 *
 * 页头图标（`tool-status.tsx`）与「点击该图标该打开还是只重检」共用这一份口径：
 * 两处各写一遍必然会漂移，而漂移的症状是「图标说装了，点下去却只重新检测」。
 */
export function workbuddyStatusInstalled(status: AppStatus | null | undefined): boolean {
  if (!status) return false;
  if (typeof status.installed === "boolean") return status.installed;
  return Boolean(status.appPath && status.appPath.trim());
}

/**
 * 实时读取「是否已安装」。
 *
 * 刷新后 store 已经更新，但闭包捕获的 `status` / `clientStatus` 仍是本次渲染的旧值，
 * 因此这里直接读 store 快照，避免「刚刷新到、却按旧值判未安装」。
 */
export function clientInstalled(kind: OpenClientKind): boolean {
  const snapshot = useAccountsStore.getState();
  switch (kind) {
    case "workbuddy":
      // issue #73 / T14：状态接口的 appPath 改成只读缓存后，安装判据交给后端新字段
      // `installed`；旧后端不返回它时回退到「appPath 非空」（与 `workbuddyStatusInstalled` 同口径）。
      return workbuddyStatusInstalled(snapshot.status);
    case "codebuddy-ide":
      return Boolean(snapshot.clientStatus.codebuddyCnIde?.installed);
    case "codebuddy-cli":
      return snapshot.clientStatus.codebuddyCli?.installed === true;
  }
}

interface UseClientOpenOptions {
  variant: WbVariant;
  /** WorkBuddy 的运行态刷新（store 提供）。 */
  refreshStatus: (signal?: AbortSignal) => Promise<void>;
  /** CodeBuddy IDE（国内版）状态刷新。 */
  refreshCodebuddyCnIdeStatus: () => Promise<void>;
  /** CodeBuddy CLI 状态刷新。 */
  refreshCodebuddyCliStatus: () => Promise<void>;
}

export interface ClientOpenActions {
  /** 正在打开 / 聚焦的图标集合；每个图标只按自己是否在集合里决定 disabled。 */
  openingKinds: OpeningKinds;
  /**
   * 点击已安装的客户端：运行中聚焦、未运行启动、CLI 新开终端。
   * 返回是否真的打开了（未安装 / 演示模式 / 打开失败 / 正在打开为 false）。
   */
  onOpenClient: (kind: OpenClientKind) => Promise<boolean>;
  /** 点击未安装的客户端：只重新探测，不启动。 */
  onRefreshClient: (kind: OpenClientKind) => Promise<void>;
}

export function useClientOpen({
  variant,
  refreshStatus,
  refreshCodebuddyCnIdeStatus,
  refreshCodebuddyCliStatus,
}: UseClientOpenOptions): ClientOpenActions {
  const navigate = useNavigate();
  const [openingKinds, setOpeningKinds] = useState<OpeningKinds>(EMPTY_OPENING_KINDS);
  /** 同一 tick 内的幂等守卫：state 更新是异步的，连点会漏过 `openingKinds` 判断。 */
  const openingRef = useRef<OpeningKinds>(EMPTY_OPENING_KINDS);

  const begin = useCallback((kind: OpenClientKind): boolean => {
    const next = beginOpening(openingRef.current, kind);
    if (next === null) return false;
    openingRef.current = next;
    setOpeningKinds(next);
    return true;
  }, []);

  const end = useCallback((kind: OpenClientKind): void => {
    const next = endOpening(openingRef.current, kind);
    openingRef.current = next;
    setOpeningKinds(next);
  }, []);

  /** 重新探测单个客户端状态：WorkBuddy 走 refreshStatus，IDE / CLI 各自刷新。 */
  const refreshClientForKind = useCallback(
    async (kind: OpenClientKind): Promise<void> => {
      switch (kind) {
        case "workbuddy":
          // issue #73 / T14：状态接口不再探测，`refreshStatus` 只是重读缓存。
          // 「点击未检测到的图标 → 重新检测」必须真的跑一次探测链，否则用户点了什么也不会变
          // （页面会永远停在「未检测到」）。`getClientPaths` 是那条链的公开入口：它按档位
          // 解析并把结果写回 `workbuddy_exe.json` 缓存，紧接着的 refreshStatus 才读得到新路径。
          await api.getClientPaths();
          await refreshStatus();
          return;
        case "codebuddy-ide":
          await refreshCodebuddyCnIdeStatus();
          return;
        case "codebuddy-cli":
          await refreshCodebuddyCliStatus();
          return;
      }
    },
    [refreshStatus, refreshCodebuddyCnIdeStatus, refreshCodebuddyCliStatus],
  );

  /** 点击未安装的客户端：只重新探测，刷新后仍缺失则提示「未检测到」。 */
  const onRefreshClient = useCallback(
    async (kind: OpenClientKind): Promise<void> => {
      if (api.isDemoMode()) {
        toast.info(DEMO_UNAVAILABLE_MESSAGE);
        return;
      }
      if (!begin(kind)) return;
      try {
        await refreshClientForKind(kind);
        if (!clientInstalled(kind)) {
          toast.info(`未检测到 ${clientLabel(kind, variant)}`);
        }
      } finally {
        end(kind);
      }
    },
    [begin, end, refreshClientForKind, variant],
  );

  /** 打开 / 聚焦客户端：运行中聚焦、未运行启动、CLI 新开终端；未安装转去重新探测。 */
  const onOpenClient = useCallback(
    async (kind: OpenClientKind): Promise<boolean> => {
      if (api.isDemoMode()) {
        toast.info(DEMO_UNAVAILABLE_MESSAGE);
        return false;
      }
      if (!clientInstalled(kind)) {
        await onRefreshClient(kind);
        return false;
      }
      if (!begin(kind)) return false;
      let opened = false;
      try {
        const result = await api.openClient(kind, kind === "codebuddy-cli" ? null : variant);
        opened = true;
        const label = clientLabel(kind, variant);
        if (result.action === "focused") {
          toast.success(`已切换到 ${label} 前台`);
        } else if (result.action === "launched") {
          toast.success(`正在打开 ${label}`);
        } else {
          toast.success("已打开 CodeBuddy CLI 终端");
        }
        window.setTimeout(() => {
          void refreshClientForKind(kind);
        }, REFRESH_AFTER_OPEN_MS);
      } catch (error) {
        // issue #74 / T13：启动失败的提示里带「选择安装位置」，直达设置页「客户端路径」
        // 并落到对应档位那一行——用户看到的错误原文（含尝试路径）保持不变，
        // 只是多了一条不用自己翻设置的出路。CLI 没有可指定的安装位置，按钮落到整张卡。
        const slot = clientPathSlotFor(kind, variant);
        toast.error("打开失败", {
          description: api.asError(error),
          action: {
            label: "选择安装位置",
            onClick: () => navigate(clientPathSettingsHref(slot)),
          },
        });
      } finally {
        end(kind);
      }
      return opened;
    },
    [begin, end, navigate, onRefreshClient, refreshClientForKind, variant],
  );

  return { openingKinds, onOpenClient, onRefreshClient };
}
