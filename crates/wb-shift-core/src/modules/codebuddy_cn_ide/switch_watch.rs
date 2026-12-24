//! 切号后观测与自愈（仅 Plaintext 注入 + `restart=true`）。
//!
//! 为什么需要：实测（`20261222T172332`）Plaintext 注入后 61 秒 IDE 收到 401 并自动登出，
//! 旧实现全程零感知，直到下一轮后台任务才在 `error.log` 记 401。这里在切号成功后起一个
//! 后台线程观测 180 秒，发现登出信号时按账号 RT 自愈重注；续期被拒则标 `needs_relogin`
//! 并提醒用户重登。**不自动发起 OAuth、不自动关闭/重启 IDE、日志不写令牌明文**。

use super::*;
use crate::modules::credential_owner;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};

/// 切号后观测窗口：180 秒（实测 401 出现在注入后 61 秒）。
pub(crate) const POST_SWITCH_WATCH_WINDOW_MS: i64 = 180_000;
const POST_SWITCH_POLL_INTERVAL: Duration = Duration::from_secs(3);
/// 单次最多读取的日志增量（防止异常大文件拖慢观测线程）。
const LOG_READ_CHUNK: u64 = 256 * 1024;
/// 日志文件修改时间早于 `started_at_ms` 超过该值视为旧会话文件，跳过历史内容。
const PRE_EXISTING_GRACE_MS: i64 = 5_000;

/// 登出信号来源（日志标记）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LogoutSignal {
    /// 扩展收到 401：`401 code logout current token: …`
    Logout401,
    /// IDE 主进程认证管理器：`session expired logout triggered`
    SessionExpiredLogout,
    /// 主进程登出流程：`Logout started`
    LogoutStarted,
}

impl LogoutSignal {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Logout401 => "logout_401",
            Self::SessionExpiredLogout => "session_expired_logout",
            Self::LogoutStarted => "logout_started",
        }
    }
}

/// 单行日志是否命中登出信号（纯函数，可单测）。
///
/// 只认三类明确标记；`Refresh session failed` / `getSummary failed: status=401` 这类
/// 「失败但可能恢复」的行不当作登出（避免把一次抖动误判为掉线）。
pub(crate) fn logout_signal_in_line(line: &str) -> Option<LogoutSignal> {
    if line.contains("401 code logout") {
        return Some(LogoutSignal::Logout401);
    }
    if line.contains("session expired logout triggered") {
        return Some(LogoutSignal::SessionExpiredLogout);
    }
    if line.contains("Logout started") {
        return Some(LogoutSignal::LogoutStarted);
    }
    None
}

/// 在一段新增日志文本里找第一个命中的登出信号。
pub(crate) fn find_logout_signal(text: &str) -> Option<LogoutSignal> {
    text.lines().find_map(logout_signal_in_line)
}

/// 是否仍在观测窗口内。
pub(crate) fn within_watch_window(started_at_ms: i64, now: i64) -> bool {
    now.saturating_sub(started_at_ms) <= POST_SWITCH_WATCH_WINDOW_MS
}

fn sha8(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().take(4).map(|b| format!("{b:02x}")).collect()
}

/// 明文注入记录的 detail：只含长度与 access_token 摘要前 8 位，**不含任何令牌明文**。
pub(crate) fn plaintext_injection_detail(account: &Value) -> String {
    let at = get_str(account, "access_token").unwrap_or_default();
    let rt = get_str(account, "refresh_token").unwrap_or_default();
    format!(
        "atLen={} atSha8={} rtLen={}",
        at.chars().count(),
        sha8(&at),
        rt.chars().count()
    )
}

/// 记录一次 Plaintext 注入（观测基线，供排查「注入的到底是哪一代」）。
pub(crate) fn record_plaintext_injected(account_id: &str, account: &Value) {
    crate::modules::error_log::record(
        "backend",
        "切号明文注入",
        &format!(
            "accountId={account_id} {}",
            plaintext_injection_detail(account)
        ),
    );
}

/// 自愈时刷新结果（依赖注入边界）。
#[derive(Debug, Clone)]
pub(crate) enum HealRefresh {
    Refreshed(Value),
    Revoked,
    Failed(String),
}

/// 自愈结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HealOutcome {
    /// 刷新成功并已把新一代 secret 重注进 IDE。
    Reinjected {
        token_len: usize,
        token_sha8: String,
    },
    /// 续期被拒（401/invalid_grant）：必须用户重新登录。
    NeedsRelogin { reason: String },
    /// 刷新/重注的暂时失败：不改 `needs_relogin`，只记录。
    Failed { reason: String },
}

