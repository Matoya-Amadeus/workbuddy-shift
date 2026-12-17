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
    self, BeginInflightError, InflightMarkerState, OwnerFileState, OwnerRecord, OwnerState,
    RenewalRole, RoleSnapshot,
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
    // 2. owner 状态判定。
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
    let generation = record.generation;
    match record.owner {
        OwnerState::Revoked => blocked(RtBlock::Revoked, "revoked", generation),
        OwnerState::ResponseUnknown => {
            blocked(RtBlock::ResponseUnknown, "response_unknown", generation)
        }
        OwnerState::HandoffPending => {
            blocked(RtBlock::HandoffPending, "handoff_pending", generation)
        }
        OwnerState::OfficialClient => {
            blocked(RtBlock::OfficialClientOwned, "official_client", generation)
        }
        OwnerState::Unknown => blocked(RtBlock::OwnerUnknown, "unknown", generation),
        OwnerState::Shift => {
            let fingerprint = store::fingerprint_of(account);
            if fingerprint.is_empty() || record.fingerprint != fingerprint {
                return blocked(RtBlock::GenerationMismatch, "shift", generation);
            }
            // 既有 account_active_in_client 检查（Q23），Manual 与自动同规则。
            if crate::modules::refresh::account_active_in_client(account) {
                let persisted = store::update_owner_file(|accounts| {
                    if let Some(record) = accounts.get_mut(&identity) {
                        record.owner = OwnerState::OfficialClient;
                        record.updated_at = now_ms();
                        record.updated_by = "gate_transition".to_string();
                        record.reason = "active_client".to_string();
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

fn default_record(account: &Value, updated_at: i64) -> OwnerRecord {
    OwnerRecord {
        owner: OwnerState::Unknown,
        generation: 0,
        fingerprint: store::fingerprint_of(account),
        updated_at,
        updated_by: "gate_transition".to_string(),
        reason: String::new(),
        rt_jti_prefix: store::rt_jti_prefix(account),
    }
}

/// 刷新成功且**已持久化**：owner=shift、generation 单调 +1、fingerprint=新 RT。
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
        if record.owner == OwnerState::Revoked {
            // 吊销粘性：只有 OAuth 重登能清除。
            next_generation = record.generation;
            return;
        }
        next_generation = previous_generation
            .saturating_add(1)
            .max(record.generation.saturating_add(1))
            .max(1);
        record.owner = OwnerState::Shift;
        record.generation = next_generation;
        record.fingerprint = fingerprint.clone();
        record.updated_at = updated_at;
        record.updated_by = "refresh".to_string();
        record.reason = "refresh_ok".to_string();
        record.rt_jti_prefix = jti.clone();
    })
    .map_err(|error| format!("凭据所有者状态写入失败：{error}"))?;
    Ok(next_generation)
}

/// 刷新分类为 revoked（12153 / invalid_grant）：owner=revoked，generation 不变，粘性。
pub fn record_refresh_revoked(account: &Value) -> Result<(), String> {
    let identity =
        store::account_key(account).ok_or_else(|| "账号缺少 id/uid，无法记录吊销".to_string())?;
    let fingerprint = store::fingerprint_of(account);
    let updated_at = now_ms();
    store::update_owner_file(|accounts| {
        let record = accounts
            .entry(identity.clone())
            .or_insert_with(|| default_record(account, updated_at));
        record.owner = OwnerState::Revoked;
        record.fingerprint = fingerprint.clone();
        record.updated_at = updated_at;
        record.updated_by = "refresh".to_string();
        record.reason = "revoked".to_string();
    })
    .map_err(|error| format!("凭据所有者状态写入失败：{error}"))
}

/// 请求结果未知（超时 / 响应丢失 / 写回失败）：owner=response_unknown，保留 inflight。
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
        if record.owner == OwnerState::Revoked {
            return;
        }
        record.owner = OwnerState::ResponseUnknown;
        record.fingerprint = fingerprint.clone();
        record.updated_at = updated_at;
        record.updated_by = "refresh".to_string();
        record.reason = reason.clone();
    })
    .map_err(|error| format!("凭据所有者状态写入失败：{error}"))
}

