import { describe, expect, it } from "vitest";

import type {
  RenewalAccountOwnership,
  RenewalOwner,
  RenewalOwnershipSnapshot,
  RenewalRole,
} from "@/lib/types";

import {
  cardRenewalBadge,
  GATE_REASON_LABELS,
  gateReasonLabel,
  handoffOutcome,
  needsOAuthRelogin,
  ownerLabel,
  ownerTone,
  ownershipMap,
  refreshAllowed,
  refreshBlockedReason,
  renewalActionQueue,
  renewalBannerModel,
  variantRenewalGate,
} from "./renewal-ownership";

const DEFAULTS: RenewalOwnershipSnapshot["defaults"] = {
  role: "primary",
  readonlyBlocksRefresh: true,
  readonlyBlocksCredentialWrites: true,
  unknownOwnerBlocksRefresh: true,
  manualBypass: false,
};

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
    reason: allowed ? null : "owner_unknown",
    recovery: allowed ? null : "请对账号完成一次 OAuth 重新登录。",
    updatedAt: null,
    updatedBy: null,
    rtJtiPrefix: null,
    ...extra,
  };
}

function snapshot(
  accounts: RenewalAccountOwnership[],
  role: RenewalRole = "primary",
  inflightCount = 0,
): RenewalOwnershipSnapshot {
  return { role, roleSource: "file", accounts, inflightCount, defaults: { ...DEFAULTS, role } };
}

describe("续期所有权：按钮可用性只看后端 allowed", () => {
  it("只有 primary + allowed=true 才允许单账号续期", () => {
    expect(refreshAllowed("primary", entry("a", "shift", true))).toBe(true);
    expect(refreshAllowed("primary", entry("a", "shift", false))).toBe(false);
    expect(refreshAllowed("primary", undefined)).toBe(false);
    // 只读设备即使后端条目 allowed=true 也必须禁止。
    expect(refreshAllowed("readonly", entry("a", "shift", true))).toBe(false);
    expect(refreshAllowed(null, entry("a", "shift", true))).toBe(false);
  });

  it("禁用原因：只读 / 快照缺失 / 后端原因码三种文案互不混淆", () => {
    expect(refreshBlockedReason("readonly", entry("a", "shift", true))).toContain("只读副机");
    expect(refreshBlockedReason("primary", undefined)).toContain("所有权状态");
    expect(refreshBlockedReason("primary", entry("a", "unknown", false))).toContain("所有权未确认");
    expect(refreshBlockedReason("primary", entry("a", "shift", true))).toBeNull();
  });

  it("闸门原因机器码映射：已知码给中文，未知码原样显示（不静默）", () => {
    expect(gateReasonLabel("readonly_device")).toBe(GATE_REASON_LABELS.readonly_device);
    expect(gateReasonLabel("brand_new_code")).toBe("brand_new_code");
    expect(gateReasonLabel(null)).toBeNull();
  });

  it("ownershipMap 以 accountId 对齐；快照外的账号按未知处理", () => {
    const map = ownershipMap(snapshot([entry("a", "shift", true)]));
    expect(map.get("a")?.owner).toBe("shift");
    expect(map.get("b")).toBeUndefined();
    expect(refreshAllowed("primary", map.get("b"))).toBe(false);
  });
});

