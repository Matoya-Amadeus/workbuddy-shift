//! 签到配置与日志：默认值/合并、读写、规范化/压缩与日志追加。

use super::*;
use crate::modules::locks;

// ---------------------------------------------------------------------------
// 签到配置 / 日志（对照 server.py load/save_checkin_config / load/save/add_checkin_log）
// ---------------------------------------------------------------------------

/// 保活政策版本（内部字段 `keepalive_policy_version` 的当前取值）。
///
/// 0.7.4 及更早：`keepalive_days == 0` 表示「不按有效期筛选」→ 每天把**全部**明文账号
/// 轮换一遍。新语义把 0 改成「关闭后台主动保活」，默认值改成 7 天。同一个 0 有两种意思，
/// 只看值分不出来，因此落盘时写一个版本号：读路径**只有看到版本号**才敢按新语义解释 0。
///
/// 兼容约束（改动前先读一遍）：
/// - 存量用户文件里的 `0` 大概率是 `save_checkin_config` 把出厂默认值固化下来的整份配置
///   （保存路径写的是 `merge_checkin_config` 的结果），不能当成「用户显式关闭」；
/// - 反向同理：文件里带 `>= 2` 时那个 0 就是用户的显式选择，读路径一个字节都不许改写；
/// - 版本 3 增加闲置阈值；版本 2 的显式关闭必须继续保留；
/// - 版本 4 把闲置默认从 12 小时抬到 72 小时：迁移是**保守**的——只把「等于旧默认 12
///   （或字段缺失）」的值改成 72，用户显式设过的其它值（24 / 96 / 720 等）一律保留。
pub const KEEPALIVE_POLICY_VERSION: i64 = 4;

/// 内部字段名：保活政策版本（**不进设置页、不进设置包**）。
pub const KEEPALIVE_POLICY_VERSION_FIELD: &str = "keepalive_policy_version";

/// `keepalive_days` 出厂默认值（天）：`expiresAt` 剩余不足 7 天即进入保活候选。
pub const KEEPALIVE_DEFAULT_DAYS: i64 = 7;

/// 闲置保活的默认间隔（小时）：72 小时（决策 #19，原默认 12 小时）。
pub const KEEPALIVE_MAX_IDLE_HOURS_DEFAULT: i64 = 72;

/// 上一版出厂默认闲置间隔（小时）：**只读迁移判据**，不参与任何新写路径。
///
/// 读路径迁移时，只有盘上原始值等于这个旧默认（或字段缺失）才抬到 [`KEEPALIVE_MAX_IDLE_HOURS_DEFAULT`]；
/// 用户显式设过的其它值一律保留（见 [`migrate_legacy_keepalive`] 的注释）。
pub(crate) const LEGACY_KEEPALIVE_MAX_IDLE_HOURS_DEFAULT: i64 = 12;

/// 闲置保活间隔的上界（小时）。
pub const KEEPALIVE_MAX_IDLE_HOURS_MAX: i64 = 720;

/// `keepalive_shard_days` 出厂默认值（天）：把「同一天集中到期」摊到 7 个分片日上。
pub const KEEPALIVE_SHARD_DAYS_DEFAULT: i64 = 7;

/// `keepalive_shard_days` 的合法上限（下限是 1）：超过 30 天等于把保活摊到过期之后。
pub const KEEPALIVE_SHARD_DAYS_MAX: i64 = 30;

/// 「仅在临期时续期」出厂值：**false**。
///
/// 为什么默认关：`true` 会关掉「闲置维度」，把「每 N 小时轮一次」换成「只看到期」。
/// 出厂打开等于给所有存量用户换了一套调度语义（升级不再无感），所以必须由用户显式开启。
pub const KEEPALIVE_ONLY_WHEN_DUE_DEFAULT: bool = false;

/// 保活账号间抖动的默认下/上限（毫秒）：与改造前硬编码的 500–3000ms 一致。
pub const KEEPALIVE_JITTER_MIN_MS_DEFAULT: i64 = 500;

/// 保活账号间抖动的默认上限（毫秒）。
pub const KEEPALIVE_JITTER_MAX_MS_DEFAULT: i64 = 3_000;

