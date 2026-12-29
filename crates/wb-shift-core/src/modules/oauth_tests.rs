//! `oauth` 模块的单测（拆出以控制 `oauth.rs` 行数）。

#[cfg(test)]
mod url_and_state_tests {
    use super::super::*;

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
                    polling: false,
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
                    polling: false,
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

#[cfg(test)]
mod poll_singleflight_tests {
    use super::super::*;

    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn concurrent_oauth_poll_calls_exchange_token_only_once() {
        let login_id = format!("sf-{}", uuid::Uuid::new_v4().simple());
        {
            let mut map = oauth_states().lock().unwrap();
            map.insert(
                login_id.clone(),
                OAuthInfo {
                    variant: WbVariant::Cn,
                    state: "state-sf".to_string(),
                    expires_at: now_secs() + OAUTH_TIMEOUT_SECONDS,
                    done: false,
                    result: None,
                    error: None,
                    relogin: None,
                    polling: false,
                },
            );
        }
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let token_calls = calls.clone();
        let first = oauth_poll_with(
            &login_id,
            move |_url| {
                let token_calls = token_calls.clone();
                async move {
                    token_calls.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                    json!({"code": 1, "data": {}})
                }
            },
            |_url, _headers| async move { json!({"code": 1, "data": {}}) },
        );
        let second = oauth_poll_with(
            &login_id,
            {
                let token_calls = calls.clone();
                move |_url| {
                    let token_calls = token_calls.clone();
                    async move {
                        token_calls.fetch_add(1, Ordering::SeqCst);
                        json!({"code": 1, "data": {}})
                    }
                }
            },
            |_url, _headers| async move { json!({"code": 1, "data": {}}) },
        );
        let (r1, r2) = tokio::join!(first, second);
        assert_eq!(r1["done"], json!(false), "{r1}");
        assert_eq!(r2["done"], json!(false), "{r2}");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "并发轮询只允许一次 /auth/token 请求"
        );

        // 单飞只覆盖进行中的轮次：下一次独立轮询应能再次请求。
        let calls_again = calls.clone();
        let third = oauth_poll_with(
            &login_id,
            move |_url| {
                let calls_again = calls_again.clone();
                async move {
                    calls_again.fetch_add(1, Ordering::SeqCst);
                    json!({"code": 1, "data": {}})
                }
            },
            |_url, _headers| async move { json!({"code": 1, "data": {}}) },
        )
        .await;
        assert_eq!(third["done"], json!(false));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "上一轮结束后应允许再次请求"
        );
        oauth_states().lock().unwrap().remove(&login_id);
    }
}
