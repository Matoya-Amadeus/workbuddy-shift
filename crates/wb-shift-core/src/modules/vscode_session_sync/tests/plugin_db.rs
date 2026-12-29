// 插件 5.x 会话库只读阶段（#158 阶段①）：正文分派、定位扫描与只读预览。

use crate::modules::session_link::{LinkGroup, LinkMember, MemberState};
use crate::modules::variant::WbVariant;
use rusqlite::Connection;

const PDB_SRC_UID: &str = "uid-plugin-sync-src";
const PDB_DST_UID: &str = "uid-plugin-sync-dst";
const PDB_CBC_SRC: &str = "11111111-1111-1111-1111-111111111111";
const PDB_CBC_DST: &str = "22222222-2222-2222-2222-222222222222";
const PDB_CBC_HEX: &str = "abcdefabcdefabcdefabcdefabcdefab";
const PDB_CBC_HEX_NO_DIR: &str = "88888888888888888888888888888888";
const PDB_LEGACY_TARGET: &str = "77777777777777777777777777777777";
const PDB_CBC_GHOST: &str = "33333333-3333-3333-3333-333333333333";
const PDB_IDE4_WITH_DIR: &str = "44444444444444444444444444444444";
const PDB_IDE4_GHOST: &str = "55555555555555555555555555555555";
const PDB_KEY: &str = "uri-v1:file:///E%3A/projA";
const PDB_WS: &str = "99999999999999999999999999999999";

fn pdb_projects_dir(fixture: &Fixture) -> PathBuf {
    fixture.base.join("home").join(".codebuddy").join("projects")
}

fn pdb_write_jsonl_lines(projects: &Path, id: &str, count: usize, marker: &str) {
    let dir = projects.join("proj-a");
    std::fs::create_dir_all(&dir).unwrap();
    let text: String = (0..count)
        .map(|index| {
            let line = json!({
                "id": format!("m-{index}"),
                "type": "message",
                "role": if index % 2 == 0 { "user" } else { "assistant" },
                "content": [{"type": "text", "text": format!("{marker}-{index}")}],
                "sessionId": id,
                "timestamp": 1_700_000_000_000_i64 + index as i64,
            });
            format!("{line}\n")
        })
        .collect();
    std::fs::write(dir.join(format!("{id}.jsonl")), text).unwrap();
}

fn pdb_write_jsonl(projects: &Path, id: &str, marker: &str) {
    pdb_write_jsonl_lines(projects, id, 2, marker);
}

fn pdb_seed_legacy_messages(
    fixture: &Fixture,
    uid: &str,
    id: &str,
    title: &str,
    markers: &[&str],
) {
    let ws_dir = vscode_session::history_root(&fixture.root, uid).join(PDB_WS);
    let index_path = ws_dir.join("index.json");
    let mut index = vscode_session::read_json(&index_path)
        .unwrap_or_else(|| json!({"conversations": []}));
    index["conversations"].as_array_mut().unwrap().push(json!({
        "id": id, "type": "craft", "name": title,
        "createdAt": "2026-12-01T00:00:00.000Z",
        "lastMessageAt": "2026-12-01T00:00:00.000Z",
    }));
    write(&index_path, &index.to_string());
    let conv_dir = ws_dir.join(id);
    let message_ids: Vec<Value> = (1..=markers.len())
        .map(|n| json!({"id": format!("m{n}")}))
        .collect();
    write(
        &conv_dir.join("index.json"),
        &json!({"messages": message_ids, "requests": []}).to_string(),
    );
    for (idx, marker) in markers.iter().enumerate() {
        let n = idx + 1;
        write(
            &conv_dir.join("messages").join(format!("m{n}.json")),
            &json!({
                "role": "user",
                "message": json!({"role": "user", "content": marker}).to_string(),
                "id": format!("m{n}"),
                "extra": json!({
                    "requestId": format!("r{n}"),
                    "responseId": format!("m{n}"),
                    "modelId": "deepseek-v4"
                })
                .to_string(),
                "createdAt": "2026-12-01T00:00:00.000Z",
            })
            .to_string(),
        );
    }
}

fn pdb_seed_legacy(fixture: &Fixture, uid: &str, id: &str, title: &str, marker: &str) {
    pdb_seed_legacy_messages(fixture, uid, id, title, &[marker]);
}

