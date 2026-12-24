//! 新版会话库口径的「这条会话还在不在」（**四态**，只认正向证据）。
//!
//! 调用方是关联组的存活判定（[`crate::modules::session_groups::liveness`]）：管理页隐藏与
//! 批量清理删掉必须是同一集合，所以这里的每一态都必须能说清「能不能据此下结论」。
//!
//! 四态的口径与理由：
//!
//! - [`DbMemberLiveness::Alive`]：库里查得到该行，且 `user_id` 就是组内这个成员账号、
//!   未删除未归档。客户端自己就是按行显示会话的，行在了就等于会话还在——正文读不出来
//!   只影响同步，不改存活结论。
//! - [`DbMemberLiveness::Uncertain`]：行在库里且归属正确，但正文这一刻读不出来（IDE / CLI
//!   正在追加写该 JSONL，完整性校验失败即 `Unavailable`）。此时**必须**说「判不了」：
//!   升级后新建的会话根本不在旧 `history/` 索引里，把它交回索引判定必然落到 `Gone`，
//!   于是管理页隐藏整组、批量清理连带删掉成员与基线（2026-11-30 审计 F5，真实数据可复现）。
//! - [`DbMemberLiveness::Gone`]：新版会话库有**正向证据**表明这个成员名下已没有这条会话：
//!   行已删除 / 已归档、行已归属别的账号（迁移后归属变化），或新版库已接管该账号
//!   （该账号在 `conversations` 里有任意行）却查无此行。上层**不得**再回退旧目录树——
//!   旧树没有删除/归档状态且新版 IDE 不再维护，回退会把已删除/归档/迁移的幽灵会话判活。
//! - [`DbMemberLiveness::Absent`]：新版库没有结论（缺库 / 缺表 / 查询失败，或该账号在
//!   新版库里零行）。旧格式会话在新库里本来就没有行，交回旧索引判定才是对的。
//!
//! `Gone` 与 `Absent` 的区别是本次改造的核心：以前「查不到行」统一落到 `Absent` 回退旧树，
//! 导致新版 IDE 里已删除 / 已归档 / 查无记录的成员被旧索引救活，关联组永远显示为「有存活
//! 成员」、既不会隐藏也无法清理（2026-12-19 本机实测 8 个幽灵组全部命中）。

use std::path::Path;

use rusqlite::{params, OptionalExtension};

use crate::modules::session_link::ContentState;
use crate::modules::vscode_session::is_safe_uid;

use super::content;
use super::conversations;

/// 新库对「成员是否存活」的结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DbMemberLiveness {
    /// 库里查得到该行且归属该账号 → 会话确实还在。
    Alive,
    /// 行在且归属正确，但正文此刻无法确认（正在被客户端写入）→ 判不了，上层必须落 `Unknown`。
    Uncertain,
    /// 新库有正向证据表明该成员名下已无此会话（删除 / 归档 / 归属变化 / 库已接管却查无此行）
    /// → 成员失效，上层不得回退旧索引。
    Gone,
    /// 新库没有结论（缺库 / 缺表 / 查询失败，或该账号在新版库零行）→ 交回旧索引判定。
    Absent,
}

/// 生产入口：按真实 `~/.codebuddy` 判定。缺库 / 缺表 / 查询失败时按 [`DbMemberLiveness::Absent`]。
pub(crate) fn member_liveness(session_id: &str, uid: &str) -> DbMemberLiveness {
    let Some(db) = conversations::db_path() else {
        return DbMemberLiveness::Absent;
    };
    let projects = conversations::projects_root();
    member_liveness_in(&db, projects.as_deref(), session_id, uid)
}

/// [`member_liveness`] 的可测实现：显式传入会话库与正文根（用例用临时目录）。
///
/// `projects = None`（正文根不存在）只影响 `Alive` / `Uncertain` 的区分：行是存活证据，
/// 正文缺失按既有口径仍算 `Alive`。
pub(crate) fn member_liveness_in(
    db: &Path,
    projects: Option<&Path>,
    session_id: &str,
    uid: &str,
) -> DbMemberLiveness {
    if !conversations::is_safe_conversation_id(session_id) || !is_safe_uid(uid) || !db.is_file() {
        return DbMemberLiveness::Absent;
    }
    let Ok(conn) = conversations::open_read_only(db) else {
        return DbMemberLiveness::Absent;
    };
    let row = conn
        .query_row(
            "SELECT user_id, \
                    COALESCE(deleted_at, 0) != 0, \
                    COALESCE(archived_at, 0) != 0 \
             FROM conversations WHERE id = ?1",
            params![session_id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, i64>(1)? != 0,
                    row.get::<_, i64>(2)? != 0,
                ))
            },
        )
        .optional();
    match row {
        Ok(Some((owner, deleted, archived))) => {
            // 已删除 / 已归档 / 归属别的账号：新库正向证明该成员名下没有这条会话。
            if deleted || archived || owner.as_deref() != Some(uid) {
                return DbMemberLiveness::Gone;
            }
            let Some(projects) = projects else {
                return DbMemberLiveness::Alive;
            };
            match content::read_content_in(projects, session_id) {
                // 正文正在被追加写：内容无法确认 → 不能判「已消失」。
                ContentState::Unavailable(_) => DbMemberLiveness::Uncertain,
                // 行就是存活证据；正文缺失（`Missing`）只影响同步，不改存活结论。
                ContentState::Ready(_) | ContentState::Missing => DbMemberLiveness::Alive,
            }
        }
        // 查无此行：新版库已经接管该账号（哪怕只剩已删/归档行）→ 旧树幽灵不能救活。
        Ok(None) => {
            if conversations::account_has_rows_in(db, uid) {
                DbMemberLiveness::Gone
            } else {
                DbMemberLiveness::Absent
            }
        }
        // 缺表 / 查询失败：新库没有给出任何证据，交回旧索引（保守，不当成已消失）。
        Err(_) => DbMemberLiveness::Absent,
    }
}
