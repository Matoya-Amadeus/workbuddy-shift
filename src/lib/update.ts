import type { UpdateInfo } from "./types";

// 本项目自己的发布仓库（与 Rust 侧 `update.rs` 的 GITHUB_OWNER/GITHUB_REPO、以及
// `src-tauri/tauri.conf.json` 的 updater endpoints 三处必须一致）。
// 注意不要指回上游仓库：那会让"查看仓库/下载更新"把用户带回原版（迁移逻辑见 update.rs）。
export const GITHUB_OWNER = "magicapple123";
export const GITHUB_REPO = "workbuddy-shift";
export const GITHUB_REPOSITORY_URL = `https://github.com/${GITHUB_OWNER}/${GITHUB_REPO}`;
export const GITHUB_RELEASE_URL = `${GITHUB_REPOSITORY_URL}/releases/latest`;

/** 在桌面端通过 Tauri opener 打开，在 webui 端打开新标签页。 */
export async function openReleaseUrl(url = GITHUB_RELEASE_URL): Promise<void> {
  const isWebui = typeof window !== "undefined" && !("__TAURI_INTERNALS__" in window);
  if (isWebui) {
    window.open(url, "_blank", "noopener,noreferrer");
    return;
  }
  const { openUrl } = await import("@tauri-apps/plugin-opener");
  await openUrl(url);
}

// ---------------------------------------------------------------------------
// 手动检查更新：BUSY 判据、结果归类、以及 UI 侧的超时兜底
//
// 两个入口（设置页「检查更新」按钮 / 侧栏版本号）走同一个后端命令
// `check_update(force = true)`，因此**结论怎么解读**必须同源：把判据与归类放在这里，
// 调用点只负责把结论翻译成 toast / 弹窗，不再各自维护一份正则。
// ---------------------------------------------------------------------------

/**
 * 更新服务「有任务在跑」而不是失败的文案判定。
 *
 * Rust 拒绝忙碌请求时只回中文文案（没有稳定错误码），前端只能按关键词识别；
 * 设置页与侧栏必须用**同一处**判据，否则同一件事会一处提示 info、一处报 error。
 */
const UPDATE_BUSY_PATTERN = /正在进行|请稍候/;

/** 文案里是否含「正在检查 / 请稍候」这类忙碌语义（多个候选文案按顺序取第一个非空拼接）。 */
export function isUpdateBusyMessage(
  ...texts: (string | null | undefined)[]
): boolean {
  const text = texts.filter((item): item is string => Boolean(item)).join(" ");
  return UPDATE_BUSY_PATTERN.test(text);
}

/** 一次手动检查的结论（调用点据此决定 toast 级别或打开升级弹窗）。 */
export type UpdateCheckOutcome =
  | { kind: "hasUpdate" }
  | { kind: "upToDate" }
  | { kind: "busy"; description?: string }
  | { kind: "failed"; description?: string; error?: unknown }
  | { kind: "timeout"; description: string };

/** 把后端返回的检查结果翻译成 UI 结论（失败与「忙碌」用同一处判据区分）。 */
export function classifyCheckResult(result: UpdateInfo): UpdateCheckOutcome {
  if (result.ok) {
    return result.hasUpdate ? { kind: "hasUpdate" } : { kind: "upToDate" };
  }
  const description = result.message || result.error;
  return isUpdateBusyMessage(result.message, result.error)
    ? { kind: "busy", description }
    : { kind: "failed", description };
}

/**
 * 检查的兜底窗口（毫秒）。
 *
 * 网络卡住 / 更新源不响应 / Rust 侧迟迟不推结果时，版本号会永久禁用并一直转圈——
 * 用户既点不动也看不出发生了什么。超过这个窗口就在 UI 侧解除占用并给一句可读提示
 * （不改后端状态机，也不取消请求：它跑完仍会经 `update-state` 推送真实阶段）。
 */
export const CHECK_BUSY_TIMEOUT_MS = 26_000;

/** 超时结论文案：说清「等了多久」和「下一步做什么」，不暴露内部细节。 */
function timeoutOutcome(timeoutMs: number): UpdateCheckOutcome {
  const seconds = Math.max(1, Math.round(timeoutMs / 1000));
  return {
    kind: "timeout",
    description: `已等待 ${seconds} 秒仍未返回，可能是网络或更新源不可达，请稍后重试`,
  };
}

export interface UpdateCheckOptions {
  /** 发起强制检查（`force = true`：不读缓存）。 */
  check: () => Promise<UpdateInfo>;
  /** UI 占用状态变化（调用点写进 state；卸载后不再回调）。 */
  onBusyChange: (busy: boolean) => void;
  /** 结论 / 超时（调用点负责 toast 与打开弹窗；卸载后不再回调）。 */
  onOutcome: (outcome: UpdateCheckOutcome) => void;
  /** 兜底窗口，默认 {@link CHECK_BUSY_TIMEOUT_MS}。 */
  timeoutMs?: number;
}