fn pdb_create_db(fixture: &Fixture, uid: &str) -> PathBuf {
    let path = fixture.root.join(uid).join("VSCode").join("codebuddy.db");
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
        );
        INSERT INTO catalog_metadata (singleton, epoch, head_revision, schema_version) VALUES (1, 1, 10, 1);",
    )
    .unwrap();
    path
}

fn pdb_insert_row(
    db: &Path,
    id: &str,
    uid: &str,
    title: &str,
    updated_at: i64,
    provider: &str,
) {
    let conn = Connection::open(db).unwrap();
    conn.execute(
        "INSERT INTO conversations (id, user_id, workspace, workspace_key, \
            workspace_display_name, type, title, custom_title, created_at, last_message_at, \
            deleted_at, archived_at, runtime_provider) \
         VALUES (?1, ?2, 'e:/projA', ?3, '项目A', 'craft', ?4, NULL, 1, ?5, NULL, NULL, ?6)",
        rusqlite::params![id, uid, PDB_KEY, title, updated_at, provider],
    )
    .unwrap();
}

fn pdb_content_text(
    location: Option<crate::modules::vscode_session_sync::register::SessionLocation>,
) -> Option<String> {
    match location {
        Some(location) => match location.content {
            ContentState::Ready(snapshot) => Some(snapshot.text),
            _ => None,
        },
        None => None,
    }
}

