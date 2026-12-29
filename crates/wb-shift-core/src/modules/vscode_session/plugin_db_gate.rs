//! 阶段④：插件 5.x 会话库写入门禁（按目标 DB 所属账号归属判定）。

use std::path::Path;

use super::paths::is_safe_uid;
use super::plugin_db::{has_table, open_read_only};

/// 阶段④ 写入门禁：目标账号插件 5.x 会话库必须**归属目标账号本人**才允许写入。
///
/// 判据全部来自目标库自身（#158「写入门禁按目标 DB 所属的当前登录账号判断」）：
/// - 三张必需表存在（`conversations` / `conversation_runtime_sources` / `catalog_metadata`）；
/// - `conversations` 与 `conversation_runtime_sources` 内不得存在 `user_id <> target_uid` 的行
///   （库被别的账号占用 / 路径配错 / 残留时一律拒绝，绝不把副本写进别人账号的库）；
/// - `catalog_metadata` 有 `singleton = 1` 行（否则 revision 无法分配）。
pub(crate) fn verify_target_db_owner(db: &Path, target_uid: &str) -> Result<(), String> {
    if !is_safe_uid(target_uid) {
        return Err("目标账号 uid 非法，已拒绝写入".to_string());
    }
    let Some(conn) = open_read_only(db) else {
        return Err("目标账号插件 5.x 会话库不存在或无法打开，已拒绝写入".to_string());
    };
    for table in [
        "conversations",
        "conversation_runtime_sources",
        "catalog_metadata",
    ] {
        if !has_table(&conn, table) {
            return Err(format!(
                "目标账号插件 5.x 会话库缺少 {table} 表，已拒绝写入"
            ));
        }
    }
    let count_where = |sql: &str| -> Result<i64, String> {
        conn.query_row(sql, [target_uid], |row| row.get(0))
            .map_err(|error| format!("校验目标会话库归属失败：{error}"))
    };
    let foreign_convs = count_where("SELECT COUNT(*) FROM conversations WHERE user_id <> ?1")?;
    let foreign_sources =
        count_where("SELECT COUNT(*) FROM conversation_runtime_sources WHERE user_id <> ?1")?;
    if foreign_convs > 0 || foreign_sources > 0 {
        return Err(format!(
            "目标会话库归属与目标账号不一致（发现其他账号会话 {foreign_convs} 条 / 来源登记 {foreign_sources} 条），已拒绝写入"
        ));
    }
    let meta: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM catalog_metadata WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .map_err(|error| format!("读取目标会话库 catalog_metadata 失败：{error}"))?;
    if meta == 0 {
        return Err("目标会话库 catalog_metadata 缺少 singleton 行，已拒绝写入".to_string());
    }
    Ok(())
}
