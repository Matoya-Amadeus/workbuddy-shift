import { ArrowDown, ArrowUp, ArrowUpDown, Columns3, KeyRound, RefreshCw, Rows3, Sparkles } from "lucide-react";
import { useEffect, useState } from "react";

import { DemoAction } from "@/components/demo-action";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "@/components/ui/tooltip";
import { Separator } from "@/components/ui/separator";
import { cn } from "@/lib/utils";

import type { WbVariant } from "@/lib/types";

import { clickCooldownSeconds, keepaliveButtonState, refreshActionCopy } from "../keepalive-cooldown";
import { type SortKey, type SortState } from "../ordering";
import { RefreshOnlyMenu } from "./refresh-only-menu";

interface Props {
  /** 当前档位：国内版「签到并刷新」/ 国际版「刷新积分」（R14 T17）。 */
  variant: WbVariant;
  accountCount: number;
  /** 当前档位名（「国内版」/「国际版」），用于计数徽标的无障碍文案。 */
  accountTypeLabel: string;
  compact: boolean;
  onToggleCompact: () => void;
  /** 积分刷新或批量签到进行中。 */
  busy: boolean;
  /** 没有任何可见账号时禁用刷新。 */
  refreshDisabled: boolean;
  refreshLabel: string;
  /** 积分正在刷新（`refreshingCredits`）：「仅刷新积分」据此置灰，不看签到忙态。 */
  creditsRefreshing: boolean;
  /** 点次级菜单「仅刷新积分」（仅国内版渲染该入口）。 */
  onRefreshOnly: () => void;
  demoMode: boolean;
  onRefresh: () => void;
  keepaliveBusy: boolean;
  keepaliveDisabled: boolean;
  /**
   * 「续期」被续期闸门阻止时的原因（本机只读 / 本档位全部账号被阻止）。
   *
   * 由账号页按后端所有权快照算出来（`variantRenewalGate`）；缺省时沿用旧的
   * 「当前档位没有可续期账号」文案，老调用方与单测行为不变。
   */
  keepaliveBlockedReason?: string | null;
  /**
   * 本轮会续期的账号数（Q19）：按钮文案直接写出范围，「续期」与「只续这一档」不靠 tooltip 猜。
   */
  keepaliveCount: number;
  /**
   * 本档位里被**保活排除名单**（Q5）跳过的账号数：`> 0` 时并进按钮括号，
   * 文案读作「续期当前档位（5 个账号，已跳过 2 个）」—— 两个数同源（本档位可见账号），
   * 所以放同一对括号里；为 `0` 时只剩「（5 个账号）」，不带一个空后缀。
   *
   * 缺省 `0` = 「没有账号被排除」。做成可选（而不是必填）是为了两件事：
   * 1. 老调用方（还没接这个计数的页面 / 单测里的旧 props）不需要跟着改；
   * 2. 名单为空是最常见的情形，`undefined` 与 `0` 渲染结果必须逐字一致。
   */
  keepaliveExcludedCount?: number;
  onKeepaliveNow: () => void;
  /** 当前排序（九项单选 + 同项反转）。 */
  sort: SortState;
  /** 点击某个维度：非当前项=切换并按默认方向，当前项=只翻转方向。 */
  onSortChange: (key: SortKey) => void;
  /** 限额监听开关；`false` 时「额度恢复时间」置灰（`null`=配置未读到，不禁用）。 */
  rateLimitEnabled: boolean | null;
  /** 「每日活跃」正在跑：按钮禁用并显示进度态（结果面板在工具栏下方）。 */
  dailyActivityBusy: boolean;
  /**
   * 「每日活跃」按钮是否出现。
   *
   * `false` = 账号库里没有任何**能跑**的账号（无国际版、或国际版凭据都不可用）：
   * 这个按钮点了也只会得到一份「不支持」的结果，直接从工具栏去掉；确认框与结果面板同理。
   */
  dailyActivityAvailable: boolean;
  /** 账号库为空时禁用「每日活跃」（没有账号可跑）。 */
  dailyActivityDisabled: boolean;
  /** 打开「每日活跃」二次确认框（确认后才真正发请求）。 */
  onRunDailyActivity: () => void;
}

interface SortOption {
  key: SortKey;
  label: string;
  /** 该维度默认方向，仅在菜单里给非当前项做提示时用。 */
  hint: string;
}

