import { describe, expect, it } from "vitest";

import { buildSyncToasts } from "./notify";
import type { SyncToastReport } from "./notify";

/**
 * 同步结果提示文案的单测。
 *
 * 这块逻辑原来内联在 `use-session-actions` 的 `notifyResult` 里、直接调 sonner，因此只能靠
 * 手动点界面验收。抽出纯函数后，这里钉住四件最容易回退的事：
 * 1. 跨组成功说的是「副本 / 覆盖 N 个组」，单组说的是「会话 / 完成 N 项」，不能混；
 * 2. 覆盖组数按**实际同步成功的条目**去重，不是按准备阶段的 `groups.length`（写盘途中 `break`
 *    后，未执行的组不该被算成已覆盖）；
 * 3. 整组跳过只展开 2 条原因，其余只报数量；
 * 4. 提示的**顺序与 tone** 固定（成功 → 跳过 → 整组跳过 → 失败 → 待恢复 → 重开失败 → 空态）。
 */

const group = (groupId: string, title: string) => ({ groupId, title, targetCount: 1 });

describe("buildSyncToasts（跨组批量同步）", () => {
  it("跨组成功：说「副本」并且覆盖组数按实际条目去重（不是 groups.length）", () => {
    const toasts = buildSyncToasts({
      synced: [{ groupId: "g-1" }, { groupId: "g-2" }],
      groups: [group("g-1", "组一"), group("g-2", "组二"), group("g-3", "组三")],
    });

    // g-3 在准备清单里但没有真正写盘（例如前面出错 break），不能说「覆盖 3 个组」。
    expect(toasts).toHaveLength(1);
    expect(toasts[0]).toEqual({
      tone: "success",
      title: "已同步 2 个副本",
      description: "覆盖 2 个组",
    });
  });

  it("跨组成功：同一组的多条同步条目只算一个覆盖组", () => {
    const toasts = buildSyncToasts({
      synced: [{ groupId: "g-1" }, { groupId: "g-1" }, { groupId: "g-2" }],
      groups: [group("g-1", "组一"), group("g-2", "组二")],
    });

    expect(toasts[0]).toEqual({
      tone: "success",
      title: "已同步 3 个副本",
      description: "覆盖 2 个组",
    });
  });

  it("跨组成功：条目都没带 groupId 时退化成 groups.length（老后端）", () => {
    const toasts = buildSyncToasts({
      synced: [{}, {}],
      groups: [group("g-1", "组一"), group("g-2", "组二")],
    });

    expect(toasts[0].description).toBe("覆盖 2 个组");
  });
});

describe("buildSyncToasts（单组同步）", () => {
  it("单组成功：说「会话」并报完成项数", () => {
    const toasts = buildSyncToasts({ synced: [{}, {}, {}] });

    expect(toasts).toEqual([
      { tone: "success", title: "已同步 3 个会话", description: "完成 3 项" },
    ]);
  });

  it("给了目标名时 headline 改成「已同步到「…」」，完成项数仍在描述里", () => {
    const toasts = buildSyncToasts({ synced: [{ groupId: "g-1" }] }, "工作号");

    expect(toasts).toEqual([
      { tone: "success", title: "已同步到「工作号」", description: "完成 1 项" },
    ]);
  });
});

