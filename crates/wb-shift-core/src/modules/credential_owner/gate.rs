//! 刷新所有权闸门：判定、owner 迁移、宿主读模型与安全交接。
//!
//! 判定顺序（CONTRACT-V2-FROZEN 第 2 节，fail closed；前几条既有早退仍在 refresh.rs）：
//!
//! 1. role == readonly => Block(ReadOnlyDevice)
//! 2. 残留 inflight => 按单次消费日志对账；不能对账 => Block(ResponseUnknown)
//! 3. owner 状态：revoked / response_unknown / handoff_pending / official_client /
//!    unknown / 缺失 => 对应 Block；shift 先比 refresh token 指纹（不一致
//!    GenerationMismatch），再执行既有 account_active_in_client 检查（命中则**持久化**
//!    owner=official_client 后 Block(OfficialClientActive)），全部通过才 Allow。
//! 4. Manual 没有任何特殊分支：闸门对 Manual 与自动触发逐字同规则。
//!
//! # 副作用边界
//!
//! Block 分支：0 HTTP、0 账号库写入、0 新的 needs_relogin 标记；只允许写 owner 状态迁移
//! 证据与 refresh-gate-events.jsonl。Allow 本身除事件外无副作用。

use serde_json::{json, Value};
use std::io;

use super::store::{
    self, AccountSlots, BeginInflightError, InflightMarkerState, OwnerFileState, OwnerHolder,
    OwnerRecord, OwnerState, RenewalRole, RoleSnapshot, SlotRecord, SlotState,
};
use crate::modules::config::now_ms;
use crate::modules::refresh_audit::RefreshTrigger;

/// 闸门放行 = 本次允许发一次 refresh token 请求；generation 是当前已持久化的代次，
/// 成功写回后 commit_refresh_success 以它 +1 推进。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtGateDecision {
    Allow { generation: u64 },
    Block(RtBlock),
}

/// 闸门阻断原因（受控枚举；同时是 gate-events / 宿主响应的机器码来源）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtBlock {
    ReadOnlyDevice,
    OfficialClientOwned,
    OfficialClientActive,
    HandoffPending,
    OwnerUnknown,
    ResponseUnknown,
    Revoked,
    OwnerStateUnavailable,
    GenerationMismatch,
    InflightWriteFailed,
    MigrationRequired,
    /// 另一个进程/线程正在刷新同一账号（marker 新鲜）：本次 0 HTTP，不写 owner 状态。
    RequestInProgress,
}

impl RtBlock {
    /// 机器码（gate-events 的 reason / refreshSkipped / 快照 reason）。
    pub fn code(self) -> &'static str {
        match self {
            Self::ReadOnlyDevice => "readonly_device",
            Self::OfficialClientOwned => "official_client_owned",
            Self::OfficialClientActive => "official_client_active",
            Self::HandoffPending => "handoff_pending",
            Self::OwnerUnknown => "owner_unknown",
            Self::ResponseUnknown => "response_unknown",
            Self::Revoked => "revoked",
            Self::OwnerStateUnavailable => "owner_state_unavailable",
            Self::GenerationMismatch => "generation_mismatch",
            Self::InflightWriteFailed => "inflight_write_failed",
            Self::MigrationRequired => "migration_required",
            Self::RequestInProgress => "request_in_progress",
        }
    }

    /// 短标题（用户可读）。
    pub fn title(self) -> &'static str {
        match self {
            Self::ReadOnlyDevice => "本机已设为只读",
            Self::OfficialClientOwned => "凭据由官方客户端持有",
            Self::OfficialClientActive => "账号正在官方客户端中使用",
            Self::HandoffPending => "凭据交接尚未完成",
            Self::OwnerUnknown => "账号续期所有权未确认",
            Self::ResponseUnknown => "上一次续期结果未知",
            Self::Revoked => "续期已被上游拒绝",
            Self::OwnerStateUnavailable => "所有权状态文件不可用",
            Self::GenerationMismatch => "本机凭据代次与所有权记录不一致",
            Self::InflightWriteFailed => "无法写入单次消费日志",
            Self::MigrationRequired => "账号所有权待迁移确认",
            Self::RequestInProgress => "该账号正在续期中",
        }
    }

    /// 恢复步骤（用户可读；文案受控，不含 token / uid / 路径）。
    pub fn recovery(self) -> &'static str {
        match self {
            Self::ReadOnlyDevice => {
                "此设备被设为只读，不会发送任何续期请求。请在负责续期的主设备上续期，或到设置页把本机改为主机。"
            }
            Self::OfficialClientOwned => {
                "该账号的凭据已交给官方客户端。请先在官方客户端退出登录并确认已退出，再在账号卡上执行安全交接；无法确认时请重新登录（OAuth）一次。"
            }
            Self::OfficialClientActive => {
                "官方客户端正在使用该账号，此时继续续期会让双方互相顶掉登录。请先退出官方客户端，或稍后重试；需要立即恢复时请重新登录（OAuth）一次。"
            }
            Self::HandoffPending => {
                "上一次凭据交接没有完成。请确认官方客户端已退出后重新执行安全交接；无法确认时请重新登录（OAuth）一次。"
            }
            Self::OwnerUnknown => {
                "本机无法证明这份 refresh token 由 WorkBuddy Shift 持有。请重新登录（OAuth）一次，或先完成安全交接；在此之前不会发送续期请求。"
            }
            Self::ResponseUnknown => {
                "上一次续期请求可能已被服务端消费但结果没有回来。为避免重放，本机会停止该账号的自动续期；请重新登录（OAuth）一次恢复。"
            }
            Self::Revoked => {
                "上游已确认这个 refresh token 失效（12153 / invalid_grant）。只有用户本人重新登录（OAuth）才能恢复，续期重试不会成功。"
            }
            Self::OwnerStateUnavailable => {
                "本机凭据所有权状态文件无法读取或已损坏。请重启 WorkBuddy Shift 后重试；仍失败时请重新登录（OAuth）一次。"
            }
            Self::GenerationMismatch => {
                "账号库里 refresh token 的指纹与所有权记录不一致（可能被别的程序/备份改过）。请重新登录（OAuth）一次以建立新代次。"
            }
            Self::InflightWriteFailed => {
                "无法写入单次消费日志，因此本次没有发送续期请求（写失败时放行会产生无法对账的重放窗口）。请检查磁盘空间与数据目录权限后重试。"
            }
            Self::MigrationRequired => {
                "本机还没有建立账号所有权记录（首次升级或数据目录被重置）。迁移期内所有账号都不会发送续期请求，也不会改动任何账号数据；每份凭据只需确认一次，重新登录（OAuth）成功后该账号会立即恢复由本机续期，无需反复操作。"
            }
            Self::RequestInProgress => {
                "另一个 WorkBuddy Shift 进程或线程正在续期该账号，本次没有发送续期请求。请等它结束后重试（同一账号并发刷新会互相把 refresh token 顶掉）。"
            }
        }
    }
}

/// (机器码, 用户可读文案)：双宿主同源，供 refreshSkipped / UI 文案直接使用。
pub fn gate_block_user_message(block: RtBlock) -> (String, String) {
    (
        block.code().to_string(),
        format!("{}：{}", block.title(), block.recovery()),
    )
}

/// owner 状态读取（只读，不写盘）：供 refresh.rs 的「落盘失败后仅重试持久化」路径判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerLookup {
    Missing,
    Unavailable,
    NoIdentity,
    State(OwnerState),
}

pub fn owner_state_lookup(account: &Value) -> OwnerLookup {
    let Some(identity) = store::account_key(account) else {
        return OwnerLookup::NoIdentity;
    };
    match store::read_owner_file() {
        OwnerFileState::Missing => OwnerLookup::Missing,
        OwnerFileState::Unavailable => OwnerLookup::Unavailable,
        OwnerFileState::Loaded(accounts) => accounts
            .get(&identity)
            .map(|record| OwnerLookup::State(record.owner))
            .unwrap_or(OwnerLookup::State(OwnerState::Unknown)),
    }
}

// ---------------------------------------------------------------------------
// 闸门本体
// ---------------------------------------------------------------------------

struct Evaluation {
    decision: RtGateDecision,
    owner: &'static str,
    reason: &'static str,
    generation: u64,
}

fn blocked(block: RtBlock, owner: &'static str, generation: u64) -> Evaluation {
    Evaluation {
        decision: RtGateDecision::Block(block),
        owner,
        reason: block.code(),
        generation,
    }
}

fn allowed(generation: u64) -> Evaluation {
    Evaluation {
        decision: RtGateDecision::Allow { generation },
        owner: "shift",
        reason: "allowed",
        generation,
    }
}

/// 唯一的 RT 闸门。refresh.rs 在构造请求前调用它（锁外预判 + 持 credentials.lock 后复判），
/// 其它任何模块都不得直接发 refresh token 请求。
pub fn gate_rt_request(
    account: &Value,
    trigger: RefreshTrigger,
    own_attempt: Option<&str>,
) -> RtGateDecision {
    // 旧单文件 inflight 格式的一次性迁移（幂等：文件被改名后不再命中）。
    store::migrate_legacy_inflight(&crate::modules::config::store_dir());
    let role = store::read_renewal_role();
    let evaluation = evaluate_gate(account, &role, own_attempt);
    store::record_gate_event(store::GateEvent {
        ts: now_ms(),
        account: store::account_key(account).and_then(|identity| store::account_row(&identity)),
        trigger: trigger_code(trigger),
        decision: gate_decision_code(evaluation.decision),
        reason: evaluation.reason,
        owner: evaluation.owner,
        role: role.role.as_str(),
        generation: evaluation.generation,
    });
    evaluation.decision
}

fn gate_decision_code(decision: RtGateDecision) -> &'static str {
    match decision {
        RtGateDecision::Allow { .. } => "allowed",
        RtGateDecision::Block(_) => "blocked",
    }
}

fn trigger_code(trigger: RefreshTrigger) -> &'static str {
    match trigger {
        RefreshTrigger::Keepalive => "keepalive",
        RefreshTrigger::Verify => "verify",
        RefreshTrigger::Travel => "travel",
        RefreshTrigger::Credits => "credits",
        RefreshTrigger::Checkin => "checkin",
        RefreshTrigger::Manual => "manual",
        RefreshTrigger::Rotate => "rotate",
    }
}

