//! 新版 CodeBuddy IDE（CLI 内核）会话库：列表与账号归属迁移。
//!
//! 2026-11-27 起 IDE 改用内置 CLI 内核，会话不再写
//! `<扩展数据根>/<uid>/CodeBuddyIDE/<uid>/history/<工作区>/index.json`，而是写
//! `~/.codebuddy/projects/<工作区>/<sessionId>.jsonl`，账号归属记在
//! `~/.codebuddy/codebuddy.db` 的 `conversations.user_id` 上（`conversation_runtime_sources`
//! 同列）。因此：
//!
//! - **列表**要同时读旧目录树（[`super::list`]）与这份库，否则升级后新建的会话在「复制会话」
//!   里完全不可见；
//! - **复制**不再搬文件（正文是所有账号共用的一份 JSONL），只把目标会话的 `user_id`
//!   从源账号改到目标账号，并在事务内同步 `conversation_runtime_sources`。
//!
//! 写入前提与旧库一致：IDE 必须已关闭，否则运行中的 IDE 会用内存状态覆盖；CLI 若正在跑，
//! 由 SQLite 的 busy timeout 兜底，超时后返回可读的错误提示，不做重试风暴。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};

use crate::modules::config::home_dir;
use crate::modules::vscode_session::is_safe_uid;

use super::backup;

/// CLI 与新版 IDE 共用的用户目录（`~/.codebuddy`）。
const CLI_HOME_DIR: &str = ".codebuddy";
/// 会话库文件名。
const DB_FILE: &str = "codebuddy.db";
/// 会话正文目录（`<CLI_HOME>/projects/<工作区>/<sessionId>.jsonl`）。
const PROJECTS_DIR: &str = "projects";
/// 等待 CLI 释放写锁的上限；超过即报错让用户退出客户端，不无限挂起。
pub(super) const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// 复制项的 `store` 取值：新版会话库。旧格式不写该字段，按 legacy 处理。
pub(super) const STORE_DB: &str = "db";

/// CLI 用户目录下的会话库路径；目录或文件不存在时 `None`。
pub(super) fn db_path() -> Option<PathBuf> {
    let path = home_dir().join(CLI_HOME_DIR).join(DB_FILE);
    path.is_file().then_some(path)
}

pub(super) fn projects_root() -> Option<PathBuf> {
    let path = home_dir().join(CLI_HOME_DIR).join(PROJECTS_DIR);
    path.is_dir().then_some(path)
}

/// 新版会话库是否可读（仅用于「列表要不要尝试合并」的快速判断）。
pub(super) fn available() -> bool {
    db_path().is_some()
}

/// 会话 id 的合法形状：会话库用 UUID，这里只放行字母数字与 `-`，避免把脏数据拼进 SQL 参数之外的地方。
pub(super) fn is_safe_conversation_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
}

/// 从 `workspace_key` 解出可读的工作目录路径。
///
/// 新版库的 `workspace_key` 是 URI 形态而不是裸路径，例如
/// `uri-v1:file:///F%3A/myWorkspace/JavBoss`（盘符冒号被百分号编码）。
/// 前端按「cwd 最后一段」分组与命名，所以这里要还原成 `F:\myWorkspace\JavBoss`；
/// 解不出来（不是 URI / 非 file scheme / 解码失败）时返回空串，前端会落到「未分组」，
/// 绝不拿原始 key 冒充路径——那会让分组名变成一长串 `uri-v1:file:///...`。
pub(super) fn workspace_key_to_path(key: &str) -> String {
    let rest = key
        .strip_prefix("uri-v1:")
        .or_else(|| key.strip_prefix("uri:"))
        .unwrap_or(key);
    let Some(path) = rest.strip_prefix("file://") else {
        return String::new();
    };
    // `file:///F%3A/x` → `/F%3A/x`（去掉 authority 分隔后的前导 `/`），
    // 盘符形态 `/F%3A/...` 解出来是 `/F:/...`，要再去掉开头的 `/` 才是合法 Windows 路径。
    let decoded = percent_decode(path);
    let trimmed = decoded.strip_prefix('/').unwrap_or(&decoded);
    if is_windows_drive_path(trimmed) {
        return trimmed.replace('/', "\\");
    }
    decoded
}

