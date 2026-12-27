// 插件 5.x 会话库（只读列表合并）单测：临时目录 + 临时 SQLite + 临时 JSONL，不碰真实家目录。

use rusqlite::Connection;

const PDB_UID: &str = "uid-plugin-src";
const PDB_UID_OTHER: &str = "uid-plugin-other";
const PDB_WS: &str = "0123456789abcdef0123456789abcdef";
const PDB_LEGACY_ONLY: &str = "11111111111111111111111111111111";
const PDB_CBC_HEX: &str = "22222222222222222222222222222222";
const PDB_IDE4_WITH_DIR: &str = "33333333333333333333333333333333";
const PDB_IDE4_GHOST: &str = "44444444444444444444444444444444";
const PDB_CBC_UUID: &str = "aaaaaaaa-1111-2222-3333-444444444444";
const PDB_CBC_GHOST: &str = "bbbbbbbb-1111-2222-3333-444444444444";
const PDB_DELETED_ID: &str = "cccccccc-1111-2222-3333-444444444444";
const PDB_ARCHIVED_ID: &str = "dddddddd-1111-2222-3333-444444444444";
const PDB_OTHER_UID_ID: &str = "eeeeeeee-1111-2222-3333-444444444444";

const PDB_KEY_A: &str = "uri-v1:file:///E%3A/projA";
const PDB_KEY_B: &str = "uri-v1:file:///E%3A/projB";

struct PluginFixture {
    base: PathBuf,
    root: PathBuf,
    projects: PathBuf,
}

impl PluginFixture {
    fn new(name: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "wb_shift_plugin_db_{}_{name}",
            uuid::Uuid::new_v4().simple()
        ));
        let root = base.join("Data");
        let projects = base.join("home").join(".codebuddy").join("projects");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&projects).unwrap();
        Self {
            base,
            root,
            projects,
        }
    }

    fn db_path(&self, uid: &str) -> PathBuf {
        self.root.join(uid).join("VSCode").join("codebuddy.db")
    }

    fn write_body(&self, id: &str) {
        let dir = self.projects.join("proj-a");
        std::fs::create_dir_all(&dir).unwrap();
        let line = json!({
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": "hi"}],
            "sessionId": id,
        });
        std::fs::write(dir.join(format!("{id}.jsonl")), format!("{line}\n")).unwrap();
    }
}

impl Drop for PluginFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn write_legacy_conversation(fx: &PluginFixture, id: &str, title: &str) {
    let ws_dir = history_root(&fx.root, PDB_UID).join(PDB_WS);
    let index_path = ws_dir.join("index.json");
    let mut index = read_json(&index_path).unwrap_or_else(|| json!({"conversations": []}));
    let conversations = index["conversations"].as_array_mut().unwrap();
    conversations.push(json!({
        "id": id,
        "type": "craft",
        "name": title,
        "createdAt": "2026-12-01T00:00:00.000Z",
        "lastMessageAt": "2026-12-01T00:00:00.000Z",
    }));
    std::fs::create_dir_all(&ws_dir).unwrap();
    std::fs::write(&index_path, index.to_string()).unwrap();
    let conv_dir = ws_dir.join(id);
    std::fs::create_dir_all(conv_dir.join("messages")).unwrap();
    std::fs::write(
        conv_dir.join("index.json"),
        json!({"messages": [{"id": "m1"}], "requests": []}).to_string(),
    )
    .unwrap();
    std::fs::write(conv_dir.join("messages").join("m1.json"), "{}").unwrap();
}

fn create_plugin_db(fx: &PluginFixture, uid: &str) {
    let path = fx.db_path(uid);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversations (
            id TEXT PRIMARY KEY, user_id TEXT NOT NULL, workspace TEXT NOT NULL,
            display_cwd TEXT, workspace_key TEXT, workspace_uri TEXT,
            workspace_authority TEXT, workspace_display_name TEXT,
            type TEXT NOT NULL DEFAULT 'craft', title TEXT NOT NULL DEFAULT '',
            custom_title TEXT, created_at INTEGER NOT NULL, last_message_at INTEGER NOT NULL,
            deleted_at INTEGER, archived_at INTEGER,
            runtime_provider TEXT, runtime_session_id TEXT
        );",
    )
    .unwrap();
}

