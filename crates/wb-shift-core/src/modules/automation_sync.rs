//! 切号时的 WorkBuddy「自动化」定时任务：只读提示 + 可选同步（默认关闭）。
//!
//! 背景（上游 issue #150）：定时任务按 `owner_user_id` 绑账号，切号后原账号的任务不再
//! 执行且界面没有提示，容易漏签。本模块只做两件事：
//!
//! 1. **提示**（P0，只读）：数出当前账号有几个启用的任务，交给切号弹窗展示；
//! 2. **同步**（P1，默认关闭）：把简单任务复制给目标账号，并把源任务改成 `PAUSED`（不删）。
//!
//! 明确不做：不复制 `automation_runs` 历史、不复制 `automation_runtime_state`、不删除源
//! 任务、不修改目标账号已有任务、不伪造 `next_run_at`（复制时写 NULL，由客户端按 rrule 重算）。
//!
//! `next_run_at` 的受控实验结论（2026-11-20 实测本机 `~/.workbuddy/workbuddy.db`）：
//! 12 条未删除任务**全部** `next_run_at IS NULL`，其中 10 条是 `ACTIVE`，客户端照常把它们
//! 展示为启用并由本地调度器按 `rrule` 计算下次时间——因此复制写 NULL 是客户端自身状态，
//! 不是伪造值。本次会话无法等到定时触发，故「到点能执行」一项标 partial。

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{json, Value};

use crate::modules::session::{workbuddy_db_path, SessionPaths};
use crate::modules::variant::WbVariant;

/// 设置的落盘文件（与 `auto_checkin_config.json` 同级）。
const CONFIG_FILE: &str = "automation_sync_config.json";
/// 同步前备份的根目录（相对 store_root）；与 `backups/` 保留策略一致。
const BACKUP_DIR: &str = "backups/automation-sync";

/// 一条启用中的任务（提示用）。
pub struct ActiveTask {
    pub id: String,
    pub name: String,
}

/// 读取设置；文件缺失/损坏一律按「关闭」处理（默认关闭是决策要求）。
pub fn is_enabled(paths: &SessionPaths) -> bool {
    let path = paths.store_root.join(CONFIG_FILE);
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|value| value.get("enabled").and_then(Value::as_bool))
        .unwrap_or(false)
}

/// 写设置。只改 `enabled` 一个键，其它键（未来扩展）原样保留。
pub fn set_enabled(paths: &SessionPaths, enabled: bool) -> Result<(), String> {
    std::fs::create_dir_all(&paths.store_root)
        .map_err(|error| format!("设置目录创建失败：{error}"))?;
    let path = paths.store_root.join(CONFIG_FILE);
    let mut value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or_else(|| json!({}));
    if !value.is_object() {
        value = json!({});
    }
    value["enabled"] = json!(enabled);
    let text = serde_json::to_string_pretty(&value).map_err(|error| error.to_string())?;
    std::fs::write(&path, format!("{text}\n")).map_err(|error| format!("设置保存失败：{error}"))
}

fn open_db(db: &Path) -> Option<Connection> {
    let conn = Connection::open(db).ok()?;
    let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
    Some(conn)
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |row| row.get::<_, i64>(0),
    )
    .unwrap_or(0)
        == 1
}

fn column_exists(conn: &Connection, table: &str, column: &str) -> bool {
    let Ok(mut stmt) = conn.prepare(&format!("PRAGMA table_info({table})")) else {
        return false;
    };
    let Ok(mut rows) = stmt.query_map([], |row| row.get::<_, String>(1)) else {
        return false;
    };
    rows.any(|name| name.is_ok_and(|name| name == column))
}