/// `%XX` 百分号解码（只处理 UTF-8 字节序列，非法序列原样保留）。
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        // 需要 3 个字节：`%` + 两位 hex。边界是 `index + 3 <= len`，写成 `<` 会漏掉
        // 「恰好以 `%XX` 结尾」的路径（真实库里有 `...%3AbabyUU` 这种尾段）。
        if bytes[index] == b'%' && index + 3 <= bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(value) = hex.and_then(|text| u8::from_str_radix(text, 16).ok()) {
                out.push(value);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `F:/x` 这种盘符开头的 Windows 路径。
fn is_windows_drive_path(path: &str) -> bool {
    let mut chars = path.chars();
    matches!(
        (chars.next(), chars.next(), chars.next()),
        (Some(drive), Some(':'), Some('/')) if drive.is_ascii_alphabetic()
    )
}

/// 稳定哈希：同一工作区每次列出的分组键必须一致（FNV-1a 两个种子拼成 32 位 hex，
/// 与旧库的 md5 分组键保持同形，前端不区分来源）。
pub(super) fn stable_workspace_hash(input: &str) -> String {
    fn fnv1a(bytes: &[u8], seed: u64) -> u64 {
        let mut hash = seed;
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }
    format!(
        "{:016x}{:016x}",
        fnv1a(input.as_bytes(), 0xcbf2_9ce4_8422_2325),
        fnv1a(input.as_bytes(), 0x9e37_79b9_7f4a_7c15)
    )
}

/// 正文索引：`sessionId → jsonl 路径`。
///
/// 目录布局有两种（`projects/<id>.jsonl` 与 `projects/<工作区>/<id>.jsonl`），只扫两层，
/// 不递归：CLI 自己也只写两层。
pub(super) fn body_index(root: &Path) -> HashMap<String, PathBuf> {
    let mut index = HashMap::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return index;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let Ok(children) = std::fs::read_dir(&path) else {
                continue;
            };
            for child in children.flatten() {
                let file = child.path();
                if file.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                    continue;
                }
                if let Some(stem) = file.file_stem().and_then(|stem| stem.to_str()) {
                    index.insert(stem.to_string(), file);
                }
            }
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
            if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
                index.insert(stem.to_string(), path);
            }
        }
    }
    index
}

pub(super) fn open_read_only(path: &Path) -> Result<Connection, String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| format!("打开 CodeBuddy 会话库失败：{error}"))?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|error| format!("设置会话库忙等超时失败：{error}"))?;
    Ok(conn)
}

fn has_conversations_table(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'conversations'",
        [],
        |row| row.get::<_, i64>(0),
    )
    .map(|count| count > 0)
    .unwrap_or(false)
}

/// 某表是否存在（新旧 CLI 的表集合会变，缺表时按「该能力不可用」降级，不把整次迁移判失败）。
fn has_table(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![name],
        |row| row.get::<_, i64>(0),
    )
    .map(|count| count > 0)
    .unwrap_or(false)
}

/// `workspace_display_name` 的 SELECT 表达式：缺列时用空串顶替。
///
/// 该列不是所有 CLI / IDE 版本都有（旧库只有 `workspace_key`）；缺列时项目标签回退
/// 「工作区 + hash」，而不是整行查不出来。`content` 的新库会话快照共用这一份口径。
pub(crate) fn workspace_name_column(conn: &Connection) -> &'static str {
    if has_column(conn, "conversations", "workspace_display_name") {
        "COALESCE(workspace_display_name, '')"
    } else {
        "''"
    }
}

