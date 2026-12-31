import { SessionArchiveReport, SessionCopyReport, SessionRecoveryReport, SessionSyncReport } from "./session";

/**
 * WorkBuddy 客户端档位：国内版（cn）/ 国际版（ai）。
 * 后端以字符串返回，历史数据与旧响应可能缺省该字段，读取时统一按国内版处理。
 */
export type WbVariant = "cn" | "ai";

/**
 * 账号卡片显示名取哪个字段（每账号独立的本地偏好）。
 *
 * R5-07 起显示名统一为「备注优先」（见 `src/lib/account-display.ts` 的 `displayName`）：
 * - `nickname`（缺省/异常）：账号名 = 无备注时的回退，有备注时仍显示备注；
 * - `phone`：手机号**始终压过备注**（唯一例外）；
 * - `note`：与新默认等价，仅为兼容存量数据保留，弹窗里映射到「账号名」。
 */
export type DisplayField = "nickname" | "phone" | "note";

/**
 * 账号标记的语义色（R5-04）。与后端 `MARK_COLORS` 一一对应，顺序也保持一致。
 *
 * - `warning`：需要留意（如「即将限额」）；
 * - `danger`：明确不可用 / 已废弃（浅底 + 同色文字，不做实心 destructive）；
 * - `info`：中性提示；
 * - `success`：正向状态；
 * - `neutral`：纯备注性质。
 */
export type AccountMarkColor = "warning" | "danger" | "info" | "success" | "neutral";

/**
 * 账号自定义标记（R5-04）：单账号最多一条，重复保存即覆盖。
 *
 * 只保存在本机账号库（`accounts.json` 的同级字段 `mark`），随账号备份导出/导入，
 * 不同步官方；到期后卡片上不再显示图标，但**记录保留**，编辑时提示「已过期」可续期。
 */
export interface AccountMark {
  /** 标记文本（1–16 字，纯文本，不含换行）。 */
  text: string;
  color: AccountMarkColor;
  /** 创建时刻（绝对毫秒），由后端写入，客户端传值会被忽略。 */
  createdAt: number;
  /** 到期时刻（绝对毫秒）；`null` = 不自动过期（只能手动解除）。 */
  expiresAt: number | null;
}

/**
 * 写入用的标记载荷：`createdAt` 由后端生成，客户端不传（传了也会被忽略）。
 *
 * `expiresAt` 必须是 `null`（不自动过期）或**晚于当前时刻**的毫秒数，
 * 过去时间会被后端拒绝（「到期时间必须晚于当前时间」）。
 */
export type UpdateAccountMark = Pick<AccountMark, "text" | "color" | "expiresAt">;

/**
 * 「最后使用」来源端标签（issue #184）：账号最后一次被切到哪个客户端。
 *
 * 与后端 `LAST_USED_CLIENTS` 一一对应；后端遇到不认识的标签会下发 `null`，
 * 前端另外给未知字符串留了「其它客户端」兜底文案，所以这里保持宽松的 `string`。
 */
export type LastUsedClient =
  | "workbuddy"
  | "codebuddy-ide"
  | "codebuddy-cn-ide"
  | "vscode"
  | "jetbrains"
  | "cli"
  | "rotate";

/**
 * 凭据形态（R6-02）：只描述**类型**，永远不含凭据值。
 *
 * - `plain`：账号库里是明文 access / refresh token，本工具可直接使用；
 * - `envelope`：账号库里是 WorkBuddy 的加密信封，本工具读不到明文（可用本机客户端凭据读取）；
 * - `missing`：没有任何可用凭据（需要重新登录）。
 */
export type CredentialKind = "plain" | "envelope" | "missing";

