// 阶段②：VS Code 插件 5.x 会话库复制（夹具 SQLite + 共用 JSONL，不碰真实家目录）。

const DB_SRC_UID: &str = "uid-plugin-copy-src";
const DB_DST_UID: &str = "uid-plugin-copy-dst";
const DB_WORKSPACE_HASH: &str = "0123456789abcdef0123456789abcdef";
const DB_SRC_UUID: &str = "aaaaaaaa-1111-2222-3333-444444444444";
const DB_IDE4_HEX: &str = "33333333333333333333333333333333";
const DB_WS_KEY: &str = "uri-v1:file:///E%3A/projA";

struct PluginCopyHomeGuard {
    root: std::path::PathBuf,
    previous: Option<std::ffi::OsString>,
}

impl PluginCopyHomeGuard {
    fn new(root: std::path::PathBuf) -> Self {
        let previous = std::env::var_os(crate::modules::config::HOME_ENV_VAR);
        std::env::set_var(crate::modules::config::HOME_ENV_VAR, &root);
        Self { root, previous }
    }
}

impl Drop for PluginCopyHomeGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(crate::modules::config::HOME_ENV_VAR, value),
            None => std::env::remove_var(crate::modules::config::HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct PluginCopyFixture {
    base: std::path::PathBuf,
    root: std::path::PathBuf,
    projects: std::path::PathBuf,
    backup: std::path::PathBuf,
    _home_guard: PluginCopyHomeGuard,
}

impl PluginCopyFixture {
    fn new(name: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "wb_shift_plugin_copy_{}_{}",
            uuid::Uuid::new_v4().simple(),
            name
        ));
        let home = base.join("home");
        let root = base.join("Data");
        let projects = home.join(".codebuddy").join("projects");
        let backup = base.join("backup");
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::create_dir_all(&backup).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let home_guard = PluginCopyHomeGuard::new(home);
        Self {
            base,
            root,
            projects,
            backup,
            _home_guard: home_guard,
        }
    }

    /// 安装插件 5.x 的实际表结构（含 catalog_metadata 与 conversation_runtime_sources）。
    fn create_db(&self, uid: &str, head_revision: i64) -> std::path::PathBuf {
        let path = self
            .root
            .join(uid)
            .join(VSCODE_STORE.client_dir)
            .join(super::plugin_db::DB_FILE);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversations (
                id TEXT PRIMARY KEY, user_id TEXT NOT NULL, workspace TEXT NOT NULL,
                display_cwd TEXT, workspace_key TEXT, workspace_uri TEXT, workspace_authority TEXT,
                workspace_display_name TEXT, type TEXT NOT NULL DEFAULT 'craft',
                title TEXT NOT NULL DEFAULT '', custom_title TEXT,
                created_at INTEGER NOT NULL, last_message_at INTEGER NOT NULL,
                pinned INTEGER NOT NULL DEFAULT 0, pinned_at INTEGER, pinned_changed_at INTEGER,
                deleted_at INTEGER, archived_at INTEGER, status TEXT NOT NULL DEFAULT 'Pending',
                is_playground INTEGER NOT NULL DEFAULT 0, revision INTEGER NOT NULL DEFAULT 0,
                updated_by TEXT, runtime_provider TEXT, runtime_session_id TEXT,
                fork_source_id TEXT, fork_source_request_id TEXT,
                discovery_empty INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE conversation_runtime_sources (
                user_id TEXT NOT NULL, authority TEXT NOT NULL, provider TEXT NOT NULL,
                runtime_session_id TEXT NOT NULL, conversation_id TEXT NOT NULL,
                registered_at INTEGER NOT NULL,
                PRIMARY KEY (user_id, authority, provider, runtime_session_id)
            );
            CREATE TABLE catalog_metadata (
                singleton INTEGER PRIMARY KEY, epoch INTEGER, head_revision INTEGER, schema_version INTEGER
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO catalog_metadata (singleton, epoch, head_revision, schema_version) VALUES (1, 1, ?1, 1)",
            [head_revision],
        )
        .unwrap();
        path
    }

    fn insert_cbc_row(&self, db: &std::path::Path, uid: &str, id: &str) {
        let conn = Connection::open(db).unwrap();
        conn.execute(
            "INSERT INTO conversations (
                id, user_id, workspace, display_cwd, workspace_key, workspace_uri,
                workspace_authority, workspace_display_name, type, title, custom_title,
                created_at, last_message_at, pinned, pinned_at, pinned_changed_at,
                deleted_at, archived_at, status, is_playground, revision, updated_by,
                runtime_provider, runtime_session_id, fork_source_id, fork_source_request_id,
                discovery_empty
            ) VALUES (
                ?1, ?2, 'e:/hzxy/projs/projA', NULL, ?3, 'file:///E%3A/projA',
                NULL, 'projA', 'craft', '插件新会话', NULL,
                1798259932417, 1798266629390, 0, NULL, NULL,
                NULL, NULL, 'Completed', 0, 563, 'ide-runtime',
                'cbc', ?1, NULL, NULL, 0
            )",
            rusqlite::params![id, uid, DB_WS_KEY],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_runtime_sources VALUES (?1, '', 'cbc', ?2, ?2, 1798259932417)",
            rusqlite::params![uid, id],
        )
        .unwrap();
    }

    fn write_body(&self, slug: &str, id: &str, text: &str) -> std::path::PathBuf {
        let dir = self.projects.join(slug);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{id}.jsonl"));
        let lines = format!(
            "{}\n{}\n{}\n",
            serde_json::json!({
                "id": "msg-fixed-1",
                "timestamp": 1798268695514i64,
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": text}],
                "providerData": {"conversationRequestId": "req-fixed-1"},
                "sessionId": id,
                "cwd": "E://hzxy//projs//projA",
                "_meta": {"traceparent": "00-req-fixed-1-01", "baggage": format!("codebuddy.session_id={id},codebuddy.conversation_request_id=req-fixed-1")}
            }),
            serde_json::json!({
                "id": "msg-fixed-2",
                "parentId": "msg-fixed-1",
                "timestamp": 1798269259955i64,
                "type": "message",
                "role": "assistant",
                "providerData": {"conversationRequestId": "req-fixed-2", "traceId": "trace-fixed-1"},
                "content": [{"type": "output_text", "text": "ok"}],
                "sessionId": id
            }),
            serde_json::json!({
                "type": "session-meta",
                "id": "rec-fixed-1",
                "sessionId": id,
                "timestamp": 1798268701563i64
            })
        );
        std::fs::write(&path, lines).unwrap();
        path
    }
}

