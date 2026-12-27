//! 新版 CodeBuddy 会话库的**内容级**读写：定位正文、真复制（生成新 id）、增量追加。
//!
//! 与 [`super::conversations`] 的分工：那边的迁移只改 `user_id`（切号复制即「搬走」，源账号
//! 不再显示）；这里的复制会**生成一条新会话**（新 id + 新正文 + 新行），源账号保留原会话
//! ——「关联会话」需要两侧各持一份才能谈增量同步，只改归属会让源侧直接消失。
//!
//! 正文形态与 WorkBuddy 的 JSONL 一致（每行一条记录、`sessionId` 贯穿各行），因此内容身份、
//! 末条 `incomplete` 归一与写后自检全部复用 [`crate::modules::session_link`]，不另立摘要口径。
//!
//! 写入前提：IDE 与 CLI 都可能持有该库。调用方负责运行态门禁（IDE 已退出）；CLI 由 SQLite
//! 的忙等超时兜底，超时后返回可读原因，不做重试风暴。

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::modules::config::now_ms;
use crate::modules::rewrite::rewrite_ids_in_text;
use crate::modules::session_backup;
use crate::modules::session_link::{self, ContentSnapshot, ContentState};
use crate::modules::vscode_session::is_safe_uid;

use super::backup;
use super::conversations::{self, is_safe_conversation_id};

/// 来源会话是否仍在库中（且未被删除 / 归档）。
///
/// 复制前只做存在性检查：整行字段由 [`insert_row`] 按表的实际列搬运，不需要在此逐一取值。
fn source_row_exists(conn: &Connection, session_id: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM conversations \
         WHERE id = ?1 AND deleted_at IS NULL AND archived_at IS NULL",
        params![session_id],
        |_| Ok(()),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

/// 按 id 定位正文文件（`projects/<工作区>/<id>.jsonl` 或 `projects/<id>.jsonl`）。
fn body_path_of(session_id: &str) -> Option<PathBuf> {
    let root = conversations::projects_root()?;
    body_path_in(&root, session_id)
}

/// [`body_path_of`] 的可测实现：显式传入正文根。
fn body_path_in(projects: &Path, session_id: &str) -> Option<PathBuf> {
    if !is_safe_conversation_id(session_id) {
        return None;
    }
    conversations::body_index(projects).remove(session_id)
}

/// 读正文快照（与 WorkBuddy 同一份完整性校验：读取期间被改动即判不可验证）。
pub(crate) fn read_content(session_id: &str) -> ContentState {
    match body_path_of(session_id) {
        Some(path) => session_link::read_content_snapshot(&path, session_id),
        None => ContentState::Missing,
    }
}

/// [`read_content`] 的可测实现：显式传入正文根。
pub(crate) fn read_content_in(projects: &Path, session_id: &str) -> ContentState {
    match body_path_in(projects, session_id) {
        Some(path) => session_link::read_content_snapshot(&path, session_id),
        None => ContentState::Missing,
    }
}

/// 真复制的写入结果。
#[derive(Debug)]
pub(crate) struct CopiedConversation {
    pub(crate) new_id: String,
}

/// 把一条会话**复制**成新的会话 id：新正文文件 + 新会话行，源会话保持不动。
///
/// 顺序固定为「算文本 → 落盘 → 写后自检 → 插行」：插行失败即删掉刚写的正文，避免留下
/// 无人引用的孤儿文件；自检不通过也不插行，绝不让库里出现「有行没正文」的条目。
///
/// 新 id 沿用来源 id 的形态（32 位 hex ↔ 32 位 hex、UUID ↔ UUID）：库里两种形态并存
/// （13 条 32 位 + 31 条 UUID，实测），客户端对两种都认，但「同一条会话的副本突然换了形态」
/// 是没必要的差异面。改写本身**不依赖**形态：重写「值恰好等于来源 id」的字段、外加
/// `_meta` 子树内的子串（[`rewrite_ids_in_line`]），不是整串文本替换。
///
/// 只有一个入口（[`super::copy::copy_db_sessions_in`]）：会话库与正文根都由它解析后传入，
/// 用例因此可以完全走临时目录，不必读写真实 `~/.codebuddy`。
pub(crate) fn copy_conversation_in(
    db_path: &Path,
    projects: &Path,
    source_id: &str,
    target_uid: &str,
    new_id: &str,
    normalize_reason: &str,
) -> Result<CopiedConversation, String> {
    if !is_safe_conversation_id(source_id) || !is_safe_conversation_id(new_id) {
        return Err("会话 id 非法，未复制".to_string());
    }
    if !is_safe_uid(target_uid) {
        return Err("目标账号 uid 非法，拒绝写入".to_string());
    }
    let snapshot = match read_content_in(projects, source_id) {
        ContentState::Ready(snapshot) => snapshot,
        ContentState::Missing => return Err("来源会话正文缺失，未复制".to_string()),
        ContentState::Unavailable(reason) => {
            return Err(format!("来源会话正文无法确认（{reason}），未复制"))
        }
    };
    let Some(source_body) = body_path_in(projects, source_id) else {
        return Err("来源会话正文已不在会话目录中，未复制".to_string());
    };
    let conn =
        Connection::open(db_path).map_err(|error| format!("打开 CodeBuddy 会话库失败：{error}"))?;
    conn.busy_timeout(conversations::BUSY_TIMEOUT)
        .map_err(|error| format!("设置会话库忙等超时失败：{error}"))?;
    if !source_row_exists(&conn, source_id) {
        return Err("来源会话已不在会话库中，未复制".to_string());
    }

    let target_body = source_body
        .parent()
        .map(|parent| parent.join(format!("{new_id}.jsonl")))
        .ok_or_else(|| "无法确定副本正文路径，未复制".to_string())?;
    if target_body.exists() {
        return Err("目标会话 id 已存在同名正文，已停止复制".to_string());
    }

    let text = copied_body_text(&snapshot, source_id, new_id, normalize_reason);
    let normalized = session_link::normalize_jsonl(&text, new_id)
        .map_err(|reason| format!("复制后的内容无法校验（{reason}），未复制"))?;
    if let Some(parent) = target_body.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("副本目录创建失败：{error}"))?;
    }
    session_backup::durable_write_str(&target_body, &text)
        .map_err(|error| format!("副本正文保存失败：{error}"))?;
    match session_link::read_content_snapshot(&target_body, new_id) {
        ContentState::Ready(read_back)
            if read_back.normalized.total_digest == normalized.total_digest => {}
        ContentState::Ready(_) => {
            let _ = std::fs::remove_file(&target_body);
            return Err("副本正文写入后校验不一致，未按成功处理".to_string());
        }
        ContentState::Missing => {
            let _ = std::fs::remove_file(&target_body);
            return Err("副本正文写入后不存在，未按成功处理".to_string());
        }
        ContentState::Unavailable(reason) => {
            let _ = std::fs::remove_file(&target_body);
            return Err(format!("副本正文写入后无法确认：{reason}"));
        }
    }

    if let Err(error) = insert_row(&conn, source_id, new_id, target_uid) {
        // 行没插进去，正文就是孤儿：删掉它，重试时不会撞上「已存在同名正文」。
        let _ = std::fs::remove_file(&target_body);
        return Err(error);
    }
    Ok(CopiedConversation {
        new_id: new_id.to_string(),
    })
}

