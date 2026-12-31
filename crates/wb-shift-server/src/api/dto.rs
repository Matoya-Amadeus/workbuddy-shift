//! HTTP 请求体 DTO：把 WebUI 的 JSON 形状变成明确类型。
//!
//! 为什么需要：`Json<Value>` + `body.get("x").and_then(Value::as_bool).unwrap_or(true)`
//! 会把**类型错误**静默降级成默认值（`restart: "false"` 会被当成 `true` 并真的重启客户端）。
//! DTO 让这类请求在边界就得到 400，而不是带着错误参数继续执行写操作。
//!
//! 规则（见 `AGENTS.md` 与 `docs/ARCHITECTURE.md` 的“API 双通道”）：
//!
//! - 字段名必须与 Tauri command 参数（JS 侧 camelCase）逐字一致，
//!   `node scripts/check-api-contract.mjs` 在 CI 里比对两侧参数名；
//! - 缺省值必须与改造前一致（多为空串 / false / 空数组），保持旧前端与旧脚本可用；
//! - **嵌套的业务结构**（`syncSelections`、`targets`）继续交给 wb-shift-core 校验：
//!   桌面端走的是同一份校验函数，边界这里再写一遍只会产生两套错误文案；
//! - 未迁移的 handler 在 `scripts/api-contract-baseline.json` 登记理由；新增 handler
//!   必须用 DTO，或先登记再迁移。

use serde::{Deserialize, Deserializer};
use serde_json::Value;

// ---------------------------------------------------------------------------
// 账号 / 切换
// ---------------------------------------------------------------------------

/// `POST /api/switch`。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SwitchRequest {
    pub(crate) account_id: String,
    pub(crate) restart: bool,
    pub(crate) share_sessions: bool,
    pub(crate) copy_session_ids: Vec<String>,
    /// `[{groupId, previewToken, mode}]`，具体形状由 `session::parse_sync_selections` 校验。
    pub(crate) sync_selections: Option<Value>,
    /// 认领后补齐归档（issue #61 方案 2）：缺省 / `null` / `false` 都保持原语义。
    ///
    /// 与 Tauri command 的 `archiveClaimed` 同名同义（`check-api-contract` 逐字校验）。
    pub(crate) archive_claimed: Option<bool>,
    /// 大文件预检确认（ISS-04）：≥1GB 未确认时后端回 `needsConfirm`，用户在确认框勾选后
    /// 随重试请求传 `true`。缺省 `false` = 保持旧行为（未确认的大项照旧拒绝）。
    ///
    /// 与 Tauri command 的 `confirmLargeSessions` 同名同义；core 入口与 `CopyOptions` 透传同一口径。
    #[serde(default)]
    pub(crate) confirm_large_sessions: bool,
    /// 切号弹窗勾选的定时任务 id（ISS-05）：缺省 `None` = 旧行为（同步全部启用任务），
    /// 空数组 = 本次不同步任何定时任务。
    #[serde(default)]
    pub(crate) automation_task_ids: Option<Vec<String>>,
    /// #115：是否同时更新目标账号的同名启用定时任务（缺省 `None`/`false` = 旧行为：跳过）。
    #[serde(default)]
    pub(crate) automation_overwrite_enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkBuddyProjectPreviewRequest {
    pub(crate) request: wb_shift_core::modules::workbuddy_projects::PreviewRequest,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkBuddyProjectApplyRequest {
    pub(crate) request: wb_shift_core::modules::workbuddy_projects::ApplyRequest,
    pub(crate) switch_target_account_id: Option<String>,
}

impl Default for SwitchRequest {
    fn default() -> Self {
        Self {
            account_id: String::new(),
            // 与改造前一致：未显式关闭时切换完成后重启客户端。
            restart: true,
            share_sessions: false,
            copy_session_ids: Vec::new(),
            sync_selections: None,
            // 缺省即关闭：不替用户归档，也不会因此改动目标账号的会话状态。
            archive_claimed: None,
            // 缺省不确认：大文件必须先在确认框勾选继续，不能作为默认行为。
            confirm_large_sessions: false,
            automation_task_ids: None,
            automation_overwrite_enabled: None,
        }
    }
}

/// `POST /api/automation/sync-enabled`（ISS-05）：定时任务同步开关。
///
/// 字段与 Tauri 命令 `automation_sync_set_enabled(enabled: bool)` 逐字一致；
/// 缺省 `false` = 默认关闭（与 core 的 `is_enabled` 缺省值同口径）。
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct AutomationSyncSetEnabledRequest {
    pub(crate) enabled: bool,
}

/// 只带档位的请求体（`import-local`），body 可缺省。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct VariantRequest {
    pub(crate) variant: Option<String>,
}

