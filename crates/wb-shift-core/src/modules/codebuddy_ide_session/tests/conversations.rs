// 新版会话库（`~/.codebuddy/codebuddy.db`）的单测：临时库 + 临时正文目录。

use crate::modules::codebuddy_ide_session::conversations::{
    account_has_rows_in, conversation_account_uids_in, list_sessions_in, migrate_sessions_in,
    workspace_key_to_path,
};
use crate::modules::codebuddy_ide_session::list::merge_db_sessions;
use rusqlite::Connection;
use std::path::PathBuf;

const SRC: &str = "a6efe09f-9093-4606-90c2-c69a4dc696e9";
const DST: &str = "536d52a9-394e-4e32-9213-d39a58da4d64";
const ID_A: &str = "aaaaaaaa-1111-2222-3333-444444444444";
const ID_B: &str = "bbbbbbbb-1111-2222-3333-444444444444";
const ID_DST: &str = "cccccccc-1111-2222-3333-444444444444";

fn temp_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wb-shift-conv-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn seed_db(path: &Path) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(&format!(
        "CREATE TABLE conversations (
            id TEXT PRIMARY KEY, user_id TEXT, workspace_key TEXT, title TEXT, custom_title TEXT,
            type TEXT, created_at INTEGER, last_message_at INTEGER, deleted_at INTEGER,
            archived_at INTEGER, revision INTEGER);
         CREATE TABLE conversation_runtime_sources (
            user_id TEXT, conversation_id TEXT, runtime_session_id TEXT);
         INSERT INTO conversations VALUES ('{ID_A}', '{SRC}', 'uri-v1:file:///F%3A/a', '会话一', NULL, 'craft', 1000, 2000, NULL, NULL, 0);
         INSERT INTO conversations VALUES ('{ID_B}', '{SRC}', 'uri-v1:file:///F%3A/b', NULL, '自定义标题', 'craft', 1000, 3000, NULL, NULL, 0);
         INSERT INTO conversations VALUES ('{ID_DST}', '{DST}', 'uri-v1:file:///F%3A/c', '别人的', NULL, 'craft', 1000, 4000, NULL, NULL, 0);
         INSERT INTO conversations VALUES ('dddddddd-1111-2222-3333-444444444444', '{SRC}', 'uri-v1:file:///F%3A/d', '已删除', NULL, 'craft', 1000, 5000, 1, NULL, 0);
         INSERT INTO conversation_runtime_sources VALUES ('{SRC}', '{ID_A}', 'runtime-1');"
    ))
    .unwrap();
}

#[test]
fn list_new_store_sessions_only_for_current_account() {
    let root = temp_root("list");
    let db = root.join("codebuddy.db");
    seed_db(&db);
    let projects = root.join("projects");
    std::fs::create_dir_all(projects.join("workspace-a")).unwrap();
    std::fs::write(projects.join("workspace-a").join(format!("{ID_A}.jsonl")), b"{}\n").unwrap();
    // 顶层布局 + 空文件：仍要列出，但 hasHistory 为 false。
    std::fs::write(projects.join(format!("{ID_B}.jsonl")), b"").unwrap();

    let rows = list_sessions_in(&db, Some(&projects), SRC);
    assert_eq!(rows.len(), 2, "只应列当前账号且未删除的会话: {rows:?}");

    let first = rows
        .iter()
        .find(|row| row["id"] == ID_B)
        .expect("自定义标题的会话应出现");
    assert_eq!(first["title"], "自定义标题");
    assert_eq!(first["hasHistory"], false);
    assert_eq!(first["store"], "db");

    let second = rows
        .iter()
        .find(|row| row["id"] == ID_A)
        .expect("有正文的会话应出现");
    assert_eq!(second["hasHistory"], true);
    assert_eq!(second["workspaceHash"].as_str().unwrap().len(), 32);

    // 其他账号与已删除的会话不得出现。
    assert!(rows.iter().all(|row| row["id"] != ID_DST));
    assert!(rows.iter().all(|row| row["id"] != "dddddddd-1111-2222-3333-444444444444"));

    let _ = std::fs::remove_dir_all(&root);
}

