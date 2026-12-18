import { describe, expect, it } from "vitest";

import type { CheckinMilestone } from "@/lib/types";
import { checkinResultDetail, formatCheckinProgress, milestoneStatusText } from "./checkin-progress";

const milestones: CheckinMilestone[] = [
  { days: 3, type: "cumulative", credit: 50, claimed: true },
  { days: 7, type: "cumulative", credit: 50, claimed: false },
  { days: 14, type: "cumulative", credit: 100, claimed: false },
];

describe("签到进度展示（#119）", () => {
  it("阶梯状态：已领 / 已达成 / 还差 N 天 / 未知累计天数时未达成", () => {
    expect(milestoneStatusText(milestones[0], 3)).toBe("3 天档 50 分：已领");
    expect(milestoneStatusText({ days: 3, credit: 50, claimed: false }, 3)).toBe("3 天档 50 分：已达成");
    expect(milestoneStatusText(milestones[1], 3)).toBe("7 天档 50 分：还差 4 天");
    expect(milestoneStatusText(milestones[2], undefined)).toBe("14 天档 100 分：未达成");
  });

  it("进度摘要包含本月累计、连续天数与三档进度，金额取自接口字段", () => {
    const text = formatCheckinProgress({ cumulativeDays: 3, streakDays: 2, milestones });
    expect(text).toContain("本月已累计 3 天");
    expect(text).toContain("连续 2 天");
    expect(text).toContain("3 天档 50 分：已领");
    expect(text).toContain("7 天档 50 分：还差 4 天");
    expect(text).toContain("14 天档 100 分：还差 11 天");
    // 没有字段时返回空串，不打扰用户。
    expect(formatCheckinProgress({})).toBe("");
    expect(formatCheckinProgress(null)).toBe("");
  });

  it("签到成功提示：本次积分（含阶梯奖励拆分）+ 进度", () => {
    const detail = checkinResultDetail("测试账号", {
      result: "success",
      credit: 75,
      dailyCredit: 25,
      bonusCredit: 50,
      cumulativeDays: 3,
      streakDays: 2,
      milestones,
    });
    expect(detail).toContain("测试账号：");
    expect(detail).toContain("本次 +75 积分（每日 25 + 阶梯奖励 50）");
    expect(detail).toContain("本月已累计 3 天");
    expect(detail).toContain("7 天档 50 分：还差 4 天");
  });

  it("已签到（带状态快照）：不带「本次积分」，但带进度；旧响应保持原样", () => {
    const already = checkinResultDetail("测试账号", {
      result: "already",
      todayCheckedIn: true,
      cumulativeDays: 3,
      streakDays: 3,
      milestones,
    });
    expect(already).not.toContain("本次 +");
    expect(already).toContain("本月已累计 3 天");
    expect(already).toContain("3 天档 50 分：已领");
    // 10001 的旧形状（没有进度字段）只有账号名。
    expect(checkinResultDetail("测试账号", { result: "already" })).toBe("测试账号");
  });

  it("失败提示保留错误原因", () => {
    expect(checkinResultDetail("测试账号", { result: "error", error: "今天已签到，请明天再来" })).toBe(
      "测试账号：今天已签到，请明天再来",
    );
  });
});