fn evaluate_gate(account: &Value, role: &RoleSnapshot, own_attempt: Option<&str>) -> Evaluation {
    // 0. readonly：任何 trigger 都零 RT（Manual 也不例外）。
    if role.role == RenewalRole::ReadOnly {
        return blocked(RtBlock::ReadOnlyDevice, "unknown", 0);
    }
    let Some(identity) = store::account_key(account) else {
        // 无法算身份 = 无法证明所有权，直接 fail closed。
        return blocked(RtBlock::OwnerUnknown, "unknown", 0);
    };
    // 1. 残留 inflight 对账（崩溃窗口 / 并发刷新）。自己的 attempt 必须忽略，
    // 否则锁内复判会把本进程刚写的 marker 误判成 response_unknown，所有刷新都发不出去。
    if let Some(evaluation) = reconcile_residual_inflight(&identity, account, own_attempt) {
        return evaluation;
    }
    // 2. 只看 `shift` 槽（客户端槽各自独立，不影响 Shift 自己的刷新判定）。
    let accounts = match store::read_owner_file() {
        OwnerFileState::Missing => {
            return blocked(RtBlock::MigrationRequired, "unknown", 0);
        }
        OwnerFileState::Unavailable => {
            return blocked(RtBlock::OwnerStateUnavailable, "unknown", 0);
        }
        OwnerFileState::Loaded(accounts) => accounts,
    };
    let Some(record) = accounts.get(&identity) else {
        return blocked(RtBlock::OwnerUnknown, "unknown", 0);
    };
    let slot = &record.slots.shift;
    let generation = slot.generation;
    match slot.state {
        SlotState::Revoked => blocked(RtBlock::Revoked, "revoked", generation),
        SlotState::ResponseUnknown => {
            blocked(RtBlock::ResponseUnknown, "response_unknown", generation)
        }
        SlotState::HandoffPending => {
            blocked(RtBlock::HandoffPending, "handoff_pending", generation)
        }
        // shift 槽没有可续期的 family：客户端槽有交接中 → HandoffPending；否则与原
        // owner=official_client 同阻断（OfficialClientOwned）。
        SlotState::OfficialClient => {
            blocked(RtBlock::OfficialClientOwned, "official_client", generation)
        }
        SlotState::Absent => {
            if record.slots.workbuddy.state == SlotState::HandoffPending
                || record.slots.codebuddy_ide.state == SlotState::HandoffPending
            {
                blocked(RtBlock::HandoffPending, "handoff_pending", generation)
            } else {
                blocked(RtBlock::OfficialClientOwned, "official_client", generation)
            }
        }
        SlotState::Unknown => blocked(RtBlock::OwnerUnknown, "unknown", generation),
        SlotState::Shift => {
            let fingerprint = store::fingerprint_of(account);
            if fingerprint.is_empty() || slot.fingerprint != fingerprint {
                return blocked(RtBlock::GenerationMismatch, "shift", generation);
            }
            // 既有 account_active_in_client 检查（Q23），Manual 与自动同规则：客户端 live 正
            // 用同账号且可能是同一 family 时阻断，并把这份 family 转给 WorkBuddy 槽（等价旧
            // 行为「改判客户端持有」）；WorkBuddy 槽已登记不同指纹（独立 family）则放行 Shift。
            if crate::modules::refresh::account_active_in_client(account)
                && workbuddy_live_may_conflict_with_shift(record)
            {
                let persisted = store::update_owner_file(|accounts| {
                    if let Some(record) = accounts.get_mut(&identity) {
                        if record.slots.shift.state != SlotState::Shift {
                            return;
                        }
                        let shift = record.slots.shift.clone();
                        record.slots.shift = SlotRecord::absent();
                        let wb = &mut record.slots.workbuddy;
                        if wb.state != SlotState::Revoked {
                            wb.state = SlotState::OfficialClient;
                            if wb.fingerprint.is_empty() {
                                wb.fingerprint = shift.fingerprint.clone();
                            }
                            wb.rt_jti_prefix = shift.rt_jti_prefix.clone();
                            wb.updated_at = now_ms();
                            wb.updated_by = "gate_transition".to_string();
                            wb.reason = "active_client".to_string();
                        }
                    }
                });
                if persisted.is_err() {
                    return blocked(
                        RtBlock::OwnerStateUnavailable,
                        "official_client",
                        generation,
                    );
                }
                return blocked(RtBlock::OfficialClientActive, "official_client", generation);
            }
            allowed(generation)
        }
    }
}

/// WorkBuddy live 同账号时是否可能与 `shift` 槽共用同一 family：WorkBuddy 槽未登记到
/// 与 shift 不同的 fingerprint 时都按「可能同族」保守处理（阻断 Shift 刷新）。
fn workbuddy_live_may_conflict_with_shift(record: &OwnerRecord) -> bool {
    let wb = &record.slots.workbuddy;
    !(matches!(wb.state, SlotState::OfficialClient)
        && !wb.fingerprint.is_empty()
        && wb.fingerprint != record.slots.shift.fingerprint)
}

/// 「进行中」窗口：marker 的 startedAt 距今 ≤ 5 分钟视为另一个刷新正在进行
/// （正常刷新最长 30s，5 分钟足够覆盖抖动/代理慢的情况），更老才按崩溃残留处理。
const REQUEST_IN_PROGRESS_WINDOW_MS: i64 = 5 * 60 * 1000;

/// 残留 inflight 的对账（per-account marker）。
///
/// - 没有 marker => 无残留；
/// - marker 是**本次调用自己的** => 忽略（锁内复判必须忽略本进程刚写的 attempt）；
/// - 其它 marker 且新鲜 => RequestInProgress（不写 owner 状态、0 HTTP）；
/// - 其它 marker 且过期（>5 分钟）=> 真崩溃残留：盘上凭据指纹已前进就按新代对账并清除，
///   否则持久化 owner=response_unknown 并阻断。
///
/// `writable=false` 用于持 credentials.lock 期间的只读复判：只读文件，不做任何迁移写盘。
fn reconcile_residual_inflight(
    identity: &str,
    account: &Value,
    own_attempt: Option<&str>,
) -> Option<Evaluation> {
    reconcile_marker(identity, account, own_attempt, true)
}

fn reconcile_marker(
    identity: &str,
    account: &Value,
    own_attempt: Option<&str>,
    writable: bool,
) -> Option<Evaluation> {
    let marker = match store::read_inflight_marker(identity) {
        InflightMarkerState::Missing => return None,
        InflightMarkerState::Unavailable => {
            return Some(blocked(RtBlock::ResponseUnknown, "unknown", 0));
        }
        InflightMarkerState::Present(marker) => marker,
    };
    if own_attempt == Some(marker.attempt_id.as_str()) {
        return None;
    }
    let age_ms = now_ms().saturating_sub(marker.started_at);
    if marker.started_at > 0 && age_ms.abs() <= REQUEST_IN_PROGRESS_WINDOW_MS {
        // 另一个刷新正在进行：正常并发，不写 owner 状态、不发请求。
        return Some(blocked(
            RtBlock::RequestInProgress,
            owner_label(identity),
            0,
        ));
    }
    let stored = crate::modules::account::find_account(identity);
    let stored_fingerprint = stored
        .as_ref()
        .map(store::fingerprint_of)
        .unwrap_or_default();
    if !stored_fingerprint.is_empty() && stored_fingerprint != marker.fingerprint {
        // 有别的写入完成（重登 / 另一进程刷新 / 交接）-> 按新代对账后清除。
        if writable {
            let adopted = store::update_owner_file(|accounts| {
                if let Some(record) = accounts.get_mut(identity) {
                    record.fingerprint = stored_fingerprint.clone();
                    record.updated_at = now_ms();
                    record.updated_by = "gate_transition".to_string();
                    record.reason = "adopted_new_generation".to_string();
                }
            });
            if adopted.is_err() {
                return Some(blocked(RtBlock::OwnerStateUnavailable, "unknown", 0));
            }
            if let Some(record) = crate::modules::account::find_account(identity) {
                store::remove_inflight_marker(&record);
            }
        }
        return None;
    }
    // 凭据没有前进：上次请求可能已被服务端消费。持久化 response_unknown 证据并阻断。
    if writable {
        let _ = store::update_owner_file(|accounts| {
            if let Some(record) = accounts.get_mut(identity) {
                record.owner = OwnerState::ResponseUnknown;
                record.updated_at = now_ms();
                record.updated_by = "gate_transition".to_string();
                record.reason = "residual_inflight".to_string();
            }
        });
    }
    let owner = if store::fingerprint_of(account).is_empty() {
        "unknown"
    } else {
        "response_unknown"
    };
    Some(blocked(RtBlock::ResponseUnknown, owner, marker.generation))
}

/// 读 owner 文件里该账号的 owner 字面量（找不到 = unknown），仅用于事件/投影。
fn owner_label(identity: &str) -> &'static str {
    match store::read_owner_file() {
        OwnerFileState::Loaded(accounts) => accounts
            .get(identity)
            .map(|record| record.owner.as_str())
            .unwrap_or("unknown"),
        _ => "unknown",
    }
}

// ---------------------------------------------------------------------------
// inflight 写入 / 清除（refresh.rs 调用）
// ---------------------------------------------------------------------------

/// 发 HTTP **之前**原子创建单次消费 marker，返回本次 attemptId。
///
/// 失败 => 调用方必须放弃本次请求（Block inflight_write_failed）；marker 已存在 =>
/// 另一个刷新正在进行（Block request_in_progress，不覆盖、不刷新）。
pub fn begin_inflight_attempt(
    account: &Value,
    trigger: RefreshTrigger,
    generation: u64,
) -> Result<String, RtBlock> {
    match store::begin_inflight_marker(account, trigger_code(trigger), generation) {
        Ok(attempt_id) => Ok(attempt_id),
        Err(BeginInflightError::AlreadyExists) => Err(RtBlock::RequestInProgress),
        Err(BeginInflightError::Io(error)) => {
            eprintln!("[credential-owner] 单次消费 marker 写入失败，本次不发请求：{error}");
            Err(RtBlock::InflightWriteFailed)
        }
    }
}

/// 请求结果已持久化（成功写回 / 确认吊销 / 确认未发出）后按 attemptId 清除。
/// 清失败只记日志：下一次 gate 会按「盘上指纹是否前进」自动对账，不会因此永久卡死。
pub fn finish_inflight_attempt(account: &Value, attempt_id: &str) {
    store::finish_inflight_marker(account, attempt_id);
}

/// 无条件清除该账号的 marker：只用于「结果已确定且旧代已被接管」的恢复路径
/// （落盘重试成功 / adopt / 交接 / OAuth）。正常请求收尾必须用
/// [`finish_inflight_attempt`]（按 attemptId 删，避免删掉别人的记录）。
pub fn clear_inflight_attempt(account: &Value) {
    store::remove_inflight_marker(account);
}

// ---------------------------------------------------------------------------
// owner 状态迁移（refresh.rs 与宿主调用）
// ---------------------------------------------------------------------------

fn default_record(_account: &Value, _updated_at: i64) -> OwnerRecord {
    // 新记录从三槽全空开始：写哪个槽就把哪个槽的状态写清楚，不预先塞一个 unknown
    // shift 槽冒充「已确认」；读取侧对「没有记录」仍按 OwnerUnknown fail closed。
    OwnerRecord::from_slots(AccountSlots::empty())
}

