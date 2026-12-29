//! `oauth` 模块单测（拆出以控制 `oauth.rs` 行数）。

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

#[test]
fn oauth_headers_align_with_official_cn_baseline_without_device_token() {
    let state = oauth_request_headers(WbVariant::Cn, OAuthEndpointKind::State, None);
    let token = oauth_request_headers(WbVariant::Cn, OAuthEndpointKind::Token, None);
    let account = oauth_request_headers(WbVariant::Cn, OAuthEndpointKind::Account, Some("at-test"));
    for headers in [&state, &token, &account] {
        assert!(headers.get("User-Agent").unwrap().starts_with("WorkBuddy/"));
        assert_eq!(
            headers.get("Accept").map(String::as_str),
            Some("application/json, text/plain, */*")
        );
        assert!(headers.contains_key("X-Client-Platform"));
        assert_eq!(
            headers.get("X-Client-Product").map(String::as_str),
            Some("WorkBuddy")
        );
        assert!(headers.contains_key("X-Client-Version"));
        assert_eq!(headers.get("X-Product").map(String::as_str), Some("SaaS"));
        assert_eq!(
            headers.get("X-Custom-Channel-Id").map(String::as_str),
            Some("unknown")
        );
        assert!(headers.get("X-Request-ID").is_some_and(|v| !v.is_empty()));
        assert!(headers.contains_key("X-No-User-Id"));
        assert!(headers.contains_key("X-No-Enterprise-Id"));
        assert!(headers.contains_key("X-No-Department-Info"));
        assert!(!headers.contains_key("X-Device-Token"));
    }
    assert_eq!(
        state.get("X-No-Authorization").map(String::as_str),
        Some("true")
    );
    assert_eq!(
        token.get("X-No-Authorization").map(String::as_str),
        Some("true")
    );
    assert!(!account.contains_key("X-No-Authorization"));
    assert_eq!(
        account.get("Authorization").map(String::as_str),
        Some("Bearer at-test")
    );
    assert_eq!(
        state.get("X-Domain").map(String::as_str),
        Some("www.codebuddy.cn")
    );
    assert_eq!(
        account.get("X-Domain").map(String::as_str),
        Some("www.codebuddy.cn")
    );
    assert!(!token.contains_key("X-Domain"));
    assert_ne!(state["X-Request-ID"], token["X-Request-ID"]);
}

#[test]
fn oauth_headers_keep_ai_variant_unchanged() {
    let token = oauth_request_headers(WbVariant::Ai, OAuthEndpointKind::Token, None);
    assert!(token.is_empty());
    let account = oauth_request_headers(WbVariant::Ai, OAuthEndpointKind::Account, Some("at-ai"));
    assert_eq!(
        account.get("Authorization").map(String::as_str),
        Some("Bearer at-ai")
    );
    assert_eq!(
        account.get("X-Domain").map(String::as_str),
        Some("www.workbuddy.ai")
    );
    assert_eq!(account.len(), 2);
}