/// 客户端自动生成的临时空间名：`<yyyyMMddHHmm[ss]>-<8 位随机串>`（如 `20261205145652-y1rm9lu9`）。
///
/// 这类名字属于「没有归属项目」的会话，当项目名展示会把临时工作区说成真实项目；展示层
/// 一律跳过它、继续用下面的兜底口径。与前端 `isWorkBuddyGeneratedSpaceName` 同口径。
pub(crate) fn is_generated_workspace_name(name: &str) -> bool {
    let Some((stamp, suffix)) = name.trim().split_once('-') else {
        return false;
    };
    let stamp_ok =
        (stamp.len() == 12 || stamp.len() == 14) && stamp.bytes().all(|byte| byte.is_ascii_digit());
    stamp_ok
        && suffix.len() == 8
        && suffix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// 某列是否存在（`revision` 等字段随 CLI 版本增减）。
///
/// `pub(super)`：`content` 的新库会话快照也要按列存在性拼 SQL（`workspace_display_name`
/// 不是所有版本都有），与这里保持同一份探测口径。
pub(crate) fn has_column(conn: &Connection, table: &str, column: &str) -> bool {
    conn.prepare(&format!("PRAGMA table_info({table})"))
        .and_then(|mut statement| {
            let names = statement.query_map([], |row| row.get::<_, String>(1))?;
            Ok(names.flatten().any(|name| name == column))
        })
        .unwrap_or(false)
}

/// 单条会话 id 在新版会话库中的状态（保守口径：只认行级正向证据）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionRowState {
    /// 行存在、未删除/归档、属于该 uid。
    Active,
    /// 行存在但已删除/已归档，或归属已变成别的账号 → 正向失效证据。
    Gone,
    /// 库/表缺失、查询失败，或该 id 在新库查无此行 → 没有结论（交回旧索引 / 保留旧会话）。
    Unknown,
}

/// [`session_row_state`] 的可测内核（显式会话库路径）。
pub(super) fn session_row_state_in(path: &Path, uid: &str, session_id: &str) -> SessionRowState {
    if !is_safe_uid(uid) || !is_safe_conversation_id(session_id) || !path.is_file() {
        return SessionRowState::Unknown;
    }
    let Ok(conn) = open_read_only(path) else {
        return SessionRowState::Unknown;
    };
    if !has_conversations_table(&conn) {
        return SessionRowState::Unknown;
    }
    match conn.query_row(
        "SELECT user_id, COALESCE(deleted_at, 0) != 0, COALESCE(archived_at, 0) != 0 \
         FROM conversations WHERE id = ?1",
        params![session_id],
        |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, i64>(1)? != 0,
                row.get::<_, i64>(2)? != 0,
            ))
        },
    ) {
        Ok((owner, deleted, archived)) => {
            if deleted || archived {
                SessionRowState::Gone
            } else if owner.as_deref() == Some(uid) {
                SessionRowState::Active
            } else if owner.is_some() {
                // 行在、未删除，但已归属别的账号（迁移/复制后原账号不再拥有）。
                SessionRowState::Gone
            } else {
                SessionRowState::Unknown
            }
        }
        Err(rusqlite::Error::QueryReturnedNoRows) => SessionRowState::Unknown,
        Err(_) => SessionRowState::Unknown,
    }
}

/// 列出某账号（`conversations.user_id`）在新版会话库里的会话。
///
/// 返回的行与旧库列表同形（`id` / `workspaceHash` / `title` / `updatedAt` / `type` /
/// `hasHistory`），额外带 `"store": "db"`，供前端原样回传给复制请求。
///
/// **必须带出工作区归属**（`cwd` / `spaceId` / `spaceName`）：前端的会话树按
/// `spaceId` 合组、按 `cwd` 最后一段命名，缺了这三项会把整份新库列表塞进「未分组」
/// （2026-11-29 实证：4 个真实空间的 38 条会话全部显示为「未分组」）。
/// 库不存在、旧版 CLI 没有该表时返回空数组——调用方据此保持「只有旧会话」的行为。
pub(super) fn list_sessions(uid: &str) -> Vec<Value> {
    let Some(path) = db_path() else {
        return Vec::new();
    };
    list_sessions_in(&path, projects_root().as_deref(), uid)
}

