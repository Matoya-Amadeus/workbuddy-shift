// 新版会话库的存活判定（四态）：只认正向证据，「读不到」不等于「已消失」，
// 但删除 / 归档 / 归属变化 / 新版库已接管却查无此行都是正向失效证据。
//
// 复现的是审计 F5 的现场：会话行在库里，但正文正被 CLI 追加写（末行半截 → 完整性校验
// 失败 → `Unavailable`）。旧实现只放行 `Ready`，于是这一态被交回旧索引，纯新库会话在旧索引
// 里必然缺席 → 判成 `Gone` → 管理页隐藏整组、批量清理连成员与基线一起删掉。

use crate::modules::codebuddy_ide_session::liveness::{member_liveness_in, DbMemberLiveness};

const LIVE_ID: &str = "e94de824-372c-4a60-a1aa-b67a59e36f2e";
const DELETED_ID: &str = "d94de824-372c-4a60-a1aa-b67a59e36f2e";
const ARCHIVED_ID: &str = "a94de824-372c-4a60-a1aa-b67a59e36f2e";
const LIVE_UID: &str = "a6efe09f-9093-4606-90c2-c69a4dc696e9";
const OTHER_UID: &str = "536d52a9-394e-4e32-9213-d39a58da4d64";

/// 一条完整正文（两行，`sessionId` 贯穿）。
fn liveness_body(session_id: &str) -> String {
    format!(
        "{{\"type\":\"message\",\"role\":\"user\",\"content\":[],\"sessionId\":\"{session_id}\",\"timestamp\":1000}}\n\
         {{\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"sessionId\":\"{session_id}\",\"timestamp\":2000,\"status\":\"completed\"}}\n"
    )
}

/// 造一份含活/已删/已归档三行的库 + 正文根（正文由调用方按场景写）。
fn seed_liveness(root: &Path) -> (PathBuf, PathBuf) {
    let db = root.join("codebuddy.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(&format!(
        "CREATE TABLE conversations (
            id TEXT PRIMARY KEY, user_id TEXT, title TEXT, workspace_key TEXT,
            created_at INTEGER, last_message_at INTEGER, deleted_at INTEGER, archived_at INTEGER);
         INSERT INTO conversations VALUES ('{LIVE_ID}', '{LIVE_UID}', '会话', 'uri-v1:file:///F%3A/p', 1000, 2000, NULL, NULL);
         INSERT INTO conversations VALUES ('{DELETED_ID}', '{LIVE_UID}', '已删', 'uri-v1:file:///F%3A/p', 1000, 2000, 1, NULL);
         INSERT INTO conversations VALUES ('{ARCHIVED_ID}', '{LIVE_UID}', '归档', 'uri-v1:file:///F%3A/p', 1000, 2000, NULL, 1);"
    ))
    .unwrap();
    let projects = root.join("projects").join("f-p");
    std::fs::create_dir_all(&projects).unwrap();
    (db, projects)
}

/// 行在库里 + 正文可读 + 归属正确 → `Alive`。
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
    assert_eq!(
        member_liveness_in(&db, None, LIVE_ID, LIVE_UID),
        DbMemberLiveness::Alive,
        "正文根缺失不应把活行降级成失效"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 已删除 / 已归档 / 归属别的账号 → `Gone`：新库有正向证据，禁止回退旧索引。
#[test]
fn deleted_archived_or_other_owner_row_is_gone() {
    let root = content_temp_root("liveness-gone");
    let (db, _projects) = seed_liveness(&root);
    let projects_path = root.join("projects");
    let projects = Some(projects_path.as_path());

    assert_eq!(
        member_liveness_in(&db, projects, DELETED_ID, LIVE_UID),
        DbMemberLiveness::Gone,
        "已删除的会话对原账号是失效成员"
    );
    assert_eq!(
        member_liveness_in(&db, projects, ARCHIVED_ID, LIVE_UID),
        DbMemberLiveness::Gone,
        "已归档的会话对原账号是失效成员"
    );
    assert_eq!(
        member_liveness_in(&db, projects, LIVE_ID, OTHER_UID),
        DbMemberLiveness::Gone,
        "行归属别的账号（迁移后）对组内原成员是失效成员"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 查无此行：新版库已接管该账号 → `Gone`；该账号在新版库零行 → `Absent`（回退旧索引）；
/// 库不存在 / id 非法 / uid 非法 → `Absent`。
#[test]
fn missing_row_is_gone_only_when_the_account_is_managed_by_the_new_store() {
    let root = content_temp_root("liveness-absent");
    let (db, projects) = seed_liveness(&root);
    std::fs::write(projects.join("other.jsonl"), liveness_body("other")).unwrap();
    let projects_root = root.join("projects");

    assert_eq!(
        member_liveness_in(&db, Some(&projects_root), "not-in-db", LIVE_UID),
        DbMemberLiveness::Gone,
        "新版库已接管该账号，查无此行就是旧树幽灵，不得回退旧索引"
    );
    assert_eq!(
        member_liveness_in(&db, Some(&projects_root), "not-in-db", OTHER_UID),
        DbMemberLiveness::Absent,
        "新版库对该账号零行：没有证据，交回旧索引"
    );
    assert_eq!(
        member_liveness_in(&root.join("missing.db"), Some(&projects_root), LIVE_ID, LIVE_UID),
        DbMemberLiveness::Absent
    );
    assert_eq!(
        member_liveness_in(&db, Some(&projects_root), "../bad", LIVE_UID),
        DbMemberLiveness::Absent
    );
    assert_eq!(
        member_liveness_in(&db, Some(&projects_root), LIVE_ID, "../bad"),
        DbMemberLiveness::Absent
    );
    let _ = std::fs::remove_dir_all(&root);
}
