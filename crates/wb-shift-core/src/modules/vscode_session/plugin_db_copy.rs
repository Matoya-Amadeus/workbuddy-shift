//! 阶段②：VS Code 插件 5.x 会话库（`Data/<uid>/VSCode/codebuddy.db` + 共用 JSONL）复制。
//!
//! 按 #158 作者口径：新 UUID + 改写 JSONL（仅会话 id 本身与 `_meta` 子串）、在目标
//! 账号自己的 DB 插入 `conversations` 与 `conversation_runtime_sources`，`revision`
//! 从 `catalog_metadata.head_revision` 原子分配；不经过 IDE 通道的
//! `~/.codebuddy/codebuddy.db`，也不接管旧 4.x `history/` 路径。

use std::path::Path;

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};

use super::plugin_db::{body_index, db_path_in, default_projects_root, PROVIDER_CBC, STORE_DB};
use super::plugin_db_gate::verify_target_db_owner;
use super::{is_hex32, CopyItem, VSCODE_STORE};
use crate::modules::config::now_ms;
use crate::modules::rewrite::rewrite_ids_in_line;

const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

struct SourceRow {
    workspace: String,
    display_cwd: Option<String>,
    workspace_key: Option<String>,
    workspace_uri: Option<String>,
    workspace_authority: Option<String>,
    workspace_display_name: Option<String>,
    conv_type: String,
    title: String,
    custom_title: Option<String>,
    created_at: i64,
    last_message_at: i64,
    pinned: i64,
    pinned_at: Option<i64>,
    pinned_changed_at: Option<i64>,
    status: String,
    is_playground: i64,
    updated_by: Option<String>,
    runtime_provider: Option<String>,
}

fn open_source_db(path: &Path) -> Result<Connection, String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| format!("打开源账号插件会话库失败：{error}"))?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|error| format!("设置源会话库超时失败：{error}"))?;
    Ok(conn)
}

fn open_target_db(path: &Path) -> Result<Connection, String> {
    let conn =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(|error| {
            format!("打开目标账号插件会话库失败（请先在 VS Code 插件登录目标账号）：{error}")
        })?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|error| format!("设置目标会话库超时失败：{error}"))?;
    Ok(conn)
}

fn read_source_row(conn: &Connection, id: &str, uid: &str) -> Result<SourceRow, String> {
    conn.query_row(
        "SELECT workspace, display_cwd, workspace_key, workspace_uri, workspace_authority,
                workspace_display_name, type, title, custom_title, created_at, last_message_at,
                pinned, pinned_at, pinned_changed_at, status, is_playground, updated_by,
                runtime_provider
         FROM conversations
         WHERE id = ?1 AND user_id = ?2 AND deleted_at IS NULL AND archived_at IS NULL",
        params![id, uid],
        |row| {
            Ok(SourceRow {
                workspace: row.get(0)?,
                display_cwd: row.get(1)?,
                workspace_key: row.get(2)?,
                workspace_uri: row.get(3)?,
                workspace_authority: row.get(4)?,
                workspace_display_name: row.get(5)?,
                conv_type: row.get(6)?,
                title: row.get(7)?,
                custom_title: row.get(8)?,
                created_at: row.get(9)?,
                last_message_at: row.get(10)?,
                pinned: row.get(11)?,
                pinned_at: row.get(12)?,
                pinned_changed_at: row.get(13)?,
                status: row.get(14)?,
                is_playground: row.get(15)?,
                updated_by: row.get(16)?,
                runtime_provider: row.get(17)?,
            })
        },
    )
    .optional()
    .map_err(|error| format!("查询源会话行失败：{error}"))?
    .ok_or_else(|| "源会话在插件 5.x 会话库中不存在或已失效".to_string())
}

fn locate_body(id: &str) -> Result<std::path::PathBuf, String> {
    let projects = default_projects_root();
    body_index(projects.as_deref())
        .remove(id)
        .ok_or_else(|| "插件 5.x 会话正文 JSONL 缺失，无法复制".to_string())
}

fn write_rewritten_body(
    source: &Path,
    old_id: &str,
    new_id: &str,
) -> Result<std::path::PathBuf, String> {
    let text = std::fs::read_to_string(source)
        .map_err(|error| format!("读取插件 5.x 会话正文失败：{error}"))?;
    let rewritten: Vec<String> = text
        .lines()
        .map(|line| rewrite_ids_in_line(line, old_id, new_id))
        .collect();
    let dest = source.with_file_name(format!("{new_id}.jsonl"));
    if dest.exists() {
        return Err("目标会话正文已存在，拒绝覆盖".to_string());
    }
    std::fs::write(&dest, rewritten.join("\n") + "\n")
        .map_err(|error| format!("写入复制后的会话正文失败：{error}"))?;
    Ok(dest)
}