/// 刷新成功且**已持久化**：只更新 `shift` 槽（owner=shift、generation 单调 +1、新指纹）。
pub fn commit_refresh_success(account: &Value, previous_generation: u64) -> Result<u64, String> {
    let identity = store::account_key(account)
        .ok_or_else(|| "账号缺少 id/uid，无法推进凭据代次".to_string())?;
    let fingerprint = store::fingerprint_of(account);
    let jti = store::rt_jti_prefix(account);
    let updated_at = now_ms();
    let mut next_generation = 0_u64;
    store::update_owner_file(|accounts| {
        let record = accounts
            .entry(identity.clone())
            .or_insert_with(|| default_record(account, updated_at));
        let slot = &mut record.slots.shift;
        if slot.state == SlotState::Revoked {
            // 吊销粘性：只有 OAuth 重登能清除（仅 shift 槽；客户端槽各自独立）。
            next_generation = slot.generation;
            return;
        }
        next_generation = previous_generation
            .saturating_add(1)
            .max(slot.generation.saturating_add(1))
            .max(1);
        slot.state = SlotState::Shift;
        slot.generation = next_generation;
        slot.fingerprint = fingerprint.clone();
        slot.rt_jti_prefix = jti.clone();
        slot.updated_at = updated_at;
        slot.updated_by = "refresh".to_string();
        slot.reason = "refresh_ok".to_string();
    })
    .map_err(|error| format!("凭据所有者状态写入失败：{error}"))?;
    Ok(next_generation)
}

/// 刷新分类为 revoked（12153 / invalid_grant）：`shift` 槽 revoked，generation 不变，粘性。
pub fn record_refresh_revoked(account: &Value) -> Result<(), String> {
    let identity =
        store::account_key(account).ok_or_else(|| "账号缺少 id/uid，无法记录吊销".to_string())?;
    let fingerprint = store::fingerprint_of(account);
    let updated_at = now_ms();
    store::update_owner_file(|accounts| {
        let record = accounts
            .entry(identity.clone())
            .or_insert_with(|| default_record(account, updated_at));
        let slot = &mut record.slots.shift;
        slot.state = SlotState::Revoked;
        slot.fingerprint = fingerprint.clone();
        slot.updated_at = updated_at;
        slot.updated_by = "refresh".to_string();
        slot.reason = "revoked".to_string();
    })
    .map_err(|error| format!("凭据所有者状态写入失败：{error}"))
}

/// 请求结果未知（超时 / 响应丢失 / 写回失败）：`shift` 槽 response_unknown，保留 inflight。
pub fn record_refresh_response_unknown(account: &Value, reason: &str) -> Result<(), String> {
    let identity = store::account_key(account)
        .ok_or_else(|| "账号缺少 id/uid，无法记录未知结果".to_string())?;
    let fingerprint = store::fingerprint_of(account);
    let updated_at = now_ms();
    let reason = reason.to_string();
    store::update_owner_file(|accounts| {
        let record = accounts
            .entry(identity.clone())
            .or_insert_with(|| default_record(account, updated_at));
        let slot = &mut record.slots.shift;
        if slot.state == SlotState::Revoked {
            return;
        }
        slot.state = SlotState::ResponseUnknown;
        slot.fingerprint = fingerprint.clone();
        slot.updated_at = updated_at;
        slot.updated_by = "refresh".to_string();
        slot.reason = reason.clone();
    })
    .map_err(|error| format!("凭据所有者状态写入失败：{error}"))
}

/// OAuth 扫码重登 / 新增成功（旧调用）：按最保守范围清理快照（两侧都清）。
/// 新调用方应使用 [`note_oauth_relogin_replacing`] 指明被替换的旧 family 指纹。
pub fn note_oauth_relogin(saved: &Value) -> io::Result<()> {
    note_oauth_relogin_inner(saved, None)
}

/// OAuth 扫码重登 / 新增成功，并指明被替换的旧 family 指纹（账号库覆盖前那一代的指纹）。
///
/// - 新 family 写入 `slots.shift`（`shift` / generation=1 / 新指纹），清 shift 槽 revoked；
/// - **客户端槽（workbuddy / codebuddy_ide）各自独立，不被重置**；
/// - 只清理「该客户端槽指纹 == 旧 family 指纹」的那一个客户端的登录态快照（那是同一
///   family 的旧一代）；另一客户端自己的 family 快照保持不动（修「重登一端清掉另一端」）；
/// - 无法给出旧指纹（`None`）：沿用旧行为两侧快照都清（保守）。
pub fn note_oauth_relogin_replacing(
    saved: &Value,
    old_fingerprint: Option<&str>,
) -> io::Result<()> {
    note_oauth_relogin_inner(saved, old_fingerprint)
}

fn note_oauth_relogin_inner(saved: &Value, old_fingerprint: Option<&str>) -> io::Result<()> {
    let Some(identity) = store::account_key(saved) else {
        return Ok(());
    };
    let updated_at = now_ms();
    let fingerprint = store::fingerprint_of(saved);
    let jti = store::rt_jti_prefix(saved);
    // 先读旧槽，判断哪些客户端快照属于被替换的旧 family，再写新 shift 槽。
    let mut clear_workbuddy = old_fingerprint.is_none();
    let mut clear_ide = old_fingerprint.is_none();
    if let Some(old) = old_fingerprint.filter(|old| !old.is_empty()) {
        if let OwnerFileState::Loaded(accounts) = store::read_owner_file() {
            if let Some(record) = accounts.get(&identity) {
                clear_workbuddy = record.slots.workbuddy.fingerprint == old;
                clear_ide = record.slots.codebuddy_ide.fingerprint == old;
            }
        }
    } else if old_fingerprint.is_some() {
        // 明确给了空指纹（如首次新增账号）：不清理任何客户端快照。
        clear_workbuddy = false;
        clear_ide = false;
    }
    store::recover_owner_file_on_write(|accounts| {
        let record = accounts
            .entry(identity.clone())
            .or_insert_with(|| default_record(saved, updated_at));
        let shift = &mut record.slots.shift;
        shift.state = SlotState::Shift;
        shift.generation = 1;
        shift.fingerprint = fingerprint.clone();
        shift.rt_jti_prefix = jti.clone();
        shift.updated_at = updated_at;
        shift.updated_by = "oauth_relogin".to_string();
        shift.reason = "oauth_relogin".to_string();
    })?;
    clear_inflight(&identity);
    if clear_workbuddy {
        super::handoff::forget(saved);
    }
    if clear_ide {
        crate::modules::vscode_cn_inject::handoff::forget_snapshots_for_account(saved);
    }
    Ok(())
}

/// 重登后已把新一代凭据同步写入 CodeBuddy IDE（该账号正是 IDE 当前登录账号）：
/// 新 family 交给 `codebuddy_ide` 槽，`shift` 槽清空；桌面端槽完全不动。
///
/// 为什么不能记 `shift`：新代 secret 已经由 IDE 持有，IDE 自己会用它续期；若 Shift 也
/// 拿同一 family 的 RT 去刷，先刷的一方让另一方立刻 12153（`refresh.rs:1560`）。
pub fn note_ide_relogin_synced(saved: &Value) -> io::Result<()> {
    let Some(identity) = store::account_key(saved) else {
        return Ok(());
    };
    let updated_at = now_ms();
    let fingerprint = store::fingerprint_of(saved);
    let jti = store::rt_jti_prefix(saved);
    store::recover_owner_file_on_write(|accounts| {
        let record = accounts
            .entry(identity.clone())
            .or_insert_with(|| default_record(saved, updated_at));
        record.slots.shift = SlotRecord::absent();
        let slot = &mut record.slots.codebuddy_ide;
        slot.state = SlotState::OfficialClient;
        if slot.generation == 0 {
            slot.generation = 1;
        }
        slot.updated_at = updated_at;
        slot.updated_by = "relogin_ide_sync".to_string();
        slot.reason = "relogin_ide_sync".to_string();
        if !fingerprint.is_empty() {
            slot.fingerprint = fingerprint.clone();
        }
        if !jti.is_empty() {
            slot.rt_jti_prefix = jti.clone();
        }
    })?;
    clear_inflight(&identity);
    // 新代已写进 IDE：该账号的旧 IDE 快照已被取代（桌面端快照不动）。
    crate::modules::vscode_cn_inject::handoff::forget_snapshots_for_account(saved);
    Ok(())
}

/// `note_switch_outcome` 的一条待落盘更新（target 或 previous 各一条）。
struct SwitchUpdate<'a> {
    identity: String,
    holder: OwnerHolder,
    state: SlotState,
    seed: &'a Value,
    handoff_fingerprint: String,
    rt_jti_prefix: String,
}