/// 当前账号启用中的任务（`deleted_at IS NULL AND status='ACTIVE'`），按创建时间排序。
fn active_tasks_at(conn: &Connection, uid: &str) -> Vec<ActiveTask> {
    if !table_exists(conn, "automations") || !column_exists(conn, "automations", "owner_user_id") {
        return Vec::new();
    }
    let deleted = if column_exists(conn, "automations", "deleted_at") {
        "AND deleted_at IS NULL"
    } else {
        ""
    };
    let sql = format!(
        "SELECT id, COALESCE(name, '未命名任务') FROM automations \
         WHERE owner_user_id = ?1 AND status = 'ACTIVE' {deleted} ORDER BY created_at"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([uid], |row| {
        Ok(ActiveTask {
            id: row.get(0)?,
            name: row.get(1)?,
        })
    }) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

/// 当前账号名下未删除且 ACTIVE/PAUSED 的任务（id, name, status），按创建时间升序。
fn all_tasks_at(conn: &Connection, uid: &str) -> Vec<(String, String, String)> {
    if !table_exists(conn, "automations") || !column_exists(conn, "automations", "owner_user_id") {
        return Vec::new();
    }
    let deleted = if column_exists(conn, "automations", "deleted_at") {
        "AND deleted_at IS NULL"
    } else {
        ""
    };
    let sql = format!(
        "SELECT id, COALESCE(name, '未命名任务'), COALESCE(status, '') FROM automations \
         WHERE owner_user_id = ?1 AND status IN ('ACTIVE', 'PAUSED') {deleted} \
         ORDER BY created_at ASC"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([uid], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    }) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

/// 切号弹窗用：当前账号的任务摘要（只读，不写库）。
///
/// 返回 `{ count, names: [最多 5 条启用任务名], enabled, tasks: [{id, name, status}] }`；
/// `count` 仍是启用任务数，`tasks` 额外给出暂停任务，供切号弹窗勾选。
pub fn summary(uid: &str, variant: WbVariant) -> Value {
    let paths = SessionPaths::for_variant(variant);
    let tasks = open_db(&paths.workbuddy_db())
        .map(|conn| all_tasks_at(&conn, uid))
        .unwrap_or_default();
    let active_names: Vec<String> = tasks
        .iter()
        .filter(|(_, _, status)| status == "ACTIVE")
        .map(|(_, name, _)| name.clone())
        .collect();
    let task_list: Vec<Value> = tasks
        .iter()
        .map(|(id, name, status)| json!({"id": id, "name": name, "status": status}))
        .collect();
    json!({
        "count": active_names.len(),
        "names": active_names.iter().take(5).cloned().collect::<Vec<_>>(),
        "enabled": is_enabled(&paths),
        "tasks": task_list,
    })
}

/// 切号弹窗用（自动判定档位）：查当前登录账号在两个档位里各自的任务，
/// 取 `tasks` 非空的档位（只看 `count>0` 会让「只有暂停任务」的账号看不到勾选列表）；
/// 两档都没有任务则统一返回空结果。
///
/// 为什么要自动判档：前端手上的 `variant` 是**目标账号**的档位，而任务属于**源账号**
/// （当前登录），两者可能不同档；让 core 按 uid 去两个库各查一次最省事也最准。
pub fn summary_any(uid: &str) -> Value {
    let empty = || json!({ "count": 0, "names": [], "enabled": false, "tasks": [] });
    if uid.trim().is_empty() {
        return empty();
    }
    for variant in [WbVariant::Cn, WbVariant::Ai] {
        let value = summary(uid, variant);
        if value["tasks"]
            .as_array()
            .is_some_and(|tasks| !tasks.is_empty())
        {
            return value;
        }
    }
    empty()
}

/// 同步结果（`SwitchResult.automationSync`）。
fn report(
    ok: bool,
    backup: Option<String>,
    copied: Vec<Value>,
    paused: Vec<Value>,
    skipped: Vec<Value>,
    error: Option<String>,
) -> Value {
    let mut value = json!({
        "ok": ok,
        "copied": copied,
        "paused": paused,
        "skipped": skipped,
    });
    if let Some(backup) = backup {
        value["backup"] = json!(backup);
    }
    if let Some(error) = error {
        value["error"] = json!(error);
        value["ok"] = json!(false);
    }
    value
}

fn text_column(row: &[(String, rusqlite::types::Value)], column: &str) -> Option<String> {
    let (_, value) = row.iter().find(|(name, _)| name == column)?;
    match value {
        rusqlite::types::Value::Text(text) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        _ => None,
    }
}

/// 时间戳列：兼容旧版整数（秒/毫秒都认）与 WorkBuddy 5.13.1 的 TEXT（RFC3339 /
/// `YYYY-MM-DD HH:MM:SS`）。解析失败返回 `None`（调用方按「不过期」照常复制）。
fn timestamp_ms_column(row: &[(String, rusqlite::types::Value)], column: &str) -> Option<i64> {
    let (_, value) = row.iter().find(|(name, _)| name == column)?;
    match value {
        rusqlite::types::Value::Integer(n) => {
            if *n <= 0 {
                None
            } else if *n < 100_000_000_000 {
                Some(n.saturating_mul(1000))
            } else {
                Some(*n)
            }
        }
        rusqlite::types::Value::Text(text) => {
            let trimmed = text.trim();
            if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(trimmed) {
                return Some(parsed.timestamp_millis());
            }
            chrono::NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S")
                .ok()
                .map(|d| d.and_utc().timestamp_millis())
        }
        _ => None,
    }
}

fn read_row(conn: &Connection, id: &str) -> Option<Vec<(String, rusqlite::types::Value)>> {
    let mut stmt = conn
        .prepare("SELECT * FROM automations WHERE id = ?1")
        .ok()?;
    let cols: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let mut rows = stmt.query([id]).ok()?;
    let row = rows.next().ok()??;
    let mut values = Vec::with_capacity(cols.len());
    for (index, column) in cols.into_iter().enumerate() {
        let value = row
            .get::<_, rusqlite::types::Value>(index)
            .unwrap_or(rusqlite::types::Value::Null);
        values.push((column, value));
    }
    Some(values)
}

/// 参考列名（v1 复制范围）：这些列在目标表存在时原样搬运。
const COPY_COLUMNS: &[&str] = &[
    "name",
    "prompt",
    "cwds",
    "workspace_scope",
    "schedule_type",
    "rrule",
    "scheduled_at",
    "valid_from",
    "valid_until",
    "expert_id",
    "model_id",
    "model_is_thinking",
    "context_window",
    "reasoning_effort",
    "permission_mode",
    "push_enabled",
    "push_channel",
    "push_target",
    // WorkBuddy 5.13.1 实际存在的列（旧版没有时 insert_copy 会自动跳过）。
    "push_to_wechat",
    "push_to_wecom_bot",
    "wecom_bot_source",
    "wecom_bot_chat_id",
    "expert_marketplace",
    "plugin_ids_json",
];

/// 复制时**不搬**的列：身份、归属、调度状态与时间戳一律由本模块重写。
const RESET_COLUMNS: &[&str] = &[
    "id",
    "owner_user_id",
    "owner_status",
    "owner_source",
    "status",
    "next_run_at",
    "last_run_at",
    "created_at",
    "updated_at",
    "deleted_at",
];

/// 一条任务是否属于「v1 可复制」的简单任务。
///
/// 允许 `expert_id`（实测 11 个账号的 `marketExpertId` 全一致、与账号无关，本机 9/12 属此类，
/// 决策要求照搬）；`skills_json` / `connector_ids_json` / `space_id` 非空则**只提示不复制**
/// ——这些引用在目标账号下大概率不存在，复制过去只会让任务静默失败。
fn simple_task_reason(row: &[(String, rusqlite::types::Value)]) -> Option<String> {
    let non_empty = |column: &str| -> bool {
        match text_column(row, column) {
            Some(text) => {
                let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
                !matches!(compact.as_str(), "" | "[]" | "null" | "{}")
            }
            None => false,
        }
    };
    if non_empty("skills_json") {
        return Some("任务引用了技能，v1 不复制".to_string());
    }
    if non_empty("connector_ids_json") {
        return Some("任务引用了连接器，v1 不复制".to_string());
    }
    if non_empty("plugin_ids_json") {
        return Some("任务引用了插件，v1 不复制".to_string());
    }
    if text_column(row, "space_id").is_some() {
        return Some("任务绑定了项目空间，v1 不复制".to_string());
    }
    None
}

/// 把 `automations` 一致备份到 `backups/automation-sync/<时间戳>/workbuddy.db`。
///
/// 用 `VACUUM INTO` 而不是文件拷贝：活动库带 `-wal`，直接拷主文件会拿到不一致快照。
fn backup_db(conn: &Connection, store_root: &Path) -> Result<PathBuf, String> {
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S%.3f").to_string();
    let dir = store_root.join(BACKUP_DIR).join(&stamp);
    std::fs::create_dir_all(&dir).map_err(|error| format!("备份目录创建失败：{error}"))?;
    let target = dir.join("workbuddy.db");
    let path = target.to_string_lossy().to_string();
    conn.execute("VACUUM INTO ?1", [path])
        .map_err(|error| format!("自动化任务备份失败：{error}"))?;
    Ok(target)
}

/// 同步入口：把 `source_uid` 的启用任务复制给 `target_uid`，并把源任务改成 `PAUSED`。
///
/// 调用方只在 `restart = true`（客户端已关闭）且设置开启时调用。返回报告，**不抛错**
/// 也不阻断认证切换：失败时 `ok=false` + `error`，与会话复制「失败进报告」的口径一致。
pub fn sync(source_uid: &str, target_uid: &str, variant: WbVariant) -> Value {
    sync_selected(source_uid, target_uid, variant, None)
}

/// [`sync`] 的带勾选集合版本：`selected = None` 保持旧行为（全部 ACTIVE）；
/// `Some(ids)` 只处理指定任务（可含 PAUSED，按传入顺序去重；空数组 = 本次不处理任何任务）。
pub fn sync_selected(
    source_uid: &str,
    target_uid: &str,
    variant: WbVariant,
    selected: Option<&[String]>,
) -> Value {
    sync_selected_with(source_uid, target_uid, variant, selected, false)
}

/// [`sync_selected`] 的可选覆盖版本：`overwrite_enabled_same_name = true` 时，目标账号已有的
/// 同名**启用**任务按 [`COPY_COLUMNS`] 被来源配置覆盖（保留目标行 id / 归属 / 创建时间），
/// 而不是跳过。默认 `false` 与旧行为逐字一致。
pub fn sync_selected_with(
    source_uid: &str,
    target_uid: &str,
    variant: WbVariant,
    selected: Option<&[String]>,
    overwrite_enabled_same_name: bool,
) -> Value {
    let paths = SessionPaths::for_variant(variant);
    sync_at_with(
        &paths.store_root,
        &paths.workbuddy_db(),
        source_uid,
        target_uid,
        selected,
        overwrite_enabled_same_name,
    )
}

/// [`sync_selected`] 的可注入实现（单测用临时库，不触碰真实 `~/.workbuddy`）。
pub fn sync_at(store_root: &Path, db: &Path, source_uid: &str, target_uid: &str) -> Value {
    sync_at_selected(store_root, db, source_uid, target_uid, None)
}

/// [`sync_at`] 的带勾选集合版本。
pub fn sync_at_selected(
    store_root: &Path,
    db: &Path,
    source_uid: &str,
    target_uid: &str,
    selected: Option<&[String]>,
) -> Value {
    sync_at_with(store_root, db, source_uid, target_uid, selected, false)
}

/// [`sync_at_selected`] 的可选覆盖版本（注入路径便于单测）。
pub fn sync_at_with(
    store_root: &Path,
    db: &Path,
    source_uid: &str,
    target_uid: &str,
    selected: Option<&[String]>,
    overwrite_enabled_same_name: bool,
) -> Value {
    if source_uid.trim().is_empty() || target_uid.trim().is_empty() {
        return report(
            false,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Some("缺少账号 uid，未同步自动化任务".to_string()),
        );
    }
    if source_uid == target_uid {
        return report(false, None, Vec::new(), Vec::new(), Vec::new(), None);
    }
    if matches!(selected, Some(ids) if ids.is_empty()) {
        // 空勾选集合 = 本次不处理任何任务（不读库、不备份、不写库）。
        return report(true, None, Vec::new(), Vec::new(), Vec::new(), None);
    }
    let Some(mut conn) = open_db(db) else {
        return report(
            false,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Some("自动化任务数据无法打开".to_string()),
        );
    };
    if !table_exists(&conn, "automations") {
        return report(
            false,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Some("当前 WorkBuddy 版本不支持自动化同步（缺少 automations 表）".to_string()),
        );
    }
    // 待处理任务按调用顺序排列；勾选中找不到的 id 直接记跳过，不打断其它任务。
    let mut plan: Vec<PlanEntry> = Vec::new();
    match selected {
        None => {
            for task in active_tasks_at(&conn, source_uid) {
                plan.push(PlanEntry::Task(SelectedTask {
                    id: task.id,
                    name: task.name,
                    status: "ACTIVE".to_string(),
                }));
            }
        }
        Some(ids) => {
            let mut seen = std::collections::HashSet::new();
            for id in ids {
                if !seen.insert(id.as_str()) {
                    continue;
                }
                match selected_task_at(&conn, source_uid, id) {
                    Some(task) => plan.push(PlanEntry::Task(task)),
                    None => plan.push(PlanEntry::Missing(json!({
                        "name": id,
                        "reason": "任务不存在或不属于当前账号"
                    }))),
                }
            }
        }
    }
    if !plan.iter().any(|entry| matches!(entry, PlanEntry::Task(_))) {
        let skipped: Vec<Value> = plan
            .into_iter()
            .filter_map(|entry| match entry {
                PlanEntry::Missing(item) => Some(item),
                PlanEntry::Task(_) => None,
            })
            .collect();
        return report(true, None, Vec::new(), Vec::new(), skipped, None);
    }
    // 备份先于任何写入：备份不可信就零写入。
    let backup = match backup_db(&conn, store_root) {
        Ok(path) => path,
        Err(error) => return report(false, None, Vec::new(), Vec::new(), Vec::new(), Some(error)),
    };
    let backup_text = backup.to_string_lossy().to_string();

    let mut copied: Vec<Value> = Vec::new();
    let mut paused: Vec<Value> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    let mut updated: Vec<Value> = Vec::new();
    let targets = column_names(&conn, "automations");
    let now = now_ms();

    let tx = match conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) {
        Ok(tx) => tx,
        Err(error) => {
            return report(
                false,
                Some(backup_text),
                copied,
                paused,
                skipped,
                Some(format!("自动化任务同步失败：{error}")),
            )
        }
    };
    for slot in &plan {
        let task = match slot {
            PlanEntry::Missing(item) => {
                skipped.push(item.clone());
                continue;
            }
            PlanEntry::Task(task) => task,
        };
        let Some(row) = read_row(&tx, &task.id) else {
            skipped.push(json!({"name": task.name, "reason": "任务已不存在"}));
            continue;
        };
        if let Some(reason) = simple_task_reason(&row) {
            skipped.push(json!({"name": task.name, "reason": reason}));
            continue;
        }
        // once 且时间已过 / valid_until 已过：复制过去也不会执行。
        if let Some(due) = timestamp_ms_column(&row, "scheduled_at") {
            if text_column(&row, "schedule_type").as_deref() == Some("once") && due < now {
                skipped.push(json!({"name": task.name, "reason": "一次性任务已过执行时间"}));
                continue;
            }
        }
        if let Some(until) = timestamp_ms_column(&row, "valid_until") {
            if until < now {
                skipped.push(json!({"name": task.name, "reason": "任务已过有效期"}));
                continue;
            }
        }
        let duplicate = target_same_name_state(&tx, target_uid, &task.name);
        if task.status == "PAUSED" {
            // 暂停任务按暂停状态复制；目标只要已有同名（任意状态）就不动。
            if duplicate.exists {
                skipped.push(json!({"name": task.name, "reason": "目标账号已有同名任务"}));
                continue;
            }
            match insert_copy(&tx, &row, &targets, target_uid, now, "PAUSED") {
                Ok(new_id) => copied.push(json!({"id": new_id, "name": task.name})),
                Err(error) => {
                    drop(tx);
                    return report(
                        false,
                        Some(backup_text),
                        Vec::new(),
                        Vec::new(),
                        skipped,
                        Some(error),
                    );
                }
            }
            continue;
        }
        // 源任务 ACTIVE。
        if duplicate.has_active {
            // 默认保持旧行为：跳过并提示目标已有同名启用任务。
            // 仅在用户显式勾选「同时更新同名启用任务」时，才按 COPY_COLUMNS 覆盖目标那条启用行。
            let overwrite_target = if overwrite_enabled_same_name {
                duplicate.active_id.as_deref()
            } else {
                None
            };
            let Some(target_id) = overwrite_target else {
                skipped.push(json!({"name": task.name, "reason": "目标账号已有同名启用任务"}));
                continue;
            };
            if let Err(error) = overwrite_existing(&tx, &row, &targets, target_id, target_uid, now)
            {
                // 单条失败整批回滚：已覆盖的行随事务一起回滚，源任务保持 ACTIVE。
                drop(tx);
                return report(
                    false,
                    Some(backup_text),
                    Vec::new(),
                    Vec::new(),
                    skipped,
                    Some(error),
                );
            }
            updated.push(json!({"id": target_id, "name": task.name}));
        } else {
            let copy_result = if let Some(target_id) = duplicate.paused_id.as_deref() {
                // 目标有同名暂停任务 → 复用该行（恢复启用并覆盖配置），解决往返切号全跳过。
                resume_existing(&tx, &row, &targets, target_id, target_uid, now)
                    .map(|()| (target_id.to_string(), true))
            } else {
                insert_copy(&tx, &row, &targets, target_uid, now, "ACTIVE")
                    .map(|new_id| (new_id, false))
            };
            match copy_result {
                Ok((target_id, resumed)) => {
                    let mut item = json!({"id": target_id, "name": task.name});
                    if resumed {
                        item["resumed"] = json!(true);
                    }
                    copied.push(item);
                }
                Err(error) => {
                    // 单条失败整批回滚：宁可一条都不复制，也不要半个批次。
                    drop(tx);
                    return report(
                        false,
                        Some(backup_text),
                        Vec::new(),
                        Vec::new(),
                        skipped,
                        Some(error),
                    );
                }
            }
        }
        if tx
            .execute(
                "UPDATE automations SET status = 'PAUSED', updated_at = ?1 WHERE id = ?2",
                rusqlite::params![now, task.id],
            )
            .is_ok()
        {
            paused.push(json!({"id": task.id, "name": task.name}));
        }
    }
    if let Err(error) = tx.commit() {
        return report(
            false,
            Some(backup_text),
            Vec::new(),
            Vec::new(),
            skipped,
            Some(format!("自动化任务同步失败：{error}")),
        );
    }
    let mut out = report(true, Some(backup_text), copied, paused, skipped, None);
    // 只有真正覆盖了同名启用任务才出现 `updated` 键；未勾选/无覆盖时输出与旧版逐字节一致。
    if !updated.is_empty() {
        out["updated"] = json!(updated);
    }
    out
}

/// 勾选集合里的一条任务（`status` 取源任务当前状态：ACTIVE / PAUSED）。
struct SelectedTask {
    id: String,
    name: String,
    status: String,
}

/// 同步计划的一项：要处理的任务，或勾选里查不到的 id（按顺序并入 skipped 报告）。
enum PlanEntry {
    Task(SelectedTask),
    Missing(Value),
}

/// 按 id 取源账号名下未删除且 ACTIVE/PAUSED 的任务；不属于源账号或不存在返回 `None`。
fn selected_task_at(conn: &Connection, source_uid: &str, id: &str) -> Option<SelectedTask> {
    conn.query_row(
        "SELECT id, COALESCE(name, '未命名任务'), status FROM automations \
         WHERE id = ?1 AND owner_user_id = ?2 AND deleted_at IS NULL \
         AND status IN ('ACTIVE', 'PAUSED')",
        rusqlite::params![id, source_uid],
        |row| {
            Ok(SelectedTask {
                id: row.get(0)?,
                name: row.get(1)?,
                status: row.get(2)?,
            })
        },
    )
    .ok()
}

/// 目标账号下同名未删除任务的状态分布。
struct SameNameState {
    exists: bool,
    has_active: bool,
    /// 首个同名启用行的 id（`overwrite_enabled_same_name` 时仅覆盖这一条）。
    active_id: Option<String>,
    paused_id: Option<String>,
}

fn target_same_name_state(conn: &Connection, target_uid: &str, name: &str) -> SameNameState {
    let mut state = SameNameState {
        exists: false,
        has_active: false,
        active_id: None,
        paused_id: None,
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, status FROM automations WHERE owner_user_id = ?1 AND name = ?2 \
         AND deleted_at IS NULL ORDER BY created_at ASC",
    ) else {
        return state;
    };
    let Ok(rows) = stmt.query_map(rusqlite::params![target_uid, name], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
    }) else {
        return state;
    };
    for (id, status) in rows.flatten() {
        state.exists = true;
        if status.as_deref() == Some("ACTIVE") {
            state.has_active = true;
            if state.active_id.is_none() {
                state.active_id = Some(id);
            }
        } else if status.as_deref() == Some("PAUSED") && state.paused_id.is_none() {
            state.paused_id = Some(id);
        }
    }
    state
}

/// 复用目标账号已有的同名暂停任务：按 [`COPY_COLUMNS`] 覆盖配置并恢复 ACTIVE。
fn resume_existing(
    tx: &rusqlite::Transaction<'_>,
    source_row: &[(String, rusqlite::types::Value)],
    target_columns: &[String],
    target_id: &str,
    target_uid: &str,
    now: i64,
) -> Result<(), String> {
    let mut sets: Vec<String> = Vec::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();
    for column in target_columns {
        if RESET_COLUMNS.contains(&column.as_str()) || !COPY_COLUMNS.contains(&column.as_str()) {
            continue;
        }
        let Some((_, value)) = source_row.iter().find(|(name, _)| name == column) else {
            continue;
        };
        sets.push(format!("{column} = ?"));
        vals.push(value.clone());
    }
    for (column, value) in [
        ("status", rusqlite::types::Value::Text("ACTIVE".to_string())),
        ("next_run_at", rusqlite::types::Value::Null),
        ("last_run_at", rusqlite::types::Value::Null),
        ("updated_at", rusqlite::types::Value::Integer(now)),
    ] {
        if target_columns.iter().any(|name| name == column) {
            sets.push(format!("{column} = ?"));
            vals.push(value);
        }
    }
    let sql = format!(
        "UPDATE automations SET {} WHERE id = ? AND owner_user_id = ?",
        sets.join(", ")
    );
    let mut params: Vec<&rusqlite::types::Value> = vals.iter().collect();
    let id_value = rusqlite::types::Value::Text(target_id.to_string());
    let uid_value = rusqlite::types::Value::Text(target_uid.to_string());
    params.push(&id_value);
    params.push(&uid_value);
    tx.execute(&sql, rusqlite::params_from_iter(params))
        .map(|_| ())
        .map_err(|error| format!("自动化任务复用失败：{error}"))
}

/// 覆盖目标账号已有的同名启用任务：按 [`COPY_COLUMNS`] 写入来源配置，保留目标行 id、归属与
/// 创建时间，状态仍为 ACTIVE（`next_run_at` / `last_run_at` 清空，由重启后的客户端重新调度）。
fn overwrite_existing(
    tx: &rusqlite::Transaction<'_>,
    source_row: &[(String, rusqlite::types::Value)],
    target_columns: &[String],
    target_id: &str,
    target_uid: &str,
    now: i64,
) -> Result<(), String> {
    let mut sets: Vec<String> = Vec::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();
    for column in target_columns {
        if RESET_COLUMNS.contains(&column.as_str()) || !COPY_COLUMNS.contains(&column.as_str()) {
            continue;
        }
        let Some((_, value)) = source_row.iter().find(|(name, _)| name == column) else {
            continue;
        };
        sets.push(format!("{column} = ?"));
        vals.push(value.clone());
    }
    for (column, value) in [
        ("status", rusqlite::types::Value::Text("ACTIVE".to_string())),
        ("next_run_at", rusqlite::types::Value::Null),
        ("last_run_at", rusqlite::types::Value::Null),
        ("updated_at", rusqlite::types::Value::Integer(now)),
    ] {
        if target_columns.iter().any(|name| name == column) {
            sets.push(format!("{column} = ?"));
            vals.push(value);
        }
    }
    let sql = format!(
        "UPDATE automations SET {} WHERE id = ? AND owner_user_id = ?",
        sets.join(", ")
    );
    let mut params: Vec<&rusqlite::types::Value> = vals.iter().collect();
    let id_value = rusqlite::types::Value::Text(target_id.to_string());
    let uid_value = rusqlite::types::Value::Text(target_uid.to_string());
    params.push(&id_value);
    params.push(&uid_value);
    tx.execute(&sql, rusqlite::params_from_iter(params))
        .map(|_| ())
        .map_err(|error| format!("自动化任务覆盖失败：{error}"))
}

fn column_names(conn: &Connection, table: &str) -> Vec<String> {
    let Ok(stmt) = conn.prepare(&format!("SELECT * FROM {table} LIMIT 0")) else {
        return Vec::new();
    };
    stmt.column_names()
        .iter()
        .map(|name| name.to_string())
        .collect()
}

/// 按目标表列序写一条副本：只搬 [`COPY_COLUMNS`]，归属/调度/时间戳由本模块重写。
fn insert_copy(
    tx: &rusqlite::Transaction<'_>,
    source_row: &[(String, rusqlite::types::Value)],
    target_columns: &[String],
    target_uid: &str,
    now: i64,
    status: &str,
) -> Result<String, String> {
    let new_id = uuid::Uuid::new_v4().to_string();
    let mut cols: Vec<String> = Vec::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();
    for column in target_columns {
        if RESET_COLUMNS.contains(&column.as_str()) {
            continue;
        }
        if !COPY_COLUMNS.contains(&column.as_str()) {
            // 未登记的列不搬：避免把未来新增的账号相关列悄悄带过去。
            continue;
        }
        let Some((_, value)) = source_row.iter().find(|(name, _)| name == column) else {
            continue;
        };
        cols.push(column.clone());
        vals.push(value.clone());
    }
    // 归属与调度字段显式重写。
    let mut push = |column: &str, value: rusqlite::types::Value| {
        if target_columns.iter().any(|name| name == column) {
            cols.push(column.to_string());
            vals.push(value);
        }
    };
    push("id", rusqlite::types::Value::Text(new_id.clone()));
    push(
        "owner_user_id",
        rusqlite::types::Value::Text(target_uid.to_string()),
    );
    push(
        "owner_status",
        rusqlite::types::Value::Text("confirmed".to_string()),
    );
    push(
        "owner_source",
        rusqlite::types::Value::Text("created".to_string()),
    );
    push("status", rusqlite::types::Value::Text(status.to_string()));
    // next_run_at 写 NULL：客户端按 rrule 自行重算（受控实验见模块文档）。
    push("next_run_at", rusqlite::types::Value::Null);
    push("last_run_at", rusqlite::types::Value::Null);
    push("deleted_at", rusqlite::types::Value::Null);
    push("created_at", rusqlite::types::Value::Integer(now));
    push("updated_at", rusqlite::types::Value::Integer(now));
    let placeholders = cols.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
    let sql = format!(
        "INSERT INTO automations ({}) VALUES ({placeholders})",
        cols.join(", ")
    );
    let params: Vec<&rusqlite::types::Value> = vals.iter().collect();
    tx.execute(&sql, rusqlite::params_from_iter(params))
        .map_err(|error| format!("自动化任务复制失败：{error}"))?;
    Ok(new_id)
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// 测试/诊断用：直接按库文件统计（不碰真实路径）。
pub fn active_count_at(db: &Path, uid: &str) -> usize {
    open_db(db)
        .map(|conn| active_tasks_at(&conn, uid).len())
        .unwrap_or(0)
}

/// 测试用：库文件路径（保持与生产同一套 `workbuddy_db_path` 口径）。
pub fn db_path(variant: WbVariant) -> PathBuf {
    workbuddy_db_path(variant)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Env {
        root: PathBuf,
    }

    impl Env {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "wb_shift_automation_{}_{name}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&root).unwrap();
            let env = Env { root };
            env.schema();
            env
        }

        fn db(&self) -> PathBuf {
            self.root.join("workbuddy.db")
        }

        fn schema(&self) {
            let conn = Connection::open(self.db()).unwrap();
            conn.execute_batch(
                "CREATE TABLE automations (
                    id TEXT PRIMARY KEY,
                    owner_user_id TEXT NOT NULL,
                    name TEXT,
                    prompt TEXT,
                    cwds TEXT,
                    workspace_scope TEXT,
                    schedule_type TEXT,
                    rrule TEXT,
                    scheduled_at INTEGER,
                    valid_from INTEGER,
                    valid_until INTEGER,
                    next_run_at INTEGER,
                    last_run_at INTEGER,
                    status TEXT,
                    owner_status TEXT,
                    owner_source TEXT,
                    expert_id TEXT,
                    skills_json TEXT,
                    connector_ids_json TEXT,
                    space_id TEXT,
                    model_id TEXT,
                    created_at INTEGER,
                    updated_at INTEGER,
                    deleted_at INTEGER
                );",
            )
            .unwrap();
        }

        fn add(&self, id: &str, uid: &str, name: &str, status: &str) {
            let conn = Connection::open(self.db()).unwrap();
            conn.execute(
                "INSERT INTO automations (id, owner_user_id, name, schedule_type, rrule, status, \
                 owner_status, created_at, updated_at, skills_json, connector_ids_json) \
                 VALUES (?1, ?2, ?3, 'recurring', 'FREQ=DAILY;BYHOUR=9;BYMINUTE=0', ?4, \
                 'confirmed', 1, 1, '[]', '[]')",
                rusqlite::params![id, uid, name, status],
            )
            .unwrap();
        }

        fn set_space(&self, id: &str, space: &str) {
            let conn = Connection::open(self.db()).unwrap();
            conn.execute(
                "UPDATE automations SET space_id = ?1 WHERE id = ?2",
                rusqlite::params![space, id],
            )
            .unwrap();
        }

        /// WorkBuddy 5.13.1 真实库的 34 列 `automations` 表结构（来自本机真实库副本的
        /// `sqlite_master`，见 verify 证据 `real-schema.txt`）。
        fn new_5131(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "wb_shift_automation_5131_{}_{name}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&root).unwrap();
            let env = Env { root };
            let conn = Connection::open(env.db()).unwrap();
            conn.execute_batch(
                "CREATE TABLE automations (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    prompt TEXT NOT NULL,
                    status TEXT NOT NULL,
                    schedule_type TEXT NOT NULL DEFAULT 'recurring',
                    next_run_at INTEGER,
                    last_run_at INTEGER,
                    cwds TEXT NOT NULL DEFAULT '[]',
                    rrule TEXT NOT NULL DEFAULT '',
                    scheduled_at TEXT,
                    valid_from TEXT,
                    valid_until TEXT,
                    model_id TEXT,
                    model_is_thinking INTEGER NOT NULL DEFAULT 0,
                    push_to_wechat INTEGER NOT NULL DEFAULT 0,
                    owner_user_id TEXT,
                    owner_status TEXT NOT NULL DEFAULT 'legacy_unassigned',
                    owner_source TEXT,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    deleted_at INTEGER,
                    skills_json TEXT NOT NULL DEFAULT '[]',
                    expert_id TEXT,
                    expert_marketplace TEXT,
                    connector_ids_json TEXT NOT NULL DEFAULT '[]',
                    permission_mode TEXT,
                    push_to_wecom_bot INTEGER NOT NULL DEFAULT 0,
                    wecom_bot_source TEXT,
                    context_window INTEGER,
                    reasoning_effort TEXT,
                    workspace_scope TEXT,
                    wecom_bot_chat_id TEXT,
                    space_id TEXT,
                    plugin_ids_json TEXT NOT NULL DEFAULT '[]'
                );",
            )
            .unwrap();
            env
        }

        fn exec(&self, sql: &str) {
            Connection::open(self.db())
                .unwrap()
                .execute_batch(sql)
                .unwrap();
        }

        fn add_5131(&self, id: &str, uid: &str, name: &str, status: &str, schedule: &str) {
            let conn = Connection::open(self.db()).unwrap();
            conn.execute(
                "INSERT INTO automations (id, name, prompt, status, schedule_type, rrule, \
                 scheduled_at, owner_user_id, owner_status, created_at, updated_at) \
                 VALUES (?1, ?2, 'p', ?3, ?4, 'FREQ=DAILY;BYHOUR=9', NULL, ?5, 'confirmed', 1, 1)",
                rusqlite::params![id, name, status, schedule, uid],
            )
            .unwrap();
        }

        fn status_of(&self, id: &str) -> String {
            let conn = Connection::open(self.db()).unwrap();
            conn.query_row(
                "SELECT status FROM automations WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap()
        }

        fn rows_for(&self, uid: &str) -> Vec<String> {
            let conn = Connection::open(self.db()).unwrap();
            let mut stmt = conn
                .prepare("SELECT name FROM automations WHERE owner_user_id = ?1 ORDER BY name")
                .unwrap();
            stmt.query_map([uid], |row| row.get(0))
                .unwrap()
                .flatten()
                .collect()
        }

        fn ids_of(&self, uid: &str) -> Vec<String> {
            let conn = Connection::open(self.db()).unwrap();
            let mut stmt = conn
                .prepare(
                    "SELECT id FROM automations WHERE owner_user_id = ?1 ORDER BY created_at, id",
                )
                .unwrap();
            stmt.query_map([uid], |row| row.get(0))
                .unwrap()
                .flatten()
                .collect()
        }
    }

    impl Drop for Env {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// 只数「未删除 + ACTIVE」的任务。
    #[test]
    fn counts_only_active_and_alive() {
        let env = Env::new("count");
        env.add("a1", "uid-a", "每日新闻", "ACTIVE");
        env.add("a2", "uid-a", "已暂停", "PAUSED");
        env.add("a3", "uid-b", "别人的", "ACTIVE");
        assert_eq!(active_count_at(&env.db(), "uid-a"), 1);
        assert_eq!(active_count_at(&env.db(), "uid-b"), 1);
    }

    /// 复制简单任务 → 目标账号出现同名 ACTIVE、源任务变 PAUSED、next_run_at 为 NULL。
    #[test]
    fn copies_simple_tasks_and_pauses_source() {
        let env = Env::new("copy");
        env.add("a1", "uid-a", "每日新闻", "ACTIVE");
        env.add("a2", "uid-a", "周报", "ACTIVE");

        let report = sync_at(&env.root, &env.db(), "uid-a", "uid-b");
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["copied"].as_array().unwrap().len(), 2);
        assert_eq!(report["paused"].as_array().unwrap().len(), 2);
        assert_eq!(env.rows_for("uid-b"), vec!["周报", "每日新闻"]);
        assert_eq!(env.status_of("a1"), "PAUSED");
        assert_eq!(env.status_of("a2"), "PAUSED");

        let conn = Connection::open(env.db()).unwrap();
        let null_next: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM automations WHERE owner_user_id = 'uid-b' AND next_run_at IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(null_next, 2, "复制时 next_run_at 必须写 NULL");
        let backup = report["backup"].as_str().unwrap();
        assert!(Path::new(backup).is_file(), "备份不存在：{backup}");
    }

    /// 目标已有同名 → 跳过；带空间引用 → 跳过并写原因。
    #[test]
    fn skips_duplicates_and_unsupported_references() {
        let env = Env::new("skip");
        env.add("a1", "uid-a", "每日新闻", "ACTIVE");
        env.add("a2", "uid-b", "每日新闻", "ACTIVE");
        env.add("a3", "uid-a", "带空间", "ACTIVE");
        env.set_space("a3", "sp-1");

        let report = sync_at(&env.root, &env.db(), "uid-a", "uid-b");
        let skipped = report["skipped"].as_array().unwrap();
        assert_eq!(skipped.len(), 2, "{report}");
        let reasons: Vec<&str> = skipped
            .iter()
            .map(|item| item["reason"].as_str().unwrap())
            .collect();
        assert!(reasons.iter().any(|r| r.contains("同名")));
        assert!(reasons.iter().any(|r| r.contains("项目空间")));
        assert_eq!(env.status_of("a3"), "ACTIVE", "跳过项不得暂停源任务");
    }

    /// #115：默认不勾选保持「跳过同名启用任务」；显式勾选后才覆盖目标那条启用行
    /// （保留目标 id/归属/创建时间，清空调度时间，源任务照旧暂停），并输出 updated 回执。
    #[test]
    fn overwrite_enabled_same_name_requires_opt_in_and_preserves_target_identity() {
        let env = Env::new("overwrite");
        env.add("a1", "uid-a", "每日新闻", "ACTIVE");
        env.add("b1", "uid-b", "每日新闻", "ACTIVE");
        {
            let conn = Connection::open(env.db()).unwrap();
            conn.execute(
                "UPDATE automations SET prompt = '新配置', rrule = 'FREQ=DAILY;BYHOUR=10', updated_at = 10 WHERE id = 'a1'",
                [],
            )
            .unwrap();
            conn.execute(
                "UPDATE automations SET prompt = '旧配置', rrule = 'FREQ=DAILY;BYHOUR=8', created_at = 111, \
                 last_run_at = 999, next_run_at = 888, updated_at = 1 WHERE id = 'b1'",
                [],
            )
            .unwrap();
        }

        // 默认（不勾选）：与旧行为一致 —— 跳过同名启用任务，不产生 updated 键、目标不被改写。
        let report = sync_at(&env.root, &env.db(), "uid-a", "uid-b");
        assert_eq!(report["ok"], true, "{report}");
        assert!(report.get("updated").is_none(), "{report}");
        assert_eq!(env.status_of("a1"), "ACTIVE", "跳过时源任务不得暂停");
        {
            let conn = Connection::open(env.db()).unwrap();
            let (prompt, rrule): (String, String) = conn
                .query_row(
                    "SELECT prompt, rrule FROM automations WHERE id = 'b1'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(prompt, "旧配置");
            assert_eq!(rrule, "FREQ=DAILY;BYHOUR=8");
        }

        // 显式勾选覆盖：更新目标 b1 的配置，保留 id/归属/创建时间，清空 next/last run；源任务暂停。
        let report = sync_at_with(&env.root, &env.db(), "uid-a", "uid-b", None, true);
        assert_eq!(report["ok"], true, "{report}");
        let updated = report["updated"].as_array().unwrap();
        assert_eq!(updated.len(), 1, "{report}");
        assert_eq!(updated[0]["id"], "b1");
        assert_eq!(updated[0]["name"], "每日新闻");
        assert!(report["copied"].as_array().unwrap().is_empty(), "{report}");
        assert_eq!(report["paused"].as_array().unwrap().len(), 1, "{report}");
        assert_eq!(report["paused"][0]["id"], "a1");
        assert_eq!(env.status_of("a1"), "PAUSED");

        let conn = Connection::open(env.db()).unwrap();
        let (owner, prompt, rrule, status, created, next, last, schema): (
            String,
            String,
            String,
            String,
            i64,
            Option<i64>,
            Option<i64>,
            String,
        ) = conn
            .query_row(
                "SELECT owner_user_id, prompt, rrule, status, created_at, next_run_at, last_run_at, \
                 schedule_type FROM automations WHERE id = 'b1'",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(owner, "uid-b");
        assert_eq!(prompt, "新配置");
        assert_eq!(rrule, "FREQ=DAILY;BYHOUR=10");
        assert_eq!(status, "ACTIVE");
        assert_eq!(created, 111, "目标任务 ID 与创建时间必须保留");
        assert_eq!(next, None);
        assert_eq!(last, None);
        assert_eq!(schema, "recurring");
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM automations WHERE owner_user_id = 'uid-b' AND name = '每日新闻'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "覆盖不得新增第二行同名任务");
        assert!(Path::new(report["backup"].as_str().unwrap()).is_file());
    }

    /// 缺 automations 表 → 明确报「不支持」，不写库、不抛错。
    #[test]
    fn missing_table_is_reported_not_panicked() {
        let root = std::env::temp_dir().join(format!(
            "wb_shift_automation_missing_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let db = root.join("workbuddy.db");
        Connection::open(&db)
            .unwrap()
            .execute_batch("CREATE TABLE t(x)")
            .unwrap();

        let report = sync_at(&root, &db, "uid-a", "uid-b");
        assert_eq!(report["ok"], false);
        assert!(report["error"].as_str().unwrap().contains("不支持"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 插入失败 → 整批回滚：目标账号零副本、源任务仍 ACTIVE。
    #[test]
    fn insert_failure_rolls_back_and_keeps_source_active() {
        let env = Env::new("rollback");
        env.add("a1", "uid-a", "每日新闻", "ACTIVE");
        let conn = Connection::open(env.db()).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER boom BEFORE INSERT ON automations \
             BEGIN SELECT RAISE(ABORT, 'no space'); END;",
        )
        .unwrap();
        drop(conn);

        let report = sync_at(&env.root, &env.db(), "uid-a", "uid-b");
        assert_eq!(report["ok"], false, "{report}");
        assert!(env.rows_for("uid-b").is_empty(), "不得留下半批副本");
        assert_eq!(env.status_of("a1"), "ACTIVE", "回滚后源任务必须还是 ACTIVE");
    }

    /// 设置默认关闭，写读往返一致。
    #[test]
    fn config_defaults_off_and_round_trips() {
        let root = std::env::temp_dir().join(format!(
            "wb_shift_automation_cfg_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let paths = SessionPaths {
            store_root: root.clone(),
            ..SessionPaths::for_variant(WbVariant::Cn)
        };
        assert!(!is_enabled(&paths), "默认必须关闭");
        set_enabled(&paths, true).unwrap();
        assert!(is_enabled(&paths));
        set_enabled(&paths, false).unwrap();
        assert!(!is_enabled(&paths));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 5.13.1 的 34 列 schema：真实存在的新列（推送/企微机器人/专家市场/插件列）不丢。
    #[test]
    fn copies_5131_columns_without_loss() {
        let env = Env::new_5131("cols");
        env.exec(
            "INSERT INTO automations (id, name, prompt, status, schedule_type, rrule, \
             scheduled_at, owner_user_id, owner_status, created_at, updated_at, \
             push_to_wechat, push_to_wecom_bot, wecom_bot_source, wecom_bot_chat_id, \
             expert_id, expert_marketplace, permission_mode, workspace_scope, \
             context_window, reasoning_effort, model_id, model_is_thinking, cwds, \
             skills_json, connector_ids_json, plugin_ids_json) \
             VALUES ('a1', '每日新闻', 'p', 'ACTIVE', 'recurring', 'FREQ=DAILY', NULL, \
             'uid-a', 'confirmed', 1, 1, 1, 1, 'group', 'chat-1', 'exp-1', 'experts', \
             'acceptEdits', 'session', 200000, 'high', 'model-x', 1, '[\"/w\"]', '[]', '[]', '[]');",
        );
        let report = sync_at(&env.root, &env.db(), "uid-a", "uid-b");
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["copied"].as_array().unwrap().len(), 1, "{report}");

        let conn = Connection::open(env.db()).unwrap();
        let row: (
            i64,
            i64,
            String,
            String,
            String,
            String,
            String,
            String,
            String,
            i64,
            String,
        ) = conn
            .query_row(
                "SELECT push_to_wechat, push_to_wecom_bot, wecom_bot_source, wecom_bot_chat_id, \
                 expert_id, expert_marketplace, permission_mode, workspace_scope, \
                 plugin_ids_json, context_window, reasoning_effort \
                 FROM automations WHERE owner_user_id = 'uid-b'",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                        row.get(9)?,
                        row.get(10)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(row.0, 1, "push_to_wechat 丢失");
        assert_eq!(row.1, 1, "push_to_wecom_bot 丢失");
        assert_eq!(row.2, "group", "wecom_bot_source 丢失");
        assert_eq!(row.3, "chat-1", "wecom_bot_chat_id 丢失");
        assert_eq!(row.4, "exp-1");
        assert_eq!(row.5, "experts", "expert_marketplace 丢失");
        assert_eq!(row.6, "acceptEdits");
        assert_eq!(row.7, "session");
        assert_eq!(row.8, "[]", "plugin_ids_json 丢失");
        assert_eq!(row.9, 200000);
        assert_eq!(row.10, "high");
        assert_eq!(env.status_of("a1"), "PAUSED");
    }

    /// 带插件引用的任务不复制（与技能/连接器/空间同一策略），源任务保持原状。
    #[test]
    fn skips_plugin_referencing_task() {
        let env = Env::new_5131("plugin");
        env.add_5131("p1", "uid-a", "带插件", "ACTIVE", "recurring");
        env.exec("UPDATE automations SET plugin_ids_json = '[{\"id\":\"pl-1\"}]' WHERE id = 'p1';");
        env.add_5131("p2", "uid-a", "空插件", "ACTIVE", "recurring");
        env.exec("UPDATE automations SET plugin_ids_json = ' [] ' WHERE id = 'p2';");

        let report = sync_at(&env.root, &env.db(), "uid-a", "uid-b");
        assert_eq!(report["ok"], true, "{report}");
        let skipped = report["skipped"].as_array().unwrap();
        assert_eq!(skipped.len(), 1, "{report}");
        assert!(
            skipped[0]["reason"].as_str().unwrap().contains("插件"),
            "{report}"
        );
        assert_eq!(report["copied"].as_array().unwrap().len(), 1, "{report}");
        assert_eq!(env.rows_for("uid-b"), vec!["空插件"]);
        assert_eq!(env.status_of("p1"), "ACTIVE", "跳过项不得暂停源任务");
    }

    /// 过期判断：5.13.1 的 TEXT ISO 与旧版整数毫秒/秒都要认。
    #[test]
    fn expiry_uses_iso_text_and_legacy_int() {
        let env = Env::new_5131("expiry");
        env.add_5131("old-iso", "uid-a", "过期一次性", "ACTIVE", "once");
        env.exec("UPDATE automations SET scheduled_at = '2026-10-20T20:55:00.000Z' WHERE id = 'old-iso';");
        env.add_5131("future-iso", "uid-a", "未来一次性", "ACTIVE", "once");
        env.exec("UPDATE automations SET scheduled_at = '2099-01-01T00:00:00.000Z' WHERE id = 'future-iso';");
        env.add_5131(
            "expired-until",
            "uid-a",
            "过期有效期",
            "ACTIVE",
            "recurring",
        );
        env.exec("UPDATE automations SET valid_until = '2026-10-20 20:55:00' WHERE id = 'expired-until';");

        let report = sync_at(&env.root, &env.db(), "uid-a", "uid-b");
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["copied"].as_array().unwrap().len(), 1, "{report}");
        let skipped = report["skipped"].as_array().unwrap();
        let reasons: Vec<&str> = skipped
            .iter()
            .map(|item| item["reason"].as_str().unwrap())
            .collect();
        assert!(reasons.iter().any(|r| r.contains("一次性")), "{report}");
        assert!(reasons.iter().any(|r| r.contains("有效期")), "{report}");
        assert_eq!(env.rows_for("uid-b"), vec!["未来一次性"]);
        assert_eq!(env.status_of("old-iso"), "ACTIVE");

        // 旧版 INTEGER 列：毫秒与秒（< 1e11 按秒折算）都要识别为已过期。
        let legacy = Env::new("expiry-legacy");
        legacy.add("ms", "uid-a", "毫秒过期", "ACTIVE");
        legacy.exec("UPDATE automations SET schedule_type = 'once', scheduled_at = 1700000000000 WHERE id = 'ms';");
        legacy.add("sec", "uid-a", "秒过期", "ACTIVE");
        legacy.exec("UPDATE automations SET schedule_type = 'once', scheduled_at = 1700000000 WHERE id = 'sec';");
        let report = sync_at(&legacy.root, &legacy.db(), "uid-a", "uid-b");
        assert_eq!(report["copied"].as_array().unwrap().len(), 0, "{report}");
        let reasons: Vec<&str> = report["skipped"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["reason"].as_str().unwrap())
            .collect();
        assert_eq!(reasons.len(), 2, "{report}");
        assert!(reasons.iter().all(|r| r.contains("一次性")), "{report}");
    }

    /// A(3 ACTIVE) → B(空)：B 3 ACTIVE、A 3 PAUSED；再用 B 的 3 个 id 同步回 A：
    /// A 的 3 个同名暂停任务被复用恢复 ACTIVE，B 的 3 个变 PAUSED，不新增副本。
    #[test]
    fn round_trip_restores_paused_same_name() {
        let env = Env::new("roundtrip");
        env.add("a1", "uid-a", "任务一", "ACTIVE");
        env.add("a2", "uid-a", "任务二", "ACTIVE");
        env.add("a3", "uid-a", "任务三", "ACTIVE");

        let first = sync_at(&env.root, &env.db(), "uid-a", "uid-b");
        assert_eq!(first["ok"], true, "{first}");
        assert_eq!(first["copied"].as_array().unwrap().len(), 3, "{first}");
        assert_eq!(first["paused"].as_array().unwrap().len(), 3, "{first}");
        assert_eq!(active_count_at(&env.db(), "uid-b"), 3);
        assert_eq!(active_count_at(&env.db(), "uid-a"), 0);
        assert_eq!(env.rows_for("uid-b").len(), 3);

        let b_ids = env.ids_of("uid-b");
        assert_eq!(b_ids.len(), 3);
        let second = sync_at_selected(&env.root, &env.db(), "uid-b", "uid-a", Some(&b_ids));
        assert_eq!(second["ok"], true, "{second}");
        let copied = second["copied"].as_array().unwrap();
        assert_eq!(copied.len(), 3, "{second}");
        assert!(
            copied.iter().all(|item| item["resumed"] == true),
            "命中同名暂停任务必须走复用并标 resumed：{second}"
        );
        assert_eq!(second["paused"].as_array().unwrap().len(), 3, "{second}");
        assert!(second["skipped"].as_array().unwrap().is_empty(), "{second}");
        assert_eq!(active_count_at(&env.db(), "uid-a"), 3);
        assert_eq!(active_count_at(&env.db(), "uid-b"), 0);
        assert_eq!(env.rows_for("uid-a").len(), 3, "复用不得新增副本行");
    }

    /// 源任务 PAUSED + 勾选 → 目标副本仍为 PAUSED，源不变，不进 paused。
    #[test]
    fn paused_source_copies_as_paused() {
        let env = Env::new("paused-src");
        env.add("p1", "uid-a", "暂停任务", "PAUSED");
        let ids = vec!["p1".to_string()];
        let report = sync_at_selected(&env.root, &env.db(), "uid-a", "uid-b", Some(&ids));
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["copied"].as_array().unwrap().len(), 1, "{report}");
        assert!(report["paused"].as_array().unwrap().is_empty(), "{report}");
        assert!(report["skipped"].as_array().unwrap().is_empty(), "{report}");
        assert_eq!(env.status_of("p1"), "PAUSED", "暂停源任务不应被改动");
        let target_status: String = Connection::open(env.db())
            .unwrap()
            .query_row(
                "SELECT status FROM automations WHERE owner_user_id = 'uid-b' AND name = '暂停任务'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(target_status, "PAUSED");
        assert_eq!(active_count_at(&env.db(), "uid-b"), 0);
    }

    /// 空勾选集合 = 本次不处理任何任务：成功、无副本、不写库。
    #[test]
    fn selected_empty_is_noop() {
        let env = Env::new("empty-sel");
        env.add("a1", "uid-a", "每日新闻", "ACTIVE");
        let empty: Vec<String> = Vec::new();
        let report = sync_at_selected(&env.root, &env.db(), "uid-a", "uid-b", Some(&empty));
        assert_eq!(report["ok"], true, "{report}");
        assert!(report["copied"].as_array().unwrap().is_empty(), "{report}");
        assert!(report["paused"].as_array().unwrap().is_empty(), "{report}");
        assert!(report["skipped"].as_array().unwrap().is_empty(), "{report}");
        assert!(env.rows_for("uid-b").is_empty());
        assert_eq!(env.status_of("a1"), "ACTIVE");
        assert!(
            !env.root.join("backups").exists(),
            "空集合不应触发备份/写入"
        );
    }

    /// 勾选里不存在或不属于源账号的 id → skipped 并带原因，不影响其它任务。
    #[test]
    fn selected_unknown_id_skipped() {
        let env = Env::new("unknown-sel");
        env.add("a1", "uid-a", "每日新闻", "ACTIVE");
        env.add("b1", "uid-b", "别人的任务", "ACTIVE");
        let ids = vec![
            "nope".to_string(),
            "b1".to_string(),
            "a1".to_string(),
            "a1".to_string(),
        ];
        let report = sync_at_selected(&env.root, &env.db(), "uid-a", "uid-b", Some(&ids));
        assert_eq!(report["ok"], true, "{report}");
        // 重复 id 去重后只处理一次
        assert_eq!(report["copied"].as_array().unwrap().len(), 1, "{report}");
        let skipped = report["skipped"].as_array().unwrap();
        assert_eq!(skipped.len(), 2, "{report}");
        assert_eq!(skipped[0]["name"], "nope");
        assert_eq!(skipped[1]["name"], "b1");
        assert_eq!(skipped[0]["reason"], "任务不存在或不属于当前账号");
        assert_eq!(skipped[1]["reason"], "任务不存在或不属于当前账号");
    }

    /// 只有 PAUSED 任务时 `summary_any` 仍要返回 `tasks`（否则弹窗看不到暂停任务）。
    #[tokio::test]
    async fn summary_any_returns_tasks_when_only_paused() {
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!(
            "wb_shift_automation_summary_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let previous = std::env::var_os(crate::modules::config::HOME_ENV_VAR);
        std::env::set_var(crate::modules::config::HOME_ENV_VAR, &root);
        let paths = SessionPaths::for_variant(WbVariant::Cn);
        let db = paths.workbuddy_db();
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE automations (id TEXT, owner_user_id TEXT, name TEXT, status TEXT, created_at INTEGER, deleted_at INTEGER);
                 INSERT INTO automations VALUES ('p1', 'uid-paused', '暂停任务', 'PAUSED', 1, NULL);",
            )
            .unwrap();
        }
        let value = summary_any("uid-paused");
        assert_eq!(value["count"], 0, "{value}");
        assert!(value["names"].as_array().unwrap().is_empty(), "{value}");
        let tasks = value["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 1, "{value}");
        assert_eq!(tasks[0]["id"], "p1");
        assert_eq!(tasks[0]["name"], "暂停任务");
        assert_eq!(tasks[0]["status"], "PAUSED");
        assert_eq!(value["enabled"], false);

        let empty = summary_any("uid-nobody");
        assert!(empty["tasks"].as_array().unwrap().is_empty(), "{empty}");
        assert_eq!(empty["enabled"], false);
        assert!(summary_any("  ")["tasks"].as_array().unwrap().is_empty());

        match previous {
            Some(v) => std::env::set_var(crate::modules::config::HOME_ENV_VAR, v),
            None => std::env::remove_var(crate::modules::config::HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
