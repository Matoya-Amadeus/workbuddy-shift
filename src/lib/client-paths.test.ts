import { describe, expect, it } from "vitest";

import {
  CLIENT_PATH_ROWS,
  CLIENT_PATHS_SECTION_ID,
  clientPathRowId,
  clientPathSettingsHref,
  clientPathSlotFor,
  expectedExeNameForDirectory,
  installerPathFromDirectory,
  type ClientPathRow,
} from "./client-paths";

/**
 * 「客户端路径」的四行、锚点与「打开失败 → 哪一行」映射（issue #74 / T12、T13）。
 *
 * 这些是**纯函数**：设置页卡片与账号页错误提示共用它们，改一处两边同时生效；
 * 因此这里锁的是「两处不会各自漂移」，而不是某个组件的渲染细节。
 */
describe("客户端路径：行表与锚点", () => {
  it("四行的 slot 与后端 ClientSlot 键名一一对应，且顺序稳定", () => {
    expect(CLIENT_PATH_ROWS.map((row) => row.slot)).toEqual([
      "workbuddyCn",
      "workbuddyAi",
      "codebuddyIde",
      "codebuddyIdeCn",
    ]);
    // 行标题必须唯一：重复会让设置页搜索与「索引 = 渲染」门禁失去区分度。
    const labels = CLIENT_PATH_ROWS.map((row) => row.label);
    expect(new Set(labels).size).toBe(labels.length);
    // 每行都要有主程序名（「选择文件夹」用它拼路径）。
    for (const row of CLIENT_PATH_ROWS) expect(row.expectedName.endsWith(".exe")).toBe(true);
  });

  it("5.x 更名后两行 IDE 主程序名更新，其余两行不变", () => {
    const expected: Record<string, string> = {
      workbuddyCn: "WorkBuddy.exe",
      workbuddyAi: "WorkBuddyAI.exe",
      codebuddyIde: "WorkBuddy Code.exe",
      codebuddyIdeCn: "WorkBuddy Code CN.exe",
    };
    expect(CLIENT_PATH_ROWS).toHaveLength(Object.keys(expected).length);
    for (const row of CLIENT_PATH_ROWS) {
      expect(row.expectedName).toBe(expected[row.slot]);
    }
  });

  it("行锚点与整卡锚点各不相同，深链能落到具体一行", () => {
    const ids = CLIENT_PATH_ROWS.map((row) => clientPathRowId(row.slot));
    expect(new Set(ids).size).toBe(ids.length);
    expect(ids).toContain("client-paths-workbuddyCn");
    for (const id of ids) expect(id).not.toBe(CLIENT_PATHS_SECTION_ID);

    expect(clientPathSettingsHref("codebuddyIdeCn")).toBe("/settings#client-paths-codebuddyIdeCn");
    // 没有 slot（CLI）时落到整张卡，不编一个不存在的行为落点。
    expect(clientPathSettingsHref(null)).toBe(`/settings#${CLIENT_PATHS_SECTION_ID}`);
  });
});

describe("打开失败 → 应定位到哪一行", () => {
  it("WorkBuddy 两档位分别落到国内版 / 国际版那一行", () => {
    expect(clientPathSlotFor("workbuddy", "cn")).toBe("workbuddyCn");
    expect(clientPathSlotFor("workbuddy", "ai")).toBe("workbuddyAi");
  });

  it("CodeBuddy IDE 两档位分别落到国际版 / 国内版那一行", () => {
    expect(clientPathSlotFor("codebuddy-ide", "ai")).toBe("codebuddyIde");
    expect(clientPathSlotFor("codebuddy-ide", "cn")).toBe("codebuddyIdeCn");
  });

  it("CLI 没有可指定的安装位置，返回 null（落到整张卡）", () => {
    expect(clientPathSlotFor("codebuddy-cli", "cn")).toBeNull();
    expect(clientPathSlotFor("codebuddy-cli", "ai")).toBeNull();
  });
});