/// 切号结果：只更新**该客户端自己的槽**（`holder`），不动另一客户端槽、不动 `shift` 槽。
///
/// - target：该客户端槽 → `official_client`（保留已知代次/指纹，空时按目标补）；
/// - previous_live（切走的 live 账号）：已验证交接 → `official_client` + 账号库指纹；
///   未验证 → `handoff_pending`（保留已知指纹）。该槽 `revoked` 保持粘性。
pub fn note_switch_outcome(
    target: &Value,
    previous_live: Option<&Value>,
    previous_live_credentials_verified: bool,
    holder: OwnerHolder,
) -> io::Result<()> {
    let updated_at = now_ms();
    let mut updates: Vec<SwitchUpdate<'_>> = Vec::new();
    if let Some(identity) = store::account_key(target) {
        updates.push(SwitchUpdate {
            identity,
            holder,
            state: SlotState::OfficialClient,
            seed: target,
            handoff_fingerprint: String::new(),
            rt_jti_prefix: store::rt_jti_prefix(target),
        });
    }
    if let Some(previous) = previous_live {
        if let Some(identity) = resolve_identity(previous) {
            let state = if previous_live_credentials_verified {
                SlotState::OfficialClient
            } else {
                SlotState::HandoffPending
            };
            // 已验证交接：账号库里这一条就是 adopt 到的「交接时那一代」，登记指纹。
            let handoff_fingerprint = if previous_live_credentials_verified {
                crate::modules::account::find_account(&identity)
                    .map(|record| store::fingerprint_of(&record))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let rt_jti_prefix = if previous_live_credentials_verified {
                crate::modules::account::find_account(&identity)
                    .map(|record| store::rt_jti_prefix(&record))
                    .filter(|prefix| !prefix.is_empty())
                    .unwrap_or_else(|| store::rt_jti_prefix(previous))
            } else {
                store::rt_jti_prefix(previous)
            };
            updates.push(SwitchUpdate {
                identity,
                holder,
                state,
                seed: previous,
                handoff_fingerprint,
                rt_jti_prefix,
            });
        }
    }
    if updates.is_empty() {
        return Ok(());
    }
    store::update_owner_file(|accounts| {
        for update in &updates {
            let record = accounts
                .entry(update.identity.clone())
                .or_insert_with(|| default_record(update.seed, updated_at));
            let inherited_jti = record.slots.shift.rt_jti_prefix.clone();
            let slot = record.slots.get_mut(update.holder);
            // 吊销粘性：切换不得把该客户端槽的 revoked 洗成 official_client / handoff_pending。
            if slot.state == SlotState::Revoked {
                continue;
            }
            slot.state = update.state;
            slot.updated_at = updated_at;
            slot.updated_by = "switch".to_string();
            slot.reason = "switch".to_string();
            if !update.handoff_fingerprint.is_empty() {
                slot.fingerprint = update.handoff_fingerprint.clone();
            } else if slot.fingerprint.is_empty() {
                // 首次写该槽 / 已有代次为空：按本条种子账号登记指纹（target 保已知代次，
                // previous 未验证交接登记切走时那一代，供切回/诊断对齐）。
                slot.fingerprint = store::fingerprint_of(update.seed);
            }
            if !update.rt_jti_prefix.is_empty() {
                slot.rt_jti_prefix = update.rt_jti_prefix.clone();
            } else if slot.rt_jti_prefix.is_empty() && !inherited_jti.is_empty() {
                // 不透明 / 缺 jti 的目标 RT：不得把已登记的前缀清空（沿用原记录前缀）。
                slot.rt_jti_prefix = inherited_jti;
            }
        }
    })?;
    for update in updates {
        clear_inflight(&update.identity);
    }
    Ok(())
}

/// 明文写回成功并生效后调用：账号库这份 family 从 `shift` 槽转给客户端槽。
///
/// - 清 `shift` 槽（一个 family 只属于一个槽，Shift 之后不得再刷它）；
/// - 把该客户端槽记为 `official_client` 并登记写进去的代次指纹（`note_switch_outcome`
///   在写回之前已记过意图，这里补写成功后的实际代次）；
/// - 另一客户端槽不动；该槽 revoked / response_unknown 保持粘性。
pub fn note_shift_family_transferred(account: &Value, holder: OwnerHolder) -> Result<(), String> {
    let Some(identity) = store::account_key(account) else {
        return Ok(());
    };
    let fingerprint = store::fingerprint_of(account);
    let jti = store::rt_jti_prefix(account);
    let updated_at = now_ms();
    store::update_owner_file(|accounts| {
        let Some(record) = accounts.get_mut(&identity) else {
            return;
        };
        let shift_generation = record.slots.shift.generation;
        if record.slots.shift.state == SlotState::Shift {
            record.slots.shift = SlotRecord::absent();
        }
        if !fingerprint.is_empty() {
            let slot = record.slots.get_mut(holder);
            if !matches!(slot.state, SlotState::Revoked | SlotState::ResponseUnknown) {
                slot.state = SlotState::OfficialClient;
                slot.generation = slot.generation.max(shift_generation).max(1);
                slot.fingerprint = fingerprint.clone();
                slot.rt_jti_prefix = jti.clone();
                slot.updated_at = updated_at;
                slot.updated_by = "switch_transfer".to_string();
                slot.reason = "shift_family_transferred".to_string();
            }
        }
    })
    .map_err(|error| format!("凭据所有者状态写入失败：{error}"))
}

/// 切走时已保存客户端登录态快照：把该客户端槽的 `handoff_pending` 改判 `official_client`。
///
/// 只动 `holder` 槽；该槽 `revoked` 保持粘性，`shift` 槽与另一客户端槽不动。
pub fn note_handoff_snapshot(account: &Value, holder: OwnerHolder) -> Result<(), String> {
    let Some(identity) = store::account_key(account) else {
        return Ok(());
    };
    let updated_at = now_ms();
    let rt_jti_prefix = store::rt_jti_prefix(account);
    store::update_owner_file(|accounts| {
        let Some(record) = accounts.get_mut(&identity) else {
            return;
        };
        let slot = record.slots.get_mut(holder);
        if !matches!(
            slot.state,
            SlotState::HandoffPending | SlotState::OfficialClient
        ) {
            return;
        }
        slot.state = SlotState::OfficialClient;
        slot.updated_at = updated_at;
        slot.updated_by = "switch_handoff".to_string();
        slot.reason = "handoff_snapshot".to_string();
        if !rt_jti_prefix.is_empty() {
            slot.rt_jti_prefix = rt_jti_prefix.clone();
        }
    })
    .map_err(|error| format!("凭据所有者状态写入失败：{error}"))
}

/// 导入 export / 备份 / 旧 .info：shift 槽 unknown、generation=0；revoked 保持粘性。
pub fn note_import(account: &Value) {
    let Some(identity) = resolve_identity(account) else {
        return;
    };
    let updated_at = now_ms();
    let imported = account.clone();
    let result = store::update_owner_file(|accounts| {
        let record = accounts
            .entry(identity.clone())
            .or_insert_with(|| default_record(&imported, updated_at));
        if record.slots.shift.state == SlotState::Revoked
            || record.slots.workbuddy.state == SlotState::Revoked
            || record.slots.codebuddy_ide.state == SlotState::Revoked
        {
            return;
        }
        let mut slots = AccountSlots::empty();
        slots.shift = SlotRecord {
            state: SlotState::Unknown,
            generation: 0,
            fingerprint: store::fingerprint_of(&imported),
            rt_jti_prefix: store::rt_jti_prefix(&imported),
            updated_at,
            updated_by: "import".to_string(),
            reason: "import".to_string(),
        };
        record.slots = slots;
    });
    if let Err(error) = result {
        eprintln!("[credential-owner] 导入账号的所有权状态写入失败：{error}");
    }
}

/// 从官方 live 导入：`workbuddy` 槽记 official_client，generation 保持，缺失时 1。
pub fn note_import_local(saved: &Value) -> io::Result<()> {
    let Some(identity) = store::account_key(saved) else {
        return Ok(());
    };
    let updated_at = now_ms();
    let fingerprint = store::fingerprint_of(saved);
    let jti = store::rt_jti_prefix(saved);
    store::recover_owner_file_on_write(|accounts| {
        let record = accounts
            .entry(identity.clone())
            .or_insert_with(|| default_record(saved, updated_at));
        // 官方 live 导入 = 账号库这份 token 属于 WorkBuddy 客户端：shift 槽清空，
        // 只记 workbuddy 槽（不覆盖该槽的 revoked 粘性）。
        if record.slots.workbuddy.state == SlotState::Revoked {
            return;
        }
        record.slots.shift = SlotRecord::absent();
        let slot = &mut record.slots.workbuddy;
        slot.state = SlotState::OfficialClient;
        if slot.generation == 0 {
            slot.generation = 1;
        }
        slot.fingerprint = fingerprint.clone();
        slot.rt_jti_prefix = jti.clone();
        slot.updated_at = updated_at;
        slot.updated_by = "import".to_string();
        slot.reason = "import_local".to_string();
    })?;
    clear_inflight(&identity);
    Ok(())
}

/// 从官方 live 接回（ISS-10 决策 #13 / 保活采纳）：只更新 `workbuddy` 槽为
/// official_client（generation 缺失时置 1，指纹/jti 为当前 RT）。`shift` 槽与
/// `codebuddy_ide` 槽互不影响。
pub fn adopt_from_client(saved: &Value) -> Result<(), String> {
    let Some(identity) = store::account_key(saved) else {
        return Err("账号缺少 id/uid，无法记录接回状态".to_string());
    };
    let updated_at = now_ms();
    let fingerprint = store::fingerprint_of(saved);
    let jti = store::rt_jti_prefix(saved);
    store::recover_owner_file_on_write(|accounts| {
        let record = accounts
            .entry(identity.clone())
            .or_insert_with(|| default_record(saved, updated_at));
        let slot = &mut record.slots.workbuddy;
        slot.state = SlotState::OfficialClient;
        if slot.generation == 0 {
            slot.generation = 1;
        }
        slot.fingerprint = fingerprint.clone();
        slot.rt_jti_prefix = jti.clone();
        slot.updated_at = updated_at;
        slot.updated_by = "adopt_from_client".to_string();
        slot.reason = "adopted_from_client".to_string();
    })
    .map_err(|e| format!("凭据所有者状态写入失败：{e}"))?;
    clear_inflight(&identity);
    // 客户端当前就在用这个账号：live 才是最新一代，桌面端旧快照已无意义。
    super::handoff::forget(saved);
    Ok(())
}

/// `live 已被客户端轮换` 的证据迁移：只更新 `holder` 槽（客户端槽），不动另一客户端槽。
///
/// - 若 `shift` 槽持有且与 live 是同一代（明文指纹一致；信封读不到指纹时保守视为同族）→
///   把 family 从 `shift` 槽转给该客户端槽（Shift 不再续期它）；
/// - 否则只把该客户端槽标为 official_client，并把可读到的指纹/jti 记下；
/// - 该槽 `revoked` / `response_unknown` 保持粘性。
pub fn note_live_rotated(account: &Value, holder: OwnerHolder) -> Result<(), String> {
    let Some(identity) = store::account_key(account) else {
        return Ok(());
    };
    let updated_at = now_ms();
    let live_fp = store::fingerprint_of(account);
    let live_jti = store::rt_jti_prefix(account);
    store::update_owner_file(|accounts| {
        let Some(record) = accounts.get_mut(&identity) else {
            return;
        };
        let shift_slot = record.slots.shift.clone();
        let holder_state = record.slots.get(holder).state;
        if matches!(
            holder_state,
            SlotState::Revoked | SlotState::ResponseUnknown
        ) {
            return;
        }
        // 仅当可证明同族（明文指纹相等），或信封读不到指纹且该客户端槽没有登记到
        // 「与 shift 不同」的指纹（独立 family 证据）时，才保守地把 shift family 转给它。
        let holder_has_distinct_family = holder_state == SlotState::OfficialClient
            && !record.slots.get(holder).fingerprint.is_empty()
            && record.slots.get(holder).fingerprint != shift_slot.fingerprint;
        let shift_taken = shift_slot.state == SlotState::Shift
            && if live_fp.is_empty() {
                !holder_has_distinct_family
            } else {
                shift_slot.fingerprint == live_fp
            };
        if shift_taken {
            record.slots.shift = SlotRecord::absent();
            let slot = record.slots.get_mut(holder);
            slot.state = SlotState::OfficialClient;
            slot.generation = slot.generation.max(shift_slot.generation).max(1);
            slot.fingerprint = shift_slot.fingerprint;
            slot.rt_jti_prefix = if live_jti.is_empty() {
                shift_slot.rt_jti_prefix
            } else {
                live_jti
            };
            slot.updated_at = updated_at;
            slot.updated_by = "live_rotated".to_string();
            slot.reason = "live_rotated".to_string();
            return;
        }
        let slot = record.slots.get_mut(holder);
        if matches!(
            slot.state,
            SlotState::Absent | SlotState::Unknown | SlotState::HandoffPending
        ) {
            slot.state = SlotState::OfficialClient;
        }
        if !live_fp.is_empty() {
            slot.fingerprint = live_fp;
        }
        if !live_jti.is_empty() {
            slot.rt_jti_prefix = live_jti;
        }
        slot.updated_at = updated_at;
        slot.updated_by = "live_rotated".to_string();
        slot.reason = "live_rotated".to_string();
    })
    .map_err(|error| format!("凭据所有者状态写入失败：{error}"))
}

/// 该账号在指定客户端是否有可用登录态快照（与切号闸门同一口径）。
fn client_snapshot_available(account: &Value, holder: OwnerHolder) -> bool {
    match holder {
        OwnerHolder::WorkBuddy => super::handoff::is_available(account),
        OwnerHolder::CodeBuddyIde => {
            let flavor = match crate::modules::account::variant_of(account) {
                crate::modules::variant::WbVariant::Cn => {
                    crate::modules::vscode_cn_inject::CodeBuddyIdeFlavor::Cn
                }
                crate::modules::variant::WbVariant::Ai => {
                    crate::modules::vscode_cn_inject::CodeBuddyIdeFlavor::Intl
                }
            };
            crate::modules::vscode_cn_inject::handoff::is_available(flavor, account)
        }
    }
}

/// 把某客户端槽的凭据收回为 Shift 自有：仅当该槽 `official_client` / `handoff_pending`、
/// 无该客户端快照、且账号库 token 指纹等于该槽登记指纹（证明是最后登记的那一代）。
fn claim_back_client_slot(account: &Value, holder: OwnerHolder) -> Result<(), String> {
    let Some(identity) = store::account_key(account) else {
        return Ok(());
    };
    if client_snapshot_available(account, holder) {
        return Err("已保存客户端登录态快照：切回时按快照恢复，不能收回所有权".to_string());
    }
    let fingerprint = store::fingerprint_of(account);
    if fingerprint.is_empty() {
        return Err("本机没有明文 refresh token，不能收回所有权（请走交接或 OAuth）".to_string());
    }
    let record = match store::read_owner_file() {
        OwnerFileState::Loaded(accounts) => accounts.get(&identity).cloned(),
        _ => None,
    };
    let Some(record) = record else {
        return Err("本机手上这一代未登记，不能收回所有权（请走交接或 OAuth）".to_string());
    };
    let slot = record.slots.get(holder).clone();
    if !matches!(
        slot.state,
        SlotState::OfficialClient | SlotState::HandoffPending
    ) {
        return Err("该客户端当前未持有该账号，不能收回所有权（请走交接或 OAuth）".to_string());
    }
    if slot.fingerprint != fingerprint {
        return Err("本机手上这一代未登记，不能收回所有权（请走交接或 OAuth）".to_string());
    }
    let updated_at = now_ms();
    let mut failure = None;
    store::update_owner_file(|accounts| {
        let Some(record) = accounts.get_mut(&identity) else {
            failure = Some("记录已不存在".to_string());
            return;
        };
        let current = record.slots.get(holder).clone();
        if !matches!(
            current.state,
            SlotState::OfficialClient | SlotState::HandoffPending
        ) || current.fingerprint != fingerprint
        {
            failure = Some("本机手上这一代未登记，不能收回所有权（请走交接或 OAuth）".to_string());
            return;
        }
        // 吊销粘性：shift 槽 revoked 时不因收回而洗白。
        if record.slots.shift.state == SlotState::Revoked {
            failure = Some("本机续期已被上游拒绝（revoked），请重新登录（OAuth）恢复".to_string());
            return;
        }
        *record.slots.get_mut(holder) = SlotRecord::absent();
        let next_generation = current
            .generation
            .max(record.slots.shift.generation)
            .saturating_add(1)
            .max(1);
        let shift = &mut record.slots.shift;
        shift.state = SlotState::Shift;
        shift.generation = next_generation;
        shift.fingerprint = current.fingerprint.clone();
        shift.rt_jti_prefix = current.rt_jti_prefix.clone();
        shift.updated_at = updated_at;
        shift.updated_by = "claim_back".to_string();
        shift.reason = "client_released".to_string();
    })
    .map_err(|error| format!("凭据所有者状态写入失败：{error}"))?;
    if let Some(error) = failure {
        return Err(error);
    }
    clear_inflight(&identity);
    Ok(())
}

/// 客户端已不再使用该账号（live 缺失或指向别的 uid）时，把所有权收回本工具。
///
/// 依次尝试两个客户端槽：只收「该槽官方持有/交接中 + 该客户端无可用快照 + 账号库指纹
/// 等于该槽登记指纹」的那一个（`revoked` 不洗白）。调用方包括 IDE 切号后自愈
/// （`switch_watch::real_heal_refresh`）与保活对账（`refresh.rs` 的 handoff_pending 换号）。
pub fn claim_back_ownership(account: &Value) -> Result<(), String> {
    let mut last_error = None;
    for holder in [OwnerHolder::WorkBuddy, OwnerHolder::CodeBuddyIde] {
        let state = match store::read_owner_file() {
            OwnerFileState::Loaded(accounts) => store::account_key(account)
                .and_then(|identity| accounts.get(&identity).map(|r| r.slots.get(holder).state)),
            _ => None,
        };
        if matches!(
            state,
            Some(SlotState::OfficialClient | SlotState::HandoffPending)
        ) {
            match claim_back_client_slot(account, holder) {
                Ok(()) => return Ok(()),
                Err(error) => last_error = Some(error),
            }
        }
    }
    Err(last_error.unwrap_or_else(|| {
        "没有可收回的客户端持有记录，不能收回所有权（请走交接或 OAuth）".to_string()
    }))
}

/// 切号前置：只对 **WorkBuddy 自己的槽** 尝试收回（`holder=codebuddy_ide` 的凭据绝不经
/// 桌面端切号路径收回——那会把同一 family 先后交给两个客户端，先刷的一方让另一方 12153）。
pub fn claim_back_for_switch(account: &Value) -> bool {
    let state = match store::read_owner_file() {
        OwnerFileState::Loaded(accounts) => store::account_key(account)
            .and_then(|identity| accounts.get(&identity).map(|r| r.slots.workbuddy.state)),
        _ => None,
    };
    if state != Some(SlotState::OfficialClient) {
        return false;
    }
    claim_back_client_slot(account, OwnerHolder::WorkBuddy).is_ok()
}

/// 删除账号：移除所有权记录与 inflight（账号已不存在，留着只会误导）。
pub fn forget_account(account_id: &str) {
    let _ = store::update_owner_file(|accounts| {
        accounts.remove(account_id);
    });
    store::remove_inflight_marker_for_identity(account_id);
}

/// 切号前置检查（CONTRACT-V2-FROZEN 第 3 节 + 审计 P0-2）。
///
/// - readonly 设备一律拒绝；
/// - owner=Shift：允许（本机持有，切号即写回客户端）；
/// - owner=OfficialClient：**仅当**目标是官方客户端当前 live 账号时允许（空操作保护：
///   把客户端已经持有的同一账号再「切」一次不会写回任何旧 RT）；否则拒绝，避免把
///   客户端手里已经轮换过的旧 RT 写回 live；
/// - 其它状态（revoked / response_unknown / handoff_pending / unknown / 文件缺失）一律
///   拒绝并给 OAuth / 交接恢复文案。
pub fn switch_precondition(account: &Value, target_is_current_live: bool) -> Result<(), String> {
    switch_precondition_with_handoff(account, target_is_current_live, false)
}

/// 同 [`switch_precondition`]，额外放行「有可用登录态快照」的 `official_client` /
/// `handoff_pending`。
///
/// `handoff_ready` 必须由 [`super::handoff::is_available`] 判定（uid / 有效期 / 退出标记 /
/// 信封 keyId 全部通过）。放行后调用方**只能**走快照原样写回，不得回退到账号库里的明文
/// 副本——那一代很可能已被客户端轮换，写回去就是 12153。
/// 同 [`switch_precondition`]，额外放行「有可用登录态快照」的官方客户端目标（桌面端语义）。
pub fn switch_precondition_with_handoff(
    account: &Value,
    target_is_current_live: bool,
    handoff_ready: bool,
) -> Result<(), String> {
    let role = store::read_renewal_role();
    let owner_file = store::read_owner_file();
    client_switch_path_in(
        account,
        OwnerHolder::WorkBuddy,
        target_is_current_live,
        handoff_ready,
        false,
        &role,
        &owner_file,
    )
    .map(|_| ())
}

/// 读 owner 文件里的记录（只读；无记录 / 文件不可用 → None）。
fn owner_record_lookup_in<'a>(
    owner_file: &'a OwnerFileState,
    account: &Value,
) -> Option<&'a OwnerRecord> {
    let identity = store::account_key(account)?;
    match owner_file {
        OwnerFileState::Loaded(accounts) => accounts.get(&identity),
        _ => None,
    }
}