#[test]
fn plugin_db_content_dispatch_and_locator_scan() {
    let fixture = Fixture::new("plugin-db-dispatch");
    let projects = pdb_projects_dir(&fixture);
    std::fs::create_dir_all(&projects).unwrap();
    let db = pdb_create_db(&fixture, PDB_SRC_UID);

    // cbc UUID：JSONL 正文。
    pdb_write_jsonl(&projects, PDB_CBC_SRC, "jsonl-new");
    pdb_insert_row(&db, PDB_CBC_SRC, PDB_SRC_UID, "新会话", 5000, "cbc");

    // cbc 32-hex 且旧 history 目录仍在：阶段①按存量 4.x 关联组保护，继续读旧目录（可写）。
    pdb_seed_legacy(&fixture, PDB_SRC_UID, PDB_CBC_HEX, "旧标题", "legacy-old");
    pdb_write_jsonl(&projects, PDB_CBC_HEX, "jsonl-overrides");
    pdb_insert_row(&db, PDB_CBC_HEX, PDB_SRC_UID, "DB标题", 6000, "cbc");

    // cbc 32-hex 但没有旧 history 目录/索引：属于 5.x 新会话，正文走 JSONL（只读）。
    pdb_write_jsonl(&projects, PDB_CBC_HEX_NO_DIR, "jsonl-hex-no-dir");
    pdb_insert_row(&db, PDB_CBC_HEX_NO_DIR, PDB_SRC_UID, "无旧目录的 32hex", 6500, "cbc");

    // cbc 无 JSONL 的幽灵行：即使同 id 旧目录还在，也不得回落旧目录。
    pdb_seed_legacy(&fixture, PDB_SRC_UID, PDB_CBC_GHOST, "旧幽灵", "legacy-ghost");
    pdb_insert_row(&db, PDB_CBC_GHOST, PDB_SRC_UID, "缺正文", 7000, "cbc");

    // codebuddy-ide-4：有旧目录 → 正文读旧目录，标题取 DB。
    pdb_seed_legacy(&fixture, PDB_SRC_UID, PDB_IDE4_WITH_DIR, "旧目录标题", "ide4-body");
    pdb_insert_row(&db, PDB_IDE4_WITH_DIR, PDB_SRC_UID, "DB改名", 4000, "codebuddy-ide-4");

    // codebuddy-ide-4 无目录：幽灵行，不加入定位表。
    pdb_insert_row(&db, PDB_IDE4_GHOST, PDB_SRC_UID, "无目录", 3000, "codebuddy-ide-4");

    let cbc_text = pdb_content_text(super::register::session_location_and_content_with_projects(
        VSCODE_STORE,
        &fixture.root,
        PDB_SRC_UID,
        PDB_CBC_SRC,
        Some(&projects),
    ))
    .expect("cbc UUID 正文应可读");
    assert!(cbc_text.contains("jsonl-new"), "{cbc_text}");
    assert_eq!(cbc_text.lines().count(), 2);

    let hex_text = pdb_content_text(super::register::session_location_and_content_with_projects(
        VSCODE_STORE,
        &fixture.root,
        PDB_SRC_UID,
        PDB_CBC_HEX,
        Some(&projects),
    ))
    .expect("旧 4.x 保护组正文应可读");
    // 存量 4.x 组按 v0.10.8 行为读旧目录索引，不读已转 JSONL 的新内容。
    assert!(hex_text.contains("\"messages\""), "{hex_text}");
    assert!(
        !hex_text.contains("jsonl-overrides"),
        "旧 4.x 保护组不得读 JSONL：{hex_text}"
    );

    let hex_no_dir_text =
        pdb_content_text(super::register::session_location_and_content_with_projects(
            VSCODE_STORE,
            &fixture.root,
            PDB_SRC_UID,
            PDB_CBC_HEX_NO_DIR,
            Some(&projects),
        ))
        .expect("无旧目录的 cbc 32-hex 正文应可读");
    assert!(
        hex_no_dir_text.contains("jsonl-hex-no-dir"),
        "{hex_no_dir_text}"
    );

    assert!(
        super::register::session_location_and_content_with_projects(
            VSCODE_STORE,
            &fixture.root,
            PDB_SRC_UID,
            PDB_CBC_GHOST,
            Some(&projects),
        )
        .is_none(),
        "cbc 缺 JSONL 不得回落到同 id 旧目录"
    );

    let ide4_text = pdb_content_text(super::register::session_location_and_content_with_projects(
        VSCODE_STORE,
        &fixture.root,
        PDB_SRC_UID,
        PDB_IDE4_WITH_DIR,
        Some(&projects),
    ))
    .expect("codebuddy-ide-4 正文应可读");
    // 旧目录树正文的 text 是会话索引原文（消息正文在 messages/*.json 里）。
    assert!(ide4_text.contains("\"messages\""), "{ide4_text}");

    assert!(
        super::register::session_location_and_content_with_projects(
            VSCODE_STORE,
            &fixture.root,
            PDB_SRC_UID,
            PDB_IDE4_GHOST,
            Some(&projects),
        )
        .is_none(),
        "无目录的旧库行不伪造内容"
    );

    let scan = conversation_index_scan_with_projects(
        VSCODE_STORE,
        &fixture.root,
        PDB_SRC_UID,
        Some(&projects),
    );
    assert!(scan.locators.contains_key(PDB_CBC_SRC));
    assert!(scan.locators.contains_key(PDB_CBC_HEX));
    assert!(scan.locators.contains_key(PDB_CBC_HEX_NO_DIR));
    assert!(scan.locators.contains_key(PDB_IDE4_WITH_DIR));
    assert!(!scan.locators.contains_key(PDB_CBC_GHOST));
    assert!(!scan.locators.contains_key(PDB_IDE4_GHOST));
    assert!(scan.db_ghosts.contains(PDB_CBC_GHOST));
    assert_eq!(scan.locators[PDB_IDE4_WITH_DIR].title, "DB改名");
    assert_eq!(scan.locators[PDB_CBC_SRC].title, "新会话");
    assert_eq!(
        scan.locators[PDB_CBC_HEX].title, "旧标题",
        "旧 4.x 保护组定位保持旧目录标题（v0.10.8 行为）"
    );
    assert_eq!(scan.locators[PDB_CBC_HEX_NO_DIR].title, "无旧目录的 32hex");
    assert!(!scan.holds(PDB_CBC_GHOST));
    assert!(scan.holds(PDB_CBC_SRC));
}

/// 沙箱家目录守卫：把 `WB_SHIFT_HOME` 指到临时目录，析构恢复原值。
struct PdbHomeGuard {
    root: PathBuf,
    previous: Option<std::ffi::OsString>,
}

impl PdbHomeGuard {
    fn new(root: PathBuf) -> Self {
        let previous = std::env::var_os(crate::modules::config::HOME_ENV_VAR);
        std::env::set_var(crate::modules::config::HOME_ENV_VAR, &root);
        Self { root, previous }
    }
}