describe("续期所有权：账号卡徽标与恢复动作", () => {
  it("主机 + shift + 放行不挂徽标（避免整页噪音）", () => {
    expect(cardRenewalBadge("primary", entry("a", "shift", true))).toBeNull();
  });

  it("快照未加载（role=null）不在每张卡重复报错：顶部状态条统一说明", () => {
    expect(cardRenewalBadge(null, undefined)).toBeNull();
    expect(cardRenewalBadge(null, entry("a", "shift", true))).toBeNull();
  });

  it("只读设备每张卡都说明本机不会续期，且不给恢复动作", () => {
    const badge = cardRenewalBadge("readonly", entry("a", "shift", true));
    expect(badge?.label).toContain("只读");
    expect(badge?.action).toBeNull();
  });

  it("官方客户端持有 → 主机上提供安全交接动作", () => {
    const badge = cardRenewalBadge("primary", entry("a", "official_client", false));
    expect(badge?.action).toBe("claim");
    expect(badge?.recovery).toBeTruthy();
  });

  /**
   * CodeBuddy IDE 持有的账号：安全交接（`claim_shift_handoff`）只认 WorkBuddy 桌面端认证
   * 文件，对 IDE 账号点了必然失败（实测截图「安全交接未完成」）。所以 holder=codebuddy_ide
   * 时不能再给「尝试安全交接」按钮；旧数据 / 桌面端（缺省或 workbuddy）保持原动作。
   */
  it("CodeBuddy IDE 持有（holder=codebuddy_ide）→ 不给必然失败的尝试安全交接", () => {
    const badge = cardRenewalBadge(
      "primary",
      entry("a", "official_client", false, {
        holder: "codebuddy_ide",
        recovery:
          "该账号由 CodeBuddy IDE 持有，且本机没有可用的登录态快照：请在 WorkBuddy Shift 中重新登录（OAuth）一次后再切换。",
      }),
    );
    expect(badge?.action).toBeNull();
    expect(badge?.actionLabel).toBeNull();
    expect(badge?.label).toBe("官方客户端持有");
    expect(badge?.recovery).toContain("CodeBuddy IDE");
  });

  it("CodeBuddy IDE 持有且有可用快照 → 可切回，无动作按钮", () => {
    const badge = cardRenewalBadge(
      "primary",
      entry("a", "official_client", false, {
        holder: "codebuddy_ide",
        handoffAvailable: true,
      }),
    );
    expect(badge?.label).toBe("官方客户端持有（可切回）");
    expect(badge?.action).toBeNull();
    expect(badge?.actionLabel).toBeNull();
  });

  it("旧数据缺 holder 或 holder=workbuddy → 仍提供尝试安全交接", () => {
    const legacy = cardRenewalBadge("primary", entry("a", "official_client", false));
    expect(legacy?.action).toBe("claim");
    const workbuddy = cardRenewalBadge(
      "primary",
      entry("a", "official_client", false, { holder: "workbuddy" }),
    );
    expect(workbuddy?.action).toBe("claim");
  });

  /**
   * ISS-10（issue #100）：`unknown` / `handoff_pending` 从「一律给交接」改为「只有本机
   * live 就是它、且明文可验证时才给交接」。原因是交接实现只能 adopt 客户端当前登着的
   * 那个账号：迁移期 N 个账号里最多 1 个满足，其余点一次失败一次。
   */
  it("所有权未知 / 交接中：默认给 OAuth（交接只对 live 里的那个账号成立）", () => {
    for (const owner of ["unknown", "handoff_pending"] as const) {
      const badge = cardRenewalBadge("primary", entry("a", owner, false), "plain");
      expect(badge?.action, owner).toBe("relogin");
      expect(badge?.actionLabel, owner).toBe("重新登录（OAuth）");
      expect(badge?.recovery, owner).toContain("只能交接");
    }
  });

  it("只有「live 就是它 + 明文可验证」的未知账号保留安全交接（更省，且不发网络请求）", () => {
    const badge = cardRenewalBadge(
      "primary",
      entry("a", "unknown", false, { live: true }),
      "plain",
    );
    expect(badge?.action).toBe("claim");
    expect(badge?.actionLabel).toBe("尝试安全交接");
    expect(badge?.recovery).toContain("退出登录");
  });

  it("live 是它但凭据是加密信封：仍然只能 OAuth（读不到明文，交接必失败）", () => {
    const badge = cardRenewalBadge(
      "primary",
      entry("a", "unknown", false, { live: true }),
      "envelope",
    );
    expect(badge?.action).toBe("relogin");
  });

  it("已吊销 / 结果未知 → 必须 OAuth 重新登录（revoked 粘性）", () => {
    for (const owner of ["revoked", "response_unknown"] as const) {
      expect(needsOAuthRelogin(owner)).toBe(true);
      const badge = cardRenewalBadge("primary", entry("a", owner, false));
      expect(badge?.action).toBe("relogin");
      expect(badge?.tone).toBe("danger");
    }
    expect(needsOAuthRelogin("shift")).toBe(false);
  });

  it("有登录态快照的 official_client：显示可切回，不再给安全交接按钮", () => {
    const badge = cardRenewalBadge(
      "primary",
      entry("a", "official_client", false, {
        handoffAvailable: true,
        reason: "official_client_owned",
        recovery: "已保存客户端登录态快照：切回时按快照恢复，无需重新授权。",
      }),
      "envelope",
    );
    expect(badge?.label).toContain("可切回");
    expect(badge?.action).toBeNull();
    expect(badge?.reason).toBeNull();
    expect(badge?.recovery).toContain("无需重新授权");
  });

  it("信封账号没有快照：安全交接必然失败，改为 OAuth 且不重复原因", () => {
    const badge = cardRenewalBadge(
      "primary",
      entry("a", "official_client", false, { reason: "official_client_owned" }),
      "envelope",
    );
    expect(badge?.action).toBe("relogin");
    expect(badge?.reason).toBeNull();
    expect(badge?.recovery).toContain("无法执行安全交接");
  });

  /**
   * ISS-10（issue #100）：迁移期最常见的是 `unknown`，而它原来和 `official_client` 一样
   * 无条件给「尝试安全交接」。信封凭据下这个动作**必然**失败——第二位用户的截图就是
   * 「安全交接未完成 / 无法从官方客户端认证文件验证新的明文凭据」。这三条钉住：
   * 信封 + unknown / handoff_pending → 直接给 OAuth；非信封仍保留交接。
   */
  it("信封 + 所有权未知 / 交接中：不给必失败的「尝试安全交接」，直接给 OAuth", () => {
    for (const owner of ["unknown", "handoff_pending"] as const) {
      const badge = cardRenewalBadge("primary", entry("a", owner, false), "envelope");
      expect(badge?.action, owner).toBe("relogin");
      expect(badge?.actionLabel, owner).toBe("重新登录（OAuth）");
      // 原因句与按钮重复会显得像两句错误，这里要求收起原因、只留一句恢复说明。
      expect(badge?.reason, owner).toBeNull();
      expect(badge?.recovery, owner).toContain("安全交接不会成功");
    }
  });

  it("非信封但 live 不是它：同样只能 OAuth（交接只接受客户端当前登着的账号）", () => {
    const badge = cardRenewalBadge("primary", entry("a", "unknown", false), "plain");
    expect(badge?.action).toBe("relogin");
    expect(badge?.recovery).toContain("只能交接");
  });

  it("客户端正在使用的账号：中性提示，不给任何恢复动作", () => {
    const badge = cardRenewalBadge(
      "primary",
      entry("a", "official_client", false, {
        live: true,
        reason: "official_client_owned",
      }),
      "envelope",
    );
    expect(badge?.label).toContain("正在使用");
    expect(badge?.tone).toBe("muted");
    expect(badge?.action).toBeNull();
    expect(badge?.reason).toBeNull();
  });

  it("原因标题与徽标重复时不再重复显示（官方客户端持有 / 交接中）", () => {
    for (const [owner, reason] of [
      ["official_client", "official_client_owned"],
      ["handoff_pending", "handoff_pending"],
    ] as const) {
      const badge = cardRenewalBadge("primary", entry("a", owner, false, { reason }), "plain");
      expect(badge?.reason, owner).toBeNull();
    }
  });

  it("交接结果以后端状态为准：已变 shift 时即使 RPC 报错也判成功", () => {
    expect(handoffOutcome(entry("a", "shift", true), "写盘后返回失败")).toEqual({
      kind: "success",
    });
    expect(handoffOutcome(entry("a", "official_client", false), "官方客户端仍在运行")).toEqual({
      kind: "failure",
      message: "官方客户端仍在运行",
    });
    expect(handoffOutcome(entry("a", "official_client", false), null)).toEqual({ kind: "pending" });
  });

  it("owner 文案与语气覆盖全部六个状态", () => {
    const owners: RenewalOwner[] = [
      "shift",
      "official_client",
      "handoff_pending",
      "unknown",
      "response_unknown",
      "revoked",
    ];
    for (const owner of owners) {
      expect(ownerLabel(owner)).toBeTruthy();
      expect(ownerTone(owner)).toBeTruthy();
    }
  });
});