/// 保活抖动字段的合法上限（毫秒）：设置包与配置文件都可能带越界值，使用处统一收敛。
pub const KEEPALIVE_JITTER_MS_MAX: i64 = 10_000;

/// 保活**独立**排除名单的字段名（Q5）：`keepalive_excluded_account_ids`。
///
/// 与签到的 `excluded_account_ids` **刻意不共用**一份名单：老用户关掉签到参与资格的账号
/// 可能正是他最在意的那个（签到关掉但登录要保住）。复用会让升级瞬间把那些账号的保活
/// 一起停掉，而停保活的代价是掉登录——这种「悄悄改变既有用户行为」的迁移不能接受。
///
/// 名单里的键与签到那份同口径：只认**稳定账号 id**（`account.id`），不认昵称 / 邮箱。
pub const KEEPALIVE_EXCLUDED_ACCOUNT_IDS_FIELD: &str = "keepalive_excluded_account_ids";

/// 默认签到配置。旧时间窗口字段仅为配置文件兼容保留，调度不再读取。
///
/// `enabled` 默认关闭：全新安装需用户在设置页显式开启；已有用户在
/// [`load_checkin_config`] 中沿用历史默认（开启），升级不改其状态。
/// `checkin_start` / `checkin_end` 为空串 = 不限制签到时间段（与改动前行为一致）。
///
/// `keepalive_days` 出厂 7 天、`keepalive_shard_days` 出厂 7 个分片：
/// 0 在新语义下是「关闭后台保活」，不再是「全量轮换」（见 [`KEEPALIVE_POLICY_VERSION`]）。
pub fn default_checkin_config() -> Value {
    checkin_config_with_enabled(false)
}

/// 历史默认签到配置（`enabled: true`）：已有用户没有显式值时沿用。
pub(crate) fn legacy_default_checkin_config() -> Value {
    checkin_config_with_enabled(true)
}

pub(crate) fn checkin_config_with_enabled(enabled: bool) -> Value {
    json!({
        "enabled": enabled,
        // 国际版自动签到独立开关：默认关闭，只有用户显式打开后才参与自动轮次。
        // 手动签到、状态查询与总览展示不受它限制。
        "ai_enabled": false,
        "excluded_account_ids": [],
        KEEPALIVE_EXCLUDED_ACCOUNT_IDS_FIELD: [],
        "checkin_start": "",
        "checkin_end": "",
        "start_hour": 6,
        "end_hour": 12,
        "keepalive_days": KEEPALIVE_DEFAULT_DAYS,
        "keepalive_max_idle_hours": KEEPALIVE_MAX_IDLE_HOURS_DEFAULT,
        "keepalive_shard_days": KEEPALIVE_SHARD_DAYS_DEFAULT,
        "keepalive_only_when_due": KEEPALIVE_ONLY_WHEN_DUE_DEFAULT,
        "keepalive_jitter_min_ms": KEEPALIVE_JITTER_MIN_MS_DEFAULT,
        "keepalive_jitter_max_ms": KEEPALIVE_JITTER_MAX_MS_DEFAULT,
        KEEPALIVE_POLICY_VERSION_FIELD: KEEPALIVE_POLICY_VERSION,
        "lazy_refresh_hours": 24,
    })
}

/// 解析 `"HH:MM"` 本地时钟（允许 1–2 位时/分，如 `"9:5"`）。
///
/// 空串、多余字符、越界（`"24:00"` / `"23:60"`）一律返回 `None`。
pub fn parse_clock(raw: &str) -> Option<(u32, u32)> {
    let (hour, minute) = raw.split_once(':')?;
    if !(1..=2).contains(&hour.len()) || !(1..=2).contains(&minute.len()) {
        return None;
    }
    if !hour.bytes().all(|b| b.is_ascii_digit()) || !minute.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hour: u32 = hour.parse().ok()?;
    let minute: u32 = minute.parse().ok()?;
    if hour > 23 || minute > 59 {
        return None;
    }
    Some((hour, minute))
}