export interface AccountMeta {
  id: string;
  uid: string | null;
  email: string | null;
  nickname: string | null;
  /** 官方手机号（实时读 profile_raw，仅国内版账号可能有）。 */
  phoneNumber?: string | null;
  /** 本地备注（用户自填，不来自官方数据）。 */
  note?: string | null;
  /** 本地显示字段偏好。 */
  displayField?: DisplayField | null;
  /**
   * 本地自定义标记（R5-04）：`null` / 缺省（旧账号库）= 无标记。
   * 后端下发的 `mark` 已做过类型校验，任何一项不合法都会整体折叠成 `null`。
   */
  mark?: AccountMark | null;
  enterpriseName: string | null;
  expiresAt: number | null;
  refreshExpiresAt: number | null;
  refreshedAt: number | null;
  createdAt: number | null;
  /**
   * 最近一次**真正检查**这个账号的时刻（epoch 毫秒，来自只读的续期审计聚合）。
   *
   * 用途：信封 / 已吊销这类账号既没有 `expiresAt`、`refreshedAt` 也从不推进，卡片上只剩
   * 「续期时间未知」这一句废话。有了它就能说「最近检查：N 小时前」——用户至少知道后台
   * 还在看这个账号，只是没得出可续期的结论。
   *
   * **可选**：旧后端、审计被 500 行环形裁掉、或该账号从未被检查过时都不下发。缺省不等于
   * 「刚检查过」，只等于「不知道」，卡片必须退回「续期时间未知」，不能编造时间。
   */
  lastCheckedAt?: number | null;
  needsRelogin: boolean;
  needsReloginReason: string | null;
  /**
   * `needsRelogin` 是「已确认吊销」还是「未确认」（Q24 收口）。
   *
   * 后端只在 `needs_relogin` 为真且原因是**确定性**那两种之一（服务端 12153 /
   * `invalid_grant` 的吊销前缀，或缺 refresh token 且确实没有明文 RT）时给 `true`。
   * 判据与刷新侧「停止自动重试」的那个闸门同源（core 的
   * `account::has_confirmed_revocation`），所以卡片说「已确认吊销」时，后台确实一次都不会
   * 再拿这张废票去重放。
   *
   * **可选**：旧后端与历史快照没有该字段，缺省按「未确认」处理 —— 卡片仍显示原来的
   * 「需重新登录」，行为与改造前完全一致。
   */
  needsReloginConfirmed?: boolean;
  /**
   * `needsReloginConfirmed` 为真时的细分原因（5.14.2 适配，可选）。
   *
   * 当前唯一取值 `session_revoked`：续期被 401/403 拒绝后，服务端
   * `/auth/sessions/status` 明确返回该会话已被移除（例如在官方「登录设备管理」里被清理
   * 或在其他端退出）。缺省/旧后端时继续显示「已确认吊销」的既有文案。
   */
  needsReloginKind?: string;
  /**
   * 本次刷新「被跳过」的机器可读标记（issue #202 / Q7）；只有真的跳过时才出现。
   *
   * 当前唯一取值 `credential_lock_busy`：抢不到 `locks/credentials.lock` 时 core 直接放弃，
   * **一个字都没写**（既不是成功，也不是账号失效）。只在「刷新令牌」入口的响应里下发，
   * 账号库与列表接口都不带这个字段，所以是可选字段。
   */
  refreshSkipped?: string;
  /**
   * 本次刷新**实际走了哪条路径**（Q8）：取值来自 core 的诊断词表。
   *
   * 只有「立即续期」的响应会带它（列表 / 账号库都没有），所以是可选字段。前端必须靠它
   * 区分「真刷新」与「一条请求都没发、也没推进任何时间戳」的两支：
   *
   * - `refreshed`：真的打接口并写回（成功与否看 `needsRelogin` / `refreshFailureReason`）；
   * - `kept_plaintext` / `skipped_encrypted`：账号由官方客户端续期，本次**没发请求、
   *   没改账号库**（→ 提示「无需手动刷新」，绝不能报成功）；
   * - `persist_failed`：拿到新凭据但账号库写不进去（→ 不能说成功）；
   * - `skipped_live_unreadable` / `skipped_credential_lock`：本次没刷新；
   * - `adopted`：采用了官方客户端刚写入的凭据，没发请求。
   */
  refreshOutcome?: string;
  /**
   * 凭据形态（R6-02）：见 `CredentialKind`。**可选**——旧后端与历史快照都没有该字段，
   * 缺省（`undefined`）按「形态未知」处理，卡片行为与改造前完全一致（不报错、不空白）。
   *
   * 信封账号（`envelope`）不再显示「需重新登录」：它没坏，只是本工具读不到明文。
   */
  credentialKind?: CredentialKind;
  /**
   * 上面那次跳过的用户可读原因，可直接展示给用户（已包含「未写入任何凭据」的说明）。
   * 与 `refreshSkipped` 成对出现；未跳过时两者都缺省。
   */
  refreshSkippedReason?: string;
  /** 账号所属档位；缺省（旧后端/历史账号）按国内版处理。 */
  variant?: WbVariant;
  /**
   * 最近一次续期/写回**没有成功**的原因（R13 T1.4，后端字段 `refresh_failed_reason`）。
   *
   * 三种来源：接口暂时失败（断网 / 5xx / 429）、续期成功但账号库写不进去（磁盘满、
   * 权限、杀软占用）、抢不到凭据写入锁被跳过。文案由后端给全，前端只展示不拼接。
   *
   * **可选且「键缺省 = 一切正常」**：后端只在有值时下发该键（不是 `null`），旧后端与
   * 历史快照都读不到它，卡片行为与改造前完全一致。
   */
  refreshFailureReason?: string;
  /**
   * 企业版账号（有 enterpriseId，或 type 为 ultimate/exclusive）；
   * 缺省（旧后端/历史账号）按非企业处理。
   */
  isEnterprise?: boolean;
  /**
   * 本机最后一次把该账号切到某个客户端的时刻（绝对毫秒，issue #184）。
   *
   * 只在切换**已生效之后**由后端写入；缺省 / `null`（旧账号库、从未切过）= 卡片不显示
   * 「最近切换」徽标，排序时恒排最后。属于本地字段，官方资料重采不会覆盖它。
   */
  lastUsedAt?: number | null;
  /**
   * 上面那次切换的来源端标签；`null` = 记录里没有可识别的来源端。
   *
   * 后端只接受 `LastUsedClient` 里的取值，未知取值折叠成 `null`。
   */
  lastUsedClient?: LastUsedClient | null;
}