describe("buildSyncToasts（宿主重开与待恢复）", () => {
  it("插件侧重开：JetBrains 客户端指名 JetBrains IDE，未指定客户端时按 VS Code", () => {
    const jetbrains = buildSyncToasts({ synced: [{}], restartedEditor: true, client: "jetbrains" });
    const fallback = buildSyncToasts({ synced: [{}], restartedEditor: true });

    expect(jetbrains[0].description).toBe("完成 1 项，已重新打开 JetBrains IDE");
    // 缺省 VS Code：WorkBuddy / CodeBuddy IDE 的报告不该走到这条分支，兜底也必须是可读的宿主名。
    expect(fallback[0].description).toBe("完成 1 项，已重新打开 VS Code");
  });

  it("档位重开提示优先于宿主编号：restartedVariants 非空时不提编辑器", () => {
    const toasts = buildSyncToasts({
      synced: [{ groupId: "g-1" }, { groupId: "g-2" }],
      groups: [group("g-1", "组一"), group("g-2", "组二")],
      restartedVariants: ["cn", "ai"],
      restartedEditor: true,
      client: "vscodeExt",
    });

    expect(toasts[0].description).toBe("覆盖 2 个组，已重新打开 国内版、国际版");
  });

  it("整组跳过：只展开前 2 条原因，其余只报数量", () => {
    const toasts = buildSyncToasts({
      skippedGroups: [
        { groupId: "g-1", title: "组一", reasonCode: "diverge", message: "存在分歧" },
        { groupId: "g-2", title: "组二", reasonCode: "noSafeSource", message: "没有可用来源" },
        { groupId: "g-3", title: "", reasonCode: "detailFailed", message: "读取详情失败" },
      ],
    });

    expect(toasts).toHaveLength(1);
    expect(toasts[0].tone).toBe("warning");
    expect(toasts[0].title).toBe("跳过 3 个组");
    // 第三条落到「另有」，标题为空时退回 groupId，避免出现「：读取详情失败」。
    expect(toasts[0].description).toBe("组一：存在分歧；组二：没有可用来源；另有 1 个组跳过");
  });

  it("单组跳过：逐条带后端原因与组名，不只说已跳过（ISS-07-A）", () => {
    const toasts = buildSyncToasts({
      skipped: [
        { groupId: "g-1", message: "存在分歧，无法安全快进" },
        { groupId: "g-2", message: "基线记录缺失" },
      ],
      groups: [group("g-1", "组一"), group("g-2", "组二")],
    });

    expect(toasts).toHaveLength(1);
    expect(toasts[0].tone).toBe("warning");
    expect(toasts[0].title).toBe("有 2 项跳过");
    expect(toasts[0].description).toBe("组一：存在分歧，无法安全快进；组二：基线记录缺失");
  });

  it("跳过项没有原因时回退兜底文案，不出现空组名", () => {
    const toasts = buildSyncToasts({ skipped: [{}] });
    expect(toasts[0].description).toBe("预览过期或复核后不再符合安全条件的项不会计为成功。");
  });

  it("失败与待恢复各产生一条 error，待恢复优先用临时文件原因、没有原因时给兜底", () => {
    const withReasons = buildSyncToasts({
      errors: [{ error: "目标账号会话写入失败" }],
      needsRecovery: true,
      temporaryFiles: [{ reason: "备份目录未清理" }, { reason: "待恢复的写入未完成" }],
    });
    const noReasons = buildSyncToasts({ needsRecovery: true, temporaryFiles: [] });

    expect(withReasons).toEqual([
      { tone: "error", title: "部分会话同步失败", description: "目标账号会话写入失败" },
      { tone: "error", title: "会话操作待恢复", description: "备份目录未清理；待恢复的写入未完成" },
    ]);
    expect(noReasons).toEqual([
      { tone: "error", title: "会话操作待恢复", description: "已保留恢复所需材料。" },
    ]);
  });

  it("editorError 用客户端标签，不能把 JetBrains 用户说成 VS Code", () => {
    const toasts = buildSyncToasts({ synced: [{}], editorError: "IDE 启动超时", client: "jetbrains" });

    expect(toasts).toEqual([
      { tone: "success", title: "已同步 1 个会话", description: "完成 1 项" },
      { tone: "warning", title: "JetBrains IDE 未能自动重新打开", description: "IDE 启动超时" },
    ]);
  });
});