impl Drop for PluginCopyFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

#[tokio::test]
async fn plugin_db_copy_rewrites_jsonl_and_inserts_target_db_rows() {
    let _lock = crate::modules::TEST_ENV_LOCK.lock().await;
    let fx = PluginCopyFixture::new("ok");
    let src_db = fx.create_db(DB_SRC_UID, 562);
    let dst_db = fx.create_db(DB_DST_UID, 562);
    fx.insert_cbc_row(&src_db, DB_SRC_UID, DB_SRC_UUID);
    let old_body = fx.write_body("proj-a", DB_SRC_UUID, "用户正文含旧 id aaaaaaaa-1111");

    let report = copy_sessions_in_with(
        VSCODE_STORE,
        VSCODE_COPY,
        &fx.root,
        &fx.backup,
        DB_SRC_UID,
        DB_DST_UID,
        &[CopyItem {
            workspace_hash: DB_WORKSPACE_HASH.to_string(),
            conversation_id: DB_SRC_UUID.to_string(),
            project_key: None,
            store: Some(super::plugin_db::STORE_DB.to_string()),
        }],
    )
    .expect("复制应成功");
    assert!(report.get("errors").is_none(), "{report}");
    let copied = report["copied"].as_array().expect("copied 数组");
    assert_eq!(copied.len(), 1, "{report}");
    let new_id = copied[0]["newId"].as_str().expect("新 UUID");
    assert_ne!(new_id, DB_SRC_UUID);
    assert_eq!(copied[0]["store"], super::plugin_db::STORE_DB);

    // 共用正文：新 UUID 文件，会话 id 与 _meta 子串改写，消息/请求 id 与用户正文不动。
    let new_body = fx.projects.join("proj-a").join(format!("{new_id}.jsonl"));
    assert!(new_body.is_file(), "应生成新 UUID 的 JSONL 正文");
    let rewritten = std::fs::read_to_string(&new_body).unwrap();
    assert!(rewritten.contains(&format!("\"sessionId\":\"{new_id}\"")));
    assert!(rewritten.contains(&format!("codebuddy.session_id={new_id}")));
    assert!(rewritten.contains("\"id\":\"msg-fixed-1\""));
    assert!(rewritten.contains("\"parentId\":\"msg-fixed-1\""));
    assert!(rewritten.contains("\"conversationRequestId\":\"req-fixed-1\""));
    assert!(rewritten.contains("\"traceId\":\"trace-fixed-1\""));
    assert!(rewritten.contains("00-req-fixed-1-01"));
    assert!(rewritten.contains("用户正文含旧 id aaaaaaaa-1111"));
    assert!(!rewritten.contains(DB_SRC_UUID));
    assert_eq!(std::fs::read_to_string(&old_body).unwrap().matches(DB_SRC_UUID).count(), 4, "源正文不动");

    // 目标 DB：新行、目标 uid、新 revision、runtime_sources 登记、head_revision 前进。
    let conn = Connection::open(&dst_db).unwrap();
    let row: (String, String, String, i64, String, String) = conn
        .query_row(
            "SELECT user_id, workspace_key, runtime_provider, revision, runtime_session_id, title FROM conversations WHERE id = ?1",
            [new_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .expect("目标库应插入会话行");
    assert_eq!(row.0, DB_DST_UID);
    assert_eq!(row.1, DB_WS_KEY);
    assert_eq!(row.2, "cbc");
    assert_eq!(row.3, 563, "revision 从 catalog_metadata.head_revision 原子分配");
    assert_eq!(row.4, new_id);
    assert_eq!(row.5, "插件新会话");
    let rev: i64 = conn
        .query_row("SELECT head_revision FROM catalog_metadata WHERE singleton = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rev, 563);
    let src_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM conversation_runtime_sources WHERE user_id = ?1 AND authority = '' AND provider = 'cbc' AND runtime_session_id = ?2 AND conversation_id = ?2", rusqlite::params![DB_DST_UID, new_id], |r| r.get(0))
        .unwrap();
    assert_eq!(src_count, 1);
    assert_eq!(conn.query_row("SELECT COUNT(*) FROM conversations", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
}

#[tokio::test]
async fn plugin_db_copy_isolates_missing_body_failure() {
    let _lock = crate::modules::TEST_ENV_LOCK.lock().await;
    let fx = PluginCopyFixture::new("missing-body");
    let src_db = fx.create_db(DB_SRC_UID, 10);
    let _dst_db = fx.create_db(DB_DST_UID, 10);
    fx.insert_cbc_row(&src_db, DB_SRC_UID, DB_SRC_UUID);
    // 故意不写 JSONL 正文。

    let report = copy_sessions_in_with(
        VSCODE_STORE,
        VSCODE_COPY,
        &fx.root,
        &fx.backup,
        DB_SRC_UID,
        DB_DST_UID,
        &[CopyItem {
            workspace_hash: DB_WORKSPACE_HASH.to_string(),
            conversation_id: DB_SRC_UUID.to_string(),
            project_key: None,
            store: Some(super::plugin_db::STORE_DB.to_string()),
        }],
    )
    .expect("逐条隔离不应整体报错");
    assert!(report["copied"].as_array().is_some_and(|a| a.is_empty()));
    assert_eq!(report["errors"].as_array().map(|a| a.len()), Some(1));
}

#[tokio::test]
async fn plugin_db_copy_does_not_take_over_legacy_ide4_rows() {
    let _lock = crate::modules::TEST_ENV_LOCK.lock().await;
    let fx = PluginCopyFixture::new("ide4");
    let src_db = fx.create_db(DB_SRC_UID, 10);
    let dst_db = fx.create_db(DB_DST_UID, 10);
    let conn = Connection::open(&src_db).unwrap();
    conn.execute(
        "INSERT INTO conversations (id, user_id, workspace, workspace_key, created_at, last_message_at, runtime_provider, runtime_session_id)
         VALUES (?1, ?2, 'e:/hzxy/projs/projA', ?3, 1, 2, 'codebuddy-ide-4', ?1)",
        rusqlite::params![DB_IDE4_HEX, DB_SRC_UID, DB_WS_KEY],
    )
    .unwrap();

    let report = copy_sessions_in_with(
        VSCODE_STORE,
        VSCODE_COPY,
        &fx.root,
        &fx.backup,
        DB_SRC_UID,
        DB_DST_UID,
        &[CopyItem {
            workspace_hash: DB_WORKSPACE_HASH.to_string(),
            conversation_id: DB_IDE4_HEX.to_string(),
            project_key: None,
            store: Some(super::plugin_db::STORE_DB.to_string()),
        }],
    )
    .unwrap();
    assert!(report["copied"].as_array().is_some_and(|a| a.is_empty()));
    assert_eq!(report["errors"].as_array().map(|a| a.len()), Some(1));
    let dst_conn = Connection::open(&dst_db).unwrap();
    assert_eq!(dst_conn.query_row("SELECT COUNT(*) FROM conversations", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[tokio::test]
async fn plugin_db_copy_refuses_target_db_with_foreign_owner_rows() {
    let _lock = crate::modules::TEST_ENV_LOCK.lock().await;
    let fx = PluginCopyFixture::new("foreign-owner");
    let src_db = fx.create_db(DB_SRC_UID, 562);
    let dst_db = fx.create_db(DB_DST_UID, 562);
    fx.insert_cbc_row(&src_db, DB_SRC_UID, DB_SRC_UUID);
    fx.write_body("proj-a", DB_SRC_UUID, "正文");
    // 目标库混入了别的账号的行：目标 DB 归属不再等于目标账号。
    let conn = Connection::open(&dst_db).unwrap();
    conn.execute(
        "INSERT INTO conversations (id, user_id, workspace, workspace_key, created_at, last_message_at, runtime_provider, runtime_session_id)
         VALUES ('foreign-conv', 'uid-plugin-foreign', 'e:/x', 'uri-v1:x', 1, 1, 'cbc', 'foreign-conv')",
        [],
    )
    .unwrap();
    drop(conn);

    let report = copy_sessions_in_with(
        VSCODE_STORE,
        VSCODE_COPY,
        &fx.root,
        &fx.backup,
        DB_SRC_UID,
        DB_DST_UID,
        &[CopyItem {
            workspace_hash: DB_WORKSPACE_HASH.to_string(),
            conversation_id: DB_SRC_UUID.to_string(),
            project_key: None,
            store: Some(super::plugin_db::STORE_DB.to_string()),
        }],
    )
    .unwrap();
    assert!(report["copied"].as_array().is_some_and(|a| a.is_empty()), "{report}");
    let err = report["errors"][0]["error"].as_str().unwrap_or("");
    assert!(err.contains("归属"), "应明确拒绝归属不符的目标库：{report}");
    let names: Vec<String> = std::fs::read_dir(fx.projects.join("proj-a"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        names,
        vec![format!("{DB_SRC_UUID}.jsonl")],
        "被拒绝时不得写出新 JSONL"
    );
}
