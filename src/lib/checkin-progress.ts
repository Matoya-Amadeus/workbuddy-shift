import type { CheckinActivity, CheckinMilestone, CheckinResult } from "@/lib/types";

/**
 * 签到活动进度展示（#119）：累计天数、连续天数与阶梯奖励状态。
 *
 * 金额与天数全部取接口返回的 `milestones[].credit` / `cumulative_days`，不写死档位金额
 * （Free / Pro / Pro+ / Ultra 的每日与阶梯积分不同，一律以真实回包为准）。
 */
export function milestoneStatusText(milestone: CheckinMilestone, cumulativeDays?: number): string {
  const head = `${milestone.days} 天档 ${milestone.credit} 分`;
  if (milestone.claimed) return `${head}：已领`;
  if (typeof cumulativeDays === "number") {
    if (cumulativeDays >= milestone.days) return `${head}：已达成`;
    return `${head}：还差 ${milestone.days - cumulativeDays} 天`;
  }
  return `${head}：未达成`;
}

/** 一段可读的进度摘要（`本月已累计 X 天；连续 N 天；3 天档 50 分：已领、…`）；无字段时返回空串。 */
export function formatCheckinProgress(activity: CheckinActivity | null | undefined): string {
  if (!activity) return "";
  const parts: string[] = [];
  if (typeof activity.cumulativeDays === "number") {
    parts.push(`本月已累计 ${activity.cumulativeDays} 天`);
  }
  if (typeof activity.streakDays === "number") {
    parts.push(`连续 ${activity.streakDays} 天`);
  }
  const milestones = activity.milestones ?? [];
  if (milestones.length > 0) {
    parts.push(
      milestones
        .map((milestone) => milestoneStatusText(milestone, activity.cumulativeDays))
        .join("、"),
    );
  }
  return parts.join("；");
}

/**
 * 单账号手动签到 / 已签到结果提示的正文（toast description）。
 *
 * - 成功：`账号名：本次 +75 积分（每日 25 + 阶梯奖励 50）；本月已累计 3 天；…`
 * - 已签到（带状态快照）：`账号名：本月已累计 3 天；…`
 * - 失败：`账号名：错误原因`
 * - 无进度字段的旧响应：保持原样（只有账号名 / 错误原因）。
 */
export function checkinResultDetail(accountName: string, res: CheckinResult): string {
  if (res.result === "error") {
    return `${accountName}${res.error ? `：${res.error}` : ""}`;
  }
  const segments: string[] = [];
  if (res.result === "success" && typeof res.credit === "number") {
    const split: string[] = [];
    if (typeof res.dailyCredit === "number") split.push(`每日 ${res.dailyCredit}`);
    if (typeof res.bonusCredit === "number" && res.bonusCredit > 0) {
      split.push(`阶梯奖励 ${res.bonusCredit}`);
    }
    segments.push(`本次 +${res.credit} 积分${split.length > 0 ? `（${split.join(" + ")}）` : ""}`);
  }
  const progress = formatCheckinProgress(res);
  if (progress) segments.push(progress);
  return `${accountName}${segments.length > 0 ? `：${segments.join("；")}` : ""}`;
}
