    #[test]
    fn auto_checkin_excludes_only_matching_ids_and_preserves_legacy_accounts() {
        let accounts = vec![
            json!({"id": "cn-excluded", "email": "shared@example.com"}),
            json!({"id": "cn-allowed", "email": "shared@example.com"}),
            json!({"id": "ai-account", "variant": "ai"}),
            json!({"id": "legacy-account"}),
        ];
        let legacy = auto_checkin_accounts(accounts.clone(), &json!({}));
        assert_eq!(
            legacy,
            vec![
                accounts[0].clone(),
                accounts[1].clone(),
                accounts[3].clone()
            ]
        );

        let cfg = json!({"excluded_account_ids": ["cn-excluded", "deleted-account", "shared@example.com"]});
        let eligible = auto_checkin_accounts(accounts.clone(), &cfg);
        assert_eq!(eligible, vec![accounts[1].clone(), accounts[3].clone()]);
        // 排除设置不影响「是否支持签到」；单账号手动签到不经过名单过滤。
        assert!(variant_of(&accounts[0]).supports_checkin());
        assert!(!allows_auto_checkin(&accounts[0], &cfg));
        assert!(allows_auto_checkin(
            &accounts[0],
            &json!({"excluded_account_ids": []})
        ));
    }

    #[test]
    fn excluded_account_is_not_due_even_after_its_target_time() {
        let (account, target) = due_fixture();
        let cfg = json!({"excluded_account_ids": [account["id"]]});
        let accounts = auto_checkin_accounts(vec![account], &cfg);
        assert!(due_accounts(
            accounts.clone(),
            target,
            Some(TEST_WINDOW),
            &[],
            DueScope::CatchUpAcrossDays
        )
        .is_empty());
        assert!(due_accounts(accounts.clone(), target, None, &[], DueScope::CatchUpAcrossDays)
            .is_empty());
        // 全部排除时不再为它们的目标时刻安排唤醒。
        assert_eq!(
            plan_next_delay(
                false,
                FAST_RETRY_MAX,
                target - 60_000,
                &accounts,
                Some(TEST_WINDOW)
            ),
            (CHECKIN_RECOVERY_INTERVAL, FAST_RETRY_MAX)
        );
    }

    #[test]
    fn checked_in_status_returns_already_without_submission() {
        assert_eq!(
            decide_from_status(&json!({"ok": true, "todayCheckedIn": true})),
            StatusDecision::Already
        );
    }

    #[test]
    fn failed_status_returns_error_without_submission() {
        assert_eq!(
            decide_from_status(&json!({"ok": false, "error": "offline"})),
            StatusDecision::Error("offline".to_string())
        );
    }

    #[test]
    fn unchecked_status_submits() {
        assert_eq!(
            decide_from_status(&json!({"ok": true, "todayCheckedIn": false})),
            StatusDecision::Submit
        );
    }

    /// 有意扩展：该档位没有状态接口时允许直接提交一次（daily-checkin 自身幂等）。
    #[test]
    fn status_unsupported_variant_submits_once() {
        assert_eq!(
            decide_from_status(&json!({
                "ok": false,
                "statusUnsupported": true,
                "error": "该档位暂无签到状态接口"
            })),
            StatusDecision::Submit
        );
        // 其它失败仍然不进提交流程。
        assert_eq!(
            decide_from_status(&json!({"ok": false, "statusUnsupported": false, "error": "x"})),
            StatusDecision::Error("x".to_string())
        );
    }

    #[test]
    fn inactive_messages_are_recognized() {
        for message in [
            "功能未开启",
            "签到未开放",
            "活动已过期",
            "inactive",
            "Feature not enabled",
            "not available",
        ] {
            assert!(is_inactive_message(message), "{message}");
        }
        assert!(!is_inactive_message("签到成功"));
        assert!(!is_inactive_message("系统繁忙，请稍后重试"));
        assert!(!is_inactive_message(""));
    }

    /// 国际版「未开放 / 已过期」类业务码不得触发 token 刷新与重试（P1-1）。
    ///
    /// `checkin_request_once` 的刷新/重试是唯一会产生副作用的分支，这里直接对
    /// 该分支的前置判定（纯函数）做断言：命中即原样返回，不会走到
    /// `refresh_account_token` + 重发。
    #[test]
    fn ai_inactive_response_skips_token_refresh_and_retry() {
        for resp in [
            json!({"code": 10011, "message": "签到活动已过期"}),
            json!({"code": 1, "msg": "签到未开放"}),
            json!({"code": 1, "message": "Feature not enabled"}),
        ] {
            assert!(
                skips_refresh_before_retry(WbVariant::Ai, &resp),
                "国际版 inactive 响应必须先短路: {resp}"
            );
            // 同一响应确实会被归类为 inactive（两个判定词表一致）。
            let msg = resp
                .get("message")
                .or_else(|| resp.get("msg"))
                .and_then(|v| v.as_str())
                .unwrap();
            assert!(is_inactive_message(msg), "{msg}");
        }

        // 国内版语义逐字不变：「已过期」仍走既有 is_unauthorized 分支（允许刷新重试）。
        let cn_resp = json!({"code": 10011, "message": "签到活动已过期"});
        assert!(!skips_refresh_before_retry(WbVariant::Cn, &cn_resp));
        assert!(is_unauthorized(&cn_resp));

        // 国际版真正的鉴权失败仍然保留「一次刷新 + 一次重试」。
        assert!(!skips_refresh_before_retry(
            WbVariant::Ai,
            &json!({"code": 401, "message": "token 失效"})
        ));
        // 成功响应不短路（幂等「已签到」照常返回）。
        assert!(!skips_refresh_before_retry(
            WbVariant::Ai,
            &json!({"code": 0, "message": "签到成功"})
        ));
    }

    // （国际版签到相关用例已迁至 `tests/ai_checkin.rs`：两档都支持签到，国际版自动签到
    // 由独立开关 `ai_enabled` 控制，默认关。）

    /// 状态成功响应解析保持原有结构（国内版零回归）。
    #[test]
    fn status_from_response_matches_legacy_shape() {
        assert_eq!(status_from_response(&json!({"code": 500})), None);
        let ok = status_from_response(&json!({
            "code": 0,
            "data": {"today_checked_in": true, "extra": 1}
        }))
        .expect("成功响应应解析");
        assert_eq!(ok["ok"], true);
        assert_eq!(ok["todayCheckedIn"], true);
        assert_eq!(ok["raw"]["extra"], 1);

        let snake = status_from_response(&json!({
            "code": 200,
            "data": {"todayCheckedIn": false}
        }))
        .expect("camelCase 也应解析");
        assert_eq!(snake["todayCheckedIn"], false);
    }

    /// 路径候选：国际版先 /billing/meter/... 再回落 /v2/billing/meter/...。
    #[test]
    fn checkin_path_candidates_are_variant_specific() {
        assert_eq!(
            variant_of(&json!({"variant": "ai"}))
                .billing_paths(&format!("{CHECKIN_API_PREFIX}/daily-checkin")),
            vec![
                "/billing/meter/daily-checkin",
                "/v2/billing/meter/daily-checkin"
            ]
        );
        assert_eq!(
            variant_of(&json!({})).billing_paths(&format!("{CHECKIN_API_PREFIX}/daily-checkin")),
            vec!["/v2/billing/meter/daily-checkin"]
        );
    }

    #[test]
    fn same_account_cannot_acquire_two_operation_guards() {
        let account = json!({"id": "checkin-guard-test-account"});
        let first = AccountRunGuard::try_acquire(&account)
            .expect("运行标记可加锁")
            .expect("first operation acquires guard");
        assert!(AccountRunGuard::try_acquire(&account)
            .expect("运行标记可加锁")
            .is_none());
        drop(first);
        assert!(AccountRunGuard::try_acquire(&account)
            .expect("运行标记可加锁")
            .is_some());
    }

    #[tokio::test]
    async fn manual_all_reports_busy_when_cycle_is_running() {
        let _cycle_guard =
            RunFlagGuard::try_acquire(&CHECKIN_RUNNING).expect("test acquires cycle guard");
        let result = run_checkin_all(None, false).await;

        assert_eq!(result["accounts"], json!([]));
        assert_eq!(result["status"], "skipped");
        assert_eq!(result["reason"], "already_running");
    }

    #[test]
    fn is_unauthorized_detects_code() {
        assert!(is_unauthorized(&json!({"code": 401})));
        assert!(is_unauthorized(&json!({"code": 403})));
        assert!(!is_unauthorized(&json!({"code": 0})));
    }

    #[test]
    fn checked_in_today_requires_every_account() {
        let accounts = vec![json!({"id": "a"}), json!({"id": "b"})];
        let logs = vec![
            json!({"accountId": "a", "result": "success", "ts": 1_700_000_000_000_i64}),
            json!({"accountId": "b", "result": "already", "ts": 1_700_000_100_000_i64}),
        ];
        let today = date_str(Some(1_700_000_000_000));
        let progress = accounts_checked_in_today(&accounts, &logs, &today, &json!({}));
        assert!(progress.is_complete());
        assert_eq!(progress.checked, 2);
        assert_eq!(progress.total, 2);
        assert_eq!(progress.latest_at, Some(1_700_000_100_000_i64));
    }

    #[test]
    fn checked_in_today_false_when_one_failed_last() {
        let accounts = vec![json!({"id": "a"})];
        let logs = vec![
            json!({"accountId": "a", "result": "success", "ts": 1_700_000_000_000_i64}),
            json!({"accountId": "a", "result": "error", "ts": 1_700_000_200_000_i64}),
        ];
        let today = date_str(Some(1_700_000_200_000));
        let progress = accounts_checked_in_today(&accounts, &logs, &today, &json!({}));
        assert!(!progress.is_complete());
        assert_eq!(progress.checked, 0);
        assert_eq!(progress.total, 1);
    }

    #[test]
    fn checked_in_today_false_when_empty_or_missing() {
        let empty = accounts_checked_in_today(&[], &[], "2026-08-19", &json!({}));
        assert!(!empty.is_complete());
        assert_eq!(empty.total, 0);
        let accounts = vec![json!({"id": "a"})];
        let missing = accounts_checked_in_today(&accounts, &[], "2026-08-19", &json!({}));
        assert!(!missing.is_complete());
        assert_eq!(missing.checked, 0);
        assert_eq!(missing.total, 1);
    }

    /// 国际版账号不会有签到日志，不得让托盘永远显示「可签到」。
    #[test]
    fn checked_in_today_ignores_variants_without_checkin() {
        let today = date_str(Some(1_700_000_000_000));
        let logs = vec![json!({
            "accountId": "cn-1",
            "result": "success",
            "ts": 1_700_000_000_000_i64
        })];

        // 仅国际版账号：没有待签到项，不再提示「可签到」。
        let ai_only = vec![json!({"id": "ai-1", "variant": "ai"})];
        assert!(accounts_checked_in_today(&ai_only, &[], &today, &json!({})).is_complete());

        // 国内版已签 + 国际版无日志：国际版不拖累判定。
        let mixed = vec![
            json!({"id": "cn-1", "variant": "cn"}),
            json!({"id": "ai-1", "variant": "ai"}),
        ];
        assert!(accounts_checked_in_today(&mixed, &logs, &today, &json!({})).is_complete());

        // 国内版未签 + 国际版无日志：仍需签到。
        let pending_cn = vec![
            json!({"id": "cn-2", "variant": "cn"}),
            json!({"id": "ai-1", "variant": "ai"}),
        ];
        assert!(!accounts_checked_in_today(&pending_cn, &logs, &today, &json!({})).is_complete());
    }

    /// 关闭自动签到的账号同样不参与判定；全部关闭时视为无需签到。
    #[test]
    fn checked_in_today_ignores_excluded_accounts() {
        let today = date_str(Some(1_700_000_000_000));
        let logs = vec![json!({
            "accountId": "cn-1",
            "result": "success",
            "ts": 1_700_000_000_000_i64
        })];

        // 全部关闭：没有待签到项，托盘显示「已签到」。
        let excluded_only = vec![json!({"id": "cn-1", "variant": "cn"})];
        assert!(accounts_checked_in_today(
            &excluded_only,
            &[],
            &today,
            &json!({"excluded_account_ids": ["cn-1"]})
        ).is_complete());

        // 关闭的账号不参与判定，未关闭的账号未签时仍提示「可签到」。
        let mixed_excluded = vec![
            json!({"id": "cn-1", "variant": "cn"}),
            json!({"id": "cn-2", "variant": "cn"}),
        ];
        assert!(!accounts_checked_in_today(
            &mixed_excluded,
            &logs,
            &today,
            &json!({"excluded_account_ids": ["cn-1"]})
        ).is_complete());
    }

    #[test]
    fn logs_are_tagged_with_variant_and_legacy_rows_fall_back_to_cn() {
        let accounts = vec![
            json!({"id": "cn-1"}),
            json!({"id": "ai-1", "variant": "ai"}),
        ];
        let logs = vec![
            // 新日志自带档位。
            json!({"accountId": "ai-1", "result": "success", "variant": "ai"}),
            // 历史日志按账号库回填。
            json!({"accountId": "ai-1", "result": "success"}),
            json!({"accountId": "cn-1", "result": "success"}),
            // 账号已删除：按缺省国内版解释。
            json!({"accountId": "gone", "result": "success"}),
            json!({"email": "legacy@example.com", "result": "success"}),
        ];

        let rows = checkin_logs_with_variant(&logs, &accounts);
        assert_eq!(rows.len(), logs.len());
        assert_eq!(rows[0]["variant"], "ai");
        assert_eq!(rows[1]["variant"], "ai");
        assert_eq!(rows[2]["variant"], "cn");
        assert_eq!(rows[3]["variant"], "cn");
        assert_eq!(rows[4]["variant"], "cn");
    }

    // -----------------------------------------------------------------------
    // 签到时间段：抽签 / 窗口 / due 判定 / 延迟
    // -----------------------------------------------------------------------

    /// 设计口径样例窗口：22:00–23:30。
    const TEST_WINDOW: (u32, u32) = (22 * 60, 23 * 60 + 30);

    fn local_ms(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> i64 {
        Local
            .with_ymd_and_hms(year, month, day, hour, minute, 0)
            .single()
            .expect("test timestamp must be unambiguous")
            .timestamp_millis()
    }

    fn log_row(account_id: &str, result: &str, ts: i64) -> Value {
        json!({"accountId": account_id, "email": account_id, "result": result, "ts": ts})
    }

    /// 某天某账号在样例窗口内的目标时刻（ms）。
    fn day_target_ms(day: &str, key: &str) -> i64 {
        target_at(day, target_minute(day, key, TEST_WINDOW.0, TEST_WINDOW.1))
            .expect("目标时刻必须可解析")
    }

    /// 样例窗口的账号与今日目标时刻。
    fn due_fixture() -> (Value, i64) {
        (json!({"id": "due-a"}), day_target_ms("2026-09-21", "due-a"))
    }

    struct SandboxHome(std::path::PathBuf, Option<std::ffi::OsString>);
    impl SandboxHome {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("wb-ci-{}", uuid::Uuid::new_v4().simple()));
            let _ = std::fs::create_dir_all(&root);
            let prev = std::env::var_os(crate::modules::config::HOME_ENV_VAR);
            std::env::set_var(crate::modules::config::HOME_ENV_VAR, &root);
            Self(root, prev)
        }
    }
    impl Drop for SandboxHome {
        fn drop(&mut self) {
            *crate::modules::locks::recover(&CHECKIN_ENDPOINT_OVERRIDE) = None;
            match &self.1 { Some(v) => std::env::set_var(crate::modules::config::HOME_ENV_VAR, v), None => std::env::remove_var(crate::modules::config::HOME_ENV_VAR) }
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn write_live_cn(p: &std::path::Path, uid: &str, at: &str, refreshed_at: i64, exp: i64) {
        let _ = std::fs::create_dir_all(p.parent().expect("parent"));
        let _ = std::fs::write(p, json!({"account": {"uid": uid}, "auth": {"accessToken": at, "refreshToken": "RT2", "lastRefreshTime": refreshed_at, "expiresAt": exp}}).to_string());
    }
    async fn spawn_checkin_stub<F: FnMut(usize, &str, &str) -> (u16, Value) + Send + 'static>(mut f: F) -> (String, std::sync::Arc<Mutex<Vec<(String, String)>>>, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let log = std::sync::Arc::new(Mutex::new(Vec::new()));
        let lr = std::sync::Arc::clone(&log);
        let h = tokio::spawn(async move {
            for idx in 0..8 {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let (mut b, mut c) = (Vec::new(), [0u8; 512]);
                let end = loop {
                    if let Some(p) = b.windows(4).position(|w| w == b"\r\n\r\n") { break p + 4; }
                    match s.read(&mut c).await { Ok(n) if n > 0 => b.extend_from_slice(&c[..n]), _ => break b.len() }
                };
                let hdr = String::from_utf8_lossy(&b[..end]).to_string();
                let path = hdr.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("").to_string();
                let (mut auth, mut len) = (String::new(), 0usize);
                for (k, v) in hdr.lines().skip(1).filter_map(|l| l.split_once(':')) {
                    if k.eq_ignore_ascii_case("authorization") { auth = v.trim().into(); }
                    else if k.eq_ignore_ascii_case("content-length") { len = v.trim().parse().unwrap_or(0); }
                }
                while b.len() < end + len { match s.read(&mut c).await { Ok(n) if n > 0 => b.extend_from_slice(&c[..n]), _ => break } }
                crate::modules::locks::recover(&lr).push((path.clone(), auth.clone()));
                let (code, body) = f(idx, &path, &auth);
                let j = body.to_string();
                let _ = s.write_all(format!("HTTP/1.1 {code} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{j}", j.len()).as_bytes()).await;
                let _ = s.shutdown().await;
            }
        });
        (format!("http://{addr}"), log, h)
    }
    async fn run_refresh_case(id: &str, uid: &str, now: i64, live: &std::path::Path, activity_resp: (u16, Value), is_status: bool) -> Vec<(String, String)> {
        let acc = json!({"id": id, "uid": uid, "variant": "cn", "access_token": "AT1", "refresh_token": "RT1", "expiresAt": now + 48 * 3600 * 1000, "refreshedAt": now - 120_000});
        crate::modules::account::save_accounts(std::slice::from_ref(&acc)).expect("save");
    seed_owner_shift_for_saved_accounts();
        let _ = std::fs::remove_file(live);
        let (live_c, uid_s) = (live.to_path_buf(), uid.to_string());
        let (ep, log, srv) = spawn_checkin_stub(move |i, path, _| {
            if i == 0 { write_live_cn(&live_c, &uid_s, "AT2", now - 2_000, now + 48 * 3600 * 1000); (401, json!({"code": 401})) }
            else if path.ends_with("/checkin-activity-status") { activity_resp.clone() }
            else if path.ends_with("/checkin-status") { (200, json!({"code": 0, "data": {"today_checked_in": false}})) }
            else { (200, json!({"code": 0, "data": {}})) }
        }).await;
        *crate::modules::locks::recover(&CHECKIN_ENDPOINT_OVERRIDE) = Some((id.into(), ep));
        if is_status { assert_eq!(get_checkin_status(&acc).await["ok"], true); } else { assert_eq!(checkin_account(&acc).await["result"], "success"); }
        srv.abort();
        let out = crate::modules::locks::recover(&log).clone(); out
    }
    #[tokio::test]
    async fn checkin_401_cooldown_skip_and_token_propagation() {
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let (_sb, now, live) = (SandboxHome::new(), now_ms(), WbVariant::Cn.auth_file_path());
        let disk = json!({"id": "acc-ci-cd", "uid": "uid-ci-cd", "variant": "cn", "access_token": "AT1", "refresh_token": "RT1", "needs_relogin": true, "needs_relogin_fail_count": 1, "needs_relogin_checked_at": now - 10_000});
        crate::modules::account::save_accounts(std::slice::from_ref(&disk)).expect("save");
    seed_owner_shift_for_saved_accounts();
        write_live_cn(&live, "uid-ci-cd", "AT2", now - 1_000, now + 7_200_000);
        let (ep0, log0, srv0) = spawn_checkin_stub(|_, _, _| (401, json!({"code": 401}))).await;
        *crate::modules::locks::recover(&CHECKIN_ENDPOINT_OVERRIDE) = Some(("acc-ci-cd".into(), ep0));
        assert_eq!(checkin_request_once("/v2/billing/meter/daily-checkin", &json!({"id": "acc-ci-cd", "uid": "uid-ci-cd", "variant": "cn", "access_token": "AT1", "refresh_token": "RT1"}), WbVariant::Cn).await["code"], 401);
        srv0.abort();
        assert_eq!(crate::modules::locks::recover(&log0).as_slice(), &[("/v2/billing/meter/daily-checkin".into(), "Bearer AT1".into())]);
        assert_eq!(run_refresh_case("acc-ci-st", "uid-ci-st", now, &live, (500, json!({"code": 500})), true).await[2], ("/v2/billing/meter/checkin-status".into(), "Bearer AT2".into()));
        assert_eq!(run_refresh_case("acc-ci-flow", "uid-ci-flow", now, &live, (200, json!({"code": 0, "data": {"today_checked_in": false}})), false).await, vec![("/v2/billing/meter/checkin-activity-status".into(), "Bearer AT1".into()), ("/v2/billing/meter/checkin-activity-status".into(), "Bearer AT2".into()), ("/v2/billing/meter/daily-checkin".into(), "Bearer AT2".into())]);
    }
