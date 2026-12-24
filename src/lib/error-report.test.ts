import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  logError: vi.fn((_kind: string, _message: string, _detail?: string) => Promise.resolve()),
  toastError: vi.fn(),
}));

vi.mock("./api", () => ({
  isDemoMode: () => false,
  isWebui: () => false,
  logError: mocks.logError,
}));
vi.mock("sonner", () => ({
  toast: { error: mocks.toastError },
}));

import { installGlobalErrorHandlers, isBenignBrowserWarning } from "./error-report";

describe("isBenignBrowserWarning", () => {
  it("识别 Chromium / WebKit 的 ResizeObserver 良性循环警告", () => {
    expect(isBenignBrowserWarning("ResizeObserver loop completed with undelivered notifications.")).toBe(true);
    expect(isBenignBrowserWarning("  ResizeObserver loop limit exceeded  ")).toBe(true);
    expect(isBenignBrowserWarning("ResizeObserver loop completed with undelivered notifications")).toBe(true);
  });

  it("普通异常与仅含 ResizeObserver 字样的其它错误不放过", () => {
    expect(isBenignBrowserWarning("TypeError: x is undefined")).toBe(false);
    expect(isBenignBrowserWarning("ResizeObserver is not defined")).toBe(false);
    expect(isBenignBrowserWarning("")).toBe(false);
  });
});

describe("installGlobalErrorHandlers", () => {
  let errorListeners: Array<(event: unknown) => void>;
  let consoleError: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    vi.resetModules();
    mocks.logError.mockClear();
    mocks.toastError.mockClear();
    errorListeners = [];
    vi.stubGlobal("window", {
      addEventListener(type: string, listener: (event: unknown) => void) {
        if (type === "error") errorListeners.push(listener);
      },
    });
    consoleError = vi.spyOn(console, "error").mockImplementation(() => {});
  });

  afterEach(() => {
    vi.unstubAllGlobals();
    consoleError.mockRestore();
  });

  it("ResizeObserver 良性警告不上报、不弹 toast；真实未捕获错误照常上报", async () => {
    installGlobalErrorHandlers();
    expect(errorListeners).toHaveLength(1);
    const dispatch = errorListeners[0]!;

    dispatch({
      message: "ResizeObserver loop completed with undelivered notifications.",
      filename: "app.js",
      lineno: 10,
      colno: 2,
      error: null,
    });
    expect(mocks.logError).not.toHaveBeenCalled();
    expect(mocks.toastError).not.toHaveBeenCalled();

    dispatch({
      message: "boom",
      filename: "app.js",
      lineno: 12,
      colno: 3,
      error: new Error("boom"),
    });
    expect(mocks.logError).toHaveBeenCalledTimes(1);
    expect(mocks.logError.mock.calls[0]?.[0]).toBe("frontend_unhandled");
    expect(mocks.logError.mock.calls[0]?.[1]).toBe("boom");
    expect(mocks.toastError).toHaveBeenCalledTimes(1);
  });
});
