//! OAuth 扫码登录采集（复刻 cockpit 流程）。
//!
//! 对照 server.py `oauth_start` / `oauth_poll`。
//!
//! 两个入口共用同一条扫码 / 轮询链路，**只在写回处分支**：
//! - [`oauth_start`]：首次添加账号，成功后按 uid 合并入库（既有语义，保持不变）；
//! - [`oauth_start_relogin`]：账号卡片上的「重新登录」，成功后把凭据写回**已存在**的
//!   那条记录（见 [`crate::modules::relogin`]），UID / 档位不一致一律拒写。
//!
//! 分支只由发起时记下的 `relogin` 目标决定，且不带目标时每一步都与改造前逐字一致
//! （默认添加账号的调用方不受影响）。

use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use crate::modules::account;
use crate::modules::config::{http_request, norm_ts, now_ms, now_secs, OAUTH_TIMEOUT_SECONDS};
use crate::modules::locks;
use crate::modules::relogin;
use crate::modules::variant::WbVariant;

struct OAuthInfo {
    /// 发起登录时的档位：轮询必须沿用该档位拼域名与 `platform`，否则会拿着
    /// 国内版的 state 去国际版取 token（或反之）。
    variant: WbVariant,
    state: String,
    expires_at: i64,
    done: bool,
    result: Option<Value>,
    error: Option<String>,
    /// 原位重登的目标账号 id（`id` 优先，也接受 `uid`）。
    ///
    /// `Some` = 本次登录是「重新登录某个已有账号」：轮询成功后**不**新建记录，而是走
    /// [`relogin::apply_relogin`]。`None` = 首次添加（行为与改造前一致）。
    ///
    /// 为什么不放在账号库里：这是**一次登录请求**的属性，不是账号的属性；轮询记录本来就
    /// 只存在于进程内存（`OAUTH_STATES`），进程重启即失效，与既有语义一致。
    relogin: Option<String>,
}

static OAUTH_STATES: OnceLock<Mutex<HashMap<String, OAuthInfo>>> = OnceLock::new();

fn oauth_states() -> &'static Mutex<HashMap<String, OAuthInfo>> {
    OAUTH_STATES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 申请 state 的 URL（域名、前缀、platform 全部取自档位）。
fn oauth_state_url(variant: WbVariant) -> String {
    format!(
        "{}{}/auth/state?platform={}",
        variant.api_endpoint(),
        variant.api_prefix(),
        variant.oauth_platform()
    )
}

/// 换取 token 的 URL。必须用**发起档位**，不能跟随当前列表档位。
fn oauth_token_url(variant: WbVariant, state: &str) -> String {
    format!(
        "{}{}/auth/token?state={state}",
        variant.api_endpoint(),
        variant.api_prefix()
    )
}

/// 拉取账号信息的 URL（同档位）。
fn oauth_account_url(variant: WbVariant, state: &str) -> String {
    format!(
        "{}{}/login/account?state={state}",
        variant.api_endpoint(),
        variant.api_prefix()
    )
}

/// 发起登录：向官方申请 state，返回 loginId / verificationUri / expiresIn。
pub async fn oauth_start(variant: WbVariant) -> Result<Value, String> {
    begin_login(variant, None).await
}

/// 发起**原位重登**：与「添加账号」完全相同的扫码流程，成功后把凭据写回 `account_id`
/// 这条既有记录（不新增账号、不碰官方客户端进程）。
///
/// 两道校验在这里先做一遍，让用户**扫码之前**就知道这次重登不可能成功：
/// 账号还在、档位一致。UID 校验只能等拿到扫码结果之后做（那时才知道是谁登录了），
/// 相关拒写逻辑在 [`relogin::apply_relogin`]。
pub async fn oauth_start_relogin(variant: WbVariant, account_id: &str) -> Result<Value, String> {
    let target_id = validate_relogin_target(variant, account_id, account::find_account)?;
    begin_login(variant, Some(target_id)).await
}

/// [`oauth_start_relogin`] 的校验部分（纯逻辑，`lookup` 由调用方注入便于单测）。
///
/// 返回可直接用于写回的账号 id（trim 后），错误面向用户可读。三条拒绝理由都必须说清
/// 「下一步做什么」：空 id（前端参数错了）、账号不存在（已被删除）、档位不符（点错了卡片）。
fn validate_relogin_target(
    variant: WbVariant,
    account_id: &str,
    lookup: impl Fn(&str) -> Option<Value>,
) -> Result<String, String> {
    let account_id = account_id.trim();
    if account_id.is_empty() {
        return Err("缺少要重新登录的账号 id".to_string());
    }
    let target =
        lookup(account_id).ok_or_else(|| "要重新登录的账号不存在（可能已被删除）".to_string())?;
    let target_variant = account::variant_of(&target);
    if target_variant != variant {
        return Err(format!(
            "该账号属于{}，不能用{}登录覆盖：请在账号所在档位重新登录",
            target_variant.label(),
            variant.label()
        ));
    }
    Ok(account_id.to_string())
}