/// `POST /api/oauth/start`（body 可缺省）。
///
/// 为什么单独一个 DTO 而不是复用 [`VariantRequest`]：`reloginAccountId`（R13 T1.4）只对
/// 登录有意义，`import-local` 收到它没有语义。`check-api-contract.mjs` 要求 DTO 字段与
/// Tauri 命令参数**逐字一致**，共用 DTO 会逼着 `import_local` 也接受这个参数。
///
/// 两个字段都是可选：缺省 = 首次添加账号，行为与改造前逐字一致。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct OAuthStartRequest {
    pub(crate) variant: Option<String>,
    /// 原位重登的目标账号 id；缺省 = 首次添加。
    pub(crate) relogin_account_id: Option<String>,
}

/// `POST /api/delete`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct DeleteAccountRequest {
    pub(crate) account_id: String,
}

/// 展示字段补丁：`note` 的三态语义（缺省 = 不改、null = 清空、字符串 = 设置）。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct DisplayPatch {
    /// `Option<Option<String>>` 的默认 serde 语义会把 `null` 也解析成 `None`（说不清
    /// 「没传」还是「传了 null」），这里用自定义反序列化保留三态。
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub(crate) note: Option<Option<String>>,
    pub(crate) display_field: Option<String>,
}

/// 区分「字段缺省」（`None`）与「显式 null」（`Some(None)`）。
fn deserialize_nullable<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

impl DisplayPatch {
    /// 还原成 core 期望的 patch 对象（只包含请求里出现的键）。
    pub(crate) fn to_value(&self) -> Value {
        let mut patch = serde_json::Map::new();
        if let Some(note) = &self.note {
            patch.insert(
                "note".to_string(),
                note.clone().map(Value::String).unwrap_or(Value::Null),
            );
        }
        if let Some(field) = &self.display_field {
            patch.insert("displayField".to_string(), Value::String(field.clone()));
        }
        Value::Object(patch)
    }
}

/// `POST /api/update-account-display`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct UpdateAccountDisplayRequest {
    pub(crate) account_id: String,
    pub(crate) patch: DisplayPatch,
}

/// `POST /api/oauth/status`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct OAuthStatusRequest {
    pub(crate) login_id: String,
}

// ---------------------------------------------------------------------------
// 导入 / 导出
// ---------------------------------------------------------------------------

/// `POST /api/export-accounts`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ExportAccountsRequest {
    pub(crate) account_ids: Vec<String>,
}

/// `POST /api/export-accounts-to-path`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ExportAccountsToPathRequest {
    pub(crate) account_ids: Vec<String>,
    pub(crate) path: String,
}

/// `POST /api/import/preview`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ImportFileRequest {
    pub(crate) file_text: String,
}

/// `POST /api/import`。
///
/// `skip_probe`（camelCase `skipProbe`，Q25 新增，**可选**）：跳过导入前的只读探活。
/// 缺失 / `false` = 探活（默认）；`true` = 离线导入，行为与改造前逐字一致。
/// 字段名必须与 Tauri command `import_accounts` 的参数逐字对应
/// （`scripts/check-api-contract.mjs` 会拦两侧漂移）。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ImportAccountsRequest {
    pub(crate) file_text: String,
    pub(crate) indexes: Vec<usize>,
    pub(crate) skip_probe: Option<bool>,
}

/// `POST /api/accounts/export-encrypted`。
///
/// **刻意不写 `default`**：`path` 与 `password` 都是必填参数。缺字段必须在边界得到 400，
/// 不能静默降级成空串——空口令会被 core 的 8 位下限拒绝，但那已经是"请求形状错误"
/// 被伪装成"用户输入错误"，排查时看不出是谁的问题。
///
/// 口令原样透传给 core：这里不 trim、不记日志、不进错误文案（见 `encrypted.rs` 文件头）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ExportAccountsEncryptedRequest {
    pub(crate) path: String,
    pub(crate) password: String,
}