describe("buildSyncToasts（顺序与空态）", () => {
  it("顺序固定：成功 → 单条跳过 → 整组跳过 → 失败 → 待恢复 → 重开失败", () => {
    const report: SyncToastReport = {
      synced: [{ groupId: "g-1" }],
      skipped: [{}],
      skippedGroups: [{ groupId: "g-2", title: "组二", reasonCode: "diverge", message: "存在分歧" }],
      errors: [{ error: "一个失败" }],
      needsRecovery: true,
      temporaryFiles: [{ reason: "待恢复" }],
      editorError: "未能重开",
      client: "vscodeExt",
      groups: [group("g-1", "组一")],
    };

    const toasts = buildSyncToasts(report);

    expect(toasts.map((item) => item.tone)).toEqual([
      "success",
      "warning",
      "warning",
      "error",
      "error",
      "warning",
    ]);
    expect(toasts.map((item) => item.title)).toEqual([
      "已同步 1 个副本",
      "有 1 项跳过",
      "跳过 1 个组",
      "部分会话同步失败",
      "会话操作待恢复",
      "VS Code 未能自动重新打开",
    ]);
    expect(toasts[1].description).toBe("预览过期或复核后不再符合安全条件的项不会计为成功。");
  });

  it("什么都没发生时只返回一条 info 空态（不叠任何其它提示）", () => {
    expect(buildSyncToasts({})).toEqual([{ tone: "info", title: "当前没有需要同步的副本" }]);
    // 显式空数组 / undefined 字段与缺省等价。
    expect(buildSyncToasts({ synced: [], skipped: [], errors: [], groups: [], skippedGroups: [] }))
      .toEqual([{ tone: "info", title: "当前没有需要同步的副本" }]);
  });

  it("有跳过但没有成功时不出空态（空态会盖住真实结论）", () => {
    const toasts = buildSyncToasts({ skipped: [{}] });

    expect(toasts).toHaveLength(1);
    expect(toasts[0].tone).toBe("warning");
  });
});

describe("buildSyncToasts（未执行的副本）", () => {
  it("未执行只给 info：不参与失败计数，也不被说成「失败」", () => {
    const toasts = buildSyncToasts({
      synced: [{ groupId: "g-1" }],
      groups: [group("g-1", "组一")],
      // 批次级问题之后的目标：core 侧记进 `notAttempted`，不是 `errors`。
      notAttempted: [
        {
          groupId: "g-2",
          targetMemberId: "m-2",
          message: "同批次的前序目标遇到批次级问题（会话数据无法打开），该目标本次未执行",
        },
        {
          groupId: "g-3",
          targetMemberId: "m-3",
          message: "同批次的前序目标遇到批次级问题（会话数据无法打开），该目标本次未执行",
        },
      ],
    });

    const info = toasts.filter((item) => item.tone === "info");
    expect(info).toHaveLength(1);
    expect(info[0].title).toBe("2 个副本未执行（不是失败）");
    // 原因原样保留，且同一条原因只出现一次（两个目标同一个批次级原因）。
    expect(info[0].description).toBe(
      "同批次的前序目标遇到批次级问题（会话数据无法打开），该目标本次未执行",
    );
    // 差额不是失败：不能出现 error，也不能把「成功 N + 失败 M」说成失败。
    expect(toasts.some((item) => item.tone === "error")).toBe(false);
  });

  it("未执行与失败并存：两条提示都在，顺序是 未执行 → 失败（info 不盖住失败）", () => {
    const toasts = buildSyncToasts({
      errors: [{ error: "目标账号会话写入失败" }],
      notAttempted: [{ message: "同批次的前序目标遇到批次级问题，该目标本次未执行" }],
    });

    expect(toasts.map((item) => item.tone)).toEqual(["info", "error"]);
    expect(toasts[0].title).toBe("1 个副本未执行（不是失败）");
    expect(toasts[1].title).toBe("部分会话同步失败");
  });

  it("未执行缺原因时给兜底说明，且不出空态（空态会盖住真实结论）", () => {
    const toasts = buildSyncToasts({ notAttempted: [{ groupId: "g-1" }] });

    expect(toasts).toHaveLength(1);
    expect(toasts[0].tone).toBe("info");
    expect(toasts[0].description).toContain("这些副本没有被改动");
    // 有「未执行」就不是「什么都需要同步」：空态标题绝对不能同时出现。
    expect(toasts.map((item) => item.title)).not.toContain("当前没有需要同步的副本");
  });
});