struct DbFixtureRow<'a> {
    id: &'a str,
    uid: &'a str,
    workspace_key: &'a str,
    workspace: &'a str,
    display_name: &'a str,
    title: &'a str,
    custom_title: Option<&'a str>,
    updated_at: i64,
    provider: &'a str,
    deleted_at: Option<i64>,
    archived_at: Option<i64>,
}

fn insert_row(fx: &PluginFixture, row: &DbFixtureRow<'_>) {
    let conn = Connection::open(fx.db_path(row.uid)).unwrap();
    conn.execute(
        "INSERT INTO conversations (id, user_id, workspace, workspace_key, \
            workspace_display_name, type, title, custom_title, created_at, last_message_at, \
            deleted_at, archived_at, runtime_provider) \
         VALUES (?1, ?2, ?3, ?4, ?5, 'craft', ?6, ?7, 100, ?8, ?9, ?10, ?11)",
        rusqlite::params![
            row.id,
            row.uid,
            row.workspace,
            row.workspace_key,
            row.display_name,
            row.title,
            row.custom_title,
            row.updated_at,
            row.deleted_at,
            row.archived_at,
            row.provider
        ],
    )
    .unwrap();
}

fn list(fx: &PluginFixture, uid: &str) -> Value {
    list_sessions_in_store_with_projects(VSCODE_STORE, &fx.root, uid, Some(&fx.projects))
}

fn row_of<'a>(sessions: &'a [Value], id: &str) -> &'a Value {
    sessions
        .iter()
        .find(|row| row["id"] == json!(id))
        .unwrap_or_else(|| panic!("缺少会话 {id}：{sessions:?}"))
}

