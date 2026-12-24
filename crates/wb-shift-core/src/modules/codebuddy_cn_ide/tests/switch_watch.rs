    // P0-6：切号后观测（180s 窗口）与自愈（刷新 → 重注 secret / 失败标 needs_relogin）。

    use super::switch_watch::{
        find_logout_signal, heal_after_logout_with, heal_guard, mark_needs_relogin,
        plaintext_injection_detail, scan_new_logs_for_logout, within_watch_window, HealGuard,
        HealOutcome, HealRefresh, LogoutSignal, POST_SWITCH_WATCH_WINDOW_MS,
    };
    use std::collections::HashMap;
    use sha2::{Digest, Sha256};

    fn sha8_hex(text: &str) -> String {
        let digest = Sha256::digest(text.as_bytes());
        digest.iter().take(4).map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn post_switch_watch_flags_logout_within_window() {
        let start = 1_800_000_000_000_i64;
        assert_eq!(POST_SWITCH_WATCH_WINDOW_MS, 180_000);
        assert!(within_watch_window(start, start));
        assert!(within_watch_window(start, start + 1));
        assert!(within_watch_window(
            start,
            start + POST_SWITCH_WATCH_WINDOW_MS
        ));
        assert!(!within_watch_window(
            start,
            start + POST_SWITCH_WATCH_WINDOW_MS + 1
        ));

        // 三类日志标记（来自 17:23 实测现场）
        assert_eq!(
            find_logout_signal(
                "17:24:31.593 401 code logout current token: 1664 requestId=abc"
            ),
            Some(LogoutSignal::Logout401)
        );
        assert_eq!(
            find_logout_signal(
                "[AuthenticationManager] session expired logout triggered"
            ),
            Some(LogoutSignal::SessionExpiredLogout)
        );
        assert_eq!(
            find_logout_signal("17:24:31.645 Logout started"),
            Some(LogoutSignal::LogoutStarted)
        );
        // 多行文本里任意一行命中即可
        let text = "normal startup line\nGET /v3/config 200\n401 code logout\n";
        assert_eq!(find_logout_signal(text), Some(LogoutSignal::Logout401));
        // 无关行不误报（Refresh session failed 本身不触发登出）
        assert_eq!(
            find_logout_signal("Refresh session failed: Session expired\nGET /v3/config 200"),
            None
        );
        assert_eq!(find_logout_signal(""), None);
    }

    #[test]
    fn heal_on_logout_reinjects_refreshed_token() {
        let old = json!({
            "id": "acc-watch",
            "uid": "uid-watch",
            "variant": "cn",
            "access_token": "at-old",
            "refresh_token": "rt-old",
        });
        let fresh = json!({
            "id": "acc-watch",
            "uid": "uid-watch",
            "variant": "cn",
            "access_token": "at-new",
            "refresh_token": "rt-new",
            "refreshedAt": 1_790_000_000_000_i64,
        });
        let mut reinjected_with = String::new();
        let outcome = heal_after_logout_with(
            &old,
            |_| HealRefresh::Refreshed(fresh.clone()),
            |acc| {
                reinjected_with = acc["access_token"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                Ok(())
            },
        );
        assert_eq!(
            outcome,
            HealOutcome::Reinjected {
                token_len: "at-new".len(),
                token_sha8: sha8_hex("at-new"),
            }
        );
        assert_eq!(reinjected_with, "at-new", "重注必须用刷新后的新一代令牌");
    }

    #[test]
    fn heal_on_revoked_refresh_requires_relogin_and_does_not_reinject() {
        let old = json!({
            "id": "acc-watch",
            "uid": "uid-watch",
            "variant": "cn",
            "access_token": "at-old",
            "refresh_token": "rt-old",
        });
        let mut reinject_calls = 0;
        let outcome = heal_after_logout_with(
            &old,
            |_| HealRefresh::Revoked,
            |_| {
                reinject_calls += 1;
                Ok(())
            },
        );
        assert_eq!(
            outcome,
            HealOutcome::NeedsRelogin {
                reason: "refresh_revoked".to_string()
            }
        );
        assert_eq!(reinject_calls, 0, "吊销时不得重注旧令牌");
    }

    #[test]
    fn heal_on_transient_failure_does_not_mark_relogin_and_surfaces_reason() {
        let old = json!({
            "id": "acc-watch",
            "uid": "uid-watch",
            "variant": "cn",
            "access_token": "at-old",
            "refresh_token": "rt-old",
        });
        let outcome = heal_after_logout_with(
            &old,
            |_| HealRefresh::Failed("http 502".to_string()),
            |_| Ok(()),
        );
        assert_eq!(
            outcome,
            HealOutcome::Failed {
                reason: "http 502".to_string()
            }
        );
    }

    #[test]
    fn heal_on_reinject_failure_reports_failed_without_marking_relogin() {
        let old = json!({
            "id": "acc-watch",
            "uid": "uid-watch",
            "variant": "cn",
            "access_token": "at-old",
            "refresh_token": "rt-old",
        });
        let fresh = json!({
            "id": "acc-watch",
            "uid": "uid-watch",
            "variant": "cn",
            "access_token": "at-new",
            "refresh_token": "rt-new",
        });
        let outcome = heal_after_logout_with(
            &old,
            |_| HealRefresh::Refreshed(fresh.clone()),
            |_| Err("Safe Storage 写入失败".to_string()),
        );
        assert_eq!(
            outcome,
            HealOutcome::Failed {
                reason: "Safe Storage 写入失败".to_string()
            }
        );
    }

    #[test]
    fn heal_rejects_refreshed_account_with_mismatched_uid() {
        let old = json!({
            "id": "acc-watch",
            "uid": "uid-watch",
            "variant": "cn",
            "access_token": "at-old",
            "refresh_token": "rt-old",
        });
        let wrong_uid = json!({
            "id": "acc-watch",
            "uid": "uid-other",
            "variant": "cn",
            "access_token": "at-new",
            "refresh_token": "rt-new",
        });
        let mut reinject_calls = 0;
        let outcome = heal_after_logout_with(
            &old,
            |_| HealRefresh::Refreshed(wrong_uid.clone()),
            |_| {
                reinject_calls += 1;
                Ok(())
            },
        );
        assert!(matches!(outcome, HealOutcome::Failed { .. }));
        assert_eq!(reinject_calls, 0);
    }

    #[test]
    fn plaintext_injection_detail_has_no_plaintext_token() {
        let at = "at-plain-secret-987654";
        let rt = "rt-plain-secret-123456";
        let acc = json!({
            "id": "acc-watch",
            "uid": "uid-watch",
            "variant": "cn",
            "access_token": at,
            "refresh_token": rt,
        });
        let detail = plaintext_injection_detail(&acc);
        assert!(!detail.contains(at), "日志不得包含 access_token 明文");
        assert!(!detail.contains(rt), "日志不得包含 refresh_token 明文");
        assert!(detail.contains(&format!("atLen={}", at.len())), "{detail}");
        assert!(
            detail.contains(&format!("atSha8={}", sha8_hex(at))),
            "{detail}"
        );
        assert!(detail.contains(&format!("rtLen={}", rt.len())), "{detail}");
    }

    #[tokio::test]
    async fn post_switch_heal_revoked_marks_needs_relogin_in_store() {
        use crate::modules::config::HOME_ENV_VAR;
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!(
            "wb-ide-watch-relogin-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).expect("创建沙箱");
        let previous_home = std::env::var_os(HOME_ENV_VAR);
        std::env::set_var(HOME_ENV_VAR, &root);

        let acc = json!({
            "id": "acc-watch-relogin",
            "uid": "uid-watch-relogin",
            "variant": "cn",
            "access_token": "at-1",
            "refresh_token": "rt-1",
            "refreshedAt": 1_790_000_000_000_i64,
            "expiresAt": 1_900_000_000_000_i64,
        });
        crate::modules::account::save_accounts(std::slice::from_ref(&acc))
            .expect("写账号库");

        assert!(mark_needs_relogin("acc-watch-relogin", "refresh_revoked"));
        let stored = crate::modules::account::find_account("acc-watch-relogin")
            .expect("账号仍在库中");
        assert_eq!(stored["needs_relogin"], json!(true));
        assert!(
            crate::modules::account::has_confirmed_revocation(&stored),
            "写入的必须是确定性吊销标记：{stored}"
        );
        let reason = stored["needs_relogin_reason"].as_str().unwrap_or("");
        assert!(
            reason.starts_with(crate::modules::account::REVOKED_REASON_PREFIX),
            "{reason}"
        );
        assert!(stored["needs_relogin_since"].as_i64().unwrap_or(0) > 0);

        // 不存在的账号：不崩、返回 false
        assert!(!mark_needs_relogin("acc-missing", "refresh_revoked"));

        match previous_home {
            Some(value) => std::env::set_var(HOME_ENV_VAR, value),
            None => std::env::remove_var(HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn heal_guard_skips_when_active_account_superseded() {
        // 180 秒内又切到别的账号：旧观测线程不能再回头刷新/重注旧账号。
        assert_eq!(
            heal_guard(Some("acc-b"), "acc-b", None, "uid-b"),
            HealGuard::Proceed
        );
        assert_eq!(
            heal_guard(Some("acc-c"), "acc-b", None, "uid-b"),
            HealGuard::Superseded
        );
        assert_eq!(
            heal_guard(None, "acc-b", None, "uid-b"),
            HealGuard::Superseded
        );
        assert_eq!(
            heal_guard(Some("acc-c"), "acc-b", Some("uid-b"), "uid-b"),
            HealGuard::Superseded
        );
    }

    #[test]
    fn heal_guard_refuses_to_overwrite_another_accounts_secret() {
        // IDE 当前 secret 已是另一个 uid：不能覆盖别人的登录态。
        assert_eq!(
            heal_guard(Some("acc-b"), "acc-b", Some("uid-other"), "uid-b"),
            HealGuard::OtherAccount
        );
        assert_eq!(
            heal_guard(Some("acc-b"), "acc-b", Some("uid-b"), "uid-b"),
            HealGuard::Proceed
        );
        // 登出后 secret 被清空（None / 空串）：允许自愈重注。
        assert_eq!(
            heal_guard(Some("acc-b"), "acc-b", None, "uid-b"),
            HealGuard::Proceed
        );
        assert_eq!(
            heal_guard(Some("acc-b"), "acc-b", Some(""), "uid-b"),
            HealGuard::Proceed
        );
    }

    #[test]
    fn post_switch_scan_ignores_history_and_reads_appended_logout_line() {
        let root = std::env::temp_dir().join(format!(
            "wb-ide-watch-scan-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let session = root.join("logs").join("20261222T172332");
        std::fs::create_dir_all(&session).expect("建会话日志目录");
        let main_log = session.join("main.log");
        // 历史里就有登出字样（上一轮会话残留）：不能误判成本次登出
        std::fs::write(&main_log, "old run: Logout started\n").expect("写历史日志");
        std::thread::sleep(std::time::Duration::from_millis(5));
        let started = crate::modules::config::now_ms();
        let mut offsets = HashMap::new();
        assert_eq!(
            scan_new_logs_for_logout(&root.join("logs"), started, &mut offsets),
            None,
            "历史内容不得误判为本次登出"
        );

        // 追加一条 401 登出：下一次扫描应命中
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&main_log)
            .expect("追加打开");
        writeln!(file, "17:24:31.593 401 code logout current token: 1664").expect("追加日志");
        drop(file);
        assert_eq!(
            scan_new_logs_for_logout(&root.join("logs"), started, &mut offsets),
            Some(LogoutSignal::Logout401)
        );
        let _ = std::fs::remove_dir_all(&root);
    }