describe("续期所有权：账号页顶部状态条", () => {
  it("快照未加载时返回 null（调用方显示加载态）", () => {
    expect(renewalBannerModel(null)).toBeNull();
  });

  it("只读副机：标题写明零请求，条目含全部账号数", () => {
    const model = renewalBannerModel(
      snapshot([entry("a", "shift", false), entry("b", "unknown", false)], "readonly"),
    );
    expect(model?.title).toContain("只读副机");
    expect(model?.title).toContain("不会发出任何续期请求");
    expect(model?.items.some((item) => item.label.includes("本机只读"))).toBe(true);
    expect(model?.items.find((item) => item.label.includes("所有权待确认"))?.count).toBe(1);
  });

  it("主机全放行：成功态，不出现迁移期警告", () => {
    const model = renewalBannerModel(snapshot([entry("a", "shift", true), entry("b", "shift", true)]));
    expect(model?.tone).toBe("success");
    expect(model?.title).toContain("续期主机已就绪");
    expect(model?.items).toEqual([]);
  });

  it("迁移期有 blocked 账号：warning 且标题写明数量，不把 revoked 混成迁移", () => {
    const model = renewalBannerModel(
      snapshot([entry("a", "unknown", false), entry("b", "shift", true)]),
    );
    expect(model?.tone).toBe("warning");
    expect(model?.title).toContain("1 个账号");
    expect(model?.items.find((item) => item.label.includes("所有权待确认"))?.count).toBe(1);
  });

  it("revoked / response_unknown / inflight 存在时升级为 danger", () => {
    const model = renewalBannerModel(
      snapshot([entry("a", "revoked", false), entry("b", "shift", true)]),
    );
    expect(model?.tone).toBe("danger");
    expect(model?.items.find((item) => item.label.includes("已被吊销"))?.count).toBe(1);

    const inflight = renewalBannerModel(snapshot([], "primary", 2));
    expect(inflight?.tone).toBe("danger");
    expect(inflight?.items[0].count).toBe(2);
  });

  it("官方客户端持有 + 无待处理队列：灰色信息条，不提迁移期与逐个处理", () => {
    const model = renewalBannerModel(
      snapshot([entry("a", "official_client", false), entry("b", "official_client", false)]),
      0,
    );
    expect(model?.tone).toBe("muted");
    expect(model?.title).toContain("由官方客户端持有");
    expect(model?.title).not.toContain("迁移期");
    expect(model?.body).not.toContain("逐个处理");
  });

  it("官方客户端持有 + 有队列：正文提示其中多少个需要各登录一次", () => {
    const model = renewalBannerModel(
      snapshot([entry("a", "official_client", false), entry("b", "official_client", false)]),
      2,
    );
    expect(model?.tone).toBe("muted");
    expect(model?.body).toContain("逐个处理");
  });

  it("迁移期（unknown）+ 有队列：warning 且正文保留逐个处理指路", () => {
    const model = renewalBannerModel(snapshot([entry("a", "unknown", false)]), 1);
    expect(model?.tone).toBe("warning");
    expect(model?.title).toContain("迁移期");
    expect(model?.body).toContain("逐个处理");
  });

  it("交接处理中（handoff_pending）不得落进「全部就绪」", () => {
    const model = renewalBannerModel(snapshot([entry("a", "handoff_pending", false)]), 1);
    expect(model?.tone).toBe("warning");
    expect(model?.title).not.toContain("就绪");
    expect(model?.title).toContain("不会自动续期");
    expect(model?.body).toContain("逐个处理");
  });

  it("迁移期但当前档位无待办：正文不得再提「逐个处理」", () => {
    const model = renewalBannerModel(snapshot([entry("a", "unknown", false)]), 0);
    expect(model?.tone).toBe("warning");
    expect(model?.title).toContain("迁移期");
    expect(model?.body).not.toContain("逐个处理");
    expect(model?.body).toContain("另一个档位");
  });
});

