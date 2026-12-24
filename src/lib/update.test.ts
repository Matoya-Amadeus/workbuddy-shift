import { describe, expect, it, vi } from "vitest";

import type { UpdateInfo } from "@/lib/types";

import {
  CHECK_BUSY_TIMEOUT_MS,
  classifyCheckResult,
  createUpdateCheckController,
  isUpdateBusyMessage,
  type UpdateCheckOutcome,
} from "./update";

/**
 * 手动检查更新：BUSY 判据、结果归类、UI 侧兜底。
 *
 * 这一组断言跑在真实实现上（不 mock 被测逻辑）：BUSY 判据是设置页与侧栏共用的纯函数，
 * 兜底窗口用 `vi.useFakeTimers()` 推进，请求本身由调用方注入的 `check` 代表。
 */

/** 永不 settle 的检查：模拟「Rust 迟迟不推结果」。 */
function pendingCheck(): { check: () => Promise<UpdateInfo>; resolve: (v: UpdateInfo) => void } {
  let resolveCheck: (value: UpdateInfo) => void = () => {};
  const promise = new Promise<UpdateInfo>((resolve) => {
    resolveCheck = resolve;
  });
  return { check: () => promise, resolve: (value) => resolveCheck(value) };
}

function collector() {
  const busy: boolean[] = [];
  const outcomes: UpdateCheckOutcome[] = [];
  return {
    busy,
    outcomes,
    kinds: () => outcomes.map((item) => item.kind),
    onBusyChange: (next: boolean) => busy.push(next),
    onOutcome: (outcome: UpdateCheckOutcome) => outcomes.push(outcome),
  };
}

describe("isUpdateBusyMessage（设置页与侧栏共用同一判据）", () => {
  it("命中后端 BUSY 文案", () => {
    expect(isUpdateBusyMessage("有检查任务正在进行，请稍后重试")).toBe(true);
    expect(isUpdateBusyMessage(undefined, "正在检查更新，请稍候")).toBe(true);
    expect(isUpdateBusyMessage("请稍候")).toBe(true);
  });

  it("真实失败不算忙碌", () => {
    expect(isUpdateBusyMessage("网络不可达")).toBe(false);
    expect(isUpdateBusyMessage(null, "")).toBe(false);
    expect(isUpdateBusyMessage()).toBe(false);
  });

  it("message 为空串时仍然看 error（旧的 `??` 写法会漏掉这种组合）", () => {
    expect(isUpdateBusyMessage("", "任务正在进行")).toBe(true);
  });
});

describe("classifyCheckResult", () => {
  it("成功 + 有新版 / 无新版", () => {
    expect(classifyCheckResult({ ok: true, hasUpdate: true })).toEqual({ kind: "hasUpdate" });
    expect(classifyCheckResult({ ok: true, hasUpdate: false })).toEqual({ kind: "upToDate" });
    expect(classifyCheckResult({ ok: true })).toEqual({ kind: "upToDate" });
  });

  it("失败里区分 BUSY（info 级）与真实错误（error 级）", () => {
    expect(classifyCheckResult({ ok: false, message: "检查任务正在进行" })).toEqual({
      kind: "busy",
      description: "检查任务正在进行",
    });
    expect(classifyCheckResult({ ok: false, error: "网络不可达" })).toEqual({
      kind: "failed",
      description: "网络不可达",
    });
  });
});