/// OAuth 扫码重登 / 新增成功：owner=shift、generation=1、清 revoked。
/// 这是**唯一**清除 revoked 的路径。
pub fn note_oauth_relogin(saved: &Value) -> io::Result<()> {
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
        record.owner = OwnerState::Shift;
        record.generation = 1;
        record.fingerprint = fingerprint.clone();
        record.updated_at = updated_at;
        record.updated_by = "oauth_relogin".to_string();
        record.reason = "oauth_relogin".to_string();
        record.rt_jti_prefix = jti.clone();
    })?;
    clear_inflight(&identity);
    // 重登产生的是新一代：旧快照里的令牌已被服务端取代，留着只会在下次切回时被误用。
    super::handoff::forget(saved);
    Ok(())
}

/// 切号结果：target 已写进官方客户端 => official_client（保留 generation/fingerprint
/// 作为「客户端已接管的已知代次」）；切换离开的 live 账号按交接是否可验证标记。
pub fn note_switch_outcome(
    target: &Value,
    previous_live: Option<&Value>,
    previous_live_credentials_verified: bool,
) -> io::Result<()> {
    let updated_at = now_ms();
    // 每条更新自带「种子账号」：`or_insert_with` 新建记录时必须按**自己那条**算指纹与 jti。
    // 旧实现统一拿 target 当种子，previous_live 的新记录会带上 target 的 RT 指纹
    // （实测现场：两个不同账号的 fingerprint / rtJtiPrefix 完全相同），该账号此后一律判
    // `generation_mismatch` 永久无法续期，诊断包里的 jti 也指向错误账号。
    let mut updates: Vec<(String, OwnerState, bool, &Value, String)> = Vec::new();
    if let Some(identity) = store::account_key(target) {
        updates.push((
            identity,
            OwnerState::OfficialClient,
            true,
            target,
            String::new(),
        ));
    }
    if let Some(previous) = previous_live {
        if let Some(identity) = resolve_identity(previous) {
            let owner = if previous_live_credentials_verified {
                OwnerState::OfficialClient
            } else {
                OwnerState::HandoffPending
            };
            // 已验证交接：账号库里这一条就是 adopt 到的「交接时那一代」。把指纹登记下来，
            // 切回时 `claim_back_ownership` 才能证明「这一代自交接后没被轮换过」而放行；
            // 不登记的话记录里仍是 adopt 之前的旧指纹，切回永远判不一致、只能 OAuth。
            //
            // 未验证交接（信封 / 读不出）不登记：我们拿不到客户端那一代，不能假装知道。
            let handoff_fingerprint = if previous_live_credentials_verified {
                crate::modules::account::find_account(&identity)
                    .map(|record| store::fingerprint_of(&record))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            updates.push((identity, owner, false, previous, handoff_fingerprint));
        }
    }
    if updates.is_empty() {
        return Ok(());
    }
    store::update_owner_file(|accounts| {
        for (identity, owner, keep_fingerprint, seed, handoff_fingerprint) in &updates {
            let record = accounts
                .entry(identity.clone())
                .or_insert_with(|| default_record(seed, updated_at));
            // 吊销粘性：切换不得把 revoked 洗成 official_client / handoff_pending
            // （只有 OAuth 重登能清除 revoked）。
            if record.owner == OwnerState::Revoked {
                continue;
            }
            record.owner = *owner;
            record.updated_at = updated_at;
            record.updated_by = "switch".to_string();
            record.reason = "switch".to_string();
            if !handoff_fingerprint.is_empty() {
                // 交接登记：覆盖为「交出去的那一代」，切回时按它做指纹校验。
                record.fingerprint = handoff_fingerprint.clone();
            } else if *keep_fingerprint && record.fingerprint.is_empty() {
                // 保留已知代次：客户端接管的可能正是这一代。
                record.fingerprint = store::fingerprint_of(seed);
            }
        }
    })?;
    for (identity, _, _, _, _) in updates {
        clear_inflight(&identity);
    }
    Ok(())
}

/// 切走时已保存客户端登录态快照：把 `handoff_pending` 改判 `official_client`。
///
/// # 为什么允许
///
/// 快照是客户端自己写下的那一代（逐字节，含信封），切回时原样写回，既不需要 Shift 持有
/// 明文 RT，也不存在「拿旧副本去刷新」的风险。这里只放宽「能不能切回」，**不放宽刷新**：
/// 闸门仍按 `official_client` 禁止 Shift 发 RT。
///
/// 只从 `handoff_pending`（或已是 `official_client`）迁移；`revoked` 保持粘性，只有 OAuth
/// 能清。快照在恢复成功后即被消费，这条记录也就自然失效。
pub fn note_handoff_snapshot(account: &Value) -> Result<(), String> {
    let Some(identity) = store::account_key(account) else {
        return Ok(());
    };
    let updated_at = now_ms();
    store::update_owner_file(|accounts| {
        let Some(record) = accounts.get_mut(&identity) else {
            return;
        };
        if !matches!(
            record.owner,
            OwnerState::HandoffPending | OwnerState::OfficialClient
        ) {
            return;
        }
        record.owner = OwnerState::OfficialClient;
        record.updated_at = updated_at;
        record.updated_by = "switch_handoff".to_string();
        record.reason = "handoff_snapshot".to_string();
    })
    .map_err(|error| format!("凭据所有者状态写入失败：{error}"))
}

/// 导入 export / 备份 / 旧 .info：owner=unknown、generation=0；revoked 保持粘性。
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
        if record.owner == OwnerState::Revoked {
            return;
        }
        record.owner = OwnerState::Unknown;
        record.generation = 0;
        record.updated_at = updated_at;
        record.updated_by = "import".to_string();
        record.reason = "import".to_string();
        record.rt_jti_prefix = store::rt_jti_prefix(&imported);
    });
    if let Err(error) = result {
        eprintln!("[credential-owner] 导入账号的所有权状态写入失败：{error}");
    }
}