/** 九个排序维度的文案（顺序即菜单顺序）。 */
const SORT_OPTIONS: readonly SortOption[] = [
  { key: "default", label: "默认", hint: "按积分优先级" },
  // issue #184：账号一多就看不出「刚切过哪个」，放在默认项之后，最容易被发现。
  { key: "lastUsed", label: "最后使用", hint: "刚切过的在前" },
  { key: "rateLimitRecovery", label: "额度恢复时间", hint: "最快恢复在前" },
  { key: "creditExpiry", label: "积分到期时间", hint: "最快到期在前" },
  { key: "creditRemaining", label: "剩余积分", hint: "多到少" },
  { key: "creditUpdated", label: "最近更新", hint: "新到旧" },
  { key: "createdAt", label: "添加时间", hint: "新加的在前" },
  { key: "name", label: "名称", hint: "拼音升序" },
  // R5-04 第七项：按标记的创建时刻排（默认降序 = 最近标记的在前）。
  { key: "mark", label: "标记", hint: "最近标记在前" },
];

/** 当前维度的按钮文案（默认维度展示「排序」，避免按钮看起来像「空排序」）。 */
function triggerLabel(sort: SortState): string {
  if (sort.key === "default") return "排序";
  return SORT_OPTIONS.find((option) => option.key === sort.key)?.label ?? "排序";
}

function directionIcon(dir: SortState["dir"]) {
  return dir === "asc" ? <ArrowUp className="size-3.5" /> : <ArrowDown className="size-3.5" />;
}

/**
 * 账号列表工具栏：标题 + 计数 + 排序 + 紧凑模式 + 刷新全部积分/签到。
 *
 * 排序是「九项单选 + 同一项再点反转」：点击非当前项切到该维度并按默认方向，
 * 点击当前项只翻转方向且菜单不关闭（方便连点比较两个方向）。
 */
