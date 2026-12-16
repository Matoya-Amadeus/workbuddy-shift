import { beforeEach, describe, expect, it, vi } from "vitest";

import type { AccountMeta, Session, SessionCopyReport } from "@/lib/types";

import { notifySwitchResult } from "./result-notice";

const toastMock = vi.hoisted(() => ({
  success: vi.fn(),
  warning: vi.fn(),
  error: vi.fn(),
  info: vi.fn(),
}));

vi.mock("sonner", () => ({ toast: toastMock }));

const account = { id: "acc-target", uid: "uid-target", nickname: "目标账号" } as AccountMeta;

function notifySessionCopy(sessionCopy: SessionCopyReport): void {
  notifySwitchResult({
    result: { ok: true, account: "acc-target", backup: null, sessionCopy },
    account,
    sessions: [] as Session[],
    syncGroups: [],
    requestedCopy: true,
    requestedSync: false,
  });
}

describe("notifySwitchResult：已关联说明（ISS-08）", () => {
  beforeEach(() => {
    for (const fn of Object.values(toastMock)) fn.mockReset();
  });

  it("已关联（alreadyLinked）：说明不会带新内容并引导用「关联会话」同步", () => {
    notifySessionCopy({
      copied: [],
      alreadyLinked: [
        { id: "sess-1", sessionId: "sess-1", groupId: "group-1" },
        { id: "sess-2", sessionId: "sess-2", groupId: "group-2" },
      ],
    });

    expect(toastMock.success).toHaveBeenCalledTimes(1);
    const successToast = toastMock.success.mock.calls[0] as [string, { description?: string }];
    const description = successToast[1].description ?? "";
    expect(description).toContain("已关联 2 个之前复制过的会话");
    expect(description).toContain("不会带新内容");
    expect(description).toContain("关联会话");
  });
});