/// 名单字段归一化：只保留非空字符串并保持首次出现的顺序去重。
///
/// 字段缺失或类型不是数组时**保持 `merged` 原值**（沿用其它字段的「缺失 / 非法即不动」
/// 约定）；签到的 `excluded_account_ids` 与保活的 `keepalive_excluded_account_ids`
/// 共用这一份实现，两份名单的去重 / 过滤规则因此不可能漂移。
pub(crate) fn apply_id_list(merged: &mut Value, input: &Value, field: &str) {
    let Some(ids) = input.get(field).and_then(Value::as_array) else {
        return;
    };
    let mut seen = HashSet::new();
    let ids: Vec<&str> = ids
        .iter()
        .filter_map(Value::as_str)
        .filter(|id| !id.trim().is_empty() && seen.insert(*id))
        .collect();
    merged[field] = json!(ids);
}

/// 把 `input` 中的已知字段覆盖到 `merged`；缺失 / 非法字段保持 `merged` 原值。
pub(crate) fn apply_checkin_config(merged: &mut Value, input: &Value) {
    let Some(map) = input.as_object() else {
        return;
    };
    if let Some(enabled) = map.get("enabled").and_then(Value::as_bool) {
        merged["enabled"] = json!(enabled);
    }
    // 国际版自动签到独立开关（默认关）：只认真正的布尔值，其它类型按「没有这个字段」处理。
    if let Some(ai_enabled) = map.get("ai_enabled").and_then(Value::as_bool) {
        merged["ai_enabled"] = json!(ai_enabled);
    }
    // 仅用稳定账号 id 排除自动签到；忽略无效项并去重，旧配置默认全部参与。
    apply_id_list(merged, input, "excluded_account_ids");
    // Q5：保活有自己的一份排除名单，**不**与签到共用（见 `KEEPALIVE_EXCLUDED_ACCOUNT_IDS_FIELD`
    // 的注释）。归一化规则与签到那份逐字一致：忽略非字符串 / 空白项并去重。
    apply_id_list(merged, input, KEEPALIVE_EXCLUDED_ACCOUNT_IDS_FIELD);
    for key in [
        "start_hour",
        "end_hour",
        "keepalive_days",
        "keepalive_shard_days",
        "lazy_refresh_hours",
    ] {
        if let Some(value) = map.get(key).and_then(Value::as_i64) {
            merged[key] = json!(value);
        }
    }
    if let Some(hours) = map.get("keepalive_max_idle_hours").and_then(Value::as_i64) {
        merged["keepalive_max_idle_hours"] = json!(hours.clamp(1, KEEPALIVE_MAX_IDLE_HOURS_MAX));
    }
    // 「仅在临期时续期」：只认真正的布尔值，其它类型按「没有这个字段」处理（保持默认）。
    if let Some(only_when_due) = map.get("keepalive_only_when_due").and_then(Value::as_bool) {
        merged["keepalive_only_when_due"] = json!(only_when_due);
    }
    // 保活抖动区间：两侧都 clamp 到 0–10000，再保证 min <= max。
    //
    // `0` 是合法值（= 背靠背发请求，UI 负责风险提示，core 不阻断）。上下限写反时**交换**
    // 而不是拒绝：保存入口是数字输入框，写反属于手误，静默纠正比让整份配置保存失败更合理；
    // 交换后落盘的值与读路径 [`crate::modules::refresh`] 收敛出来的区间完全一致。
    let jitter_min = map
        .get("keepalive_jitter_min_ms")
        .and_then(Value::as_i64)
        .map(|value| value.clamp(0, KEEPALIVE_JITTER_MS_MAX));
    let jitter_max = map
        .get("keepalive_jitter_max_ms")
        .and_then(Value::as_i64)
        .map(|value| value.clamp(0, KEEPALIVE_JITTER_MS_MAX));
    match (jitter_min, jitter_max) {
        (Some(min), Some(max)) => {
            merged["keepalive_jitter_min_ms"] = json!(min.min(max));
            merged["keepalive_jitter_max_ms"] = json!(min.max(max));
        }
        (Some(min), None) => {
            let max = merged
                .get("keepalive_jitter_max_ms")
                .and_then(Value::as_i64)
                .unwrap_or(KEEPALIVE_JITTER_MAX_MS_DEFAULT);
            merged["keepalive_jitter_min_ms"] = json!(min.min(max));
            merged["keepalive_jitter_max_ms"] = json!(min.max(max));
        }
        (None, Some(max)) => {
            let min = merged
                .get("keepalive_jitter_min_ms")
                .and_then(Value::as_i64)
                .unwrap_or(KEEPALIVE_JITTER_MIN_MS_DEFAULT);
            merged["keepalive_jitter_min_ms"] = json!(min.min(max));
            merged["keepalive_jitter_max_ms"] = json!(min.max(max));
        }
        (None, None) => {}
    }
    // `keepalive_policy_version` 是**内部**字段：只由本工具写入，绝不从入参采信。否则一份
    // 旧前端回传（或手工编辑）的配置只要省掉它，读路径就会把用户显式选的 0 重新解释成
    // 「旧版全量轮换」。范围校验同样不做——与其它数字字段的既有约定一致，越界值由使用处收敛
    // （分片数在 `refresh::keepalive_shard_count` 里 clamp 到 1–30）。
    merged[KEEPALIVE_POLICY_VERSION_FIELD] = json!(KEEPALIVE_POLICY_VERSION);
    // 时间段保存归一化：合法值零填充后落盘，非法/非字符串归一为空串（= 不限制）。
    for key in ["checkin_start", "checkin_end"] {
        let normalized = map
            .get(key)
            .and_then(Value::as_str)
            .and_then(parse_clock)
            .map(|(hour, minute)| format!("{hour:02}:{minute:02}"))
            .unwrap_or_default();
        merged[key] = json!(normalized);
    }
}