/// `POST /api/accounts/import-encrypted`。
///
/// 字段与 [`ExportAccountsEncryptedRequest`] 同形（`path` 是待导入的信封文件），
/// 必填理由同上。
///
/// `skip_probe`（camelCase `skipProbe`，T23 新增，**可选**）：跳过导入前的只读探活。
/// 缺失 / `false` = 探活（默认，与 `POST /api/import` 同口径）；`true` = 离线导入，
/// 行为与改造前逐字一致。字段名必须与 Tauri command `import_accounts_encrypted` 的
/// 参数逐字对应（`scripts/check-api-contract.mjs` 会拦两侧漂移）。
/// 单写 `#[serde(default)]` 而不是给整个结构体加 `default`：`path` / `password`
/// 必须保持必填，缺字段仍要在边界得到 400。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ImportAccountsEncryptedRequest {
    pub(crate) path: String,
    pub(crate) password: String,
    #[serde(default)]
    pub(crate) skip_probe: Option<bool>,
}

// ---------------------------------------------------------------------------
// 会话复制 / 同步
// ---------------------------------------------------------------------------

/// `POST /api/sessions/copy`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct CopySessionsRequest {
    pub(crate) target_account_id: String,
    pub(crate) session_ids: Vec<String>,
    /// 显式忽略会话账本（用量 + 中断记录）：只由「仍然复制」按钮传 true。
    pub(crate) ignore_aux_data: bool,
    /// 同时把源账号的工作记忆（`MEMORY.md`）追加到目标账号（issue #209），缺省 false。
    pub(crate) copy_memory: bool,
    /// 显式允许跳过拦路的中间坏行（issue #45）：只由二次确认框的「跳过并继续」传 true。
    ///
    /// 缺省 false = fail-closed：坏行照旧拒绝，客户端不会在用户不知情时丢记录。
    pub(crate) drop_damaged_lines: bool,
    /// 用户**显式勾选**的迁移项（issue #59）：命中的会话改归属、保留原 id。
    ///
    /// 缺省为空 = 全部按复制处理（与改造前逐字一致）。
    pub(crate) migrate_session_ids: Vec<String>,
    /// 大文件预检确认（ISS-04）：语义见 [`SwitchRequest::confirm_large_sessions`]。
    #[serde(default)]
    pub(crate) confirm_large_sessions: bool,
}

/// `POST /api/sessions/copy-cross`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct CopySessionsCrossRequest {
    pub(crate) source_account_id: String,
    pub(crate) target_account_id: String,
    pub(crate) session_ids: Vec<String>,
    /// 显式忽略会话账本（用量 + 中断记录）：只由「仍然复制」按钮传 true。
    pub(crate) ignore_aux_data: bool,
    /// 同时把源账号的工作记忆（`MEMORY.md`）追加到目标账号（issue #209），缺省 false。
    pub(crate) copy_memory: bool,
    /// 显式允许跳过拦路的中间坏行（issue #45）：只由二次确认框的「跳过并继续」传 true。
    pub(crate) drop_damaged_lines: bool,
    /// 用户**显式勾选**的迁移项（issue #59）：命中的会话改归属、保留原 id。
    ///
    /// 缺省为空 = 全部按复制处理（与改造前逐字一致）。
    pub(crate) migrate_session_ids: Vec<String>,
    /// 大文件预检确认（ISS-04）：语义见 [`SwitchRequest::confirm_large_sessions`]。
    #[serde(default)]
    pub(crate) confirm_large_sessions: bool,
}

/// `POST /api/sessions/copy-preview`。
///
/// `source_account_id` 缺省表示来源是当前登录账号（同档）；显式给出时按跨档入口处理。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct PreviewSessionCopyRequest {
    pub(crate) source_account_id: Option<String>,
    pub(crate) target_account_id: String,
    pub(crate) session_ids: Vec<String>,
}

/// `POST /api/session-links/preview`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SessionLinksPreviewRequest {
    pub(crate) target_account_id: String,
    pub(crate) variant: Option<String>,
}

/// `POST /api/session-links/preview-cross`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SessionLinksPreviewCrossRequest {
    pub(crate) source_account_id: String,
    pub(crate) target_account_id: String,
}

/// `POST /api/session-sync/cross`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SessionSyncCrossRequest {
    pub(crate) source_account_id: String,
    pub(crate) target_account_id: String,
    /// 形状由 `session::parse_sync_selections` 校验（与桌面端同一份实现）。
    pub(crate) sync_selections: Option<Value>,
    /// 大文件预检确认（ISS-04）：语义见 [`SwitchRequest::confirm_large_sessions`]。
    #[serde(default)]
    pub(crate) confirm_large_sessions: bool,
}

// ---------------------------------------------------------------------------
// 会话组（client / variantScope 是共同前缀）
// ---------------------------------------------------------------------------