export interface AppStatus {
  running: boolean;
  authFile: string;
  current: {
    uid: string | null;
    nickname: string | null;
    email: string | null;
  } | null;
  /**
   * 上次成功解析到的应用路径；**只读缓存**（issue #73 / T14）。
   *
   * 状态接口不再为了回答这个问题去跑探测链（起 PowerShell 查注册表、扫各盘符），
   * 所以这里可能是空串——「装没装」请看 [`AppStatus.installed`]。
   * 给「打开客户端」用的真实路径仍由后端在打开时解析。
   */
  appPath: string;
  /**
   * 这台机器上是否装了本档位的 WorkBuddy（后端一次 `stat` 得出，毫秒级）。
   *
   * 判据 = 缓存/手动路径存在，或默认安装路径存在。旧后端不返回该字段，
   * 前端按 `undefined` 处理并回退到 `appPath` 是否为空（见 `tool-status.tsx`）。
   */
  installed?: boolean;
  version: string;
  /** 上述字段所属档位；缺省按国内版处理。 */
  variant?: WbVariant;
}

export interface OAuthStartResult {
  loginId: string;
  verificationUri: string;
  expiresIn: number;
}

export interface OAuthPollResult {
  done: boolean;
  result?: AccountMeta;
  error?: string;
}

/** 导出文件中的完整账号记录（含 token，仅导出命令返回；字段与账号库原始记录一致）。 */
export interface AccountRecord {
  id?: string;
  uid?: string | null;
  nickname?: string | null;
  email?: string | null;
  access_token?: string | null;
  refresh_token?: string | null;
  token_type?: string | null;
  domain?: string | null;
  expiresAt?: number | null;
  refreshExpiresAt?: number | null;
  auth_raw?: unknown;
  profile_raw?: unknown;
  createdAt?: number | null;
  [key: string]: unknown;
}

/** 导入文件账号的脱敏预览（不含 token）。 */
export interface ImportPreviewAccount {
  index: number;
  uid: string | null;
  nickname: string | null;
  email: string | null;
  hasToken: boolean;
  /** access_token 为 WorkBuddy 加密信封：可导入，但仅切换可用（签到/积分不可用）。 */
  encrypted: boolean;
  /**
   * access_token 为第三方号池的加密密文（`enc:v1:` 前缀）：本机解不开，导入会整体跳过。
   *
   * 老后端没有该字段：缺省按「不是第三方密文」处理。
   */
  foreignEncrypted?: boolean;
}