/// 副本正文：来源正文里的会话 id 逐行改写（整值相等 + `_meta` 子树内的子串，见
/// [`crate::modules::rewrite`]）成新 id，再把「已经结束却停在 incomplete」的末条归一。
///
/// 归一必须发生在**写盘之前**（写完再改会让行摘要与 `total_digest` 变化，写后自检必然失败）；
/// 归一后的文本同时作为摘要基准，后续同步才不会误判漂移。
fn copied_body_text(
    snapshot: &ContentSnapshot,
    source_id: &str,
    new_id: &str,
    normalize_reason: &str,
) -> String {
    let text = rewrite_ids_in_text(&snapshot.text, source_id, new_id).into_owned();
    match session_link::normalize_last_incomplete(
        text.as_str(),
        &normalize_stamp(),
        normalize_reason,
    ) {
        Some(normalized) => normalized,
        None => text,
    }
}

/// 留痕时间戳：与 WorkBuddy 侧同一格式（本地时间 `%Y%m%d-%H%M%S`）。
fn normalize_stamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

/// 插一条新会话行：**按表的实际列**从来源行整行复制，只改写身份与归属相关的列。
///
/// 为什么不是手写列清单：客户端按 `workspace_key` / `status` / `runtime_session_id` 等字段
/// 建索引并决定「显示哪些会话」（实测 27 列）；只插一部分列会得到一条「行在了但列表里没有」
/// 的僵尸会话——复制看起来成功、IDE 里却看不到。逐列搬运让客户端版本增列时自动跟上，
/// 同时不会把来源的 `user_id` / 时间戳 / 标题原样搬过去。
fn insert_row(
    conn: &Connection,
    source_id: &str,
    new_id: &str,
    target_uid: &str,
) -> Result<(), String> {
    let columns = table_columns(conn, "conversations");
    if columns.is_empty() {
        return Err("读取会话表结构失败，未复制".to_string());
    }
    let now = now_ms();
    // 需要改写的列：身份、归属、时间与「是否已归档/删除」的状态。
    // 其余列（`workspace*` / `type` / `runtime_*` / `pinned` 等）原样继承——副本与源会话
    // 属于同一工作区、同一形态，客户端靠这些字段把它归到正确的项目桶里。
    let assignments = columns
        .iter()
        .map(|column| match column.as_str() {
            "id" => "?1".to_string(),
            "user_id" => "?2".to_string(),
            "created_at" | "last_message_at" => "?3".to_string(),
            // 副本是「刚刚创建的一次复制」：不继承源的完成态与修订号，
            // 否则客户端会认为它早已结束、或把它当成同一个会话的另一版本。
            "status" => "COALESCE(status, 'Pending')".to_string(),
            "revision" => "0".to_string(),
            "updated_by" => "NULL".to_string(),
            "runtime_session_id" => "?1".to_string(),
            other => format!("\"{other}\""),
        })
        .collect::<Vec<_>>()
        .join(", ");
    let column_list = columns
        .iter()
        .map(|column| format!("\"{column}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "INSERT INTO conversations ({column_list}) SELECT {assignments} \
         FROM conversations WHERE id = ?4"
    );
    let changed = conn
        .execute(&sql, params![new_id, target_uid, now, source_id])
        .map_err(|error| {
            format!("写入副本会话行失败：{error}（请退出 CodeBuddy CLI / IDE 后重试）")
        })?;
    if changed == 0 {
        return Err("写入副本会话行失败：来源行已不存在".to_string());
    }
    Ok(())
}

/// 表的列名（按定义顺序）。
fn table_columns(conn: &Connection, table: &str) -> Vec<String> {
    conn.prepare(&format!("PRAGMA table_info({table})"))
        .and_then(|mut statement| {
            let names = statement.query_map([], |row| row.get::<_, String>(1))?;
            Ok(names.flatten().collect::<Vec<String>>())
        })
        .unwrap_or_default()
}

fn has_column(conn: &Connection, table: &str, column: &str) -> bool {
    conn.prepare(&format!("PRAGMA table_info({table})"))
        .and_then(|mut statement| {
            let names = statement.query_map([], |row| row.get::<_, String>(1))?;
            Ok(names.flatten().any(|name| name == column))
        })
        .unwrap_or(false)
}

/// 把「来源基线之后的新增记录」追加到目标正文末尾，返回追加条数。
///
/// 追加而不是整体替换：目标侧可能已有自己的改动，整体覆盖会把它抹掉（与 WorkBuddy 的快进
/// 语义一致）。`appended` 里的 `sessionId` 必须已经换成目标 id——替换由调用方按来源 id
/// 整串完成，这里只负责落盘与自检。
pub(crate) fn append_body(target_id: &str, appended: &[String]) -> Result<usize, String> {
    let projects = conversations::projects_root()
        .ok_or_else(|| "未找到 CodeBuddy 会话正文目录（~/.codebuddy/projects）".to_string())?;
    append_body_in(&projects, target_id, appended)
}

/// [`append_body`] 的可测实现：显式传入正文根。
pub(crate) fn append_body_in(
    projects: &Path,
    target_id: &str,
    appended: &[String],
) -> Result<usize, String> {
    if appended.is_empty() {
        return Ok(0);
    }
    let Some(path) = body_path_in(projects, target_id) else {
        return Err("找不到目标会话正文，已停止同步".to_string());
    };
    let current = match session_link::read_content_snapshot(&path, target_id) {
        ContentState::Ready(snapshot) => snapshot,
        ContentState::Missing => return Err("目标会话正文缺失，已停止同步".to_string()),
        ContentState::Unavailable(reason) => {
            return Err(format!("目标会话正文无法确认（{reason}），已停止同步"))
        }
    };
    let mut text = current.text.clone();
    if !text.ends_with('\n') {
        text.push('\n');
    }
    for line in appended {
        text.push_str(line);
        text.push('\n');
    }
    write_checked_body(&path, target_id, &text)?;
    Ok(appended.len())
}

/// 用给定文本整体替换目标正文（显式覆盖模式），返回写入的记录数。
///
/// 覆盖是**破坏性写入**（目标侧内容整体消失），因此顺序固定为「先备份目标现有正文，
/// 再动任何东西」——与旧目录树通道的覆盖（`vscode_session_sync::exec::overwrite`）同一份
/// 语义。备份不可写 / 复制失败即返回 `Err`，目标文件一个字节都不改；备份目录随错误信息
/// 回传，用户能直接去翻。目标本来没有正文（首次写入）时不需要备份，走原逻辑。
pub(crate) fn replace_body(
    paths: &crate::modules::session::SessionPaths,
    target_id: &str,
    text: &str,
) -> Result<usize, String> {
    let projects = conversations::projects_root()
        .ok_or_else(|| "未找到 CodeBuddy 会话正文目录（~/.codebuddy/projects）".to_string())?;
    replace_body_in(&projects, &paths.backup_root(), target_id, text)
}

/// [`replace_body`] 的可测实现：显式传入正文根与备份根。
pub(crate) fn replace_body_in(
    projects: &Path,
    backup_root: &Path,
    target_id: &str,
    text: &str,
) -> Result<usize, String> {
    let Some(path) = body_path_in(projects, target_id) else {
        return Err("找不到目标会话正文，已停止同步".to_string());
    };
    if path.is_file() {
        backup::backup_body(
            &path,
            &backup_root.join(backup::BODY_BACKUP_KIND),
            target_id,
        )
        .map_err(|error| format!("{error}，已停止同步（目标正文未改动）"))?;
    }
    let normalized = write_checked_body(&path, target_id, text)?;
    Ok(normalized)
}

/// 写正文并做写后自检：摘要必须与「写入文本」算出的期望值一致，否则不按成功处理。
///
/// 自检不通过时**不还原**旧内容：此时磁盘上是一份可读的新内容（只是与期望不符），
/// 强行写回旧文本反而可能覆盖掉别人的写入；错误上报给调用方，由用户决定是否重试。
fn write_checked_body(path: &Path, session_id: &str, text: &str) -> Result<usize, String> {
    let expected = session_link::normalize_jsonl(text, session_id)
        .map_err(|reason| format!("同步后的内容无法校验（{reason}），已停止同步"))?;
    session_backup::durable_write_str(path, text)
        .map_err(|error| format!("同步后的正文保存失败：{error}"))?;
    match session_link::read_content_snapshot(path, session_id) {
        ContentState::Ready(read_back)
            if read_back.normalized.total_digest == expected.total_digest =>
        {
            Ok(expected.record_count)
        }
        ContentState::Ready(_) => Err("同步后的内容校验不一致，未按成功处理".to_string()),
        ContentState::Missing => Err("同步后的正文不存在，未按成功处理".to_string()),
        ContentState::Unavailable(reason) => Err(format!("同步后的内容无法确认：{reason}")),
    }
}

/// 刷新会话行的 `last_message_at`（正文追加后，客户端列表按它排序）。
pub(crate) fn touch_conversation(session_id: &str, updated_at: i64) -> Result<(), String> {
    if !is_safe_conversation_id(session_id) {
        return Err("会话 id 非法".to_string());
    }
    let Some(path) = conversations::db_path() else {
        return Ok(());
    };
    let conn =
        Connection::open(&path).map_err(|error| format!("打开 CodeBuddy 会话库失败：{error}"))?;
    conn.busy_timeout(conversations::BUSY_TIMEOUT)
        .map_err(|error| format!("设置会话库忙等超时失败：{error}"))?;
    // 表结构随版本演进：缺 `revision` 时退化为只改时间，不因一个可选列让整次同步失败。
    let sql = if has_column(&conn, "conversations", "revision") {
        "UPDATE conversations SET last_message_at = MAX(COALESCE(last_message_at, 0), ?2), \
         revision = COALESCE(revision, 0) + 1 WHERE id = ?1"
    } else {
        "UPDATE conversations SET last_message_at = MAX(COALESCE(last_message_at, 0), ?2) \
         WHERE id = ?1"
    };
    conn.execute(sql, params![session_id, updated_at.max(0)])
        .map_err(|error| format!("更新会话时间失败：{error}"))?;
    Ok(())
}

/// 复制报告条目（与旧库 `copy_sessions_in` 同形：登记逻辑与前端共用）。
pub(crate) fn copy_report_item(workspace_hash: &str, old_id: &str, new_id: &str) -> Value {
    json!({
        "workspaceHash": workspace_hash,
        "oldId": old_id,
        "newId": new_id,
        "messages": 0,
    })
}

/// 会话 id 的形态判定：返回「与来源同形」的新 id 生成器可用的位数。
pub(crate) fn id_shape_of(session_id: &str) -> IdShape {
    if session_id.len() == 32 && session_id.chars().all(|ch| ch.is_ascii_hexdigit()) {
        IdShape::Hex32
    } else if session_id.len() == 36 {
        IdShape::Uuid
    } else {
        IdShape::Other
    }
}

/// 库里并存两种会话 id 形态（实测 32 位 hex 与 36 位 UUID），复制时按来源形态生成新 id。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdShape {
    Hex32,
    Uuid,
    Other,
}