/// 自愈编排（依赖注入，纯逻辑可单测）：
/// - 刷新成功且新一代合法 → 调 `reinject` 重注 secret → `Reinjected`；
/// - 刷新被拒 → `NeedsRelogin`（调用方落 `needs_relogin` 标记与提示，不自动重登）；
/// - 刷新失败 / 重注失败 → `Failed`（不标 `needs_relogin`，只记录）。
pub(crate) fn heal_after_logout_with<R, I>(account: &Value, refresh: R, reinject: I) -> HealOutcome
where
    R: FnOnce(&Value) -> HealRefresh,
    I: FnOnce(&Value) -> Result<(), String>,
{
    let old_uid = get_str(account, "uid").unwrap_or_default();
    let old_at = get_str(account, "access_token").unwrap_or_default();
    match refresh(account) {
        HealRefresh::Revoked => HealOutcome::NeedsRelogin {
            reason: "refresh_revoked".to_string(),
        },
        HealRefresh::Failed(reason) => HealOutcome::Failed { reason },
        HealRefresh::Refreshed(fresh) => {
            let new_uid = get_str(&fresh, "uid").unwrap_or_default();
            if !old_uid.is_empty() && !new_uid.is_empty() && old_uid != new_uid {
                return HealOutcome::Failed {
                    reason: "续期结果 uid 不一致".to_string(),
                };
            }
            let at = get_str(&fresh, "access_token").unwrap_or_default();
            if at.trim().is_empty() {
                return HealOutcome::Failed {
                    reason: "续期结果缺少 access_token".to_string(),
                };
            }
            if at == old_at {
                return HealOutcome::Failed {
                    reason: "续期未返回新令牌".to_string(),
                };
            }
            match reinject(&fresh) {
                Ok(()) => HealOutcome::Reinjected {
                    token_len: at.chars().count(),
                    token_sha8: sha8(&at),
                },
                Err(reason) => HealOutcome::Failed { reason },
            }
        }
    }
}

/// 自愈前守卫结论：观测线程只能给「仍是当前切换目标且 IDE 未被别人接手」的账号自愈。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HealGuard {
    Proceed,
    /// 180 秒内又切到了别的账号：旧观测线程不得回头刷新 / 重注旧账号。
    Superseded,
    /// IDE 当前 secret 属于另一个 uid：不能覆盖别人的登录态。
    OtherAccount,
}

impl HealGuard {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Proceed => "proceed",
            Self::Superseded => "superseded",
            Self::OtherAccount => "other_account",
        }
    }
}

/// 纯函数守卫（可单测）：
/// - 当前激活账号（切号成功时写入的状态文件）不是目标账号 → `Superseded`；
/// - IDE 当前 secret 仍属于另一个 uid → `OtherAccount`；
/// - secret 已清空（登出现场）或仍是目标 uid → `Proceed`。
pub(crate) fn heal_guard(
    active_account_id: Option<&str>,
    target_account_id: &str,
    current_secret_uid: Option<&str>,
    target_uid: &str,
) -> HealGuard {
    let active = active_account_id.map(str::trim).filter(|s| !s.is_empty());
    if active != Some(target_account_id.trim()) {
        return HealGuard::Superseded;
    }
    let secret_uid = current_secret_uid.map(str::trim).filter(|s| !s.is_empty());
    let target_uid = target_uid.trim();
    if !target_uid.is_empty() {
        if let Some(uid) = secret_uid {
            if uid != target_uid {
                return HealGuard::OtherAccount;
            }
        }
    }
    HealGuard::Proceed
}

fn current_ide_secret_uid() -> Option<String> {
    let secret = super::read_codebuddy_cn_secret(None).ok().flatten()?;
    super::parse_token_from_secret(&secret).and_then(|(uid, _token)| uid)
}

/// 写「已确认吊销」标记（与刷新侧同一前缀，`has_confirmed_revocation` 才能识别）。
/// 返回是否成功落盘；账号不存在时返回 false。
pub(crate) fn mark_needs_relogin(account_id: &str, reason: &str) -> bool {
    let Some(mut acc) = account::find_account(account_id) else {
        return false;
    };
    let now = now_ms();
    let fail_count = acc
        .get("needs_relogin_fail_count")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        + 1;
    acc["needs_relogin"] = json!(true);
    acc["needs_relogin_reason"] = json!(format!(
        "{}12153）：{reason}",
        crate::modules::account::REVOKED_REASON_PREFIX
    ));
    acc["needs_relogin_fail_count"] = json!(fail_count);
    acc["needs_relogin_checked_at"] = json!(now);
    if acc.get("needs_relogin_since").is_none() {
        acc["needs_relogin_since"] = json!(now);
    }
    if let Some(obj) = acc.as_object_mut() {
        obj.remove("refresh_failed_at");
        obj.remove("refresh_failed_reason");
    }
    account::upsert_account(&acc).is_ok()
}