#[test]
fn plugin_db_rows_merge_with_legacy_and_dispatch_by_provider() {
    let fx = PluginFixture::new("merge");
    write_legacy_conversation(&fx, PDB_LEGACY_ONLY, "纯旧目录会话");
    write_legacy_conversation(&fx, PDB_CBC_HEX, "旧目录里的旧标题");
    write_legacy_conversation(&fx, PDB_IDE4_WITH_DIR, "旧目录标题");
    // 这两个 id 在 5.x 库里有 deleted / archived 行：旧目录树里的同名行必须被剔除。
    write_legacy_conversation(&fx, PDB_DELETED_ID, "已删旧会话");
    write_legacy_conversation(&fx, PDB_ARCHIVED_ID, "已归档旧会话");
    fx.write_body(PDB_CBC_UUID);
    fx.write_body(PDB_CBC_HEX);
    create_plugin_db(&fx, PDB_UID);
    create_plugin_db(&fx, PDB_UID_OTHER);

    let rows = [
        DbFixtureRow {
            id: PDB_CBC_UUID, uid: PDB_UID, workspace_key: PDB_KEY_A, workspace: "e:/projA",
            display_name: "项目A", title: "", custom_title: Some("新会话 UUID"),
            updated_at: 5000, provider: "cbc", deleted_at: None, archived_at: None,
        },
        DbFixtureRow {
            id: PDB_CBC_HEX, uid: PDB_UID, workspace_key: PDB_KEY_A, workspace: "e:\\projA",
            display_name: "项目A", title: "旧标题", custom_title: None,
            updated_at: 6000, provider: "cbc", deleted_at: None, archived_at: None,
        },
        DbFixtureRow {
            id: PDB_CBC_GHOST, uid: PDB_UID, workspace_key: PDB_KEY_B, workspace: "e:/projB",
            display_name: "", title: "缺正文的会话", custom_title: None,
            updated_at: 7000, provider: "cbc", deleted_at: None, archived_at: None,
        },
        DbFixtureRow {
            id: PDB_IDE4_WITH_DIR, uid: PDB_UID, workspace_key: PDB_KEY_A, workspace: "e:/projA",
            display_name: "项目A", title: "", custom_title: Some("DB 改名"),
            updated_at: 4000, provider: "codebuddy-ide-4", deleted_at: None, archived_at: None,
        },
        DbFixtureRow {
            id: PDB_IDE4_GHOST, uid: PDB_UID, workspace_key: PDB_KEY_A, workspace: "e:/projA",
            display_name: "项目A", title: "无目录老会话", custom_title: None,
            updated_at: 3000, provider: "codebuddy-ide-4", deleted_at: None, archived_at: None,
        },
        DbFixtureRow {
            id: PDB_DELETED_ID, uid: PDB_UID, workspace_key: PDB_KEY_A, workspace: "e:/projA",
            display_name: "项目A", title: "已删", custom_title: None,
            updated_at: 8000, provider: "cbc", deleted_at: Some(1), archived_at: None,
        },
        DbFixtureRow {
            id: PDB_ARCHIVED_ID, uid: PDB_UID, workspace_key: PDB_KEY_A, workspace: "e:/projA",
            display_name: "项目A", title: "已归档", custom_title: None,
            updated_at: 8000, provider: "cbc", deleted_at: None, archived_at: Some(1),
        },
        DbFixtureRow {
            id: PDB_OTHER_UID_ID, uid: PDB_UID_OTHER, workspace_key: PDB_KEY_A, workspace: "e:/projA",
            display_name: "项目A", title: "别人的", custom_title: None,
            updated_at: 8000, provider: "cbc", deleted_at: None, archived_at: None,
        },
    ];
    for row in &rows {
        insert_row(&fx, row);
    }

    let payload = list(&fx, PDB_UID);
    let sessions = payload["sessions"].as_array().unwrap();
    let ids: Vec<&str> = sessions.iter().filter_map(|row| row["id"].as_str()).collect();
    for absent in [PDB_DELETED_ID, PDB_ARCHIVED_ID, PDB_OTHER_UID_ID] {
        assert!(!ids.contains(&absent), "不该列出 {absent}：{payload}");
    }
    assert_eq!(
        ids.iter().filter(|id| **id == PDB_CBC_HEX).count(),
        1,
        "同 id 去重：{payload}"
    );
    assert_eq!(
        ids.iter().filter(|id| **id == PDB_IDE4_WITH_DIR).count(),
        1,
        "同 id 去重：{payload}"
    );

    // cbc UUID 行：DB 元数据 + JSONL 正文可用 + 按 workspace_key 分组。
    let uuid_row = row_of(sessions, PDB_CBC_UUID);
    assert_eq!(uuid_row["title"], json!("新会话 UUID"));
    assert_eq!(uuid_row["updatedAt"], json!(5000));
    assert_eq!(uuid_row["hasHistory"], json!(true));
    assert_eq!(uuid_row["store"], json!("db"));
    assert_eq!(uuid_row["workspaceName"], json!("项目A"));
    let key_a_hash = stable_workspace_hash(PDB_KEY_A);
    assert_eq!(uuid_row["workspaceHash"], json!(key_a_hash));

    // cbc 32-hex 行：DB 元数据覆盖旧目录标题，正文以 JSONL 为准（hasHistory=true）。
    let hex_row = row_of(sessions, PDB_CBC_HEX);
    assert_eq!(hex_row["title"], json!("旧标题"));
    assert_eq!(hex_row["updatedAt"], json!(6000));
    assert_eq!(hex_row["hasHistory"], json!(true));
    assert_eq!(hex_row["store"], json!("db"));

    // workspace_key 相同、workspace 斜杠不同：仍归同一分组。
    assert_eq!(hex_row["workspaceHash"], json!(key_a_hash));

    // cbc 无 JSONL：行保留但 hasHistory=false；展示名回退 workspace 路径末段。
    let ghost_row = row_of(sessions, PDB_CBC_GHOST);
    assert_eq!(ghost_row["hasHistory"], json!(false));
    assert_eq!(ghost_row["workspaceName"], json!("projB"));

    // codebuddy-ide-4：正文看旧目录，标题取 DB。
    let ide4_row = row_of(sessions, PDB_IDE4_WITH_DIR);
    assert_eq!(ide4_row["title"], json!("DB 改名"));
    assert_eq!(ide4_row["hasHistory"], json!(true));
    assert_eq!(ide4_row["store"], json!("db"));

    // codebuddy-ide-4 无目录：行保留、不伪造正文。
    let ide4_ghost = row_of(sessions, PDB_IDE4_GHOST);
    assert_eq!(ide4_ghost["hasHistory"], json!(false));

    // 纯旧目录行行为不变：没有 store 字段。
    let legacy_row = row_of(sessions, PDB_LEGACY_ONLY);
    assert_eq!(legacy_row["title"], json!("纯旧目录会话"));
    assert_eq!(legacy_row["hasHistory"], json!(true));
    assert!(legacy_row.get("store").is_none(), "{legacy_row}");
}

