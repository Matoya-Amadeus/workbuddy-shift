//! 凭据所有权与代次闸门（CONTRACT-V2-FROZEN 第 1/2/3/4 节的 core 唯一实现）。
//!
//! 本模块集中四件事：
//!
//! 1. **本机设备角色** @@renewal-role.json@@（primary / readonly）。readonly 时一切 trigger
//!    的 refresh token 请求零，且禁止 switch / handoff 等把凭据写向客户端的动作。
//! 2. **每账号所有权 + 代次** @@credential-owner.json@@：本机私有，永不进导出 / 备份 /
//!    设置包。owner 状态的迁移语义见 CONTRACT-V2-FROZEN 第 3 节。
//! 3. **刷新闸门** [@@gate_rt_request@@]：所有产生 POST /auth/token/refresh 的路径在构造
//!    请求之前都必须调用它。Manual 与自动完全同规则，没有任何放行特例。
//! 4. **崩溃窗口取证** @@refresh-inflight.json@@（发 HTTP 前落盘）与
//!    @@refresh-gate-events.jsonl@@（500 行环形，每入口 allowed/blocked 的验收证据）。
//!
//! 持久化细节见 @@store.rs@@；判定 / 迁移 / 宿主读模型见 @@gate.rs@@。
//!
//! # 边界（必须写进报告）
//!
//! 本机文件无法阻止：官方客户端、另一台离线机器、旧版 Shift、用户复制出去的 export、
//! 上游管理员撤销。本模块承诺的是「本构建在可观察路径上 fail closed 并给出 OAuth 恢复步骤」。

mod gate;
pub(crate) mod handoff;
mod store;
#[cfg(test)]
mod tests;

pub use gate::{
    adopt_from_client, adopt_live_credentials, begin_inflight_attempt, check_rt_request_readonly,
    claim_back_for_switch, claim_back_ownership, claim_shift_handoff, clear_inflight_attempt,
    commit_refresh_success, credential_fingerprint_of, desktop_switch_plan,
    desktop_switch_precheck, finish_inflight_attempt, forget_account, gate_block_user_message,
    gate_rt_request, ide_switch_plan, load_renewal_role_with_defaults, note_handoff_snapshot,
    note_ide_relogin_synced, note_import, note_import_local, note_live_rotated, note_oauth_relogin,
    note_oauth_relogin_replacing, note_shift_family_transferred, note_switch_intent,
    note_switch_outcome, owner_holder_lookup, owner_state_lookup, record_refresh_response_unknown,
    record_refresh_revoked, renewal_ownership_snapshot, save_renewal_role, shift_slot_active,
    shift_slot_lookup, shift_slot_lookup_in, slot_lookup, slot_lookup_in, switch_precondition,
    switch_precondition_with_handoff, ClientSwitchPath, OwnerLookup, RtBlock, RtGateDecision,
    SlotLookup,
};
pub use store::{
    account_key, account_row, inflight_marker_count, read_inflight_marker, read_owner_file,
    read_renewal_role, resolve_account, rt_jti_prefix, update_owner_file, write_renewal_role,
    AccountSlots, BeginInflightError, GateEvent, InflightMarker, InflightMarkerState, LegacyMirror,
    OwnerFileState, OwnerHolder, OwnerRecord, OwnerState, RenewalRole, RoleSnapshot, SlotRecord,
    SlotState, CREDENTIAL_OWNER_FILE_NAME, REFRESH_GATE_EVENTS_FILE_NAME,
    REFRESH_GATE_EVENTS_MAX_LINES, RENEWAL_ROLE_FILE_NAME,
};

#[cfg(test)]
pub(crate) use gate::{seed_owner_shift_for_test, seed_owner_state_for_test};