/// 启动切号后观测（后台线程，不阻塞切号返回）。
pub(crate) fn spawn_post_switch_watch(
    account_id: &str,
    target_uid: &str,
    data_dir: &Path,
    started_at_ms: i64,
) {
    let account_id = account_id.to_string();
    let account_id_for_log = account_id.clone();
    let target_uid = target_uid.to_string();
    let data_dir = data_dir.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("codebuddy-cn-ide-watch".to_string())
        .spawn(move || {
            run_post_switch_watch(&account_id, &target_uid, &data_dir, started_at_ms);
        });
    if let Err(error) = spawned {
        crate::modules::error_log::record(
            "backend",
            "切号后观测启动失败",
            &format!("accountId={account_id_for_log} error={error}"),
        );
    }
}

fn run_post_switch_watch(account_id: &str, target_uid: &str, data_dir: &Path, started_at_ms: i64) {
    let logs_dir = data_dir.join("logs");
    let mut offsets: HashMap<PathBuf, u64> = HashMap::new();
    let signal = loop {
        if let Some(found) = scan_new_logs_for_logout(&logs_dir, started_at_ms, &mut offsets) {
            break Some(found);
        }
        if !within_watch_window(started_at_ms, now_ms()) {
            break None;
        }
        std::thread::sleep(POST_SWITCH_POLL_INTERVAL);
    };
    let Some(signal) = signal else {
        return;
    };
    // 观测线程跨 180 秒：处理前先确认仍是当前切换目标、IDE secret 未被别人接手，
    // 否则旧线程不能刷新旧账号、更不能把旧账号重注回 IDE。
    let guard = heal_guard(
        super::active_account_id_from_state().as_deref(),
        account_id,
        current_ide_secret_uid().as_deref(),
        target_uid,
    );
    if guard != HealGuard::Proceed {
        crate::modules::error_log::record(
            "backend",
            "切号后自愈跳过",
            &format!(
                "accountId={account_id} signal={} reason={}",
                signal.as_str(),
                guard.as_str()
            ),
        );
        return;
    }
    let Some(account) = account::find_account(account_id) else {
        crate::modules::error_log::record(
            "backend",
            "切号后自愈跳过",
            &format!(
                "accountId={account_id} signal={} reason=account_missing",
                signal.as_str()
            ),
        );
        return;
    };
    let outcome = heal_after_logout_with(&account, real_heal_refresh, |fresh| {
        real_heal_reinject(account_id, fresh, data_dir)
    });
    match outcome {
        HealOutcome::Reinjected {
            token_len,
            token_sha8,
        } => {
            crate::modules::error_log::record(
                "backend",
                "切号后自愈重注",
                &format!(
                    "accountId={account_id} uid={target_uid} signal={} atLen={token_len} atSha8={token_sha8}",
                    signal.as_str()
                ),
            );
        }
        HealOutcome::NeedsRelogin { reason } => {
            let marked = mark_needs_relogin(account_id, &reason);
            crate::modules::error_log::record(
                "backend",
                "切号后自愈需重登",
                &format!(
                    "accountId={account_id} uid={target_uid} signal={} reason={reason} marked={marked}",
                    signal.as_str()
                ),
            );
            let _ = crate::modules::notifications::record(
                "warning",
                "CodeBuddy IDE 登录态已失效，请重新登录",
                Some("切号后检测到 IDE 被登出且凭据续期被拒，请在 WorkBuddy 中重新登录该账号后再切换。"),
            );
        }
        HealOutcome::Failed { reason } => {
            crate::modules::error_log::record(
                "backend",
                "切号后自愈失败",
                &format!(
                    "accountId={account_id} uid={target_uid} signal={} reason={reason}",
                    signal.as_str()
                ),
            );
        }
    }
}

/// 自愈刷新：先把所有权从 official_client 收回到 Shift（要求登记指纹一致且无快照，
/// 不走任何绕过闸门的特例），再走唯一刷新闸门。
fn real_heal_refresh(account: &Value) -> HealRefresh {
    let account_id = get_str(account, "id");
    let current = account_id
        .as_deref()
        .and_then(account::find_account)
        .unwrap_or_else(|| account.clone());
    if let Err(error) = credential_owner::claim_back_ownership(&current) {
        return HealRefresh::Failed(format!("claim_back: {error}"));
    }
    let current = account_id
        .as_deref()
        .and_then(account::find_account)
        .unwrap_or(current);
    match super::switch_probe::refresh_target_sync(&current) {
        super::switch_probe::RefreshAttempt::Refreshed(fresh) => HealRefresh::Refreshed(fresh),
        super::switch_probe::RefreshAttempt::Revoked => HealRefresh::Revoked,
        super::switch_probe::RefreshAttempt::Failed(reason) => HealRefresh::Failed(reason),
    }
}

