    struct TempAuthDir(PathBuf);

    impl TempAuthDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "workbuddy-shift-auth-file-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn auth_path(&self, variant: WbVariant) -> PathBuf {
            self.0.join(variant.auth_file_path().file_name().unwrap())
        }

        fn marker_path(&self, variant: WbVariant) -> PathBuf {
            // 独立指定官方文件名，避免测试与生产实现共享错误的后缀拼接规则。
            self.0.join(match variant {
                WbVariant::Cn => "workbuddy-desktop.info.logged-out",
                WbVariant::Ai => "workbuddy-desktop-ai.info.logged-out",
            })
        }
    }

    impl Drop for TempAuthDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn successful_auth_write_clears_only_target_logout_marker() {
        for variant in [WbVariant::Cn, WbVariant::Ai] {
            for token in [
                json!("test-access-token"),
                json!({"$wbEncrypted": 1, "envelope": {"v": 1, "wrapped": "test"}}),
            ] {
                let dir = TempAuthDir::new();
                let path = dir.auth_path(variant);
                let marker = dir.marker_path(variant);
                let other_variant = match variant {
                    WbVariant::Cn => WbVariant::Ai,
                    WbVariant::Ai => WbVariant::Cn,
                };
                let other_path = dir.auth_path(other_variant);
                let other_marker = dir.marker_path(other_variant);
                std::fs::write(&marker, "logged-out").unwrap();
                std::fs::write(&other_marker, "other-logout").unwrap();
                std::fs::write(&other_path, "other-session").unwrap();
                let account = json!({"uid": "target", "access_token": token});

                write_account_to_auth_file_at(&account, &path).unwrap();

                assert!(
                    !marker.exists(),
                    "WorkBuddy 会忽略带退出标记的认证文件，切换成功必须清理标记"
                );
                let written = read_auth_file_at(&path).unwrap();
                assert_eq!(written["auth"]["accessToken"], token);
                assert_eq!(written["account"]["uid"], "target");
                assert_eq!(
                    std::fs::read_to_string(other_marker).unwrap(),
                    "other-logout"
                );
                assert_eq!(
                    std::fs::read_to_string(other_path).unwrap(),
                    "other-session"
                );
            }
        }
    }

    #[test]
    fn auth_write_without_logout_marker_remains_idempotent() {
        let dir = TempAuthDir::new();
        let path = dir.auth_path(WbVariant::Cn);
        let account = json!({"uid": "target", "access_token": "test-access-token"});

        write_account_to_auth_file_at(&account, &path).unwrap();
        write_account_to_auth_file_at(&account, &path).unwrap();

        assert!(!dir.marker_path(WbVariant::Cn).exists());
        let written = read_auth_file_at(&path).unwrap();
        assert_eq!(written["auth"]["accessToken"], "test-access-token");
        assert_eq!(written["allAccounts"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn failed_auth_write_preserves_logout_marker() {
        let dir = TempAuthDir::new();
        let path = dir.auth_path(WbVariant::Cn);
        let marker = dir.marker_path(WbVariant::Cn);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("keep"), "existing-data").unwrap();
        std::fs::write(&marker, "logged-out").unwrap();
        let account = json!({"uid": "target", "access_token": "test-access-token"});

        assert!(write_account_to_auth_file_at(&account, &path).is_err());

        assert_eq!(std::fs::read_to_string(marker).unwrap(), "logged-out");
        assert_eq!(
            std::fs::read_to_string(path.join("keep")).unwrap(),
            "existing-data"
        );
    }

    #[test]
    fn failed_logout_marker_removal_is_not_reported_as_success() {
        let dir = TempAuthDir::new();
        let path = dir.auth_path(WbVariant::Cn);
        let marker = dir.marker_path(WbVariant::Cn);
        // 用同名非空目录模拟无法 remove_file 的标记，不依赖平台权限行为。
        std::fs::create_dir(&marker).unwrap();
        std::fs::write(marker.join("keep"), "existing-data").unwrap();
        let account = json!({"uid": "target", "access_token": "test-access-token"});

        let error = write_account_to_auth_file_at(&account, &path).unwrap_err();

        assert!(
            error.contains("退出标记"),
            "错误应说明未清理退出标记：{error}"
        );
        assert!(marker.exists());
        assert_eq!(
            read_auth_file_at(&path).unwrap()["account"]["uid"],
            "target"
        );
    }

    /// 两档位的登录态文件名（位置判据见 `variant` 模块：国内版优先新位置、
    /// 国际版恒为旧位置，这里只断言与磁盘状态无关的文件名部分）。
    #[test]
    fn auth_file_path_is_expected_location() {
        let cn = WbVariant::Cn.auth_file_path();
        let ai = WbVariant::Ai.auth_file_path();
        assert!(
            cn.to_string_lossy()
                .ends_with("workbuddy-desktop.info"),
            "国内版文件名: {cn:?}"
        );
        assert!(
            ai.to_string_lossy()
                .ends_with("workbuddy-desktop-ai.info"),
            "国际版文件名: {ai:?}"
        );
        assert_ne!(cn, ai, "两档位不能落在同一个文件");
    }

    #[test]
    fn backup_file_name_is_distinguishable_per_variant() {
        let ts = "2026-09-15T00-00-00Z";
        assert_eq!(
            WbVariant::Cn.backup_file_name(ts),
            "workbuddy-desktop.2026-09-15T00-00-00Z.info"
        );
        assert_eq!(
            WbVariant::Ai.backup_file_name(ts),
            "workbuddy-desktop-ai.2026-09-15T00-00-00Z.info"
        );
    }

    #[test]
    fn import_from_auth_file_extracts_fields() {
        let root = json!({
            "account": {"uid": "u-1", "nickname": "小明", "email": "a@b.c"},
            "auth": {
                "accessToken": "AT-1",
                "refreshToken": "RT-1",
                "tokenType": "Bearer",
                "domain": "www.codebuddy.cn",
                "expiresAt": "1791912333558",
            },
            "domain": "www.codebuddy.cn",
        });
        // import_from_auth_file 从真实认证文件读取，此处直接测 parse_ts 与字段提取逻辑
        assert_eq!(parse_ts(root["auth"].get("expiresAt")), Some(1791912333558));
        assert_eq!(parse_ts(root["auth"].get("refreshToken")), None);
        assert_eq!(parse_ts(Some(&json!("1786728333"))), Some(1786728333));
    }

    #[test]
    fn import_without_email_does_not_synthesize_one() {
        let account = imported_account_from_root(
            json!({
                "account": {"uid": "u-1", "nickname": "同名用户"},
                "auth": {"accessToken": "test-token"}
            }),
            WbVariant::Cn,
        )
        .expect("auth payload should import");

        assert_eq!(account["uid"], "u-1");
        assert_eq!(account["nickname"], "同名用户");
        assert!(account["email"].is_null());
        assert_eq!(account["variant"], "cn");
    }

    /// 回归：`"accessToken": ""`（含纯空白）的登录态必须判为「没有 token」。
    /// 修复前 `secret_value` 对空串返回 `Some("")`，`imported_account_from_root` 里
    /// `access_token.is_none()` 的检查拦不住，导入会落库一条空凭据账号；
    /// `/api/import-local` 也因此不再返回 400「未读取到本地 WorkBuddy 登录信息」。
    #[test]
    fn blank_access_token_is_not_imported() {
        for blank in ["", "   ", "\t\n"] {
            let imported = imported_account_from_root(
                json!({
                    "account": {"uid": "u-1", "nickname": "小明"},
                    "auth": {"accessToken": blank, "refreshToken": "RT-1"}
                }),
                WbVariant::Cn,
            );
            assert!(imported.is_none(), "空 accessToken（{blank:?}）不得被导入");
        }

        // 加密信封不受影响：仍原样保留，切换写回依赖它。
        let envelope = json!({"$wbEncrypted": 1, "envelope": "enc"});
        let imported = imported_account_from_root(
            json!({
                "account": {"uid": "u-1"},
                "auth": {"accessToken": envelope.clone()}
            }),
            WbVariant::Cn,
        )
        .expect("加密信封 accessToken 必须可导入");
        assert_eq!(imported["access_token"], envelope);
    }

    #[test]
    fn imported_account_records_source_variant() {
        let account = imported_account_from_root(
            json!({
                "account": {"uid": "u-ai"},
                "auth": {"accessToken": "at-ai", "domain": "www.workbuddy.ai"}
            }),
            WbVariant::Ai,
        )
        .expect("auth payload should import");

        assert_eq!(account["variant"], "ai");
        assert_eq!(
            crate::modules::account::variant_of(&account),
            WbVariant::Ai,
            "导入账号自带档位，无需依赖域名兜底"
        );
    }

    // -----------------------------------------------------------------------
    // 导出 `lastRefreshTime`：写真实刷新时刻，不得用导出时刻兜底
    // -----------------------------------------------------------------------

    /// 只在临时目录内构造假凭据，导出的所有用例都零网络请求。
    fn export_fixture(auth_raw: Value, refreshed_at: Option<i64>) -> Value {
        let mut acc = json!({
            "uid": "u-export",
            "access_token": "test-access-token",
            "refresh_token": "test-refresh-token",
            "auth_raw": auth_raw,
        });
        if let Some(ts) = refreshed_at {
            acc["refreshedAt"] = json!(ts);
        }
        acc
    }

    /// 已记录的刷新时刻必须原样保留（两种历史结构都要认），无记录时写 0。
    #[test]
    fn export_keeps_recorded_last_refresh_time_instead_of_export_clock() {
        let recorded = 1_789_603_905_533_i64;
        for auth_raw in [
            json!({"lastRefreshTime": recorded}),
            json!({"auth": {"lastRefreshTime": recorded}}),
        ] {
            let auth = build_auth_obj(&export_fixture(auth_raw.clone(), None));
            assert_eq!(
                auth["lastRefreshTime"],
                json!(recorded),
                "已记录的刷新时刻必须保留: {auth_raw}"
            );
            assert_ne!(
                auth["lastRefreshTime"],
                json!(now_ms()),
                "导出时刻不得冒充刷新时刻"
            );
        }

        let auth = build_auth_obj(&export_fixture(json!({}), None));
        assert_eq!(auth["lastRefreshTime"], json!(0));
    }

    /// 账号库 `refreshedAt` 与已记录值取最大：谁更新用谁。
    #[test]
    fn export_uses_max_of_library_and_recorded_refresh_time() {
        let newer = 1_789_700_000_000_i64;
        let older = 1_789_600_000_000_i64;

        let auth = build_auth_obj(&export_fixture(
            json!({"auth": {"lastRefreshTime": older}}),
            Some(newer),
        ));
        assert_eq!(auth["lastRefreshTime"], json!(newer));

        // 官方客户端可能在本工具之外刷新过，此时认证文件的记录更新。
        let auth = build_auth_obj(&export_fixture(
            json!({"auth": {"lastRefreshTime": newer}}),
            Some(older),
        ));
        assert_eq!(auth["lastRefreshTime"], json!(newer));
    }

    /// 重复导出不得推进时钟：两次写出的 `lastRefreshTime` 必须一致。
    #[test]
    fn repeated_export_does_not_advance_last_refresh_time() {
        let dir = TempAuthDir::new();
        let path = dir.auth_path(WbVariant::Cn);
        let recorded = 1_789_600_000_000_i64;
        let account = export_fixture(json!({"auth": {"lastRefreshTime": recorded}}), None);

        write_account_to_auth_file_at(&account, &path).unwrap();
        let first = read_auth_file_at(&path).unwrap();
        assert_eq!(first["auth"]["lastRefreshTime"], json!(recorded));

        write_account_to_auth_file_at(&account, &path).unwrap();
        let second = read_auth_file_at(&path).unwrap();
        assert_eq!(second["auth"]["lastRefreshTime"], json!(recorded));
        assert_eq!(second["auth"]["accessToken"], "test-access-token");
    }

    /// 整数字符串与秒级（10 位）时间戳都要归一成毫秒。
    #[test]
    fn export_accepts_string_and_second_precision_timestamps() {
        let expected_ms = 1_789_603_905_533_i64;
        let expected_s = 1_789_603_905_000_i64;
        for (recorded, expected) in [
            (json!("1789603905"), expected_s),
            (json!("1789603905533"), expected_ms),
            (json!(1789603905), expected_s),
            (json!(1789603905533_i64), expected_ms),
        ] {
            for raw in [
                json!({"lastRefreshTime": recorded.clone()}),
                json!({"auth": {"lastRefreshTime": recorded.clone()}}),
            ] {
                let auth = build_auth_obj(&export_fixture(raw, None));
                assert_eq!(
                    auth["lastRefreshTime"],
                    json!(expected),
                    "记录值 {recorded} 归一错误"
                );
            }
        }

        // 账号库的 `refreshedAt` 同样接受字符串秒级。
        let mut acc = export_fixture(json!({}), None);
        acc["refreshedAt"] = json!("1789603905");
        assert_eq!(build_auth_obj(&acc)["lastRefreshTime"], json!(expected_s));
    }

    /// 非法 / 非正数 / 未来时间一律按未知写 0（不能用导出时刻兜底）。
    #[test]
    fn export_writes_zero_for_unknown_invalid_or_future_refresh_time() {
        let now = now_ms();
        for auth_raw in [
            json!({}),
            json!({"lastRefreshTime": 0}),
            json!({"lastRefreshTime": -1}),
            json!({"lastRefreshTime": "not-a-number"}),
            json!({"lastRefreshTime": null}),
            json!({"lastRefreshTime": now + 60_000}),
            json!({"auth": {"lastRefreshTime": now + 86_400_000}}),
        ] {
            let auth = build_auth_obj(&export_fixture(auth_raw.clone(), None));
            assert_eq!(
                auth["lastRefreshTime"],
                json!(0),
                "非法/未来时间必须写 0: {auth_raw}"
            );
        }

        // `refreshedAt` 是未来时同样不能兜底成其它值。
        let mut acc = export_fixture(json!({}), None);
        acc["refreshedAt"] = json!(now + 60_000);
        assert_eq!(build_auth_obj(&acc)["lastRefreshTime"], json!(0));
    }

    /// 加密信封必须原样写回，同时照常回填真实刷新时刻。
    #[test]
    fn export_preserves_encrypted_envelope_while_recording_refresh_time() {
        let dir = TempAuthDir::new();
        let path = dir.auth_path(WbVariant::Ai);
        let envelope = json!({"$wbEncrypted": 1, "envelope": {"v": 1, "wrapped": "test"}});
        let recorded = 1_789_600_000_000_i64;
        let account = json!({
            "uid": "u-envelope",
            "access_token": envelope.clone(),
            "refresh_token": envelope.clone(),
            "auth_raw": {"auth": {"lastRefreshTime": recorded}},
        });

        write_account_to_auth_file_at(&account, &path).unwrap();

        let written = read_auth_file_at(&path).unwrap();
        assert_eq!(written["auth"]["accessToken"], envelope);
        assert_eq!(written["auth"]["refreshToken"], envelope);
        assert_eq!(written["auth"]["lastRefreshTime"], json!(recorded));
    }

    /// 桌面端 OAuth 账号：auth_raw 只有平铺 auth 字段（无 refreshExpiresAt），账号记录顶层有
    /// refreshExpiresAt；build_auth_obj 必须用它而不是回退成 access 的 expiresAt，且
    /// expiresIn/refreshExpiresIn 按官方口径相对 lastRefreshTime 计算。
    #[test]
    fn oauth_account_uses_account_refresh_expiry_and_duration_relative_to_last_refresh() {
        let refreshed = 1_798_117_978_307_i64;
        let expires_at = refreshed + 2_419_200_000_i64;
        let refresh_expires_at = refreshed + 2_591_999_000_i64;
        let acc = json!({
            "uid": "u-oauth",
            "access_token": "test-access-token",
            "refresh_token": "test-refresh-token",
            "expiresAt": expires_at,
            "refreshExpiresAt": refresh_expires_at,
            "refreshedAt": refreshed,
            "auth_raw": {
                "accessToken": "test-access-token",
                "refreshToken": "test-refresh-token",
                "expiresIn": 2_419_200_i64,
                "refreshExpiresIn": 2_591_999_i64,
                "sessionState": "sess-1",
                "scope": "acr offline_access profile",
                "tokenType": "Bearer",
                "domain": "www.codebuddy.cn"
            }
        });
        let auth = build_auth_obj(&acc);
        assert_eq!(auth["refreshExpiresAt"], json!(refresh_expires_at));
        assert_eq!(auth["expiresIn"], json!(2_419_200_i64));
        assert_eq!(auth["refreshExpiresIn"], json!(2_591_999_i64));
        assert_eq!(auth["lastRefreshTime"], json!(refreshed));
        assert_eq!(auth["sessionState"], json!("sess-1"));
    }

    /// `refreshExpiresAt` 在历史导入 / 旧记录里可能是秒级：桌面端写出必须归一为毫秒
    /// （账号顶层与 auth_raw 内层都归一），否则官方客户端会把 refresh 到期当成 1970 已过期。
    #[test]
    fn build_auth_obj_normalizes_seconds_refresh_expires_at() {
        let refreshed = 1_798_117_978_307_i64;
        let expires_at = refreshed + 2_419_200_000_i64;
        let refresh_secs = (refreshed + 2_591_999_000_i64) / 1000;
        let refresh_ms = refresh_secs * 1000;
        let expected_in = (refresh_ms - refreshed) / 1000;

        // 账号顶层秒级
        let top = json!({
            "uid": "u-sec-top",
            "access_token": "tok",
            "refresh_token": "rt",
            "expiresAt": expires_at,
            "refreshExpiresAt": refresh_secs,
            "refreshedAt": refreshed,
            "auth_raw": { "sessionState": "s", "scope": "acr" }
        });
        let auth = build_auth_obj(&top);
        assert_eq!(auth["refreshExpiresAt"], json!(refresh_ms));
        assert_eq!(auth["refreshExpiresIn"], json!(expected_in));

        // auth_raw 内层秒级：保留该键但就地归一，不让旧秒值留在 auth 文件里。
        let inner = json!({
            "uid": "u-sec-inner",
            "access_token": "tok",
            "refresh_token": "rt",
            "expiresAt": expires_at,
            "refreshedAt": refreshed,
            "auth_raw": { "refreshExpiresAt": refresh_secs, "expiresIn": 2_419_200 }
        });
        let auth = build_auth_obj(&inner);
        assert_eq!(auth["refreshExpiresAt"], json!(refresh_ms));
        assert_eq!(auth["refreshExpiresIn"], json!(expected_in));
    }
