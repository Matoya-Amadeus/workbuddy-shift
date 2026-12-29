//! VS Code 插件 5.x 会话库（只读）：`<root>/<uid>/VSCode/codebuddy.db` + `~/.codebuddy/projects/*.jsonl`。
//!
//! 插件 5.x（如 `tencent-cloud.coding-copilot 5.1.x`）把会话索引写进**按账号隔离**的
//! SQLite 库 `Data/<uid>/VSCode/codebuddy.db`，正文则写到全机共用的
//! `~/.codebuddy/projects/<工作区>/<会话 id>.jsonl`。旧 4.x 的
//! `Data/<uid>/VSCode/<uid>/history/<md5>/<32hex>/` 目录树仍然保留（迁移后的旧会话在
//! 库里是 `runtime_provider='codebuddy-ide-4'` 行，与目录树同 id）。
//!
//! 本模块只做**只读**访问：
//! - 列表合并所需的库行读取（含缺库 / 缺表 / 缺列安全降级）；
//! - 正文定位（`projects/*.jsonl` 索引）与按 `runtime_provider` 的可用性判定；
//! - 稳定工作区分组键（`workspace_key` 优先，空则回落 `workspace`）。
//!
//! 写路径（复制 / 同步）不在这里：阶段②③再分别落地，本模块不打开可写连接。

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};

use crate::modules::codebuddy_ide_session::{is_generated_workspace_name, is_safe_conversation_id};
use crate::modules::config::home_dir;

use super::paths::{
    account_client_dir_in, history_scopes_in, is_hex32, is_safe_uid, stable_workspace_hash,
};
use super::{SessionStoreSpec, VSCODE_STORE};

/// 列表行里标记「新版会话库」的 `store` 取值（与 IDE 通道同形）。
pub(crate) const STORE_DB: &str = "db";

pub(crate) const DB_FILE: &str = "codebuddy.db";
const PROJECTS_HOME_DIR: &str = ".codebuddy";
const PROJECTS_SUBDIR: &str = "projects";
pub(crate) const PROVIDER_CBC: &str = "cbc";
const BUSY_TIMEOUT: Duration = Duration::from_secs(2);

/// 插件 5.x 会话库路径：`<root>/<uid>/VSCode/codebuddy.db`（只对 VS Code 插件数据仓）。
///
/// 库不存在时返回 `None`（缺库 = 该账号没有 5.x 会话，安全降级为旧行为）。
pub(crate) fn db_path_in(spec: SessionStoreSpec, root: &Path, uid: &str) -> Option<PathBuf> {
    if spec != VSCODE_STORE || !is_safe_uid(uid) {
        return None;
    }
    let path = account_client_dir_in(spec, root, uid).join(DB_FILE);
    path.is_file().then_some(path)
}

/// 插件 5.x 会话正文根：`<home>/.codebuddy/projects`（认 `WB_SHIFT_HOME` 沙箱重定向）。
///
/// 目录不存在时返回 `None`（只有 DB 没有正文目录时按正文全部缺失处理）。
pub(crate) fn default_projects_root() -> Option<PathBuf> {
    let path = home_dir().join(PROJECTS_HOME_DIR).join(PROJECTS_SUBDIR);
    path.is_dir().then_some(path)
}

/// 正文索引：`会话 id → jsonl 路径`。
///
/// 与 IDE 新版会话库同布局（`projects/<id>.jsonl` 与 `projects/<工作区>/<id>.jsonl`
/// 两种两层形态，只扫两层不递归）。
pub(crate) fn body_index(projects: Option<&Path>) -> HashMap<String, PathBuf> {
    let mut index = HashMap::new();
    let Some(root) = projects else {
        return index;
    };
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
                insert_body(&mut index, &file);
            }
        } else {
            insert_body(&mut index, &path);
        }
    }
    index
}

fn insert_body(index: &mut HashMap<String, PathBuf>, file: &Path) {
    if file.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
        return;
    }
    let Some(stem) = file.file_stem().and_then(|stem| stem.to_str()) else {
        return;
    };
    if is_safe_conversation_id(stem) {
        index.insert(stem.to_string(), file.to_path_buf());
    }
}