/// 自愈重注：与 Plaintext 路径一致地持锁、校验快照仍是最新、重建 session 并写 secret；
/// 成功后把所有权交回 IDE（与正常 Plaintext 切号一致）。
fn real_heal_reinject(account_id: &str, fresh: &Value, data_dir: &Path) -> Result<(), String> {
    let _write_lock = crate::modules::auth_file::try_acquire_credential_write_lock()?;
    // 刷新期间用户可能又切了账号：持锁后再确认一次，绝不覆盖别人的 secret。
    let guard = heal_guard(
        super::active_account_id_from_state().as_deref(),
        account_id,
        current_ide_secret_uid().as_deref(),
        get_str(fresh, "uid").unwrap_or_default().as_str(),
    );
    if guard != HealGuard::Proceed {
        return Err(format!("放弃重注（{}）", guard.as_str()));
    }
    super::verify_plaintext_snapshot_current(fresh, account_id)?;
    let session = super::build_session_json(fresh);
    super::inject_codebuddy_cn_secret(&session, Some(data_dir)).map_err(|err| {
        if err.contains("Safe Storage") || err.contains("Keychain") {
            format!("注入登录状态失败：{err}（请先手动打开 CodeBuddy CN 并登录一次）")
        } else {
            err
        }
    })?;
    drop(_write_lock);
    let _ = credential_owner::note_switch_outcome(
        fresh,
        None,
        false,
        credential_owner::OwnerHolder::CodeBuddyIde,
    );
    // 重注的是 Shift 刷新后的 family（来自 claim_back 后的 shift 槽）：写回成功后把它
    // 转回 ide 槽并清 shift 槽，避免同一 family 同时挂在两个槽。
    let _ = credential_owner::note_shift_family_transferred(
        fresh,
        credential_owner::OwnerHolder::CodeBuddyIde,
    );
    Ok(())
}

pub(super) fn scan_new_logs_for_logout(
    logs_dir: &Path,
    started_at_ms: i64,
    offsets: &mut HashMap<PathBuf, u64>,
) -> Option<LogoutSignal> {
    let entries = std::fs::read_dir(logs_dir).ok()?;
    for entry in entries.flatten() {
        let session_dir = entry.path();
        if !session_dir.is_dir() {
            continue;
        }
        let recent = std::fs::metadata(&session_dir)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64 >= started_at_ms - PRE_EXISTING_GRACE_MS)
            .unwrap_or(false);
        if !recent {
            continue;
        }
        let mut stack = vec![(session_dir, 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if depth > 4 {
                continue;
            }
            let Ok(inner) = std::fs::read_dir(&dir) else {
                continue;
            };
            for item in inner.flatten() {
                let path = item.path();
                let Ok(file_type) = item.file_type() else {
                    continue;
                };
                if file_type.is_dir() {
                    stack.push((path, depth + 1));
                    continue;
                }
                if path.extension().and_then(|ext| ext.to_str()) != Some("log") {
                    continue;
                }
                let Some(text) = read_new_log_text(&path, started_at_ms, offsets) else {
                    continue;
                };
                if let Some(signal) = find_logout_signal(&text) {
                    return Some(signal);
                }
            }
        }
    }
    None
}

/// 读取某个日志文件自上次 offset 之后的新增内容。
///
/// 首次见到、且在观测开始前就存在的旧日志：从当前长度起读（跳过历史内容，避免把上一轮
/// 会话的登出记录误判成本次）。文件被截断时从头读。
fn read_new_log_text(
    path: &Path,
    started_at_ms: i64,
    offsets: &mut HashMap<PathBuf, u64>,
) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    let len = metadata.len();
    let modified_ms = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(started_at_ms);
    let start = match offsets.get(path).copied() {
        Some(offset) => offset,
        None => {
            if modified_ms < started_at_ms {
                offsets.insert(path.to_path_buf(), len);
                return None;
            }
            0
        }
    };
    let from = if len < start { 0 } else { start };
    if len == from {
        return None;
    }
    let to_read = (len - from).min(LOG_READ_CHUNK);
    let mut file = std::fs::File::open(path).ok()?;
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = vec![0u8; to_read as usize];
    let read = file.read(&mut buf).ok()?;
    offsets.insert(path.to_path_buf(), from + read as u64);
    Some(String::from_utf8_lossy(&buf[..read]).into_owned())
}