/// 记录里的官方客户端持有者（只读；无记录 / 文件不可用 → None）。
pub fn owner_holder_lookup(account: &Value) -> Option<OwnerHolder> {
    let owner_file = store::read_owner_file();
    owner_record_lookup_in(&owner_file, account).and_then(|record| record.holder)
}

/// 某持有者槽的读取结果（三态 + 槽状态；`Absent` 与 `Unknown` 区分，fail closed）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotLookup {
    Missing,
    Unavailable,
    NoIdentity,
    NoRecord,
    State(SlotState),
}

impl SlotLookup {
    pub fn slot_state(self) -> Option<SlotState> {
        match self {
            Self::State(state) => Some(state),
            Self::NoRecord => Some(SlotState::Absent),
            _ => None,
        }
    }
}

pub fn slot_lookup_in(
    owner_file: &OwnerFileState,
    account: &Value,
    holder: OwnerHolder,
) -> SlotLookup {
    let Some(identity) = store::account_key(account) else {
        return SlotLookup::NoIdentity;
    };
    match owner_file {
        OwnerFileState::Missing => SlotLookup::Missing,
        OwnerFileState::Unavailable => SlotLookup::Unavailable,
        OwnerFileState::Loaded(accounts) => match accounts.get(&identity) {
            Some(record) => SlotLookup::State(record.slots.get(holder).state),
            None => SlotLookup::NoRecord,
        },
    }
}

/// 某客户端槽的读取结果（只读）。
pub fn slot_lookup(account: &Value, holder: OwnerHolder) -> SlotLookup {
    let owner_file = store::read_owner_file();
    slot_lookup_in(&owner_file, account, holder)
}

pub fn shift_slot_lookup_in(owner_file: &OwnerFileState, account: &Value) -> SlotLookup {
    let Some(identity) = store::account_key(account) else {
        return SlotLookup::NoIdentity;
    };
    match owner_file {
        OwnerFileState::Missing => SlotLookup::Missing,
        OwnerFileState::Unavailable => SlotLookup::Unavailable,
        OwnerFileState::Loaded(accounts) => match accounts.get(&identity) {
            Some(record) => SlotLookup::State(record.slots.shift.state),
            None => SlotLookup::NoRecord,
        },
    }
}

pub fn shift_slot_lookup(account: &Value) -> SlotLookup {
    let owner_file = store::read_owner_file();
    shift_slot_lookup_in(&owner_file, account)
}

/// Shift 槽当前是否持有可续期的 family（`shift` 状态）。
pub fn shift_slot_active(account: &Value) -> bool {
    matches!(
        shift_slot_lookup(account),
        SlotLookup::State(SlotState::Shift)
    )
}

