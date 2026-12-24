//! 会话/凭据桥接：会话 JSON 构建、secret token 解析与账号匹配。

#[allow(unused_imports)]
use super::status::*;
#[allow(unused_imports)]
use super::switch::*;
use super::*;

/// 从账号库读取 refresh/access 时效的规范值：`(refreshExpiresAt_ms, expiresIn_s, refreshExpiresIn_s)`。
///
/// 旧实现把 `refreshExpiresAt` / `refreshExpiresIn` 写死 0、`expiresIn` 填成绝对时间戳，
/// IDE 据此判定 refresh token 立即失效 → 401 / 12153。现在优先取账号库真实字段：
/// - `refreshExpiresAt`：顶层 → `auth_raw` → `refreshedAt + refreshExpiresIn` 推导；
/// - `expiresIn` / `refreshExpiresIn`：取 `auth_raw` 的秒数，缺失时用官方默认值。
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
/// 都来自 OAuth `auth` 响应，落在账号记录的 `auth_raw` 里）。
fn auth_raw_str(acc: &Value, key: &str) -> Option<String> {
    acc.pointer("/auth_raw")
        .and_then(|raw| raw.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn normalize_ts_ms(ts: i64) -> i64 {
    if ts > 0 && ts < 100_000_000_000 {
        ts.saturating_mul(1000)
    } else {
        ts
    }
}

/// 原生 secret 的 `auth.lastRefreshTime`：用账号库的 `refreshedAt`（缺省退回当前时间，
/// 未来时间钳到当前时间，秒级时间戳归一为毫秒），而不是每次构建都写 `now_ms()`。
fn last_refresh_time(acc: &Value, now: i64) -> i64 {
    acc.get("refreshedAt")
        .and_then(Value::as_i64)
        .map(normalize_ts_ms)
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
        "id": "Tencent-Cloud.genie-ide-cn",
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
        "auth": auth,
    })
    .to_string()
}

/// 从 secret 明文（JSON 或 `uid+token`）解析出 (uid, access_token)。
///
/// 同时供 CodeBuddy CN IDE 与 VS Code CodeBuddy 扩展（`vscode_ext`）复用。
pub(crate) fn parse_token_from_secret(secret: &str) -> Option<(Option<String>, String)> {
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

/// 在账号库中按 uid / access_token 匹配账号；供 CN IDE 与 VS Code 扩展复用。
pub(crate) fn match_account_for_token(uid: Option<&str>, token: &str) -> Option<Value> {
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