/**
 * 单个账号的导入探活结论（Q25）。
 *
 * - `valid`：只读接口返回 200，凭据可用；
 * - `invalid`：返回 401，凭据已被消耗/吊销，**需要重新登录**；
 * - `unknown`：403 / 其它状态码 / 网络失败 / 超时 / 未探活（信封凭据）——**不等于失效**。
 */
export type ImportProbeStatus = "valid" | "invalid" | "unknown";

/** 导入结果里的逐账号探活条目（脱敏：不含 token）。 */
export interface ImportProbeResult {
  /** 文件内索引，与预览里的 `index` 同源。 */
  index: number;
  /** 账号 id（备份自带时才有）。 */
  accountId: string | null;
  uid: string | null;
  nickname: string | null;
  email: string | null;
  status: ImportProbeStatus;
  /** 传输层状态码；未发出请求或网络失败时为 null。 */
  httpStatus: number | null;
  /** 可读原因（`unknown` 时必填，说明为什么不判定）。 */
  reason: string | null;
}

/** 导入结果计数。 */
export interface ImportResult {
  ok: boolean;
  imported: number;
  skipped: number;
  overwritten: number;
  /**
   * 逐账号探活结论（Q25；T23 起加密导入也带）。
   *
   * **可选**：跳过探活或旧后端都不会带这个字段，缺失时按「未探活」处理，
   * 不要当成「全部有效」。探活结论只做提示，不影响 `imported` / `skipped`。
   * 两个导入入口（`importAccounts` / `importAccountsEncrypted`）形状与口径完全一致。
   */
  probes?: ImportProbeResult[];
}

/**
 * 加密导出（issue #186）的结果。
 *
 * `path` 是实际写入的文件路径（保存对话框选的那一个），`count` 是写进文件的账号数。
 * 口令一概不回传：后端只报"写到了哪里、写了几个"。
 */
export interface EncryptedExportResult {
  ok: boolean;
  path: string;
  count: number;
}

/**
 * 启用中的「自动化」定时任务摘要（切号提示用）。
 *
 * 任务按 `owner_user_id` 绑账号：切号后原账号的任务不再执行，客户端界面却不给任何提示，
 * 因此切号弹窗要用 `count` 主动提醒；`names` 最多 5 条，超出由前端显示「等 N 个」。
 */
/** 一条定时任务的勾选项（`status`：`ACTIVE` 启用 / `PAUSED` 已暂停）。 */
export interface AutomationTaskItem {
  id: string;
  name: string;
  status: string;
}

export interface AutomationTasksSummary {
  count: number;
  names: string[];
  /** 同步开关（默认关闭）：开启后切号会把简单任务复制到目标账号并暂停源任务。 */
  enabled: boolean;
  /** 当前账号名下未删除的 ACTIVE/PAUSED 任务（切号弹窗勾选用）；旧后端可能不下发。 */
  tasks?: AutomationTaskItem[];
}

/** 切号时自动化任务的同步报告；未开启同步或未重启时不出现在结果里。 */
export interface AutomationSyncReport {
  ok: boolean;
  backup?: string;
  copied: { id: string; name: string; resumed?: boolean }[];
  /** #115：仅在确认覆盖同名启用任务时出现。 */
  updated?: { id: string; name: string }[];
  paused: { id: string; name: string }[];
  skipped: { name: string; reason: string }[];
  error?: string;
}

export interface SwitchResult {
  ok: boolean;
  account: string;
  /** 目标账号自身档位；缺省按国内版处理。 */
  variant?: WbVariant;
  backup: string | null;
  sessionCopy?: SessionCopyReport;
  /** 本次的会话同步报告（未勾选同步时不返回）；含跳过与失败原因，不只是成功数。 */
  sessionSync?: SessionSyncReport;
  /**
   * 认领后补齐归档的回执（issue #61 方案 2）：只在确认页勾选了「本次补齐归档」时出现。
   *
   * 只覆盖**本次新认领**的会话对（复制时把目标账号里内容相同的既有会话认领进组的那批）；
   * 原本已关联的组不在此列——它们有自己的归档状态，切号顺手改掉是越权。
   */
  sessionArchive?: SessionArchiveReport;
  sessionRecovery?: SessionRecoveryReport;
  /** 自动化定时任务的同步报告（开关关闭或未勾选重启时不返回）。 */
  automationSync?: AutomationSyncReport;
}