/// 新版库对该账号已有记录时，旧目录树的幽灵会话（已删除/已归档/查无此记录）不得回流列表。
#[test]
fn db_account_rows_hide_legacy_ghost_sessions() {
    let root = temp_root("legacy-ghost");
    let db = root.join("codebuddy.db");
    seed_db(&db);
    assert!(account_has_rows_in(&db, SRC));
    assert!(account_has_rows_in(&db, DST), "仅存在于库里的账号也算新版库已接管");
    assert!(
        !account_has_rows_in(&db, "00000000-0000-0000-0000-000000000000"),
        "没有任何行的账号应回退旧树"
    );
    assert!(!account_has_rows_in(&root.join("missing.db"), SRC));
    assert!(!account_has_rows_in(&db, "../escape"));

    let legacy_row = |id: &str, title: &str| {
        serde_json::json!({
            "id": id,
            "workspaceHash": "0123456789abcdef0123456789abcdef",
            "title": title,
            "updatedAt": 9_999,
            "type": "craft",
            "hasHistory": true,
        })
    };
    let legacy = || {
        serde_json::json!({
            "sourceUid": SRC,
            "sessions": [
                legacy_row("legacy-ghost-1", "旧树已删会话"),
                legacy_row(ID_A, "旧树里的同名会话"),
            ],
            "skipped": 2,
            "dataRoot": "/tmp/legacy",
        })
    };

    let db_rows = list_sessions_in(&db, None, SRC);
    let merged = merge_db_sessions(legacy(), true, db_rows);
    let ids: Vec<&str> = merged["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![ID_B, ID_A], "只应保留新版库里的未删除会话: {merged}");
    assert_eq!(merged["sourceUid"], SRC);
    assert_eq!(merged["dataRoot"], "/tmp/legacy");
    assert_eq!(merged["skipped"], 0);

    // 新版库已接管但该账号只剩已删除/归档行：结果为空，旧树不能把幽灵带回来。
    let hidden = merge_db_sessions(legacy(), true, Vec::new());
    assert_eq!(hidden["sessions"].as_array().unwrap().len(), 0, "{hidden}");

    // 新版库没有该账号的任何行（未升级/全新账号）：原样回退旧树。
    let fallback = merge_db_sessions(legacy(), false, Vec::new());
    assert_eq!(fallback, legacy());
}

#[test]
fn account_rows_detection_requires_conversations_table() {
    let root = temp_root("no-table");
    let db = root.join("codebuddy.db");
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch("CREATE TABLE other (id TEXT);").unwrap();
    drop(conn);
    assert!(!account_has_rows_in(&db, SRC));
    let _ = std::fs::remove_dir_all(&root);
}

/// 新库会话必须带出工作区归属，否则前端把整份列表塞进「未分组」（2026-11-29 实证）。
#[test]
fn list_carries_workspace_path_and_space() {
    let root = temp_root("workspace");
    let db = root.join("codebuddy.db");
    seed_db(&db);
    let rows = list_sessions_in(&db, None, SRC);
    let first = rows
        .iter()
        .find(|row| row["id"] == ID_A)
        .expect("会话应出现");

    // `uri-v1:file:///F%3A/a` → `F:\a`：前端按最后一段分组命名。
    assert_eq!(first["cwd"], "F:\\a", "{first:?}");
    // 同一工作区直接当空间 id；测试库没有 workspace_display_name 列，名字回退为 null。
    assert_eq!(first["spaceId"], "uri-v1:file:///F%3A/a", "{first:?}");
    assert!(first["spaceName"].is_null(), "{first:?}");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn workspace_key_decodes_to_readable_path() {
    // 盘符冒号被百分号编码（真实库里的形态）。
    assert_eq!(workspace_key_to_path("uri-v1:file:///F%3A/x"), "F:\\x");
    // 非 ASCII 目录名（中文 / 空格）。
    assert_eq!(
        workspace_key_to_path("uri-v1:file:///F%3A/my%20dir/%E4%B8%AD%E6%96%87"),
        "F:\\my dir\\中文"
    );
    // 无 scheme 前缀的裸 URI 也认。
    assert_eq!(workspace_key_to_path("file:///C%3A/Users/x"), "C:\\Users\\x");
    // 恰好以 `%XX` 结尾：解码不能漏掉最后三个字节。
    assert_eq!(workspace_key_to_path("uri-v1:file:///F%3A/a%3A"), "F:\\a:");
    // 解不出来一律空串：绝不拿原始 key 冒充路径（分组名会变成一长串 URI）。
    assert_eq!(workspace_key_to_path(""), "");
    assert_eq!(workspace_key_to_path("未知形"), "");
    assert_eq!(workspace_key_to_path("https://example.com/x"), "");
}

#[test]
fn migrate_moves_ownership_and_backs_up() {
    let root = temp_root("migrate");
    let db = root.join("codebuddy.db");
    seed_db(&db);
    // `backup_root` 是 kind 根：每次迁移在它下面新建一个唯一目录。
    let backup_root = root.join("backups");
    let ids = vec![
        ID_A.to_string(),
        ID_B.to_string(),
        ID_DST.to_string(),
        "bad id".to_string(),
    ];

    let report = migrate_sessions_in(&db, &backup_root, SRC, DST, &ids).unwrap();
    assert_eq!(report["copied"].as_array().unwrap().len(), 2, "{report:?}");
    let skipped = report["skipped"].as_array().unwrap();
    assert!(skipped.iter().any(|item| item["conversationId"] == ID_DST));
    let errors = report["errors"].as_array().unwrap();
    assert!(errors.iter().any(|item| item["conversationId"] == "bad id"));
    // 备份落在「kind 根 / 唯一时间戳目录 / codebuddy.db」：目录名每次唯一，不再按秒撞名。
    let backup = report["backup"].as_str().expect("报告里必须带备份路径");
    assert!(Path::new(backup).is_file(), "迁移前应留下备份：{backup}");
    assert!(
        Path::new(backup).starts_with(&backup_root),
        "备份必须落在备份根下：{backup}"
    );
    // 报告条目带 `store: db`：前端据此把「已迁移」与「已复制」分开说明（审计 F1）。
    assert_eq!(report["copied"][0]["store"], "db");

    let conn = Connection::open(&db).unwrap();
    let owner: String = conn
        .query_row(
            "SELECT user_id FROM conversations WHERE id = ?1",
            rusqlite::params![ID_A],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(owner, DST);
    let source_owner: String = conn
        .query_row(
            "SELECT user_id FROM conversation_runtime_sources WHERE conversation_id = ?1",
            rusqlite::params![ID_A],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(source_owner, DST);
    let revision: i64 = conn
        .query_row(
            "SELECT revision FROM conversations WHERE id = ?1",
            rusqlite::params![ID_A],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(revision, 1, "迁移应递增 revision，让客户端识别变更");
    drop(conn);

    // 重复迁移：全部走 skipped，不重复计数。
    let again = migrate_sessions_in(&db, &backup_root, SRC, DST, &[ID_A.to_string()]).unwrap();
    assert_eq!(again["copied"].as_array().unwrap().len(), 0);
    assert_eq!(again["skipped"].as_array().unwrap().len(), 1);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn migrate_rejects_missing_table_and_unsafe_uid() {
    let root = temp_root("guard");
    let db = root.join("codebuddy.db");
    Connection::open(&db)
        .unwrap()
        .execute_batch("CREATE TABLE other (id TEXT);")
        .unwrap();
    let error = migrate_sessions_in(&db, &root.join("backups"), SRC, DST, &[ID_A.to_string()])
        .unwrap_err();
    assert!(error.contains("会话库表"), "{error}");

    let error = migrate_sessions_in(&db, &root.join("backups"), "../bad", DST, &[])
        .unwrap_err();
    assert!(error.contains("uid 非法"), "{error}");

    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// R10-02b：复制 / 迁移写完之后补的**归属边界**
//
// 边界落在 `<工具存储根>/usage-origins.json`。断言一律走 `usage_origin` 的只读接口
// （`OriginIndex::load_at` + `attribute`），不直接读 JSON：读取口径与生产消费者
// （`token_stats`）逐字相同——索引命中就用段里的账号，未命中就回退「文件/行自身 uid」，
// 而复制 / 迁移之后这个回退值正是**目标账号**。
// ---------------------------------------------------------------------------

/// 工具存储根 + 会话库备份 kind 根（`<store>/backups/codebuddy-ide-db`）。
///
/// 两个路径一起返回：写入点是从备份根**反推**存储根的（`store_root_from_backup_root`），
/// 用例必须造出与生产同构的三层目录，反推才成立。
fn boundary_store_paths(root: &Path) -> (PathBuf, PathBuf) {
    let store = root.join("store");
    (store.clone(), store.join("backups").join("codebuddy-ide-db"))
}

/// 与 `token_stats` 相同的归属读取口径：索引命中 → 段里的账号；否则回退 `file_uid`。
fn attributed_uid(
    index: &crate::modules::usage_origin::OriginIndex,
    session_id: &str,
    ts: i64,
    file_uid: &str,
) -> String {
    index
        .attribute(
            crate::modules::usage_origin::NS_CODEBUDDY_LIB,
            session_id,
            Some(ts),
        )
        .unwrap_or_else(|| file_uid.to_string())
}

/// 一条可计入的 JSONL 记录（`timestamp` 决定它落在边界之前还是之后）。
fn seed_record(ts: i64) -> String {
    format!(
        r#"{{"timestamp":{ts},"model":"model-cb","cwd":"/fixture/ws","message":{{"usage":{{"input_tokens":10,"output_tokens":1}}}}}}"#
    ) + "\n"
}

/// 真复制：副本继承来源的整份历史，因此复制前那段必须仍归**来源**账号，
/// 复制之后新增的记录才归目标账号。
#[test]
fn copy_writes_ownership_boundary_for_the_copied_session() {
    const HISTORY_TS: i64 = 1_700_000_000_000;
    let root = temp_root("boundary-copy");
    let db = root.join("codebuddy.db");
    seed_db(&db);
    let projects = root.join("projects");
    let ws = projects.join("workspace-a");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(
        ws.join(format!("{ID_A}.jsonl")),
        seed_record(HISTORY_TS) + &seed_record(HISTORY_TS + 1_000),
    )
    .unwrap();
    let (store, backup_kind) = boundary_store_paths(&root);
    let item = CopyItem {
        workspace_hash: "workspace-a".to_string(),
        conversation_id: ID_A.to_string(),
        project_key: None,
        store: Some("db".to_string()),
    };
    let items = [&item];

    let before_call = crate::modules::config::now_ms();
    let report = super::copy::copy_db_sessions_in(&db, &projects, &backup_kind, SRC, DST, &items)
        .expect("复制必须成功");
    let after_call = crate::modules::config::now_ms();
    assert_eq!(report["copied"].as_array().unwrap().len(), 1, "{report:?}");
    assert_eq!(report["errors"].as_array().unwrap().len(), 0, "{report:?}");
    let new_id = report["copied"][0]["newId"]
        .as_str()
        .expect("报告里必须带新 id")
        .to_string();

    // 副本在库里归目标账号：这就是索引未命中时「文件自身 uid」的回退值。
    let conn = Connection::open(&db).unwrap();
    let owner: String = conn
        .query_row(
            "SELECT user_id FROM conversations WHERE id = ?1",
            rusqlite::params![new_id],
            |row| row.get(0),
        )
        .unwrap();
    drop(conn);
    assert_eq!(owner, DST);

    let index = crate::modules::usage_origin::OriginIndex::load_at(&store);
    let entry = index
        .entry(crate::modules::usage_origin::NS_CODEBUDDY_LIB, &new_id)
        .expect("复制成功后必须留下一条归属边界");
    // 段只有一条：`(boundary, 来源账号)`。boundary 必须落在本次调用的区间里
    // ——它取的是「操作开始时刻」，不是写盘之后的时刻。
    assert_eq!(entry.segments.len(), 1, "{entry:?}");
    assert_eq!(entry.segments[0].uid, SRC);
    assert!(
        (before_call..=after_call).contains(&entry.segments[0].until_ms),
        "boundary 必须取操作开始时刻：{} 不在 [{before_call}, {after_call}]",
        entry.segments[0].until_ms
    );

    // 复制前那段（来源账号产生的历史）归来源；
    assert_eq!(
        attributed_uid(&index, &new_id, HISTORY_TS, DST),
        SRC,
        "复制前的历史必须仍归来源账号"
    );
    // 复制之后新增的记录（时间戳在 boundary 之后）归目标。
    assert_eq!(
        attributed_uid(&index, &new_id, after_call + 1_000, DST),
        DST,
        "复制之后新增的记录必须归目标账号"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// 切号迁移：整段历史整行换到目标账号，写边界必须用**更新前**的 uid 作来源，
/// 边界之前归来源、之后归目标（迁移后的行已经属于目标，回退值就是目标）。
#[test]
fn migrate_writes_ownership_boundary_with_the_pre_update_uid() {
    let root = temp_root("boundary-migrate");
    let db = root.join("codebuddy.db");
    seed_db(&db);
    let (store, backup_kind) = boundary_store_paths(&root);

    let before_call = crate::modules::config::now_ms();
    let report = migrate_sessions_in(&db, &backup_kind, SRC, DST, &[ID_A.to_string()])
        .expect("迁移必须成功");
    let after_call = crate::modules::config::now_ms();
    assert_eq!(report["copied"].as_array().unwrap().len(), 1, "{report:?}");

    // 迁移之后库里那一行已经属于目标账号（回退值 = 目标）。
    let conn = Connection::open(&db).unwrap();
    let owner: String = conn
        .query_row(
            "SELECT user_id FROM conversations WHERE id = ?1",
            rusqlite::params![ID_A],
            |row| row.get(0),
        )
        .unwrap();
    drop(conn);
    assert_eq!(owner, DST);

    let index = crate::modules::usage_origin::OriginIndex::load_at(&store);
    let entry = index
        .entry(crate::modules::usage_origin::NS_CODEBUDDY_LIB, ID_A)
        .expect("迁移成功后必须留下一条归属边界");
    assert_eq!(entry.segments.len(), 1, "{entry:?}");
    // 来源是**更新前**的 uid：拿目标 uid 当来源等于没写边界（历史会整段留在目标名下）。
    assert_eq!(entry.segments[0].uid, SRC);
    assert!(
        (before_call..=after_call).contains(&entry.segments[0].until_ms),
        "boundary 必须取操作开始时刻：{} 不在 [{before_call}, {after_call}]",
        entry.segments[0].until_ms
    );
    // 迁移前的历史（`last_message_at` 都在 1970 年附近，远早于 boundary）归来源。
    assert_eq!(
        attributed_uid(&index, ID_A, 2_000, DST),
        SRC,
        "迁移前的历史必须仍归来源账号"
    );
    assert_eq!(
        attributed_uid(&index, ID_A, after_call + 1_000, DST),
        DST,
        "迁移之后新增的记录必须归目标账号"
    );

    // 只迁移了一条：另一条来源会话不得凭空多出边界（`copied` 之外的 id 不写入）。
    assert!(
        index
            .entry(crate::modules::usage_origin::NS_CODEBUDDY_LIB, ID_B)
            .is_none(),
        "没被迁移的会话不应出现边界"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// 归属索引写不进去（只读挂载 / 权限不足 / 句柄打不开）时，复制与迁移**仍然成功**，
/// 只是没有边界——一次已经写完的复制/迁移绝不能被归属索引反过来报成失败。
///
/// 失败形态用「`usage-origins.json` 位置被一个目录占住」模拟：与「打开失败」走同一条
/// 代码路径（`load_at` 读不到 → 空索引；`save_at` 写不进 → 返回 `false` + 一行日志），
/// 但不需要依赖文件权限（Windows 上只读位对目录内新建文件无效，用例不可靠）。
#[test]
fn boundary_write_failure_keeps_copy_and_migrate_successful() {
    const HISTORY_TS: i64 = 1_700_000_000_000;
    let root = temp_root("boundary-unwritable");
    let db = root.join("codebuddy.db");
    seed_db(&db);
    let projects = root.join("projects");
    let ws = projects.join("workspace-a");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join(format!("{ID_A}.jsonl")), seed_record(HISTORY_TS)).unwrap();
    let (store, backup_kind) = boundary_store_paths(&root);
    // 索引文件的位置被目录占住：读写都会失败，但备份根照旧可用。
    std::fs::create_dir_all(store.join(crate::modules::usage_origin::FILE_NAME)).unwrap();

    let items = [&CopyItem {
        workspace_hash: "workspace-a".to_string(),
        conversation_id: ID_A.to_string(),
        project_key: None,
        store: Some("db".to_string()),
    }];
    let copy = super::copy::copy_db_sessions_in(&db, &projects, &backup_kind, SRC, DST, &items)
        .expect("索引写不进也不能让复制失败");
    assert_eq!(copy["copied"].as_array().unwrap().len(), 1, "{copy:?}");
    assert_eq!(copy["errors"].as_array().unwrap().len(), 0, "{copy:?}");
    let copied_id = copy["copied"][0]["newId"].as_str().unwrap().to_string();

    let migrate = migrate_sessions_in(&db, &backup_kind, SRC, DST, &[ID_B.to_string()])
        .expect("索引写不进也不能让迁移失败");
    assert_eq!(migrate["copied"].as_array().unwrap().len(), 1, "{migrate:?}");

    // 两次操作都真的落库了：只是没有边界。
    let conn = Connection::open(&db).unwrap();
    for id in [copied_id.as_str(), ID_B] {
        let owner: String = conn
            .query_row(
                "SELECT user_id FROM conversations WHERE id = ?1",
                rusqlite::params![id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(owner, DST, "{id} 应已归目标账号");
    }
    drop(conn);
    let index = crate::modules::usage_origin::OriginIndex::load_at(&store);
    assert!(
        index.is_empty(),
        "索引不可写时应当是「没有边界」，而不是写坏一份半成品：{}",
        index.len()
    );
    assert!(index
        .entry(crate::modules::usage_origin::NS_CODEBUDDY_LIB, &copied_id)
        .is_none());

    let _ = std::fs::remove_dir_all(&root);
}

/// 限额归因兜底：会话 id → 归属 uid。只返回库里真实存在、且有 uid 的会话。
#[test]
fn conversation_account_uids_maps_known_sessions_only() {
    let root = temp_root("owner");
    let db = root.join("codebuddy.db");
    seed_db(&db);

    let ids = vec![
        ID_A.to_string(),
        ID_DST.to_string(),
        "not-in-db".to_string(),
        "bad id!".to_string(),
        String::new(),
    ];
    let owners = conversation_account_uids_in(&db, &ids);
    assert_eq!(owners.len(), 2, "{owners:?}");
    assert_eq!(owners.get(ID_A).map(String::as_str), Some(SRC));
    assert_eq!(owners.get(ID_DST).map(String::as_str), Some(DST));
    assert!(!owners.contains_key("not-in-db"));
    assert!(!owners.contains_key("bad id!"));

    // 空入参、库不存在、库没有该表时都返回空表（调用方据此继续丢弃事件）。
    assert!(conversation_account_uids_in(&db, &[]).is_empty());
    assert!(conversation_account_uids_in(&root.join("missing.db"), &ids).is_empty());
    let plain = root.join("plain.db");
    Connection::open(&plain)
        .unwrap()
        .execute_batch("CREATE TABLE other (id TEXT);")
        .unwrap();
    assert!(conversation_account_uids_in(&plain, &ids).is_empty());

    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// R10-02b 归属边界数字回归（常规回归：自带合成沙箱）
//
// 它走的是**生产路径**的两端：
//   读 = `token_stats::get_statistics`（`GET /api/token-stats` 调的就是它，认 `WB_SHIFT_HOME`）
//   写 = `copy_db_sessions_in` / `migrate_sessions_in`（本次改动的两个写入点）
// 因此给出的数字就是页面上的数字，不是从段结构反推出来的。
//
// 原本是 `#[ignore]` 的手工证据生成器（要人先设 `R10_02B_EVIDENCE_HOME`，缺变量时静默
// `return`——那是假绿）。数据全部由本文件自己造（合成 jsonl + 合成 sqlite），本机实测 0.28s，
// 因此转成常规回归：沙箱建在 `std::env::temp_dir()` 下，不需要任何外部输入。
// ---------------------------------------------------------------------------

/// 证据里用的两个账号（合成 uid，形状与真实 uid 一致）。
const EVIDENCE_A: &str = "3c2b1a0f9e8d7c6b5a4938271605f4e3";
const EVIDENCE_B: &str = "9f1c0d2e3a4b5c6d7e8f90a1b2c3d4e5";
/// 会被「真复制」的源会话。
const EVIDENCE_COPY_SRC: &str = "aaaa1111bbbb2222cccc3333dddd4444";
/// 会被「切号迁移」的源会话。
const EVIDENCE_MOVE_SRC: &str = "eeee5555ffff6666aaaa7777bbbb8888";

/// 一条会话记录（与 CodeBuddy CLI 日志同构：usage 只带 input/output/cache_read）。
fn evidence_record(ts: i64, input: u64) -> String {
    format!(
        r#"{{"timestamp":{ts},"model":"deepseek-v4.1-flash","cwd":"/sandbox/cb-workspace","message":{{"usage":{{"input_tokens":{input},"output_tokens":1000,"cache_read_input_tokens":0,"total_tokens":{}}}}}}}"#,
        input + 1_000
    ) + "\n"
}

/// `codebuddy-cli` 来源对象（响应里的 `sources[]` 之一）。
fn evidence_source(stats: &Value) -> Value {
    stats["sources"]
        .as_array()
        .and_then(|sources| sources.iter().find(|row| row["source"] == "codebuddy-cli"))
        .cloned()
        .unwrap_or(Value::Null)
}

/// 来源里某个账号的 input 合计（uid 为空串 = 未归属）。
fn evidence_account_input(source: &Value, uid: &str) -> u64 {
    source["accounts"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter(|row| row["uid"] == uid)
                .map(|row| row["summary"]["input"].as_u64().unwrap_or(0))
                .sum()
        })
        .unwrap_or(0)
}

/// 三行数字：`(账号 A, 账号 B, 来源合计)`。
fn evidence_numbers(stats: &Value) -> (u64, u64, u64) {
    let source = evidence_source(stats);
    (
        evidence_account_input(&source, EVIDENCE_A),
        evidence_account_input(&source, EVIDENCE_B),
        source["summary"]["input"].as_u64().unwrap_or(0),
    )
}

/// 跑一轮统计并落一份原始响应（`snap-<label>.json`）。
///
/// 每次快照前做两件事，都是为了把「本次要观察的变量」隔离出来：
/// 1. 清进程内 memo：不清的话同一进程里的第二次调用会拿到上一轮的旧数字；
/// 2. 删历史库 `token_history.db`：R9-01 的历史合并会把**已经删掉的会话**的旧总量重新
///    加回来（那是它该做的事），但在本实验里会掩盖「副本里那 210,000 到底归谁」。
fn evidence_snapshot(home: &Path, label: &str) -> Value {
    crate::modules::token_stats::clear_statistics_memo();
    let history = home.join(".workbuddy-shift").join("token_history.db");
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", history.display()));
    }
    let stats = crate::modules::token_stats::get_statistics(None);
    std::fs::write(home.join(format!("snap-{label}.json")), stats.to_string())
        .expect("write snapshot");
    stats
}

/// 沙箱家目录夹具：在 `temp_dir()` 下自建，构造时把 `WB_SHIFT_HOME` 指过去。
///
/// `WB_SHIFT_HOME` 是**进程级**状态，所以析构必须把原值放回去（派生自「构造时到底有没有设过」
/// 两种情形，不能一律 `remove_var`）：否则本用例 panic 之后，同进程里并行的用例会读到这个
/// 残留沙箱、或在真实家目录上读写（AGENTS §8）。
struct EvidenceHome {
    root: PathBuf,
    previous: Option<std::ffi::OsString>,
}

impl EvidenceHome {
    fn new() -> Self {
        let root = temp_root("evidence-ownership");
        let previous = std::env::var_os(crate::modules::config::HOME_ENV_VAR);
        std::env::set_var(crate::modules::config::HOME_ENV_VAR, &root);
        Self { root, previous }
    }
}

impl Drop for EvidenceHome {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(crate::modules::config::HOME_ENV_VAR, value),
            None => std::env::remove_var(crate::modules::config::HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// 出证据：造沙箱家目录 → 跑真复制 → 跑切号迁移 → 每一步前后各读一次统计。
///
/// 输入全部由本用例自己造（见上方常量与本函数体），**不读真实样本、不依赖外部环境变量**：
/// 缺输入就静默 `return` 是假绿，这条路径在本轮转常规回归时已删除。
#[tokio::test]
async fn evidence_ownership_boundary_numbers() {
    // 与其它改写进程级 `WB_SHIFT_HOME` 的用例共用同一把锁：并行跑时不许读到对方的沙箱。
    let _env = crate::modules::TEST_ENV_LOCK.lock().await;
    let sandbox = EvidenceHome::new();
    let home = &sandbox.root;
    let codebuddy = home.join(".codebuddy");
    let projects = codebuddy.join("projects").join("cb-workspace");
    std::fs::create_dir_all(&projects).expect("create sandbox projects");

    let now = crate::modules::config::now_ms();
    let hour = 3_600_000i64;
    // 复制源：两条历史（合计 input 210,000）。
    std::fs::write(
        projects.join(format!("{EVIDENCE_COPY_SRC}.jsonl")),
        evidence_record(now - 30 * hour, 120_000)
            + &evidence_record(now - 28 * hour, 90_000),
    )
    .expect("seed copy source body");
    // 迁移源：两条历史（合计 input 75,000）。
    std::fs::write(
        projects.join(format!("{EVIDENCE_MOVE_SRC}.jsonl")),
        evidence_record(now - 6 * hour, 50_000) + &evidence_record(now - 5 * hour, 25_000),
    )
    .expect("seed migrate source body");

    let db = codebuddy.join("codebuddy.db");
    Connection::open(&db)
        .expect("create sandbox db")
        .execute_batch(&format!(
            "CREATE TABLE conversations (
                id TEXT PRIMARY KEY, user_id TEXT, workspace_key TEXT, title TEXT,
                custom_title TEXT, type TEXT, created_at INTEGER, last_message_at INTEGER,
                deleted_at INTEGER, archived_at INTEGER, revision INTEGER);
             CREATE TABLE conversation_runtime_sources (
                user_id TEXT, conversation_id TEXT, runtime_session_id TEXT);
             INSERT INTO conversations VALUES
                ('{EVIDENCE_COPY_SRC}', '{EVIDENCE_A}', 'uri-v1:file:///F%3A/cb', '待复制', NULL, 'craft', 1000, 2000, NULL, NULL, 0),
                ('{EVIDENCE_MOVE_SRC}', '{EVIDENCE_A}', 'uri-v1:file:///F%3A/cb', '待迁移', NULL, 'craft', 1000, 3000, NULL, NULL, 0);"
        ))
        .expect("seed sandbox db");

    let store = home.join(".workbuddy-shift");
    let backup_kind = store.join("backups").join("codebuddy-ide-db");
    let index_path = store.join(crate::modules::usage_origin::FILE_NAME);

    // 0) 复制 / 迁移之前：两条会话都在账号 A 名下。
    let before = evidence_snapshot(home, "0-before");
    let (a0, b0, t0) = evidence_numbers(&before);

    // 1) 真复制：新会话 + 一条「复制之后目标账号自己新增」的记录（input 400,000）。
    let item = CopyItem {
        workspace_hash: "cb-workspace".to_string(),
        conversation_id: EVIDENCE_COPY_SRC.to_string(),
        project_key: None,
        store: Some("db".to_string()),
    };
    let copied = super::copy::copy_db_sessions_in(
        &db,
        &projects,
        &backup_kind,
        EVIDENCE_A,
        EVIDENCE_B,
        &[&item],
    )
    .expect("copy must succeed");
    let new_id = copied["copied"][0]["newId"]
        .as_str()
        .expect("copied id")
        .to_string();
    {
        use std::io::Write as _;
        let copy_body = projects.join(format!("{new_id}.jsonl"));
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&copy_body)
            .expect("open copy body");
        // 时间戳必须**晚于**复制/迁移设下的归属边界。原写法是 `now + 1_000`（now 在用例开头取），
        // 边界取的是操作发生时的真实时钟：本地机器快、1 秒内做完就没事，但 CI 的 Windows runner
        // 慢（该 job 实测 221 秒），边界会越过 `now + 1_000`，这条「操作后新增」的记录就被算成
        // 「操作前历史」而归到来源账号 —— 表现为 A 多 400,000、B 少 400,000。改用追加时刻 + 1 小时，
        // 与机器速度无关（边界一定早于「追加那一刻」）。
        file.write_all(evidence_record(crate::modules::config::now_ms() + hour, 400_000).as_bytes())
            .expect("append post-copy record");
    }
    // 源会话被清理（用户在源账号里删掉它）：副本里那 210,000 只剩归属边界能救。
    std::fs::remove_file(projects.join(format!("{EVIDENCE_COPY_SRC}.jsonl")))
        .expect("delete copy source body");
    Connection::open(&db)
        .expect("open db to delete source row")
        .execute(
            "UPDATE conversations SET deleted_at = ?2 WHERE id = ?1",
            rusqlite::params![EVIDENCE_COPY_SRC, now],
        )
        .expect("mark copy source deleted");

    let after_copy = evidence_snapshot(home, "1-after-copy");
    let (a1, b1, t1) = evidence_numbers(&after_copy);

    // 反事实对照（= 本卡之前的行为）：把归属索引整体移走再读一次。
    let parked = index_path.with_extension("json.parked");
    std::fs::rename(&index_path, &parked).expect("park index");
    let copy_no_boundary = evidence_snapshot(home, "1b-after-copy-no-boundary");
    let (a1n, b1n, t1n) = evidence_numbers(&copy_no_boundary);
    // 统计轮次可能顺手新建一份只带 `backfilledAt` 的索引：先删掉再还原。
    let _ = std::fs::remove_file(&index_path);
    std::fs::rename(&parked, &index_path).expect("restore index");

    // 2) 切号迁移 + 一条「迁移之后目标账号自己新增」的记录（input 30,000）。
    migrate_sessions_in(
        &db,
        &backup_kind,
        EVIDENCE_A,
        EVIDENCE_B,
        &[EVIDENCE_MOVE_SRC.to_string()],
    )
    .expect("migrate must succeed");
    {
        use std::io::Write as _;
        let moved_body = projects.join(format!("{EVIDENCE_MOVE_SRC}.jsonl"));
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&moved_body)
            .expect("open migrated body");
        // 同上：必须在追加时刻之后取，否则慢机器上会被算成迁移前历史（CI 实测 A 多 30,000）。
        file.write_all(evidence_record(crate::modules::config::now_ms() + hour, 30_000).as_bytes())
            .expect("append post-migrate record");
    }
    let after_move = evidence_snapshot(home, "2-after-migrate");
    let (a2, b2, t2) = evidence_numbers(&after_move);

    std::fs::rename(&index_path, &parked).expect("park index again");
    let move_no_boundary = evidence_snapshot(home, "2b-after-migrate-no-boundary");
    let (a2n, b2n, t2n) = evidence_numbers(&move_no_boundary);
    let _ = std::fs::remove_file(&index_path);
    std::fs::rename(&parked, &index_path).expect("restore index");

    // 断言：数字必须与「边界把历史留在来源账号」的预期逐项吻合。
    // 复制：副本重放的 210,000 归 A（无边界则整体翻到 B）；B 只拿新增的 400,000。
    assert_eq!((a0, b0, t0), (285_000, 0, 285_000), "复制前");
    assert_eq!((a1, b1, t1), (285_000, 400_000, 685_000), "复制后（有边界）");
    assert_eq!((a1n, b1n, t1n), (75_000, 610_000, 685_000), "复制后（无边界）");
    // 迁移：迁移前的 75,000 归 A（无边界则整体翻到 B）；B 再拿新增的 30,000。
    assert_eq!((a2, b2, t2), (285_000, 430_000, 715_000), "迁移后（有边界）");
    assert_eq!((a2n, b2n, t2n), (0, 715_000, 715_000), "迁移后（无边界）");

    // 3) 前置修复的端到端验证：把 CLI 来源根整体移走（= 本机没有 `~/.codebuddy/projects`，
    //    正是这次实测发现 GC 会清掉边界的场景），再跑一轮统计。存活键本轮一条都没有，
    //    边界必须**原样留在索引文件里**。
    let projects_root = codebuddy.join("projects");
    let parked_projects = codebuddy.join("projects.parked");
    std::fs::rename(&projects_root, &parked_projects).expect("park cli root");
    let _ = evidence_snapshot(home, "3-cli-root-missing");
    let index_text =
        std::fs::read_to_string(&index_path).expect("index must still exist after the round");
    for key in [&new_id, &EVIDENCE_MOVE_SRC.to_string()] {
        assert!(
            index_text.contains(&format!("{}:{key}", crate::modules::usage_origin::NS_CODEBUDDY_LIB)),
            "来源根缺失的那一轮不得清掉边界条目（{key} 已丢失）"
        );
    }
    std::fs::rename(&parked_projects, &projects_root).expect("restore cli root");

    println!("sandbox home: {}", home.display());
    println!("codebuddy-cli input tokens（账号 A = {EVIDENCE_A}）");
    for (label, (a, b, total)) in [
        ("0 复制前", (a0, b0, t0)),
        ("1 复制后（有边界）", (a1, b1, t1)),
        ("1b 复制后（移走索引 = 无边界）", (a1n, b1n, t1n)),
        ("2 迁移后（有边界）", (a2, b2, t2)),
        ("2b 迁移后（移走索引 = 无边界）", (a2n, b2n, t2n)),
    ] {
        println!("  {label:<32} A={a:>9}  B={b:>9}  合计={total:>9}");
    }
}
