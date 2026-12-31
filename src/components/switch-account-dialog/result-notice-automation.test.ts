import { beforeEach, describe, expect, it, vi } from "vitest";

import type { AccountMeta, AutomationSyncReport, Session, SwitchResult } from "@/lib/types";

import { notifySwitchResult } from "./result-notice";

const toastMock = vi.hoisted(() => ({
  success: vi.fn(),
  warning: vi.fn(),
  error: vi.fn(),
  info: vi.fn(),
}));

vi.mock("sonner", () => ({ toast: toastMock }));

const account = { id: "acc-target", uid: "uid-target", nickname: "目标账号" } as AccountMeta;

function notify(automationSync?: AutomationSyncReport): void {
  const result: SwitchResult = {
    ok: true,
    account: "acc-target",
    backup: null,
    ...(automationSync === undefined ? {} : { automationSync }),
  };
  notifySwitchResult({
    result,
    account,
    sessions: [] as Session[],
    syncGroups: [],
    requestedCopy: false,
    requestedSync: false,
  });
}

function successDescription(): string {
  const call = toastMock.success.mock.calls[0];
  return (call?.[1] as { description?: string } | undefined)?.description ?? "";
}

describe("notifySwitchResult：定时任务同步结果（ISS-05）", () => {
  beforeEach(() => {
    for (const fn of Object.values(toastMock)) fn.mockReset();
  });

  it("无 automationSync 字段（旧后端/未开启）不追加任何提示", () => {
    notify(undefined);
    expect(successDescription()).not.toContain("定时任务");
    expect(toastMock.error).not.toHaveBeenCalled();
    expect(toastMock.warning).not.toHaveBeenCalled();
  });

  it("成功摘要包含复制/暂停/跳过数量", () => {
    notify({
      ok: true,
      copied: [
        { id: "t1", name: "每日新闻" },
        { id: "t2", name: "周报", resumed: true },
      ],
      paused: [{ id: "s1", name: "每日新闻" }],
      skipped: [{ name: "带技能", reason: "任务引用了技能，v1 不复制" }],
    });
    const summary = successDescription();
    expect(summary).toContain("已同步 2 个定时任务");
    expect(summary).toContain("已暂停源账号 1 个定时任务");
    expect(summary).toContain("跳过 1 个定时任务");
    const warning = toastMock.warning.mock.calls.find(
      (call) => call[0] === "部分定时任务未同步（已跳过）",
    );
    expect(warning).toBeTruthy();
    expect((warning?.[1] as { description?: string })?.description).toBe(
      "带技能：任务引用了技能，v1 不复制",
    );
    expect(toastMock.error).not.toHaveBeenCalled();
  });

  it("仅暂停/无跳过时不弹警告", () => {
    notify({
      ok: true,
      copied: [{ id: "t1", name: "每日新闻" }],
      paused: [{ id: "s1", name: "每日新闻" }],
      skipped: [],
    });
    expect(toastMock.warning).not.toHaveBeenCalled();
    expect(toastMock.error).not.toHaveBeenCalled();
  });

  it("ok=false 带 error → 弹 error（账号切换成功提示仍在）", () => {
    notify({
      ok: false,
      copied: [],
      paused: [],
      skipped: [],
      error: "自动化任务同步失败：database is locked",
    });
    expect(toastMock.success).toHaveBeenCalledTimes(1);
    const error = toastMock.error.mock.calls.find((call) => call[0] === "定时任务同步未完成");
    expect(error).toBeTruthy();
    expect((error?.[1] as { description?: string })?.description).toBe(
      "自动化任务同步失败：database is locked",
    );
    expect(toastMock.warning).not.toHaveBeenCalled();
  });

  it("#115：updated 回执进入摘要并单独提示被更新的任务名；旧报告无 updated 时不出现", () => {
    notify({
      ok: true,
      copied: [],
      updated: [{ id: "t9", name: "每日新闻" }],
      paused: [{ id: "s1", name: "每日新闻" }],
      skipped: [],
    });
    expect(successDescription()).toContain("已更新目标账号 1 个同名启用定时任务");
    const info = toastMock.info.mock.calls.find(
      (call) => call[0] === "已更新目标账号的同名启用定时任务",
    );
    expect(info).toBeTruthy();
    expect((info?.[1] as { description?: string })?.description).toBe("每日新闻");
    expect(toastMock.warning).not.toHaveBeenCalled();
    expect(toastMock.error).not.toHaveBeenCalled();

    for (const fn of Object.values(toastMock)) fn.mockReset();
    notify({
      ok: true,
      copied: [{ id: "t1", name: "周报" }],
      paused: [],
      skipped: [],
    });
    expect(successDescription()).not.toContain("已更新目标账号");
    expect(toastMock.info).not.toHaveBeenCalled();
  });
});