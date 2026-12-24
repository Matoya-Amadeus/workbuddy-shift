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
        assert_eq!(v["id"], "Tencent-Cloud.genie-ide");
    }

    #[test]
    fn session_json_uses_real_refresh_expiry_and_refreshed_at() {
        let acc = json!({
            "uid": "u-42",
            "access_token": "tok-abc",
            "refresh_token": "rt-1",
            "domain": "www.codebuddy.cn",
            "expiresAt": 1800244992988_i64,
            "refreshedAt": 1790000000000_i64,
            "refreshExpiresAt": 1800417791988_i64,
            "auth_raw": {
                "expiresIn": 2419200_i64,
                "refreshExpiresIn": 2591999_i64,
                "sessionState": "sess-state-1",
                "scope": "acr offline_access profile",
                "tokenType": "Bearer",
                "domain": "www.codebuddy.cn",
            }
        });
        let v: Value = serde_json::from_str(&build_session_json(&acc)).unwrap();
        assert_eq!(v["auth"]["refreshExpiresAt"], json!(1800417791988_i64));
        assert_eq!(v["auth"]["refreshExpiresIn"], json!(2591999_i64));
        assert_eq!(v["auth"]["expiresIn"], json!(2419200_i64));
        assert_ne!(v["auth"]["refreshExpiresAt"], json!(0));
        assert_eq!(v["auth"]["lastRefreshTime"], json!(1790000000000_i64));
        assert_eq!(v["auth"]["sessionState"], json!("sess-state-1"));
        assert_eq!(v["auth"]["scope"], json!("acr offline_access profile"));

        // 缺 refreshedAt 退回当前时间；缺 sessionState / scope 时不写键（不伪造空串/null）
        let mut acc = acc;
        acc.as_object_mut().unwrap().remove("refreshedAt");
        acc["auth_raw"] = json!({"expiresIn": 2419200_i64, "refreshExpiresIn": 2591999_i64});
        let before = crate::modules::config::now_ms();
        let v: Value = serde_json::from_str(&build_session_json(&acc)).unwrap();
        let last = v["auth"]["lastRefreshTime"].as_i64().unwrap_or(0);
        assert!(
            last >= before && last <= crate::modules::config::now_ms(),
            "缺省 lastRefreshTime 应取当前时间，实际 {last}"
        );
        assert!(v["auth"].get("sessionState").is_none());
        assert!(v["auth"].get("scope").is_none());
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
        let key = crate::modules::vscode_cn_inject::secret_storage_item_key_for(
            &crate::modules::vscode_cn_inject::CODEBUDDY_INTL_TARGET,
        );
        assert!(key.contains("planning-genie.new.accessToken"));
        assert!(!key.contains("accessTokencn"));
        assert!(key.starts_with("secret://"));
    }

    #[test]
    fn ide_image_name_is_codebuddy_not_cn() {
        for yes in [
            "CodeBuddy.exe",
            "CodeBuddy",
            "WorkBuddy Code.exe",
            "WorkBuddy Code",
            "workbuddy code.EXE",
        ] {
            assert!(is_codebuddy_ide_image_name(yes), "{yes}");
        }
        for no in [
            "CodeBuddy CN.exe",
            "WorkBuddy Code CN.exe",
            "WorkBuddy Code CN",
            "WorkBuddy.exe",
            "WorkBuddyAI.exe",
            "workbuddy-shift.exe",
            "crashpad_handler.exe",
        ] {
            assert!(!is_codebuddy_ide_image_name(no), "{no}");
        }
        for yes in [
            r"C:\Users\A\AppData\Local\Programs\WorkBuddy Code\WorkBuddy Code.exe",
            r"C:\Users\Zhou\AppData\Local\Programs\CodeBuddy\CodeBuddy.exe",
            "WorkBuddy Code.exe",
            "CodeBuddy.exe",
        ] {
            assert!(is_codebuddy_ide_windows_exe(yes), "{yes}");
        }
        for no in [
            r"C:\Users\A\AppData\Local\Programs\WorkBuddy Code CN\WorkBuddy Code.exe",
            r"C:\Users\Zhou\AppData\Local\Programs\CodeBuddy CN\CodeBuddy.exe",
            r"C:\Users\Zhou\AppData\Local\Programs\CodeBuddy CN\CodeBuddy CN.exe",
            r"C:\Users\A\AppData\Local\Programs\WorkBuddy Code CN\WorkBuddy Code CN.exe",
            r"C:\x\workbuddy code cn\CodeBuddy.exe",
            "WorkBuddy Code CN.exe",
            r"D:\WorkBuddy\WorkBuddy.exe",
            r"C:\Tools\WorkBuddy AI\WorkBuddyAI.exe",
            "workbuddy-shift-desktop.exe",
        ] {
            assert!(!is_codebuddy_ide_windows_exe(no), "{no}");
        }
        assert!(path_contains_codebuddy_cn_dir(r"D:\a\WorkBuddy Code CN\b.exe"));
        assert!(path_contains_codebuddy_cn_dir(r"D:\a\CodeBuddy CN\b.exe"));
    }

    #[test]
    fn windows_ide_rows_drop_self_cn_and_crashpad() {
        let stdout = "\
1001|workbuddy-shift|C:\\apps\\workbuddy-shift.exe
1002|CodeBuddy CN|D:\\Programs\\CodeBuddy CN\\CodeBuddy CN.exe
1003|CodeBuddy|D:\\Users\\Zhou\\AppData\\Local\\Programs\\CodeBuddy\\CodeBuddy.exe
1004|crashpad_handler|C:\\x\\crashpad_handler.exe
1005|workbuddy-shift|
1006|CodeBuddy|C:\\Users\\Zhou\\AppData\\Local\\Programs\\CodeBuddy\\CodeBuddy.exe
1007|CodeBuddy|C:\\Users\\Zhou\\AppData\\Local\\Programs\\CodeBuddy CN\\CodeBuddy.exe
1008|WorkBuddy Code|C:\\Users\\A\\AppData\\Local\\Programs\\WorkBuddy Code\\WorkBuddy Code.exe
1009|WorkBuddy Code|C:\\Users\\A\\AppData\\Local\\Programs\\WorkBuddy Code CN\\WorkBuddy Code.exe
1010|WorkBuddy Code CN|C:\\Users\\A\\AppData\\Local\\Programs\\WorkBuddy Code CN\\WorkBuddy Code CN.exe
1011|workbuddy-shift-desktop|C:\\Users\\A\\WorkBuddy Code\\workbuddy-shift-desktop.exe
1012|WorkBuddy Code|C:\\Apps\\crashpad_handler.exe
";
        let kept: Vec<u32> = process::parse_windows_process_rows(stdout)
            .into_iter()
            .filter(keep_windows_ide_row)
            .map(|row| row.pid)
            .collect();
        assert_eq!(kept, vec![1003, 1006, 1008]);

        // tasklist 兜底只有裸映像名、无 exe_path：新旧国际名可保留，国内名不保留。
        let bare = |name: &str| process::WindowsProcessRow {
            pid: 1,
            name: name.to_string(),
            exe_path: None,
        };
        assert!(keep_windows_ide_row(&bare("WorkBuddy Code.exe")));
        assert!(keep_windows_ide_row(&bare("CodeBuddy.exe")));
        assert!(!keep_windows_ide_row(&bare("WorkBuddy Code CN.exe")));
        assert!(!keep_windows_ide_row(&bare("CodeBuddy CN.exe")));
    }

    #[test]
    fn windows_ide_fallback_candidates_include_local_and_program_files() {
        let cands = windows_ide_fallback_exe_candidates(
            Some(r"C:\Users\Zhou\AppData\Local"),
            Some(r"C:\Program Files"),
            Some(r"C:\Program Files (x86)"),
            Some("Zhou"),
            &['C'],
        );
        let base = PathBuf::from(r"C:\Users\Zhou\AppData\Local")
            .join("Programs");
        // 显式配对存在，且新形态排在旧形态之前。
        assert_eq!(
            cands[0],
            base.join("WorkBuddy Code").join("WorkBuddy Code.exe")
        );
        assert_eq!(cands[1], base.join("CodeBuddy").join("CodeBuddy.exe"));
        for (folder, exe) in [
            ("WorkBuddy Code", "WorkBuddy Code.exe"),
            ("CodeBuddy", "CodeBuddy.exe"),
        ] {
            assert!(cands.contains(&PathBuf::from(r"C:\Program Files").join(folder).join(exe)));
        }
        // 禁止笛卡尔积错配：新目录配旧 exe、旧目录配新 exe 均不出现。
        assert!(!cands.contains(&base.join("CodeBuddy").join("WorkBuddy Code.exe")));
        assert!(!cands.contains(&base.join("WorkBuddy Code").join("CodeBuddy.exe")));
        assert!(!cands.iter().any(|p| path_contains_codebuddy_cn_dir(&p.to_string_lossy())));
        // 去重：同一批候选重复扫盘符不会重复入列。
        let uniq: std::collections::HashSet<_> = cands.iter().collect();
        assert_eq!(uniq.len(), cands.len());
    }

    #[test]
    fn linux_ide_app_path_candidates_cover_old_and_renamed_exe() {
        for old in [
            "/usr/bin/codebuddy",
            "/usr/local/bin/codebuddy",
            "/opt/codebuddy/codebuddy",
        ] {
            assert!(LINUX_IDE_EXE_CANDIDATES.contains(&old), "缺少旧候选 {old}");
        }
        for new in [
            "/usr/bin/workbuddy-code",
            "/usr/local/bin/workbuddy-code",
            "/opt/workbuddy-code/workbuddy-code",
        ] {
            assert!(LINUX_IDE_EXE_CANDIDATES.contains(&new), "缺少新候选 {new}");
        }
        assert_eq!(LINUX_IDE_EXE_CANDIDATES.len(), 6);
        for candidate in LINUX_IDE_EXE_CANDIDATES {
            assert!(
                linux_exe_is_codebuddy_ide(Path::new(candidate)),
                "{candidate} 未被国际版谓词接受"
            );
        }
    }

    #[test]
    fn windows_ide_drive_fallback_uses_drive_root_not_drive_relative() {
        let cands = windows_ide_fallback_exe_candidates(None, None, None, Some("Zhou"), &['c']);
        let text: Vec<String> = cands
            .iter()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .collect();
        for expected in [
            "C:/Users/Zhou/AppData/Local/Programs/WorkBuddy Code/WorkBuddy Code.exe",
            "C:/Users/Zhou/AppData/Local/Programs/CodeBuddy/CodeBuddy.exe",
            "C:/Program Files/WorkBuddy Code/WorkBuddy Code.exe",
            "C:/Program Files/CodeBuddy/CodeBuddy.exe",
        ] {
            assert!(text.iter().any(|p| p == expected), "缺少 {expected}: {text:?}");
        }
        for path in &text {
            assert!(path.starts_with("C:/"), "盘符根丢失: {path}");
            assert!(
                !path.starts_with("C:Users") && !path.starts_with("C:Program Files"),
                "不得生成盘符相对路径: {path}"
            );
        }
        assert!(cands.iter().all(|p| is_codebuddy_ide_windows_exe(&p.to_string_lossy())));
    }

    #[test]
    fn windows_image_stem_is_panic_free_on_multibyte_names() {
        assert_eq!(windows_image_stem("中文.exe"), "中文");
        assert_eq!(windows_image_stem("微信.EXE"), "微信");
        assert_eq!(windows_image_stem(r"C:\中文目录\微信.exe"), "微信");
        assert_eq!(windows_image_stem("ab中c"), "ab中c");
        assert_eq!(windows_image_stem("中中中中"), "中中中中");
        assert_eq!(windows_image_stem("中中中.exe"), "中中中");
        assert_eq!(windows_image_stem("😀.exe"), "😀");
        assert_eq!(windows_image_stem("😀"), "😀");
        assert_eq!(windows_image_stem(""), "");
        assert!(!is_codebuddy_ide_image_name("中文.exe"));
        assert!(!is_codebuddy_ide_windows_exe(r"C:\中文目录\微信.exe"));
        assert!(!is_codebuddy_ide_image_name("中中中中"));
        assert!(is_codebuddy_ide_image_name(r"C:\中文目录\WorkBuddy Code.exe"));
    }

    #[test]
    fn linux_cmdline_matcher_accepts_intl_not_cn_or_switcher() {
        assert!(linux_cmdline_is_codebuddy_ide(
            "/opt/codebuddy/codebuddy --foo"
        ));
        assert!(linux_cmdline_is_codebuddy_ide("/usr/bin/CodeBuddy"));
        assert!(linux_exe_is_codebuddy_ide(Path::new("/usr/bin/codebuddy")));
        assert!(!linux_cmdline_is_codebuddy_ide("/usr/bin/workbuddy-shift"));
        assert!(!linux_cmdline_is_codebuddy_ide(
            "/opt/CodeBuddy CN/codebuddy-cn"
        ));
        assert!(!linux_cmdline_is_codebuddy_ide(
            "/opt/codebuddy/codebuddy --type=gpu-process"
        ));
        assert!(!linux_exe_is_codebuddy_ide(Path::new(
            "/usr/bin/codebuddy-cn"
        )));
    }

    #[test]
    fn linux_matchers_accept_workbuddy_code_but_not_cn_or_plain_workbuddy() {
        // 5.1 更名后的国际版主进程：WorkBuddy Code（路径含空格或连字符均可）。
        assert!(linux_cmdline_is_codebuddy_ide(
            "/opt/WorkBuddy Code/workbuddy-code --foo=1"
        ));
        assert!(linux_cmdline_is_codebuddy_ide(
            "/usr/bin/workbuddy-code --no-sandbox"
        ));
        assert!(linux_exe_is_codebuddy_ide(Path::new(
            "/opt/WorkBuddy Code/WorkBuddy Code"
        )));
        assert!(linux_exe_is_codebuddy_ide(Path::new(
            "/opt/WorkBuddy Code/WorkBuddy Code.exe"
        )));
        assert!(linux_exe_is_codebuddy_ide(Path::new(
            "/usr/bin/workbuddy-code"
        )));
        // 国内版（WorkBuddy Code CN / CodeBuddy CN）只归 CN，不是国际版。
        for line in [
            "/opt/WorkBuddy Code CN/workbuddy-code-cn",
            "/opt/workbuddy-code-cn/workbuddy-code-cn --foo",
            "/usr/bin/workbuddycodecn",
        ] {
            assert!(!linux_cmdline_is_codebuddy_ide(line), "{line}");
        }
        for name in [
            "/opt/WorkBuddy Code CN/WorkBuddy Code CN",
            "/opt/WorkBuddy Code CN/WorkBuddy Code CN.exe",
            "/usr/bin/workbuddy-code-cn",
            "/usr/bin/workbuddycodecn",
        ] {
            assert!(!linux_exe_is_codebuddy_ide(Path::new(name)), "{name}");
        }
        // Shift 自身与其它 WorkBuddy 桌面进程（不含 code）都不能认成 IDE。
        for line in [
            "/opt/workbuddy-shift/workbuddy-shift-desktop",
            "/opt/WorkBuddy/workbuddy --enable-logging",
            "/usr/bin/workbuddy",
            "/opt/WorkBuddy/WorkBuddy.exe",
        ] {
            assert!(!linux_cmdline_is_codebuddy_ide(line), "{line}");
        }
        for name in [
            "/opt/WorkBuddy/workbuddy",
            "/opt/WorkBuddy/WorkBuddy.exe",
            "/usr/bin/workbuddy-shift",
        ] {
            assert!(!linux_exe_is_codebuddy_ide(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn macos_ide_candidates_patterns_and_remap_cover_renamed_bundle() {
        assert_eq!(
            macos_ide_main_patterns(None),
            vec![
                "WorkBuddy Code.app/Contents/MacOS".to_string(),
                "CodeBuddy.app/Contents/MacOS".to_string()
            ]
        );
        assert_eq!(
            macos_ide_bundle_patterns(None),
            vec!["WorkBuddy Code.app".to_string(), "CodeBuddy.app".to_string()]
        );
        assert_eq!(
            macos_ide_main_patterns(Some(Path::new("/Applications/CodeBuddy.app"))),
            vec!["/Applications/CodeBuddy.app/Contents/MacOS".to_string()]
        );
        let home = Path::new("/Users/tester");
        let cands = macos_ide_app_candidates(home);
        assert_eq!(
            cands,
            vec![
                PathBuf::from("/Applications").join("WorkBuddy Code.app"),
                home.join("Applications").join("WorkBuddy Code.app"),
                PathBuf::from("/Applications").join("CodeBuddy.app"),
                home.join("Applications").join("CodeBuddy.app"),
            ]
        );
        assert!(cands
            .iter()
            .all(|p| !p.to_string_lossy().contains("CodeBuddy CN")));

        assert_eq!(
            remap_renamed_macos_app(Path::new("/Applications/CodeBuddy.app")),
            Some(Path::new("/Applications").join("WorkBuddy Code.app"))
        );
        assert_eq!(
            remap_renamed_macos_app(Path::new("/Users/u/Applications/CodeBuddy.app")),
            Some(Path::new("/Users/u/Applications").join("WorkBuddy Code.app"))
        );
        let new_hit = remap_renamed_macos_app(Path::new("/Applications/WorkBuddy Code.app"))
            .expect("mapped");
        assert_ne!(new_hit, PathBuf::from("/Applications/WorkBuddy Code.app"));
        assert_eq!(
            remap_renamed_macos_app(Path::new("/Applications/CodeBuddy CN.app")),
            None
        );
        assert_eq!(remap_renamed_macos_app(Path::new("/tmp/CodeBuddy")), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_ide_ps_filter_excludes_self_and_cn() {
        let self_pid = std::process::id();
        let stdout = format!(
            "{self_pid} /Applications/workbuddy-shift.app/Contents/MacOS/workbuddy-shift\n\
             6001 /Applications/CodeBuddy.app/Contents/MacOS/CodeBuddy --foo\n\
             6002 /Applications/CodeBuddy CN.app/Contents/MacOS/CodeBuddy CN\n\
             6003 /bin/zsh -c 'echo CodeBuddy.app mention via workbuddy-shift'\n\
             6004 /Applications/CodeBuddy.app/Contents/Resources/helper\n\
             6005 /Applications/WorkBuddy Code.app/Contents/MacOS/WorkBuddy Code\n\
             6006 /Applications/WorkBuddy Code CN.app/Contents/MacOS/WorkBuddy Code CN\n"
        );
        let main_kept = process::filter_ps_rows(&stdout, &macos_ide_main_patterns(None), self_pid);
        let main_pids: Vec<u32> = main_kept.iter().map(|(pid, _)| *pid).collect();
        assert_eq!(main_pids, vec![6001, 6005]);

        let bundle_kept =
            process::filter_ps_rows(&stdout, &macos_ide_bundle_patterns(None), self_pid);
        let bundle_pids: Vec<u32> = bundle_kept.iter().map(|(pid, _)| *pid).collect();
        assert_eq!(bundle_pids, vec![6001, 6004, 6005]);
    }

    /// secret 命中：`accessToken` 为 `uid+token` 形态时取前缀作为 uid。
    #[test]
    fn active_uid_prefers_secret() {
        let secret = Some(r#"{"accessToken":"uid-secret+TOKEN"}"#.to_string());
        let uid = resolve_active_uid(secret, Some("acc-from-state".to_string()), |_| {
            Some("uid-from-account".to_string())
        });
        assert_eq!(uid.as_deref(), Some("uid-secret"));
    }

    /// secret 读不出 uid（或没有 secret）时回退状态文件记录的账号 id → 账号库 uid。
    #[test]
    fn active_uid_falls_back_to_state_then_account_library() {
        let state_only = resolve_active_uid(None, Some("acc-from-state".to_string()), |id| {
            (id == "acc-from-state").then(|| "uid-from-account".to_string())
        });
        assert_eq!(state_only.as_deref(), Some("uid-from-account"));

        // secret 存在但没有可解析的 uid：同样走回退链（与国内版 `active_cn_ide_uid` 同序）。
        let no_uid_in_secret = resolve_active_uid(
            Some(r#"{"token":"T1"}"#.to_string()),
            Some("acc-from-state".to_string()),
            |_| Some("uid-from-account".to_string()),
        );
        assert_eq!(no_uid_in_secret.as_deref(), Some("uid-from-account"));

        // 状态文件指向的账号已不在账号库：视为未登录。
        assert_eq!(
            resolve_active_uid(None, Some("acc-gone".to_string()), |_| None),
            None
        );
    }

    /// 非法 uid 一律视为未登录，且**不得**回退到状态文件顶替（否则会复制错账号树）。
    #[test]
    fn active_uid_rejects_unsafe_uid_without_fallback() {
        for uid in ["default", "Public", "a/b", "a\\b", ".."] {
            // 用 json! 序列化，保证反斜杠等字符按 JSON 规则转义（手拼字符串会变成 \b 转义符）。
            let secret = json!({ "accessToken": format!("{uid}+TOKEN") }).to_string();
            let from_secret =
                resolve_active_uid(Some(secret), Some("acc-from-state".to_string()), |_| {
                    Some("uid-from-account".to_string())
                });
            assert_eq!(from_secret, None, "secret uid={uid:?} 应视为未登录");
        }
        // 账号库回退拿到非法 uid 时同样拒绝。
        assert_eq!(
            resolve_active_uid(None, Some("acc".to_string()), |_| Some(
                "default".to_string()
            )),
            None
        );
    }
