import type {
  AccountMeta,
  AccountRecord,
  AppStatus,
  DisplayField,
  EncryptedExportResult,
  ImportPreviewAccount,
  ImportResult,
  OAuthPollResult,
  OAuthStartResult,
  SessionSyncSelection,
  SwitchResult,
  UpdateAccountMark,
  WbVariant,
} from "../types";
import { demoModeEnabled } from "../demo-mode";
import { screenshotDemoResponse } from "../screenshot-demo/index";
import { call, isWebui, variantArgs } from "./core";

// ---------------------------------------------------------------------------
// 状态 / 账号
// ---------------------------------------------------------------------------

/** 运行状态 / 当前账号 / 应用路径；`variant` 缺省为国内版。 */
export function getStatus(variant?: WbVariant): Promise<AppStatus> {
  return call("get_status", variantArgs(variant));
}

/** 返回全部档位的账号，由调用方按 `variant` 过滤。 */
export function getAccounts(): Promise<{ accounts: AccountMeta[] }> {
  return call("get_accounts");
}

/**
 * 开发环境信息：桌面版是否被 `WB_SHIFT_HOME` 重定向到沙箱数据目录。
 *
 * 只读、纯计算（后端不读文件）。`home` 是实际生效的家目录，`realHome` 是未被
 * 重定向的真实家目录，两者一起放进角标的 tooltip，便于确认当前窗口读到的是沙箱副本。
 *
 * webui / 演示模式没有这条命令（浏览器预览里也没有），降级为「非沙箱」而不是抛错：
 * 角标只是提示，不能因此打断页面渲染。
 */
export async function getDevEnvironment(): Promise<{
  sandboxed: boolean;
  home: string;
  realHome: string;
}> {
  if (demoModeEnabled || isWebui()) {
    return { sandboxed: false, home: "", realHome: "" };
  }
  try {
    return await call("dev_environment");
  } catch {
    // 老宿主 / 命令缺失时按非沙箱处理：宁可不显示角标，也不在首屏弹错误。
    return { sandboxed: false, home: "", realHome: "" };
  }
}

export function deleteAccount(accountId: string): Promise<{ ok: boolean }> {
  return call("delete_account", { accountId });
}

/**
 * 更新账号本地展示字段（备注 / 显示选择 / 标记）。
 * patch 只传需要改的项：`note`（字符串或 null 清空）、`displayField`、
 * `mark`（标记对象或 null 解除，见 R5-04）。
 */
export function updateAccountDisplay(
  accountId: string,
  patch: {
    note?: string | null;
    displayField?: DisplayField;
    mark?: UpdateAccountMark | null;
  },
): Promise<{ ok: boolean; account: AccountMeta }> {
  if (demoModeEnabled) {
    return Promise.resolve(
      screenshotDemoResponse("update_account_display", { accountId, patch }) as {
        ok: boolean;
        account: AccountMeta;
      },
    );
  }
  return call("update_account_display", { accountId, patch });
}

/**
 * 发起登录：两档统一为 OAuth 登录授权；`variant` 缺省为国内版
 * （档位由后端记忆，轮询无需再传）。
 *
 * `reloginAccountId`（R13 T1.4）是**加法式**参数：不传时请求体与改造前逐字一致
 * （`variantArgs` 的 `undefined` / `{variant}` 原样透传）；传了 = 原位重登那个账号，
 * 采到的凭据写回这条记录，UID / 档位与目标不一致时后端拒写并返回可读原因。
 */
export function oauthStart(variant?: WbVariant, reloginAccountId?: string): Promise<OAuthStartResult> {
  const base = variantArgs(variant);
  if (!reloginAccountId) return call("oauth_start", base);
  return call("oauth_start", { ...base, reloginAccountId });
}

export function oauthStatus(loginId: string): Promise<OAuthPollResult> {
  return call("oauth_status", { loginId });
}

/** 导入本机当前登录态；`variant` 缺省为国内版（对应各自的登录态文件）。 */
export function importLocal(variant?: WbVariant): Promise<{ ok: boolean; account: AccountMeta }> {
  return call("import_local", variantArgs(variant));
}