#[test]
fn missing_table_or_corrupt_db_falls_back_to_legacy_list() {
    let fx = PluginFixture::new("fallback");
    write_legacy_conversation(&fx, PDB_LEGACY_ONLY, "旧会话");

    // 没有 DB：保持旧行为。
    let payload = list(&fx, PDB_UID);
    assert_eq!(payload["sessions"].as_array().unwrap().len(), 1);

    // 损坏 DB（非 SQLite 文本）：安全降级为空 DB 行，旧列表照常返回。
    let db = fx.db_path(PDB_UID);
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    std::fs::write(&db, "not a sqlite database").unwrap();
    let payload = list(&fx, PDB_UID);
    let sessions = payload["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["id"], json!(PDB_LEGACY_ONLY));

    // 合法 SQLite 但没有 conversations 表：同样降级。
    std::fs::remove_file(&db).unwrap();
    Connection::open(&db)
        .unwrap()
        .execute_batch("CREATE TABLE other (id INTEGER);")
        .unwrap();
    let payload = list(&fx, PDB_UID);
    let sessions = payload["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["id"], json!(PDB_LEGACY_ONLY));
}

#[test]
fn plugin_db_row_groups_with_legacy_bucket_when_workspace_path_matches() {
    let fx = PluginFixture::new("bucket-align");
    // 旧目录树桶名 = md5(小写正斜杠路径)，真实数据上同一工作区的旧桶就是这个写法。
    let bucket = format!("{:x}", md5::compute(b"e:/demo/projs/alpha"));
    let ws_dir = history_root(&fx.root, PDB_UID).join(&bucket);
    std::fs::create_dir_all(&ws_dir).unwrap();
    std::fs::write(
        ws_dir.join("index.json"),
        json!({
            "conversations": [{
                "id": PDB_LEGACY_ONLY,
                "type": "craft",
                "name": "旧会话",
                "createdAt": "2026-12-01T00:00:00.000Z",
                "lastMessageAt": "2026-12-01T00:00:00.000Z",
            }]
        })
        .to_string(),
    )
    .unwrap();

    create_plugin_db(&fx, PDB_UID);
    insert_row(
        &fx,
        &DbFixtureRow {
            id: PDB_CBC_UUID,
            uid: PDB_UID,
            workspace_key: "uri-v1:file:///E%3A/Demo/Projs/Alpha",
            workspace: "E:\\Demo\\Projs\\Alpha",
            display_name: "Alpha",
            title: "新会话",
            custom_title: None,
            updated_at: 9000,
            provider: "cbc",
            deleted_at: None,
            archived_at: None,
        },
    );

    let payload = list(&fx, PDB_UID);
    let sessions = payload["sessions"].as_array().unwrap();
    let legacy = row_of(sessions, PDB_LEGACY_ONLY);
    let db_row = row_of(sessions, PDB_CBC_UUID);
    assert_eq!(legacy["workspaceHash"], json!(bucket), "{payload}");
    assert_eq!(
        db_row["workspaceHash"],
        json!(bucket),
        "DB 行必须对齐到已有旧桶，不能被拆成第二个同名分组：{payload}"
    );
}
