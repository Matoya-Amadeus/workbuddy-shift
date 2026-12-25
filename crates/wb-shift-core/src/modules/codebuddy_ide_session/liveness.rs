//! 新版会话库口径的「这条会话还在不在」（**四态**，只认正向证据）。
//!
//! 保守口径（#142）：**只有新库存在同 session id 的行且该行已删除 / 已归档 / 归属别的账号时**
//! 才判 `Gone`；查无此行一律 `Absent`（交回旧索引，保护尚未迁移的老用户旧会话）；库缺失 /
//! 缺表 / 查询失败同样 `Absent`；行在且归属正确但正文读不出 → `Uncertain`。

use std::path::Path;

use crate::modules::session_link::ContentState;

use super::content;
use super::conversations::{self, SessionRowState};

/// 新库对「成员是否存活」的结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DbMemberLiveness {
    /// 库里查得到该行且归属该账号 → 会话确实还在。
    Alive,
    /// 行在且归属正确，但正文此刻无法确认（正在被客户端写入）→ 判不了，上层必须落 `Unknown`。
    Uncertain,
    /// 新库有正向失效证据（已删除 / 已归档 / 归属别的账号）→ 成员失效，上层不得回退旧索引。
    Gone,
    /// 新库没有结论（缺库/缺表/查询失败，或该账号在新库查无此行）→ 交回旧索引判定。
    Absent,
}

/// 生产入口：按真实 `~/.codebuddy` 判定。缺库/缺正文目录时按 [`DbMemberLiveness::Absent`]。
pub(crate) fn member_liveness(session_id: &str, uid: &str) -> DbMemberLiveness {
    let Some(db) = conversations::db_path() else {
        return DbMemberLiveness::Absent;
    };
    let projects = conversations::projects_root();
    member_liveness_in(&db, projects.as_deref(), session_id, uid)
}

/// [`member_liveness`] 的可测实现：显式传入会话库、正文根（可选）与成员 uid。
pub(crate) fn member_liveness_in(
    db: &Path,
    projects: Option<&Path>,
    session_id: &str,
    uid: &str,
) -> DbMemberLiveness {
    match conversations::session_row_state_in(db, uid, session_id) {
        SessionRowState::Gone => return DbMemberLiveness::Gone,
        SessionRowState::Unknown => return DbMemberLiveness::Absent,
        SessionRowState::Active => {}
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
