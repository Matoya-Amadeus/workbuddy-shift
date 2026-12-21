//! 复制写库：目标账号空间（spaces 表）映射、创建与回滚。
use super::*;
/// 源 space 的一条目录行（`space_folders` 的 `path` + `sort_order`）。
///
/// 两个用途必须共用同一份数据，否则「匹配到哪个空间」与「最终绑了哪些目录」会分叉：
/// - 匹配目标账号空间（只看 `path`）；
/// - 新建空间时补齐 `space_folders`（`sort_order` 决定客户端的目录顺序）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::modules::session) struct SpaceFolderRow {
    pub(in crate::modules::session) path: String,
    /// 源行的排序值；`space_folders` 缺列 / 值为 NULL 时为 None（照原样搬运）。
    pub(in crate::modules::session) sort_order: Option<i64>,
}

/// 一条 space 行里「会话复制」需要的信息。
///
/// 目标账号按 `name` 找自己的同名 space；新 space 行要跟客户端自建的行同构，
/// 因此还要沿用源行的 `device_id`（NOT NULL）与 `source_kind`（`seed` 等来源标记）。
pub(in crate::modules::session) struct SpaceMeta {
    /// 项目名（如 `ResumeForge`）：同名匹配的唯一依据。
    pub(in crate::modules::session) name: String,
    /// 设备标识；源行取不到时由调用方回落到目标账号任一 space。
    pub(in crate::modules::session) device_id: Option<String>,
    /// 空间来源标记。
    pub(in crate::modules::session) source_kind: Option<String>,
    /// 项目文件夹（实测真实行有值，如 `D:\ResumeForge`；`primary_folder_path` 才是 NULL）。
    /// 新建 space 时沿用源行同列，**不**拿会话的 `cwd` 硬猜——`cwd` 可能是项目子目录。
    pub(in crate::modules::session) create_folder_path: Option<String>,
    /// 项目主目录（`spaces.primary_folder_path`）。实测 35 个真实 space 只有 2 个非空，
    /// 因此不能当「必须补齐的列」；但源值非空时丢掉它，客户端的项目主目录就空了。
    pub(in crate::modules::session) primary_folder_path: Option<String>,
    /// 源空间的排序值（`spaces.sort_order`）。实测 9/35 有值；没有时保持 NULL ——
    /// 真实行本来就有大量 NULL，凭空编一个数字反而与客户端排序规则不一致。
    pub(in crate::modules::session) sort_order: Option<i64>,
    /// 源空间的最后活跃时间（`spaces.last_activity_at`）。
    ///
    /// 生产里**不**用它决定写入值：副本固定写本次时刻——透传源值的旧时间戳会让副本在
    /// 「最近活动」里沉底，与「刚复制过来」的事实矛盾。保留这份读取，是为了让「源库缺列」
    /// 与「值为 NULL」两条退化路径有可验证的入口
    /// （见 `space_meta_degrades_when_new_columns_missing`），因此只有测试构建会读到它。
    #[cfg_attr(not(test), allow(dead_code))]
    pub(in crate::modules::session) last_activity_at: Option<i64>,
    /// 源 space 绑定过的目录（`space_folders` 全部 + `create_folder_path` +
    /// `primary_folder_path`，按源顺序）。
    ///
    /// 匹配目标账号空间时全部参与比较；新建空间时只搬**本机存在**的目录。
    pub(in crate::modules::session) folders: Vec<SpaceFolderRow>,
    /// 源空间的置顶标记（`spaces.pinned`）。老库没有该列、或该行为 NULL 时为 None。
    ///
    /// 新建 space 时透传：源项目已置顶却不在目标账号里置顶，等于悄悄丢掉用户的整理
    /// 结果。`None` 不能原样写库——该列 NOT NULL，调用方回落到 0。
    pub(in crate::modules::session) pinned: Option<i64>,
}

/// 路径比较键：分隔符统一为 `/`、转小写、去尾分隔符。
///
/// **不做 `canonicalize`**：目标机器上目录可能不存在，canonicalize 会失败并把比较结果
/// 翻转（见 `config/paths.rs::sandbox_path_key`，那个只适合本机沙箱判定）。
pub(in crate::modules::session) fn space_path_key(path: &str) -> String {
    let unified = path.replace('\\', "/");
    unified.trim_end_matches('/').to_lowercase()
}

