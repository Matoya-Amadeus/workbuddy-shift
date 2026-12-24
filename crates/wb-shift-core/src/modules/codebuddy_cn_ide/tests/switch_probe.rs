    // P0-1 切号前探活：分类表 + 拦截判定 + 只在 Plaintext 路径生效。
    // P0-2 陈旧先刷新：4 小时阈值边界 + 只在 restart=true 且 Plaintext 触发。

    use super::switch_probe::{
        classify_probe_response, classify_refresh_result, evaluate_probe_gate,
        prepare_plaintext_target_with, probe_needed_for_write_path, stale_refresh_due,
        ProbeVerdict, RefreshAttempt, STALE_REFRESH_THRESHOLD_MS,
    };

    fn probe_acc(refreshed_at: Option<i64>) -> Value {
        let mut acc = json!({
            "id": "acc-probe",
            "uid": "uid-probe",
            "variant": "cn",
            "nickname": "探活账号",
            "access_token": "at-old",
            "refresh_token": "rt-old",
            "domain": "www.codebuddy.cn",
            "expiresAt": 1_900_000_000_000_i64,
        });
        if let Some(ts) = refreshed_at {
            acc["refreshedAt"] = json!(ts);
        }
        acc
    }

    #[test]
    fn probe_classifies_200_json_as_alive() {
        // 只有 HTTP 200 且响应体是 JSON 对象（无 failureKind、业务码成功）才放行。
        assert_eq!(
            classify_probe_response(Some(200), &json!({"code": 0, "data": {"ok": true}})),
            ProbeVerdict::Alive
        );
        assert_eq!(
            classify_probe_response(Some(200), &json!({"data": {"remaining": 1}})),
            ProbeVerdict::Alive
        );
        assert_eq!(
            classify_probe_response(Some(200), &json!({"code": 200})),
            ProbeVerdict::Alive
        );
    }

    #[test]
    fn probe_classifies_401_403_and_json_code_401_as_unauthorized() {
        assert_eq!(
            classify_probe_response(Some(401), &json!({"code": 401, "message": "unauthorized"})),
            ProbeVerdict::Unauthorized
        );
        assert_eq!(
            classify_probe_response(Some(403), &json!({"code": 403})),
            ProbeVerdict::Unauthorized
        );
        // HTTP 200 但业务码是 401/403（网关把失效塞进 JSON）
        assert_eq!(
            classify_probe_response(Some(200), &json!({"code": 401, "message": "token expired"})),
            ProbeVerdict::Unauthorized
        );
        // 非 JSON 401 由 http 层归一成 failureKind=login_expired，仍是 Unauthorized
        assert_eq!(
            classify_probe_response(
                Some(401),
                &json!({"code": 401, "failureKind": "login_expired", "httpStatus": 401})
            ),
            ProbeVerdict::Unauthorized
        );
    }

    #[test]
    fn probe_classifies_html_and_5xx_as_abnormal() {
        // 200 但返回网页（failureKind=gateway_html，来自 http 层统一归一）
        assert_eq!(
            classify_probe_response(
                Some(200),
                &json!({
                    "code": -1,
                    "message": "服务端返回了网页而不是数据，可能是代理或网关拦截",
                    "failureKind": "gateway_html",
                    "httpStatus": 200
                })
            ),
            ProbeVerdict::Abnormal
        );
        // 5xx
        assert_eq!(
            classify_probe_response(
                Some(502),
                &json!({"code": 502, "failureKind": "gateway_html", "httpStatus": 502})
            ),
            ProbeVerdict::Abnormal
        );
        assert_eq!(
            classify_probe_response(Some(500), &json!({"code": 500, "message": "boom"})),
            ProbeVerdict::Abnormal
        );
        // 2xx 但业务码是错误（WAF 10085 等）
        assert_eq!(
            classify_probe_response(Some(200), &json!({"code": 10085, "message": "waf"})),
            ProbeVerdict::Abnormal
        );
        // 非 200 的 2xx 也不算放行（严格 HTTP 200）
        assert_eq!(
            classify_probe_response(Some(204), &json!({"code": 0})),
            ProbeVerdict::Abnormal
        );
        // 非对象 JSON（数组/字符串）不放行
        assert_eq!(
            classify_probe_response(Some(200), &json!([1, 2, 3])),
            ProbeVerdict::Abnormal
        );
    }

    #[test]
    fn probe_classifies_network_failure_as_network() {
        assert_eq!(
            classify_probe_response(None, &json!({"code": -1, "message": "error sending request"})),
            ProbeVerdict::Network
        );
    }

    #[test]
    fn probe_gate_blocks_unauthorized_and_abnormal_allows_alive_and_network() {
        assert!(evaluate_probe_gate(ProbeVerdict::Alive).is_ok());
        assert!(evaluate_probe_gate(ProbeVerdict::Network).is_ok());
        let err = evaluate_probe_gate(ProbeVerdict::Unauthorized).unwrap_err();
        assert!(err.contains("重新登录"), "{err}");
        let err = evaluate_probe_gate(ProbeVerdict::Abnormal).unwrap_err();
        assert!(err.contains("稍后重试"), "{err}");
    }

    #[test]
    fn probe_needed_only_for_plaintext_write_path() {
        assert!(probe_needed_for_write_path(IdeWritePath::Plaintext));
        assert!(!probe_needed_for_write_path(IdeWritePath::Snapshot));
        assert!(!probe_needed_for_write_path(IdeWritePath::Noop));
    }

    #[test]
    fn prepare_target_blocks_on_unauthorized_without_refresh_or_side_effect() {
        let acc = probe_acc(Some(1_i64));
        let mut refresh_calls = 0;
        let err = prepare_plaintext_target_with(
            &acc,
            IdeWritePath::Plaintext,
            true,
            1_800_000_000_000,
            |_| ProbeVerdict::Unauthorized,
            |_| {
                refresh_calls += 1;
                RefreshAttempt::Failed("不应被调用".to_string())
            },
        )
        .unwrap_err();
        assert!(err.contains("重新登录"), "{err}");
        assert_eq!(refresh_calls, 0, "探活 401 后不得再发刷新请求");
    }

    #[test]
    fn prepare_target_blocks_on_abnormal_with_retry_message() {
        let acc = probe_acc(Some(1_i64));
        let err = prepare_plaintext_target_with(
            &acc,
            IdeWritePath::Plaintext,
            true,
            1_800_000_000_000,
            |_| ProbeVerdict::Abnormal,
            |_| RefreshAttempt::Failed("不应被调用".to_string()),
        )
        .unwrap_err();
        assert!(err.contains("稍后重试"), "{err}");
    }

    #[test]
    fn prepare_target_allows_network_verdict_and_continues() {
        // 超时/连接失败：放行（由调用方记日志），不阻断切号。
        let now = 1_800_000_000_000_i64;
        let acc = probe_acc(Some(now - 60_000));
        let prepared = prepare_plaintext_target_with(
            &acc,
            IdeWritePath::Plaintext,
            true,
            now,
            |_| ProbeVerdict::Network,
            |_| RefreshAttempt::Failed("不应被调用".to_string()),
        )
        .expect("Network 探活应放行");
        assert_eq!(prepared.verdict, ProbeVerdict::Network);
        assert!(!prepared.refreshed);
    }

    #[test]
    fn prepare_target_skips_probe_and_refresh_for_snapshot_and_noop() {
        let now = 1_800_000_000_000_i64;
        let acc = probe_acc(Some(now - 10 * STALE_REFRESH_THRESHOLD_MS));
        for path in [IdeWritePath::Snapshot, IdeWritePath::Noop] {
            let mut probe_calls = 0;
            let mut refresh_calls = 0;
            let prepared = prepare_plaintext_target_with(
                &acc,
                path,
                true,
                now,
                |_| {
                    probe_calls += 1;
                    ProbeVerdict::Unauthorized
                },
                |_| {
                    refresh_calls += 1;
                    RefreshAttempt::Failed("x".to_string())
                },
            )
            .expect("Snapshot/Noop 不探活不刷新");
            assert_eq!(probe_calls, 0);
            assert_eq!(refresh_calls, 0);
            assert_eq!(prepared.account["access_token"], "at-old");
            assert!(!prepared.refreshed);
        }
    }

    #[test]
    fn stale_threshold_is_four_hours() {
        let now = 1_800_000_000_000_i64;
        assert_eq!(STALE_REFRESH_THRESHOLD_MS, 4 * 60 * 60 * 1000);
        assert!(stale_refresh_due(
            IdeWritePath::Plaintext,
            true,
            Some(now - STALE_REFRESH_THRESHOLD_MS - 1),
            now
        ));
        assert!(!stale_refresh_due(
            IdeWritePath::Plaintext,
            true,
            Some(now - STALE_REFRESH_THRESHOLD_MS + 1),
            now
        ));
        // 缺 refreshedAt：耗时未知 → 视为陈旧
        assert!(stale_refresh_due(IdeWritePath::Plaintext, true, None, now));
        // 未来时间（时钟偏差）视为新鲜，不刷新
        assert!(!stale_refresh_due(
            IdeWritePath::Plaintext,
            true,
            Some(now + 60_000),
            now
        ));
        // 秒级时间戳归一化后再比较
        assert!(stale_refresh_due(
            IdeWritePath::Plaintext,
            true,
            Some((now - STALE_REFRESH_THRESHOLD_MS - 5_000) / 1000),
            now
        ));
        // 非 Plaintext / restart=false 一律不刷新
        assert!(!stale_refresh_due(
            IdeWritePath::Snapshot,
            true,
            Some(now - 10 * STALE_REFRESH_THRESHOLD_MS),
            now
        ));
        assert!(!stale_refresh_due(
            IdeWritePath::Noop,
            true,
            Some(now - 10 * STALE_REFRESH_THRESHOLD_MS),
            now
        ));
        assert!(!stale_refresh_due(
            IdeWritePath::Plaintext,
            false,
            Some(now - 10 * STALE_REFRESH_THRESHOLD_MS),
            now
        ));
    }

    #[test]
    fn fresh_target_skips_refresh_when_refreshed_at_recent() {
        let now = 1_800_000_000_000_i64;
        let acc = probe_acc(Some(now - 60 * 60 * 1000));
        let mut probe_calls = 0;
        let mut refresh_calls = 0;
        let prepared = prepare_plaintext_target_with(
            &acc,
            IdeWritePath::Plaintext,
            true,
            now,
            |_| {
                probe_calls += 1;
                ProbeVerdict::Alive
            },
            |_| {
                refresh_calls += 1;
                RefreshAttempt::Failed("不应被调用".to_string())
            },
        )
        .expect("新鲜令牌应直接放行");
        assert_eq!(probe_calls, 1, "Plaintext 路径必须探活一次");
        assert_eq!(refresh_calls, 0, "1 小时前刷新过，不重复刷新");
        assert!(!prepared.refreshed);
        assert_eq!(prepared.verdict, ProbeVerdict::Alive);
        assert_eq!(prepared.account["access_token"], "at-old");
    }

    #[test]
    fn stale_target_refreshes_only_when_restart_plaintext() {
        let now = 1_800_000_000_000_i64;
        let acc = probe_acc(Some(now - 6 * 60 * 60 * 1000));
        let fresh = json!({
            "id": "acc-probe",
            "uid": "uid-probe",
            "variant": "cn",
            "nickname": "探活账号",
            "access_token": "at-new",
            "refresh_token": "rt-new",
            "domain": "www.codebuddy.cn",
            "refreshedAt": now,
            "expiresAt": now + 7 * 24 * 3600 * 1000_i64,
        });

        // 1) restart=true + Plaintext：探活通过后刷新一次，返回新账号
        let mut probe_calls = 0;
        let mut refresh_calls = 0;
        let prepared = prepare_plaintext_target_with(
            &acc,
            IdeWritePath::Plaintext,
            true,
            now,
            |_| {
                probe_calls += 1;
                ProbeVerdict::Alive
            },
            |old| {
                refresh_calls += 1;
                assert_eq!(old["access_token"], "at-old");
                RefreshAttempt::Refreshed(fresh.clone())
            },
        )
        .expect("陈旧账号应刷新成功");
        assert_eq!(probe_calls, 1, "先探活再刷新");
        assert_eq!(refresh_calls, 1);
        assert!(prepared.refreshed);
        assert_eq!(prepared.account["access_token"], "at-new");
        assert_eq!(prepared.account["refresh_token"], "rt-new");

        // 2) restart=false（手动写回模式）：只探活不刷新
        let mut probe_calls = 0;
        let mut refresh_calls = 0;
        let prepared = prepare_plaintext_target_with(
            &acc,
            IdeWritePath::Plaintext,
            false,
            now,
            |_| {
                probe_calls += 1;
                ProbeVerdict::Alive
            },
            |_| {
                refresh_calls += 1;
                RefreshAttempt::Failed("不应被调用".to_string())
            },
        )
        .expect("手动模式只探活");
        assert_eq!(probe_calls, 1);
        assert_eq!(refresh_calls, 0);
        assert!(!prepared.refreshed);
        assert_eq!(prepared.account["access_token"], "at-old");
        assert_eq!(prepared.refresh_skip, Some("manual_no_restart"));
    }

    #[test]
    fn stale_refresh_revoked_rejects_with_relogin_message() {
        let now = 1_800_000_000_000_i64;
        let acc = probe_acc(Some(now - 6 * 60 * 60 * 1000));
        let err = prepare_plaintext_target_with(
            &acc,
            IdeWritePath::Plaintext,
            true,
            now,
            |_| ProbeVerdict::Alive,
            |_| RefreshAttempt::Revoked,
        )
        .unwrap_err();
        assert!(err.contains("重新登录"), "{err}");
    }

    #[test]
    fn stale_refresh_other_failure_rejects_with_retry_message() {
        let now = 1_800_000_000_000_i64;
        let acc = probe_acc(Some(now - 6 * 60 * 60 * 1000));
        let err = prepare_plaintext_target_with(
            &acc,
            IdeWritePath::Plaintext,
            true,
            now,
            |_| ProbeVerdict::Alive,
            |_| RefreshAttempt::Failed("http 502".to_string()),
        )
        .unwrap_err();
        assert!(err.contains("稍后重试"), "{err}");
    }

    #[test]
    fn stale_refresh_rejects_mismatched_or_empty_refreshed_result() {
        let now = 1_800_000_000_000_i64;
        let acc = probe_acc(Some(now - 6 * 60 * 60 * 1000));
        // 刷新结果换了 uid：不能把别的账号写进目标
        let wrong_uid = json!({
            "id": "acc-probe",
            "uid": "uid-other",
            "variant": "cn",
            "access_token": "at-new",
            "refresh_token": "rt-new",
            "refreshedAt": now,
        });
        let err = prepare_plaintext_target_with(
            &acc,
            IdeWritePath::Plaintext,
            true,
            now,
            |_| ProbeVerdict::Alive,
            |_| RefreshAttempt::Refreshed(wrong_uid.clone()),
        )
        .unwrap_err();
        assert!(err.contains("稍后重试") || err.contains("不一致"), "{err}");

        // 刷新结果没有 access_token：不放行
        let empty_at = json!({
            "id": "acc-probe",
            "uid": "uid-probe",
            "variant": "cn",
            "access_token": "",
            "refresh_token": "rt-new",
            "refreshedAt": now,
        });
        assert!(prepare_plaintext_target_with(
            &acc,
            IdeWritePath::Plaintext,
            true,
            now,
            |_| ProbeVerdict::Alive,
            |_| RefreshAttempt::Refreshed(empty_at.clone()),
        )
        .is_err());
    }

    #[test]
    fn classify_refresh_result_maps_real_refresh_outputs() {
        let old = probe_acc(Some(1_000));

        // 成功：新 AT/RT + outcome=refreshed + 无失败字段
        let ok = json!({
            "id": "acc-probe", "uid": "uid-probe",
            "access_token": "at-new", "refresh_token": "rt-new",
            "refreshedAt": 2_000, "refresh_outcome": "refreshed",
        });
        assert!(matches!(
            classify_refresh_result(&old, &ok),
            RefreshAttempt::Refreshed(_)
        ));

        // 暂时失败：outcome 仍是 refreshed，但令牌没变且带 refresh_failed_reason
        let temp = json!({
            "id": "acc-probe", "uid": "uid-probe",
            "access_token": "at-old", "refresh_token": "rt-old",
            "refresh_outcome": "refreshed",
            "refresh_failed_at": 2_000,
            "refresh_failed_reason": "网络错误，稍后重试",
        });
        assert!(matches!(
            classify_refresh_result(&old, &temp),
            RefreshAttempt::Failed(_)
        ));

        // 吊销：needs_relogin + 确定性原因
        let revoked = json!({
            "id": "acc-probe", "uid": "uid-probe",
            "access_token": "at-old", "refresh_token": "rt-old",
            "needs_relogin": true,
            "needs_relogin_reason": "续期被拒（code=12153）：invalid_grant",
            "refresh_outcome": "refreshed",
        });
        assert!(matches!(
            classify_refresh_result(&old, &revoked),
            RefreshAttempt::Revoked
        ));

        // 闸门阻断：outcome=blocked，令牌没变
        let blocked = json!({
            "id": "acc-probe", "uid": "uid-probe",
            "access_token": "at-old", "refresh_token": "rt-old",
            "refresh_outcome": "blocked",
            "refresh_skipped": "official_client_owned",
            "refresh_failed_reason": "凭据由官方客户端持有",
        });
        assert!(matches!(
            classify_refresh_result(&old, &blocked),
            RefreshAttempt::Failed(_)
        ));
    }
