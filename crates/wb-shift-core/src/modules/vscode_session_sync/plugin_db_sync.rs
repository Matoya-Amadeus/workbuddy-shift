//! 阶段③：VS Code 插件 5.x 会话库（按账号 `Data/<uid>/VSCode/codebuddy.db` + 共用 JSONL）
//! 的增量同步执行。
//!
//! 判定层与旧目录树共用 [`crate::modules::session_link`]；这里只负责正文写入（复用
//! `codebuddy_ide_session` 的 JSONL 追加/覆盖原语，正文根同为 `~/.codebuddy/projects`）
//! 以及目标账号自己 DB 的 `last_message_at` / `revision` 推进（#158 作者口径：
//! 「DB 归属与行查询按账号各自路径」）。

use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};

use super::SyncItemPlan;
use crate::modules::codebuddy_ide_session;
use crate::modules::config::now_ms;
use crate::modules::rewrite::{rewrite_ids_in_line, rewrite_ids_in_text};
use crate::modules::session::SessionPaths;
use crate::modules::session_link::{ContentSnapshot, LinkMember, SyncMode};
use crate::modules::vscode_session::plugin_db::db_path_in;
use crate::modules::vscode_session::plugin_db_gate::verify_target_db_owner;
use crate::modules::vscode_session::VSCODE_STORE;

/// 覆盖同步要写入的正文：来源正文里的会话 id 逐行精确改写成目标 id。
pub(super) fn overwrite_body_text(source_text: &str, source_id: &str, target_id: &str) -> String {
    rewrite_ids_in_text(source_text, source_id, target_id).into_owned()
}

/// 快进要追加的记录：来源「目标已有序前缀」之后的行，`sessionId` 换成目标 id。
pub(super) fn tail_after_prefix(
    source: &ContentSnapshot,
    target: &ContentSnapshot,
    source_member: &LinkMember,
    target_member: &LinkMember,
) -> Option<Vec<String>> {
    let target_count = target.normalized.record_count;
    let source_lines = lines_of(&source.text);
    if source_lines.len() != source.normalized.record_count || target_count > source_lines.len() {
        return None;
    }
    Some(
        source_lines
            .into_iter()
            .skip(target_count)
            .map(|line| {
                rewrite_ids_in_line(line, &source_member.session_id, &target_member.session_id)
            })
            .collect(),
    )
}

fn lines_of(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines
        .into_iter()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

/// 推进目标账号自己插件库里的会话时间与 revision（原子事务）。
fn touch_plugin_conversation(
    db: &std::path::Path,
    target_uid: &str,
    session_id: &str,
    updated_at: i64,
) -> Result<(), String> {
    let mut conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|error| format!("打开目标账号插件会话库失败：{error}"))?;
    conn.busy_timeout(std::time::Duration::from_secs(2))
        .map_err(|error| format!("设置目标会话库超时失败：{error}"))?;
    let tx = conn
        .transaction()
        .map_err(|error| format!("开启目标会话库事务失败：{error}"))?;
    let head: i64 = tx
        .query_row(
            "SELECT head_revision FROM catalog_metadata WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .map_err(|error| format!("读取目标库 catalog_metadata 失败：{error}"))?;
    let revision = head + 1;
    tx.execute(
        "UPDATE catalog_metadata SET head_revision = ?1 WHERE singleton = 1",
        params![revision],
    )
    .map_err(|error| format!("推进目标库 head_revision 失败：{error}"))?;
    let changed = tx
        .execute(
            "UPDATE conversations SET last_message_at = ?1, revision = ?2 \
             WHERE id = ?3 AND user_id = ?4",
            params![updated_at, revision, session_id, target_uid],
        )
        .map_err(|error| format!("更新目标会话时间失败：{error}"))?;
    if changed == 0 {
        return Err("目标会话在插件 5.x 会话库中不存在，已停止同步".to_string());
    }
    tx.commit()
        .map_err(|error| format!("提交目标会话库事务失败：{error}"))?;
    Ok(())
}

/// 执行一条插件 5.x JSONL 关联会话的同步写入。
pub(super) fn execute_plugin_db_sync(
    paths: &SessionPaths,
    plan: &SyncItemPlan,
) -> Result<Value, String> {
    let root = plan
        .plugin_db_root
        .as_deref()
        .ok_or_else(|| "缺少插件 5.x 数据根，无法同步".to_string())?;
    let Some(db) = db_path_in(VSCODE_STORE, root, &plan.target_uid) else {
        return Err("目标账号插件 5.x 会话库不存在，已停止同步".to_string());
    };
    verify_target_db_owner(&db, &plan.target_uid)?;
    let target_id = &plan.target_conversation_id;
    let written = match plan.mode {
        SyncMode::FastForward => {
            let appended = tail_after_prefix(
                &plan.source_content,
                &plan.target_content,
                &plan.source_member,
                &plan.target_member,
            )
            .ok_or_else(|| "目标内容与来源内容不匹配，已停止同步".to_string())?;
            codebuddy_ide_session::append_body(target_id, &appended)?
        }
        SyncMode::Overwrite | SyncMode::UnifyOverwrite => {
            let text = overwrite_body_text(
                &plan.source_content.text,
                &plan.source_conversation_id,
                target_id,
            );
            codebuddy_ide_session::replace_body(paths, target_id, &text)?
        }
        SyncMode::StatusOnly => {
            return Err("当前客户端不支持仅同步归档，已拒绝".to_string());
        }
    };
    touch_plugin_conversation(&db, &plan.target_uid, target_id, now_ms())?;
    let source_count = plan.source_content.normalized.record_count;
    Ok(json!({
        "groupId": plan.group_id,
        "status": "synced",
        "mode": plan.mode.as_str(),
        "verdict": plan.verdict.as_str(),
        "recordCount": {
            "source": source_count,
            "targetBefore": plan.target_content.normalized.record_count,
            "target": source_count,
        },
        "written": written,
        "message": "已同步插件 5.x 会话正文到目标账号",
    }))
}