/// 目标账号空间查找结果：`ambiguous` 表示同一 cwd 命中多个空间（不猜，走新建）。
#[derive(Debug, Clone, Default)]
pub(in crate::modules::session) struct SpaceLookup {
    pub(in crate::modules::session) id: Option<String>,
    pub(in crate::modules::session) ambiguous: bool,
}

/// 目标账号有多个空间绑定同一目录时写进复制报告的诊断。
pub(in crate::modules::session) const SPACE_AMBIGUOUS_NOTE: &str =
    "目标账号有多个空间绑定该目录，已按目录新建分组";

/// 源会话**有**项目归属却没能落到目标账号任何分组时写进复制报告的诊断。
///
/// 两种成因共用一条文案（对用户是同一件事：副本没进项目）：
/// - 源 space 在两边都查不到（跨档库丢失 / 老库没有 `spaces` 表）；
/// - 目标账号取不到可用的 `device_id`，新建分组失败（`insert_target_space` 返回 None）。
///
/// 不报警就等于「会话在列表里，用户按项目怎么都找不到，也没有任何解释」。
/// 源会话本身没有项目（`space_id` 为 NULL / 客户端哨兵 `-1`）是正常情况，**不**发这条诊断。
pub(in crate::modules::session) const SPACE_UNASSIGNED_NOTE: &str =
    "目标账号里未能定位或新建项目分组，副本未归入任何项目";

/// 读取一行 space（列名 + 值，按表自身列序）。
///
/// 不写死列名：老版本客户端可能没有 `device_id` / `source_kind` 这些列，
/// 缺列时按缺失处理，而不是整行读不出来（与 sessions 的「列取交集」策略同构）。
pub(in crate::modules::session) fn read_space_row(
    conn: &Connection,
    space_id: &str,
) -> Option<Vec<(String, rusqlite::types::Value)>> {
    if !table_exists(conn, "spaces") {
        return None;
    }
    let mut stmt = conn.prepare("SELECT * FROM spaces WHERE id = ?1").ok()?;
    let cols: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let mut rows = stmt.query([space_id]).ok()?;
    let row = match rows.next() {
        Ok(Some(row)) => row,
        _ => return None,
    };
    let mut values: Vec<(String, rusqlite::types::Value)> = Vec::with_capacity(cols.len());
    for (index, col) in cols.into_iter().enumerate() {
        let value = row
            .get::<_, rusqlite::types::Value>(index)
            .unwrap_or(rusqlite::types::Value::Null);
        values.push((col, value));
    }
    Some(values)
}

/// 取行里的文本列；NULL 与空白一律视为缺失（`space_id` 的判空也走这里）。
pub(in crate::modules::session) fn row_text(
    row: &[(String, rusqlite::types::Value)],
    column: &str,
) -> Option<String> {
    let (_, value) = row.iter().find(|(name, _)| name == column)?;
    match value {
        rusqlite::types::Value::Text(text) => nonempty_text(Some(text.clone())),
        _ => None,
    }
}

/// 取行里的整数列；NULL 与非整数一律视为缺失（`pinned` 只可能是 0/1）。
///
/// 「缺列」与「NULL」都返回 None：行由 `SELECT *` 读出，老库没有 `pinned` 列时行里
/// 根本没有这个键——与 `column_exists` 判定等价，而且跨档复制读的是**源库**的行，
/// 不能拿目标库的 schema 去判断源行有没有这一列。
fn row_int(row: &[(String, rusqlite::types::Value)], column: &str) -> Option<i64> {
    let (_, value) = row.iter().find(|(name, _)| name == column)?;
    match value {
        rusqlite::types::Value::Integer(number) => Some(*number),
        _ => None,
    }
}

/// 从 space 行提取匹配所需的元信息；没有 `name` 的行不可用于同名匹配。
pub(in crate::modules::session) fn space_meta_from_row(
    row: &[(String, rusqlite::types::Value)],
) -> Option<SpaceMeta> {
    Some(SpaceMeta {
        name: row_text(row, "name")?,
        device_id: row_text(row, "device_id"),
        source_kind: row_text(row, "source_kind"),
        create_folder_path: row_text(row, "create_folder_path"),
        primary_folder_path: row_text(row, "primary_folder_path"),
        sort_order: row_int(row, "sort_order"),
        last_activity_at: row_int(row, "last_activity_at"),
        folders: Vec::new(),
        pinned: row_int(row, "pinned"),
    })
}