/// 列表内核（会话库路径与正文根已解析），供单测注入临时目录。
pub(super) fn list_sessions_in(path: &Path, projects: Option<&Path>, uid: &str) -> Vec<Value> {
    if !is_safe_uid(uid) || !path.is_file() {
        return Vec::new();
    }
    let Ok(conn) = open_read_only(path) else {
        return Vec::new();
    };
    if !has_conversations_table(&conn) {
        return Vec::new();
    }
    let bodies = projects.map(body_index).unwrap_or_default();
    // `workspace_display_name` 不是所有版本都有（旧库只有 `workspace_key`）：
    // 缺列时用空串顶替，分组名回退到 `cwd` 最后一段，而不是整条列表查不出来。
    let name_column = if has_column(&conn, "conversations", "workspace_display_name") {
        "COALESCE(workspace_display_name, '')"
    } else {
        "''"
    };
    let sql = format!(
        "SELECT id, \
                COALESCE(NULLIF(custom_title, ''), NULLIF(title, '')) AS label, \
                COALESCE(workspace_key, '') AS workspace_key, \
                COALESCE(type, '') AS ctype, \
                COALESCE(last_message_at, created_at, 0) AS updated, \
                {name_column} AS workspace_name \
         FROM conversations \
         WHERE user_id = ?1 AND deleted_at IS NULL AND archived_at IS NULL \
         ORDER BY updated DESC"
    );
    let mut statement = match conn.prepare(&sql) {
        Ok(statement) => statement,
        Err(_) => return Vec::new(),
    };
    let rows = statement.query_map(params![uid], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, String>(5)?,
        ))
    });
    let Ok(rows) = rows else {
        return Vec::new();
    };
    let mut sessions = Vec::new();
    for row in rows.flatten() {
        let (id, label, workspace_key, ctype, updated, workspace_name) = row;
        if !is_safe_conversation_id(&id) {
            continue;
        }
        let title = label
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| "(无标题)".to_string());
        let has_history = bodies
            .get(&id)
            .and_then(|path| std::fs::metadata(path).ok())
            .map(|meta| meta.len() > 0)
            .unwrap_or(false);
        let cwd = workspace_key_to_path(&workspace_key);
        let group_key = if workspace_key.trim().is_empty() {
            "unknown".to_string()
        } else {
            workspace_key.clone()
        };
        // 新版库没有独立的 `spaces` 表：一条会话的工作区就是它的「空间」，
        // 所以 `workspace_key` 直接当空间 id（同一目录的会话必合进同一组），
        // 名字优先取库里的 `workspace_display_name`（正是 IDE 侧栏显示的那个）。
        let space_id = if workspace_key.trim().is_empty() {
            None
        } else {
            Some(workspace_key.clone())
        };
        let space_name = {
            let name = workspace_name.trim();
            if name.is_empty() {
                None
            } else {
                Some(name.to_string())
            }
        };
        sessions.push(json!({
            "id": id,
            "workspaceHash": stable_workspace_hash(&group_key),
            "title": title,
            "updatedAt": updated.max(0),
            "type": ctype,
            "hasHistory": has_history,
            "store": STORE_DB,
            // 下面三项缺了会全部落进「未分组」：前端按 `cwd` 最后一段分组/命名，
            // 并按 `spaceId` 合并同目录会话（2026-11-29 实证：新库会话全显示「未分组」）。
            "cwd": cwd,
            "spaceId": space_id,
            "spaceName": space_name,
        }));
    }
    sessions
}

/// 会话 id → 归属账号 uid（只读），用于限额事件的账号归因兜底。
///
/// 限流事件的 hook payload 不带账号 uid；CLI 侧原有的两条归因链（日志内鉴权 uid、
/// `~/.codebuddy-rotate/state.json` 的 `activeAccountId`）在「用户从没用本工具切过 CLI
/// 账号」时**都不存在**，于是 429 被整条丢弃、账号卡片不出限额标记（2026-11-28 实证：
/// 132\*\*\*\*6560 的 DeepSeek 限额 21:00 触发，界面毫无提示）。
///
/// 新版 CLI / IDE 自己把归属写在 `conversations.user_id` 上，这是同一份事实的唯一真源，
/// 因此作为**最终兜底**：前两条链都取不到时才查。返回空表（库缺失 / 无该表 / 会话不在库里）
/// 时调用方继续丢弃事件 —— 宁可少显示，不可错归。
///
/// 只读打开（`SQLITE_OPEN_READ_ONLY`）+ 忙等超时：CLI 正在写库时不会因此失败或阻塞界面。
pub(crate) fn conversation_account_uids(session_ids: &[String]) -> HashMap<String, String> {
    match db_path() {
        Some(path) => conversation_account_uids_in(&path, session_ids),
        None => HashMap::new(),
    }
}