/// 从官方 live 导入：owner=official_client（客户端已持有），generation 保持，缺失时 1。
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
        // 不覆盖 revoked：吊销粘性，只有 OAuth 能清。
        if record.owner == OwnerState::Revoked {
            return;
        }
        record.owner = OwnerState::OfficialClient;
        if record.generation == 0 {
            record.generation = 1;
        }
        record.fingerprint = fingerprint.clone();
        record.updated_at = updated_at;
        record.updated_by = "import".to_string();
        record.reason = "import_local".to_string();
        record.rt_jti_prefix = jti.clone();
    })?;
    clear_inflight(&identity);
    Ok(())
}

/// 从官方客户端只读接回（ISS-10 决策 #13）：把 `revoked` / `handoff_pending` 的 owner
/// 转到 `official_client`。
///
/// # 为什么这里允许覆盖 revoked（AGENTS.md 第 9 节四件事）
///
/// 1. **理由**：被吊销 / 交接中的账号，用户后来在官方客户端重新登录，客户端手上已有
///    这一代新凭据。Shift 只读接回即可恢复切号与展示，不必再强制手工 OAuth。调用方
///    （refresh.rs 的 `try_adopt_revoked_from_client`）已先做「同 uid + live 代次更新 +
///    可解明文」三条校验；跨 uid / 信封 / 不更新一律不会走到这里。
/// 2. **影响**：接回后闸门仍按 `official_client` 阻断主动 RT 刷新（客户端持有凭据，
///    Shift 不抢刷），凭据只用于切号与展示。本函数不做身份复核，身份责任在调用方——
///    若校验被绕过，跨账号接回会把 A 的凭据写进 B。
/// 3. **后续计划**：长期保留。将来若引入「服务端会话有效性」独立校验，接回是否仍由
///    客户端凭据证明，需重新评估。
/// 4. **登记位置**：本函数注释 + AGENTS.md 第 9 节例外索引；revoked 粘性的其余清除路径
///    仍是 OAuth 重登（`note_oauth_relogin`）。
///
/// 代次沿用记录已知值（缺失 0 → 1），fingerprint / jti 刷新为当前 RT 指纹。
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
        record.owner = OwnerState::OfficialClient;
        if record.generation == 0 {
            record.generation = 1;
        }
        record.fingerprint = fingerprint.clone();
        record.updated_at = updated_at;
        record.updated_by = "adopt_from_client".to_string();
        record.reason = "adopted_from_client".to_string();
        record.rt_jti_prefix = jti.clone();
    })
    .map_err(|e| format!("凭据所有者状态写入失败：{e}"))?;
    clear_inflight(&identity);
    // 客户端当前就在用这个账号：live 才是最新一代，旧快照已无意义。
    super::handoff::forget(saved);
    Ok(())
}