/// 以新默认值为基线合并（保存路径）。
pub(crate) fn merge_checkin_config(input: &Value) -> Value {
    let mut merged = default_checkin_config();
    apply_checkin_config(&mut merged, input);
    merged
}

/// 读取签到配置（缺失/损坏时合并默认值）。
///
/// 配置只在用户显式保存时落盘，「无配置文件」无法区分新老安装：按使用痕迹（配置文件
/// 或签到日志）判定已有用户，没有显式值时沿用历史默认（开启）；全新安装默认关闭。
pub fn load_checkin_config() -> Value {
    load_checkin_config_at(&checkin_config_file(), &checkin_logs_file())
}

/// 设置页回包：配置 + 出厂默认值（`defaults`，纯增量字段）。
///
/// 「已落盘还是全新安装」的判定仍由 [`load_checkin_config`] 决定；`defaults` 只描述
/// 「恢复默认会写到什么」，因此永远取新安装口径的 [`default_checkin_config`]。
pub fn load_checkin_config_with_defaults() -> Value {
    with_defaults(load_checkin_config(), default_checkin_config())
}

pub(crate) fn load_checkin_config_at(config_path: &Path, logs_path: &Path) -> Value {
    let input = std::fs::read_to_string(config_path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    resolve_checkin_config(input.as_ref(), config_path.exists() || logs_path.exists())
}

/// 旧语义的 `0` 就地改写成新默认（[`KEEPALIVE_DEFAULT_DAYS`]）；返回是否真的改写了。
///
/// `legacy_semantics` = 「这份配置是在 `0` 还表示『每轮全量轮换』的旧版本里写出来的吗」。
/// 两个调用方用**不同的证据**回答这个问题，但结论只有这一份实现：
/// - 读配置（[`migrate_legacy_keepalive`]）：文件里有没有 `keepalive_policy_version`；
/// - 导入设置包（`configs::bundle`）：包版本是不是 < 2。
///
/// 旧语义的 `keepalive_days <= 0` 沿用原迁移规则，按 7 天处理。
pub(crate) fn rewrite_legacy_keepalive_days(cfg: &mut Value, legacy_semantics: bool) -> bool {
    if !legacy_semantics {
        return false;
    }
    let days = cfg
        .get("keepalive_days")
        .and_then(Value::as_i64)
        .unwrap_or(KEEPALIVE_DEFAULT_DAYS);
    if days > 0 {
        return false;
    }
    cfg["keepalive_days"] = json!(KEEPALIVE_DEFAULT_DAYS);
    true
}

/// 读路径的旧语义迁移（[`KEEPALIVE_POLICY_VERSION`]）：**只改内存，不写盘**。
///
/// 判据是「盘上有没有版本号」，而不是「合并后的值是多少」：
/// - 文件里 `keepalive_days == 0` 且**没有** `keepalive_policy_version` → 0.7.4 及更早写下的
///   配置，那个 0 是旧语义（每天全量轮换）→ 在内存里按新默认 7 天解释；
/// - 文件里已有 `keepalive_policy_version >= 2` → 0 是用户的显式选择（关闭后台保活），
///   一个字节都不改。
///
/// 为什么不写盘：读路径在设置页回包、设置包导出、保活每一轮、诊断包里都会被调用，任何写盘
/// 都会把「打开一次设置页」变成一次配置写入，与本仓库「读路径只读」的既有约定冲突。
/// 版本号由下一次 `save_checkin_config`（用户真的改了设置）顺带落盘。
pub(crate) fn migrate_legacy_keepalive(merged: &mut Value, raw_input: Option<&Value>) {
    let stored_version = raw_input
        .and_then(|value| value.get(KEEPALIVE_POLICY_VERSION_FIELD))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    rewrite_legacy_keepalive_days(merged, stored_version < 2);
    if stored_version < KEEPALIVE_POLICY_VERSION {
        // 保守迁移（决策 #19）：只把「看起来就是旧出厂默认」的闲置间隔抬到 72 小时。
        // 判据取盘上**原始值**：字段缺失，或显式等于旧默认 12，才迁移；用户显式设过的
        // 其它值（24 / 96 / 720 等）一律保留、不覆盖。非数字 / 非法值按「缺失」处理。
        let stored_idle = raw_input
            .and_then(|value| value.get("keepalive_max_idle_hours"))
            .and_then(Value::as_i64);
        let is_old_default = stored_idle
            .map(|hours| hours == LEGACY_KEEPALIVE_MAX_IDLE_HOURS_DEFAULT)
            .unwrap_or(true);
        if is_old_default {
            merged["keepalive_max_idle_hours"] = json!(KEEPALIVE_MAX_IDLE_HOURS_DEFAULT);
        }
    }
    merged[KEEPALIVE_POLICY_VERSION_FIELD] = json!(KEEPALIVE_POLICY_VERSION);
}

pub(crate) fn resolve_checkin_config(input: Option<&Value>, existing_install: bool) -> Value {
    let mut merged = if existing_install {
        legacy_default_checkin_config()
    } else {
        default_checkin_config()
    };
    if let Some(input) = input {
        apply_checkin_config(&mut merged, input);
    }
    migrate_legacy_keepalive(&mut merged, input);
    merged
}

/// 保存签到配置（只保留已知字段）。
///
/// `merge_checkin_config` 会把 `keepalive_policy_version` 写成当前版本：落盘是**唯一**
/// 把旧配置升级到新语义的时机（读路径只做内存迁移）。
pub fn save_checkin_config(cfg: &Value) -> std::io::Result<()> {
    let merged = merge_checkin_config(cfg);
    std::fs::create_dir_all(store_dir())?;
    let content = serde_json::to_string_pretty(&merged).unwrap_or_default();
    atomic_write(&checkin_config_file(), &content)
}

/// 读取签到日志。
pub fn load_checkin_logs() -> Vec<Value> {
    let f = checkin_logs_file();
    if f.exists() {
        if let Ok(text) = std::fs::read_to_string(&f) {
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&text) {
                return arr;
            }
        }
    }
    vec![]
}

