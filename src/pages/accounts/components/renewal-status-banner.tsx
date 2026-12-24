import type { ReactNode } from "react";

import { AlertTriangle, Eye, Loader2, RotateCw, ShieldCheck } from "lucide-react";
import { Link } from "react-router-dom";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import * as api from "@/lib/api";
import type { RenewalTone } from "../renewal-ownership";
import { renewalBannerModel } from "../renewal-ownership";
import type { RenewalOwnershipController } from "../hooks/use-renewal-ownership";
import { cn } from "@/lib/utils";

/** 状态条语气 → 容器类（语义 token，不写字面色值）。 */
const TONE_CONTAINER: Record<RenewalTone, string> = {
  success: "border-success-border bg-success-soft",
  warning: "border-warning-border bg-warning-soft",
  danger: "border-danger-border bg-danger-soft",
  muted: "border-border bg-muted/30",
};

/** 状态条语气 → 徽标 variant。 */
const TONE_BADGE: Record<RenewalTone, "success" | "warning" | "danger" | "secondary"> = {
  success: "success",
  warning: "warning",
  danger: "danger",
  muted: "secondary",
};

const TONE_ICON: Record<RenewalTone, ReactNode> = {
  success: <ShieldCheck className="size-4 shrink-0 text-success" />,
  warning: <AlertTriangle className="size-4 shrink-0 text-warning" />,
  danger: <AlertTriangle className="size-4 shrink-0 text-danger" />,
  muted: <Eye className="size-4 shrink-0 text-muted-foreground" />,
};

/**
 * 账号页顶部状态条（CONTRACT-V2-FROZEN 第 4 节 UI 最低范围）。
 *
 * 只展示后端快照的结论：设备角色（readonly → 零请求说明）+ 各 owner 状态计数 +
 * 上次续期结果未知的 inflight 数。**不做任何本机进程推断**；读取失败时明确写出
 * 「续期按钮已按 fail-closed 暂停」，并给出重试与设置页入口。
 */
export function RenewalStatusBanner({
  controller,
  guide,
  variant,
}: {
  controller: RenewalOwnershipController;
  /**
   * ISS-10：迁移期的「逐个处理」入口。只在**有账号需要用户动手**时由调用方传入；
   * 不传（或 remaining 为 0）时本组件渲染与改动前逐字一致。
   */
  guide?: { remaining: number; open: boolean; onToggle: () => void };
  /** 当前档位：状态条计数只统计本档位账号（与页面列表、待办队列同口径）。 */
  variant?: "cn" | "ai";
}) {
  const { snapshot, loading, error, refresh } = controller;
  const model = renewalBannerModel(snapshot, guide?.remaining ?? 0, variant);
  const settingsHref = "/settings#settings-renewal-role";
  // 演示 / 截图模式没有后端：整块状态条不渲染（避免显示成「读取失败」）。
  if (api.isDemoMode()) return null;
  const settingsLink = (
    <Link
      to={settingsHref}
      className="font-medium text-primary underline-offset-2 hover:underline"
    >
      设置 → 续期主机与只读
    </Link>
  );

  if (error) {
    return (
      <div
        role="status"
        className={cn("mb-4 rounded-xl border px-4 py-3 text-xs leading-5", TONE_CONTAINER.warning)}
      >
        <div className="flex flex-wrap items-start justify-between gap-2">
          <div className="min-w-0">
            <p className="flex items-center gap-1.5 text-[13px] font-semibold text-foreground">
              <AlertTriangle className="size-4 shrink-0 text-warning" />
              续期所有权状态读取失败
            </p>
            <p className="mt-1 text-muted-foreground">
              续期按钮已按 fail-closed 暂停，不会发出任何刷新令牌请求。原因：{error}
            </p>
            <p className="mt-0.5 text-muted-foreground/75">
              可点「重试」再读一次；若是设备角色配置问题，到 {settingsLink ?? "设置页"} 检查。
            </p>
          </div>
          <Button type="button" size="sm" variant="outline" onClick={refresh}>
            <RotateCw />
            重试
          </Button>
        </div>
      </div>
    );
  }

  if (!model) {
    return (
      <div className="mb-4 flex items-center gap-2 rounded-xl border border-border/60 bg-muted/30 px-4 py-2.5 text-xs text-muted-foreground">
        <Loader2 className={cn("size-3.5", loading && "animate-spin")} />
        正在读取续期所有权状态…
      </div>
    );
  }

  return (
    <div
      role="status"
      aria-live="polite"
      className={cn("mb-4 rounded-xl border px-4 py-3", TONE_CONTAINER[model.tone])}
    >
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="min-w-0">
          <p className="flex flex-wrap items-center gap-2 text-[13px] font-semibold text-foreground">
            {TONE_ICON[model.tone]}
            {model.title}
            <Badge variant={TONE_BADGE[model.tone]} className="h-5 shrink-0">
              {snapshot?.role === "readonly" ? "只读副机" : "续期主机"}
            </Badge>
          </p>
          <p className="mt-1 text-xs leading-5 text-muted-foreground">{model.body}</p>
          {model.items.length > 0 ? (
            <ul className="mt-1.5 flex flex-wrap gap-1.5">
              {model.items.map((item) => (
                <li
                  key={item.label}
                  className="rounded-full border border-border/60 bg-background/60 px-2 py-0.5 text-[11px] text-muted-foreground"
                >
                  {item.label} <span className="tabular-nums font-medium text-foreground">{item.count}</span>
                </li>
              ))}
            </ul>
          ) : null}
          <p className="mt-1 text-[11px] leading-4 text-muted-foreground/75">
            {settingsLink}
            {" · "}
            <button
              type="button"
              className="underline-offset-2 hover:underline"
              onClick={refresh}
            >
              刷新状态
            </button>
          </p>
        </div>
        {guide && guide.remaining > 0 ? (
          <Button
            type="button"
            size="sm"
            variant={guide.open ? "ghost" : "outline"}
            className="shrink-0"
            aria-expanded={guide.open}
            onClick={guide.onToggle}
          >
            {guide.open ? "收起逐个处理" : `逐个处理（${guide.remaining}）`}
          </Button>
        ) : null}
      </div>
    </div>
  );
}
