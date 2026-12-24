    #[test]
    fn session_json_includes_uid_plus_token() {
        let acc = json!({
            "uid": "u-42",
            "nickname": "测试",
            "access_token": "tok-abc",
            "refresh_token": "rt-1",
            "domain": "www.codebuddy.cn",
            "expiresAt": 1234567890_i64,
        });
        let s = build_session_json(&acc);
        let v: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v["accessToken"], "u-42+tok-abc");
        assert_eq!(v["token"], "tok-abc");
        assert_eq!(v["auth"]["accessToken"], "tok-abc");
        assert_eq!(v["account"]["uid"], "u-42");
        assert_eq!(v["id"], "Tencent-Cloud.genie-ide-cn");
    }

    #[test]
    fn session_json_uses_real_refresh_expiry_not_zero() {
        // 账号库真实字段：refreshExpiresAt 与 auth_raw 的秒数；旧实现写死 refreshExpiresAt=0、
        // refreshExpiresIn=0、expiresIn=expiresAt（绝对时间戳），导致 IDE 判定 refresh token 失效。
        let acc = json!({
            "uid": "u-42",
            "access_token": "tok-abc",
            "refresh_token": "rt-1",
            "domain": "www.codebuddy.cn",
            "expiresAt": 1800244992988_i64,
            "refreshExpiresAt": 1800417791988_i64,
            "auth_raw": {
                "expiresIn": 2419200_i64,
                "refreshExpiresIn": 2591999_i64,
            }
        });
        let v: Value = serde_json::from_str(&build_session_json(&acc)).unwrap();
        assert_eq!(v["auth"]["refreshExpiresAt"], json!(1800417791988_i64));
        assert_eq!(v["auth"]["refreshExpiresIn"], json!(2591999_i64));
        assert_eq!(v["auth"]["expiresIn"], json!(2419200_i64));
        assert_ne!(v["auth"]["refreshExpiresAt"], json!(0));
    }

    #[test]
    fn outgoing_account_from_secret_picks_previous_live_and_skips_target() {
        use crate::modules::vscode_cn_inject::CodeBuddyIdeFlavor;
        let uid_a = "uid-a";
        let uid_b = "uid-b";
        let secret = json!({
            "account": { "uid": uid_a },
            "auth": { "refreshToken": "rt-a" }
        })
        .to_string();
        let accounts = vec![
            json!({ "id": "acc-a", "uid": uid_a, "variant": "cn" }),
            json!({ "id": "acc-b", "uid": uid_b, "variant": "cn" }),
        ];
        // 当前 IDE 登录 A、目标是 B → 切走账号 = A（note_switch_outcome 的 previous_live）
        let prev = outgoing_account_from_secret(
            Some(&secret),
            CodeBuddyIdeFlavor::Cn,
            uid_b,
            &accounts,
        )
        .expect("应解析出切走账号 A");
        assert_eq!(prev["id"], json!("acc-a"));
        // 目标就是当前 live（A）→ 不算「切走另一个账号」
        assert!(outgoing_account_from_secret(
            Some(&secret),
            CodeBuddyIdeFlavor::Cn,
            uid_a,
            &accounts
        )
        .is_none());
        // 无 secret / 非法秘密 / 账号库无匹配 → None
        assert!(outgoing_account_from_secret(
            None,
            CodeBuddyIdeFlavor::Cn,
            uid_b,
            &accounts
        )
        .is_none());
        assert!(outgoing_account_from_secret(
            Some("not json"),
            CodeBuddyIdeFlavor::Cn,
            uid_b,
            &accounts
        )
        .is_none());
        assert!(outgoing_account_from_secret(
            Some(&secret),
            CodeBuddyIdeFlavor::Cn,
            uid_b,
            &accounts[1..]
        )
        .is_none());
    }

    #[tokio::test]
    async fn plaintext_write_guard_rejects_snapshot_superseded_by_refresh() {
        use crate::modules::config::HOME_ENV_VAR;
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!(
            "wb-ide-plaintext-guard-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).expect("创建沙箱");
        let previous_home = std::env::var_os(HOME_ENV_VAR);
        std::env::set_var(HOME_ENV_VAR, &root);

        let snapshot = json!({
            "id": "acc-guard",
            "uid": "uid-guard",
            "variant": "cn",
            "access_token": "at-old",
            "refresh_token": "rt-old",
            "refreshedAt": 1_790_000_000_000_i64,
            "expiresAt": 1_900_000_000_000_i64,
        });
        crate::modules::account::save_accounts(std::slice::from_ref(&snapshot)).expect("写账号库");
        // 磁盘与快照同一代 → 放行
        assert!(
            verify_plaintext_snapshot_current(&snapshot, "acc-guard").is_ok(),
            "未被刷新超越的快照应放行"
        );

        // 切换期间账号库被刷新（refreshedAt 更新）→ 放弃写回
        let refreshed = json!({
            "id": "acc-guard",
            "uid": "uid-guard",
            "variant": "cn",
            "access_token": "at-new",
            "refresh_token": "rt-new",
            "refreshedAt": 1_790_000_001_000_i64,
            "expiresAt": 1_900_000_000_000_i64,
        });
        crate::modules::account::save_accounts(std::slice::from_ref(&refreshed))
            .expect("写账号库");
        let err = verify_plaintext_snapshot_current(&snapshot, "acc-guard").unwrap_err();
        assert!(
            err.contains("放弃写回") || err.contains("已被刷新"),
            "应明确说明放弃写回，实际: {err}"
        );

        match previous_home {
            Some(value) => std::env::set_var(HOME_ENV_VAR, value),
            None => std::env::remove_var(HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 造一个带 `iat` 的假 JWT（同 handoff 测试的口径）。
    ///
    /// 仅 macOS 用例 [`reconcile_adopts_ide_newer_generation_before_gate`] 使用；不加 cfg 时
    /// 非 macOS 的 `--all-targets` clippy 会以 dead_code 报错（Windows cfg 门禁实测）。
    #[cfg(target_os = "macos")]
    fn fake_jwt_rec(iat: i64) -> String {
        use base64::Engine;
        let enc = |bytes: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        format!(
            "{}.{}.sig",
            enc(br#"{"alg":"HS256"}"#),
            enc(format!(r#"{{"iat":{iat}}}"#).as_bytes())
        )
    }

    /// 切号前收敛：IDE 已把目标账号轮换到新一代而 owner 还是 shift 时，必须先回填账号库
    /// （0 HTTP），让前置闸落到「空操作」而不是把旧代明文写回 IDE 覆盖客户端新代。
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn reconcile_adopts_ide_newer_generation_before_gate() {
        use crate::modules::config::HOME_ENV_VAR;
        use crate::modules::credential_owner::{read_owner_file, OwnerFileState, OwnerHolder, OwnerState};
        use crate::modules::vscode_cn_inject::{
            inject_codebuddy_ide_secret, CodeBuddyIdeFlavor,
        };
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!(
            "wb-ide-reconcile-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).expect("创建沙箱");
        let previous_home = std::env::var_os(HOME_ENV_VAR);
        std::env::set_var(HOME_ENV_VAR, &root);
        let vscdb_dir = std::env::temp_dir().join(format!(
            "wb-ide-reconcile-vscdb-{}",
            uuid::Uuid::new_v4().simple()
        ));

        let t0 = 1_790_000_000_000_i64;
        let t1 = 1_790_000_600_000_i64;
        let acc = json!({
            "id": "acc-rec",
            "uid": "uid-rec",
            "variant": "cn",
            "access_token": fake_jwt_rec(t0),
            "refresh_token": "rt-g1",
            "refreshedAt": t0,
            "expiresAt": t1 + 86_400_000_i64,
        });
        crate::modules::account::save_accounts(std::slice::from_ref(&acc)).expect("写账号库");
        crate::modules::credential_owner::seed_owner_shift_for_test(&acc);

        // IDE 已自行轮换到 G2（新 iat / 新 lastRefreshTime）
        let secret = json!({
            "account": { "uid": "uid-rec" },
            "auth": {
                "accessToken": fake_jwt_rec(t1),
                "refreshToken": "rt-g2",
                "refreshExpiresAt": t1 + 86_400_000_i64,
                "lastRefreshTime": t1,
            }
        })
        .to_string();
        inject_codebuddy_ide_secret(CodeBuddyIdeFlavor::Cn, &secret, Some(&vscdb_dir))
            .expect("写入 IDE secret");

        // 收敛：回填账号库 + owner → official_client/holder=codebuddy_ide
        assert!(
            reconcile_ide_newer_generation(CodeBuddyIdeFlavor::Cn, "acc-rec", &acc, Some(&vscdb_dir)),
            "IDE 新一代应被收敛回填"
        );
        let stored = crate::modules::account::find_account("acc-rec").expect("账号在库");
        assert_eq!(stored["refresh_token"], json!("rt-g2"), "账号库追上 IDE 新代");
        assert_eq!(stored["refreshedAt"], json!(t1));
        let OwnerFileState::Loaded(owner) = read_owner_file() else {
            panic!("owner 文件应可读");
        };
        let rec = owner.get("acc-rec").expect("owner 记录");
        assert_eq!(rec.owner, OwnerState::OfficialClient);
        assert_eq!(rec.holder, Some(OwnerHolder::CodeBuddyIde));

        // 已是同代 → 不再动作
        assert!(!reconcile_ide_newer_generation(
            CodeBuddyIdeFlavor::Cn,
            "acc-rec",
            &stored,
            Some(&vscdb_dir)
        ));

        match previous_home {
            Some(value) => std::env::set_var(HOME_ENV_VAR, value),
            None => std::env::remove_var(HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&vscdb_dir);
    }

    #[tokio::test]
    async fn precheck_ide_switch_blocks_revoked_before_close() {
        use crate::modules::config::HOME_ENV_VAR;
        use crate::modules::credential_owner::{seed_owner_shift_for_test, seed_owner_state_for_test, OwnerState};
        use crate::modules::vscode_cn_inject::CodeBuddyIdeFlavor;
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!(
            "wb-ide-precheck-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).expect("创建沙箱");
        let previous_home = std::env::var_os(HOME_ENV_VAR);
        std::env::set_var(HOME_ENV_VAR, &root);

        let acc = json!({
            "id": "acc-precheck",
            "uid": "uid-precheck",
            "variant": "cn",
            "access_token": "at-1",
            "refresh_token": "rt-1",
        });
        crate::modules::account::save_accounts(std::slice::from_ref(&acc)).expect("写账号库");

        // revoked → 关闭 IDE 之前就应被拦截（不再关掉客户端后才报错）
        seed_owner_state_for_test(&acc, OwnerState::Revoked);
        let blocked = precheck_ide_switch(CodeBuddyIdeFlavor::Cn, "acc-precheck", &acc, None, None);
        assert!(blocked.is_err(), "revoked 账号应在 precheck 阶段被拦下");
        let msg = blocked.unwrap_err();
        assert!(msg.contains("停止") || msg.contains("阻止"), "应给出明确阻止文案: {msg}");

        // shift 且有指纹匹配 → 放行
        seed_owner_shift_for_test(&acc);
        assert!(
            precheck_ide_switch(CodeBuddyIdeFlavor::Cn, "acc-precheck", &acc, None, None).is_ok(),
            "shift 持有者应放行"
        );

        // 当前 live 就是目标（空操作切换）：official_client 无快照也应放行
        seed_owner_state_for_test(&acc, OwnerState::OfficialClient);
        assert!(
            precheck_ide_switch(
                CodeBuddyIdeFlavor::Cn,
                "acc-precheck",
                &acc,
                Some("uid-precheck"),
                None,
            )
            .is_ok(),
            "目标就是当前登录账号时应放行（空操作）"
        );
        // official_client 无快照且非当前 live → 拦截
        assert!(
            precheck_ide_switch(CodeBuddyIdeFlavor::Cn, "acc-precheck", &acc, None, None).is_err(),
            "official_client 无快照应拦截"
        );

        match previous_home {
            Some(value) => std::env::set_var(HOME_ENV_VAR, value),
            None => std::env::remove_var(HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 分槽模型：IDE 切号只按 `codebuddy_ide` 槽 / `shift` 槽判定，`workbuddy` 槽互不影响。
    #[tokio::test]
    async fn ide_switch_plan_uses_codebuddy_ide_slot_only() {
        use crate::modules::config::HOME_ENV_VAR;
        use crate::modules::credential_owner::{
            account_key, ide_switch_plan, seed_owner_shift_for_test, update_owner_file,
            ClientSwitchPath, OwnerFileState, SlotRecord, SlotState,
        };
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!(
            "wb-ide-plan-slot-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).expect("创建沙箱");
        let previous_home = std::env::var_os(HOME_ENV_VAR);
        std::env::set_var(HOME_ENV_VAR, &root);

        let acc = json!({
            "id": "acc-plan",
            "uid": "uid-plan",
            "variant": "cn",
            "access_token": "at-1",
            "refresh_token": "rt-plan",
        });
        crate::modules::account::save_accounts(std::slice::from_ref(&acc)).expect("写账号库");
        let key = account_key(&acc).expect("账号键");
        let fp = crate::modules::credential_owner::credential_fingerprint_of(&acc);
        let set_slot = |holder: Option<&str>, state: SlotState, fp: &str| {
            update_owner_file(|accounts| {
                let record = accounts.get_mut(&key).expect("记录");
                let slot = SlotRecord {
                    state,
                    generation: 1,
                    fingerprint: fp.to_string(),
                    rt_jti_prefix: String::new(),
                    updated_at: 1,
                    updated_by: "test".to_string(),
                    reason: "test".to_string(),
                };
                match holder {
                    None => record.slots.shift = slot,
                    Some("workbuddy") => record.slots.workbuddy = slot,
                    Some(_) => record.slots.codebuddy_ide = slot,
                }
            })
            .expect("写 owner");
        };

        // 1) Shift 槽持有且指纹一致 → PlaintextTransfer；指纹不一致 → GenerationMismatch。
        seed_owner_shift_for_test(&acc);
        assert_eq!(
            ide_switch_plan(&acc, false).expect("shift 持有应放行"),
            ClientSwitchPath::PlaintextTransfer
        );
        let mut tampered = acc.clone();
        tampered["refresh_token"] = json!("rt-other");
        assert!(ide_switch_plan(&tampered, false).is_err(), "shift 指纹不一致必须拦截");

        // 2) 只有 workbuddy 槽持有（IDE 槽 absent）→ 提示在 CodeBuddy IDE 中登录一次。
        let fresh = || {
            update_owner_file(|accounts| {
                let record = accounts.get_mut(&key).expect("记录");
                record.slots = crate::modules::credential_owner::AccountSlots::empty();
            })
            .expect("清槽");
        };
        fresh();
        set_slot(Some("workbuddy"), SlotState::OfficialClient, &fp);
        let err = ide_switch_plan(&acc, false).expect_err("IDE 未登录该账号应拦截");
        assert!(
            err.contains("CodeBuddy IDE") && err.contains("扫码登录一次"),
            "文案应指向在 IDE 中登录: {err}"
        );

        // 3) IDE 槽 official_client 非 live、无快照 → 拦截（IDE 不放开 PlaintextReclaim）。
        fresh();
        set_slot(Some("ide"), SlotState::OfficialClient, &fp);
        let err = ide_switch_plan(&acc, false).expect_err("IDE 无快照应拦截");
        assert!(err.contains("CodeBuddy IDE"), "{err}");

        // 4) 目标就是 IDE 当前 live 账号 → 空操作；该槽 revoked 时仍阻断。
        assert_eq!(
            ide_switch_plan(&acc, true).expect("live → Noop"),
            ClientSwitchPath::Noop
        );
        set_slot(Some("ide"), SlotState::Revoked, &fp);
        let err = ide_switch_plan(&acc, true).expect_err("revoked 粘性");
        assert!(err.contains("12153") || err.contains("吊销"), "{err}");

        // 5) IDE 槽交接中且无快照 → 拦截并提示重新登录。
        fresh();
        set_slot(Some("ide"), SlotState::HandoffPending, &fp);
        let err = ide_switch_plan(&acc, false).expect_err("handoff_pending 无快照");
        assert!(err.contains("CodeBuddy IDE"), "{err}");

        // 读回校验：记录仍可读（沿用 OwnerFileState 约束）。
        assert!(matches!(
            crate::modules::credential_owner::read_owner_file(),
            OwnerFileState::Loaded(_)
        ));

        match previous_home {
            Some(value) => std::env::set_var(HOME_ENV_VAR, value),
            None => std::env::remove_var(HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_token_from_uid_plus_form() {
        let (uid, token) = parse_token_from_secret("uid-1+ACCESS").unwrap();
        assert_eq!(uid.as_deref(), Some("uid-1"));
        assert_eq!(token, "ACCESS");
    }

    #[test]
    fn parse_token_from_session_json() {
        let secret = r#"{"token":"T1","accessToken":"u9+T1","account":{"uid":"u9"}}"#;
        let (uid, token) = parse_token_from_secret(secret).unwrap();
        assert_eq!(uid.as_deref(), Some("u9"));
        assert_eq!(token, "T1");
    }

    #[test]
    fn secret_key_helper_reexported_path() {
        let key = crate::modules::vscode_cn_inject::secret_storage_item_key();
        assert!(key.contains("planning-genie.new.accessTokencn"));
        assert!(key.starts_with("secret://"));
    }

    #[test]
    fn cn_image_name_is_exact_not_international_codebuddy() {
        assert!(is_codebuddy_cn_image_name("CodeBuddy CN.exe"));
        assert!(is_codebuddy_cn_image_name("codebuddy cn"));
        assert!(is_codebuddy_cn_image_name(
            r"D:\Users\Zhou\AppData\Local\Programs\CodeBuddy CN\CodeBuddy CN.exe"
        ));
        assert!(!is_codebuddy_cn_image_name("CodeBuddy.exe"));
        assert!(!is_codebuddy_cn_image_name("CodeBuddy"));
        assert!(!is_codebuddy_cn_image_name("WorkBuddy.exe"));
        assert!(!is_codebuddy_cn_image_name("workbuddy-shift.exe"));
        assert!(!is_codebuddy_cn_image_name("workbuddy-shift"));
        assert!(is_codebuddy_cn_windows_exe(
            r"C:\Users\Zhou\AppData\Local\Programs\CodeBuddy CN\CodeBuddy.exe"
        ));
        assert!(!is_codebuddy_cn_windows_exe(
            r"C:\Users\Zhou\AppData\Local\Programs\CodeBuddy\CodeBuddy.exe"
        ));
    }

    #[test]
    fn windows_cn_rows_drop_self_international_and_crashpad() {
        let stdout = "\
1001|workbuddy-shift|C:\\apps\\workbuddy-shift.exe
1002|CodeBuddy|D:\\Programs\\CodeBuddy\\CodeBuddy.exe
1003|CodeBuddy CN|D:\\Users\\Zhou\\AppData\\Local\\Programs\\CodeBuddy CN\\CodeBuddy CN.exe
1004|crashpad_handler|C:\\x\\crashpad_handler.exe
1005|workbuddy-shift|
1006|CodeBuddy|C:\\Users\\Zhou\\AppData\\Local\\Programs\\CodeBuddy CN\\CodeBuddy.exe
";
        let kept: Vec<u32> = process::parse_windows_process_rows(stdout)
            .into_iter()
            .filter(keep_windows_cn_row)
            .map(|row| row.pid)
            .collect();
        assert_eq!(kept, vec![1003, 1006]);
    }

    #[test]
    fn windows_cn_fallback_candidates_include_local_and_program_files() {
        let cands = windows_cn_fallback_exe_candidates(
            Some(r"C:\Users\Zhou\AppData\Local"),
            Some(r"C:\Program Files"),
            Some(r"C:\Program Files (x86)"),
            Some("Zhou"),
            &['C'],
        );
        let s: Vec<String> = cands
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        assert!(s
            .iter()
            .any(|p| p.contains("Programs") && p.contains("CodeBuddy CN.exe")));
        assert!(s
            .iter()
            .any(|p| p.contains("CodeBuddy CN") && p.contains("CodeBuddy.exe")));
        assert!(s
            .iter()
            .any(|p| p.contains("Program Files") && p.contains("CodeBuddy CN.exe")));
        assert!(!s
            .iter()
            .any(|p| { p.contains("CodeBuddy.exe") && !path_contains_codebuddy_cn_dir(p) }));
    }

    #[test]
    fn linux_cmdline_matcher_accepts_cn_not_switcher() {
        assert!(linux_cmdline_is_codebuddy_cn(
            "/opt/codebuddy-cn/codebuddy-cn --foo"
        ));
        assert!(linux_cmdline_is_codebuddy_cn("/usr/bin/CodeBuddy CN"));
        assert!(linux_exe_is_codebuddy_cn(Path::new(
            "/usr/bin/codebuddy-cn"
        )));
        assert!(!linux_cmdline_is_codebuddy_cn("/usr/bin/workbuddy-shift"));
        assert!(!linux_cmdline_is_codebuddy_cn(
            "/opt/codebuddy-cn/codebuddy-cn --type=gpu-process"
        ));
        assert!(!linux_exe_is_codebuddy_cn(Path::new("/usr/bin/codebuddy")));
    }

    #[test]
    fn linux_exe_matcher_accepts_real_package_names() {
        // deb 包（/usr/share/buddycn/buddycn）与 AppImage 命名都要认。
        assert!(linux_exe_is_codebuddy_cn(Path::new(
            "/usr/share/buddycn/buddycn"
        )));
        assert!(linux_exe_is_codebuddy_cn(Path::new(
            "/home/u/Applications/CodeBuddy_CN-1.2.3.AppImage"
        )));
        assert!(linux_exe_is_codebuddy_cn(Path::new(
            "/snap/bin/codebuddy-cn"
        )));
        assert!(linux_cmdline_is_codebuddy_cn(
            "/usr/share/buddycn/bin/buddycn --unity-launch"
        ));
        // 国际版与自家程序不算
        assert!(!linux_exe_is_codebuddy_cn(Path::new(
            "/opt/CodeBuddy/codebuddy"
        )));
        assert!(!linux_exe_is_codebuddy_cn(Path::new(
            "/opt/WorkBuddy/workbuddy"
        )));
        assert!(!linux_exe_is_codebuddy_cn(Path::new(
            "/home/u/Dev/workbuddy-shift/target/debug/workbuddy-shift-desktop"
        )));
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    #[test]
    fn linux_exec_program_drops_field_codes_and_env_prefix() {
        assert_eq!(
            linux_exec_program("/usr/share/buddycn/bin/buddycn %F").as_deref(),
            Some("/usr/share/buddycn/bin/buddycn")
        );
        assert_eq!(
            linux_exec_program("\"/opt/CodeBuddy CN/codebuddy-cn\" --flag %U").as_deref(),
            Some("/opt/CodeBuddy CN/codebuddy-cn")
        );
        assert_eq!(
            linux_exec_program("env FOO=1 /usr/bin/buddycn %U").as_deref(),
            Some("/usr/bin/buddycn")
        );
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    #[test]
    fn linux_desktop_entry_resolves_cn_and_skips_lookalikes() {
        let dir = std::env::temp_dir().join(format!("wb-cn-desktop-{}", uuid::Uuid::new_v4()));
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("buddycn");
        std::fs::write(&exe, b"#!/bin/sh\n").unwrap();
        let write = |name: &str, name_field: &str, exec: &str| {
            let path = dir.join(name);
            let body =
                format!("[Desktop Entry]\nType=Application\nName={name_field}\nExec={exec}\n");
            std::fs::write(&path, body).unwrap();
            path
        };

        // 真实 deb 包条目：Exec=/usr/share/buddycn/bin/buddycn %F
        let cn = write(
            "buddycn.desktop",
            "CodeBuddy CN",
            &format!("{} %F", exe.display()),
        );
        assert_eq!(linux_cn_exe_from_desktop_entry(&cn), Some(exe.clone()));

        // URL handler 同名同程序，但需要 URL 参数才能启动，不能当主入口
        let url = write(
            "buddycn-url-handler.desktop",
            "CodeBuddy CN - URL Handler",
            &format!("{} --open-url %U", exe.display()),
        );
        assert_eq!(linux_cn_exe_from_desktop_entry(&url), None);

        // 国际版 CodeBuddy 与自家 workbuddy-shift 都不算
        let intl = write(
            "codebuddy.desktop",
            "CodeBuddy",
            &format!("{} %U", exe.display()),
        );
        assert_eq!(linux_cn_exe_from_desktop_entry(&intl), None);
        let own = write(
            "workbuddy-shift.desktop",
            "workbuddy-shift",
            &format!("{} %U", exe.display()),
        );
        assert_eq!(linux_cn_exe_from_desktop_entry(&own), None);

        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 回归：真实发行包必须被发现并认成 CN。
    ///
    /// 只在装了 CN 桌面条目且条目可解析的机器上验证（CI 与未安装环境直接跳过）。
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    #[test]
    fn linux_finds_installed_cn_executable_from_desktop_entry() {
        let desktop_exe = linux_application_dirs().iter().find_map(|dir| {
            let entries = std::fs::read_dir(dir).ok()?;
            entries
                .flatten()
                .find_map(|entry| linux_cn_exe_from_desktop_entry(&entry.path()))
        });
        let Some(desktop_exe) = desktop_exe else {
            return;
        };
        assert!(
            linux_cn_exe_candidates().contains(&desktop_exe),
            "桌面条目指向的 {} 未出现在候选列表里",
            desktop_exe.display()
        );
        assert!(
            linux_exe_is_codebuddy_cn(&desktop_exe),
            "{} 未被认成 CodeBuddy CN",
            desktop_exe.display()
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_cn_pattern_fallback_does_not_match_international_codebuddy() {
        assert_eq!(
            macos_cn_main_patterns(None),
            vec!["CodeBuddy CN.app/Contents/MacOS".to_string()]
        );
        assert_eq!(
            macos_cn_bundle_patterns(None),
            vec!["CodeBuddy CN.app".to_string()]
        );
        assert_eq!(
            macos_cn_main_patterns(Some(Path::new("/Applications/CodeBuddy CN.app"))),
            vec!["/Applications/CodeBuddy CN.app/Contents/MacOS".to_string()]
        );
        let cands = macos_cn_app_candidates(Path::new("/Users/tester"));
        let s: Vec<String> = cands
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            s,
            vec![
                "/Applications/CodeBuddy CN.app".to_string(),
                "/Users/tester/Applications/CodeBuddy CN.app".to_string(),
            ]
        );
        assert!(!s.iter().any(|p| p.ends_with("CodeBuddy.app")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_cn_ps_filter_excludes_self_and_international() {
        let self_pid = std::process::id();
        let stdout = format!(
            "{self_pid} /Applications/workbuddy-shift.app/Contents/MacOS/workbuddy-shift\n\
             6001 /Applications/CodeBuddy CN.app/Contents/MacOS/CodeBuddy CN --foo\n\
             6002 /Applications/CodeBuddy.app/Contents/MacOS/CodeBuddy\n\
             6003 /bin/zsh -c 'echo CodeBuddy CN.app mention via workbuddy-shift'\n\
             6004 /Applications/CodeBuddy CN.app/Contents/Resources/helper\n"
        );
        let main_kept = process::filter_ps_rows(&stdout, &macos_cn_main_patterns(None), self_pid);
        let main_pids: Vec<u32> = main_kept.iter().map(|(pid, _)| *pid).collect();
        assert_eq!(main_pids, vec![6001]);

        let bundle_kept =
            process::filter_ps_rows(&stdout, &macos_cn_bundle_patterns(None), self_pid);
        let bundle_pids: Vec<u32> = bundle_kept.iter().map(|(pid, _)| *pid).collect();
        assert_eq!(bundle_pids, vec![6001, 6004]);
    }