/// 正文文件是否存在且非空（列表 `hasHistory` 与正文定位共用同一口径）。
pub(crate) fn body_available(bodies: &HashMap<String, PathBuf>, session_id: &str) -> bool {
    bodies
        .get(session_id)
        .and_then(|path| std::fs::metadata(path).ok())
        .map(|meta| meta.is_file() && meta.len() > 0)
        .unwrap_or(false)
}

/// 单条插件 5.x 会话库行（只读投影）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PluginDbRow {
    pub(crate) id: String,
    pub(crate) title: String,
    /// 库里的 `workspace_key`（URI 形态，可能带 `uri-v1:` 前缀）。
    pub(crate) workspace_key: String,
    /// 库里的 `workspace`（路径形态，正/反斜杠都可能出现）。
    pub(crate) workspace: String,
    pub(crate) workspace_name: Option<String>,
    pub(crate) updated_at: i64,
    pub(crate) conv_type: String,
    pub(crate) runtime_provider: String,
}

impl PluginDbRow {
    /// 是否 5.x `cbc` 新会话（正文是 `~/.codebuddy/projects/*/<id>.jsonl`）。
    pub(crate) fn is_cbc(&self) -> bool {
        self.runtime_provider
            .trim()
            .eq_ignore_ascii_case(PROVIDER_CBC)
    }

    /// 分组键：`workspace_key` 非空取它，否则回落 `workspace`（都为空为空串）。
    fn group_key(&self) -> &str {
        let key = self.workspace_key.trim();
        if key.is_empty() {
            self.workspace.trim()
        } else {
            key
        }
    }

    /// 列表分组哈希：优先对齐同一工作区已有的旧目录树桶名（`md5(工作区路径)`），
    /// 没有可匹配的旧桶时才回落到新版稳定哈希（FNV）；否则同一项目会被
    /// `buildGroups` 按 `workspaceHash` 拆成两个同名分组。
    pub(crate) fn workspace_hash(&self, existing_buckets: &BTreeSet<String>) -> String {
        if let Some(bucket) = self.matching_history_bucket(existing_buckets) {
            return bucket;
        }
        let key = self.group_key();
        if key.is_empty() {
            stable_workspace_hash("unknown")
        } else {
            stable_workspace_hash(key)
        }
    }

    fn matching_history_bucket(&self, existing_buckets: &BTreeSet<String>) -> Option<String> {
        if existing_buckets.is_empty() {
            return None;
        }
        for input in self.hash_path_inputs() {
            let digest = format!("{:x}", md5::compute(input.as_bytes()));
            if existing_buckets.contains(&digest) {
                return Some(digest);
            }
        }
        None
    }

    /// 旧目录树桶名可能对应的路径写法：`workspace_key` 解出的本机路径与 `workspace`
    /// 原始路径，各扩出大小写 / 斜杠方向 / 双斜杠变体（与 `workspace_names` 的反查口径
    /// 同源，但多覆盖小写正斜杠组合，实测旧桶会按它哈希）。
    fn hash_path_inputs(&self) -> Vec<String> {
        let mut bases: Vec<String> = Vec::new();
        if let Some(path) = local_path_of_workspace_key(&self.workspace_key) {
            bases.push(path);
        }
        let raw = self.workspace.trim();
        if !raw.is_empty() {
            bases.push(raw.to_string());
        }
        let mut inputs: Vec<String> = Vec::new();
        for base in bases {
            let lowered = base.to_lowercase();
            let forward = base.replace('\\', "/");
            let lowered_forward = lowered.replace('\\', "/");
            let backslash = base.replace('/', "\\");
            let lowered_backslash = lowered.replace('/', "\\");
            let double_forward = base.replace('\\', "//");
            let lowered_double_forward = lowered.replace('\\', "//");
            for variant in [
                base,
                lowered,
                forward,
                lowered_forward,
                backslash,
                lowered_backslash,
                double_forward,
                lowered_double_forward,
            ] {
                if !variant.is_empty() && !inputs.contains(&variant) {
                    inputs.push(variant);
                }
            }
        }
        inputs
    }