describe("续期所有权：工具栏「续期当前档位」门控", () => {
  const ids = ["a", "b"];

  it("只读设备直接禁用并说明", () => {
    const gate = variantRenewalGate("readonly", snapshot([], "readonly"), ids);
    expect(gate.disabled).toBe(true);
    expect(gate.reason).toContain("只读副机");
  });

  it("快照未加载时 fail closed（禁用）", () => {
    expect(variantRenewalGate("primary", null, ids).disabled).toBe(true);
  });

  it("部分账号被阻止时仍可点（允许的会放行，阻止的由结果面板逐账号标注）", () => {
    const gate = variantRenewalGate(
      "primary",
      snapshot([entry("a", "shift", true), entry("b", "revoked", false)]),
      ids,
    );
    expect(gate.disabled).toBe(false);
    expect(gate.blockedCount).toBe(1);
    expect(gate.total).toBe(2);
  });

  it("本档位全部被阻止时禁用并给出数量", () => {
    const gate = variantRenewalGate(
      "primary",
      snapshot([entry("a", "unknown", false), entry("b", "unknown", false)]),
      ids,
    );
    expect(gate.disabled).toBe(true);
    expect(gate.reason).toContain("2 个账号");
  });

  it("没有可见账号时不禁用（沿用「无账号」的既有禁用逻辑）", () => {
    const gate = variantRenewalGate("primary", snapshot([]), []);
    expect(gate.disabled).toBe(false);
  });
});