/// `live 已被官方客户端轮换，但本工具拿不到这一代明文` 的证据迁移。
///
/// # 为什么必须做
///
/// 信封 live（WorkBuddy 5.6+）下 adopt 拿不到 refresh token，账号库里那一代大概率已被
/// 服务端消费。若 owner 仍是 `shift`，闸门按旧指纹判「代次一致」放行，下一次续期就发一条
/// 死 RT，得到 12153 → `revoked`（粘性，只有 OAuth 能清）。实测现场：账号 12-08 21:49
/// 续期成功、12-09 00:46 变 1153 revoked，中间本工具没有任何写回。
///
/// 这里只把 owner 改判成 `official_client` 并保留 generation / fingerprint（它们代表
/// 「本工具最后已知的一代」）：不发请求、不改账号库、不动 revoked / handoff_pending。
pub fn note_live_rotated(account: &Value) -> Result<(), String> {
    let Some(identity) = store::account_key(account) else {
        return Ok(());
    };
    let updated_at = now_ms();
    store::update_owner_file(|accounts| {
        let Some(record) = accounts.get_mut(&identity) else {
            return;
        };
        // 只在「本机是所有者」时改判：revoked 只有 OAuth 能清，交接中要用户确认。
        if record.owner != OwnerState::Shift {
            return;
        }
        record.owner = OwnerState::OfficialClient;
        record.updated_at = updated_at;
        record.updated_by = "live_rotated".to_string();
        record.reason = "live_rotated".to_string();
    })
    .map_err(|error| format!("凭据所有者状态写入失败：{error}"))
}

/// 客户端已不再使用该账号（live 缺失或指向别的 uid）时，把所有权收回本工具。
///
/// 只接 `official_client` / `handoff_pending`，且要求记录里的指纹与账号库当前 RT 一致
/// （证明手上这条就是最后登记的那一代）。`revoked` 不在此列：那是服务端已拒绝，本地
/// 收回只会再撞一次 12153。
pub fn claim_back_ownership(account: &Value) -> Result<(), String> {
    let Some(identity) = store::account_key(account) else {
        return Ok(());
    };
    // 有可用登录态快照的账号不能收回：账号库里这条明文 RT 大概率是「交接那一代」之前
    // 的旧副本，一旦 owner=shift，下一次续期就会拿它去刷，正是 #88 的 12153 现场。
    // 切回时走 `handoff::restore_for_switch`（原样写回客户端自己的那一代），不放宽刷新。
    if super::handoff::is_available(account) {
        return Err("已保存客户端登录态快照：切回时按快照恢复，不能收回所有权".to_string());
    }
    let fingerprint = store::fingerprint_of(account);
    if fingerprint.is_empty() {
        return Err("本机没有明文 refresh token，不能收回所有权（请走交接或 OAuth）".to_string());
    }
    // 注意不能复用 `shift_fingerprint_matches`：它要求 `owner == Shift`，而这里正要
    // 从 official_client / handoff_pending 收回，按那个口径会永远返回 false。
    let registered = match store::read_owner_file() {
        OwnerFileState::Loaded(accounts) => accounts.get(&identity).map(|r| r.fingerprint.clone()),
        _ => None,
    };
    if registered.as_deref() != Some(fingerprint.as_str()) {
        return Err("本机手上这一代未登记，不能收回所有权（请走交接或 OAuth）".to_string());
    }
    let updated_at = now_ms();
    store::update_owner_file(|accounts| {
        let Some(record) = accounts.get_mut(&identity) else {
            return;
        };
        if !matches!(
            record.owner,
            OwnerState::OfficialClient | OwnerState::HandoffPending
        ) {
            return;
        }
        record.generation = record.generation.saturating_add(1).max(1);
        record.owner = OwnerState::Shift;
        record.updated_at = updated_at;
        record.updated_by = "claim_back".to_string();
        record.reason = "client_released".to_string();
    })
    .map_err(|error| format!("凭据所有者状态写入失败：{error}"))?;
    clear_inflight(&identity);
    Ok(())
}