/// 某客户端切号的写回路径（只读判定，与写回执行共用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientSwitchPath {
    /// 目标就是该客户端当前 live 账号：空操作，不写任何凭据。
    Noop,
    /// 用该客户端自己的登录态快照原样写回（不碰账号库与另一客户端）。
    Snapshot,
    /// 把账号库里的 shift family 明文写给该客户端（写成功后清 shift 槽：转移归属）。
    PlaintextTransfer,
    /// 用账号库里的该客户端 family 明文写回（同代重写/收回；不涉及 shift 槽）。
    PlaintextReclaim,
}

impl ClientSwitchPath {
    pub fn is_plaintext(self) -> bool {
        matches!(self, Self::PlaintextTransfer | Self::PlaintextReclaim)
    }
}

fn need_login_message(holder: OwnerHolder) -> String {
    match holder {
        OwnerHolder::WorkBuddy => "该账号当前尚未在 WorkBuddy 中登录：请在 WorkBuddy 中打开登录页，用该账号扫码登录一次；之后即可正常切换，且不会影响 CodeBuddy IDE 等其他客户端的登录状态。".to_string(),
        OwnerHolder::CodeBuddyIde => "该账号当前尚未在 CodeBuddy IDE 中登录：请在 CodeBuddy IDE 中打开登录页，用该账号扫码登录一次；之后即可正常切换，且不会影响 WorkBuddy 等其他客户端的登录状态。".to_string(),
    }
}

fn client_owned_message(holder: OwnerHolder) -> String {
    match holder {
        OwnerHolder::WorkBuddy => block_message(RtBlock::OfficialClientOwned),
        OwnerHolder::CodeBuddyIde => "该账号由 CodeBuddy IDE 持有但本机没有可用的登录态快照：请在 CodeBuddy IDE 中重新登录该账号一次，或在 WorkBuddy Shift 中重新登录（OAuth）后再切换。".to_string(),
    }
}

fn client_handoff_pending_message(holder: OwnerHolder) -> String {
    match holder {
        OwnerHolder::WorkBuddy => block_message(RtBlock::HandoffPending),
        OwnerHolder::CodeBuddyIde => "该账号的 CodeBuddy IDE 登录态交接尚未完成且无可用快照：请在 CodeBuddy IDE 中重新登录该账号一次。".to_string(),
    }
}

fn client_revoked_message(holder: OwnerHolder) -> String {
    match holder {
        OwnerHolder::WorkBuddy => block_message(RtBlock::Revoked),
        OwnerHolder::CodeBuddyIde => "该账号在 CodeBuddy IDE 中的登录凭据已被吊销（12153），请在 CodeBuddy IDE 中重新登录该账号一次。".to_string(),
    }
}

/// 核心判定：切到 `holder` 客户端时该走哪条写回路径（只读，不写盘）。
///
/// 顺序：readonly → 目标即 live（Noop；该槽 revoked 仍拒）→ shift 槽持有且指纹一致
/// （PlaintextTransfer，写后清 shift 槽）→ 该客户端自己的槽：
/// `official_client`（快照 → Snapshot；无快照但账号库就是该槽那一代 → PlaintextReclaim；
/// 否则拒并给交接/OAuth 文案）、`handoff_pending`（快照 → Snapshot；否则拒）、
/// `revoked` / `response_unknown` / `unknown` / `absent` 各自阻断（absent → 该客户端需登录）。
pub(crate) fn client_switch_path_in(
    account: &Value,
    holder: OwnerHolder,
    target_is_current_live: bool,
    snapshot_ready: bool,
    allow_reclaim: bool,
    role: &RoleSnapshot,
    owner_file: &OwnerFileState,
) -> Result<ClientSwitchPath, String> {
    if role.role == RenewalRole::ReadOnly {
        return Err(block_message(RtBlock::ReadOnlyDevice));
    }
    let record = match owner_file {
        OwnerFileState::Missing => return Err(block_message(RtBlock::MigrationRequired)),
        OwnerFileState::Unavailable => return Err(block_message(RtBlock::OwnerStateUnavailable)),
        OwnerFileState::Loaded(accounts) => {
            store::account_key(account).and_then(|identity| accounts.get(&identity))
        }
    };
    let absent = SlotRecord::absent();
    let slot = record
        .map(|record| record.slots.get(holder))
        .unwrap_or(&absent);
    let shift = record.map(|record| &record.slots.shift).unwrap_or(&absent);
    // 目标客户端当前 live 就是这个账号：空操作（该客户端自己的 revoked 仍粘性阻断）。
    if target_is_current_live {
        return match slot.state {
            SlotState::Revoked => Err(client_revoked_message(holder)),
            _ => Ok(ClientSwitchPath::Noop),
        };
    }
    // 该客户端槽自己已持有且有可用快照：优先按它自己的快照原样写回（不碰 shift 槽；
    // 双端各自授权并存时保留 Shift 自己的 family）。
    if snapshot_ready
        && matches!(
            slot.state,
            SlotState::OfficialClient | SlotState::HandoffPending
        )
    {
        return Ok(ClientSwitchPath::Snapshot);
    }
    // 否则若 shift 槽持有：过代次校验后明文写回，写成功后把 family 从 shift 槽转给该客户端。
    if shift.state == SlotState::Shift {
        let fingerprint = store::fingerprint_of(account);
        if fingerprint.is_empty() || shift.fingerprint != fingerprint {
            return Err(block_message(RtBlock::GenerationMismatch));
        }
        return Ok(ClientSwitchPath::PlaintextTransfer);
    }
    match slot.state {
        SlotState::OfficialClient => {
            let fingerprint = store::fingerprint_of(account);
            if allow_reclaim && !fingerprint.is_empty() && slot.fingerprint == fingerprint {
                Ok(ClientSwitchPath::PlaintextReclaim)
            } else {
                Err(client_owned_message(holder))
            }
        }
        SlotState::HandoffPending => {
            if snapshot_ready {
                Ok(ClientSwitchPath::Snapshot)
            } else {
                Err(client_handoff_pending_message(holder))
            }
        }
        SlotState::Revoked => Err(client_revoked_message(holder)),
        SlotState::ResponseUnknown => Err(block_message(RtBlock::ResponseUnknown)),
        SlotState::Unknown => Err(block_message(RtBlock::OwnerUnknown)),
        SlotState::Absent => {
            if snapshot_ready {
                // 升级过渡：槽记录可能缺失（旧单记录迁移 / 记录被清），但该客户端自己的
                // 快照仍在（快照可用 = 该客户端曾持有该账号）；原样写回快照是安全的。
                Ok(ClientSwitchPath::Snapshot)
            } else {
                Err(need_login_message(holder))
            }
        }
        SlotState::Shift => Err(block_message(RtBlock::OwnerUnknown)),
    }
}

/// WorkBuddy 桌面端切号计划（执行与预检共用）：读当前角色/所有权/桌面端快照可用性，
/// 允许 PlaintextReclaim（先尝试收回 WorkBuddy 自己槽的同一代）。
pub fn desktop_switch_plan(
    account: &Value,
    target_is_current_live: bool,
) -> Result<ClientSwitchPath, String> {
    let role = store::read_renewal_role();
    let owner_file = store::read_owner_file();
    let snapshot_ready = !target_is_current_live && super::handoff::is_available(account);
    client_switch_path_in(
        account,
        OwnerHolder::WorkBuddy,
        target_is_current_live,
        snapshot_ready,
        true,
        &role,
        &owner_file,
    )
}

/// CodeBuddy IDE 切号计划（CN / 国际版共用）：读角色/所有权/IDE 快照可用性。
pub fn ide_switch_plan(
    account: &Value,
    target_is_current_live: bool,
) -> Result<ClientSwitchPath, String> {
    let role = store::read_renewal_role();
    let owner_file = store::read_owner_file();
    let snapshot_ready =
        !target_is_current_live && client_snapshot_available(account, OwnerHolder::CodeBuddyIde);
    // IDE 侧不放开 PlaintextReclaim：没有自身快照就不能拿账号库里那份「可能已过时」的
    // 副本覆盖 IDE（旧 ide_switch_gate 同语义）。

    client_switch_path_in(
        account,
        OwnerHolder::CodeBuddyIde,
        target_is_current_live,
        snapshot_ready,
        false,
        &role,
        &owner_file,
    )
}

/// 只读预检：WorkBuddy 桌面端切到该账号是否会放行（与执行共用同一判定，不写盘）。
pub fn desktop_switch_precheck(
    account: &Value,
    target_is_current_live: bool,
    handoff_ready: bool,
) -> Result<(), String> {
    let role = store::read_renewal_role();
    let owner_file = store::read_owner_file();
    client_switch_path_in(
        account,
        OwnerHolder::WorkBuddy,
        target_is_current_live,
        handoff_ready,
        true,
        &role,
        &owner_file,
    )
    .map(|_| ())
}

fn block_message(block: RtBlock) -> String {
    gate_block_user_message(block).1
}

/// 读 live 认证文件取回填凭据的账号副本（不发请求、不落盘、不取锁）。
///
/// 只有「同身份 + 明文 + 可读」才返回；envelope / 读不出 / 身份不符 => None。
/// 实现委托 refresh.rs 的唯一 live 解析口径，避免两处各写一份信封判定。
pub fn adopt_live_credentials(account: &Value) -> Option<Value> {
    crate::modules::refresh::adopt_plaintext_live_credentials(account)
}

/// refresh token 明文 sha256 前 16 位小写 hex；无明文时为空串。
pub fn credential_fingerprint_of(account: &Value) -> String {
    store::fingerprint_of(account)
}

/// 切号写入**之前**先落 intent（审计 P1-2）：写回成功但 note 前崩溃时不会留下
/// owner=shift 继续发 RT。previous_live 未验证 => handoff_pending（阻止后续 RT），
/// 已吊销的账号保持 revoked。
pub fn note_switch_intent(previous_live: Option<&Value>) -> io::Result<()> {
    let Some(previous) = previous_live else {
        return Ok(());
    };
    let Some(identity) = resolve_identity(previous) else {
        return Ok(());
    };
    let updated_at = now_ms();
    store::update_owner_file(|accounts| {
        let record = accounts
            .entry(identity.clone())
            .or_insert_with(|| default_record(previous, updated_at));
        if record.owner == OwnerState::Revoked {
            return;
        }
        record.owner = OwnerState::HandoffPending;
        record.updated_at = updated_at;
        record.updated_by = "switch".to_string();
        record.reason = "switch_intent".to_string();
    })?;
    clear_inflight(&identity);
    Ok(())
}

fn resolve_identity(account: &Value) -> Option<String> {
    if let Some(identity) = store::account_key(account) {
        if crate::modules::account::find_account(&identity).is_some() {
            return Some(identity);
        }
    }
    // 导入路径的记录可能还没有稳定 id：按 uid 在账号库里对齐。
    let uid = account.get("uid").and_then(Value::as_str)?.trim();
    if uid.is_empty() {
        return None;
    }
    let found = crate::modules::account::load_accounts()
        .into_iter()
        .find(|stored| stored.get("uid").and_then(Value::as_str) == Some(uid))?;
    store::account_key(&found)
}

fn clear_inflight(identity: &str) {
    store::remove_inflight_marker_for_identity(identity);
}