impl IdShape {
    /// 生成一个与来源同形的新 id。
    pub(crate) fn new_id(self) -> String {
        match self {
            Self::Hex32 => uuid::Uuid::new_v4().simple().to_string(),
            // `Other` 也走 UUID：客户端能读任意长度的合法 id，UUID 至少保证不与既有值冲突。
            Self::Uuid | Self::Other => uuid::Uuid::new_v4().to_string(),
        }
    }
}

/// 会话标题（读不到时为 `(无标题)`）。
pub(crate) fn session_title(session_id: &str) -> String {
    row_summary(session_id)
        .map(|(title, _, _)| title)
        .unwrap_or_else(|| "(无标题)".to_string())
}

/// 关联组成员的快照（新版会话库口径）：`(标题, 项目标签, updatedAt, 正文状态)`。
///
/// 返回 `None` = 这条成员不在新库里（旧格式会话），调用方继续走插件索引树。
/// 返回 `Some` 时即便正文缺失也由这里负责：行在了、正文没了正是要报「正文缺失」的情形，
/// 再回落到插件树只会拿到同一个「缺失」，却把标题丢成「暂不可用」。
pub(crate) fn member_snapshot(
    member: &crate::modules::session_link::LinkMember,
) -> Option<(String, String, i64, ContentState)> {
    let session_id = member.session_id.as_str();
    if !conversations::available() {
        return None;
    }
    let (title, project, updated_at) = row_summary(session_id)?;
    Some((title, project, updated_at, read_content(session_id)))
}

