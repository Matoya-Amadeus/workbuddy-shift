import { ChevronDown } from "lucide-react";

import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";

import { refreshActionCopy } from "../keepalive-cooldown";

/**
 * 刷新按钮右侧的「仅刷新积分」次级入口（ISS-05，issue #95）。
 *
 * ## 为什么是「主按钮 + 独立箭头」而不是 split button
 *
 * 主按钮宽度本来就已经在紧凑模式下只剩图标，真 split button 会再挤一个分段边框与
 * 文字位；一个独立的小箭头只多一个图标位，窄屏也放得下。两个按钮的 `aria-label`
 * 分别写清，读屏不会把「仅刷新积分」当成主按钮的一部分。
 *
 * ## 忙态为什么只看 `creditsRefreshing`
 *
 * 主按钮「签到并刷新」在签到整轮跑完前一直禁用（防重复触发签到）。而「仅刷新积分」
 * 不碰签到队列，`refreshCredits` 本身有在途去重与序号保护，重复刷新是安全的——
 * 所以它只跟积分在途（以及本档位没有账号可刷）挂钩，**不看** `busy`。
 *
 * 两档都渲染（#119 起国际版也支持签到，主按钮同样会顺带签到）。
 */
export function RefreshOnlyMenu({
  variant,
  disabled,
  onSelect,
}: {
  variant: "cn" | "ai";
  disabled: boolean;
  onSelect: () => void;
}) {
  return (
    <DropdownMenu>
      <Tooltip>
        <TooltipTrigger asChild>
          <DropdownMenuTrigger asChild>
            <Button
              variant="ghost"
              size="icon"
              className="size-9 rounded-lg"
              disabled={disabled}
              aria-label="更多刷新操作：仅刷新积分"
            >
              <ChevronDown />
            </Button>
          </DropdownMenuTrigger>
        </TooltipTrigger>
        <TooltipContent side="top">仅刷新积分，不签到</TooltipContent>
      </Tooltip>
      <DropdownMenuContent align="end" className="w-40">
        <DropdownMenuItem onSelect={onSelect} disabled={disabled}>
          {refreshActionCopy(variant).refreshOnlyLabel}
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