// ---------------------------------------------------------------------------
// 设备角色（宿主读模型）
// ---------------------------------------------------------------------------

/// 角色默认值投影：双宿主与前端共用同一份形状。
fn defaults_json() -> Value {
    json!({
        "role": "primary",
        "readonlyBlocksRefresh": true,
        "readonlyBlocksCredentialWrites": true,
        "unknownOwnerBlocksRefresh": true,
        "manualBypass": false,
    })
}

pub fn load_renewal_role_with_defaults() -> Value {
    let snapshot = store::read_renewal_role();
    role_payload(&snapshot)
}

fn role_payload(snapshot: &RoleSnapshot) -> Value {
    json!({
        "schemaVersion": 1,
        "role": snapshot.role.as_str(),
        "roleSource": snapshot.role_source,
        "updatedAt": snapshot.updated_at,
        "defaults": defaults_json(),
    })
}

/// 保存本机设备角色。只接受白名单键 role；非法值返回 InvalidInput（不写盘）。
pub fn save_renewal_role(patch: &Value) -> io::Result<Value> {
    let role_text = patch.get("role").and_then(Value::as_str).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "缺少 role（只接受 primary / readonly）",
        )
    })?;
    let role = RenewalRole::parse(role_text).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "role 只接受 primary / readonly",
        )
    })?;
    let snapshot = store::write_renewal_role(role)?;
    Ok(role_payload(&snapshot))
}

// ---------------------------------------------------------------------------
// 只读复判（持 credentials.lock 期间调用，绝不写盘、绝不取任何锁）
// ---------------------------------------------------------------------------

/// 锁内复判：只读 owner / inflight 文件，不写迁移证据、不写 gate-events、不写 inflight。
///
/// 锁序硬约束（AGENTS.md 第 4 节 / auth_file/sync.rs 文件头）：持 credentials.lock 期间
/// 不得再获取任何其它锁。因此本函数只做无锁的原子读（文件是整份 rename，读一致），
/// 供 refresh.rs 在「已写 inflight、已拿 credentials.lock、构造请求之前」复判。
/// 锁外预判 [@@gate_rt_request@@] 已经完成 owner 迁移与事件记录。
pub fn check_rt_request_readonly(account: &Value, own_attempt: Option<&str>) -> RtGateDecision {
    let role = store::read_renewal_role();
    if role.role == RenewalRole::ReadOnly {
        return RtGateDecision::Block(RtBlock::ReadOnlyDevice);
    }
    let Some(identity) = store::account_key(account) else {
        return RtGateDecision::Block(RtBlock::OwnerUnknown);
    };
    // 残留 marker 的只读判定：忽略本次自己的 attempt；其它新鲜 marker 是正常并发
    // （request_in_progress）；过期 marker 只有在「盘上凭据指纹已前进」时才算已对账，
    // 否则 fail closed。本函数不写盘、不取锁。
    if let Some(evaluation) = reconcile_marker(&identity, account, own_attempt, false) {
        return evaluation.decision;
    }
    let accounts = match store::read_owner_file() {
        OwnerFileState::Missing => return RtGateDecision::Block(RtBlock::MigrationRequired),
        OwnerFileState::Unavailable => {
            return RtGateDecision::Block(RtBlock::OwnerStateUnavailable)
        }
        OwnerFileState::Loaded(accounts) => accounts,
    };
    let Some(record) = accounts.get(&identity) else {
        return RtGateDecision::Block(RtBlock::OwnerUnknown);
    };
    match record.owner {
        OwnerState::Shift => {
            let fingerprint = store::fingerprint_of(account);
            if fingerprint.is_empty() || record.fingerprint != fingerprint {
                RtGateDecision::Block(RtBlock::GenerationMismatch)
            } else {
                RtGateDecision::Allow {
                    generation: record.generation,
                }
            }
        }
        OwnerState::OfficialClient => RtGateDecision::Block(RtBlock::OfficialClientOwned),
        OwnerState::HandoffPending => RtGateDecision::Block(RtBlock::HandoffPending),
        OwnerState::Unknown => RtGateDecision::Block(RtBlock::OwnerUnknown),
        OwnerState::ResponseUnknown => RtGateDecision::Block(RtBlock::ResponseUnknown),
        OwnerState::Revoked => RtGateDecision::Block(RtBlock::Revoked),
    }
}

// ---------------------------------------------------------------------------
// 所有权快照（宿主读模型）
// ---------------------------------------------------------------------------

/// 当前设备角色 + 每账号 owner / 代次 / 是否允许续期的只读快照。
///
/// 只读：绝不写盘、绝不发请求、绝不推进代次；账号 id 用账号库稳定 id，
/// 不含 uid / email / token。
pub fn renewal_ownership_snapshot() -> Value {
    renewal_ownership_snapshot_with_ide_uids(
        crate::modules::codebuddy_cn_ide::active_cn_ide_uid(),
        crate::modules::codebuddy_ide::active_intl_ide_uid(),
    )
}

/// [`renewal_ownership_snapshot`] 的可测内核：IDE 当前登录 uid 由调用方注入。
///
/// 生产走 [`renewal_ownership_snapshot`] 只读一次真实 IDE 登录态；单测必须传桩，
/// 不能读本机真实 IDE secret——Windows 上 DPAPI 对同用户进程可解，装了 CodeBuddy CN
/// 且已登录的开发机会读到真实 uid，令「IDE 当前登录 = 账号」的断言随环境漂移。
pub(super) fn renewal_ownership_snapshot_with_ide_uids(
    cn_ide_uid: Option<String>,
    ai_ide_uid: Option<String>,
) -> Value {
    let role = store::read_renewal_role();
    let owner_file = store::read_owner_file();
    let accounts = crate::modules::account::load_accounts();
    // 每个档位只读一次客户端 live：逐账号读会把同一个文件读 N 遍，也会让「A 看到的 live
    // 与 B 看到的 live」不是同一时刻。这份根只用于两件只读投影，不参与闸门判定：
    // `live`（界面区分「正在使用」与「切走后待恢复」）和 `handoffClaimable`
    // （与 adopt 同一放行条件，见下方）。
    let mut live_by_variant: std::collections::HashMap<&'static str, Option<Value>> =
        std::collections::HashMap::new();
    // CodeBuddy IDE 当前登录 uid（每档只读一次）：用于把「IDE 正在使用」并入 `live`。
    let ide_live_by_variant: std::collections::HashMap<&'static str, Option<String>> =
        [("cn", cn_ide_uid), ("ai", ai_ide_uid)]
            .into_iter()
            .collect();
    let entries: Vec<Value> = accounts
        .iter()
        .map(|account| {
            let variant = crate::modules::account::variant_of(account);
            let live_root = live_by_variant
                .entry(variant.as_str())
                .or_insert_with(|| crate::modules::auth_file::read_auth_file(variant));
            let wb_live = live_root
                .as_ref()
                .is_some_and(|root| crate::modules::auth_file::same_account(account, root));
            // `handoffClaimable` 与 `adopt_plaintext_live_credentials` 同真假：
            // live 同账号 + 明文 access token 且非信封。不看角色 / owner / 客户端进程
            // （只读、已吊销、进程未退出由 `claim_shift_handoff` 另拒）。
            // 文件缺失或损坏时 `read_auth_file` 收成 None（与 adopt 读不出文件同为 false）；
            // 身份不符、信封、取不到 access token 由同一份判定函数返回 false。
            // 每档位仍只读一次 live 文件。
            let handoff_claimable = live_root.as_ref().is_some_and(|root| {
                crate::modules::refresh::live_root_has_plaintext_credentials(account, root)
            });
            // IDE 侧的只读投影：当前登录 uid + 该账号是否有可用 IDE 快照。
            let uid = account
                .get("uid")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let ide_live = !uid.is_empty()
                && ide_live_by_variant
                    .get(variant.as_str())
                    .and_then(|current| current.as_deref())
                    .is_some_and(|current| current == uid);
            let ide_flavor = match variant {
                crate::modules::variant::WbVariant::Cn => {
                    crate::modules::vscode_cn_inject::CodeBuddyIdeFlavor::Cn
                }
                crate::modules::variant::WbVariant::Ai => {
                    crate::modules::vscode_cn_inject::CodeBuddyIdeFlavor::Intl
                }
            };
            let ide_snapshot_available =
                crate::modules::vscode_cn_inject::handoff::is_available(ide_flavor, account);
            snapshot_entry(
                account,
                &role,
                &owner_file,
                wb_live,
                ide_live,
                handoff_claimable,
                ide_snapshot_available,
            )
        })
        .collect();
    json!({
        "role": role.role.as_str(),
        "roleSource": role.role_source,
        "accounts": entries,
        "inflightCount": store::inflight_marker_count(),
        "defaults": defaults_json(),
    })
}