describe("「选择文件夹」→ 程序路径", () => {
  it("普通目录拼上该客户端的程序名（两种分隔符都支持）", () => {
    expect(installerPathFromDirectory("D:\\Tools\\WorkBuddy", "WorkBuddy.exe", "\\")).toBe(
      "D:\\Tools\\WorkBuddy\\WorkBuddy.exe",
    );
    expect(installerPathFromDirectory("/opt/workbuddy", "WorkBuddy.exe", "/")).toBe(
      "/opt/workbuddy/WorkBuddy.exe",
    );
  });

  it("目录带尾分隔符 / 前后空白都不重复分隔符", () => {
    expect(installerPathFromDirectory("  D:\\Tools\\WorkBuddy\\  ", "WorkBuddy.exe", "\\")).toBe(
      "D:\\Tools\\WorkBuddy\\WorkBuddy.exe",
    );
    expect(installerPathFromDirectory("D:/Tools/WorkBuddy/", "WorkBuddy.exe", "\\")).toBe(
      "D:/Tools/WorkBuddy/WorkBuddy.exe",
    );
  });

  it("已经指到程序文件本身时不重复拼接（大小写不敏感）", () => {
    expect(installerPathFromDirectory("D:\\Tools\\workbuddy.exe", "WorkBuddy.exe", "\\")).toBe(
      "D:\\Tools\\workbuddy.exe",
    );
  });

  it("macOS 选中的 .app 包原样使用", () => {
    expect(
      installerPathFromDirectory("/Applications/WorkBuddy.app", "WorkBuddy.exe", "/"),
    ).toBe("/Applications/WorkBuddy.app");
  });

  it("空目录 / 空程序名不造出半截路径", () => {
    expect(installerPathFromDirectory("   ", "WorkBuddy.exe", "\\")).toBe("");
    expect(installerPathFromDirectory("D:\\Tools", "  ", "\\")).toBe("D:\\Tools");
  });
});

describe("选择目录 → 是否沿用旧版程序名", () => {
  const row = (slot: string): ClientPathRow => {
    const found = CLIENT_PATH_ROWS.find((item) => item.slot === slot);
    if (!found) throw new Error(`missing client path row: ${slot}`);
    return found;
  };

  it("国际版：只有旧目录 CodeBuddy 用旧名，其余用新名", () => {
    const ide = row("codebuddyIde");
    expect(expectedExeNameForDirectory(ide, "D:\\Programs\\CodeBuddy")).toBe("CodeBuddy.exe");
    expect(expectedExeNameForDirectory(ide, "D:\\Programs\\CodeBuddy\\")).toBe("CodeBuddy.exe");
    expect(expectedExeNameForDirectory(ide, "  D:\\Programs\\codebuddy  ")).toBe("CodeBuddy.exe");
    expect(expectedExeNameForDirectory(ide, "/Applications/CodeBuddy/")).toBe("CodeBuddy.exe");
    expect(expectedExeNameForDirectory(ide, "D:/Programs/CodeBuddy")).toBe("CodeBuddy.exe");
    // 新目录（含更名后的 WorkBuddy Code）与自定义目录都用新名。
    expect(expectedExeNameForDirectory(ide, "D:\\Programs\\WorkBuddy Code")).toBe(
      "WorkBuddy Code.exe",
    );
    expect(expectedExeNameForDirectory(ide, "D:\\MyTools\\IDE")).toBe("WorkBuddy Code.exe");
  });

  it("国内版：只有旧目录 CodeBuddy CN 用旧名，其余用新名", () => {
    const ideCn = row("codebuddyIdeCn");
    expect(expectedExeNameForDirectory(ideCn, "D:\\Programs\\CodeBuddy CN")).toBe("CodeBuddy CN.exe");
    expect(expectedExeNameForDirectory(ideCn, "C:\\Program Files\\codebuddy cn\\")).toBe(
      "CodeBuddy CN.exe",
    );
    expect(expectedExeNameForDirectory(ideCn, "  /opt/CodeBuddy CN/  ")).toBe("CodeBuddy CN.exe");
    // 新目录、国际旧目录与自定义目录都用新名。
    expect(expectedExeNameForDirectory(ideCn, "D:\\Programs\\WorkBuddy Code CN")).toBe(
      "WorkBuddy Code CN.exe",
    );
    expect(expectedExeNameForDirectory(ideCn, "D:\\Programs\\CodeBuddy")).toBe(
      "WorkBuddy Code CN.exe",
    );
    expect(expectedExeNameForDirectory(ideCn, "D:\\Custom")).toBe("WorkBuddy Code CN.exe");
  });

  it("其它两行永远用该行主名，不受目录名影响", () => {
    expect(expectedExeNameForDirectory(row("workbuddyCn"), "D:\\CodeBuddy")).toBe("WorkBuddy.exe");
    expect(expectedExeNameForDirectory(row("workbuddyAi"), "D:\\CodeBuddy CN")).toBe(
      "WorkBuddyAI.exe",
    );
  });

  it("搭配 installerPathFromDirectory：旧目录拼出旧程序名，新目录拼出新名", () => {
    const oldDir = "D:\\Programs\\CodeBuddy";
    expect(
      installerPathFromDirectory(
        oldDir,
        expectedExeNameForDirectory(row("codebuddyIde"), oldDir),
        "\\",
      ),
    ).toBe("D:\\Programs\\CodeBuddy\\CodeBuddy.exe");
    const newDir = "D:\\Programs\\WorkBuddy Code";
    expect(
      installerPathFromDirectory(
        newDir,
        expectedExeNameForDirectory(row("codebuddyIde"), newDir),
        "\\",
      ),
    ).toBe("D:\\Programs\\WorkBuddy Code\\WorkBuddy Code.exe");
  });
});
