    /// 沙箱家目录守卫：进程级 `WB_SHIFT_HOME` 与全局测试锁共用，避免并行测试互相污染。
    struct VscodeStateHomeGuard {
        root: std::path::PathBuf,
        previous: Option<std::ffi::OsString>,
    }

    impl VscodeStateHomeGuard {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "wb-vscode-ext-state-{tag}-{}-{}",
                std::process::id(),
                super::now_ms()
            ));
            std::fs::create_dir_all(&root).expect("建沙箱家目录");
            let previous = std::env::var_os(crate::modules::config::HOME_ENV_VAR);
            std::env::set_var(crate::modules::config::HOME_ENV_VAR, &root);
            Self { root, previous }
        }
    }

    impl Drop for VscodeStateHomeGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(crate::modules::config::HOME_ENV_VAR, value),
                None => std::env::remove_var(crate::modules::config::HOME_ENV_VAR),
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[tokio::test]
    async fn clear_and_restore_active_account_state_missing_file_is_noop() {
        let _lock = crate::modules::TEST_ENV_LOCK.lock().await;
        let guard = VscodeStateHomeGuard::new("missing");
        assert_eq!(clear_active_account_state(), Ok(None));
        restore_active_account_state(None);
        assert!(
            !state_path().exists(),
            "原本没有状态文件时，清理与回滚都不得创建文件"
        );
        drop(guard);
    }

    #[tokio::test]
    async fn clear_active_account_state_without_active_id_keeps_original_bytes() {
        let _lock = crate::modules::TEST_ENV_LOCK.lock().await;
        let guard = VscodeStateHomeGuard::new("no-active");
        let original = br#"{"foo":"bar","updatedAt":1}"#;
        std::fs::create_dir_all(state_path().parent().unwrap()).expect("建 store 目录");
        std::fs::write(state_path(), original).expect("写状态文件");

        let previous = clear_active_account_state().expect("清理应成功");
        assert_eq!(previous.as_deref(), Some(original.as_slice()), "返回原字节");
        assert_eq!(
            std::fs::read(state_path()).expect("读状态文件"),
            original,
            "没有 activeAccountId 时不得改写文件"
        );
        restore_active_account_state(previous.as_deref());
        assert_eq!(std::fs::read(state_path()).unwrap(), original);
        drop(guard);
    }

    #[tokio::test]
    async fn clear_active_account_state_then_restore_keeps_original_bytes() {
        let _lock = crate::modules::TEST_ENV_LOCK.lock().await;
        let guard = VscodeStateHomeGuard::new("roundtrip");
        let original = r#"{"activeAccountId":"acc-1","nickname":"测试账号","updatedAt":1}"#.as_bytes();
        std::fs::create_dir_all(state_path().parent().unwrap()).expect("建 store 目录");
        std::fs::write(state_path(), original).expect("写状态文件");

        let previous = clear_active_account_state().expect("清理应成功");
        let cleared = std::fs::read(state_path()).expect("读清理后文件");
        let cleared_json: serde_json::Value = serde_json::from_slice(&cleared).expect("仍是 JSON");
        assert!(
            cleared_json.get("activeAccountId").is_none(),
            "清理后不得保留 activeAccountId"
        );
        assert_eq!(cleared_json["nickname"], "测试账号", "其它字段保留");

        restore_active_account_state(previous.as_deref());
        assert_eq!(
            std::fs::read(state_path()).expect("读回滚后文件"),
            original,
            "回滚必须逐字节恢复原文件（包括紧凑排版与非 ASCII 内容）"
        );
        drop(guard);
    }

    #[tokio::test]
    async fn restore_active_account_state_keeps_non_utf8_backup_bytes() {
        let _lock = crate::modules::TEST_ENV_LOCK.lock().await;
        let guard = VscodeStateHomeGuard::new("exact-bytes");
        // 备份字节可能包含非 UTF-8 段：回滚必须逐字节还原，不得经 String 有损转换。
        let original: &[u8] = b"{\"activeAccountId\":\"acc-1\",\"blob\":\"\xff\xfe\"}";
        std::fs::create_dir_all(state_path().parent().unwrap()).expect("建 store 目录");
        std::fs::write(state_path(), b"partial").expect("写半写入状态");

        restore_active_account_state(Some(original));
        assert_eq!(
            std::fs::read(state_path()).expect("读回滚后文件"),
            original,
            "回滚必须逐字节恢复原字节"
        );
        drop(guard);
    }