pub(crate) fn save_checkin_logs_unlocked(logs: &[Value]) -> std::io::Result<()> {
    let kept = normalize_checkin_logs(logs, now_ms());
    std::fs::create_dir_all(store_dir())?;
    let content = serde_json::to_string_pretty(&kept).unwrap_or_default();
    atomic_write(&checkin_logs_file(), &content)
}

pub(crate) fn checkin_log_local_date(ts_ms: i64) -> Option<String> {
    Local
        .timestamp_millis_opt(ts_ms)
        .single()
        .map(|date| date.format("%Y-%m-%d").to_string())
}

pub(crate) fn legacy_checkin_identity(entry: &Value) -> Option<String> {
    if let Some(account_id) = entry
        .get("accountId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Some(format!("account:{account_id}"));
    }

    // Old log rows predate accountId and only carried the display identity in
    // `email`. Keep this fallback namespaced so it can never merge with a
    // stable local account ID that happens to have the same text.
    entry
        .get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|email| format!("legacy:{email}"))
}

/// Apply the persisted check-in log contract without changing the source file.
///
/// `success` and `error` entries retain their full multiplicity. Only repeated
/// legacy `already` rows are reduced to the latest timestamp for one account
/// and local calendar date.
pub(crate) fn normalize_checkin_logs(logs: &[Value], at_ms: i64) -> Vec<Value> {
    let cutoff = at_ms.saturating_sub(CHECKIN_LOG_KEEP_DAYS * 24 * 3600 * 1000);
    let retained: Vec<(usize, i64, &Value)> = logs
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let ts = norm_ts(entry.get("ts"))?;
            (ts >= cutoff).then_some((index, ts, entry))
        })
        .collect();

    let mut dedupable_already_indices = HashSet::new();
    let mut latest_already = HashMap::<(String, String), (i64, usize)>::new();
    for (index, ts, entry) in &retained {
        if entry.get("result").and_then(Value::as_str) != Some("already") {
            continue;
        }
        let Some(identity) = legacy_checkin_identity(entry) else {
            continue;
        };
        let Some(date) = checkin_log_local_date(*ts) else {
            continue;
        };
        dedupable_already_indices.insert(*index);
        let candidate = (*ts, *index);
        latest_already
            .entry((identity, date))
            .and_modify(|current| {
                if candidate >= *current {
                    *current = candidate;
                }
            })
            .or_insert(candidate);
    }

    let winning_already_indices: HashSet<usize> = latest_already
        .into_values()
        .map(|(_, index)| index)
        .collect();
    let mut normalized: Vec<Value> = retained
        .into_iter()
        .filter(|(index, _, entry)| {
            entry.get("result").and_then(Value::as_str) != Some("already")
                || !dedupable_already_indices.contains(index)
                || winning_already_indices.contains(index)
        })
        .map(|(_, _, entry)| entry.clone())
        .collect();

    if normalized.len() > CHECKIN_LOG_MAX_RECORDS {
        normalized.drain(..normalized.len() - CHECKIN_LOG_MAX_RECORDS);
    }
    normalized
}

