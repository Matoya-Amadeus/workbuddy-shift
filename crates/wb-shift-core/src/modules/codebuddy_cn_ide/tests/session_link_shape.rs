    // P0-7：build_session_json 与 IDE 原生 `Tencent-Cloud.genie-ide-cn@codebuddycn.info` 形状对齐。
    // 原生 auth 键集：accessToken/domain/expiresAt/expiresIn/lastRefreshTime/refreshExpiresAt/
    // refreshExpiresIn/refreshToken/scope/sessionState/tokenType（scope 可选、sessionState 按 auth_raw 有无）。

    use super::session_link::build_session_json;

    fn shape_acc() -> Value {
        json!({
            "id": "acc-shape",
            "uid": "uid-shape",
            "variant": "cn",
            "nickname": "形状测试",
            "access_token": "at-shape",
            "refresh_token": "rt-shape",
            "domain": "www.codebuddy.cn",
            "expiresAt": 1_800_000_000_000_i64,
            "refreshedAt": 1_790_000_000_000_i64,
            "refreshExpiresAt": 1_801_000_000_000_i64,
            "auth_raw": {
                "sessionState": "sess-state-1",
                "scope": "acr offline_access profile",
                "domain": "www.codebuddy.cn",
                "tokenType": "Bearer",
                "expiresIn": 2419200_i64,
                "refreshExpiresIn": 2591999_i64,
            }
        })
    }

    #[test]
    fn session_json_mirrors_native_auth_fields_from_auth_raw() {
        let v: Value = serde_json::from_str(&build_session_json(&shape_acc())).unwrap();
        assert_eq!(v["auth"]["sessionState"], json!("sess-state-1"));
        assert_eq!(v["auth"]["scope"], json!("acr offline_access profile"));
        assert_eq!(v["auth"]["domain"], json!("www.codebuddy.cn"));
    }

    #[test]
    fn session_json_omits_missing_session_fields_instead_of_null() {
        let mut acc = shape_acc();
        acc["auth_raw"] = json!({});
        let v: Value = serde_json::from_str(&build_session_json(&acc)).unwrap();
        assert!(
            v["auth"].get("sessionState").is_none(),
            "缺 sessionState 时不得写 null/空串：{}",
            v["auth"]
        );
        assert!(
            v["auth"].get("scope").is_none(),
            "缺 scope 时不得写 null/空串：{}",
            v["auth"]
        );
        // 原生 auth 里恒有 domain；缺 auth_raw.domain 时回落到账号档位域名
        assert_eq!(v["auth"]["domain"], json!("www.codebuddy.cn"));
    }

    #[test]
    fn session_json_uses_refreshed_at_for_last_refresh_time() {
        let v: Value = serde_json::from_str(&build_session_json(&shape_acc())).unwrap();
        assert_eq!(v["auth"]["lastRefreshTime"], json!(1_790_000_000_000_i64));

        // 缺 refreshedAt：退回当前时间（不得写 0）
        let mut acc = shape_acc();
        acc.as_object_mut().unwrap().remove("refreshedAt");
        let before = crate::modules::config::now_ms();
        let v: Value = serde_json::from_str(&build_session_json(&acc)).unwrap();
        let last = v["auth"]["lastRefreshTime"].as_i64().unwrap_or(0);
        assert!(
            last >= before && last <= crate::modules::config::now_ms(),
            "缺省 lastRefreshTime 应取当前时间，实际 {last}"
        );

        // 未来时间（时钟偏差）：钳到 now，不把未来时间写进 lastRefreshTime
        let mut future = shape_acc();
        future["refreshedAt"] = json!(crate::modules::config::now_ms() + 7 * 24 * 3600 * 1000_i64);
        let v: Value = serde_json::from_str(&build_session_json(&future)).unwrap();
        let last = v["auth"]["lastRefreshTime"].as_i64().unwrap_or(0);
        assert!(
            last <= crate::modules::config::now_ms(),
            "未来 refreshedAt 应钳到 now，实际 {last}"
        );

        // 秒级时间戳归一化为毫秒
        let mut seconds = shape_acc();
        seconds["refreshedAt"] = json!(1_790_000_000_i64);
        let v: Value = serde_json::from_str(&build_session_json(&seconds)).unwrap();
        assert_eq!(v["auth"]["lastRefreshTime"], json!(1_790_000_000_000_i64));
    }

    #[test]
    fn session_json_keeps_existing_top_level_and_account_shape() {
        // 回归护栏：顶层与 account/auth 既有字段不变
        let v: Value = serde_json::from_str(&build_session_json(&shape_acc())).unwrap();
        assert_eq!(v["id"], json!("Tencent-Cloud.genie-ide-cn"));
        assert_eq!(v["token"], json!("at-shape"));
        assert_eq!(v["refreshToken"], json!("rt-shape"));
        assert_eq!(v["accessToken"], json!("uid-shape+at-shape"));
        assert_eq!(v["converted"], json!(true));
        assert_eq!(v["account"]["uid"], json!("uid-shape"));
        assert_eq!(v["account"]["id"], json!("uid-shape"));
        assert_eq!(v["account"]["label"], json!("形状测试"));
        assert_eq!(v["account"]["pluginEnabled"], json!(true));
        assert_eq!(v["account"]["lastLogin"], json!(true));
        assert_eq!(v["auth"]["accessToken"], json!("at-shape"));
        assert_eq!(v["auth"]["refreshToken"], json!("rt-shape"));
        assert_eq!(v["auth"]["tokenType"], json!("Bearer"));
        assert_eq!(v["auth"]["expiresAt"], json!(1_800_000_000_000_i64));
        assert_eq!(v["auth"]["expiresIn"], json!(2419200_i64));
        assert_eq!(v["auth"]["refreshExpiresIn"], json!(2591999_i64));
        assert_eq!(v["auth"]["refreshExpiresAt"], json!(1_801_000_000_000_i64));
    }