export function AccountListToolbar({
  variant,
  accountCount,
  accountTypeLabel,
  compact,
  onToggleCompact,
  busy,
  refreshDisabled,
  refreshLabel,
  creditsRefreshing,
  onRefreshOnly,
  demoMode,
  onRefresh,
  keepaliveBusy,
  keepaliveDisabled,
  keepaliveBlockedReason = null,
  keepaliveCount,
  keepaliveExcludedCount = 0,
  onKeepaliveNow,
  sort,
  onSortChange,
  rateLimitEnabled,
  dailyActivityBusy,
  dailyActivityAvailable,
  dailyActivityDisabled,
  onRunDailyActivity,
}: Props) {
  const rateLimitSortDisabled = rateLimitEnabled === false;

  /**
   * 「续期」点击后的静默期秒数（Q7）：`0` = 可点击，`> 0` = 还要等这么多秒。
   *
   * 为什么要有静默期：抢锁失败时后台那一轮本来就在跑，用户再点一次只会得到同一句话
   * （真实反馈里是连点十几次，每次都重开一遍确认框）。30 秒既挡住连点，也留出读完
   * 「后台轮次进行中，已运行 N 分钟」的时间；到期自动恢复，不需要刷新页面。
   *
   * 为什么按秒倒数、每秒 `setTimeout` 一次：存 deadline 再读时钟会在**渲染期**读
   * `Date.now()`（React 不保证渲染纯净，且同一帧内多次渲染会读到不同值）；这里只维护
   * 「还剩几秒」，递减到 0 自动停，不需要额外清理一次性定时器之外的任何状态。
   */
  const [cooldownSeconds, setCooldownSeconds] = useState(0);

  useEffect(() => {
    if (cooldownSeconds <= 0) return undefined;
    const timer = setTimeout(
      () => setCooldownSeconds((seconds) => Math.max(0, seconds - 1)),
      1_000,
    );
    return () => clearTimeout(timer);
  }, [cooldownSeconds]);

  const keepaliveCoolingDown = cooldownSeconds > 0;
  /**
   * 按钮上的范围文案（Q5 + Q7，**单一对括号**）。
   *
   * 「N 个账号」是候选数，「已跳过 M 个」是其中命中保活排除名单、这一轮不会发请求的个数 ——
   * 两个数同源（都按本档位的可见账号算），所以并进同一对括号：`（5 个账号，已跳过 2 个）`
   * 读作「5 个里有 2 个会跳过」。拆成两对并排括号（`（5）（已跳过 2 个）`）会被读成两件
   * 不相干的事，用户会以为「跳过的那 2 个」不在那 5 个里面。
   *
   * 「逐个写回账号库」**不进按钮**：tooltip 与确认框里都已经讲了这件事，塞进来按钮会重新
   * 变长，375px 那一排要多折一行。
   */
  const scopeLabel =
    keepaliveExcludedCount > 0
      ? `当前档位（${keepaliveCount} 个账号，已跳过 ${keepaliveExcludedCount} 个）`
      : `当前档位（${keepaliveCount} 个账号）`;

  /**
   * 刷新按钮的可见文案（R14 T17）：国内版会顺带签到，写「签到并刷新」才对得上实际行为；
   * 国际版没有签到接口，保持「刷新积分」。`refreshLabel`（aria）仍由页面按同一判据给全。
   */
  const refreshVisibleLabel = refreshActionCopy(variant).visibleLabel;

  const onKeepaliveClick = () => {
    // R14 T18：打开确认框**不**进入冷却（取消后按钮必须立即可用）。
    // 冷却在「确认后请求真正发出」时开始，见下面监听 `keepaliveBusy` 的 effect。
    onKeepaliveNow();
  };

  /**
   * 冷却起点 = 请求真正发出（`keepaliveBusy` 由 false 变 true）。
   *
   * 只依赖 `keepaliveBusy`：请求进行中反复渲染不会重置倒计时；请求结束后倒计时继续走，
   * 到 0 自动恢复可点。
   */
  useEffect(() => {
    if (!keepaliveBusy) return;
    // 状态是**秒**：毫秒常量必须换算（否则按钮会显示「续期（30000 秒）」，见 clickCooldownSeconds）。
    setCooldownSeconds(clickCooldownSeconds());
  }, [keepaliveBusy]);

  const keepaliveButton = keepaliveButtonState({
    busy: keepaliveBusy,
    coolingDown: keepaliveCoolingDown,
    cooldownSeconds,
    disabled: keepaliveDisabled,
    otherBusy: busy,
    scopeLabel,
  });

  return (
    /*
      `mb-4` → `mb-5`：这一行是列表的标题栏（「账号 4」+ 排序/刷新），与下方第一排卡片
      贴得太近时标题读起来像卡片的一部分。20px 让标题栏与卡片分开，同时不破坏
      「标题栏 → 卡片」作为一个整体的紧凑度（2026-12-01 用户反馈「太紧凑」）。
    */
    <div className="mb-5 flex flex-wrap items-center justify-between gap-3">
      <div className="flex items-center gap-2">
        <h2 id="accounts-list-title" className="text-base font-semibold tracking-tight">账号</h2>
        <Badge
          variant="secondary"
          className="h-6 min-w-6 rounded-full border-0 px-1.5 text-[11px] tabular-nums text-muted-foreground shadow-none"
          aria-label={`${accountCount} 个${accountTypeLabel}账号`}
        >
          {accountCount}
        </Badge>
      </div>
      <TooltipProvider delayDuration={400}>
        {/*
          `min-w-0` + `flex-wrap` + `justify-end`：窄屏下这一排按钮宁可折成两行，
          也不许撑破工具栏（`overflow-x: hidden` 会把溢出悄悄裁掉，按钮跑到视口外
          却没有任何报错——2026-12-05 在 375px 实测到刷新按钮右边界 445 > 375）。
        */}
        <div className="ml-auto flex min-w-0 flex-wrap items-center justify-end gap-1">
          <DropdownMenu>
            <Tooltip>
              <TooltipTrigger asChild>
                <DropdownMenuTrigger asChild>
                  <Button
                    variant="ghost"
                    size="sm"
                    className={cn("h-9 gap-1.5 rounded-lg px-2", sort.key !== "default" && "text-foreground")}
                    aria-label={`排序：${triggerLabel(sort)}${sort.key === "default" ? "" : sort.dir === "asc" ? "（升序）" : "（降序）"}`}
                  >
                    <ArrowUpDown />
                    {/* 窄屏只留图标：完整维度名在菜单里仍可见，tooltip 也带同一个文案。 */}
                    <span className="hidden sm:inline">{triggerLabel(sort)}</span>
                    {sort.key !== "default" && (
                      <span className="hidden text-muted-foreground sm:inline">{directionIcon(sort.dir)}</span>
                    )}
                  </Button>
                </DropdownMenuTrigger>
              </TooltipTrigger>
              <TooltipContent side="top">
                排序：{triggerLabel(sort)}
                {sort.key === "default" ? "" : sort.dir === "asc" ? "（升序）" : "（降序）"}
              </TooltipContent>
            </Tooltip>
            <DropdownMenuContent align="end" className="w-52">
              {SORT_OPTIONS.map((option) => {
                const active = sort.key === option.key;
                const disabled = option.key === "rateLimitRecovery" && rateLimitSortDisabled;
                const item = (
                  <DropdownMenuItem
                    key={option.key}
                    // 当前项重复点击只反转方向，菜单保持打开，便于在两个方向间比较。
                    onSelect={(event) => {
                      if (disabled) {
                        event.preventDefault();
                        return;
                      }
                      if (active && option.key !== "default") event.preventDefault();
                      onSortChange(option.key);
                    }}
                    aria-disabled={disabled || undefined}
                    aria-checked={active}
                    role="menuitemradio"
                    className={cn(
                      "justify-between",
                      active && "bg-accent font-medium text-accent-foreground",
                      disabled && "cursor-not-allowed opacity-50",
                    )}
                  >
                    <span className="flex min-w-0 items-center gap-2">
                      <span className="truncate">{option.label}</span>
                    </span>
                    {active && option.key !== "default" && (
                      <span className="shrink-0 text-muted-foreground">{directionIcon(sort.dir)}</span>
                    )}
                  </DropdownMenuItem>
                );

                if (!disabled) return item;
                // 置灰项仍可 hover：`aria-disabled` 而非 Radix `disabled`，否则 pointer-events-none 让 tooltip 失效。
                return (
                  <Tooltip key={option.key}>
                    <TooltipTrigger asChild>{item}</TooltipTrigger>
                    <TooltipContent side="left">需要先在设置里开启限额监听</TooltipContent>
                  </Tooltip>
                );
              })}
              <DropdownMenuSeparator />
              <div className="px-2.5 py-1 text-[11px] leading-4 text-muted-foreground">同一项再点一次可反转</div>
            </DropdownMenuContent>
          </DropdownMenu>
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                variant="ghost"
                size="icon"
                className={cn("size-9 rounded-lg", compact && "bg-accent text-accent-foreground")}
                onClick={onToggleCompact}
                aria-label={compact ? "切换为宽松模式" : "切换为紧凑模式"}
              >
                {compact ? <Rows3 /> : <Columns3 />}
              </Button>
            </TooltipTrigger>
            <TooltipContent side="top">{compact ? "切换为宽松模式" : "切换为紧凑模式"}</TooltipContent>
          </Tooltip>
          {/*
            国际版每日活跃（issue #214）：紧邻「刷新并签到」，但**完全独立**——它不做签到，
            而是给每个国际版账号跑一轮网页会话。点击只开二次确认框，确认后才发请求；
            进行中禁用并显示进度态（结果面板在工具栏下方，失败不清空已有结果行）。

            没有可跑账号（无国际版 / 国际版凭据都不可用）时整颗按钮不渲染：留着它只会
            让用户点出一份「全部不支持」的结果。
          */}
          {dailyActivityAvailable && (
            <Tooltip>
              <TooltipTrigger asChild>
                <span>
                  <DemoAction>
                    <Button
                      variant="ghost"
                      size="sm"
                      className="h-9 gap-1.5 rounded-lg px-2"
                      disabled={dailyActivityDisabled || dailyActivityBusy}
                      onClick={onRunDailyActivity}
                      aria-label={
                        dailyActivityBusy ? "每日活跃：正在运行" : "每日活跃（国际版，手动触发）"
                      }
                      aria-busy={dailyActivityBusy || undefined}
                    >
                      <Sparkles className={dailyActivityBusy ? "animate-pulse" : undefined} />
                      <span className="hidden sm:inline">
                        {dailyActivityBusy ? "运行中…" : "每日活跃"}
                      </span>
                    </Button>
                  </DemoAction>
                </span>
              </TooltipTrigger>
              <TooltipContent side="top">
                {demoMode
                  ? "演示模式下不可操作"
                  : dailyActivityBusy
                    ? "正在为账号逐个跑会话，完成前不能重复触发"
                    : "为国际版账号跑一轮每日活跃会话（国内版账号会标注「不支持」）"}
              </TooltipContent>
            </Tooltip>
          )}
          {/*
            手动续期（Q12）。

            两个改动都为了「别点错」：
            1. 文案从「全部续期」收成「续期」——「全部」在档位页上是不成立的承诺（页面只
               展示一个档位的账号），写得越满越容易被理解成「连另一个档位也一起刷」；
            2. 图标从 `RotateCw` 换成 `KeyRound`——`RotateCw` 与右边「刷新积分」的
               `RefreshCw` 是两个几乎一样的环形箭头，并排放时只能靠读字分辨，而这两个
               动作的后果差了一个量级（续期会轮换并写回凭据，刷新只读积分）。

            点击**不发请求**：只开二次确认框（`KeepaliveNowConfirm`），请求只挂在「开始」上。
          */}
          <Tooltip>
            <TooltipTrigger asChild>
              <span>
                <DemoAction>
                  <Button
                    variant="outline"
                    size="sm"
                    className="h-9 gap-1.5 rounded-lg px-2"
                    disabled={keepaliveButton.disabled}
                    onClick={onKeepaliveClick}
                    aria-label={
                      keepaliveBlockedReason
                        ? `${keepaliveButton.ariaLabel}（${keepaliveBlockedReason}）`
                        : keepaliveButton.ariaLabel
                    }
                    aria-busy={keepaliveButton.phase === "running" || undefined}
                  >
                    {keepaliveButton.phase === "running" ? (
                      <>
                        <KeyRound className="animate-pulse" />
                        <span>{keepaliveButton.label}</span>
                      </>
                    ) : (
                      <>
                        <KeyRound />
                        {/*
                          窄屏只留「续期」：范围与跳过数在 `aria-label` 与确认框里都有，
                          不必挤掉按钮本身。静默期把剩余秒数写在按钮上 —— 置灰若没有原因，
                          用户只会反复点。
                        */}
                        <span>
                          续期
                          <span className="hidden sm:inline tabular-nums">
                            {keepaliveButton.phase === "cooling"
                              ? `（${Math.max(0, cooldownSeconds)} 秒）`
                              : scopeLabel}
                          </span>
                        </span>
                      </>
                    )}
                  </Button>
                </DemoAction>
              </span>
            </TooltipTrigger>
            <TooltipContent side="top">
              {demoMode
                ? "演示模式下不可操作"
                : keepaliveCoolingDown
                  ? `刚点过一次，${cooldownSeconds} 秒后可再次点击（后台轮次可能正在跑）`
                  : keepaliveDisabled
                    ? (keepaliveBlockedReason ?? "当前档位没有可续期账号")
                    : "立即续期本档位账号的登录凭据（后台会自动做，通常不用手动点）"}
            </TooltipContent>
          </Tooltip>
          {/*
            细分隔线：续期与刷新是两个后果差一个量级的动作（换凭据 vs 只读积分），
            贴着放会被读成一个组合控件（一个管「刷新」、一个管「刷新全部」）。
          */}
          <Separator orientation="vertical" className="mx-0.5 h-5" aria-hidden="true" />
          {/*
            刷新积分（Q12）：以前是纯图标按钮，`RefreshCw` 与左边续期的环形箭头撞脸，
            用户点错就把「读积分」当成了「换凭据」。补上文案后两个动作靠文字区分；
            完整的动作说明（含「仅在签到时间段内签到」）仍留在 `aria-label` 里。
          */}
          <Tooltip>
            <TooltipTrigger asChild>
              <span>
                <DemoAction>
                  <Button
                    variant="ghost"
                    size="sm"
                    className="h-9 gap-1.5 rounded-lg px-2"
                    disabled={refreshDisabled || busy}
                    onClick={onRefresh}
                    aria-label={busy ? "刷新中…" : refreshLabel}
                    aria-busy={busy || undefined}
                  >
                    <RefreshCw className={busy ? "animate-spin" : undefined} />
                    <span className="hidden sm:inline">{busy ? "刷新中…" : refreshVisibleLabel}</span>
                  </Button>
                </DemoAction>
              </span>
            </TooltipTrigger>
            <TooltipContent side="top">
              {demoMode
                ? "演示模式下不可操作"
                : variant === "cn"
                  ? "刷新积分，并顺带签到与更新旅行状态；不改登录凭据"
                  : "刷新积分，并顺带签到；不改登录凭据"}
            </TooltipContent>
          </Tooltip>
          {/*
            「仅刷新积分」次级动作（ISS-05，issue #95）：两档都出现（#119 起国际版也支持签到，
            主按钮同样会顺带签到）；独立小箭头按钮，不是 split button —— 窄屏只多一个图标位。
            菜单项不触发签到，忙态只看积分在途，签到整轮进行中这个入口仍然可点。
          */}
          <RefreshOnlyMenu
            variant={variant}
            disabled={refreshDisabled || creditsRefreshing}
            onSelect={onRefreshOnly}
          />
        </div>
      </TooltipProvider>
    </div>
  );
}
