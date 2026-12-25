//! 会话列举：按 flavor/uid 枚举 IDE 会话（旧目录树 ∪ 新版会话库）。

use super::conversations;
use super::paths::*;
use super::*;

/// 列出某账号可复制的 IDE 会话（按工作区 hash 分桶）。
///
/// 新版 IDE（2026-11-27 起）把会话写进 `~/.codebuddy/codebuddy.db` 的 `conversations`
/// （按 `user_id` 归属），旧 `<数据根>/<uid>/CodeBuddyIDE/<uid>/history/` 不再更新。两处都要读：
/// 只读旧树的话，升级后新建的会话在「复制会话 / 关联会话」里完全不可见（用户看到空列表）。
///
/// 合并放在这个函数里而不是各调用方：`list_account_sessions`（新增关联会话弹窗按账号列）与
/// `list_current_ide_sessions`（当前登录账号）都走这里，任一处漏掉就会出现「列表能看到、
/// 弹窗里是空的」这种半修状态。
///
/// 未找到数据根时 `dataRoot` 为 `null`，调用方据此区分「未找到数据目录」与「该账号无会话」。
pub fn list_codebuddy_ide_sessions(uid: &str) -> Value {
    let mut value = match ide_data_root() {
        Some(root) => vscode_session::list_sessions_in_store(CODEBUDDY_IDE_STORE, &root, uid),
        None => empty_session_list(Some(uid), None),
    };
    if let Some(sessions) = value.get_mut("sessions").and_then(Value::as_array_mut) {
        drop_ghost_legacy_sessions_in(sessions, uid, conversations::db_path().as_deref());
    }
    merge_db_sessions(&mut value, uid);
    value
}

/// 只剔除旧目录树里「新库已有同 id 正向失效证据」的幽灵行。
///
/// 保守口径：查无此行（未迁移老会话）或库不可读时一律保留；只有新库明确有该 id 的已删 /
/// 已归档 / 归属别的账号记录时才剔除，避免误伤尚未完整迁移的旧会话。
pub(super) fn drop_ghost_legacy_sessions_in(
    sessions: &mut Vec<Value>,
    uid: &str,
    db: Option<&std::path::Path>,
) {
    sessions.retain(|row| {
        let Some(id) = row.get("id").and_then(Value::as_str) else {
            return true;
        };
        let state = db.map_or(conversations::SessionRowState::Unknown, |path| {
            conversations::session_row_state_in(path, uid, id)
        });
        state != conversations::SessionRowState::Gone
    });
}

/// 把新版会话库的行并入旧库列表载荷。
///
/// 行形状与旧库一致（外加 `"store": "db"`），前端原样回传给复制请求即可分流；按 `id` 去重，
/// 避免同一会话在两处都出现时列两遍；合并后按 `updatedAt` 重排，否则新库条目总在末尾。
fn merge_db_sessions(value: &mut Value, uid: &str) {
    let extra = conversations::list_sessions(uid);
    if extra.is_empty() {
        return;
    }
    let Some(sessions) = value.get_mut("sessions").and_then(Value::as_array_mut) else {
        return;
    };
    let existing: std::collections::HashSet<String> = sessions
        .iter()
        .filter_map(|row| row.get("id").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    sessions.extend(extra.into_iter().filter(|row| {
        row.get("id")
            .and_then(Value::as_str)
            .is_none_or(|id| !existing.contains(id))
    }));
    sessions.sort_by(|left, right| {
        let ts = |row: &Value| row.get("updatedAt").and_then(Value::as_i64).unwrap_or(0);
        ts(right).cmp(&ts(left))
    });
}

/// 列出**当前国内版 IDE 登录账号**可复制的会话（宿主列表入口）。
pub fn list_current_codebuddy_ide_sessions() -> Value {
    list_current_ide_sessions(IdeFlavor::Cn)
}

/// 列出**当前国际版 IDE 登录账号**可复制的会话（宿主列表入口）。
pub fn list_current_intl_ide_sessions() -> Value {
    list_current_ide_sessions(IdeFlavor::Intl)
}

/// 列出当前 IDE 登录账号可复制的会话。
///
/// 未登录 / uid 非法时 `sourceUid` 为 `null`；数据根不存在时 `dataRoot` 为 `null`。
/// 两个字段独立出现，前端据此区分「请先登录」与「未找到数据目录」。
pub(super) fn list_current_ide_sessions(flavor: IdeFlavor) -> Value {
    match flavor.active_uid() {
        Some(uid) => list_codebuddy_ide_sessions(&uid),
        None => empty_session_list(None, ide_data_root().as_deref()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn session(id: &str) -> Value {
        json!({ "id": id, "title": id })
    }

    #[test]
    fn legacy_ghost_sessions_are_dropped_but_unmigrated_ones_are_kept() {
        let root =
            std::env::temp_dir().join(format!("wb-ghost-list-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        let db = root.join("codebuddy.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversations (
                id TEXT PRIMARY KEY, user_id TEXT, title TEXT, workspace_key TEXT,
                created_at INTEGER, last_message_at INTEGER, deleted_at INTEGER, archived_at INTEGER);
             INSERT INTO conversations VALUES ('ghost-deleted', 'u1', '', 'w', 1, 1, 100, NULL);
             INSERT INTO conversations VALUES ('ghost-archived', 'u1', '', 'w', 1, 1, NULL, 100);
             INSERT INTO conversations VALUES ('ghost-moved', 'u2', '', 'w', 1, 1, NULL, NULL);
             INSERT INTO conversations VALUES ('live-row', 'u1', '', 'w', 1, 1, NULL, NULL);",
        )
        .unwrap();
        let mut sessions = vec![
            session("ghost-deleted"),
            session("ghost-archived"),
            session("ghost-moved"),
            session("unmigrated-old"),
            session("live-row"),
        ];
        drop_ghost_legacy_sessions_in(&mut sessions, "u1", Some(&db));
        let ids: Vec<&str> = sessions.iter().filter_map(|s| s["id"].as_str()).collect();
        assert_eq!(ids, vec!["unmigrated-old", "live-row"]);

        // 库缺失/不可读时不剔除任何旧会话（保守）。
        let mut untouched = vec![session("ghost-deleted"), session("unmigrated-old")];
        drop_ghost_legacy_sessions_in(&mut untouched, "u1", None);
        assert_eq!(untouched.len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }
}