/// 归因查询内核（库路径已解析），供单测注入临时库。
pub(super) fn conversation_account_uids_in(
    path: &Path,
    session_ids: &[String],
) -> HashMap<String, String> {
    let ids: Vec<&String> = session_ids
        .iter()
        .filter(|id| is_safe_conversation_id(id))
        .collect();
    if ids.is_empty() || !path.is_file() {
        return HashMap::new();
    }
    let Ok(conn) = open_read_only(path) else {
        return HashMap::new();
    };
    if !has_conversations_table(&conn) {
        return HashMap::new();
    }
    let placeholders = vec!["?"; ids.len()].join(",");
    let sql = format!("SELECT id, user_id FROM conversations WHERE id IN ({placeholders})");
    let Ok(mut statement) = conn.prepare(&sql) else {
        return HashMap::new();
    };
    let params: Vec<&dyn rusqlite::ToSql> =
        ids.iter().map(|id| *id as &dyn rusqlite::ToSql).collect();
    let Ok(rows) = statement.query_map(params.as_slice(), |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
    }) else {
        return HashMap::new();
    };
    rows.flatten()
        .filter_map(|(id, uid)| {
            let uid = uid?.trim().to_string();
            (!uid.is_empty()).then_some((id, uid))
        })
        .collect()
}

/// 把勾选会话在会话库里的账号归属从 `source_uid` 改到 `target_uid`。
///
/// 这是**迁移**（改归属）：正文是各账号共用的一份 JSONL，源账号随后立刻看不到这些会话
/// （前端文案必须这么说，审计 F1）。写前先 `VACUUM INTO` 备份，再在单个事务里改归属。
pub(super) fn migrate_sessions(
    source_uid: &str,
    target_uid: &str,
    ids: &[String],
) -> Result<Value, String> {
    let path = db_path()
        .ok_or_else(|| "未找到 CodeBuddy 会话库（~/.codebuddy/codebuddy.db）".to_string())?;
    let backup_root = backup::db_backup_root();
    migrate_sessions_in(&path, &backup_root, source_uid, target_uid, ids)
}