/// 读源 space 的元信息：先查目标库（同库跨账号是常态），跨档时再查源档库。
///
/// 跨档复制（国内版 ↔ 国际版）时源 space 与目标账号不在同一个库里，只查目标库
/// 会拿不到名字；此时按 id 回源档只读连接查一次。两处都查不到返回 None，
/// 由调用方降级（写 NULL），绝不把源账号的 id 当悬空外键带过去。
pub(in crate::modules::session) fn read_source_space_meta(
    conn: &Connection,
    source_paths: &SessionPaths,
    same_db: bool,
    space_id: &str,
) -> Option<SpaceMeta> {
    if let Some(row) = read_space_row(conn, space_id) {
        if let Some(mut meta) = space_meta_from_row(&row) {
            meta.folders = space_folder_rows(conn, space_id, &meta);
            return Some(meta);
        }
    }
    if same_db {
        return None;
    }
    let src_db = source_paths.workbuddy_db();
    if !src_db.is_file() {
        return None;
    }
    // 源档只读：跨档复制不触碰源档的 WAL 恢复。
    let src_conn = open_db(&src_db, true)?;
    let mut meta = space_meta_from_row(&read_space_row(&src_conn, space_id)?)?;
    meta.folders = space_folder_rows(&src_conn, space_id, &meta);
    Some(meta)
}

/// 目录去重：同一路径键只保留**首次**出现的那条（大小写/分隔符差异视为同一目录）。
///
/// 去重必须在这里显式做：`space_folders` 的主键对大小写不敏感，靠 `INSERT OR IGNORE`
/// 静默丢后一条会让「保留哪个 sort_order」变成玄学。
fn push_unique_folder(
    planned: &mut Vec<SpaceFolderRow>,
    seen: &mut std::collections::BTreeSet<String>,
    path: &str,
    sort_order: Option<i64>,
) {
    let path = path.trim();
    if path.is_empty() {
        return;
    }
    let key = space_path_key(path);
    if key.is_empty() || !seen.insert(key) {
        return;
    }
    planned.push(SpaceFolderRow {
        path: path.to_string(),
        sort_order,
    });
}

/// 源 space 绑定过的全部目录（含排序值）：`create_folder_path` → `space_folders.path`
/// （按源 `sort_order`）→ `primary_folder_path`，按路径键去重、保留首次出现的排序值。
///
/// 同一份列表既用于匹配目标账号空间，也用于新建时补 `space_folders`——两处若各读一次
/// 就可能分叉（匹配到 A 却把 B 的目录搬过去）。
fn space_folder_rows(conn: &Connection, space_id: &str, meta: &SpaceMeta) -> Vec<SpaceFolderRow> {
    let mut rows: Vec<SpaceFolderRow> = Vec::new();
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    if let Some(folder) = meta.create_folder_path.as_deref() {
        push_unique_folder(&mut rows, &mut seen, folder, None);
    }
    if table_exists(conn, "space_folders") && column_exists(conn, "space_folders", "path") {
        let has_sort = column_exists(conn, "space_folders", "sort_order");
        let sql = if has_sort {
            "SELECT path, sort_order FROM space_folders WHERE space_id = ?1 ORDER BY sort_order"
        } else {
            "SELECT path, NULL FROM space_folders WHERE space_id = ?1"
        };
        if let Ok(mut stmt) = conn.prepare(sql) {
            if let Ok(mapped) = stmt.query_map([space_id], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                ))
            }) {
                for (path, sort_order) in mapped.flatten() {
                    if let Some(path) = path {
                        push_unique_folder(&mut rows, &mut seen, &path, sort_order);
                    }
                }
            }
        }
    }
    if let Some(folder) = meta.primary_folder_path.as_deref() {
        push_unique_folder(&mut rows, &mut seen, folder, None);
    }
    rows
}