pub(crate) fn compact_checkin_logs_at(path: &Path, at_ms: i64) -> std::io::Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    let text = std::fs::read_to_string(path)?;
    let Ok(Value::Array(logs)) = serde_json::from_str::<Value>(&text) else {
        // Preserve unreadable user data rather than replacing it with an empty
        // file. Normal log loading keeps its existing tolerant behavior.
        return Ok(false);
    };
    let normalized = normalize_checkin_logs(&logs, at_ms);
    if normalized == logs {
        return Ok(false);
    }
    let content = serde_json::to_string_pretty(&normalized).unwrap_or_default();
    atomic_write(path, &content)?;
    Ok(true)
}

/// Compact legacy persisted check-in logs once during host startup.
///
/// Returns `true` only when the file was rewritten. Loading logs remains a
/// read-only operation; both hosts invoke this explicit migration before their
/// first automatic verification cycle.
pub fn compact_checkin_logs() -> std::io::Result<bool> {
    // 纯串行化守卫（`Mutex<()>`）：中毒不携带数据，取回后继续写入。
    let _guard = locks::recover(&CHECKIN_LOG_WRITE_LOCK);
    compact_checkin_logs_at(&checkin_logs_file(), now_ms())
}

/// 追加一条签到日志。
pub fn add_checkin_log(entry: &Value) {
    // Account-scoped check-in coordination permits unrelated accounts to run
    // concurrently. Serialize the file read-modify-write so neither entry is lost.
    let _guard = locks::recover(&CHECKIN_LOG_WRITE_LOCK);
    let mut logs = load_checkin_logs();
    logs.push(entry.clone());
    let _ = save_checkin_logs_unlocked(&logs);
}
