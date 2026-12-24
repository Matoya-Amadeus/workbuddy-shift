//! 会话/凭据桥接与当前账号检测：会话 JSON、secret token 解析、账号匹配与 detect。

#[allow(unused_imports)]
use super::status::*;
#[allow(unused_imports)]
use super::switch::*;
use super::*;

/// 从账号库读取 refresh/access 时效的规范值：`(refreshExpiresAt_ms, expiresIn_s, refreshExpiresIn_s)`。
///
/// 与国内版 `codebuddy_cn_ide::session_link::auth_timing` 同口径：优先用账号库真实字段，
/// 不再把 `refreshExpiresAt` / `refreshExpiresIn` 写死 0（IDE 会据此判定 refresh token 失效）。
fn auth_timing(acc: &Value) -> (i64, i64, i64) {
    let normalize = |v: i64| {
        if v > 0 && v < 100_000_000_000 {
            v.saturating_mul(1000)
        } else {
            v
        }
    };
    let refresh_expires_at = acc
        .get("refreshExpiresAt")
        .and_then(Value::as_i64)
        .or_else(|| {
            acc.pointer("/auth_raw/refreshExpiresAt")
                .and_then(Value::as_i64)
        })
        .map(normalize)
        .or_else(|| {
            let last = acc.get("refreshedAt").and_then(Value::as_i64)?;
            let secs = acc
                .pointer("/auth_raw/refreshExpiresIn")
                .and_then(Value::as_i64)?;
            Some(last.saturating_add(secs.saturating_mul(1000)))
        })
        .unwrap_or(0);
    let expires_in = acc
        .pointer("/auth_raw/expiresIn")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .unwrap_or(2_419_200);
    let refresh_expires_in = acc
        .pointer("/auth_raw/refreshExpiresIn")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .unwrap_or(2_591_999);
    (refresh_expires_at, expires_in, refresh_expires_in)
}