/// `POST /api/session-groups/list`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SessionGroupListRequest {
    pub(crate) client: String,
    pub(crate) variant_scope: Option<String>,
}

/// `POST /api/session-groups/delete-batch`。
///
/// 一次请求删除多个关联组（issue #54：50 多个组逐个删，每次都要重写整份关联主表）。
/// `groupIds` 里未知 / 已被别处删掉 / 属于别的客户端的 id **不报错**，如实回报在 `notFound` 里
/// —— 否则其中一个在别处被删掉就会让整批失败。与 Tauri command `delete_session_groups`
/// 的参数逐字一致。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SessionGroupBatchDeleteRequest {
    pub(crate) client: String,
    pub(crate) variant_scope: Option<String>,
    pub(crate) group_ids: Vec<String>,
}

/// `POST /api/session-groups/detail`、`.../delete`（单组操作）。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SessionGroupRequest {
    pub(crate) client: String,
    pub(crate) variant_scope: Option<String>,
    pub(crate) group_id: String,
}

/// `POST /api/session-groups/divergence-diff`（issue #75 / T07）。
///
/// **只读**：返回某成员相对共同旧版多出的记录（`[{speaker,text}]`，最多 20 条 / 每条 500 字，
/// 超出截断并标 `truncated`）。只解析参数、不写盘、不发网络请求。字段与 Tauri command
/// `get_group_divergence_diff` 的参数逐字一致（`client` / `variantScope` / `groupId` / `memberId`）。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SessionGroupMemberRequest {
    pub(crate) client: String,
    pub(crate) variant_scope: Option<String>,
    pub(crate) group_id: String,
    pub(crate) member_id: String,
}

/// `POST /api/session-groups/sync-safe`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SessionGroupSyncSafeRequest {
    pub(crate) client: String,
    pub(crate) variant_scope: Option<String>,
    pub(crate) group_id: String,
    pub(crate) restart: bool,
    /// 大文件预检确认（ISS-04）：语义见 [`SwitchRequest::confirm_large_sessions`]。
    #[serde(default)]
    pub(crate) confirm_large_sessions: bool,
}

/// `POST /api/session-groups/sync-safe-all`。
///
/// 跨组安全批量同步：`groupIds` 由前端从列表载荷筛出（`summaryStatus == "behind"`），
/// 后端逐组重算安全来源并复核；分歧组整组跳过（原因在报告的 `skippedGroups` 里）。
/// 与 Tauri command `sync_all_session_groups_safe` 的参数逐字一致（`restart` 缺省 false）。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SessionGroupSyncAllSafeRequest {
    pub(crate) client: String,
    pub(crate) variant_scope: Option<String>,
    pub(crate) group_ids: Vec<String>,
    pub(crate) restart: bool,
    /// 大文件预检确认（ISS-04）：语义见 [`SwitchRequest::confirm_large_sessions`]。
    #[serde(default)]
    pub(crate) confirm_large_sessions: bool,
}

/// `POST /api/session-groups/preview`。
///
/// 预览不接受写入参数（previewToken / mode / restart），与 Tauri command 同形；
/// 不要为了复用 sync 的 DTO 把写入字段塞进来，否则契约检查会把它们当成可下发参数。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SessionGroupPairPreviewRequest {
    pub(crate) client: String,
    pub(crate) variant_scope: Option<String>,
    pub(crate) group_id: String,
    pub(crate) source_member_id: String,
    pub(crate) target_member_id: String,
}

/// `POST /api/session-groups/sync`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SessionGroupPairSyncRequest {
    pub(crate) client: String,
    pub(crate) variant_scope: Option<String>,
    pub(crate) group_id: String,
    pub(crate) source_member_id: String,
    pub(crate) target_member_id: String,
    pub(crate) preview_token: String,
    pub(crate) mode: String,
    pub(crate) restart: bool,
    /// 大文件预检确认（ISS-04）：语义见 [`SwitchRequest::confirm_large_sessions`]。
    #[serde(default)]
    pub(crate) confirm_large_sessions: bool,
}

/// `POST /api/session-groups/unify`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SessionGroupUnifyRequest {
    pub(crate) client: String,
    pub(crate) variant_scope: Option<String>,
    pub(crate) group_id: String,
    pub(crate) source_member_id: String,
    /// 形状由 `session_groups::sync_unify_batch` 校验（错误文案在 core）。
    pub(crate) targets: Vec<Value>,
    pub(crate) restart: bool,
    /// 大文件预检确认（ISS-04）：语义见 [`SwitchRequest::confirm_large_sessions`]。
    #[serde(default)]
    pub(crate) confirm_large_sessions: bool,
}

