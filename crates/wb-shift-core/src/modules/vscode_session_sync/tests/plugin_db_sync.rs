    /// 阶段③：插件 5.x JSONL 关联会话的快进同步（正文追加 + 目标账号 DB 推进）。
    #[tokio::test]
    async fn plugin_db_sync_fast_forwards_jsonl_and_touches_target_db() {
        let _env_lock = crate::modules::TEST_ENV_LOCK.lock().await;
        let fixture = Fixture::new("plugin-db-sync-ff");
        let home = fixture.base.join("sbox-home");
        std::fs::create_dir_all(&home).unwrap();
        let _guard = PdbHomeGuard::new(home.clone());
        let projects = home.join(".codebuddy").join("projects");
        pdb_write_jsonl(&projects, PDB_CBC_SRC, "marker");
        let src_db = pdb_create_db(&fixture, PDB_SRC_UID);
        let dst_db = pdb_create_db(&fixture, PDB_DST_UID);
        pdb_insert_row(&src_db, PDB_CBC_SRC, PDB_SRC_UID, "源会话", 5000, "cbc");
        write(
            &crate::modules::account::accounts_file_in(&fixture.store),
            &json!([
                {"id": "acc-src", "uid": PDB_SRC_UID, "variant": "cn"},
                {"id": "acc-dst", "uid": PDB_DST_UID, "variant": "cn"}
            ])
            .to_string(),
        );

        let report = crate::modules::vscode_session::copy_sessions_in_with(
            VSCODE_STORE,
            crate::modules::vscode_session::VSCODE_COPY,
            &fixture.root,
            &fixture.backup,
            PDB_SRC_UID,
            PDB_DST_UID,
            &[CopyItem {
                workspace_hash: PDB_WS.to_string(),
                conversation_id: PDB_CBC_SRC.to_string(),
                project_key: None,
                store: Some(crate::modules::vscode_session::plugin_db::STORE_DB.to_string()),
            }],
        )
        .expect("阶段②复制应成功");
        let dst_id = report["copied"][0]["newId"].as_str().unwrap().to_string();
        let paths = fixture.paths();
        let errors = register_copied_sessions(&fixture.root, &paths, WbVariant::Cn, &report);
        assert!(errors.is_empty(), "复制后登记关联应成功：{errors:?}");

        // 源正文追加一条新记录（带会话 id 的 _meta 子串）。
        let src_body = projects.join("proj-a").join(format!("{PDB_CBC_SRC}.jsonl"));
        let extra = json!({
            "id": "m-new",
            "type": "message",
            "role": "assistant",
            "content": [{"type": "text", "text": "new-step"}],
            "sessionId": PDB_CBC_SRC,
            "_meta": {"baggage": format!("codebuddy.session_id={PDB_CBC_SRC}")},
            "timestamp": 1_700_000_000_002_i64,
        });
        let mut text = std::fs::read_to_string(&src_body).unwrap();
        text.push_str(&format!("{extra}\n"));
        std::fs::write(&src_body, &text).unwrap();

        let target = json!({"id": "acc-dst", "uid": PDB_DST_UID, "nickname": "目标账号"});
        let preview = links_preview_at(&fixture.root, &paths, PDB_SRC_UID, &target).unwrap();
        let group = &preview["groups"][0];
        assert_eq!(group["verdict"], json!("fastForward"), "{preview}");
        assert_eq!(group["defaultChecked"], json!(true), "{preview}");
        assert!(
            group["previewToken"].as_str().is_some(),
            "应生成预览凭据：{preview}"
        );

        let result = sync_selected_at(
            &fixture.root,
            &paths,
            PDB_SRC_UID,
            &target,
            &[selection(
                group["groupId"].as_str().unwrap(),
                group["previewToken"].as_str().unwrap(),
                SyncMode::FastForward,
            )],
        )
        .unwrap();
        assert_eq!(result["synced"].as_array().map(|a| a.len()), Some(1), "{result}");
        assert!(result["errors"].as_array().is_some_and(|a| a.is_empty()), "{result}");

        let dst_body = projects.join("proj-a").join(format!("{dst_id}.jsonl"));
        let dst_text = std::fs::read_to_string(&dst_body).unwrap();
        assert_eq!(dst_text.lines().count(), 3, "应追加到目标正文");
        assert!(dst_text.contains(&format!("\"sessionId\":\"{dst_id}\"")));
        assert!(dst_text.contains(&format!("codebuddy.session_id={dst_id}")));
        assert!(!dst_text.contains(PDB_CBC_SRC), "目标正文不得残留源会话 id");
        assert_eq!(std::fs::read_to_string(&src_body).unwrap(), text, "源正文不动");

        let conn = Connection::open(&dst_db).unwrap();
        let (last_message_at, revision): (i64, i64) = conn
            .query_row(
                "SELECT last_message_at, revision FROM conversations WHERE id = ?1",
                [&dst_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(last_message_at > 5000, "目标会话时间应被推进");
        assert_eq!(revision, 12, "复制 11 → 同步 12");
        let head: i64 = conn
            .query_row("SELECT head_revision FROM catalog_metadata WHERE singleton = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(head, 12);
    }

    /// 阶段④：目标 DB 混入其他账号行时，JSONL 同步必须在写入前拒绝。
    #[tokio::test]
    async fn plugin_db_sync_refuses_target_db_with_foreign_owner_rows() {
        let _env_lock = crate::modules::TEST_ENV_LOCK.lock().await;
        let fixture = Fixture::new("plugin-db-sync-gate");
        let home = fixture.base.join("sbox-home");
        std::fs::create_dir_all(&home).unwrap();
        let _guard = PdbHomeGuard::new(home.clone());
        let projects = home.join(".codebuddy").join("projects");
        pdb_write_jsonl(&projects, PDB_CBC_SRC, "marker");
        let src_db = pdb_create_db(&fixture, PDB_SRC_UID);
        let dst_db = pdb_create_db(&fixture, PDB_DST_UID);
        pdb_insert_row(&src_db, PDB_CBC_SRC, PDB_SRC_UID, "源会话", 5000, "cbc");
        write(
            &crate::modules::account::accounts_file_in(&fixture.store),
            &json!([
                {"id": "acc-src", "uid": PDB_SRC_UID, "variant": "cn"},
                {"id": "acc-dst", "uid": PDB_DST_UID, "variant": "cn"}
            ])
            .to_string(),
        );
        let report = crate::modules::vscode_session::copy_sessions_in_with(
            VSCODE_STORE,
            crate::modules::vscode_session::VSCODE_COPY,
            &fixture.root,
            &fixture.backup,
            PDB_SRC_UID,
            PDB_DST_UID,
            &[CopyItem {
                workspace_hash: PDB_WS.to_string(),
                conversation_id: PDB_CBC_SRC.to_string(),
                project_key: None,
                store: Some(crate::modules::vscode_session::plugin_db::STORE_DB.to_string()),
            }],
        )
        .expect("阶段②复制应成功");
        let dst_id = report["copied"][0]["newId"].as_str().unwrap().to_string();
        let paths = fixture.paths();
        let errors = register_copied_sessions(&fixture.root, &paths, WbVariant::Cn, &report);
        assert!(errors.is_empty(), "{errors:?}");

        // 目标库混入别的账号行：写入闸门必须拒绝。
        let conn = Connection::open(&dst_db).unwrap();
        conn.execute(
            "INSERT INTO conversations (id, user_id, workspace, workspace_key, created_at, last_message_at, runtime_provider, runtime_session_id)
             VALUES ('foreign-conv', 'uid-plugin-foreign', 'e:/x', 'uri-v1:x', 1, 1, 'cbc', 'foreign-conv')",
            [],
        )
        .unwrap();
        drop(conn);

        let src_body = projects.join("proj-a").join(format!("{PDB_CBC_SRC}.jsonl"));
        let extra = json!({
            "id": "m-new",
            "type": "message",
            "role": "assistant",
            "content": [{"type": "text", "text": "blocked-step"}],
            "sessionId": PDB_CBC_SRC,
            "timestamp": 1_700_000_000_002_i64,
        });
        let mut text = std::fs::read_to_string(&src_body).unwrap();
        text.push_str(&format!("{extra}\n"));
        std::fs::write(&src_body, &text).unwrap();

        let target = json!({"id": "acc-dst", "uid": PDB_DST_UID, "nickname": "目标账号"});
        let preview = links_preview_at(&fixture.root, &paths, PDB_SRC_UID, &target).unwrap();
        let group = &preview["groups"][0];
        let result = sync_selected_at(
            &fixture.root,
            &paths,
            PDB_SRC_UID,
            &target,
            &[selection(
                group["groupId"].as_str().unwrap(),
                group["previewToken"].as_str().unwrap(),
                SyncMode::FastForward,
            )],
        )
        .unwrap();
        assert!(
            result["synced"].as_array().is_some_and(|a| a.is_empty()),
            "目标库归属不符时不得同步：{result}"
        );
        assert_eq!(result["errors"].as_array().map(|a| a.len()), Some(1), "{result}");
        let err = result["errors"][0]["error"].as_str().unwrap_or("");
        assert!(err.contains("归属"), "应明确报归属不符：{result}");
        let dst_body = projects.join("proj-a").join(format!("{dst_id}.jsonl"));
        assert_eq!(
            std::fs::read_to_string(&dst_body).unwrap().lines().count(),
            2,
            "被拒绝时目标正文不得被追加"
        );
    }