/// 两个入口共用的「申请 state + 记录轮询上下文」实现。
async fn begin_login(variant: WbVariant, relogin_target: Option<String>) -> Result<Value, String> {
    let login_id = format!("wb_{}", uuid::Uuid::new_v4().simple());
    let url = oauth_state_url(variant);
    let resp = http_request(&url, "POST", Some(json!({})), None).await;
    let data = resp.get("data").cloned().unwrap_or_else(|| json!({}));
    let state = data
        .get("state")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if state.is_empty() {
        let snippet = serde_json::to_string(&resp)
            .unwrap_or_default()
            .chars()
            .take(300)
            .collect::<String>();
        return Err(format!("auth/state 响应缺少 state: {snippet}"));
    }
    let auth_url = data
        .get("authUrl")
        .and_then(|v| v.as_str())
        .or_else(|| data.get("auth_url").and_then(|v| v.as_str()))
        .or_else(|| data.get("url").and_then(|v| v.as_str()))
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("{}/login?state={state}", variant.api_endpoint()));

    let mut map = locks::guard(oauth_states(), "登录")?;
    map.insert(
        login_id.clone(),
        OAuthInfo {
            variant,
            state,
            expires_at: now_secs() + OAUTH_TIMEOUT_SECONDS,
            done: false,
            result: None,
            error: None,
            relogin: relogin_target,
        },
    );
    drop(map);

    Ok(json!({
        "loginId": login_id,
        "verificationUri": auth_url,
        "expiresIn": OAUTH_TIMEOUT_SECONDS,
    }))
}

/// 结束一次轮询并把错误写回 state（供重复轮询与前端读取）。
fn fail_oauth(login_id: &str, error: String) -> Value {
    // 状态锁中毒时无法把错误写回轮询记录，但本次调用仍要把原始错误交给前端：
    // 不能因为记录失败把「登录失败」伪装成成功或 panic。
    if let Ok(mut map) = locks::guard(oauth_states(), "登录") {
        if let Some(info) = map.get_mut(login_id) {
            info.done = true;
            info.error = Some(error.clone());
        }
    }
    json!({"done": true, "error": error})
}

/// 档位一致性校验：响应 `domain` 与发起档位不符时拒绝入库。
///
/// 为什么必须校验：国际版 state 换回国内版 token（或反之）时，
/// `domain` 会与后续请求的 Origin/X-Domain 不一致，网关按一致性直接拒绝；
/// 一旦把这种账号写进账号库，切换后客户端会一直处于登录失效状态。
fn domain_mismatch_error(variant: WbVariant, domain: &str) -> Option<String> {
    if variant.matches_domain(domain) {
        return None;
    }
    Some(format!(
        "登录响应的 domain（{domain}）与{}档位不符，已拒绝入库",
        variant.label()
    ))
}