/**
 * 待恢复提示的**语气分级**（R13）。
 *
 * 判定不变：`needsRecovery` 为真就代表现场没收敛；变的只是等级。后端（`session::run`）用
 * `recoveryKind` 说明现场性质，聚合层原样透传：
 *
 * - `"retryable"`：只剩可重试的未完成写入，下次同步自动重试 —— 只出 info；
 * - `"blocking"` 或**缺省**：必须人工处理（后端的判定，或旧后端/插件内核没这个字段）
 *   —— 照旧出 error，标题与文案逐字不变。
 */
describe("buildSyncToasts（待恢复的语气分级）", () => {
  it("retryable 只出 info，整份提示里零 error", () => {
    const toasts = buildSyncToasts({ needsRecovery: true, recoveryKind: "retryable" });

    expect(toasts).toEqual([
      {
        tone: "info",
        title: "有写入会在下次同步自动完成",
        description: "上次有一项写入还没完成，下次同步会自动重试",
      },
    ]);
    // 可重试的写入不需要用户动手：一次 error 都不该出现。
    expect(toasts.some((item) => item.tone === "error")).toBe(false);
  });

  it("retryable 也保留临时备份原因（有原因时不吞掉细节）", () => {
    const toasts = buildSyncToasts({
      needsRecovery: true,
      recoveryKind: "retryable",
      temporaryFiles: [{ reason: "映射库暂时不可用" }],
    });

    expect(toasts).toEqual([
      { tone: "info", title: "有写入会在下次同步自动完成", description: "映射库暂时不可用" },
    ]);
  });

  it("缺省 recoveryKind（旧后端 / 插件内核）保守回退成 error，文案逐字不变", () => {
    const toasts = buildSyncToasts({ needsRecovery: true, temporaryFiles: [] });

    expect(toasts).toEqual([
      { tone: "error", title: "会话操作待恢复", description: "已保留恢复所需材料。" },
    ]);
  });

  it("blocking 仍是 error，且不受 info 干扰", () => {
    const toasts = buildSyncToasts({ needsRecovery: true, recoveryKind: "blocking" });

    expect(toasts).toEqual([
      { tone: "error", title: "会话操作待恢复", description: "已保留恢复所需材料。" },
    ]);
  });
});

/**
 * 大文件预检待确认（ISS-04 / #111）：`needsConfirm` 非空时副本尚未写入，既不是成功也不是
 * 「没有需要同步的副本」——必须给 warning，且不得落进空态提示。
 */
describe("buildSyncToasts（大文件待确认）", () => {
  const confirmItem = {
    groupId: "g-1",
    sizeBytes: 1_103_235_589,
    estTime: "约 11 秒",
    estMemPeakBytes: 68_951_850,
    diskNeededBytes: 3_074_912_799,
    interruptRisk: "中断后不会留下半截目标：下次会重新检查",
    warnings: [],
  };

  it("needsConfirm 非空：出 warning 提示，且不再误报空态", () => {
    const toasts = buildSyncToasts({ needsConfirm: [confirmItem] });

    expect(toasts).toEqual([
      {
        tone: "warning",
        title: "有 1 个大体积副本需要确认后同步",
        description: "这些会话达到大文件预检阈值，本次尚未写入；确认后才能继续。",
      },
    ]);
    expect(toasts.some((item) => item.title === "当前没有需要同步的副本")).toBe(false);
  });

  it("needsConfirm 为空数组 / 缺省：仍按空态提示（不影响旧后端）", () => {
    expect(buildSyncToasts({ needsConfirm: [] })).toEqual([
      { tone: "info", title: "当前没有需要同步的副本" },
    ]);
    expect(buildSyncToasts({})).toEqual([
      { tone: "info", title: "当前没有需要同步的副本" },
    ]);
  });

  it("待确认与其他结果并存：保留原有成功提示，不吞需求确认项", () => {
    const toasts = buildSyncToasts({
      synced: [{ groupId: "g-0" }],
      needsConfirm: [confirmItem, { ...confirmItem, groupId: "g-2" }],
    });

    expect(toasts.map((item) => item.tone)).toEqual(["success", "warning"]);
    expect(toasts[1]?.title).toBe("有 2 个大体积副本需要确认后同步");
  });
});
