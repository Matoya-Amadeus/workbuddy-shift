//! CodeBuddy 桌面 IDE（国内 / 国际）的**登录态快照**交接。
//!
//! # 为什么需要它
//!
//! CodeBuddy IDE 把登录态存在 `state.vscdb` 的 secret 行里，值是 Electron Safe Storage
//! 加密的 JSON（`v10|...`），且客户端每次启动/登录会自行轮换 refresh token。Shift 切号时
//! 旧实现用账号库里的 token 副本**重造** secret 写回，那一代可能已被客户端轮换 → 服务端判
//! 重放 → 401 / 12153 → 用户体感「切号回来就要重新登录」（issue #125/#124/#123）。
//!
//! 本模块复用 WorkBuddy `credential_owner/handoff.rs` 已验证的范式：切走前把 IDE 当前 secret
//! **原样**读出来存一份快照，切回时原样写回——客户端看到的是自己写下的那一代，不触发服务端
//! 轮换检测。与 WorkBuddy 不同点：这里存的是**解密后的明文 JSON**（`read_codebuddy_ide_secret`
//! 已解密），恢复时交给 `inject_codebuddy_ide_secret` 用当前 key 重新加密写回，因此换机 /
//! Keychain 重建后仍可恢复（只要明文里的 refresh token 还有效）。
//!
//! # 安全边界（任何一条不满足都中止切回，绝不回退到账号库旧 token 重造）
//!
//! - 快照 uid 必须与目标账号一致；
//! - `capturedAt` 不得晚于本机时钟 + 5min（防倒填）；
//! - 快照 `auth.refreshExpiresAt`（真实值，不是工具造的 0）必须仍有 1h 余量；
//! - 快照 flavor 必须与目标 IDE 档位一致（CN / 国际版 secret key 不同）。
//!
//! 快照落在 `<store_dir>/credential-owner-handoffs/`，文件名 `cnide-<sha256(uid|flavor) 前16位>.json`，
//! 本机私有，不进导出 / 备份 / 设置包；恢复成功即消费删除。

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use super::{read_codebuddy_ide_secret, CodeBuddyIdeFlavor};
use crate::modules::config::{atomic_write, now_ms, store_dir};

/// 与 WorkBuddy 快照共用目录；用 `cnide-` 前缀区分。
const HANDOFF_DIR: &str = "credential-owner-handoffs";
const FILE_PREFIX: &str = "cnide-";
const SCHEMA_VERSION: u64 = 1;
/// refresh token 余量：快到期就不写回，直接让用户 OAuth。
const REFRESH_MARGIN_MS: i64 = 60 * 60 * 1000;
/// 快照时间戳允许的本机时钟偏差。
const CLOCK_SKEW_MS: i64 = 5 * 60 * 1000;

/// 探针：把快照路径的关键决策写进 error.log，用于验收时证明新代码路径真的执行过。
/// kind 统一为 `ide_handoff_probe`，detail 里带 flavor/账号/结果。
fn probe(stage: &str, flavor: CodeBuddyIdeFlavor, detail: &str) {
    crate::modules::error_log::record(
        "ide_handoff_probe",
        stage,
        &format!("flavor={} {detail}", flavor.product_label()),
    );
}

/// 一份 IDE 登录态快照（`secret` 为解密后的明文 JSON 字符串）。
#[derive(Debug, Clone)]
pub(crate) struct Snapshot {
    pub(crate) secret: String,
    pub(crate) uid: String,
    pub(crate) flavor: CodeBuddyIdeFlavor,
    pub(crate) captured_at: i64,
    /// 快照里 auth.refreshExpiresAt（毫秒）；缺失为 None（交给其它判据兜底）。
    pub(crate) refresh_expires_at: Option<i64>,
}

// ---------------------------------------------------------------------------
// 采集
// ---------------------------------------------------------------------------