/// 从 `auth_raw` 取一个非空字符串字段（原生 secret 的 `sessionState` / `scope` / `domain`
/// 都来自 OAuth `auth` 响应，落在账号记录的 `auth_raw` 里；与国内版同口径）。
fn auth_raw_str(acc: &Value, key: &str) -> Option<String> {
    acc.pointer("/auth_raw")
        .and_then(|raw| raw.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// 原生 secret 的 `auth.lastRefreshTime`：用账号库的 `refreshedAt`（缺省退回当前时间，
/// 未来时间钳到当前时间，秒级时间戳归一为毫秒），而不是每次构建都写 `now_ms()`。
/// 与国内版 `codebuddy_cn_ide::session_link::last_refresh_time` 同口径。
fn last_refresh_time(acc: &Value, now: i64) -> i64 {
    acc.get("refreshedAt")
        .and_then(Value::as_i64)
        .map(|ts| {
            if ts > 0 && ts < 100_000_000_000 {
                ts.saturating_mul(1000)
            } else {
                ts
            }
        })
        .filter(|ts| *ts > 0)
        .map(|ts| ts.min(now))
        .unwrap_or(now)
}

/// 构造注入到 CN IDE 的会话 JSON（与 CN 客户端登录态写入结构一致）。
pub fn build_session_json(acc: &Value) -> String {
    let uid = get_str(acc, "uid").unwrap_or_default();
    let nickname = get_str(acc, "nickname").unwrap_or_default();
    let enterprise_id = get_str(acc, "enterpriseId")
        .or_else(|| get_str(acc, "enterprise_id"))
        .unwrap_or_default();
    let enterprise_name = get_str(acc, "enterpriseName")
        .or_else(|| get_str(acc, "enterprise_name"))
        .unwrap_or_default();
    let domain = codebuddy_domain_for(
        get_str(acc, "domain").unwrap_or_default().as_str(),
        account::variant_of(acc),
    );
    let auth_domain = auth_raw_str(acc, "domain").unwrap_or_else(|| domain.clone());
    let refresh_token = get_str(acc, "refresh_token").unwrap_or_default();
    let access_token = get_str(acc, "access_token").unwrap_or_default();
    let token_type = get_str(acc, "token_type")
        .or_else(|| auth_raw_str(acc, "tokenType"))
        .unwrap_or_else(|| "Bearer".to_string());
    let expires_at = acc.get("expiresAt").and_then(|v| v.as_i64()).unwrap_or(0);
    let (refresh_expires_at, expires_in, refresh_expires_in) = auth_timing(acc);
    let now = now_ms();
    let last_refresh_time = last_refresh_time(acc, now);
    let mut auth = json!({
        "accessToken": access_token.clone(),
        "refreshToken": refresh_token.clone(),
        "tokenType": token_type,
        "domain": auth_domain,
        "expiresAt": expires_at,
        "expiresIn": expires_in,
        "refreshExpiresIn": refresh_expires_in,
        "refreshExpiresAt": refresh_expires_at,
        "lastRefreshTime": last_refresh_time,
    });
    // 原生 secret 的 auth 里带 sessionState / scope（来自 auth_raw）；缺失时不写该键，
    // 不写 null / 空串——避免伪造出一个服务端不认识的会话标识。
    if let Some(session_state) = auth_raw_str(acc, "sessionState") {
        auth["sessionState"] = json!(session_state);
    }
    if let Some(scope) = auth_raw_str(acc, "scope") {
        auth["scope"] = json!(scope);
    }

    json!({
        "id": "Tencent-Cloud.genie-ide",
        "token": access_token,
        "refreshToken": refresh_token,
        "expiresAt": expires_at,
        "domain": domain,
        "accessToken": format!("{uid}+{access_token}"),
        "converted": true,
        "account": {
            "id": uid,
            "uid": uid,
            "label": nickname,
            "nickname": nickname,
            "enterpriseId": enterprise_id,
            "enterpriseName": enterprise_name,
            "pluginEnabled": true,
            "lastLogin": true,
        },
        "auth": auth
    })
    .to_string()
}

pub(super) fn parse_token_from_secret(secret: &str) -> Option<(Option<String>, String)> {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        let token = value
            .get("token")
            .or_else(|| value.get("access_token"))
            .or_else(|| value.get("accessToken"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                value
                    .get("auth")
                    .and_then(|a| a.get("accessToken").or_else(|| a.get("access_token")))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })?;
        let uid = value
            .get("uid")
            .or_else(|| value.pointer("/account/uid"))
            .or_else(|| value.pointer("/account/id"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        // accessToken 可能是 `uid+token`
        if let Some((prefix, suffix)) = token.split_once('+') {
            let suffix = suffix.trim();
            if !suffix.is_empty() {
                let uid = uid.or_else(|| {
                    let p = prefix.trim();
                    if p.is_empty() {
                        None
                    } else {
                        Some(p.to_string())
                    }
                });
                return Some((uid, suffix.to_string()));
            }
        }
        return Some((uid, token));
    }
    if let Some((prefix, suffix)) = trimmed.split_once('+') {
        let suffix = suffix.trim();
        if !suffix.is_empty() {
            let uid = {
                let p = prefix.trim();
                if p.is_empty() {
                    None
                } else {
                    Some(p.to_string())
                }
            };
            return Some((uid, suffix.to_string()));
        }
    }
    Some((None, trimmed.to_string()))
}

/// 当前国际版 IDE 登录账号的 uid（用于定位可复制的会话目录）。
///
/// 与国内版 [`crate::modules::codebuddy_cn_ide::active_cn_ide_uid`] 同序：本机 IDE 登录
/// secret 解析 uid → 回退本地状态文件记录的账号 id → 账号库 uid。非法 uid（`default` /
/// `Public` / 路径穿越）视为未登录（返回 `None`），**不回退顶替**——否则会复制错账号树。
pub fn active_intl_ide_uid() -> Option<String> {
    resolve_active_uid(
        read_intl_secret(None).ok().flatten(),
        active_account_id_from_state(),
        |id| account::find_account(id).and_then(|acc| get_str(&acc, "uid")),
    )
}

/// [`active_intl_ide_uid`] 的可测内核：secret → 状态文件账号 id → 账号库。
///
/// 回退链收敛在一处，调用方不再各写一份；`uid_of_account` 由调用方注入（生产走账号库，
/// 单测传桩），使单测无需读取钥匙串、也不触碰真实 `~/.workbuddy-shift`。
pub(super) fn resolve_active_uid(
    secret: Option<String>,
    state_account_id: Option<String>,
    uid_of_account: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    secret
        .as_deref()
        .and_then(parse_token_from_secret)
        .and_then(|(uid, _token)| uid)
        .map(|uid| uid.trim().to_string())
        .filter(|uid| !uid.is_empty())
        .or_else(|| state_account_id.and_then(|id| uid_of_account(&id)))
        .filter(|uid| is_safe_uid(uid))
}

pub(super) fn match_account_for_token(uid: Option<&str>, token: &str) -> Option<Value> {
    let accounts = account::load_accounts();
    if let Some(uid) = uid.filter(|s| !s.is_empty()) {
        if let Some(acc) = accounts
            .iter()
            .find(|a| get_str(a, "uid").as_deref() == Some(uid))
        {
            return Some(acc.clone());
        }
    }
    accounts
        .into_iter()
        .find(|a| get_str(a, "access_token").as_deref() == Some(token))
}

/// 从本机 CN IDE 读取当前 token；若能匹配账号库则返回匹配信息（不新建账号）。
pub fn detect_current_account() -> Result<Value, String> {
    let secret = read_intl_secret(None)?;
    let Some(secret) = secret else {
        return Ok(json!({
            "ok": true,
            "found": false,
            "message": "本机 CodeBuddy 未找到登录 secret",
        }));
    };
    let Some((uid, token)) = parse_token_from_secret(&secret) else {
        return Err("本地 CodeBuddy 登录信息解析失败".to_string());
    };
    if let Some(acc) = match_account_for_token(uid.as_deref(), &token) {
        let id = get_str(&acc, "id").unwrap_or_default();
        let _ = set_active_account_id(&id);
        return Ok(json!({
            "ok": true,
            "found": true,
            "matched": true,
            "accountId": id,
            "account": account::account_meta(&acc),
            "uid": uid,
        }));
    }
    Ok(json!({
        "ok": true,
        "found": true,
        "matched": false,
        "uid": uid,
        "message": "本机已登录 CodeBuddy，但账号库中无匹配账号；请用该账号重新 OAuth 扫码登录后再切换。",
    }))
}