/**
 * ISS-10：「逐个处理」队列。
 *
 * 队列与卡片按钮同源（都走 `cardRenewalBadge`），这里钉住的只有三件事：谁能进队列、
 * 进来的动作是什么、以及只读/演示环境下不许有一个"点了也没用"的队列。
 */
describe("renewalActionQueue（逐个处理队列）", () => {
  const accounts = [
    { id: "a", credentialKind: "envelope" as const },
    { id: "b", credentialKind: "plain" as const },
    { id: "c", credentialKind: "envelope" as const },
  ];

  it("只收需要用户动手的账号，顺序沿用页面顺序，动作与卡片判定一致", () => {
    const map = ownershipMap(
      snapshot([
        entry("a", "unknown", false), // 信封 + 未知 → relogin
        entry("b", "unknown", false), // 明文但 live 不是它 → 同样只能 OAuth
        entry("c", "shift", true), // 正常账号不进队列
      ]),
    );
    const queue = renewalActionQueue("primary", accounts, map);
    expect(queue).toEqual([
      { accountId: "a", action: "relogin" },
      { accountId: "b", action: "relogin" },
    ]);
  });

  it("官方客户端正在使用的账号不进队列（本来就不该由本机续期）", () => {
    const map = ownershipMap(snapshot([entry("a", "official_client", false, { live: true })]));
    expect(renewalActionQueue("primary", accounts, map)).toEqual([]);
  });

  it("只读设备 / 快照未加载时给空队列：没有任何可执行动作", () => {
    const map = ownershipMap(snapshot([entry("a", "unknown", false)], "readonly"));
    expect(renewalActionQueue("readonly", accounts, map)).toEqual([]);
    expect(renewalActionQueue(null, accounts, new Map())).toEqual([]);
  });

  it("已吊销的账号也进队列（它同样需要一次 OAuth，且是唯一恢复路径）", () => {
    const map = ownershipMap(snapshot([entry("a", "revoked", false)]));
    expect(renewalActionQueue("primary", accounts, map)).toEqual([
      { accountId: "a", action: "relogin" },
    ]);
  });
});