    /// 合并进旧目录树列表载荷的行形状（附加 `store: "db"`）。
    pub(crate) fn to_list_value(
        &self,
        has_history: bool,
        existing_buckets: &BTreeSet<String>,
    ) -> Value {
        let mut row = json!({
            "id": self.id,
            "workspaceHash": self.workspace_hash(existing_buckets),
            "title": self.title,
            "updatedAt": self.updated_at,
            "type": self.conv_type,
            "hasHistory": has_history,
            "store": STORE_DB,
        });
        if let Some(name) = &self.workspace_name {
            row["workspaceName"] = json!(name);
        }
        row
    }
}

/// `workspace_key`（`uri-v1:file:///...` / `file:///...`）→ 本机路径（Windows 盘符路径）。
fn local_path_of_workspace_key(key: &str) -> Option<String> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rest = trimmed
        .strip_prefix("uri-v1:")
        .or_else(|| trimmed.strip_prefix("uri:"))
        .unwrap_or(trimmed);
    super::workspace_names::uri_to_local_path(rest)
}

/// 某账号旧目录树里现有工作区桶目录名（`history/<md5(工作区)>` 的 32 位 hex）。
pub(crate) fn history_bucket_names(
    spec: SessionStoreSpec,
    root: &Path,
    uid: &str,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if spec != VSCODE_STORE || !is_safe_uid(uid) {
        return out;
    }
    for scope in history_scopes_in(spec, root, uid) {
        let Ok(entries) = std::fs::read_dir(&scope.history_root) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if is_hex32(&name) {
                out.insert(name);
            }
        }
    }
    out
}

pub(crate) fn open_read_only(path: &Path) -> Option<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(BUSY_TIMEOUT);
    Some(conn)
}

pub(crate) fn has_table(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![name],
        |row| row.get::<_, i64>(0),
    )
    .map(|count| count > 0)
    .unwrap_or(false)
}

fn has_column(conn: &Connection, table: &str, column: &str) -> bool {
    conn.prepare(&format!("PRAGMA table_info({table})"))
        .and_then(|mut statement| {
            let names = statement.query_map([], |row| row.get::<_, String>(1))?;
            Ok(names.flatten().any(|name| name == column))
        })
        .unwrap_or(false)
}

/// 插件 5.x 会话库中「明确 Gone」的会话 id 集合（只读）。
///
/// 口径与 IDE 通道 `SessionRowState::Gone`（#149/#153）一致：只认行级正向证据——
/// 同 id 行已删除 / 已归档，或归属已变成别的账号；查无此行、缺库 / 缺表 / 查询失败
/// 都返回空（交回旧目录树判断，不误删尚未迁移的旧会话）。
pub(crate) fn gone_session_ids_in(db: &Path, uid: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if !is_safe_uid(uid) || !db.is_file() {
        return out;
    }
    let Some(conn) = open_read_only(db) else {
        return out;
    };
    if !has_table(&conn, "conversations") {
        return out;
    }
    let mut conditions: Vec<&str> = Vec::new();
    if has_column(&conn, "conversations", "deleted_at") {
        conditions.push("COALESCE(deleted_at, 0) != 0");
    }
    if has_column(&conn, "conversations", "archived_at") {
        conditions.push("COALESCE(archived_at, 0) != 0");
    }
    if has_column(&conn, "conversations", "user_id") {
        conditions.push("(user_id IS NOT NULL AND TRIM(user_id) != '' AND user_id != ?1)");
    }
    if conditions.is_empty() {
        return out;
    }
    let sql = format!(
        "SELECT id FROM conversations WHERE {}",
        conditions.join(" OR ")
    );
    let Ok(mut statement) = conn.prepare(&sql) else {
        return out;
    };
    let Ok(rows) = statement.query_map(params![uid], |row| row.get::<_, String>(0)) else {
        return out;
    };
    for id in rows.flatten() {
        if is_safe_conversation_id(&id) {
            out.insert(id);
        }
    }
    out
}