/// 从解密后的 secret 明文构造快照（纯函数，单测直接断言）。
pub(crate) fn snapshot_from_secret(
    secret: &str,
    flavor: CodeBuddyIdeFlavor,
    captured_at: i64,
) -> Option<Snapshot> {
    let root: Value = serde_json::from_str(secret).ok()?;
    let account = root.get("account").filter(|v| v.is_object())?;
    let auth = root.get("auth").filter(|v| v.is_object())?;
    let uid = account
        .get("uid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let refresh = auth.get("refreshToken")?;
    if !refresh.is_string() && !refresh.is_object() {
        return None;
    }
    // `0` 是旧版 build_session_json 写死的占位（不是真实到期时刻）：视作「未知」，
    // 交给 validate 用账号库的 refreshExpiresAt 兜底，不能当「已过期」把可用账号永久拦住。
    let refresh_expires_at = auth
        .get("refreshExpiresAt")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .map(normalize_ms);
    Some(Snapshot {
        secret: secret.to_string(),
        uid,
        flavor,
        captured_at,
        refresh_expires_at,
    })
}

/// 切走前采集辅助：当前 `secret` 属于别的账号时才存快照。
///
/// 返回 `Ok(true)` = 已采集；`Ok(false)` = 当前就是目标账号（无需采集）或无登录态；
/// `Err` = 读取失败（由调用方降级，不阻断切号）。
pub(crate) fn capture_previous(
    flavor: CodeBuddyIdeFlavor,
    target_account: &Value,
    user_data_dir: Option<&Path>,
) -> Result<bool, String> {
    let target_uid = target_account
        .get("uid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(secret) = read_codebuddy_ide_secret(flavor, user_data_dir)? else {
        probe(
            "capture_skip_no_secret",
            flavor,
            &format!("target={}", target_uid.unwrap_or("")),
        );
        return Ok(false);
    };
    let Some(snap) = snapshot_if_different(&secret, flavor, target_uid.unwrap_or(""), now_ms())
    else {
        probe(
            "capture_skip_same_account",
            flavor,
            &format!("target={}", target_uid.unwrap_or("")),
        );
        return Ok(false);
    };
    let uid = snap.uid.clone();
    save_at(&store_dir(), &snap)?;
    probe(
        "capture_saved",
        flavor,
        &format!("outgoing_uid={uid} target={}", target_uid.unwrap_or("")),
    );
    Ok(true)
}

/// 纯函数：当前 secret 的 uid 与目标 uid 不同时构造快照；相同或无合法 uid 时返回 None。
pub(crate) fn snapshot_if_different(
    secret: &str,
    flavor: CodeBuddyIdeFlavor,
    target_uid: &str,
    now: i64,
) -> Option<Snapshot> {
    let snap = snapshot_from_secret(secret, flavor, now)?;
    if snap.uid == target_uid {
        return None;
    }
    Some(snap)
}

// ---------------------------------------------------------------------------
// 判定与恢复
// ---------------------------------------------------------------------------

/// 只读对账的纯判定：IDE 当前 secret 明文是否证明"客户端已轮换到同 uid 的**新一代**凭据"。
///
/// 供 `refresh::try_adopt_from_ide_only` 与切号前的收敛判定复用，把"是否回填账号库"与
/// 文件读取 / 写库解耦，便于沙箱单测（0 HTTP、不碰 Keychain / 真实 store）。
///
/// - secret 必须是可解析 JSON、`account.uid` 与账号库一致；
/// - `auth.refreshToken` 必须是明文字符串且与账号库 `refresh_token` **不同**，且
///   **能证明 IDE 这一代更新**（JWT `iat` 或 `auth.lastRefreshTime` 方向比较，见
///   [`ide_generation_is_newer`]）——只判「不同」会把 Shift 刚刷新出的新一代被 IDE 的
///   旧死代覆盖；
/// - 信封 / 同代 / uid 不符 / 非法 JSON / 方向无法证明 一律返回 `None`（不回填）。
///
/// 回填时同步更新 `refreshedAt`（随 IDE 的 `lastRefreshTime`）并清「需重新登录」标记。
pub(crate) fn ide_adopt_decision(account: &Value, ide_secret: &str) -> Option<Value> {
    let root: Value = serde_json::from_str(ide_secret).ok()?;
    let ide_uid = root
        .pointer("/account/uid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let account_uid = account.get("uid").and_then(Value::as_str).map(str::trim)?;
    if ide_uid != account_uid {
        return None;
    }
    let auth = root.get("auth").filter(|v| v.is_object())?;
    let new_refresh = auth.get("refreshToken").and_then(Value::as_str)?;
    if new_refresh.trim().is_empty() {
        return None;
    }
    let old_refresh = account
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or("");
    if new_refresh == old_refresh {
        return None;
    }
    if !ide_generation_is_newer(account, auth) {
        return None;
    }
    let mut next = account.clone();
    if let Some(at) = auth.get("accessToken").and_then(Value::as_str) {
        next["access_token"] = json!(at);
    }
    next["refresh_token"] = json!(new_refresh);
    if let Some(exp) = auth.get("refreshExpiresAt").and_then(Value::as_i64) {
        next["refreshExpiresAt"] = json!(normalize_ms(exp));
    }
    if let Some(exp) = auth.get("expiresAt").and_then(Value::as_i64) {
        next["expiresAt"] = json!(normalize_ms(exp));
    }
    // refreshedAt 随代次走：否则后续所有「磁盘 vs 快照」的新鲜度比较都建立在假时间上。
    if let Some(last) = auth
        .get("lastRefreshTime")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
    {
        next["refreshedAt"] = json!(normalize_ms(last));
    }
    // 新一代凭据可用 ⇒ 「需重新登录」标记与上次失败诊断都过时了（与 apply_live_credentials
    // 同语义）；失败诊断键一并清掉，避免卡片还挂着旧错误。
    crate::modules::account::clear_relogin_state(&mut next);
    for key in ["refresh_failed_at", "refresh_failed_reason"] {
        if let Some(map) = next.as_object_mut() {
            map.remove(key);
        }
    }
    Some(next)
}

/// 能否证明 IDE 手上的代次比账号库的**更新**。
///
/// 优先比较两侧 access token 的 JWT `iat`（真实 CodeBuddy 令牌都是 JWT）；任一侧不是
/// JWT 时退回 `auth.lastRefreshTime` vs 账号库 `refreshedAt`；两者都拿不到就视为
/// 「不能证明」→ 不回填（保守：误回填旧代的代价远大于少回填一次）。
fn ide_generation_is_newer(account: &Value, ide_auth: &Value) -> bool {
    let ide_iat = ide_auth
        .get("accessToken")
        .and_then(Value::as_str)
        .and_then(jwt_iat);
    let store_iat = account
        .get("access_token")
        .and_then(Value::as_str)
        .and_then(jwt_iat);
    if let (Some(ide), Some(stored)) = (ide_iat, store_iat) {
        return ide > stored;
    }
    let ide_last = ide_auth
        .get("lastRefreshTime")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .map(normalize_ms);
    let store_last = account
        .get("refreshedAt")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .map(normalize_ms);
    match (ide_last, store_last) {
        (Some(ide), Some(stored)) => ide > stored,
        _ => false,
    }
}

/// JWT payload 里的 `iat`（秒）；非 JWT 形态 / 解析失败返回 None。
fn jwt_iat(token: &str) -> Option<i64> {
    use base64::Engine;
    let payload = token.split('.').nth(1)?;
    let payload = payload.trim_end_matches('=');
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    let value: Value = serde_json::from_slice(&decoded).ok()?;
    value.get("iat").and_then(Value::as_i64)
}

/// 目标账号是否有**可用**登录态快照（供切换前置闸判定 handoff_ready）。
///
/// 与 WorkBuddy `credential_owner::handoff::is_available` 同语义：有快照且通过 uid /
/// flavor / 时钟 / 有效期校验才为 true；无快照或校验不过一律 false（只判定，无副作用）。
pub(crate) fn is_available(flavor: CodeBuddyIdeFlavor, account: &Value) -> bool {
    is_available_at(&store_dir(), flavor, account, now_ms())
}

/// `is_available` 的可测内核：`store_root` 与 `now` 由调用方注入，不碰真实 store。
fn is_available_at(
    store_root: &Path,
    flavor: CodeBuddyIdeFlavor,
    account: &Value,
    now: i64,
) -> bool {
    let Some(uid) = account
        .get("uid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let Some(snapshot) = read_snapshot_at(store_root, flavor, uid) else {
        return false;
    };
    validate(&snapshot, flavor, account, now).is_ok()
}

/// 切回时按快照恢复。`Ok(Some(path))` = 已按快照写回（返回真实 db 路径）；`Ok(None)` = 无快照，调用方走旧路径。
///
/// `Err` = 有快照但不可用/写回失败，调用方必须中止切回，不得回退到账号库旧 token 重造。
pub(crate) fn restore_for_switch(
    flavor: CodeBuddyIdeFlavor,
    account: &Value,
    user_data_dir: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    let store_root = store_dir();
    let Some(uid) = account
        .get("uid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let Some(snapshot) = read_snapshot_at(&store_root, flavor, uid) else {
        probe("restore_no_snapshot", flavor, &format!("target_uid={uid}"));
        return Ok(None);
    };
    // 有快照才抢凭据写锁：与刷新侧共用同一把锁，避免恢复窗口里被回写覆盖。
    let _lock = crate::modules::auth_file::try_acquire_credential_write_lock()?;
    if let Err(error) = validate(&snapshot, flavor, account, now_ms()) {
        probe(
            "restore_rejected",
            flavor,
            &format!("target_uid={uid} reason={error}"),
        );
        return Err(error);
    }
    // 旧版快照的 secret 可能带着被写坏的时效字段（refreshExpiresAt=0 / expiresIn=绝对时间戳）；
    // 恢复时按账号库真实值补齐（token 原样不动），避免写回 IDE 的仍是会让它判「已失效」的字段。
    let healed = heal_legacy_snapshot_secret(&snapshot.secret, account);
    let db_path = super::inject_codebuddy_ide_secret(flavor, &healed, user_data_dir)?;
    forget_at(&store_root, flavor, uid);
    probe(
        "restore_from_snapshot_ok",
        flavor,
        &format!("target_uid={uid}"),
    );
    Ok(Some(db_path))
}

/// 快照可用性校验：任何一条不满足都拒绝。
///
/// `account` 是账号库条目：旧快照缺真实 `refreshExpiresAt`（被旧代码写成 0）时用它兜底。
fn validate(
    snapshot: &Snapshot,
    flavor: CodeBuddyIdeFlavor,
    account: &Value,
    now: i64,
) -> Result<(), String> {
    let target_uid = account
        .get("uid")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if snapshot.flavor != flavor {
        return Err("快照属于另一个 IDE 档位，已拒绝恢复".to_string());
    }
    if target_uid != snapshot.uid {
        return Err("快照属于另一个账号，已拒绝恢复".to_string());
    }
    if snapshot.captured_at > now.saturating_add(CLOCK_SKEW_MS) {
        return Err("快照时间戳晚于本机时钟，已拒绝恢复".to_string());
    }
    // 快照自身的 refreshExpiresAt（真实值）；旧快照为 0 时以账号库的 refreshExpiresAt 兜底。
    let expires = snapshot
        .refresh_expires_at
        .or_else(|| account_refresh_expires_at(account));
    if let Some(expires) = expires {
        if now.saturating_add(REFRESH_MARGIN_MS) >= expires {
            return Err("快照里的登录态已过期，请重新登录该账号".to_string());
        }
    }
    Ok(())
}

/// 账号库里真实的 refresh token 到期时刻（毫秒）；缺失或非正数返回 None。
fn account_refresh_expires_at(account: &Value) -> Option<i64> {
    account
        .get("refreshExpiresAt")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .map(normalize_ms)
}

/// 修复旧快照 secret 里被旧版 `build_session_json` 写坏的时效字段（只补/改元数据，token 原样）：
/// - `auth.refreshExpiresAt <= 0` → 用账号库 `refreshExpiresAt` 补齐；
/// - `auth.refreshExpiresIn <= 0` → 用 `auth_raw.refreshExpiresIn` 补齐；
/// - `auth.expiresIn` 缺失或明显是绝对时间戳（> 1e8，正常应是秒数）→ 用 `auth_raw.expiresIn` 补齐。
///
/// 字段本来就正常的 secret 原样返回（逐字，不改任何内容）。
pub(crate) fn heal_legacy_snapshot_secret(secret: &str, account: &Value) -> String {
    let Ok(mut root) = serde_json::from_str::<Value>(secret) else {
        return secret.to_string();
    };
    let Some(auth) = root.get_mut("auth").and_then(Value::as_object_mut) else {
        return secret.to_string();
    };
    let mut changed = false;
    if auth
        .get("refreshExpiresAt")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        <= 0
    {
        if let Some(expires) = account_refresh_expires_at(account) {
            auth.insert("refreshExpiresAt".to_string(), json!(expires));
            changed = true;
        }
    }
    if auth
        .get("refreshExpiresIn")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        <= 0
    {
        if let Some(secs) = account
            .pointer("/auth_raw/refreshExpiresIn")
            .and_then(Value::as_i64)
            .filter(|v| *v > 0)
        {
            auth.insert("refreshExpiresIn".to_string(), json!(secs));
            changed = true;
        }
    }
    let cur_expires_in = auth.get("expiresIn").and_then(Value::as_i64).unwrap_or(0);
    // 正常 expiresIn 是秒数（官方默认 2419200 = 28 天）；>1e8 基本就是被误填的绝对毫秒时间戳。
    if cur_expires_in <= 0 || cur_expires_in > 100_000_000 {
        if let Some(secs) = account
            .pointer("/auth_raw/expiresIn")
            .and_then(Value::as_i64)
            .filter(|v| *v > 0)
        {
            auth.insert("expiresIn".to_string(), json!(secs));
            changed = true;
        }
    }
    if !changed {
        return secret.to_string();
    }
    serde_json::to_string(&root).unwrap_or_else(|_| secret.to_string())
}

// ---------------------------------------------------------------------------
// 持久化
// ---------------------------------------------------------------------------

fn handoff_dir(store_root: &Path) -> PathBuf {
    store_root.join(HANDOFF_DIR)
}

/// 文件名用 `sha256("<flavor>|<uid>")` 前 16 位：uid 可能带路径分隔符，且两档位必须隔离。
fn sidecar_path(store_root: &Path, flavor: CodeBuddyIdeFlavor, uid: &str) -> Option<PathBuf> {
    if uid.trim().is_empty() {
        return None;
    }
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{}|{}", flavor.secret_key(), uid).as_bytes());
    let mut name = String::with_capacity(16);
    for byte in digest.iter().take(8) {
        name.push_str(&format!("{byte:02x}"));
    }
    Some(handoff_dir(store_root).join(format!("{FILE_PREFIX}{name}.json")))
}

fn save_at(store_root: &Path, snapshot: &Snapshot) -> Result<(), String> {
    let path = sidecar_path(store_root, snapshot.flavor, &snapshot.uid)
        .ok_or_else(|| "快照缺少 uid，未保存".to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建登录态快照目录失败：{e}"))?;
    }
    let payload = json!({
        "schemaVersion": SCHEMA_VERSION,
        "flavor": if snapshot.flavor == CodeBuddyIdeFlavor::Cn { "cn" } else { "intl" },
        "uid": snapshot.uid,
        "capturedAt": snapshot.captured_at,
        "refreshExpiresAt": snapshot.refresh_expires_at,
        "secret": snapshot.secret,
    });
    let text =
        serde_json::to_string_pretty(&payload).map_err(|e| format!("序列化登录态快照失败：{e}"))?;
    atomic_write(&path, &text).map_err(|e| format!("保存登录态快照失败：{e}"))
}

fn read_snapshot_at(store_root: &Path, flavor: CodeBuddyIdeFlavor, uid: &str) -> Option<Snapshot> {
    let path = sidecar_path(store_root, flavor, uid)?;
    let text = std::fs::read_to_string(path).ok()?;
    let payload: Value = serde_json::from_str(&text).ok()?;
    if payload.get("schemaVersion").and_then(Value::as_u64) != Some(SCHEMA_VERSION) {
        return None;
    }
    let stored_uid = payload.get("uid").and_then(Value::as_str)?;
    if stored_uid != uid {
        return None;
    }
    let stored_flavor = match payload.get("flavor").and_then(Value::as_str)? {
        "cn" => CodeBuddyIdeFlavor::Cn,
        "intl" => CodeBuddyIdeFlavor::Intl,
        _ => return None,
    };
    if stored_flavor != flavor {
        return None;
    }
    let secret = payload.get("secret").and_then(Value::as_str)?.to_string();
    let captured_at = payload.get("capturedAt").and_then(Value::as_i64)?;
    let refresh_expires_at = payload
        .get("refreshExpiresAt")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .map(normalize_ms);
    Some(Snapshot {
        secret,
        uid: stored_uid.to_string(),
        flavor: stored_flavor,
        captured_at,
        refresh_expires_at,
    })
}

/// 清除某账号在所有档位的 IDE 登录态快照（OAuth 重登 / 新代产生后旧快照里的令牌已被
/// 服务端取代，留着只会在下次切回时写回死令牌）。
pub(crate) fn forget_snapshots_for_account(account: &Value) {
    let Some(uid) = account
        .get("uid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let root = store_dir();
    for flavor in [CodeBuddyIdeFlavor::Cn, CodeBuddyIdeFlavor::Intl] {
        forget_at(&root, flavor, uid);
    }
}

/// 恢复成功后消费删除快照；不存在视为成功。
fn forget_at(store_root: &Path, flavor: CodeBuddyIdeFlavor, uid: &str) {
    let Some(path) = sidecar_path(store_root, flavor, uid) else {
        return;
    };
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => eprintln!("[ide-handoff] 删除登录态快照失败：{e}"),
    }
}

fn normalize_ms(value: i64) -> i64 {
    if value < 100_000_000_000 {
        value.saturating_mul(1000)
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    fn secret(uid: &str, refresh_exp: i64) -> String {
        json!({
            "token": "at-old",
            "accessToken": format!("{uid}+at-old"),
            "account": { "uid": uid, "nickname": "测试" },
            "auth": {
                "accessToken": "at-old",
                "refreshToken": "rt-native-generation",
                "refreshExpiresAt": refresh_exp,
            }
        })
        .to_string()
    }

    fn snapshot_for(flavor: CodeBuddyIdeFlavor, _uid: &str, secret: &str) -> Snapshot {
        snapshot_from_secret(secret, flavor, NOW).expect("构造快照")
    }

    // --- RED 用例：先写测试，模块实现后转绿 ---

    #[test]
    fn snapshot_parses_uid_flavor_and_real_refresh_expiry() {
        let uid = "uid-a";
        let s = snapshot_for(CodeBuddyIdeFlavor::Cn, uid, &secret(uid, NOW + 86_400_000));
        assert_eq!(s.uid, uid);
        assert_eq!(s.flavor, CodeBuddyIdeFlavor::Cn);
        assert_eq!(s.refresh_expires_at, Some(NOW + 86_400_000));
        assert_eq!(s.secret, secret(uid, NOW + 86_400_000));
    }

    #[test]
    fn snapshot_rejects_secret_without_refresh_token() {
        let bad = json!({ "account": { "uid": "u" }, "auth": { "accessToken": "a" } }).to_string();
        assert!(snapshot_from_secret(&bad, CodeBuddyIdeFlavor::Cn, NOW).is_none());
    }

    #[test]
    fn save_read_roundtrip_is_byte_identical() {
        let root = std::env::temp_dir().join(format!(
            "wb-ide-handoff-roundtrip-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let uid = "uid-roundtrip";
        let raw = secret(uid, NOW + 86_400_000);
        let snap = snapshot_for(CodeBuddyIdeFlavor::Cn, uid, &raw);
        save_at(&root, &snap).expect("保存快照");
        let read = read_snapshot_at(&root, CodeBuddyIdeFlavor::Cn, uid).expect("读回快照");
        assert_eq!(read.secret, raw);
        assert_eq!(read.uid, uid);
        assert_eq!(read.flavor, CodeBuddyIdeFlavor::Cn);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn cn_and_intl_snapshots_are_isolated() {
        let root = std::env::temp_dir().join(format!(
            "wb-ide-handoff-flavor-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let uid = "uid-same";
        let raw = secret(uid, NOW + 86_400_000);
        save_at(&root, &snapshot_for(CodeBuddyIdeFlavor::Cn, uid, &raw)).unwrap();
        // 同一 uid 的国际版快照不存在（文件名按 flavor 隔离）。
        assert!(read_snapshot_at(&root, CodeBuddyIdeFlavor::Intl, uid).is_none());
        assert!(read_snapshot_at(&root, CodeBuddyIdeFlavor::Cn, uid).is_some());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn validate_rejects_uid_mismatch() {
        let s = snapshot_for(
            CodeBuddyIdeFlavor::Cn,
            "uid-owner",
            &secret("uid-owner", NOW + 86_400_000),
        );
        assert!(validate(
            &s,
            CodeBuddyIdeFlavor::Cn,
            &json!({"uid": "uid-other"}),
            NOW
        )
        .is_err());
        assert!(validate(
            &s,
            CodeBuddyIdeFlavor::Cn,
            &json!({"uid": "uid-owner"}),
            NOW
        )
        .is_ok());
    }

    #[test]
    fn validate_rejects_flavor_mismatch() {
        let s = snapshot_for(
            CodeBuddyIdeFlavor::Cn,
            "uid-a",
            &secret("uid-a", NOW + 86_400_000),
        );
        assert!(validate(&s, CodeBuddyIdeFlavor::Intl, &json!({"uid": "uid-a"}), NOW).is_err());
    }

    #[test]
    fn validate_rejects_expired_refresh_and_accepts_margin() {
        let expired = snapshot_for(
            CodeBuddyIdeFlavor::Cn,
            "uid-a",
            &secret("uid-a", NOW + 1_000),
        );
        assert!(validate(
            &expired,
            CodeBuddyIdeFlavor::Cn,
            &json!({"uid": "uid-a"}),
            NOW
        )
        .is_err());
        let fresh = snapshot_for(
            CodeBuddyIdeFlavor::Cn,
            "uid-a",
            &secret("uid-a", NOW + 86_400_000),
        );
        assert!(validate(
            &fresh,
            CodeBuddyIdeFlavor::Cn,
            &json!({"uid": "uid-a"}),
            NOW
        )
        .is_ok());
    }

    #[test]
    fn legacy_zero_refresh_expiry_is_unknown_and_falls_back_to_account_store() {
        let uid = "uid-legacy";
        // 旧 build_session_json 写坏：refreshExpiresAt=0 / refreshExpiresIn=0 / expiresIn=绝对毫秒时间戳
        let legacy = json!({
            "account": { "uid": uid },
            "auth": {
                "accessToken": "at-old",
                "refreshToken": "rt-old",
                "refreshExpiresAt": 0,
                "refreshExpiresIn": 0,
                "expiresIn": 1_800_243_292_988_i64,
                "lastRefreshTime": NOW,
            }
        })
        .to_string();
        let s = snapshot_from_secret(&legacy, CodeBuddyIdeFlavor::Cn, NOW).expect("构造快照");
        assert_eq!(s.refresh_expires_at, None, "0 应视为未知而非已过期");
        // 账号库真实 refreshExpiresAt 仍有效 → 放行
        let account = json!({
            "uid": uid,
            "refreshExpiresAt": NOW + 86_400_000_i64,
            "auth_raw": { "refreshExpiresIn": 2591999_i64, "expiresIn": 2419200_i64 },
        });
        assert!(validate(&s, CodeBuddyIdeFlavor::Cn, &account, NOW).is_ok());
        // 账号库也过期 → 仍拒绝
        let expired = json!({ "uid": uid, "refreshExpiresAt": NOW - 10_i64 });
        assert!(validate(&s, CodeBuddyIdeFlavor::Cn, &expired, NOW).is_err());
    }

    #[test]
    fn heal_legacy_snapshot_secret_fills_broken_timing_fields() {
        let uid = "uid-legacy";
        let legacy = json!({
            "account": { "uid": uid },
            "auth": {
                "accessToken": "at-old",
                "refreshToken": "rt-old",
                "refreshExpiresAt": 0,
                "refreshExpiresIn": 0,
                "expiresIn": 1_800_243_292_988_i64,
                "lastRefreshTime": NOW,
            }
        })
        .to_string();
        let account = json!({
            "uid": uid,
            "refreshExpiresAt": 1_800_176_070_937_i64,
            "auth_raw": { "refreshExpiresIn": 2591999_i64, "expiresIn": 2419200_i64 },
        });
        let healed = heal_legacy_snapshot_secret(&legacy, &account);
        let v: Value = serde_json::from_str(&healed).unwrap();
        assert_eq!(v["auth"]["refreshExpiresAt"], json!(1_800_176_070_937_i64));
        assert_eq!(v["auth"]["refreshExpiresIn"], json!(2591999_i64));
        assert_eq!(v["auth"]["expiresIn"], json!(2419200_i64));
        assert_eq!(v["auth"]["refreshToken"], json!("rt-old"), "token 原样不动");
        // 本来正常的 secret → 原样返回（逐字）
        let good = secret(uid, NOW + 86_400_000);
        assert_eq!(
            heal_legacy_snapshot_secret(&good, &json!({ "uid": uid })),
            good
        );
    }

    #[test]
    fn validate_rejects_future_captured_at() {
        let mut s = snapshot_for(
            CodeBuddyIdeFlavor::Cn,
            "uid-a",
            &secret("uid-a", NOW + 86_400_000),
        );
        s.captured_at = NOW + CLOCK_SKEW_MS + 1;
        assert!(validate(&s, CodeBuddyIdeFlavor::Cn, &json!({"uid": "uid-a"}), NOW).is_err());
    }

    #[test]
    fn capture_decision_skips_same_account_and_captures_different() {
        let raw = secret("uid-current", NOW + 86_400_000);
        // 当前登录的就是目标账号 → 不需要采集
        assert!(snapshot_if_different(&raw, CodeBuddyIdeFlavor::Cn, "uid-current", NOW).is_none());
        // 当前登录的是别的账号 → 必须采集快照，供之后切回
        let snap = snapshot_if_different(&raw, CodeBuddyIdeFlavor::Cn, "uid-target", NOW)
            .expect("不同账号应采集快照");
        assert_eq!(snap.uid, "uid-current");
        assert_eq!(snap.secret, raw);
    }

    /// 造一个带 `iat` 的假 JWT（真实 CodeBuddy access token 都是 JWT，`iat` 是代次方向信号）。
    fn fake_jwt(iat: i64) -> String {
        use base64::Engine;
        let enc = |bytes: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        format!(
            "{}.{}.sig",
            enc(br#"{"alg":"HS256"}"#),
            enc(format!(r#"{{"iat":{iat}}}"#).as_bytes())
        )
    }

    #[test]
    fn ide_adopt_decision_backfills_only_newer_same_uid_plaintext() {
        let account = json!({
            "uid": "uid-a",
            "access_token": fake_jwt(1_790_000_000_000_i64),
            "refresh_token": "rt-old",
            "refreshExpiresAt": 1800417791988_i64,
            "refreshedAt": 1_790_000_000_000_i64,
            "needs_relogin": true,
            "needs_relogin_reason": "旧标记",
        });
        // IDE 已轮换到新一代（同 uid，明文，iat/lastRefreshTime 更新）→ 回填
        let newer = json!({
            "account": { "uid": "uid-a" },
            "auth": {
                "accessToken": fake_jwt(1_790_000_100_000_i64),
                "refreshToken": "rt-new",
                "refreshExpiresAt": 1801000000000_i64,
                "lastRefreshTime": 1_790_000_100_000_i64,
            }
        })
        .to_string();
        let adopted = ide_adopt_decision(&account, &newer).expect("应回填新一代");
        assert_eq!(adopted["refresh_token"], json!("rt-new"));
        assert_eq!(adopted["refreshExpiresAt"], json!(1801000000000_i64));
        assert_eq!(
            adopted["refreshedAt"],
            json!(1_790_000_100_000_i64),
            "refreshedAt 必须随代次更新（否则后续新鲜度比较会误判）"
        );
        assert!(
            adopted["needs_relogin"].is_null(),
            "新一代凭据有效 ⇒ 清「需重新登录」标记: {adopted}"
        );

        // 同一代（RT 相同）→ 不回填
        let same = json!({
            "account": { "uid": "uid-a" },
            "auth": { "accessToken": fake_jwt(1_790_000_000_000_i64), "refreshToken": "rt-old" }
        })
        .to_string();
        assert!(ide_adopt_decision(&account, &same).is_none());

        // uid 不符 → 不回填
        let other = json!({
            "account": { "uid": "uid-b" },
            "auth": { "accessToken": fake_jwt(1_790_000_200_000_i64), "refreshToken": "rt-x" }
        })
        .to_string();
        assert!(ide_adopt_decision(&account, &other).is_none());

        // 信封 refreshToken（对象）→ 不回填
        let envelope = json!({
            "account": { "uid": "uid-a" },
            "auth": { "accessToken": fake_jwt(1_790_000_200_000_i64), "refreshToken": {"$wbEncrypted": 1} }
        })
        .to_string();
        assert!(ide_adopt_decision(&account, &envelope).is_none());

        // 非法 JSON → 不回填
        assert!(ide_adopt_decision(&account, "not json").is_none());
    }

    /// 方向守卫：IDE 这一代**更旧**（iat / lastRefreshTime 都更早）时绝不回填——
    /// 否则 Shift 刚刷新出的新一代会被 IDE 的死代覆盖（账号库被降级）。
    #[test]
    fn ide_adopt_decision_rejects_older_generation() {
        let account = json!({
            "uid": "uid-a",
            "access_token": fake_jwt(1_790_000_100_000_i64),
            "refresh_token": "rt-new",
            "refreshedAt": 1_790_000_100_000_i64,
        });
        let older = json!({
            "account": { "uid": "uid-a" },
            "auth": {
                "accessToken": fake_jwt(1_790_000_000_000_i64),
                "refreshToken": "rt-old",
                "lastRefreshTime": 1_790_000_000_000_i64,
            }
        })
        .to_string();
        assert!(
            ide_adopt_decision(&account, &older).is_none(),
            "IDE 是旧代时不得回填"
        );
        // 两侧都拿不到方向信号（非 JWT 且无 lastRefreshTime）→ 保守不回填
        let unprovable = json!({
            "account": { "uid": "uid-a" },
            "auth": { "refreshToken": "rt-other" }
        })
        .to_string();
        assert!(ide_adopt_decision(&account, &unprovable).is_none());
    }

    #[test]
    fn is_available_at_reflects_snapshot_presence_and_validity() {
        let root = std::env::temp_dir().join(format!(
            "wb-ide-handoff-available-at-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let uid = "uid-avail";
        let account = json!({ "uid": uid });
        // 无快照 → false
        assert!(!is_available_at(
            &root,
            CodeBuddyIdeFlavor::Cn,
            &account,
            NOW
        ));
        // 有有效快照 → true
        let raw = secret(uid, NOW + 86_400_000);
        save_at(&root, &snapshot_for(CodeBuddyIdeFlavor::Cn, uid, &raw)).unwrap();
        assert!(is_available_at(
            &root,
            CodeBuddyIdeFlavor::Cn,
            &account,
            NOW
        ));
        // 其它 flavor / 其它 uid → false
        assert!(!is_available_at(
            &root,
            CodeBuddyIdeFlavor::Intl,
            &account,
            NOW
        ));
        assert!(!is_available_at(
            &root,
            CodeBuddyIdeFlavor::Cn,
            &json!({ "uid": "uid-other" }),
            NOW
        ));
        // 快照过期 → false
        let expired = secret(uid, NOW + 1_000);
        save_at(&root, &snapshot_for(CodeBuddyIdeFlavor::Cn, uid, &expired)).unwrap();
        assert!(!is_available_at(
            &root,
            CodeBuddyIdeFlavor::Cn,
            &account,
            NOW
        ));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn is_available_and_forget_after_restore_semantics() {
        let root = std::env::temp_dir().join(format!(
            "wb-ide-handoff-available-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let uid = "uid-avail";
        let raw = secret(uid, NOW + 86_400_000);
        save_at(&root, &snapshot_for(CodeBuddyIdeFlavor::Cn, uid, &raw)).unwrap();
        // 快照存在且有效 → 有可用快照
        let read = read_snapshot_at(&root, CodeBuddyIdeFlavor::Cn, uid).expect("快照存在");
        assert!(validate(&read, CodeBuddyIdeFlavor::Cn, &json!({"uid": uid}), NOW).is_ok());
        forget_at(&root, CodeBuddyIdeFlavor::Cn, uid);
        assert!(read_snapshot_at(&root, CodeBuddyIdeFlavor::Cn, uid).is_none());
        std::fs::remove_dir_all(root).ok();
    }

    /// 真机往返（macOS Keychain 可用时）：验证 secret 能加密写入 vscdb、解密读回，
    /// 且快照采集判定拿到的是 IDE 原生那一代（不是账号库旧 token）。
    #[cfg(target_os = "macos")]
    #[test]
    fn capture_from_real_vscdb_keeps_native_generation() {
        use crate::modules::vscode_cn_inject::inject_codebuddy_ide_secret;
        let dir = std::env::temp_dir().join(format!(
            "wb-ide-handoff-e2e-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let native_a = secret("uid-a", NOW + 86_400_000);

        // 1) 写入 A 的原生 secret（模拟 IDE 自己写下的那一代）
        inject_codebuddy_ide_secret(CodeBuddyIdeFlavor::Cn, &native_a, Some(&dir))
            .expect("注入 A 原生 secret");

        // 2) 读回必须是同一代（加密往返正确）
        let read = crate::modules::vscode_cn_inject::read_codebuddy_ide_secret(
            CodeBuddyIdeFlavor::Cn,
            Some(&dir),
        )
        .expect("读取 secret")
        .expect("secret 应存在");
        assert_eq!(read, native_a, "vscdb 加密往返必须保留原生 secret 逐字一致");

        // 3) 采集判定：当前是 A，目标 B → 应采集 A 的快照（纯函数，不碰真实 store）
        let snap = snapshot_if_different(&read, CodeBuddyIdeFlavor::Cn, "uid-b", NOW)
            .expect("应采集到 A 的快照");
        assert_eq!(snap.secret, native_a);
        assert_eq!(snap.uid, "uid-a");
        assert!(validate(&snap, CodeBuddyIdeFlavor::Cn, &json!({"uid": "uid-a"}), NOW).is_ok());

        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn save_payload_never_contains_account_store_fields() {
        // 快照只含 secret/uid/flavor/capturedAt/refreshExpiresAt/schemaVersion；
        // 不写回账号库字段，避免把快照误当账号记录读入。
        let root = std::env::temp_dir().join(format!(
            "wb-ide-handoff-shape-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let uid = "uid-shape";
        save_at(
            &root,
            &snapshot_for(CodeBuddyIdeFlavor::Cn, uid, &secret(uid, NOW + 86_400_000)),
        )
        .unwrap();
        let path = sidecar_path(&root, CodeBuddyIdeFlavor::Cn, uid).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        assert!(v.get("refresh_token").is_none());
        assert!(v.get("access_token").is_none());
        assert_eq!(v["schemaVersion"], json!(1));
        assert_eq!(v["flavor"], json!("cn"));
        std::fs::remove_dir_all(root).ok();
    }
}