export function exportAccounts(accountIds: string[]): Promise<{ ok: boolean; accounts: AccountRecord[] }> {
  return call("export_accounts", { accountIds });
}

/** 桌面端：把完整记录写入用户选择的路径（系统保存对话框产物）。 */
export function exportAccountsToPath(
  accountIds: string[],
  path: string,
): Promise<{ ok: boolean; path: string }> {
  return call("export_accounts_to_path", { accountIds, path });
}

export function previewImportAccounts(
  fileText: string,
): Promise<{ accounts: ImportPreviewAccount[]; total: number }> {
  return call("preview_import_accounts", { fileText });
}

/**
 * 按选中索引导入账号。
 *
 * Q25：后端默认在写库前对每个账号做一次只读探活（每个账号一次请求、绝不刷新），
 * 结论在 `ImportResult.probes` 里逐账号返回，**不影响导入本身**。
 * `skipProbe = true` 时行为与改造前逐字一致（离线导入 / 不想等探活）。
 */
export function importAccounts(
  fileText: string,
  indexes: number[],
  skipProbe?: boolean,
): Promise<ImportResult> {
  return call("import_accounts", { fileText, indexes, skipProbe });
}

/**
 * 加密导出（issue #186）：把**全部**账号用口令加密写入用户选择的路径。
 *
 * 口令策略（≥8 位）、信封格式与原子写都在 core；这里只转发两个参数。
 * 只有桌面端会调用（保存对话框给的是本机绝对路径），WebUI 没有等价入口。
 */
export function exportAccountsEncrypted(path: string, password: string): Promise<EncryptedExportResult> {
  return call("export_accounts_encrypted", { path, password });
}

/**
 * 加密导入（issue #186）：解密备份文件并按「导入备份」的同一套合并语义写回账号库。
 *
 * 不需要预览勾选：加密导出导的就是整份账号集，导入时整份合入。
 *
 * T23：与 `importAccounts` 同口径——默认写库前对每个账号做一次只读探活（每账号一次请求、
 * 绝不刷新），结论在 `ImportResult.probes` 里逐账号返回，**不影响导入本身**；
 * `skipProbe = true` 时不发任何请求，行为与改造前逐字一致（离线导入）。
 */
export function importAccountsEncrypted(
  path: string,
  password: string,
  skipProbe?: boolean,
): Promise<ImportResult> {
  return call("import_accounts_encrypted", { path, password, skipProbe });
}

export function switchAccount(args: {
  accountId: string;
  restart?: boolean;
  shareSessions?: boolean;
  copySessionIds?: string[];
  syncSelections?: SessionSyncSelection[];
  /**
   * 认领后补齐归档（issue #61 方案 2）：只有确认页勾选了那一个选项才传 `true`。
   *
   * 缺省（不传 / `false`）与改造前逐字等价：只写工具关联，不碰目标账号的归档状态。
   * 后端也只对「获授权 + 确为本次新认领」的会话对生效。
   */
  archiveClaimed?: boolean;
  /** 大文件预检确认（ISS-04）：确认框勾选后随重试请求传 true。 */
  confirmLargeSessions?: boolean;
  /**
   * 勾选要同步的定时任务 id（ISS-05）：不传 = 旧行为（同步全部启用任务）；
   * 空数组 = 本次不同步任何定时任务。
   */
  automationTaskIds?: string[];
  /**
   * #115：是否同时更新目标账号的同名启用定时任务（缺省/不传 = 旧行为：跳过）。
   * 仅在用户本次弹窗勾选时传 `true`。
   */
  automationOverwriteEnabled?: boolean;
}): Promise<SwitchResult> {
  return call("switch_account", args as unknown as Record<string, unknown>);
}

/** 切换进度（webui 轮询用；桌面端走事件，此函数无副作用）。 */
export function switchProgress(): Promise<{ running: boolean; progress: string | null }> {
  return call("switch_progress");
}