/// `POST /api/session-groups/add`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SessionGroupAddMemberRequest {
    pub(crate) client: String,
    pub(crate) variant_scope: Option<String>,
    pub(crate) group_id: String,
    pub(crate) source_member_id: String,
    pub(crate) target_account_id: String,
    pub(crate) restart: bool,
}

/// `POST /api/session-groups/unlink`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SessionGroupUnlinkRequest {
    pub(crate) client: String,
    pub(crate) variant_scope: Option<String>,
    pub(crate) group_id: String,
    pub(crate) member_id: String,
}

/// `POST /api/session-groups/prune-dead`。
///
/// **刻意不写 `default`**：`dryRun` 是破坏性操作的显式开关，缺字段必须被拒成 400，
/// 不能静默降级成 `false`（那会让一个漏传参数的脚本直接删掉用户全部失效关联组）。
/// 与 Tauri command 的 `dry_run: bool`（必填）保持同一语义：桌面端漏传是调用错误，
/// WebUI 漏传同样是 400。`Option` 字段（`variantScope`）本身仍可缺省。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionGroupPruneRequest {
    pub(crate) client: String,
    pub(crate) variant_scope: Option<String>,
    pub(crate) dry_run: bool,
}

/// `POST /api/session-links/repair`。
///
/// 只清理失效的配对基线，不动任何会话内容；没有可修条目时不写盘。
/// 与 Tauri command `repair_session_links` 的参数逐字一致（`client` + `variantScope`）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionLinkRepairRequest {
    pub(crate) client: String,
    pub(crate) variant_scope: Option<String>,
}

/// `POST /api/session-groups/clear-disk-cache`（D5）。
///
/// 清空列表磁盘缓存不需要参数；仍保留一个空 DTO，避免退化成 `Json<Value>` 的弱类型边界。
/// 与 Tauri command `clear_session_group_cache`（无参数）逐字一致。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionGroupClearCacheRequest {}

/// `POST /api/session-links/legacy-import/preview` 与 `.../dismiss`。
///
/// 与 Tauri command `legacy_link_import_preview` / `legacy_link_import_dismiss` 的参数
/// 逐字一致（只有一个 `client`）：本轮只导 WorkBuddy，其它客户端由 core 明确拒绝。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LegacyLinkImportScopeRequest {
    pub(crate) client: String,
}

/// `POST /api/session-links/legacy-import/apply`。
///
/// `importUnrecoverable` 决定是否连「历史进度不可恢复」的组一起导入（成员关系照旧保留）；
/// 与 Tauri command `legacy_link_import_apply` 的参数逐字一致。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LegacyLinkImportApplyRequest {
    pub(crate) client: String,
    pub(crate) import_unrecoverable: bool,
}

/// `POST /api/session-groups/copy-linked`。
///
/// 复制由显式来源 / 目标账号决定，WorkBuddy 与两个插件侧的档位取自账号本身；只有
/// CodeBuddy IDE 需要 `variantScope`（`cn` / `ai` 决定运行态判定与关联组的档位），
/// 缺省时 core 直接拒绝而不是替用户猜。桌面端 command 与这里字段逐字一致。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct CopyLinkedSessionsRequest {
    pub(crate) client: String,
    pub(crate) variant_scope: Option<String>,
    pub(crate) source_account_id: String,
    pub(crate) target_account_id: String,
    pub(crate) session_ids: Vec<String>,
    pub(crate) restart: bool,
}

/// `POST /api/vscode-ext/restart-precheck`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct VscodeRestartPrecheckRequest {
    pub(crate) target_account_ids: Vec<String>,
}

/// `POST /api/jetbrains/restart-precheck`。
///
/// 字段与 [`VscodeRestartPrecheckRequest`] 同形（前端共用一套判定）；JetBrains 侧的判定
/// 与目标账号无关（IDE 内存里只有一个账号，且多个产品共用同一份数据目录）。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct JetbrainsRestartPrecheckRequest {
    pub(crate) target_account_ids: Vec<String>,
}