/// 新库会话行的展示字段：`(标题, 项目标签, updatedAt)`。
///
/// 行不存在（会话被删 / 归属被改）时返回 `None`，让上层按「旧格式」继续判断——迁移过来源
/// 账号的旧成员就属于这种情况，它与「新库会话正文丢失」是两件事，不能混为一谈。
fn row_summary(session_id: &str) -> Option<(String, String, i64)> {
    let path = conversations::db_path()?;
    let conn = conversations::open_read_only(&path).ok()?;
    // `workspace_display_name` 不是所有版本都有：缺列时项目标签回退「工作区 + hash」，
    // 与 `conversations::list_sessions_in` 共用同一份列探测口径。
    let name_column = conversations::workspace_name_column(&conn);
    let sql = format!(
        "SELECT COALESCE(NULLIF(custom_title, ''), NULLIF(title, ''), '(无标题)'), \
                COALESCE(workspace_key, ''), \
                COALESCE(last_message_at, created_at, 0), \
                {name_column} \
         FROM conversations WHERE id = ?1"
    );
    conn.query_row(&sql, params![session_id], |row| {
        let title: String = row.get(0)?;
        let workspace_key: String = row.get(1)?;
        let updated_at: i64 = row.get(2)?;
        let workspace_name: String = row.get(3)?;
        Ok((title, workspace_key, updated_at.max(0), workspace_name))
    })
    .ok()
    .map(|(title, workspace_key, updated_at, workspace_name)| {
        // 项目标签优先用真实名称（库里 `workspace_display_name` 就是 IDE 侧栏显示的那个），
        // 空值 / 客户端生成的临时空间名才回退「工作区 + hash 前 8 位」。
        let display = workspace_name.trim();
        let generated = conversations::is_generated_workspace_name(display);
        let project = if !display.is_empty() && !generated {
            display.to_string()
        } else {
            let hash = crate::modules::vscode_session::stable_workspace_hash(&workspace_key);
            if workspace_key.trim().is_empty() {
                String::new()
            } else {
                format!("工作区 {}", &hash[..8.min(hash.len())])
            }
        };
        (title, project, updated_at)
    })
}