/// 目标账号的空间匹配：**路径优先 → 同名兜底 → 新建**（R5-20）。
///
/// 路径匹配用 [`space_path_key`] 归一后比较（不分大小写/分隔符），比较对象是
/// `space_folders.path` 与 `spaces.primary_folder_path` / `create_folder_path`。
/// 同一目录命中多个空间时视为 `ambiguous`：**不猜**（与客户端 `resolveUniqueSpaceByCwd`
/// 同口径），退回同名兜底，仍未命中则新建并让调用方写一条诊断。
///
/// 名字兜底保留改造前的两级：先「同名 + 同文件夹」精确命中，再退回只按名字——
/// 目标行的路径列可能为空或换了位置，此时复用明显优于再造一个重复项目。
///
/// 即使 `ambiguous`（多个目标空间绑定同一目录），只要按名字能命中就**复用**而不是新建：
/// 多个分组共用目录是常见形态；旧策略在歧义时拒绝复用同名空间，会让每同步一条新会话
/// 都因歧义再新建一个同名分组、越建越多（issue #111：新建 3 条 → 出现 4 个同名分组）。
/// 路径歧义只影响「按目录唯一匹配」，不再用来否决同名复用。
pub(in crate::modules::session) fn find_target_space_id(
    conn: &Connection,
    target_uid: &str,
    meta: &SpaceMeta,
    cwd: &str,
) -> SpaceLookup {
    if !table_exists(conn, "spaces") {
        return SpaceLookup::default();
    }
    let mut keys: std::collections::BTreeSet<String> = meta
        .folders
        .iter()
        .map(|folder| space_path_key(&folder.path))
        .filter(|key| !key.is_empty())
        .collect();
    let cwd_key = space_path_key(cwd);
    if !cwd_key.is_empty() {
        keys.insert(cwd_key);
    }

    let mut hits: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    // 1) space_folders.path（真实客户端的「工作目录」来源）
    if !keys.is_empty()
        && table_exists(conn, "space_folders")
        && column_exists(conn, "space_folders", "path")
    {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT sf.space_id, sf.path FROM space_folders sf JOIN spaces s ON s.id = sf.space_id WHERE s.user_id = ?1 AND COALESCE(s.deleted_at, -1) = -1",
        ) {
            if let Ok(rows) = stmt.query_map([target_uid], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            }) {
                for (space_id, path) in rows.flatten() {
                    if let Some(path) = path {
                        if keys.contains(&space_path_key(&path)) {
                            hits.insert(space_id);
                        }
                    }
                }
            }
        }
    }
    // 2) spaces 自身的路径列（`primary_folder_path` 实测全 NULL，`create_folder_path` 才有值）
    if hits.is_empty() && !keys.is_empty() {
        let mut selected = String::from("id");
        if column_exists(conn, "spaces", "primary_folder_path") {
            selected.push_str(", primary_folder_path");
        }
        if column_exists(conn, "spaces", "create_folder_path") {
            selected.push_str(", create_folder_path");
        }
        let sql = format!(
            "SELECT {selected} FROM spaces WHERE user_id = ?1 AND COALESCE(deleted_at, -1) = -1"
        );
        if let Ok(mut stmt) = conn.prepare(&sql) {
            let has_primary = column_exists(conn, "spaces", "primary_folder_path");
            if let Ok(rows) = stmt.query_map([target_uid], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    if has_primary {
                        row.get::<_, Option<String>>(1)?
                    } else {
                        None
                    },
                    row.get::<_, Option<String>>(if has_primary { 2 } else { 1 })
                        .unwrap_or(None),
                ))
            }) {
                for (space_id, primary, folder) in rows.flatten() {
                    let hit = [primary, folder]
                        .into_iter()
                        .flatten()
                        .any(|path| keys.contains(&space_path_key(&path)));
                    if hit {
                        hits.insert(space_id);
                    }
                }
            }
        }
    }
    let ambiguous = hits.len() > 1;
    if hits.len() == 1 {
        return SpaceLookup {
            id: hits.into_iter().next(),
            ambiguous: false,
        };
    }

    // 3) 同名兜底（改造前逻辑）。与其它查询同口径把 `deleted_at IS NULL` 视为未删除，
    // 兼容可能未写 `-1` 的库；ambiguity 不阻止同名复用（见函数注释，issue #111）。
    let mut by_name: Option<String> = None;
    if let Some(folder) = meta.create_folder_path.as_deref() {
        if column_exists(conn, "spaces", "create_folder_path") {
            by_name = conn
                .query_row(
                    "SELECT id FROM spaces WHERE user_id = ?1 AND name = ?2 AND COALESCE(deleted_at, -1) = -1 AND create_folder_path = ?3 ORDER BY updated_at DESC LIMIT 1",
                    rusqlite::params![target_uid, meta.name, folder],
                    |row| row.get::<_, String>(0),
                )
                .ok();
        }
    }
    if by_name.is_none() {
        by_name = conn
            .query_row(
                "SELECT id FROM spaces WHERE user_id = ?1 AND name = ?2 AND COALESCE(deleted_at, -1) = -1 ORDER BY updated_at DESC LIMIT 1",
                rusqlite::params![target_uid, meta.name],
                |row| row.get::<_, String>(0),
            )
            .ok();
    }
    SpaceLookup {
        id: by_name,
        ambiguous,
    }
}