/// `POST /api/clients/open` —— 打开 / 聚焦一个客户端（R9-10）。
///
/// 字段与 Tauri command `open_client(kind, variant)` 逐字一致：`kind` 由 core 的
/// `ClientKind::parse` 校验（非法值返回可读错误）；`variant` 只在 WorkBuddy / CodeBuddy IDE
/// 有意义，缺省按国内版处理。用明确 DTO 而不是 `Json<Value>`，因此不进入 api-contract baseline。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct OpenClientRequest {
    pub(crate) kind: String,
    pub(crate) variant: Option<String>,
}

/// `POST /api/clients/prepare-workbuddy-login` —— 为指定账号在 WorkBuddy 中原生登录准备
/// 登录页；字段与 Tauri command `prepare_workbuddy_login(account_id)` 逐字一致。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct PrepareWorkbuddyLoginRequest {
    pub(crate) account_id: String,
}

/// `POST /api/clients/prepare-codebuddy-ide-login` —— 为指定账号在 CodeBuddy IDE 中原生
/// 登录准备登录页；字段与 Tauri command `prepare_codebuddy_ide_login(account_id)` 逐字一致。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct PrepareCodebuddyIdeLoginRequest {
    pub(crate) account_id: String,
}

/// `POST /api/clients/prepare-vscode-ext-login` —— 为指定账号在 VS Code CodeBuddy 插件中
/// 原生登录准备登录页；字段与 Tauri command `prepare_vscode_ext_login(account_id)` 逐字一致。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct PrepareVscodeExtLoginRequest {
    pub(crate) account_id: String,
}

// ---------------------------------------------------------------------------
// 存储管理（T3）
// ---------------------------------------------------------------------------

/// `POST /api/storage/sessions`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct StorageSessionsRequest {
    pub(crate) variant: Option<String>,
}

/// `POST /api/storage/clean`。
///
/// `targets` 是嵌套业务结构（`category` / `session` / `redundant` 三种形状），由
/// `storage::clean` 统一校验；边界这里只保证它是数组并拒绝未知顶层字段。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub(crate) struct StorageCleanRequest {
    pub(crate) variant: Option<String>,
    /// 缺省 `true`：没有显式传 false 时只做计划，不做任何写入。
    pub(crate) dry_run: Option<bool>,
    pub(crate) targets: Value,
}

/// `POST /api/storage/trash/restore`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct StorageTrashRequest {
    pub(crate) id: String,
}

/// `POST /api/storage/trash/purge`（`id` 缺省 = 清空回收站）。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct StorageTrashPurgeRequest {
    pub(crate) id: Option<String>,
}

/// `POST /api/storage/reveal`。
///
/// `scope` 是第三轮第 5 条新增的可选字段（`storage` 缺省 / `cwd`），与 Tauri command
/// 的同名参数一一对应；缺省时行为与改造前一致。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct StorageRevealRequest {
    pub(crate) path: String,
    pub(crate) mode: Option<String>,
    pub(crate) scope: Option<String>,
}

/// `POST /api/storage/revalidate`（`targets` 是 `kind:id` 字符串数组）。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct StorageRevalidateRequest {
    pub(crate) variant: Option<String>,
    pub(crate) targets: Value,
}

// ---------------------------------------------------------------------------
// 设置跨账号同步（T5）
// ---------------------------------------------------------------------------

/// `POST /api/settings-sync/config`（缺省字段保持原值）。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SettingsSyncConfigRequest {
    pub(crate) enabled: Option<bool>,
    pub(crate) auto_on_switch: Option<bool>,
}

/// `POST /api/settings-sync/preview`。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SettingsSyncPreviewRequest {
    pub(crate) source_account_id: Option<String>,
}

/// `POST /api/settings-sync/apply`（`dryRun` 缺省 true）。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SettingsSyncApplyRequest {
    pub(crate) source_account_id: Option<String>,
    pub(crate) dry_run: Option<bool>,
}

/// `POST /api/settings-sync/restore`：uid 与备份时间戳都走 core 的白名单校验。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SettingsSyncRestoreRequest {
    pub(crate) uid: String,
    pub(crate) stamp: String,
}

/// `POST /api/refresh-official-usage`：无参数，占位 DTO 以满足「POST 必须有明确类型」。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct RefreshOfficialUsageRequest {}