/// 迁移内核（库路径与备份 kind 根已解析），供单测注入临时目录。
///
/// `backup_root` 是**kind 根**：每次调用在它下面新建唯一目录，且**绝不删除**已有备份。
///
/// 事务提交成功后为每条**真的改了归属**的会话写一条归属边界（R10-02b）：迁移把整段历史
/// 整行换到目标账号，文件级归属随之翻到目标；没有这条边界，迁移前（来源账号）的历史也会
/// 一起算到目标头上。
pub(super) fn migrate_sessions_in(
    path: &Path,
    backup_root: &Path,
    source_uid: &str,
    target_uid: &str,
    ids: &[String],
) -> Result<Value, String> {
    if !is_safe_uid(source_uid) || !is_safe_uid(target_uid) {
        return Err("账号 uid 非法，无法迁移会话".to_string());
    }
    // 归属边界的时刻：取在**动库之前**（备份 + 事务都在它之后）。用提交后的时刻会把
    // 「迁移过程中已经写进正文的行」算成来源历史，而那些行本就属于目标账号。
    let boundary_ms = crate::modules::config::now_ms();
    // 索引落在工具存储根下：由备份 kind 根（`<store>/backups/<kind>`）反推；反推不出来
    // （单测注入的临时目录）就整块跳过，绝不把索引写到不相干的目录里。
    let origin_store_root = crate::modules::usage_origin::store_root_from_backup_root(backup_root);
    let conn =
        Connection::open(path).map_err(|error| format!("打开 CodeBuddy 会话库失败：{error}"))?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|error| format!("设置会话库忙等超时失败：{error}"))?;
    if !has_conversations_table(&conn) {
        return Err("当前 CodeBuddy CLI 版本没有会话库表，无法迁移会话".to_string());
    }

    // VACUUM INTO 连 WAL 里的内容一起生成一致快照；备份失败即中止，库里一行都不改。
    let backup = backup::backup_database_in(path, backup_root)
        .map_err(|error| format!("{error}，已停止迁移（会话归属未改动）"))?;

    let mut copied: Vec<Value> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    // 本轮**真的改了归属**的会话 id（事务提交后才写归属边界）。
    let mut migrated: Vec<String> = Vec::new();
    // `revision` / `conversation_runtime_sources` 是「尽力而为」的附加信息：旧版 CLI 没有时
    // 只改归属，不因此整次失败。
    let update_conversation = if has_column(&conn, "conversations", "revision") {
        "UPDATE conversations SET user_id = ?2, revision = COALESCE(revision, 0) + 1 \
         WHERE id = ?1 AND user_id = ?3"
    } else {
        "UPDATE conversations SET user_id = ?2 WHERE id = ?1 AND user_id = ?3"
    };
    let has_runtime_sources = has_table(&conn, "conversation_runtime_sources")
        && has_column(&conn, "conversation_runtime_sources", "user_id");
    let tx = conn
        .unchecked_transaction()
        .map_err(|error| format!("开始会话库事务失败：{error}"))?;
    for id in ids {
        if !is_safe_conversation_id(id) {
            errors.push(json!({ "conversationId": id, "error": "会话 id 非法" }));
            continue;
        }
        let changed = tx
            .execute(update_conversation, params![id, target_uid, source_uid])
            .map_err(|error| {
                format!("写入 CodeBuddy 会话库失败：{error}（请退出 CodeBuddy CLI / IDE 后重试）")
            })?;
        if changed == 0 {
            let owner: Option<Option<String>> = tx
                .query_row(
                    "SELECT user_id FROM conversations WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|error| format!("读取会话归属失败：{error}"))?;
            match owner {
                None => errors.push(json!({ "conversationId": id, "error": "会话不存在" })),
                Some(Some(uid)) if uid == target_uid => {
                    skipped.push(json!({ "conversationId": id, "reason": "已属于目标账号" }))
                }
                _ => skipped.push(json!({ "conversationId": id, "reason": "不属于当前账号" })),
            }
            continue;
        }
        if has_runtime_sources {
            tx.execute(
                "UPDATE conversation_runtime_sources SET user_id = ?2 \
                 WHERE conversation_id = ?1 AND user_id = ?3",
                params![id, target_uid, source_uid],
            )
            .map_err(|error| format!("写入会话运行时来源失败：{error}"))?;
        }
        copied.push(json!({
            "workspaceHash": "",
            "oldId": id,
            "newId": id,
            "messages": 0,
        }));
        migrated.push(id.clone());
    }
    // 报告条目带 `store = db`：前端按**条目**区分「迁移」与「旧目录树的真复制」。
    for item in copied.iter_mut().chain(errors.iter_mut()) {
        item["store"] = json!(STORE_DB);
    }
    tx.commit()
        .map_err(|error| format!("提交会话库事务失败：{error}"))?;

    // 事务已提交（库里那一行的 `user_id` 已经是目标账号）：这时才写归属边界。
    // 写不进去只影响归属（退回「文件自身 uid」），**不得**把一次已经成功的迁移报成失败
    // ——`record_migrate_quiet` 的签名里没有 `Result`，从类型上就不可能冒泡。
    if let Some(store_root) = &origin_store_root {
        for session_id in &migrated {
            crate::modules::usage_origin::record_migrate_quiet(
                store_root,
                crate::modules::usage_origin::NS_CODEBUDDY_LIB,
                session_id,
                boundary_ms,
                source_uid,
            );
        }
    }

    Ok(json!({
        "sourceUid": source_uid,
        "targetUid": target_uid,
        "copied": copied,
        "skipped": skipped,
        "errors": errors,
        "backup": backup.to_string_lossy(),
    }))
}