/// 目标账号已有 space 的 `device_id`（源 space 也没带设备标识时的唯一来源）。
pub(in crate::modules::session) fn fallback_device_id(
    conn: &Connection,
    target_uid: &str,
) -> Option<String> {
    if !table_exists(conn, "spaces") || !column_exists(conn, "spaces", "device_id") {
        return None;
    }
    conn.query_row(
        "SELECT device_id FROM spaces WHERE user_id = ?1 ORDER BY updated_at DESC LIMIT 1",
        [target_uid],
        |row| row.get::<_, Option<String>>(0),
    )
    .ok()
    .flatten()
}

/// 为**目标账号**新建一条与源 space 同构的记录，返回新 id。
///
/// 列按目标库实际存在性写入：老库缺列时不写，由库默认值补齐。`device_id` 是
/// NOT NULL 且无法凭空编造——源 space 与目标账号都取不到时**不建**（返回 None），
/// 让调用方写 NULL：宁可会话落回「最近」，也不造一个设备标识可疑的空项目。
pub(in crate::modules::session) fn insert_target_space(
    conn: &Connection,
    target_paths: &SessionPaths,
    target_uid: &str,
    meta: &SpaceMeta,
    cwd: &str,
) -> Result<Option<String>, String> {
    if !table_exists(conn, "spaces") {
        return Ok(None);
    }
    // 三级兜底：源 space → 目标账号任一 space → 设备级 `~/.workbuddy/device-id`。
    // 设备标识是 NOT NULL 且跨账号共享（实测本机 32 条 space 的 device_id 全等），
    // 目标账号一个 space 都没有时靠它建组，不再把 `space_id` 写成 NULL。
    let Some(device_id) = meta
        .device_id
        .clone()
        .or_else(|| fallback_device_id(conn, target_uid))
        .or_else(|| device_id_from_store_root(target_paths))
    else {
        return Ok(None);
    };
    let new_id = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    // 只写「有把握」的列：
    // - `create_folder_path` / `primary_folder_path` 沿用源行（客户端靠它展示/打开项目），
    //   但主目录必须**本机存在**才写——否则目标机器上会出现打不开的幽灵项目；
    // - `sort_order` 有就透传、没有留 NULL（真实行 9/35 有值，凭空编号会打乱客户端排序）；
    // - `last_activity_at` 写本次时刻而不是源值：副本刚复制过来，透传旧时间戳会让它
    //   在「最近活动」里沉底，与「刚复制过来的事实」矛盾；
    // - 其余可空列（`conversation_origin`）一律留 NULL。
    let primary_folder_path = match &meta.primary_folder_path {
        Some(path) if path_is_dir(path) => rusqlite::types::Value::Text(path.clone()),
        _ => rusqlite::types::Value::Null,
    };
    let candidates: Vec<(&str, rusqlite::types::Value)> = vec![
        ("id", rusqlite::types::Value::Text(new_id.clone())),
        (
            "user_id",
            rusqlite::types::Value::Text(target_uid.to_string()),
        ),
        ("name", rusqlite::types::Value::Text(meta.name.clone())),
        ("device_id", rusqlite::types::Value::Text(device_id)),
        (
            "source_kind",
            match &meta.source_kind {
                Some(kind) => rusqlite::types::Value::Text(kind.clone()),
                None => rusqlite::types::Value::Null,
            },
        ),
        (
            "create_folder_path",
            match &meta.create_folder_path {
                Some(folder) => rusqlite::types::Value::Text(folder.clone()),
                None => rusqlite::types::Value::Null,
            },
        ),
        ("primary_folder_path", primary_folder_path),
        (
            "sort_order",
            match meta.sort_order {
                Some(order) => rusqlite::types::Value::Integer(order),
                None => rusqlite::types::Value::Null,
            },
        ),
        ("last_activity_at", rusqlite::types::Value::Integer(now)),
        ("status", rusqlite::types::Value::Text("active".to_string())),
        (
            "transport",
            rusqlite::types::Value::Text("local".to_string()),
        ),
        // 置顶状态透传源 space：源项目已置顶时目标也必须置顶。列 NOT NULL，
        // 源行没有可用值（缺列 / NULL）时写 0，不能写 NULL。
        (
            "pinned",
            rusqlite::types::Value::Integer(meta.pinned.unwrap_or(0)),
        ),
        ("deleted_at", rusqlite::types::Value::Integer(-1)),
        ("created_at", rusqlite::types::Value::Integer(now)),
        ("updated_at", rusqlite::types::Value::Integer(now)),
    ];
    let mut cols: Vec<String> = Vec::with_capacity(candidates.len());
    let mut vals: Vec<rusqlite::types::Value> = Vec::with_capacity(candidates.len());
    for (column, value) in candidates {
        if !column_exists(conn, "spaces", column) {
            continue;
        }
        cols.push(column.to_string());
        vals.push(value);
    }
    let placeholders = cols.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
    let sql = format!(
        "INSERT INTO spaces ({}) VALUES ({placeholders})",
        cols.join(", ")
    );
    let params: Vec<&rusqlite::types::Value> = vals.iter().collect();
    conn.execute(&sql, rusqlite::params_from_iter(params))
        .map_err(|error| format!("项目空间记录保存失败：{error}"))?;
    // 客户端建空间必然同时写 `space_folders`（`createMigratedSpace` 的 folders 参数），
    // 少了它目标账号里这个分组「没有工作目录」。绑 cwd + 源 space 的全部目录（只搬本机
    // 存在的），而不是只绑会话 cwd —— 否则多目录项目的副本会丢掉其余目录。
    bind_space_folders(
        conn,
        &new_id,
        cwd,
        meta.create_folder_path.as_deref(),
        &meta.folders,
    )?;
    Ok(Some(new_id))
}