/// `POST /api/keepalive/run`（Q19）：手动续期的**可选**作用范围。
///
/// 只有一个可选字段，缺省 = 全量账号库（改造前这个端点没有请求体，老客户端仍会
/// 不发字段直接调）。与 Tauri 命令 `run_keepalive_now` 的参数逐字一致
/// （`scripts/check-api-contract.mjs` 会比对）。**后台** `run_keepalive_cycle`
/// 不走这里，永远全量。
///
/// 响应**没有** DTO：与 Tauri 命令同源的 `Value` 原样透传，形状唯一由 core 决定
/// （Q7 的 `reason` / `runningSinceMs` / `runningForMs` / `lockError` 就是这样同时到达
/// 两个宿主的）。在这里另立一个结构体只会多一份会漂移的副本。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct KeepaliveRunRequest {
    /// `cn` / `ai`；缺省或空串 = 全部档位。非法值由 handler 变成 400。
    pub(crate) variant: Option<String>,
}

/// `POST /api/daily-activity/run`：无参数（账号由后端从账号库读取）。
///
/// 空结构而不是 `Json<Value>`：手动触发的语义就是「对账号库里的全部账号跑一轮」，
/// 没有可下发参数；前端传空对象即可。将来真要支持「只跑某几个账号」，在这里加字段
/// 就会被 `scripts/check-api-contract.mjs` 拿去和 Tauri `run_daily_activity` 的参数
/// 逐字比对，两侧不会悄悄漂移。`default` 保留「空请求体 = 空请求」的语义。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct DailyActivityRunRequest {}

/// `POST /api/save-text-file`（CSV 落盘；扩展名与体积在 core 校验）。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SaveTextFileRequest {
    pub(crate) path: String,
    pub(crate) content: String,
}

/// `POST /api/token-history/config`（R9-01「已删除会话的统计」开关）。
///
/// 字段名 `config` 与桌面端命令参数逐字一致（前端统一发 `{config: {...}}` 信封）；
/// 信封内层只有 `keepDeleted` 一个键，白名单与默认值属于 core
/// （`config::resolve_token_history_config`），宿主层不复制 schema。
/// 缺 `config` 直接 400：静默按默认值落盘会把用户的开关悄悄改回「开」。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct TokenHistoryConfigRequest {
    pub(crate) config: Option<Value>,
}

/// `POST /api/settings/import`：设置包（四份自动化配置的打包结果）。
///
/// 字段就是整份 JSON 对象，**不在这里拆成四个具名结构**：白名单校验（含未知键、
/// 半截对象、类型不符一律拒绝）只在 `wb_shift_core::modules::config::import_settings_bundle`
/// 里实现一份，桌面端走的是同一个函数。宿主层再写一套校验会产生两种错误文案，
/// 也会让「整体拒绝、零写入」的语义出现两条实现。
///
/// `default` 保留「缺字段 = 空值」：缺 `bundle` 时 core 会以「设置包必须是 JSON 对象」
/// 拒绝并整体不写盘，比在边界 422 更适合本场景（用户手改过的文件也是这条路径报错）。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ImportSettingsBundleRequest {
    pub(crate) bundle: Value,
}

/// `POST /api/session-writes/discard`。
///
/// 只传操作 id：档位由操作记录自身决定，宿主层不参与选择，避免「选错档位结束错记录」。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SessionWriteDiscardRequest {
    pub(crate) operation_id: String,
}

/// `POST /api/credential-config`（R6-06，R9-05 扩两个可选字段）。
///
/// 与 Tauri 命令参数同名（`config` / `probeNow` / `variant`）。**只**允许三个开关位
/// 进入边界：平台探测结论由闸门自己写，不接受外部提交，因此这里连字段都不留。
///
/// `probeNow`（R9-05「立即检测」）缺省 false：不给就只是保存，与改造前逐字一致。
/// `variant` 决定探测哪个客户端（`cn` / `ai`）；缺省国内版，非法值由 handler 变成 400
/// —— 这是**用户提交的参数**，不能像历史数据那样回落国内版去探测另一个客户端。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SaveCredentialConfigRequest {
    #[serde(default)]
    pub(crate) config: CredentialSwitches,
    #[serde(default)]
    pub(crate) probe_now: Option<bool>,
    #[serde(default)]
    pub(crate) variant: Option<String>,
}

/// 凭据开关位（全部可选：只提交改动的项，未提交的保持原值）。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct CredentialSwitches {
    pub(crate) decrypt_read_only: Option<bool>,
    pub(crate) decrypt_write: Option<bool>,
    pub(crate) first_prompt_shown: Option<bool>,
}

// ---------------------------------------------------------------------------
// 客户端安装位置（issue #74 / T12）
// ---------------------------------------------------------------------------

