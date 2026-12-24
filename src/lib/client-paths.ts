/**
 * 「客户端路径」的形状与跳转口径（issue #74 / T12、T13）。
 *
 * 三件事集中在这里，避免「设置页写一份标签、错误提示写一份跳转」两处漂移：
 * 1. **四行**（`CLIENT_PATH_ROWS`）：设置页卡片的行标题与 `sections.ts` 的搜索索引
 *    共用同一份数据——两处各写一份必然漂移，漂移后的症状是「搜『WorkBuddy 国际版』
 *    命中了卡片，但卡里那一行叫别的名字」；
 * 2. **锚点**：行级锚点 `client-paths-<slot>`，账号页的错误提示直接跳到这里
 *    （`SettingsToc` 挂载时按 `getElementById` 找落点，行锚点因此不需要登记进目录）；
 * 3. **打开失败 → 哪一行**（`clientPathSlotFor`）：kind + 档位映射到四行中的一行。
 *
 * 为什么行标题写死在前端而不是只信后端的 `label`：设置页首帧要能直接渲染这四个行标题
 * （`index.test.ts` 的「索引与渲染一致」门禁在 SSR 下跑，拿不到异步配置），
 * 而且这两处文案本来就是产品名，不是后端探测结果。
 */
import type { ClientPathSlot, OpenClientKind, WbVariant } from "./types";

/** 设置页「客户端路径」卡的节锚点（深链 `/settings#settings-client-paths`）。 */
export const CLIENT_PATHS_SECTION_ID = "settings-client-paths";

/** 卡片里的一行。 */
export interface ClientPathRow {
  slot: ClientPathSlot;
  /** 行标题：与 `sections.ts` 的 `rows` 逐字一致。 */
  label: string;
  /** 该档位主程序的文件名：选择安装目录时用它拼路径。 */
  expectedName: string;
}

/** 四行，顺序与后端 `ClientSlot::ALL` 一致（接口返回也按这个顺序）。 */
export const CLIENT_PATH_ROWS: ClientPathRow[] = [
  { slot: "workbuddyCn", label: "WorkBuddy 国内版", expectedName: "WorkBuddy.exe" },
  { slot: "workbuddyAi", label: "WorkBuddy 国际版", expectedName: "WorkBuddyAI.exe" },
  { slot: "codebuddyIde", label: "CodeBuddy IDE", expectedName: "WorkBuddy Code.exe" },
  // 国内版 IDE 两种真实形态并存，主名取带 CN 的那个（另一个由后端校验放行）。
  { slot: "codebuddyIdeCn", label: "CodeBuddy IDE 国内版", expectedName: "WorkBuddy Code CN.exe" },
];

/** 某一行的 DOM id：账号页的「选择安装位置」按钮就是跳到这里。 */
export function clientPathRowId(slot: ClientPathSlot): string {
  return `client-paths-${slot}`;
}

/**
 * 设置页深链：给了 slot 就落到那一行，否则落到整张卡。
 *
 * 只拼 hash，不拼完整路由：调用方用自己的 `navigate()`（React Router 与演示站的
 * HashRouter 都能吃 `/settings#…` 这种写法，见 `use-navigate-settings.ts`）。
 */
export function clientPathSettingsHref(slot?: ClientPathSlot | null): string {
  return slot
    ? `/settings#${clientPathRowId(slot)}`
    : `/settings#${CLIENT_PATHS_SECTION_ID}`;
}

/**
 * 「打开客户端失败」→ 应该在设置页定位到哪一行。
 *
 * CodeBuddy CLI 没有安装位置可指定（它在 PATH 里找可执行文件），返回 `null`：
 * 调用方据此只跳到「客户端路径」卡，不给用户一个填了也没用的输入。
 */
export function clientPathSlotFor(
  kind: OpenClientKind,
  variant: WbVariant,
): ClientPathSlot | null {
  switch (kind) {
    case "workbuddy":
      return variant === "ai" ? "workbuddyAi" : "workbuddyCn";
    case "codebuddy-ide":
      return variant === "ai" ? "codebuddyIde" : "codebuddyIdeCn";
    case "codebuddy-cli":
      return null;
  }
}

/** 目录末段（去掉前后空白与尾部分隔符，按 `/` 与 `\` 中靠后的那个切分）。 */
function directoryLeaf(directory: string): string {
  const trimmed = directory.trim().replace(/[\\/]+$/, "");
  const index = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  return (index >= 0 ? trimmed.slice(index + 1) : trimmed).trim();
}

/**
 * 「选择安装目录」时该拼的程序名：5.x 更名后主程序名变了，但旧版安装目录仍叫
 * `CodeBuddy` / `CodeBuddy CN`，里面的程序还是旧名。只有目录末段恰好是旧目录名
 * （大小写不敏感）时才沿用旧名，其余目录一律用该行当前主名。
 */
export function expectedExeNameForDirectory(row: ClientPathRow, directory: string): string {
  const leaf = directoryLeaf(directory).toLowerCase();
  if (row.slot === "codebuddyIde" && leaf === "codebuddy") return "CodeBuddy.exe";
  if (row.slot === "codebuddyIdeCn" && leaf === "codebuddy cn") return "CodeBuddy CN.exe";
  return row.expectedName;
}

/**
 * 把「选择的安装目录」补成程序路径。
 *
 * 系统目录对话框只给目录，而后端校验要求的是**程序文件**（或 macOS 的 `.app` 包）。
 * 三条规则：
 * - 已经以 `.app` 结尾 → 原样使用（macOS 选中的就是包本身）；
 * - 已经以该程序名结尾 → 原样使用（用户直接在对话框里指到了文件那一层）；
 * - 否则拼上 `expectedName`。
 *
 * 分隔符优先用**目录自身的写法**（见函数体末尾）：用户从别处粘来的 `D:/Tools/WorkBuddy`
 * 硬拼平台分隔符会得到 `…\WorkBuddy.exe` 这种混合串，虽然后端能切分，但显示出来像拼错了。
 * 目录里两种分隔符都没有时才用调用方给的那个。这条函数是纯字符串拼接，单测要在非 Windows
 * 上跑 Windows 形态的输入，不能读 `process.platform`。
 */
export function installerPathFromDirectory(
  directory: string,
  expectedName: string,
  separator: "\\" | "/",
): string {
  const trimmed = directory.trim().replace(/[\\/]+$/, "");
  if (!trimmed) return "";
  if (/\.app$/i.test(trimmed)) return trimmed;
  const name = expectedName.trim();
  if (!name) return trimmed;
  const lower = trimmed.toLowerCase();
  if (
    lower.endsWith(`${separator}${name.toLowerCase()}`) ||
    lower.endsWith(`/${name.toLowerCase()}`) ||
    lower.endsWith(`\\${name.toLowerCase()}`)
  ) {
    return trimmed;
  }
  /*
   * 分隔符以**目录自身的写法**为准：用户在 macOS 上粘贴了 `D:/Tools/WorkBuddy`
   * （或反向）时，用平台分隔符拼出来的是 `D:/Tools/WorkBuddy\WorkBuddy.exe` 这种混合串，
   * 后端虽然仍能按 `\` 与 `/` 切分，但显示出来像是拼错了。目录里既有 `\` 又有 `/` 时
   * 才回落到平台分隔符。
   */
  const inferred: "\\" | "/" = trimmed.includes("\\") && !trimmed.includes("/")
    ? "\\"
    : trimmed.includes("/") && !trimmed.includes("\\")
      ? "/"
      : separator;
  return `${trimmed}${inferred}${name}`;
}