/// 设备级 device-id：`~/.workbuddy/device-id`（国内版）→ `~/.workbuddy-ai/device-id`。
///
/// 生产里 `store_root` 是 `~/.workbuddy-shift`，其父目录就是用户主目录；沙箱/单测的
/// 临时目录下没有这个文件，因此不会把真实机器标识带进测试。
fn device_id_from_store_root(paths: &SessionPaths) -> Option<String> {
    let home = paths.store_root.parent()?;
    for dir in [".workbuddy", ".workbuddy-ai"] {
        let Ok(text) = std::fs::read_to_string(home.join(dir).join("device-id")) else {
            continue;
        };
        let value = text.trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// 路径是否在本机存在且是目录（幽灵目录会让客户端「打开项目」失败）。
///
/// 只用于**新建空间**时判定要不要搬目录；匹配阶段不用它（见 [`space_path_key`]）。
fn path_is_dir(path: &str) -> bool {
    std::path::Path::new(path.trim()).is_dir()
}

/// 给新空间补 `space_folders` 行：会话 cwd 记 `sort_order = 0`，`create_folder_path`
/// 与 cwd 不同时再补一条 `sort_order = 1`，其余沿用源 `space_folders` 行（保留源排序值）。
///
/// 源目录只搬**本机存在**的：跨账号复制都发生在同一台机器上，存在的路径照搬即可；
/// 不存在的（换机复制、盘符变了）跳过——造一条打不开的幽灵目录比少一条更糟。
/// 目标库没有该表（旧客户端）时整步跳过。
fn bind_space_folders(
    conn: &Connection,
    space_id: &str,
    cwd: &str,
    create_folder_path: Option<&str>,
    source_folders: &[SpaceFolderRow],
) -> Result<(), String> {
    if !table_exists(conn, "space_folders")
        || !column_exists(conn, "space_folders", "space_id")
        || !column_exists(conn, "space_folders", "path")
    {
        return Ok(());
    }
    let has_sort = column_exists(conn, "space_folders", "sort_order");
    // 先规划再去重（按路径键），避免同一目录写两次由 `INSERT OR IGNORE` 静默丢弃。
    let mut planned: Vec<SpaceFolderRow> = Vec::new();
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    push_unique_folder(&mut planned, &mut seen, cwd, Some(0));
    if let Some(folder) = create_folder_path {
        push_unique_folder(&mut planned, &mut seen, folder, Some(1));
    }
    for folder in source_folders {
        if !path_is_dir(&folder.path) {
            continue;
        }
        push_unique_folder(&mut planned, &mut seen, &folder.path, folder.sort_order);
    }
    for folder in planned {
        let result = if has_sort {
            conn.execute(
                "INSERT OR IGNORE INTO space_folders (space_id, path, sort_order) VALUES (?1, ?2, ?3)",
                rusqlite::params![space_id, folder.path, folder.sort_order],
            )
        } else {
            conn.execute(
                "INSERT OR IGNORE INTO space_folders (space_id, path) VALUES (?1, ?2)",
                rusqlite::params![space_id, folder.path],
            )
        };
        result.map_err(|error| format!("项目空间目录保存失败：{error}"))?;
    }
    Ok(())
}

/// 客户端用 `-1` 标记「会话已脱离项目」——它不是 `spaces` 里的行，也不是缺失。
///
/// 真实库实测：`space_id` 为 NULL 表示「从未归属项目」，`-1` 表示「用户主动移出项目」。
/// 两者对复制的意义相同（目标写 NULL、不建组），但都不该报「未能定位项目」的诊断。
fn is_unassigned_space_id(space_id: &str) -> bool {
    space_id.trim() == "-1"
}

/// 把源会话的 `space_id` 映射成**目标账号自己的** space id（本缺陷的修复核心）。
///
/// WorkBuddy 的项目归属靠 `sessions.space_id` 指向 `spaces`：每个账号都有各自独立的
/// ResumeForge space（id 不同、name 相同）。跨账号复制时把源 id 原样搬过去，目标行就
/// 指向一个不存在的 space，客户端于是把会话归到「最近」而不是项目里。
///
/// 返回语义（R5-20 起按**路径优先**匹配）：
/// - 源 `space_id` 为空 → `Ok((None, None))`：目标写 NULL，**不**新建 space，也不发诊断
///   （源会话本来就没有项目，属于正常情况）；
/// - 源 `space_id` 是 `-1`（客户端「已脱离项目」哨兵）→ 同上，按「本就没有项目」处理；
/// - 目标账号有空间绑定同一目录（唯一命中）→ 用它的 id；
/// - 同一目录命中多个空间 → `ambiguous`，退回同名兜底，仍未命中则新建并带诊断；
/// - 都没有 → 为目标账号插一条同构 space 行（含 `space_folders`），用新 id；
/// - 源 space 查不到（跨档库丢失 / 老库没有 spaces 表）或新建失败 → `Ok((None,
///   Some(SPACE_UNASSIGNED_NOTE)))`：如实写 NULL，但把原因带回复制报告——用户看到
///   「未归入任何项目」才知道为什么在「项目」里找不到副本。
pub(in crate::modules::session) fn map_target_space_id(
    conn: &Connection,
    source_paths: &SessionPaths,
    target_paths: &SessionPaths,
    same_db: bool,
    source_row: &[(String, rusqlite::types::Value)],
    target_uid: &str,
    cwd: &str,
) -> Result<(Option<String>, Option<&'static str>), String> {
    let Some(space_id) = row_text(source_row, "space_id") else {
        return Ok((None, None));
    };
    // 客户端用 `-1` 表示「会话已脱离项目」（不是真实的 space 行）。当成「查不到」会
    // 误报 `SPACE_UNASSIGNED_NOTE`：用户明明是主动把会话移出项目的。
    if is_unassigned_space_id(&space_id) {
        return Ok((None, None));
    }
    let Some(meta) = read_source_space_meta(conn, source_paths, same_db, &space_id) else {
        return Ok((None, Some(SPACE_UNASSIGNED_NOTE)));
    };
    let lookup = find_target_space_id(conn, target_uid, &meta, cwd);
    if let Some(existing) = lookup.id {
        // 命中已有空间就不再建：同一目录若被两个 space 绑着，客户端的
        // `resolveUniqueSpaceByCwd` 会判成 ambiguous 而不让用——这正是「目标账号里那个
        // 分组无法新建任务」的一种成因，重复建组只会把问题放大。
        return Ok((Some(existing), None));
    }
    // 新建失败（三级 device_id 兜底全部取不到 / 目标库没有 spaces 表）时同样要有诊断：
    // 这是「用户在项目里看不到副本」的另一半成因，静默 NULL 等于让问题再次隐身。
    let Some(created) = insert_target_space(conn, target_paths, target_uid, &meta, cwd)? else {
        return Ok((None, Some(SPACE_UNASSIGNED_NOTE)));
    };
    Ok((
        Some(created),
        lookup.ambiguous.then_some(SPACE_AMBIGUOUS_NOTE),
    ))
}