export interface UpdateCheckController {
  /** 点版本号：已在检查中则什么都不做（连点不重复发起请求）。 */
  run: () => void;
  /**
   * 报告「Rust 侧是否处于检查中」（幂等，可每次 render 调用）。
   *
   * 后台检查与托盘同一真相源，点击时也应该显示占用；但它的结束信号完全依赖后端推送，
   * 因此同样纳入兜底窗口：只信后端的话，卡住就永久转圈。
   */
  reportExternalChecking: (checking: boolean) => void;
  /** 当前对外展示的占用状态（超时兜底后为 false）。 */
  isBusy: () => boolean;
  /** 卸载时调用：清定时器、作废迟到的结果（避免 setState after unmount）。 */
  dispose: () => void;
}

/**
 * 手动检查更新的控制器：请求去重 + UI 侧超时兜底。
 *
 * 拆成不依赖 React 的工厂，是为了能用假定时器真实断言「超时后解除占用」「连点只发一次」
 * ——仓库的测试环境是 node + `renderToStaticMarkup`（没有 jsdom / testing-library），
 * 组件层拿不到可交互的 DOM，把这段逻辑留在组件里就只能靠 mock 掉被测逻辑来"测"。
 */
export function createUpdateCheckController(
  options: UpdateCheckOptions,
): UpdateCheckController {
  const {
    check,
    onBusyChange,
    onOutcome,
    timeoutMs = CHECK_BUSY_TIMEOUT_MS,
  } = options;

  /** 手动发起的检查在跑。 */
  let manual = false;
  /** 后端报告「检查中」（后台 / 托盘触发的检查）。 */
  let external = false;
  /** 对外展示的占用状态（超时兜底后为 false，但请求可能仍在后台跑）。 */
  let visible = false;
  /** 本轮是否已经超时兜底过（下一次真实结束才重新计窗）。 */
  let expired = false;
  let disposed = false;
  /**
   * 轮次代际：超时 / 卸载 / 新一轮都会自增。
   * 迟到的 Promise 结果据此作废，否则「超时提示 + 随后成功」会和新一轮的结果交叉。
   */
  let generation = 0;
  let timer: ReturnType<typeof setTimeout> | null = null;

  function clearTimer(): void {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
  }

  function publish(next: boolean): void {
    if (visible === next) return;
    visible = next;
    if (disposed) return;
    onBusyChange(next);
  }

  /** 根据 manual / external 与兜底状态，重算对外展示的占用并维护定时器。 */
  function recompute(): void {
    if (disposed) return;
    const raw = manual || external;
    if (!raw) {
      clearTimer();
      expired = false;
      publish(false);
      return;
    }
    if (!expired && timer === null) {
      timer = setTimeout(expire, timeoutMs);
    }
    publish(!expired);
  }

  /** 兜底窗口到点：解除占用、给一句可读提示，并把这一轮的结果作废。 */
  function expire(): void {
    timer = null;
    if (disposed) return;
    // 定时器可能在「已经不再占用」之后才被执行（同一轮清理与回调竞态）。
    if (!manual && !external) return;
    expired = true;
    generation += 1;
    manual = false;
    publish(false);
    onOutcome(timeoutOutcome(timeoutMs));
  }

  function finish(
    mine: number,
    deliver: (outcome: UpdateCheckOutcome) => void,
    outcome: UpdateCheckOutcome,
  ): void {
    // 超时兜底 / 已卸载 / 已开始新一轮：这个结果不再回报。
    if (disposed || mine !== generation) return;
    manual = false;
    recompute();
    deliver(outcome);
  }

  function run(): void {
    if (disposed || manual) return;
    manual = true;
    // 用户重新点击 = 新的一轮：重新计窗（否则上一轮的兜底会立刻把它判死）。
    expired = false;
    const mine = ++generation;
    recompute();
    void check().then(
      (result) => finish(mine, onOutcome, classifyCheckResult(result)),
      (error: unknown) => finish(mine, onOutcome, { kind: "failed", error }),
    );
  }

  function reportExternalChecking(checking: boolean): void {
    if (disposed || external === checking) return;
    external = checking;
    // 外部检查结束且没有手动检查在跑：本轮结束，下一次重新计窗。
    if (!checking && !manual) expired = false;
    recompute();
  }

  function dispose(): void {
    disposed = true;
    generation += 1;
    manual = false;
    external = false;
    clearTimer();
    // 不再回调 onBusyChange：组件已卸载，setState 会变成 after-unmount 告警。
    visible = false;
  }

  return {
    run,
    reportExternalChecking,
    isBusy: () => visible,
    dispose,
  };
}