describe("handoffClaimable（issue #113）", () => {
  const relogin = "重新登录（OAuth）";
  const claim = "尝试安全交接";
  const queueOf = (item: ReturnType<typeof entry>) =>
    renewalActionQueue(
      "primary",
      [{ id: "a", credentialKind: "plain" }],
      ownershipMap(snapshot([item])),
    );

  it("账号库明文 + live 不可交接：卡片和队列都给 OAuth，且不说成不是当前登录账号", () => {
    for (const owner of ["unknown", "handoff_pending"] as const) {
      const item = entry("a", owner, false, { live: true, handoffClaimable: false });
      const badge = cardRenewalBadge("primary", item, "plain");
      expect(badge?.action, owner).toBe("relogin");
      expect(badge?.actionLabel, owner).toBe(relogin);
      expect(badge?.actionLabel, owner).not.toBe(claim);
      expect(badge?.recovery, owner).toContain("安全交接不会成功");
      expect(badge?.recovery, owner).not.toContain("不是");
      expect(queueOf(item), owner).toEqual([{ accountId: "a", action: "relogin" }]);
    }
  });

  it("可交接时仍是尝试安全交接（不再用账号库的信封标记推翻后端）", () => {
    for (const owner of ["unknown", "handoff_pending"] as const) {
      const badge = cardRenewalBadge(
        "primary",
        entry("a", owner, false, { live: true, handoffClaimable: true }),
        "envelope",
      );
      expect(badge?.action, owner).toBe("claim");
      expect(badge?.actionLabel, owner).toBe(claim);
    }
  });

  it("交接失败后读回不可交接：判失败，卡片和队列回退为重新登录", () => {
    const before = entry("a", "unknown", false, { live: true, handoffClaimable: true });
    expect(cardRenewalBadge("primary", before, "plain")?.actionLabel).toBe(claim);
    const message = "无法从官方客户端认证文件验证新的明文凭据";
    const after = entry("a", "handoff_pending", false, { live: true, handoffClaimable: false });
    expect(handoffOutcome(after, message)).toEqual({ kind: "failure", message });
    expect(cardRenewalBadge("primary", after, "plain")?.actionLabel).toBe(relogin);
    expect(queueOf(after)).toEqual([{ accountId: "a", action: "relogin" }]);
  });

  it("交接失败但读回仍可交接（例如客户端进程还在）：按钮保持尝试安全交接", () => {
    const still = entry("a", "unknown", false, { live: true, handoffClaimable: true });
    expect(handoffOutcome(still, "官方客户端仍在运行")).toEqual({
      kind: "failure",
      message: "官方客户端仍在运行",
    });
    expect(cardRenewalBadge("primary", still, "plain")?.actionLabel).toBe(claim);
  });

  it("旧快照没有 handoffClaimable：仍按 live + 账号库凭据形态回退", () => {
    expect(
      cardRenewalBadge("primary", entry("a", "unknown", false, { live: true }), "plain")?.action,
    ).toBe("claim");
    expect(
      cardRenewalBadge("primary", entry("a", "unknown", false, { live: true }), "envelope")?.action,
    ).toBe("relogin");
    const notLive = cardRenewalBadge("primary", entry("a", "handoff_pending", false), "plain");
    expect(notLive?.action).toBe("relogin");
    expect(notLive?.recovery).toContain("只能交接");
  });
});

describe("续期所有权：顶部状态条按当前档位计数", () => {
  it("只统计当前档位条目：别的档位由官方客户端持有不算到当前页头", () => {
    const model = renewalBannerModel(
      snapshot([
        entry("cn-1", "official_client", false, { variant: "cn" }),
        entry("cn-2", "shift", true, { variant: "cn" }),
        entry("cn-3", "shift", true, { variant: "cn" }),
        entry("ai-1", "official_client", false, { variant: "ai" }),
        entry("ai-2", "official_client", false, { variant: "ai" }),
      ]),
      0,
      "cn",
    );
    expect(model?.tone).toBe("muted");
    expect(model?.title).toContain("1 个账号由官方客户端持有");
    expect(model?.items.find((item) => item.label === "官方客户端持有")?.count).toBe(1);
  });

  it("当前档位全部由本机续期：标题按当前档位账号数计数", () => {
    const model = renewalBannerModel(
      snapshot([
        entry("cn-1", "shift", true, { variant: "cn" }),
        entry("cn-2", "shift", true, { variant: "cn" }),
        entry("ai-1", "shift", true, { variant: "ai" }),
      ]),
      0,
      "cn",
    );
    expect(model?.tone).toBe("success");
    expect(model?.title).toContain("2 个账号");
  });

  it("旧后端条目没有 variant 时维持全档位计数（兼容）", () => {
    const model = renewalBannerModel(
      snapshot([entry("a", "official_client", false), entry("b", "official_client", false)]),
      0,
      "cn",
    );
    expect(model?.title).toContain("2 个账号由官方客户端持有");
  });
});
