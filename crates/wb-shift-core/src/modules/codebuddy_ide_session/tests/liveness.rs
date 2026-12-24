// 新版会话库的存活判定（四态，保守口径）：只认行级正向证据，「读不到」不等于「已消失」。
//
// 复现的是审计 F5 的现场：会话行在库里，但正文正被 CLI 追加写（末行半截 → 完整性校验
// 失败 → `Unavailable`）。旧实现只放行 `Ready`，于是这一态被交回旧索引，纯新库会话在旧索引
// 里必然缺席 → 判成 `Gone` → 管理页隐藏整组、批量清理连成员与基线一起删掉。

use crate::modules::codebuddy_ide_session::liveness::{member_liveness_in, DbMemberLiveness};

const LIVE_ID: &str = "e94de824-372c-4a60-a1aa-b67a59e36f2e";
const LIVE_UID: &str = "a6efe09f-9093-4606-90c2-c69a4dc696e9";

/// 一条完整正文（两行，`sessionId` 贯穿）。
fn liveness_body(session_id: &str) -> String {
    format!(
        "{{\"type\":\"message\",\"role\":\"user\",\"content\":[],\"sessionId\":\"{session_id}\",\"timestamp\":1000}}\n\
         {{\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"sessionId\":\"{session_id}\",\"timestamp\":2000,\"status\":\"completed\"}}\n"
    )
}

/// 造一份只含一行会话的库 + 正文根（正文由调用方按场景写）。
fn seed_liveness(root: &Path) -> (PathBuf, PathBuf) {
    let db = root.join("codebuddy.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(&format!(
        "CREATE TABLE conversations (
            id TEXT PRIMARY KEY, user_id TEXT, title TEXT, workspace_key TEXT,
            created_at INTEGER, last_message_at INTEGER, deleted_at INTEGER, archived_at INTEGER);
         INSERT INTO conversations VALUES ('{LIVE_ID}', '{LIVE_UID}', '会话', 'uri-v1:file:///F%3A/p', 1000, 2000, NULL, NULL);"
    ))
    .unwrap();
    let projects = root.join("projects").join("f-p");
    std::fs::create_dir_all(&projects).unwrap();
    (db, projects)
}

/// 行在库里 + 正文可读 → `Alive`。
#[test]
fn row_with_readable_body_is_alive() {
    let root = content_temp_root("liveness-ready");
    let (db, projects) = seed_liveness(&root);
    std::fs::write(projects.join(format!("{LIVE_ID}.jsonl")), liveness_body(LIVE_ID)).unwrap();

    assert_eq!(
        member_liveness_in(&db, Some(&root.join("projects")), LIVE_ID, LIVE_UID),
        DbMemberLiveness::Alive
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 行在库里、正文正被追加写（末行半截）→ `Uncertain`，**不得**当成 `Absent`（那是 `Gone` 的入口）。
#[test]
fn row_with_a_half_written_body_is_uncertain_not_gone() {
    let root = content_temp_root("liveness-half-written");
    let (db, projects) = seed_liveness(&root);
    // CLI 追加写的瞬时现场：最后一行还没写完（不是合法 JSON）→ 完整性校验失败。
    let half = format!(
        "{}{{\"type\":\"message\",\"role\":\"user\",\"content\":[],\"sess",
        liveness_body(LIVE_ID)
    );
    std::fs::write(projects.join(format!("{LIVE_ID}.jsonl")), half).unwrap();

    assert_eq!(
        member_liveness_in(&db, Some(&root.join("projects")), LIVE_ID, LIVE_UID),
        DbMemberLiveness::Uncertain,
        "正文读不出来时必须说「判不了」，不能当成已消失或没有证据"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 正文整体缺失但行还在 → 仍是 `Alive`（行就是存活证据，缺正文只影响同步）。
#[test]
fn row_without_a_body_still_counts_as_alive() {
    let root = content_temp_root("liveness-no-body");
    let (db, _projects) = seed_liveness(&root);
    assert_eq!(
        member_liveness_in(&db, Some(&root.join("projects")), LIVE_ID, LIVE_UID),
        DbMemberLiveness::Alive
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 库里没有该行 / 库不存在 / id 非法 → `Absent`（交回旧索引判定，不是「已消失」）。
#[test]
fn missing_row_or_store_is_absent() {
    let root = content_temp_root("liveness-absent");
    let (db, projects) = seed_liveness(&root);
    std::fs::write(projects.join("other.jsonl"), liveness_body("other")).unwrap();

    assert_eq!(
        member_liveness_in(&db, Some(&root.join("projects")), "not-in-db", LIVE_UID),
        DbMemberLiveness::Absent
    );
    assert_eq!(
        member_liveness_in(&root.join("missing.db"), Some(&root.join("projects")), LIVE_ID, LIVE_UID),
        DbMemberLiveness::Absent
    );
    assert_eq!(
        member_liveness_in(&db, Some(&root.join("projects")), "../bad", LIVE_UID),
        DbMemberLiveness::Absent
    );
    let _ = std::fs::remove_dir_all(&root);
}


/// 已删除 / 已归档 / 归属别的账号 → Gone（正向失效证据）。
#[test]
fn deleted_archived_or_other_owner_row_is_gone() {
    let root = content_temp_root("liveness-gone");
    let db = root.join("codebuddy.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(&format!(
        "CREATE TABLE conversations (
            id TEXT PRIMARY KEY, user_id TEXT, title TEXT, workspace_key TEXT,
            created_at INTEGER, last_message_at INTEGER, deleted_at INTEGER, archived_at INTEGER);
         INSERT INTO conversations VALUES ('deleted-1', '{LIVE_UID}', 'deleted', 'w', 1, 1, 1, NULL);
         INSERT INTO conversations VALUES ('archived-1', '{LIVE_UID}', 'archived', 'w', 1, 1, NULL, 1);
         INSERT INTO conversations VALUES ('{LIVE_ID}', 'other-uid', 'moved', 'w', 1, 1, NULL, NULL);"
    ))
    .unwrap();
    let projects = root.join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    assert_eq!(
        member_liveness_in(&db, Some(&projects), "deleted-1", LIVE_UID),
        DbMemberLiveness::Gone
    );
    assert_eq!(
        member_liveness_in(&db, Some(&projects), "archived-1", LIVE_UID),
        DbMemberLiveness::Gone
    );
    assert_eq!(
        member_liveness_in(&db, Some(&projects), LIVE_ID, LIVE_UID),
        DbMemberLiveness::Gone,
        "行归属别的账号对原账号是正向失效"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 查无此行仍是 Absent（保守口径：不得因为账号在库里有别的行就判 Gone，保护未迁移旧会话）。
#[test]
fn missing_row_stays_absent_even_when_account_has_other_rows() {
    let root = content_temp_root("liveness-missing-protect");
    let (db, projects) = seed_liveness(&root);
    assert_eq!(
        member_liveness_in(&db, Some(&projects), "legacy-only-session", LIVE_UID),
        DbMemberLiveness::Absent
    );
    let _ = std::fs::remove_dir_all(&root);
}
