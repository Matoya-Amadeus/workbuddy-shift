/**
 * 续期主机 / 只读副机（设备角色）与每账号凭据所有权。
 *
 * 契约：CONTRACT-V2-FROZEN.md 第 4 节。后端（core）是**唯一判定来源**：这里的
 * `allowed` / `reason` / `recovery` 全部原样来自 `renewal_ownership_snapshot()`，
 * 前端不得根据账号字段或本机进程猜测能不能续期 —— 「立即续期」「续期当前档位」等按钮的
 * 禁用必须引用后端所有权状态（契约明令），前端只负责把后端结论翻译成可读状态。
 */

/** 设备角色：`primary` = 本机负责续期；`readonly` = 只读副机（所有 RT 入口零请求）。 */
export type RenewalRole = "primary" | "readonly";

/**
 * 角色回包里的出厂默认值与**契约性边界**（后端下发，前端不写第二份）。
 *
 * 这四个布尔位就是报告里「不能承诺什么」的用户可见版本：
 * - `readonlyBlocksRefresh`：只读设备阻断全部 RT 请求；
 * - `readonlyBlocksCredentialWrites`：只读设备同时禁止切号/交接等凭据写回；
 * - `unknownOwnerBlocksRefresh`：所有权未知时 fail closed（迁移期零 RT 的依据）；
 * - `manualBypass`：手动续期**不能**绕过闸门（固定 false）。
 */
export interface RenewalRoleDefaults {
  role: RenewalRole;
  readonlyBlocksRefresh: boolean;
  readonlyBlocksCredentialWrites: boolean;
  unknownOwnerBlocksRefresh: boolean;
  manualBypass: boolean;
}

/**
 * `renewal-role.json` 的读取结果（core 的 `load_renewal_role_with_defaults`）。
 *
 * - 文件缺失 => `primary`（兼容既有单机安装；安全性由账号 owner 默认 `unknown` 兜住）；
 * - `roleSource === "invalid-defaulted"` 表示磁盘上的值非法、已按 `primary` 读取，
 *   界面必须显式提示「配置文件被改坏、已按默认值处理」；
 * - `updatedAt` 为 epoch 毫秒。
 */
export interface RenewalPolicy {
  schemaVersion: number;
  role: RenewalRole;
  updatedAt: number;
  /** 角色来源（受控枚举，后端未来可能扩展；前端只在已知值上给提示）。 */
  roleSource?: string;
  defaults: RenewalRoleDefaults;
}

/** 每账号所有权状态（契约第 1.2 节；`revoked` 是粘性状态）。 */
export type RenewalOwner =
  | "shift"
  | "official_client"
  | "handoff_pending"
  | "unknown"
  | "response_unknown"
  | "revoked";

/** 持有凭据的官方客户端类别（`owner === "official_client"` 时有语义）。 */
export type RenewalHolder = "workbuddy" | "codebuddy_ide";

/** 切号目标客户端（逐客户端预检的键）。 */
export type RenewalSwitchClient = "workbuddy" | "codebuddy_ide";

/**
 * 单客户端切号预检（core 只读预检下发，与切号执行时的前置闸共用同一判定）。
 *
 * `allowed=false` 时 `message` 是可直接展示的中文原因（按持有者区分：例如
 * `holder=codebuddy_ide` 时提示在 WorkBuddy 中登录一次，不再导向必然失败的「安全交接」）。
 */
export interface RenewalSwitchCheck {
  allowed: boolean;
  message: string | null;
}

