//! 会话列举：按 flavor/uid 枚举 IDE 会话（新版会话库优先，旧目录树仅兜底）。

use super::conversations;
use super::paths::*;
use super::*;

/// 列出某账号可复制的 IDE 会话（按工作区 hash 分桶）。
///
/// 新版 IDE（2026-11-27 起）把会话写进 `~/.codebuddy/codebuddy.db` 的 `conversations`
/// （按 `user_id` 归属，删除/归档是 `deleted_at` / `archived_at` 软删），旧
/// `<数据根>/<uid>/CodeBuddyIDE/<uid>/history/` 不再更新。
///
/// **新版库对某账号已有任意记录时（哪怕只剩已删/归档行），以新版库为唯一真源，不再合并
/// 旧目录树**：旧树没有删除/归档状态且新版 IDE 不再维护，合并会把 IDE 里已删除、已归档或
/// 升级后根本不存在的旧会话重新列出来。只有新版库不可用或该账号在新版库里完全没有记录时，
/// 才回退旧树，兼容尚未升级新版 IDE 的机器。
///
/// 策略放在这个函数里而不是各调用方：`list_account_sessions`（新增关联会话弹窗按账号列）与
/// `list_current_ide_sessions`（当前登录账号）都走这里，任一处漏掉就会出现「列表能看到、
/// 弹窗里是空的」这种半修状态。
///
/// 未找到数据根时 `dataRoot` 为 `null`，调用方据此区分「未找到数据目录」与「该账号无会话」。
pub fn list_codebuddy_ide_sessions(uid: &str) -> Value {
    let legacy = match ide_data_root() {
        Some(root) => vscode_session::list_sessions_in_store(CODEBUDDY_IDE_STORE, &root, uid),
        None => empty_session_list(Some(uid), None),
    };
    let db_has_account = conversations::account_has_rows(uid);
    let db_sessions = if db_has_account {
        conversations::list_sessions(uid)
    } else {
        Vec::new()
    };
    merge_db_sessions(legacy, db_has_account, db_sessions)
}

/// 按「新版库优先」决定最终列表载荷。
///
/// - 新版库对该账号有任意行：`sessions` 只保留新版库返回的未删除/未归档行（`db_sessions` 为空
///   时结果就是空列表，旧树幽灵不会回流）；`sourceUid` / `dataRoot` 沿用旧载荷形状。
/// - 新版库不可用或该账号零行：原样返回旧目录树载荷。
pub(super) fn merge_db_sessions(
    legacy: Value,
    db_has_account: bool,
    mut db_sessions: Vec<Value>,
) -> Value {
    if !db_has_account {
        return legacy;
    }
    db_sessions.sort_by(|left, right| {
        let ts = |row: &Value| row.get("updatedAt").and_then(Value::as_i64).unwrap_or(0);
        ts(right).cmp(&ts(left))
    });
    let mut payload = legacy;
    payload["sessions"] = Value::Array(db_sessions);
    payload["skipped"] = json!(0);
    payload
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