/// `POST /api/client-paths`（= Tauri `save_client_path`）。
///
/// 字段名与命令参数逐字一致（`slot` / `path` / `force`）。`force` 缺省 false：
/// 文件名不像该客户端程序时**先不写盘**、回 `needsConfirm`，用户确认后前端再带
/// `force: true` 重发——这样「误选了一个同名目录里的别的 exe」不会静默生效。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SaveClientPathRequest {
    pub(crate) slot: String,
    pub(crate) path: String,
    pub(crate) force: bool,
}

/// `POST /api/client-paths/reset`（= Tauri `reset_client_path`）。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ResetClientPathRequest {
    pub(crate) slot: String,
}

// ---------------------------------------------------------------------------
// 续期主机 / 只读副机与凭据所有权（T08/T09/T10，CONTRACT-V2-FROZEN 第 4 节）
// ---------------------------------------------------------------------------

/// `POST /api/renewal-policy`（= Tauri `save_renewal_policy`）。
///
/// **只有** `role` 一个白名单键：契约 1.1 规定保存只接受 role，其它键一律不进边界。
/// 与命令参数逐字一致（`scripts/check-api-contract.mjs` 会比对）。非法值由 core 拒绝。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SaveRenewalPolicyRequest {
    pub(crate) role: String,
}

/// `POST /api/renewal-ownership/claim`（= Tauri `claim_renewal_handoff`）。
///
/// 只传账号 id：所有者/代次判定与可验证性检查全部在 core 内完成，宿主层不参与选择。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ClaimRenewalHandoffRequest {
    pub(crate) account_id: String,
}

#[cfg(test)]
mod confirm_large_sessions_tests {
    use super::*;

    fn deserialize<T: serde::de::DeserializeOwned>(json: &str) -> T {
        serde_json::from_str(json).expect("DTO 反序列化失败")
    }

    /// 缺省 `confirmLargeSessions` 必须回落到 false（旧行为不变）。
    #[test]
    fn missing_field_defaults_to_false() {
        let switch: SwitchRequest = deserialize("{}");
        assert!(!switch.confirm_large_sessions);
        let copy: CopySessionsRequest = deserialize("{}");
        assert!(!copy.confirm_large_sessions);
        let cross: CopySessionsCrossRequest = deserialize("{}");
        assert!(!cross.confirm_large_sessions);
        let sync: SessionSyncCrossRequest = deserialize("{}");
        assert!(!sync.confirm_large_sessions);
        let pair: SessionGroupPairSyncRequest = deserialize("{}");
        assert!(!pair.confirm_large_sessions);
        let safe: SessionGroupSyncSafeRequest = deserialize("{}");
        assert!(!safe.confirm_large_sessions);
        let all: SessionGroupSyncAllSafeRequest = deserialize("{}");
        assert!(!all.confirm_large_sessions);
        let unify: SessionGroupUnifyRequest = deserialize(
            r#"{"client":"workbuddy","groupId":"g","sourceMemberId":"s","targets":[],"restart":false}"#,
        );
        assert!(!unify.confirm_large_sessions);
    }

    /// 显式 `confirmLargeSessions: true` 必须原样解析为 true。
    #[test]
    fn explicit_true_round_trips() {
        let switch: SwitchRequest = deserialize(r#"{"confirmLargeSessions": true}"#);
        assert!(switch.confirm_large_sessions);
        let copy: CopySessionsRequest = deserialize(r#"{"confirmLargeSessions": true}"#);
        assert!(copy.confirm_large_sessions);
        let cross: CopySessionsCrossRequest = deserialize(r#"{"confirmLargeSessions": true}"#);
        assert!(cross.confirm_large_sessions);
        let sync: SessionSyncCrossRequest = deserialize(r#"{"confirmLargeSessions": true}"#);
        assert!(sync.confirm_large_sessions);
        let pair: SessionGroupPairSyncRequest = deserialize(r#"{"confirmLargeSessions": true}"#);
        assert!(pair.confirm_large_sessions);
        let safe: SessionGroupSyncSafeRequest = deserialize(r#"{"confirmLargeSessions": true}"#);
        assert!(safe.confirm_large_sessions);
        let all: SessionGroupSyncAllSafeRequest = deserialize(r#"{"confirmLargeSessions": true}"#);
        assert!(all.confirm_large_sessions);
        let unify: SessionGroupUnifyRequest = deserialize(
            r#"{"client":"workbuddy","groupId":"g","sourceMemberId":"s","targets":[],"restart":false,"confirmLargeSessions":true}"#,
        );
        assert!(unify.confirm_large_sessions);
    }
}