describe("createUpdateCheckController 的超时兜底", () => {
  it("检查长时间不结束：窗口到点后解除占用并给一句可读提示", async () => {
    vi.useFakeTimers();
    try {
      const { check } = pendingCheck();
      const sink = collector();
      const controller = createUpdateCheckController({
        check,
        onBusyChange: sink.onBusyChange,
        onOutcome: sink.onOutcome,
        timeoutMs: CHECK_BUSY_TIMEOUT_MS,
      });

      controller.run();
      expect(controller.isBusy()).toBe(true);
      expect(sink.busy).toEqual([true]);

      // 窗口内不解除：这是「正在检查」的正常态。
      await vi.advanceTimersByTimeAsync(CHECK_BUSY_TIMEOUT_MS - 1);
      expect(controller.isBusy()).toBe(true);
      expect(sink.outcomes).toHaveLength(0);

      // 到点：解除占用 + 唯一一次超时提示。
      await vi.advanceTimersByTimeAsync(1);
      expect(controller.isBusy()).toBe(false);
      expect(sink.busy).toEqual([true, false]);
      expect(sink.kinds()).toEqual(["timeout"]);
      expect(sink.outcomes[0]).toMatchObject({ kind: "timeout" });
      expect((sink.outcomes[0] as { description: string }).description).toContain("26 秒");

      // 请求仍挂起也不会反复提示（兜底一轮只报一次）。
      await vi.advanceTimersByTimeAsync(CHECK_BUSY_TIMEOUT_MS * 3);
      expect(sink.kinds()).toEqual(["timeout"]);
      expect(controller.isBusy()).toBe(false);

      controller.dispose();
    } finally {
      vi.useRealTimers();
    }
  });

  it("超时后迟到的结果被丢弃，不覆盖超时提示", async () => {
    vi.useFakeTimers();
    try {
      const { check, resolve } = pendingCheck();
      const sink = collector();
      const controller = createUpdateCheckController({
        check,
        onBusyChange: sink.onBusyChange,
        onOutcome: sink.onOutcome,
      });

      controller.run();
      await vi.advanceTimersByTimeAsync(CHECK_BUSY_TIMEOUT_MS);
      expect(sink.kinds()).toEqual(["timeout"]);

      resolve({ ok: true, hasUpdate: true });
      await vi.advanceTimersByTimeAsync(0);
      expect(sink.kinds()).toEqual(["timeout"]);
      expect(controller.isBusy()).toBe(false);

      controller.dispose();
    } finally {
      vi.useRealTimers();
    }
  });

  it("后端「检查中」卡住同样解除占用（不只手动请求）", async () => {
    vi.useFakeTimers();
    try {
      const sink = collector();
      const controller = createUpdateCheckController({
        check: () => Promise.resolve<UpdateInfo>({ ok: true }),
        onBusyChange: sink.onBusyChange,
        onOutcome: sink.onOutcome,
      });

      controller.reportExternalChecking(true);
      expect(controller.isBusy()).toBe(true);
      await vi.advanceTimersByTimeAsync(CHECK_BUSY_TIMEOUT_MS);
      expect(controller.isBusy()).toBe(false);
      expect(sink.kinds()).toEqual(["timeout"]);

      // 用户重新点击 = 新的一轮：重新计窗，不会继承上一轮的过期标记。
      const { check } = pendingCheck();
      const retry = collector();
      const next = createUpdateCheckController({
        check,
        onBusyChange: retry.onBusyChange,
        onOutcome: retry.onOutcome,
      });
      next.reportExternalChecking(true);
      next.run();
      expect(next.isBusy()).toBe(true);
      await vi.advanceTimersByTimeAsync(CHECK_BUSY_TIMEOUT_MS - 1);
      expect(next.isBusy()).toBe(true);

      controller.dispose();
      next.dispose();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("createUpdateCheckController 的请求去重", () => {
  it("连点只发起一次 checkUpdate", async () => {
    const checkUpdate = vi.fn(() => Promise.resolve<UpdateInfo>({ ok: true, hasUpdate: false }));
    const sink = collector();
    const controller = createUpdateCheckController({
      check: () => checkUpdate(),
      onBusyChange: sink.onBusyChange,
      onOutcome: sink.onOutcome,
    });

    controller.run();
    controller.run();
    controller.run();

    expect(checkUpdate).toHaveBeenCalledTimes(1);
    await Promise.resolve();
    await Promise.resolve();
    // 一次请求只给一个结论。
    expect(sink.kinds()).toEqual(["upToDate"]);
    expect(sink.busy).toEqual([true, false]);

    // 结束之后可以再次发起（去重只针对「检查中」）。
    controller.run();
    expect(checkUpdate).toHaveBeenCalledTimes(2);
    await Promise.resolve();
    await Promise.resolve();
    expect(sink.kinds()).toEqual(["upToDate", "upToDate"]);

    controller.dispose();
  });

  it("卸载后清掉定时器，不再回调（不 setState after unmount）", async () => {
    vi.useFakeTimers();
    try {
      const { check } = pendingCheck();
      const sink = collector();
      const controller = createUpdateCheckController({
        check,
        onBusyChange: sink.onBusyChange,
        onOutcome: sink.onOutcome,
      });

      controller.run();
      expect(sink.busy).toEqual([true]);

      controller.dispose();
      expect(vi.getTimerCount()).toBe(0);

      await vi.advanceTimersByTimeAsync(CHECK_BUSY_TIMEOUT_MS * 2);
      expect(sink.busy).toEqual([true]);
      expect(sink.outcomes).toHaveLength(0);
      expect(controller.isBusy()).toBe(false);

      // 卸载后 run() 也不应再发起请求。
      const checkUpdate = vi.fn(() => Promise.resolve<UpdateInfo>({ ok: true }));
      const late = createUpdateCheckController({
        check: () => checkUpdate(),
        onBusyChange: sink.onBusyChange,
        onOutcome: sink.onOutcome,
      });
      late.dispose();
      late.run();
      expect(checkUpdate).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });
});