fn insert_target_rows(db: &Path, uid: &str, new_id: &str, row: &SourceRow) -> Result<i64, String> {
    let mut conn = open_target_db(db)?;
    let tx = conn
        .transaction()
        .map_err(|error| format!("开启目标会话库事务失败：{error}"))?;
    let head_revision: i64 = tx
        .query_row(
            "SELECT head_revision FROM catalog_metadata WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .map_err(|error| format!("读取目标库 catalog_metadata.head_revision 失败：{error}"))?;
    let revision = head_revision + 1;
    tx.execute(
        "UPDATE catalog_metadata SET head_revision = ?1 WHERE singleton = 1",
        params![revision],
    )
    .map_err(|error| format!("推进目标库 head_revision 失败：{error}"))?;
    tx.execute(
        "INSERT INTO conversations (
            id, user_id, workspace, display_cwd, workspace_key, workspace_uri,
            workspace_authority, workspace_display_name, type, title, custom_title,
            created_at, last_message_at, pinned, pinned_at, pinned_changed_at,
            deleted_at, archived_at, status, is_playground, revision, updated_by,
            runtime_provider, runtime_session_id, fork_source_id, fork_source_request_id,
            discovery_empty
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11,
            ?12, ?13, ?14, ?15, ?16,
            NULL, NULL, ?17, ?18, ?19, ?20,
            ?21, ?1, NULL, NULL, 0
        )",
        params![
            new_id,
            uid,
            row.workspace,
            row.display_cwd,
            row.workspace_key,
            row.workspace_uri,
            row.workspace_authority,
            row.workspace_display_name,
            row.conv_type,
            row.title,
            row.custom_title,
            row.created_at,
            row.last_message_at,
            row.pinned,
            row.pinned_at,
            row.pinned_changed_at,
            row.status,
            row.is_playground,
            revision,
            row.updated_by,
            PROVIDER_CBC,
        ],
    )
    .map_err(|error| format!("写入目标库 conversations 失败：{error}"))?;
    tx.execute(
        "INSERT OR REPLACE INTO conversation_runtime_sources
            (user_id, authority, provider, runtime_session_id, conversation_id, registered_at)
         VALUES (?1, '', ?2, ?3, ?3, ?4)",
        params![uid, PROVIDER_CBC, new_id, now_ms()],
    )
    .map_err(|error| format!("写入目标库 conversation_runtime_sources 失败：{error}"))?;
    tx.commit()
        .map_err(|error| format!("提交目标会话库事务失败：{error}"))?;
    Ok(revision)
}

/// 复制单条插件 5.x 会话；任一步失败返回 Err 且清理刚写出的正文与 DB 事务。
pub(crate) fn copy_plugin_db_item(
    root: &Path,
    source_uid: &str,
    target_uid: &str,
    item: &CopyItem,
) -> Result<Value, String> {
    let old_id = item.conversation_id.trim();
    if !is_hex32(old_id) && uuid::Uuid::parse_str(old_id).is_err() {
        return Err("插件 5.x 会话 id 非法".to_string());
    }
    let src_db = db_path_in(VSCODE_STORE, root, source_uid)
        .ok_or_else(|| "源账号插件 5.x 会话库不存在".to_string())?;
    let src_conn = open_source_db(&src_db)?;
    let row = read_source_row(&src_conn, old_id, source_uid)?;
    match row.runtime_provider.as_deref() {
        Some(PROVIDER_CBC) => {}
        Some("codebuddy-ide-4") => {
            return Err(
                "旧 4.x 关联会话沿用原 history 目录复制路径，不走插件 5.x 库复制".to_string(),
            )
        }
        Some(other) => return Err(format!("不支持的 runtime_provider：{other}")),
        None => return Err("会话行缺少 runtime_provider，无法判定正文通道".to_string()),
    }
    let body = locate_body(old_id)?;
    let new_id = uuid::Uuid::new_v4().to_string();
    let dst_db = db_path_in(VSCODE_STORE, root, target_uid).ok_or_else(|| {
        "目标账号插件 5.x 会话库不存在，请先在 VS Code 插件登录目标账号".to_string()
    })?;
    if dst_db == src_db {
        return Err("源与目标插件会话库相同，无需复制".to_string());
    }
    verify_target_db_owner(&dst_db, target_uid)?;
    let written_body = write_rewritten_body(&body, old_id, &new_id)?;
    if let Err(error) = insert_target_rows(&dst_db, target_uid, &new_id, &row) {
        let _ = std::fs::remove_file(&written_body);
        return Err(error);
    }
    Ok(json!({
        "workspaceHash": item.workspace_hash,
        "oldId": old_id,
        "newId": new_id,
        "store": STORE_DB,
        "messages": std::fs::read_to_string(&written_body)
            .map(|t| t.lines().count())
            .unwrap_or(0),
    }))
}