/// 读取某账号的插件 5.x 会话库行（只读；缺库 / 缺表 / 查询失败一律返回空表）。
///
/// - 只取 `user_id = uid` 且未删除 / 未归档的行；
/// - 缺列（旧 schema）时对应字段回退空串 / 0，而不是整次查询失败；
/// - 会话 id 形态同时接受 UUID 与 32 位 hex（`cbc` 32-hex 行是 4.x 会话转入 5.x 的实测形态）。
pub(crate) fn load_rows_in(db: &Path, uid: &str) -> Vec<PluginDbRow> {
    if !is_safe_uid(uid) || !db.is_file() {
        return Vec::new();
    }
    let Some(conn) = open_read_only(db) else {
        return Vec::new();
    };
    if !has_table(&conn, "conversations")
        || !has_column(&conn, "conversations", "id")
        || !has_column(&conn, "conversations", "user_id")
    {
        return Vec::new();
    }
    let label = match (
        has_column(&conn, "conversations", "custom_title"),
        has_column(&conn, "conversations", "title"),
    ) {
        (true, true) => "COALESCE(NULLIF(custom_title, ''), NULLIF(title, ''), '(无标题)')",
        (true, false) => "COALESCE(NULLIF(custom_title, ''), '(无标题)')",
        (false, true) => "COALESCE(NULLIF(title, ''), '(无标题)')",
        (false, false) => "'(无标题)'",
    };
    let workspace_key = if has_column(&conn, "conversations", "workspace_key") {
        "COALESCE(workspace_key, '')"
    } else {
        "''"
    };
    let workspace = if has_column(&conn, "conversations", "workspace") {
        "COALESCE(workspace, '')"
    } else {
        "''"
    };
    let workspace_display_name = if has_column(&conn, "conversations", "workspace_display_name") {
        "COALESCE(workspace_display_name, '')"
    } else {
        "''"
    };
    let updated = match (
        has_column(&conn, "conversations", "last_message_at"),
        has_column(&conn, "conversations", "created_at"),
    ) {
        (true, true) => "COALESCE(last_message_at, created_at, 0)",
        (true, false) => "COALESCE(last_message_at, 0)",
        (false, true) => "COALESCE(created_at, 0)",
        (false, false) => "0",
    };
    let conv_type = if has_column(&conn, "conversations", "type") {
        "COALESCE(type, '')"
    } else {
        "''"
    };
    let provider = if has_column(&conn, "conversations", "runtime_provider") {
        "COALESCE(runtime_provider, '')"
    } else {
        "''"
    };
    let mut filters = vec!["user_id = ?1".to_string()];
    if has_column(&conn, "conversations", "deleted_at") {
        filters.push("COALESCE(deleted_at, 0) = 0".to_string());
    }
    if has_column(&conn, "conversations", "archived_at") {
        filters.push("COALESCE(archived_at, 0) = 0".to_string());
    }
    let sql = format!(
        "SELECT id, {label}, {workspace_key}, {workspace}, {workspace_display_name}, \
                {updated}, {conv_type}, {provider} \
         FROM conversations WHERE {}",
        filters.join(" AND ")
    );
    let Ok(mut statement) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(rows) = statement.query_map(params![uid], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, i64>(5)?,
            row.get::<_, String>(6)?,
            row.get::<_, String>(7)?,
        ))
    }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for row in rows.flatten() {
        let (id, label, workspace_key, workspace, display_name, updated, conv_type, provider) = row;
        if !is_safe_conversation_id(&id) {
            continue;
        }
        let title = label.trim();
        let title = if title.is_empty() {
            "(无标题)"
        } else {
            title
        };
        let ws_key = workspace_key.trim().to_string();
        let ws = workspace.trim().to_string();
        out.push(PluginDbRow {
            id,
            title: title.to_string(),
            workspace_name: resolve_workspace_name(&display_name, &ws),
            workspace_key: ws_key,
            workspace: ws,
            updated_at: updated.max(0),
            conv_type,
            runtime_provider: provider,
        });
    }
    out
}

/// 展示用工作区分组名：优先库里的 `workspace_display_name`（排除客户端自动生成的临时名），
/// 否则回退 `workspace` 路径的最后一段（不拿未解码的 `uri-v1:...` 冒充路径）。
fn resolve_workspace_name(display_name: &str, workspace: &str) -> Option<String> {
    let display = display_name.trim();
    if !display.is_empty() && !is_generated_workspace_name(display) {
        return Some(display.to_string());
    }
    let path = workspace.trim().trim_end_matches(['/', '\\']);
    if path.is_empty() {
        return None;
    }
    let segment = path.rsplit(['/', '\\']).next().unwrap_or("").trim();
    if segment.is_empty() || is_generated_workspace_name(segment) {
        None
    } else {
        Some(segment.to_string())
    }
}