fn snapshot_entry(
    account: &Value,
    role: &RoleSnapshot,
    owner_file: &OwnerFileState,
    wb_live: bool,
    ide_live: bool,
    handoff_claimable: bool,
    ide_snapshot_available: bool,
) -> Value {
    // `live` 是「官方客户端（桌面端或 IDE）当前登录的就是这个账号」的兼容投影。
    let live = wb_live || ide_live;
    let identity = store::account_key(account).unwrap_or_default();
    // 条目所属档位：宿主列表与顶部续期条只展示一个档位，横幅计数必须按它过滤，
    // 否则国内版页头会把国际版账号的「官方客户端持有」也数进来。
    let variant = crate::modules::account::variant_of(account);
    let record = match owner_file {
        OwnerFileState::Loaded(accounts) => accounts.get(&identity),
        _ => None,
    };
    // v1 兼容字段一律由槽派生（slot 是唯一真相）。
    let mirror = record.map(|record| record.slots.legacy_mirror());
    let (owner, generation, updated_at, updated_by, rt_jti_prefix, holder) = match mirror.as_ref() {
        Some(mirror) => (
            mirror.owner.as_str(),
            mirror.generation,
            mirror.updated_at,
            mirror.updated_by.as_str(),
            mirror.rt_jti_prefix.as_str(),
            mirror.holder,
        ),
        None => ("unknown", 0, 0, "unknown", "", None),
    };
    let blocked = snapshot_block(account, role, owner_file, record);
    // 这里只下发恢复**步骤**，不再拼 `标题：步骤`：账号卡已经把标题（徽标）与原因
    // （机器码映射）分开渲染，拼在一起会出现同一句话重复三遍（实机 2026-12-10 截图）。
    let (reason, mut recovery) = match blocked {
        Some(block) => (block.code().to_string(), block.recovery().to_string()),
        None => ("allowed".to_string(), String::new()),
    };
    // 有登录态快照的官方客户端可以直接切回：不要再让用户去「安全交接 / OAuth」。
    let wb_snapshot_available = super::handoff::is_available(account);
    let handoff_available = wb_snapshot_available || ide_snapshot_available;
    if handoff_available && owner == "official_client" && !live {
        recovery = "已保存客户端登录态快照：切回时按快照恢复，无需重新授权。".to_string();
    }
    // 客户端正在用的就是这个账号：一切正常，只是本机不续期。
    if live && owner == "official_client" {
        recovery = "本机不会为它续期；需要切走时直接切号即可。".to_string();
    }
    // IDE 持有且既非 live 又无可用快照：安全交接只认 WorkBuddy 桌面认证文件，对 IDE 账号
    // 必然失败，所以要给出 IDE 专属恢复路径（不是「退出官方客户端再安全交接」）。
    if holder == Some(OwnerHolder::CodeBuddyIde)
        && owner == "official_client"
        && !live
        && !handoff_available
    {
        recovery = "该账号由 CodeBuddy IDE 持有，且本机没有可用的登录态快照：请在 WorkBuddy Shift 中重新登录（OAuth）一次后再切换。".to_string();
    }
    // 逐客户端切号预检：与切号执行路径共用同一判定（只读、不写盘），供前端弹窗打开即
    // 禁用「确认切换」并显示准确原因，不必等点击后才知道被拦。
    let workbuddy_gate = client_switch_path_in(
        account,
        OwnerHolder::WorkBuddy,
        wb_live,
        wb_snapshot_available,
        true,
        role,
        owner_file,
    );
    let ide_gate = client_switch_path_in(
        account,
        OwnerHolder::CodeBuddyIde,
        ide_live,
        ide_snapshot_available,
        false,
        role,
        owner_file,
    );
    json!({
        "accountId": identity,
        // 条目所属档位（`cn` / `ai`）：前端顶部续期条按当前档位过滤计数。
        "variant": variant.as_str(),
        "owner": owner,
        "holder": holder.map(OwnerHolder::as_str),
        "generation": generation,
        "allowed": blocked.is_none(),
        "reason": reason,
        "recovery": recovery,
        "handoffAvailable": handoff_available,
        // 官方客户端（WorkBuddy 桌面端或 CodeBuddy IDE）当前 live 的就是这个账号
        // （界面据此区分「正在使用」与「切走后待恢复」）。
        "live": live,
        // 当前能否安全交接。口径见 `renewal_ownership_snapshot`：只表示 live 明文可 adopt，
        // 不表示角色允许、owner 允许、或官方客户端已经退出。旧前端不认识这个键，忽略即可。
        "handoffClaimable": handoff_claimable,
        // 逐客户端切号预检（只读）：`allowed=false` 时 `message` 是可直接展示的中文原因。
        "switch": {
            "workbuddy": {
                "allowed": workbuddy_gate.is_ok(),
                "message": workbuddy_gate.err(),
            },
            "codebuddy_ide": {
                "allowed": ide_gate.is_ok(),
                "message": ide_gate.err(),
            },
        },
        "updatedAt": updated_at,
        "updatedBy": updated_by,
        "rtJtiPrefix": rt_jti_prefix,
    })
}

fn snapshot_block(
    account: &Value,
    role: &RoleSnapshot,
    owner_file: &OwnerFileState,
    record: Option<&OwnerRecord>,
) -> Option<RtBlock> {
    if role.role == RenewalRole::ReadOnly {
        return Some(RtBlock::ReadOnlyDevice);
    }
    match owner_file {
        OwnerFileState::Missing => return Some(RtBlock::MigrationRequired),
        OwnerFileState::Unavailable => return Some(RtBlock::OwnerStateUnavailable),
        OwnerFileState::Loaded(_) => {}
    }
    let identity = store::account_key(account)?;
    match store::read_inflight_marker(&identity) {
        InflightMarkerState::Missing => {}
        InflightMarkerState::Unavailable => return Some(RtBlock::ResponseUnknown),
        InflightMarkerState::Present(marker) => {
            let age_ms = now_ms().saturating_sub(marker.started_at);
            return Some(
                if marker.started_at > 0 && age_ms.abs() <= REQUEST_IN_PROGRESS_WINDOW_MS {
                    RtBlock::RequestInProgress
                } else {
                    RtBlock::ResponseUnknown
                },
            );
        }
    }
    let Some(record) = record else {
        return Some(RtBlock::OwnerUnknown);
    };
    // Shift 续期只看 shift 槽（客户端槽互不影响）。
    match record.slots.shift.state {
        SlotState::Shift => {
            let fingerprint = store::fingerprint_of(account);
            if fingerprint.is_empty() || record.slots.shift.fingerprint != fingerprint {
                Some(RtBlock::GenerationMismatch)
            } else {
                None
            }
        }
        SlotState::OfficialClient => Some(RtBlock::OfficialClientOwned),
        SlotState::Absent => {
            if record.slots.workbuddy.state == SlotState::HandoffPending
                || record.slots.codebuddy_ide.state == SlotState::HandoffPending
            {
                Some(RtBlock::HandoffPending)
            } else {
                Some(RtBlock::OfficialClientOwned)
            }
        }
        SlotState::HandoffPending => Some(RtBlock::HandoffPending),
        SlotState::Unknown => Some(RtBlock::OwnerUnknown),
        SlotState::ResponseUnknown => Some(RtBlock::ResponseUnknown),
        SlotState::Revoked => Some(RtBlock::Revoked),
    }
}

// ---------------------------------------------------------------------------
// 安全交接
// ---------------------------------------------------------------------------

/// 安全交接：官方客户端已退出、live 明文可验证时，把凭据接管给 Shift（adopt 新一代，
/// 不发 HTTP）。只允许 primary 设备；envelope / 无法验证 => 拒绝并给 OAuth 步骤。
pub fn claim_shift_handoff(account_id: &str) -> Result<Value, String> {
    let role = store::read_renewal_role();
    if role.role == RenewalRole::ReadOnly {
        return Err(block_message(RtBlock::ReadOnlyDevice));
    }
    let account = crate::modules::account::find_account(account_id)
        .ok_or_else(|| "账号不存在（可能已被删除）".to_string())?;
    match owner_state_lookup(&account) {
        OwnerLookup::State(OwnerState::Revoked) => {
            return Err(block_message(RtBlock::Revoked));
        }
        OwnerLookup::Unavailable => {
            return Err(block_message(RtBlock::OwnerStateUnavailable));
        }
        _ => {}
    }
    // 官方客户端仍在跑时不允许交接：此时 live 可能被客户端随时改写，adopt 出来的
    // 代次不可信。单测里不做真实进程探测（与 refresh.rs 的 active-client 用例同口径）。
    #[cfg(not(test))]
    {
        let variant = crate::modules::account::variant_of(&account);
        if crate::modules::process::is_workbuddy_running(variant) {
            return Err(
                "官方客户端仍在运行：请先在官方客户端退出登录并确认进程已退出，再执行安全交接。"
                    .to_string(),
            );
        }
    }
    let adopted = crate::modules::refresh::adopt_plaintext_live_credentials(&account).ok_or_else(
        || {
            "无法从官方客户端认证文件验证新的明文凭据（加密信封 / 文件不可读 / 身份不符）。请重新登录（OAuth）一次完成安全交接。".to_string()
        },
    )?;
    crate::modules::account::upsert_account(&adopted)
        .map_err(|error| format!("交接结果写回账号库失败：{error}"))?;
    let identity = store::account_key(&adopted)
        .ok_or_else(|| "账号缺少 id/uid，无法记录交接结果".to_string())?;
    let fingerprint = store::fingerprint_of(&adopted);
    let jti = store::rt_jti_prefix(&adopted);
    let updated_at = now_ms();
    let mut next_generation = 1_u64;
    store::update_owner_file(|accounts| {
        let record = accounts
            .entry(identity.clone())
            .or_insert_with(|| default_record(&adopted, updated_at));
        // 注意：旧 shift 槽 revoked 表示「同一 family 被上游拒绝」；这里接管的是 WorkBuddy
        // live 里**新验证过的明文 family**（不同族），允许写入 shift 槽并按新族恢复。
        next_generation = record
            .slots
            .shift
            .generation
            .max(record.slots.workbuddy.generation)
            .saturating_add(1)
            .max(1);
        // 桌面端明文 live 这份 family 交给 Shift：shift 槽持有；workbuddy 槽清空；
        // codebuddy_ide 槽与其快照完全不动。
        record.slots.workbuddy = SlotRecord::absent();
        record.slots.shift = SlotRecord {
            state: SlotState::Shift,
            generation: next_generation,
            fingerprint: fingerprint.clone(),
            rt_jti_prefix: jti.clone(),
            updated_at,
            updated_by: "handoff".to_string(),
            reason: "handoff_claim".to_string(),
        };
    })
    .map_err(|error| format!("交接结果写回所有权状态失败：{error}"))?;
    clear_inflight(&identity);
    Ok(json!({
        "accountId": identity,
        "owner": OwnerState::Shift.as_str(),
        "generation": next_generation,
        "allowed": true,
        "reason": "allowed",
        "recovery": "",
        "updatedAt": updated_at,
        "updatedBy": "handoff",
        "rtJtiPrefix": jti,
        "defaults": defaults_json(),
    }))
}

// ---------------------------------------------------------------------------
// 单测辅助（生产不编译）
// ---------------------------------------------------------------------------

/// 在**当前沙箱**把账号写成任意 owner 状态、generation=1、fingerprint=当前 RT 指纹。
///
/// 只供单测构造 revoked / handoff_pending 等阻断现场；生产路径不经过这里。
#[cfg(test)]
pub(crate) fn seed_owner_state_for_test(account: &Value, owner: OwnerState) {
    let Some(identity) = store::account_key(account) else {
        panic!("seed_owner_state_for_test: 账号缺少 id/uid");
    };
    let updated_at = now_ms();
    let fingerprint = store::fingerprint_of(account);
    let jti = store::rt_jti_prefix(account);
    store::update_owner_file(move |accounts| {
        accounts.insert(
            identity,
            OwnerRecord::from_legacy_fields(
                owner,
                None,
                1,
                &fingerprint,
                &jti,
                updated_at,
                "test_seed",
                "test_seed",
            ),
        );
    })
    .expect("seed_owner_state_for_test: 写 owner 文件失败");
}

/// 在**当前沙箱**把账号写成 owner=Shift、generation=1、fingerprint=当前 RT 指纹。
///
/// credits / travel / checkin / official_usage 等集成测试若要走真实刷新分支，必须先
/// seed；否则契约的「owner 缺失=迁移阻断」会让它们 0 HTTP。只写测试沙箱文件。
#[cfg(test)]
pub(crate) fn seed_owner_shift_for_test(account: &Value) {
    let Some(identity) = store::account_key(account) else {
        panic!("seed_owner_shift_for_test: 账号缺少 id/uid");
    };
    let updated_at = now_ms();
    let fingerprint = store::fingerprint_of(account);
    let jti = store::rt_jti_prefix(account);
    store::update_owner_file(move |accounts| {
        accounts.insert(
            identity,
            OwnerRecord::from_legacy_fields(
                OwnerState::Shift,
                None,
                1,
                &fingerprint,
                &jti,
                updated_at,
                "test_seed",
                "test_seed",
            ),
        );
    })
    .expect("seed_owner_shift_for_test: 写 owner 文件失败");
}
