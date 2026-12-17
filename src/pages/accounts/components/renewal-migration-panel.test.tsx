import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";

import type { AccountMeta, RenewalAccountOwnership, RenewalOwner } from "@/lib/types";

import type { RenewalOwnershipController } from "../hooks/use-renewal-ownership";
import { ownershipMap } from "../renewal-ownership";
import { RenewalMigrationPanel } from "./renewal-migration-panel";

/**
 * ISS-10（issue #100）：迁移期「逐个处理」面板。
 *
 * 这个面板存在的唯一理由，是把「每张卡上点一次按钮」变成「一条队列」；因此这里钉的三件事
 * 都是用户实际会看到的：还剩几个、每个账号给的是哪个按钮、以及信封账号**不再**出现那个
 * 必然失败的「尝试安全交接」。
 */
function account(id: string, nickname: string, credentialKind: "envelope" | "plain"): AccountMeta {
  return {
    id,
    uid: `uid-${id}`,
    email: null,
    nickname,
    enterpriseName: null,
    expiresAt: null,
    refreshExpiresAt: null,
    refreshedAt: null,
    createdAt: null,
    needsRelogin: false,
    needsReloginReason: null,
    credentialKind,
  } as AccountMeta;
}

function entry(
  id: string,
  owner: RenewalOwner,
  allowed: boolean,
  extra: Partial<RenewalAccountOwnership> = {},
): RenewalAccountOwnership {
  return {
    accountId: id,
    owner,
    generation: 1,
    allowed,
    reason: allowed ? null : "migration_required",
    recovery: allowed ? null : "请重新登录（OAuth）一次。",
    updatedAt: null,
    updatedBy: null,
    rtJtiPrefix: null,
    live: false,
    handoffAvailable: false,
    ...extra,
  };
}

function controller(
  accounts: RenewalAccountOwnership[],
  role: "primary" | "readonly" = "primary",
): RenewalOwnershipController {
  return {
    snapshot: null,
    map: ownershipMap({
      role,
      roleSource: "file",
      accounts,
      inflightCount: 0,
      defaults: {
        role,
        readonlyBlocksRefresh: true,
        readonlyBlocksCredentialWrites: true,
        unknownOwnerBlocksRefresh: true,
        manualBypass: false,
      },
    }) as never,
    role,
    loading: false,
    error: null,
    claimingId: null,
    claimError: null,
    refresh: vi.fn(),
    claim: vi.fn(),
  };
}

function render(
  accounts: AccountMeta[],
  ownership: RenewalOwnershipController,
  onRelogin = vi.fn(),
): string {
  return renderToStaticMarkup(
    createElement(RenewalMigrationPanel, {
      accounts,
      renewal: ownership,
      onRelogin,
      onClose: vi.fn(),
    }),
  );
}

describe("RenewalMigrationPanel", () => {
  it("信封账号的所有权未知：列表给「重新登录」，不再出现必失败的「尝试安全交接」", () => {
    const accounts = [account("a", "一号账号", "envelope"), account("b", "二号账号", "envelope")];
    const html = render(accounts, controller([entry("a", "unknown", false), entry("b", "unknown", false)]));
    expect(html).toContain("还剩 2 个账号");
    expect(html).toContain("已完成 0");
    expect(html).toContain("一号账号");
    expect(html).toContain("二号账号");
    expect(html).toContain("重新登录（OAuth）");
    expect(html).not.toContain("尝试安全交接");
  });

  it("行内动作跟卡片同源：live 就是它的明文账号仍给「尝试安全交接」（更省，不发网络请求）", () => {
    const html = render(
      [account("b", "二号账号", "plain")],
      controller([entry("b", "unknown", false, { live: true })]),
    );
    expect(html).toContain("尝试安全交接");
    expect(html).not.toContain("重新登录（OAuth）");
  });

  it("都处理完了：给一条明确的完成态，而不是留一张空列表", () => {
    const html = render([account("a", "一号账号", "envelope")], controller([entry("a", "shift", true)]));
    expect(html).toContain("这一批都处理完了");
    expect(html).not.toContain("重新登录（OAuth）");
  });

  it("只读设备：队列为空（没有可执行动作），也不渲染任何恢复按钮", () => {
    const html = render(
      [account("a", "一号账号", "envelope")],
      controller([entry("a", "unknown", false)], "readonly"),
    );
    expect(html).toContain("这一批都处理完了");
    expect(html).not.toContain("重新登录（OAuth）");
    expect(html).not.toContain("尝试安全交接");
  });

  it("面板自身说明白「每个账号一次、不会发续期请求、数据不会丢」", () => {
    const html = render([account("a", "一号账号", "envelope")], controller([entry("a", "unknown", false)]));
    expect(html).toContain("每个账号登录一次即可");
    expect(html).toContain("不会发出任何续期请求");
    expect(html).toContain("账号数据也不会丢");
  });

  it("账号库明文但 live 不可交接：列表给「重新登录（OAuth）」，不再出现「尝试安全交接」", () => {
    const html = render(
      [account("a", "一号账号", "plain")],
      controller([entry("a", "unknown", false, { live: true, handoffClaimable: false })]),
    );
    expect(html).toContain("重新登录（OAuth）");
    expect(html).not.toContain("尝试安全交接");
  });

  it("交接失败读回仍不可交接：列表回退为「重新登录（OAuth）」", () => {
    const html = render(
      [account("a", "一号账号", "plain")],
      controller([entry("a", "handoff_pending", false, { live: true, handoffClaimable: false })]),
    );
    expect(html).toContain("重新登录（OAuth）");
    expect(html).not.toContain("尝试安全交接");
  });

  it("后端判定可交接：列表保留「尝试安全交接」", () => {
    const html = render(
      [account("a", "一号账号", "plain")],
      controller([entry("a", "unknown", false, { live: true, handoffClaimable: true })]),
    );
    expect(html).toContain("尝试安全交接");
    expect(html).not.toContain("重新登录（OAuth）");
  });
});