/** `renewal_ownership_snapshot()` 里的单个账号条目。 */
export interface RenewalAccountOwnership {
  accountId: string;
  /**
   * 条目所属档位（`cn` 国内版 / `ai` 国际版）。
   *
   * 账号页顶部续期条按当前档位过滤计数（否则国内版页头会把国际版账号的
   * 「官方客户端持有」也算进来）。旧后端不下发该字段时退回全档位口径。
   */
  variant?: "cn" | "ai";
  owner: RenewalOwner;
  /**
   * 哪一类官方客户端持有凭据（0.10.x 新增）。缺省 / `null` = 旧记录（按 WorkBuddy 桌面端
   * 缺省处理）。`codebuddy_ide` 时安全交接（只认 WorkBuddy 桌面认证文件）必然失败，界面
   * 不得再给「尝试安全交接」按钮；恢复靠切号快照或重新登录。
   */
  holder?: RenewalHolder | null;
  /** 凭据代次：从 1 起单调递增；`0` = 尚未确认的迁移账号。 */
  generation: number;
  /** 后端闸门结论：true = 下一次 RT 请求会被放行。前端只读它，不自行推导。 */
  allowed: boolean;
  /**
   * 受控**原因机器码**（如 `owner_unknown` / `readonly_device`，空 = 放行）。
   *
   * 前端把它映射成短标题、未知码原样显示；可读恢复步骤由 `recovery` 下发
   * （与 core 的 `gate_block_user_message` 同源），这里不猜文案。
   */
  reason: string | null;
  /** 受控恢复步骤；可为空。需要 OAuth 重登时由后端给出。 */
  recovery: string | null;
  /**
   * 本机是否保存了该账号的客户端登录态快照（0.10.4）。
   *
   * `true` 时 `official_client` 可以直接切回（原样写回客户端那一代），不需要 OAuth；
   * 也只在该状态下才隐藏「尝试安全交接」按钮——信封账号点它必然失败。
   */
  handoffAvailable?: boolean;
  /**
   * 客户端当前 live 的就是这个账号（0.10.5）。
   *
   * 用于区分「客户端正在使用」与「切走后待恢复」：前者一切正常，只是本机不续期，
   * 不该显示成故障、更不该给「重新登录」按钮。
   */
  live?: boolean;
  /**
   * 当前能否安全交接（与 core `adopt_plaintext_live_credentials` 同源）。
   *
   * `true` = 官方客户端 live 认证文件就是这个账号，且 access token 是明文、不是加密信封。
   * 不表示设备角色允许、owner 允许、或官方客户端进程已经退出——那些仍由交接接口另判。
   * 旧后端不下发该字段（`undefined`）：前端退回「`live` + 账号库 `credentialKind`」的旧判据。
   */
  handoffClaimable?: boolean;
  /**
   * 逐客户端切号预检（0.10.x 新增）：切到 WorkBuddy / CodeBuddy IDE 是否放行及原因。
   *
   * 与切号执行时的前置闸同源（只读、不写盘）；旧后端不下发该字段（`undefined`）时前端
   * 不提前拦截，仍由点击后的后端闸门兜底。
   */
  switch?: Partial<Record<RenewalSwitchClient, RenewalSwitchCheck>>;
  updatedAt: number | null;
  updatedBy: string | null;
  /** RT 指纹短前缀（8 位，仅诊断；永不输出完整指纹/令牌）。 */
  rtJtiPrefix: string | null;
}

/** 设备角色 + 全部账号所有权的一次快照（core 的 `renewal_ownership_snapshot`）。 */
export interface RenewalOwnershipSnapshot {
  role: RenewalRole;
  /** 角色来源，与 `RenewalPolicy.roleSource` 同口径（`file` / `missing-defaulted` / `invalid-defaulted`）。 */
  roleSource?: string;
  accounts: RenewalAccountOwnership[];
  /** 残留 inflight 数：>0 说明上次刷新在「请求已发出、结果未知」时中断。 */
  inflightCount: number;
  defaults: RenewalRoleDefaults;
}

/**
 * 安全交接（`claim_renewal_handoff`）的回包：成功时是该账号的新所有权条目 + `defaults`。
 *
 * 前端不依赖回包细节展示结论，成功后统一重读 `get_renewal_ownership()`（以后端为准）；
 * 失败时宿主把后端的中文恢复步骤作为错误文案抛出（只读设备 / 官方客户端仍在运行 /
 * 信封无法验证 => 提示 OAuth 重新授权）。
 */
export interface RenewalHandoffResult extends RenewalAccountOwnership {
  defaults?: RenewalRoleDefaults;
}

/** 账号 id → 所有权条目；账号不在表内时视为 `unknown`（后端也会这样返回）。 */
export type RenewalOwnershipMap = ReadonlyMap<string, RenewalAccountOwnership>;

/**
 * 切号弹窗读取所有权预检所需的最小接口（`useRenewalOwnership()` 的控制器满足它）。
 *
 * 用最小接口而不是直接引用页面 hook 类型，避免 `components/` 反向依赖 `pages/`。
 */
export interface RenewalOwnershipReader {
  map: RenewalOwnershipMap;
  refresh: () => void;
}