/// 轮询一次官方 token 接口。成功则拉取账号信息并写回。
///
/// 写回目标由发起时记下的 `relogin` 决定：有目标 → 原位重登（只改那一条记录，UID / 档位
/// 不一致拒写）；无目标 → 首次添加（既有按 uid 合并语义，逐字不变）。
pub async fn oauth_poll(login_id: &str) -> Value {
    let (state, variant, relogin_target) = {
        let Ok(mut map) = locks::guard(oauth_states(), "登录") else {
            return json!({"done": true, "error": "登录状态锁已损坏，请重启 WorkBuddy Shift 后重新发起登录"});
        };
        let Some(info) = map.get_mut(login_id) else {
            return json!({"done": true, "error": "登录请求不存在"});
        };
        if info.done {
            return json!({"done": true, "result": info.result.clone(), "error": info.error.clone()});
        }
        if now_secs() > info.expires_at {
            info.done = true;
            info.error = Some("登录超时".to_string());
            return json!({"done": true, "error": "登录超时"});
        }
        // 用发起档位拼域名与 platform，不跟随当前列表档位。
        (info.state.clone(), info.variant, info.relogin.clone())
    };

    let url = oauth_token_url(variant, &state);
    let resp = http_request(&url, "GET", None, None).await;
    let code = resp.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
    if code != 0 && code != 200 {
        return json!({"done": false});
    }
    let data = resp.get("data").cloned().unwrap_or_else(|| json!({}));
    let access_token = data
        .get("accessToken")
        .and_then(|v| v.as_str())
        .or_else(|| data.get("access_token").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string();
    if access_token.is_empty() {
        return json!({"done": false});
    }

    let domain = data.get("domain").and_then(|v| v.as_str()).unwrap_or("");
    if let Some(error) = domain_mismatch_error(variant, domain) {
        return fail_oauth(login_id, error);
    }

    // 拉取账号信息
    let account_url = oauth_account_url(variant, &state);
    let mut headers = HashMap::new();
    headers.insert(
        "Authorization".to_string(),
        format!("Bearer {access_token}"),
    );
    if !domain.is_empty() {
        headers.insert("X-Domain".to_string(), domain.to_string());
    }
    let acc_resp = http_request(&account_url, "GET", None, Some(&headers)).await;
    let acc_data = acc_resp.get("data").cloned().unwrap_or_else(|| json!({}));

    let profile_domain = acc_data
        .get("domain")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if let Some(error) = domain_mismatch_error(variant, profile_domain) {
        return fail_oauth(login_id, error);
    }

    let uid = acc_data
        .get("uid")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let nickname = acc_data
        .get("nickname")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let email = oauth_profile_email(&acc_data);

    let expires_at = norm_ts(data.get("expiresAt").or_else(|| data.get("expires_at")));
    let expires_at = match expires_at {
        Some(v) => Some(v),
        None => data
            .get("expiresIn")
            .and_then(|v| v.as_i64())
            .map(|e| now_ms() + e * 1000),
    };
    let refresh_expires_at = norm_ts(
        data.get("refreshExpiresAt")
            .or_else(|| data.get("refresh_expires_at")),
    );
    let refresh_expires_at = match refresh_expires_at {
        Some(v) => Some(v),
        None => data
            .get("refreshExpiresIn")
            .and_then(|v| v.as_i64())
            .map(|e| now_ms() + e * 1000),
    };

    let account = json!({
        "id": uuid::Uuid::new_v4().to_string(),
        "uid": uid,
        "nickname": nickname,
        "email": email,
        "enterpriseName": acc_data.get("enterpriseName"),
        "enterpriseId": acc_data.get("enterpriseId"),
        "access_token": access_token,
        "refresh_token": data.get("refreshToken").and_then(|v| v.as_str())
            .or_else(|| data.get("refresh_token").and_then(|v| v.as_str()))
            .map(|s| s.to_string()),
        "token_type": data.get("tokenType").and_then(|v| v.as_str())
            .or_else(|| data.get("token_type").and_then(|v| v.as_str()))
            .unwrap_or("Bearer")
            .to_string(),
        "domain": domain.to_string(),
        // 档位随登录来源写入：后续切换/刷新/积分/签到都以它为准。
        "variant": variant.as_str(),
        // 凭据来源（R6-01）：扫码所得是**独立会话**，live 出现加密信封时仍可照常刷新。
        // 三个写入点之一（另两处见 `auth_file::imported_account_from_root` 与导入合并）。
        // 键名必须与 `account::CREDENTIAL_SOURCE_FIELD` 逐字一致（`json!` 只接受字面量键）。
        "credentialSource": account::CredentialSource::Oauth.as_str(),
        "expiresAt": expires_at,
        "refreshExpiresAt": refresh_expires_at,
        "auth_raw": data,
        "profile_raw": acc_data,
        "createdAt": now_ms(),
    });

    // 写回：两条路径的共同点是「结果都是一个账号的元信息」，差别只在写回目标。
    //
    // - 原位重登：**只改那一条既有记录**（不新增、不改 id / uid），UID 或档位不一致时
    //   `apply_relogin` 直接返回错误、账号库一个字节都不写；错误原样交给前端展示，
    //   这里**不得**回退成「那当新账号存起来」——那正是本功能要防的事故；
    // - 首次添加：既有 `save_collected_account`（按 uid 合并），语义逐字不变。
    let result = match relogin_target.as_deref() {
        Some(target) => match relogin::apply_relogin(target, &account) {
            Ok(meta) => meta,
            Err(error) => return fail_oauth(login_id, error),
        },
        None => {
            // 合并前按 uid 找旧记录指纹：重登后只清与该旧 family 同指纹的客户端快照
            // （新账号无旧指纹 → 不删任何快照；另一客户端独立 family 的快照保留）。
            let previous_fingerprint = account
                .get("uid")
                .and_then(Value::as_str)
                .filter(|uid| !uid.is_empty())
                .and_then(|uid| {
                    crate::modules::account::load_accounts()
                        .into_iter()
                        .find(|existing| existing.get("uid").and_then(Value::as_str) == Some(uid))
                        .map(|existing| {
                            crate::modules::credential_owner::credential_fingerprint_of(&existing)
                        })
                })
                .unwrap_or_default();
            match account::save_collected_account(account) {
                Ok(saved) => {
                    // 首次扫码添加 = 新授权 family：所有权归 Shift（只读设备仍会被 role 闸门拦住）。
                    if let Err(error) =
                        crate::modules::credential_owner::note_oauth_relogin_replacing(
                            &saved,
                            Some(previous_fingerprint.as_str()),
                        )
                    {
                        return fail_oauth(
                            login_id,
                            format!(
                                "账号已保存，但续期所有权状态写入失败（后续续期会被闸门暂停）：{error}"
                            ),
                        );
                    }
                    // 该账号若正是 CodeBuddy IDE 当前登录账号：把新代同步写回 IDE 并记
                    // owner=official_client；否则不动 IDE。失败只记日志，不影响本次登录结果。
                    let _ = relogin::sync_relogin_credentials_to_ide(&saved);
                    account::account_meta(&saved)
                }
                Err(error) => return fail_oauth(login_id, format!("保存账号失败: {error}")),
            }
        }
    };

    // 账号已经写回：先返回成功结果；写回轮询记录只是让后续重复轮询读到同一结果，
    // 锁损坏时不该把一次成功的登录改判为失败。
    if let Ok(mut map) = locks::guard(oauth_states(), "登录") {
        if let Some(info) = map.get_mut(login_id) {
            info.done = true;
            info.result = Some(result.clone());
        }
    }

    json!({"done": true, "result": result})
}

fn oauth_profile_email(profile: &Value) -> Option<String> {
    profile
        .get("email")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_profile_without_email_does_not_use_nickname_or_uid() {
        let profile = json!({"uid": "u-1", "nickname": "同名用户"});
        assert_eq!(oauth_profile_email(&profile), None);
    }

    #[test]
    fn oauth_profile_keeps_factual_email() {
        let profile = json!({"email": " user@example.com "});
        assert_eq!(
            oauth_profile_email(&profile).as_deref(),
            Some("user@example.com")
        );
    }

    /// 国际版必须带 `platform=workbuddy-ai` 且走国际版端点；国内版保持原样。
    #[test]
    fn oauth_urls_follow_the_initiating_variant() {
        assert_eq!(
            oauth_state_url(WbVariant::Cn),
            format!(
                "{}/v2/plugin/auth/state?platform={}",
                WbVariant::Cn.api_endpoint(),
                WbVariant::Cn.oauth_platform()
            )
        );
        assert_eq!(
            oauth_state_url(WbVariant::Ai),
            format!(
                "{}/v2/plugin/auth/state?platform=workbuddy-ai",
                WbVariant::Ai.api_endpoint()
            )
        );
        assert!(oauth_state_url(WbVariant::Ai).contains("workbuddy-ai"));
        assert!(!oauth_state_url(WbVariant::Cn).contains("workbuddy-ai"));

        assert_eq!(
            oauth_token_url(WbVariant::Ai, "st-1"),
            format!(
                "{}/v2/plugin/auth/token?state=st-1",
                WbVariant::Ai.api_endpoint()
            )
        );
        assert_eq!(
            oauth_account_url(WbVariant::Ai, "st-1"),
            format!(
                "{}/v2/plugin/login/account?state=st-1",
                WbVariant::Ai.api_endpoint()
            )
        );
        assert_eq!(
            oauth_account_url(WbVariant::Cn, "st-1"),
            format!(
                "{}/v2/plugin/login/account?state=st-1",
                WbVariant::Cn.api_endpoint()
            )
        );
    }

    /// 每个 loginId 独立记录发起档位：轮询时不得被其它档位的登录影响。
    #[test]
    fn oauth_state_records_its_own_variant() {
        let cn_id = format!("test-cn-{}", uuid::Uuid::new_v4().simple());
        let ai_id = format!("test-ai-{}", uuid::Uuid::new_v4().simple());
        let mut map = oauth_states().lock().unwrap();
        for (id, variant) in [(&cn_id, WbVariant::Cn), (&ai_id, WbVariant::Ai)] {
            map.insert(
                id.clone(),
                OAuthInfo {
                    variant,
                    state: "state-1".to_string(),
                    expires_at: now_secs() + OAUTH_TIMEOUT_SECONDS,
                    done: false,
                    result: None,
                    error: None,
                    relogin: None,
                },
            );
        }
        assert_eq!(map.get(&cn_id).unwrap().variant, WbVariant::Cn);
        assert_eq!(map.get(&ai_id).unwrap().variant, WbVariant::Ai);
        assert_eq!(
            map.get(&cn_id).unwrap().relogin,
            None,
            "默认添加不带重登目标"
        );
        map.remove(&cn_id);
        map.remove(&ai_id);
    }

    /// 原位重登的目标只影响**那一次**登录：其它 loginId 仍是「添加账号」语义。
    #[test]
    fn oauth_state_keeps_relogin_target_per_login() {
        let relogin_id = format!("test-relogin-{}", uuid::Uuid::new_v4().simple());
        let add_id = format!("test-add-{}", uuid::Uuid::new_v4().simple());
        let mut map = oauth_states().lock().unwrap();
        for (id, relogin) in [(&relogin_id, Some("id-a".to_string())), (&add_id, None)] {
            map.insert(
                id.clone(),
                OAuthInfo {
                    variant: WbVariant::Cn,
                    state: "state-1".to_string(),
                    expires_at: now_secs() + OAUTH_TIMEOUT_SECONDS,
                    done: false,
                    result: None,
                    error: None,
                    relogin,
                },
            );
        }
        assert_eq!(
            map.get(&relogin_id).unwrap().relogin.as_deref(),
            Some("id-a")
        );
        assert_eq!(map.get(&add_id).unwrap().relogin, None);
        map.remove(&relogin_id);
        map.remove(&add_id);
    }

    /// 原位重登的入口校验：账号不存在 / 空 id / 档位不符都要在**扫码之前**失败，
    /// 且错误文案要能指导用户下一步。
    ///
    /// `lookup` 由用例注入：这些分支在发起 state 请求之前就返回，因此既不联网，
    /// 也不会读真实账号库（`find_account` 只在生产入口里用）。
    #[test]
    fn relogin_start_rejects_bad_targets_before_any_request() {
        let empty =
            validate_relogin_target(WbVariant::Cn, "   ", |_| None).expect_err("空 id 必须报错");
        assert!(empty.contains("缺少"), "实际：{empty}");

        let missing =
            validate_relogin_target(WbVariant::Cn, "id-a", |_| None).expect_err("不存在必须报错");
        assert!(missing.contains("不存在"), "实际：{missing}");

        let cn_account = json!({"id": "id-a", "uid": "uid-a", "variant": "cn"});
        let cross = validate_relogin_target(WbVariant::Ai, "id-a", |id| {
            (id == "id-a").then(|| cn_account.clone())
        })
        .expect_err("档位不符必须报错");
        assert!(
            cross.contains("国内版") && cross.contains("国际版"),
            "必须点名两侧档位，实际：{cross}"
        );

        // 正常路径返回 trim 后的 id（写回时按它定位记录）。
        let ok = validate_relogin_target(WbVariant::Cn, "  id-a ", |id| {
            (id == "id-a").then(|| cn_account.clone())
        })
        .expect("同档位必须放行");
        assert_eq!(ok, "id-a");
    }

    #[test]
    fn domain_mismatch_is_rejected_per_variant() {
        // AI 发起：CN 域名的响应必须拒绝。
        assert!(domain_mismatch_error(WbVariant::Ai, "www.codebuddy.cn").is_some());
        assert!(domain_mismatch_error(WbVariant::Ai, "www.workbuddy.cn").is_some());
        assert!(domain_mismatch_error(WbVariant::Ai, "www.workbuddy.ai").is_none());
        assert!(domain_mismatch_error(WbVariant::Ai, "").is_none());

        // CN 发起：AI 域名的响应必须拒绝。
        assert!(domain_mismatch_error(WbVariant::Cn, "www.workbuddy.ai").is_some());
        assert!(domain_mismatch_error(WbVariant::Cn, "www.codebuddy.cn").is_none());
        assert!(domain_mismatch_error(WbVariant::Cn, "www.workbuddy.cn").is_none());
        assert!(domain_mismatch_error(WbVariant::Cn, "").is_none());
    }
}
