    // 国际版签到（issue #119）：真实抓包驱动——状态字段解析、领取回执、10001 已签、
    // 失败词优先、以及「国际版自动签到独立开关默认关」的调度口径。

    fn ai_capture_status() -> Value {
        json!({
            "code": 0,
            "msg": "OK",
            "data": {
                "active": true,
                "today_checked_in": true,
                "daily_credit": 25,
                "today_credit": 75,
                "total_credits": 125,
                "cumulative_days": 3,
                "streak_days": 3,
                "checkin_dates": ["2026-12-18", "2026-12-17", "2026-12-16"],
                "start_time": "2026-12-10 00:00:00",
                "end_time": "2026-12-31 23:59:59",
                "milestones": [
                    {"days": 3, "type": "cumulative", "credit": 50, "claimed": true},
                    {"days": 7, "type": "cumulative", "credit": 50, "claimed": false},
                    {"days": 14, "type": "cumulative", "credit": 100, "claimed": false}
                ],
                "bonus_credit": 50,
                "tomorrow_credit": 25,
                "recommendation": {"plan_label": "Pro+", "credits": 3400}
            }
        })
    }

    fn ai_capture_claim() -> Value {
        json!({
            "code": 0,
            "msg": "OK",
            "requestId": "769e5edb-a5cf-4c8b-adb3-83c76b7d81eb",
            "data": {
                "credit": 75,
                "daily_credit": 25,
                "bonus_credit": 50,
                "streak_days": 2,
                "cumulative_days": 3,
                "is_streak_day": true,
                "server_time": "2026-12-19 00:10:41",
                "tomorrow_credit": 25
            }
        })
    }

    /// 状态响应按真实抓包解析：累计天数、三档阶梯奖励与已领/未领状态全部带出。
    #[test]
    fn status_from_response_parses_ai_capture_fields() {
        let status = status_from_response(&ai_capture_status()).expect("抓包应解析成功");
        assert_eq!(status["ok"], true);
        assert_eq!(status["todayCheckedIn"], true);
        assert_eq!(status["active"], true);
        assert_eq!(status["dailyCredit"], 25);
        assert_eq!(status["todayCredit"], 75);
        assert_eq!(status["totalCredits"], 125);
        assert_eq!(status["cumulativeDays"], 3);
        assert_eq!(status["streakDays"], 3);
        assert_eq!(status["bonusCredit"], 50);
        assert_eq!(status["tomorrowCredit"], 25);
        assert_eq!(status["startTime"], "2026-12-10 00:00:00");
        assert_eq!(status["endTime"], "2026-12-31 23:59:59");
        let milestones = status["milestones"].as_array().expect("milestones 数组");
        assert_eq!(milestones.len(), 3);
        assert_eq!(milestones[0], json!({"days": 3, "credit": 50, "claimed": true, "type": "cumulative"}));
        assert_eq!(milestones[1]["days"], 7);
        assert_eq!(milestones[1]["claimed"], false);
        assert_eq!(milestones[2]["days"], 14);
        assert_eq!(milestones[2]["credit"], 100);
        assert_eq!(status["raw"]["bonus_credit"], 50);
    }

    /// 领取成功回执：credit=75（25 每日 + 50 三天档）+ 累计天数/连续天数/是否连签日。
    #[tokio::test]
    async fn ai_claim_success_returns_credit_and_progress() {
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let _sb = SandboxHome::new();
        let now = now_ms();
        let account = json!({
            "id": "acc-ai-claim", "uid": "uid-ai-claim", "variant": "ai",
            "access_token": "AT-AI", "refresh_token": "RT-AI",
            "expiresAt": now + 48 * 3600 * 1000, "refreshedAt": now - 100_000,
        });
        let (ep, log, srv) = spawn_checkin_stub(|_, _, _| (200, ai_capture_claim())).await;
        *crate::modules::locks::recover(&CHECKIN_ENDPOINT_OVERRIDE) = Some(("acc-ai-claim".into(), ep));

        let result = perform_checkin(&account).await;
        srv.abort();

        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["credit"], 75, "{result}");
        assert_eq!(result["dailyCredit"], 25, "{result}");
        assert_eq!(result["bonusCredit"], 50, "{result}");
        assert_eq!(result["cumulativeDays"], 3, "{result}");
        assert_eq!(result["streakDays"], 2, "{result}");
        assert_eq!(result["isStreakDay"], true, "{result}");
        assert_eq!(result["tomorrowCredit"], 25, "{result}");
        assert_eq!(result["raw"]["server_time"], "2026-12-19 00:10:41");
        let calls = crate::modules::locks::recover(&log).clone();
        assert_eq!(calls.len(), 1, "领取只发一次：{calls:?}");
        assert!(calls[0].0.ends_with("/daily-checkin"), "{calls:?}");
        assert_eq!(calls[0].1, "Bearer AT-AI");
    }

    /// 当天重复领取：HTTP 400 + code 10001 → 归为「已签到」而不是失败。
    #[tokio::test]
    async fn ai_already_checked_in_10001_is_treated_as_already() {
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let _sb = SandboxHome::new();
        let now = now_ms();
        let account = json!({
            "id": "acc-ai-already", "uid": "uid-ai-already", "variant": "ai",
            "access_token": "AT-AI", "refresh_token": "RT-AI",
            "expiresAt": now + 48 * 3600 * 1000, "refreshedAt": now - 100_000,
        });
        let (ep, _log, srv) = spawn_checkin_stub(|_, _, _| {
            (400, json!({"code": 10001, "msg": "今天已签到，请明天再来", "requestId": "r-1"}))
        })
        .await;
        *crate::modules::locks::recover(&CHECKIN_ENDPOINT_OVERRIDE) = Some(("acc-ai-already".into(), ep));

        let result = perform_checkin(&account).await;
        srv.abort();

        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["already"], true, "{result}");
        assert!(result["message"].as_str().unwrap().contains("今天已签到"), "{result}");
        assert!(result.get("error").is_none(), "{result}");
    }

    /// 失败提示里含「已签到」字样（如「签到失败，已签到天数不足 7 天」）必须先判失败。
    #[tokio::test]
    async fn failure_message_with_already_wording_is_not_already() {
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let _sb = SandboxHome::new();
        let now = now_ms();
        let account = json!({
            "id": "acc-ai-fail-wording", "uid": "uid-ai-fail-wording", "variant": "ai",
            "access_token": "AT-AI", "refresh_token": "RT-AI",
            "expiresAt": now + 48 * 3600 * 1000, "refreshedAt": now - 100_000,
        });
        let (ep, _log, srv) = spawn_checkin_stub(|_, _, _| {
            (400, json!({"code": 1, "msg": "签到失败，已签到天数不足 7 天"}))
        })
        .await;
        *crate::modules::locks::recover(&CHECKIN_ENDPOINT_OVERRIDE) = Some(("acc-ai-fail-wording".into(), ep));

        let result = perform_checkin(&account).await;
        srv.abort();

        assert_eq!(result["ok"], false, "{result}");
        assert!(result.get("already").is_none(), "不得误判成已签到：{result}");
        assert!(result["error"].as_str().unwrap().contains("失败"), "{result}");
    }

    /// 国际版状态查询走 activity-status，404 才回落 /v2 候选；不调用国内版 checkin-status。
    #[tokio::test]
    async fn ai_status_uses_activity_endpoint_with_v2_fallback() {
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let _sb = SandboxHome::new();
        let now = now_ms();
        let account = json!({
            "id": "acc-ai-status", "uid": "uid-ai-status", "variant": "ai",
            "access_token": "AT-AI", "refresh_token": "RT-AI",
            "expiresAt": now + 48 * 3600 * 1000, "refreshedAt": now - 100_000,
        });
        let (ep, log, srv) = spawn_checkin_stub(|_, path, _| {
            if path.ends_with("/v2/billing/meter/checkin-activity-status") {
                (200, ai_capture_status())
            } else if path.ends_with("/checkin-activity-status") {
                (404, json!({"code": 404, "msg": "not found"}))
            } else {
                (500, json!({"code": 500, "msg": "unexpected path"}))
            }
        })
        .await;
        *crate::modules::locks::recover(&CHECKIN_ENDPOINT_OVERRIDE) = Some(("acc-ai-status".into(), ep));

        let status = get_checkin_status(&account).await;
        srv.abort();

        assert_eq!(status["ok"], true, "{status}");
        assert_eq!(status["todayCheckedIn"], true, "{status}");
        assert_eq!(status["cumulativeDays"], 3, "{status}");
        let calls = crate::modules::locks::recover(&log).clone();
        assert_eq!(calls.len(), 2, "第一候选 404 后应回落到第二候选：{calls:?}");
        assert_eq!(calls[0].0, "/billing/meter/checkin-activity-status");
        assert_eq!(calls[1].0, "/v2/billing/meter/checkin-activity-status");
    }

    /// 国际版自动签到默认关：不打开 `ai_enabled` 时不进入自动轮次与今日待签集合。
    #[test]
    fn ai_auto_checkin_requires_independent_switch() {
        let cn = json!({"id": "cn-1", "variant": "cn"});
        let ai = json!({"id": "ai-1", "variant": "ai"});
        let accounts = vec![cn.clone(), ai.clone()];

        // 缺省 / 只开总开关：国际版不参与自动签到，国内版照常。
        for cfg in [json!({}), json!({"enabled": true}), json!({"enabled": true, "ai_enabled": false})] {
            let eligible = auto_checkin_accounts(accounts.clone(), &cfg);
            assert_eq!(eligible, vec![cn.clone()], "cfg={cfg}");
            assert!(!allows_auto_checkin(&ai, &cfg), "cfg={cfg}");
        }
        // 显式打开独立开关后国际版才参与；排除名单仍然有效。
        let on = json!({"enabled": true, "ai_enabled": true});
        assert_eq!(auto_checkin_accounts(accounts.clone(), &on), accounts);
        assert!(!allows_auto_checkin(&ai, &json!({"ai_enabled": true, "excluded_account_ids": ["ai-1"]})));

        // 今日待签进度：只有国际版且开关关闭时无需签到（total=0）；打开后计入待签。
        let today = "2026-12-19";
        let off = accounts_checked_in_today(std::slice::from_ref(&ai), &[], today, &json!({}));
        assert!(off.is_complete());
        assert_eq!(off.total, 0);
        let pending = accounts_checked_in_today(
            std::slice::from_ref(&ai),
            &[],
            today,
            &json!({"ai_enabled": true}),
        );
        assert!(!pending.is_complete());
        assert_eq!(pending.total, 1);
        assert_eq!(pending.pending(), 1);
    }

    /// 保存配置默认带 `ai_enabled: false`，显式打开可往返，非法类型不覆盖。
    #[test]
    fn checkin_config_ai_enabled_defaults_off_and_round_trips() {
        let defaults = crate::modules::config::default_checkin_config();
        assert_eq!(defaults["ai_enabled"], false);
        let merged = crate::modules::config::merge_checkin_config(&json!({"enabled": true, "ai_enabled": true}));
        assert_eq!(merged["ai_enabled"], true);
        let ignored = crate::modules::config::merge_checkin_config(&json!({"enabled": true, "ai_enabled": "yes"}));
        assert_eq!(ignored["ai_enabled"], false);
    }