impl Drop for PdbHomeGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(crate::modules::config::HOME_ENV_VAR, value),
            None => std::env::remove_var(crate::modules::config::HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn pdb_write_group(paths: &SessionPaths, group_id: &str, src_id: &str, dst_id: &str) {
    session_link::with_link_store_write(paths, |store| {
        let group = LinkGroup {
            id: group_id.to_string(),
            variant: WbVariant::Cn,
            created_at: 1,
            members: vec![
                LinkMember {
                    member_id: "m-src".to_string(),
                    account_id: None,
                    uid: PDB_SRC_UID.to_string(),
                    session_id: src_id.to_string(),
                    variant: Some(WbVariant::Cn),
                    state: MemberState::Active,
                    linked_at: 1,
                    last_synced_at: None,
                },
                LinkMember {
                    member_id: "m-dst".to_string(),
                    account_id: None,
                    uid: PDB_DST_UID.to_string(),
                    session_id: dst_id.to_string(),
                    variant: Some(WbVariant::Cn),
                    state: MemberState::Active,
                    linked_at: 1,
                    last_synced_at: None,
                },
            ],
            pair_bases: Vec::new(),
        };
        store.groups.push(group);
        Ok(())
    })
    .expect("写入测试关联组");
}

#[tokio::test]
async fn plugin_db_preview_without_baseline_is_unknown_and_ghost_rows_do_not_keep_groups() {
    let _env_lock = crate::modules::TEST_ENV_LOCK.lock().await;
    let fixture = Fixture::new("plugin-db-preview");
    let home = fixture.base.join("sbox-home");
    std::fs::create_dir_all(&home).unwrap();
    let _guard = PdbHomeGuard::new(home.clone());
    let projects = home.join(".codebuddy").join("projects");
    pdb_write_jsonl(&projects, PDB_CBC_SRC, "src-body");
    pdb_write_jsonl(&projects, PDB_CBC_DST, "dst-body");

    let src_db = pdb_create_db(&fixture, PDB_SRC_UID);
    let dst_db = pdb_create_db(&fixture, PDB_DST_UID);
    pdb_insert_row(&src_db, PDB_CBC_SRC, PDB_SRC_UID, "DB源标题", 5000, "cbc");
    pdb_insert_row(&dst_db, PDB_CBC_DST, PDB_DST_UID, "DB目标标题", 5000, "cbc");

    let paths = fixture.paths();
    pdb_write_group(&paths, "grp-plugin-db", PDB_CBC_SRC, PDB_CBC_DST);
    let target = json!({"id": "acc-dst", "uid": PDB_DST_UID, "nickname": "目标账号"});
    let report = links_preview_at(&fixture.root, &paths, PDB_SRC_UID, &target).unwrap();
    let groups = report["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "JSONL 正文存在的 DB 组应被列出：{report}");
    let group = &groups[0];
    assert_eq!(group["title"], json!("DB源标题"), "{report}");
    assert_eq!(group["verdict"], json!("unknown"), "{report}");
    assert_eq!(group["availableModes"], json!([]), "{report}");
    assert_eq!(group["defaultChecked"], json!(false), "{report}");
    assert!(
        group["reason"].as_str().unwrap_or("").contains("上次一致"),
        "无基线时按真实判定给出原因，而非阶段①只读占位：{report}"
    );
    assert_eq!(group["recordCount"]["source"], json!(2), "{report}");
    assert_eq!(group["recordCount"]["target"], json!(2), "{report}");

    // 源 JSONL 被移走（DB 行还在）：压掉同 id 旧目录证据 → 索引可读且无条目 → Gone，组不保留。
    let src_body = projects.join("proj-a").join(format!("{PDB_CBC_SRC}.jsonl"));
    std::fs::remove_file(&src_body).unwrap();
    let ws_dir = vscode_session::history_root(&fixture.root, PDB_SRC_UID).join(PDB_WS);
    write(
        &ws_dir.join("index.json"),
        &json!({"conversations": []}).to_string(),
    );
    std::fs::create_dir_all(ws_dir.join(PDB_CBC_SRC)).unwrap();
    let report = links_preview_at(&fixture.root, &paths, PDB_SRC_UID, &target).unwrap();
    assert_eq!(
        report["groups"].as_array().unwrap().len(),
        0,
        "cbc 正文缺失的幽灵行不得靠旧目录判断为存活：{report}"
    );
}

#[tokio::test]
async fn plugin_db_migrated_legacy_group_preview_reason_mentions_4x_migration() {
    let _env_lock = crate::modules::TEST_ENV_LOCK.lock().await;
    let fixture = Fixture::new("plugin-db-migrated-legacy");
    let home = fixture.base.join("sbox-home");
    std::fs::create_dir_all(&home).unwrap();
    let _guard = PdbHomeGuard::new(home.clone());
    let projects = home.join(".codebuddy").join("projects");
    pdb_write_jsonl(&projects, PDB_CBC_HEX, "legacy-migrated-body");
    pdb_write_jsonl(&projects, PDB_CBC_DST, "dst-body");

    let src_db = pdb_create_db(&fixture, PDB_SRC_UID);
    let dst_db = pdb_create_db(&fixture, PDB_DST_UID);
    pdb_insert_row(&src_db, PDB_CBC_HEX, PDB_SRC_UID, "迁移后的旧会话", 5000, "cbc");
    pdb_insert_row(&dst_db, PDB_CBC_DST, PDB_DST_UID, "目标会话", 5000, "cbc");

    let paths = fixture.paths();
    pdb_write_group(&paths, "grp-migrated-legacy", PDB_CBC_HEX, PDB_CBC_DST);
    let target = json!({"id": "acc-dst", "uid": PDB_DST_UID, "nickname": "目标账号"});
    let report = links_preview_at(&fixture.root, &paths, PDB_SRC_UID, &target).unwrap();
    let groups = report["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{report}");
    let group = &groups[0];
    assert_eq!(group["availableModes"], json!([]), "{report}");
    let reason = group["reason"].as_str().unwrap_or("");
    assert!(
        reason.contains("4.x") && reason.contains("JSONL"),
        "旧 4.x 组一侧迁到 JSONL 的只读文案必须与 5.x 新会话区分：{report}"
    );
}

#[tokio::test]
async fn plugin_db_legacy_group_with_cbc_hex_member_stays_writable_on_old_dir() {
    let _env_lock = crate::modules::TEST_ENV_LOCK.lock().await;
    let fixture = Fixture::new("plugin-db-old-group-writable");
    let home = fixture.base.join("sbox-home");
    std::fs::create_dir_all(&home).unwrap();
    let _guard = PdbHomeGuard::new(home.clone());
    let projects = home.join(".codebuddy").join("projects");
    // 源侧 JSONL 有 4 条记录（较新）：如果误走 JSONL，recordCount 会是 4。
    pdb_write_jsonl_lines(&projects, PDB_CBC_HEX, 4, "jsonl-newer");

    // 源账号 DB 有 cbc 32-hex 行；旧 history 目录/索引仍在。
    let src_db = pdb_create_db(&fixture, PDB_SRC_UID);
    pdb_insert_row(&src_db, PDB_CBC_HEX, PDB_SRC_UID, "DB新标题", 5000, "cbc");
    pdb_seed_legacy_messages(
        &fixture,
        PDB_SRC_UID,
        PDB_CBC_HEX,
        "旧目录源",
        &["s1", "s2"],
    );
    // 目标侧是老 4.x 旧目录成员（2 条源 vs 1 条目标 → 可快进）。
    pdb_seed_legacy_messages(
        &fixture,
        PDB_DST_UID,
        PDB_LEGACY_TARGET,
        "旧目录目标",
        &["s1"],
    );

    let paths = fixture.paths();
    pdb_write_group(&paths, "grp-old-writable", PDB_CBC_HEX, PDB_LEGACY_TARGET);
    let target = json!({"id": "acc-dst", "uid": PDB_DST_UID, "nickname": "目标账号"});
    let report = links_preview_at(&fixture.root, &paths, PDB_SRC_UID, &target).unwrap();
    let groups = report["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "旧 4.x 组必须仍然列出：{report}");
    let group = &groups[0];
    assert_eq!(
        group["title"],
        json!("旧目录源"),
        "旧 4.x 组标题/内容按旧目录口径：{report}"
    );
    assert_eq!(group["verdict"], json!("fastForward"), "{report}");
    let modes = group["availableModes"].as_array().unwrap();
    assert!(
        modes.iter().any(|mode| mode == "fastForward"),
        "旧 4.x 组必须保持可写 / 可同步：{report}"
    );
    assert_eq!(group["defaultChecked"], json!(true), "{report}");
    assert_eq!(group["recordCount"]["source"], json!(2), "{report}");
    assert_eq!(group["recordCount"]["target"], json!(1), "{report}");
    assert!(
        !group["reason"].as_str().unwrap_or("").contains("5.x"),
        "旧 4.x 组不得落入 5.x 只读文案：{report}"
    );
}