/// 切号前置：只对「交接已验证」的 `official_client` 尝试收回所有权。
///
/// 返回是否真的收回。`handoff_pending`（信封 live / 交接未验证）**不收回**：我们拿不到
/// 客户端交接出去的那一代，写回账号库里的旧 RT 可能已被轮换，切回会直接把整族撞吊销；
/// 这类账号仍然只能走安全交接或 OAuth。
pub fn claim_back_for_switch(account: &Value) -> bool {
    if owner_state_lookup(account) != OwnerLookup::State(OwnerState::OfficialClient) {
        return false;
    }
    claim_back_ownership(account).is_ok()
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
pub fn switch_precondition_with_handoff(
    account: &Value,
    target_is_current_live: bool,
    handoff_ready: bool,
) -> Result<(), String> {
    let role = store::read_renewal_role();
    if role.role == RenewalRole::ReadOnly {
        return Err(block_message(RtBlock::ReadOnlyDevice));
    }
    match owner_state_lookup(account) {
        OwnerLookup::State(OwnerState::Shift) => {
            // shift 只代表“本机是所有者”，不代表**手里这条快照**就是已登记的那一代：
            // 指纹不一致说明账号库被别的程序/备份改过。把这种未证明代次写进官方客户端
            // 会直接造成 issue #88 的形态，因此切号也必须先过代次校验。
            if shift_fingerprint_matches(account) {
                Ok(())
            } else {
                Err(block_message(RtBlock::GenerationMismatch))
            }
        }
        OwnerLookup::State(OwnerState::OfficialClient)
            if target_is_current_live || handoff_ready =>
        {
            Ok(())
        }
        // 交接中但已有可用快照：快照就是这一代的证明，允许按快照切回（不走明文写回）。
        OwnerLookup::State(OwnerState::HandoffPending) if handoff_ready => Ok(()),
        OwnerLookup::State(OwnerState::OfficialClient) => {
            Err(block_message(RtBlock::OfficialClientOwned))
        }
        OwnerLookup::State(OwnerState::Revoked) => Err(block_message(RtBlock::Revoked)),
        OwnerLookup::State(OwnerState::ResponseUnknown) => {
            Err(block_message(RtBlock::ResponseUnknown))
        }
        OwnerLookup::State(OwnerState::HandoffPending) => {
            Err(block_message(RtBlock::HandoffPending))
        }
        OwnerLookup::State(OwnerState::Unknown) => Err(block_message(RtBlock::OwnerUnknown)),
        OwnerLookup::Missing => Err(block_message(RtBlock::MigrationRequired)),
        OwnerLookup::Unavailable => Err(block_message(RtBlock::OwnerStateUnavailable)),
        OwnerLookup::NoIdentity => Err(block_message(RtBlock::OwnerUnknown)),
    }
}

/// 当前账号库里这条记录的 RT 指纹是否等于 owner 记录登记的指纹（shift 前置校验用）。
fn shift_fingerprint_matches(account: &Value) -> bool {
    let Some(identity) = store::account_key(account) else {
        return false;
    };
    let OwnerFileState::Loaded(accounts) = store::read_owner_file() else {
        return false;
    };
    let Some(record) = accounts.get(&identity) else {
        return false;
    };
    if record.owner != OwnerState::Shift {
        return false;
    }
    let fingerprint = store::fingerprint_of(account);
    !fingerprint.is_empty() && record.fingerprint == fingerprint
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
    let role = store::read_renewal_role();
    let owner_file = store::read_owner_file();
    let accounts = crate::modules::account::load_accounts();
    // 每个档位只读一次客户端 live：逐账号读会把同一个文件读 N 遍，也会让「A 看到的 live
    // 与 B 看到的 live」不是同一时刻。这份根只用于两件只读投影，不参与闸门判定：
    // `live`（界面区分「正在使用」与「切走后待恢复」）和 `handoffClaimable`
    // （与 adopt 同一放行条件，见下方）。
    let mut live_by_variant: std::collections::HashMap<&'static str, Option<Value>> =
        std::collections::HashMap::new();
    let entries: Vec<Value> = accounts
        .iter()
        .map(|account| {
            let variant = crate::modules::account::variant_of(account);
            let live_root = live_by_variant
                .entry(variant.as_str())
                .or_insert_with(|| crate::modules::auth_file::read_auth_file(variant));
            let live = live_root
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
            snapshot_entry(account, &role, &owner_file, live, handoff_claimable)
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
    live: bool,
    handoff_claimable: bool,
) -> Value {
    let identity = store::account_key(account).unwrap_or_default();
    let record = match owner_file {
        OwnerFileState::Loaded(accounts) => accounts.get(&identity),
        _ => None,
    };
    let (owner, generation, updated_at, updated_by, rt_jti_prefix) = match record {
        Some(record) => (
            record.owner.as_str(),
            record.generation,
            record.updated_at,
            record.updated_by.as_str(),
            record.rt_jti_prefix.as_str(),
        ),
        None => ("unknown", 0, 0, "unknown", ""),
    };
    let blocked = snapshot_block(account, role, owner_file, record);
    // 这里只下发恢复**步骤**，不再拼 `标题：步骤`：账号卡已经把标题（徽标）与原因
    // （机器码映射）分开渲染，拼在一起会出现同一句话重复三遍（实机 2026-12-10 截图）。
    let (reason, mut recovery) = match blocked {
        Some(block) => (block.code().to_string(), block.recovery().to_string()),
        None => ("allowed".to_string(), String::new()),
    };
    // 有登录态快照的 official_client 可以直接切回：不要再让用户去「安全交接 / OAuth」。
    // 只改恢复文案，不改闸门结论（allowed 仍为 false：Shift 依然不会发 RT）。
    let handoff_available = super::handoff::is_available(account);
    if handoff_available && owner == "official_client" && !live {
        recovery = "已保存客户端登录态快照：切回时按快照恢复，无需重新授权。".to_string();
    }
    // 客户端正在用的就是这个账号：一切正常，只是本机不续期。别让它看起来像故障，
    // 更不要给「重新登录」——用户点它等于把正在用的账号重登一遍。
    if live && owner == "official_client" {
        recovery = "本机不会为它续期；需要切走时直接切号即可。".to_string();
    }
    json!({
        "accountId": identity,
        "owner": owner,
        "generation": generation,
        "allowed": blocked.is_none(),
        "reason": reason,
        "recovery": recovery,
        "handoffAvailable": handoff_available,
        // 客户端当前 live 的就是这个账号（界面据此区分「正在使用」与「切走后待恢复」）。
        "live": live,
        // 当前能否安全交接。口径见 `renewal_ownership_snapshot`：只表示 live 明文可 adopt，
        // 不表示角色允许、owner 允许、或官方客户端已经退出。旧前端不认识这个键，忽略即可。
        "handoffClaimable": handoff_claimable,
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
    match record.owner {
        OwnerState::Shift => {
            let fingerprint = store::fingerprint_of(account);
            if fingerprint.is_empty() || record.fingerprint != fingerprint {
                Some(RtBlock::GenerationMismatch)
            } else {
                None
            }
        }
        OwnerState::OfficialClient => Some(RtBlock::OfficialClientOwned),
        OwnerState::HandoffPending => Some(RtBlock::HandoffPending),
        OwnerState::Unknown => Some(RtBlock::OwnerUnknown),
        OwnerState::ResponseUnknown => Some(RtBlock::ResponseUnknown),
        OwnerState::Revoked => Some(RtBlock::Revoked),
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
        next_generation = record.generation.saturating_add(1).max(1);
        record.owner = OwnerState::Shift;
        record.generation = next_generation;
        record.fingerprint = fingerprint.clone();
        record.updated_at = updated_at;
        record.updated_by = "handoff".to_string();
        record.reason = "handoff_claim".to_string();
        record.rt_jti_prefix = jti.clone();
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
            OwnerRecord {
                owner,
                generation: 1,
                fingerprint: fingerprint.clone(),
                updated_at,
                updated_by: "test_seed".to_string(),
                reason: "test_seed".to_string(),
                rt_jti_prefix: jti.clone(),
            },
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
            OwnerRecord {
                owner: OwnerState::Shift,
                generation: 1,
                fingerprint: fingerprint.clone(),
                updated_at,
                updated_by: "test_seed".to_string(),
                reason: "test_seed".to_string(),
                rt_jti_prefix: jti.clone(),
            },
        );
    })
    .expect("seed_owner_shift_for_test: 写 owner 文件失败");
}
