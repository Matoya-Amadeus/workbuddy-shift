//! 设置包导出 / 导入（四份自动化配置）。
//!
//! 为什么只有这四份：`checkin` / `travel` / `rotate` / `rateLimit` 是纯偏好，换机、重装、
//! 多台机器之间搬运都安全。**刻意不含**更新（GitHub）配置：那份带 `proxy` 等字段，明文导出
//! 等于把用户的代理链路（可能含账号口令）写进一个会被随手分享的文件；也不含账号库
//! （带 token）。导出文件里因此不存在任何 token / 密钥。
//!
//! 契约（见 `AGENTS.md` 第 3 节）：
//!
//! - 导出形状固定 `{ version, exportedAt, configs: { checkin, travel, rotate, rateLimit } }`；
//! - 导入按白名单校验：`configs` 里只认那四个键，每个键必须是对象且**字段齐全、类型正确**
//!   （半截对象、未知字段一律拒绝）；
//! - 任一键非法 → 整体拒绝、零写入（不半写）；
//! - 写入前把现有配置文件逐个复制到 `backups/settings-import-<毫秒>/`，写入失败时用备份回滚。
//!
//! # 为什么升到 version 2
//!
//! `checkin.keepalive_days` 的 **`0` 换了含义**：0.7.4 及更早是「不按有效期筛选 = 每轮全量
//! 轮换」，0.7.5 起是「关闭后台主动保活」，出厂默认也从 0 改成 7 天。配置**值**没变、字段名
//! 没变，只有语义变了——这种反转在设置包里是看不见的，只能靠包版本号区分：
//!
//! - 导出写 `version: 2`；
//! - 导入接受 **1 和 2**（1 = 0.7.4 及更早，缺失 `version` 也按 1 处理）；
//! - 导入 `version: 1` 的 `checkin` 段时，把旧语义的 `0` 改写成新默认 7 天
//!   （判据与读配置路径共用 [`rewrite_legacy_keepalive_days`]，见
//!   `configs::checkin::migrate_legacy_keepalive`），`version: 2` 的 `0` 原样保留。
//!
//! 注意「包形状版本」与「保活语义边界」是**两个**版本号：迁移判据只看后者
//! （[`KEEPALIVE_BUNDLE_SEMANTICS_VERSION`]）。将来因为别的形状变化把
//! [`SETTINGS_BUNDLE_VERSION`] 提到 3 时，`version: 2` 的包里 `0` 仍然是用户显式关闭，
//! 不会被迁移——这正是「判据不能写成 `version < SETTINGS_BUNDLE_VERSION`」的原因。
//!
//! **降级代价**：`version: 2` 的包不能被 0.7.4 及更早版本导入（那边只认 `version = 1`，
//! 会以「设置包版本不受支持」整包拒绝）。这是刻意的：让老版本静默把新语义的 `0`（关闭保活）
//! 读成「每轮全量轮换」比直接拒绝更糟——拒绝不动任何文件，用户换成同版本导出即可。

use super::*;
use crate::modules::locks;

/// 设置包版本：导出写这一版；导入接受 [`ACCEPTED_BUNDLE_VERSIONS`] 里的全部版本。
///
/// 2 与 1 的唯一差别是 `checkin.keepalive_days` 的 `0` 语义（见模块文档）。未来的形状变化
/// 同样靠提版本号 + 兼容分支处理，所以「接受哪些版本」必须是一张显式的表，而不是
/// 「等于当前版本」的严格比对——后者每升一次版本就会让上一版的包全部导入失败。
pub const SETTINGS_BUNDLE_VERSION: u64 = 2;

/// 本版本可以导入的设置包版本（含历史版本，升序）。
///
/// - `1`：0.7.4 及更早导出的包（`0` = 每轮全量轮换）；缺失 `version` 也按 1 处理；
/// - `2`：当前版本（`0` = 关闭后台保活）。
const ACCEPTED_BUNDLE_VERSIONS: [u64; 2] = [1, SETTINGS_BUNDLE_VERSION];

/// 设置包里 `checkin.keepalive_days` 的**保活语义边界**：包版本 < 它的包，`0` 还表示
/// 「每轮全量轮换」，导入时必须迁成新默认（见 [`bundle_uses_legacy_keepalive_semantics`]）。
///
/// 为什么单独一个常量，而不是复用现成的两个版本号：
/// - **不复用 [`SETTINGS_BUNDLE_VERSION`]**：那是「包**形状**的版本」。今天它恰好也是 2，
///   但将来因为别的原因（加字段 / 改形状）提到 3 时，`version: 2` 的包里 `0` 仍然是用户
///   显式「关闭」——若判据写成 `version < SETTINGS_BUNDLE_VERSION`，那些包会被静默改写成
///   7 天，正好是本轮修掉的静默反转的**镜像版**。两条时间线必须各自走。
/// - **不复用 `KEEPALIVE_POLICY_VERSION`**：那是**本地配置文件**里的版本号
///   （`keepalive_policy_version`），与包版本是两套独立编号，只是今天数值相同；
///   互相引用会让「配置文件版本涨到 3」意外改变「哪些包算旧语义」。
const KEEPALIVE_BUNDLE_SEMANTICS_VERSION: u64 = 2;

/// 该设置包版本的 `checkin.keepalive_days` 是否属于**旧语义**（`0` = 每轮全量轮换）。
///
/// 纯函数 + 独立常量：判据不随 [`SETTINGS_BUNDLE_VERSION`] 漂移，因此单测可以直接断言
/// 「v2 / v3 的 `0` 都保留、v1 才迁移」，而不是「只有等于当前形状版本才保留」。
fn bundle_uses_legacy_keepalive_semantics(version: u64) -> bool {
    version < KEEPALIVE_BUNDLE_SEMANTICS_VERSION
}

/// 允许打包的四份配置。
///
/// 顺序是**导入报告**（`imported`）的顺序，也是导出时组装 `configs` 的顺序；
/// 但 JSON 对象本身不保证键序（`serde_json::Map` 在未开 `preserve_order` 时按字典序输出），
/// 因此导入侧一律按键取值，不依赖顺序。
pub const SETTINGS_BUNDLE_KEYS: [&str; 4] = ["checkin", "travel", "rotate", "rateLimit"];

/// 导入串行化守卫：两个导入同时写四份配置会互相覆盖备份与回滚记录。
static SETTINGS_BUNDLE_LOCK: Mutex<()> = Mutex::new(());

/// 四份配置与备份目录的实际路径。
///
/// 单测注入临时目录，生产走 `store_dir()` / `backup_dir()`；导出与导入共用同一份路径表，
/// 避免两边各写一套文件名。
pub(crate) struct BundlePaths {
    pub(crate) checkin_config: PathBuf,
    pub(crate) checkin_logs: PathBuf,
    pub(crate) travel_config: PathBuf,
    pub(crate) travel_cache: PathBuf,
    pub(crate) rotate_config: PathBuf,
    pub(crate) rate_limit_config: PathBuf,
    pub(crate) backup_root: PathBuf,
}

impl BundlePaths {
    /// 生产路径：全部落在工具数据目录下。
    pub(crate) fn from_store() -> Self {
        Self {
            checkin_config: checkin_config_file(),
            checkin_logs: checkin_logs_file(),
            travel_config: travel_config_file(),
            travel_cache: travel_cache_file(),
            rotate_config: auto_rotate_config_file(),
            rate_limit_config: rate_limit_config_file(),
            backup_root: backup_dir(),
        }
    }

    fn checkin_value(&self) -> Value {
        load_checkin_config_at(&self.checkin_config, &self.checkin_logs)
    }

    fn travel_value(&self) -> Value {
        load_travel_config_at(&self.travel_config, &self.travel_cache)
    }

    fn rotate_value(&self) -> Value {
        load_auto_rotate_config_at(&self.rotate_config)
    }

    fn rate_limit_value(&self) -> Value {
        load_rate_limit_config_at(&self.rate_limit_config)
    }
}

/// 单字段类型白名单：类型不符的导入在边界就被拒绝，不会被静默降级成默认值。
#[derive(Clone, Copy)]
enum FieldKind {
    Bool,
    Integer,
    Text,
    TextList,
}

impl FieldKind {
    fn matches(self, value: &Value) -> bool {
        match self {
            FieldKind::Bool => value.is_boolean(),
            FieldKind::Integer => value.as_i64().is_some(),
            FieldKind::Text => value.is_string(),
            FieldKind::TextList => value
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_string)),
        }
    }
}

/// 每份配置的字段白名单（字段名与各 `save_*` 认可的键逐字一致）。
///
/// `checkin` 段里 `keepalive_shard_days` / `keepalive_only_when_due` /
/// `keepalive_jitter_min_ms` / `keepalive_jitter_max_ms` 是 Q1/Q20 新增的用户偏好：
/// 前两项此前只存在于配置文件、导出即丢（`pick_config` 只按白名单取值），后两项此前是
/// 硬编码常量。四个都是**增量**字段，出厂值与改造前行为等价，老设置包缺字段时按默认值
/// 补齐（见 [`field_is_optional`]），因此包版本保持 2、不升 3。
///
/// `keepalive_excluded_account_ids` 是 Q5 的保活独立排除名单（TextList）：
/// 与签到的 `excluded_account_ids` **两份独立名单**，同为增量字段，缺字段落空名单。
fn field_spec(key: &str) -> &'static [(&'static str, FieldKind)] {
    const CHECKIN: &[(&str, FieldKind)] = &[
        ("enabled", FieldKind::Bool),
        ("ai_enabled", FieldKind::Bool),
        ("excluded_account_ids", FieldKind::TextList),
        ("keepalive_excluded_account_ids", FieldKind::TextList),
        ("checkin_start", FieldKind::Text),
        ("checkin_end", FieldKind::Text),
        ("start_hour", FieldKind::Integer),
        ("end_hour", FieldKind::Integer),
        ("keepalive_days", FieldKind::Integer),
        ("keepalive_max_idle_hours", FieldKind::Integer),
        ("keepalive_shard_days", FieldKind::Integer),
        ("keepalive_only_when_due", FieldKind::Bool),
        ("keepalive_jitter_min_ms", FieldKind::Integer),
        ("keepalive_jitter_max_ms", FieldKind::Integer),
        ("lazy_refresh_hours", FieldKind::Integer),
    ];
    const TRAVEL: &[(&str, FieldKind)] = &[("enabled", FieldKind::Bool)];
    const ROTATE: &[(&str, FieldKind)] = &[
        ("enabled", FieldKind::Bool),
        ("check_interval_minutes", FieldKind::Integer),
        ("cooldown_minutes", FieldKind::Integer),
        ("min_gap_hours", FieldKind::Integer),
        ("min_urgency_hours", FieldKind::Integer),
        ("active_guard_minutes", FieldKind::Integer),
        ("min_remaining_credits", FieldKind::Integer),
    ];
    const RATE_LIMIT: &[(&str, FieldKind)] = &[
        ("enabled", FieldKind::Bool),
        ("hookOptOut", FieldKind::Bool),
        ("scanIdeLogs", FieldKind::Bool),
        ("crossClientInfer", FieldKind::Bool),
    ];
    match key {
        "checkin" => CHECKIN,
        "travel" => TRAVEL,
        "rotate" => ROTATE,
        _ => RATE_LIMIT,
    }
}

/// 该配置的出厂默认值（导出时补缺、导入前的归一化基线）。
fn default_for(key: &str) -> Value {
    match key {
        "checkin" => default_checkin_config(),
        "travel" => default_travel_config(),
        "rotate" => default_auto_rotate_config(),
        _ => default_rate_limit_config(),
    }
}

fn target_path<'a>(paths: &'a BundlePaths, key: &str) -> &'a Path {
    match key {
        "checkin" => &paths.checkin_config,
        "travel" => &paths.travel_config,
        "rotate" => &paths.rotate_config,
        _ => &paths.rate_limit_config,
    }
}

/// 备份目录里的文件名：与数据目录里的正式文件名一致，用户能直接认出来。
fn backup_name(key: &str) -> &'static str {
    match key {
        "checkin" => "auto_checkin_config.json",
        "travel" => "auto_travel_config.json",
        "rotate" => "auto_rotate_config.json",
        _ => "rate_limit_config.json",
    }
}

/// 按字段白名单从 `source` 取已知字段，缺失的用默认值补（导出用）。
///
/// 只取白名单里的键：即使磁盘上的配置被手工塞了额外字段，也不会被带进导出文件。
///
/// 输出对象**只由白名单键组成**（不是「在默认值对象上覆盖」，那会把不在白名单里的内部
/// 字段一并导出）：`keepalive_policy_version` 这类内部字段一旦出现在导出文件里，
/// 导入侧会按「未知字段」整体拒绝——而把它加进白名单又会要求它成为必填，老设置包
/// 反而导入不了。因此内部字段在这里被结构性地排除。
fn pick_config(key: &str, source: &Value) -> Value {
    let defaults = default_for(key);
    let mut out = serde_json::Map::new();
    for (name, _) in field_spec(key) {
        let value = source
            .get(*name)
            .cloned()
            .or_else(|| defaults.get(*name).cloned())
            .unwrap_or(Value::Null);
        out.insert((*name).to_string(), value);
    }
    Value::Object(out)
}

/// 读取设置包版本；不受支持的版本在这里就拒绝（任何文件都不会被改动）。
///
/// 缺 `version` 按 1 处理：最早的导出形态与手工拼的包都可能没有它，而那时的语义
/// 恰好等价于版本 1（`keepalive_days: 0` = 全量轮换）。
fn bundle_version(root: &Value) -> Result<u64, String> {
    let Some(version) = root.get("version") else {
        return Ok(1);
    };
    match version.as_u64() {
        Some(value) if ACCEPTED_BUNDLE_VERSIONS.contains(&value) => Ok(value),
        _ => Err(format!(
            "设置包版本不受支持（本版本只接受 version = {}–{}）",
            ACCEPTED_BUNDLE_VERSIONS[0], SETTINGS_BUNDLE_VERSION
        )),
    }
}

/// 落盘前的归一化：与各 `save_*` 的字段规则保持一致（时间段零填充、排除名单去重）。
///
/// `bundle_version` 只对 `checkin` 有用：包属于**旧语义**（< 保活语义边界，见
/// [`bundle_uses_legacy_keepalive_semantics`]）时 `keepalive_days == 0` 是「每轮全量轮换」，
/// 必须在 [`merge_checkin_config`] 盖上 `keepalive_policy_version: 2` **之前**改写成新默认——
/// 否则同一个 0 会被静默反转成「关闭后台保活」。
///
/// 注意判据用的是**保活语义边界**，不是包的形状版本：见 [`KEEPALIVE_BUNDLE_SEMANTICS_VERSION`]。
fn normalized_for_write(key: &str, cfg: &Value, bundle_version: u64) -> Value {
    if key == "checkin" {
        let mut value = cfg.clone();
        rewrite_legacy_keepalive_days(
            &mut value,
            bundle_uses_legacy_keepalive_semantics(bundle_version),
        );
        // 复用保存路径的归一化，避免「导出再导入」与「设置页保存」写出两种形状。
        return merge_checkin_config(&value);
    }
    pick_config(key, cfg)
}

/// 允许「包里没有、导入时按默认值补齐」的字段。
///
/// # 为什么需要这份例外（AGENTS.md 第 9 节的四件事）
///
/// 1. **理由**：导入校验要求白名单字段齐全，而新增字段在老设置包里必然不存在。
///    不豁免 == 所有存量设置包（用户手上那些文件）导出即废，属于破坏性回归；
///    豁免即可让「包的字段集合」向前兼容，包版本保持 2 而不是升 3。
/// 2. **影响**：老包里这几个字段缺失时落成出厂默认值（`keepalive_max_idle_hours: 72`、
///    `keepalive_shard_days: 7`、`keepalive_only_when_due: false`、抖动 `500/3000`、
///    保活排除名单为空），与改造前的行为完全等价，因此既不会让用户莫名关掉保活、
///    也不会改变请求节奏。代价是「包里显式写了默认值」与「包里没这个字段」在导入后
///    不可区分——这两者本来就应当等价。字段存在时类型仍按 [`field_spec`] 严格校验，
///    不会被静默降级。
/// 3. **后续计划**：长期保留。每新增一个 checkin 字段都必须在这里登记一次，
///    否则老设置包全部导入失败（CI 的 `import_older_bundle_*` 用例与用户会同时发现）。
/// 4. **登记位置**：本常量 + 本注释 + `docs/ARCHITECTURE.md` 的数据存储表
///    （`auto_checkin_config.json` 一行）。
fn field_is_optional(name: &str) -> bool {
    matches!(
        name,
        "ai_enabled"
            | "keepalive_max_idle_hours"
            | "keepalive_shard_days"
            | "keepalive_only_when_due"
            | "keepalive_jitter_min_ms"
            | "keepalive_jitter_max_ms"
            | "keepalive_excluded_account_ids"
    )
}

/// 校验单个配置对象：字段必须齐全且类型正确，未知字段一律拒绝。
fn validate_config(key: &str, value: &Value) -> Result<Value, String> {
    let Some(map) = value.as_object() else {
        return Err(format!("设置包里的 {key} 必须是 JSON 对象"));
    };
    let spec = field_spec(key);
    for (name, _) in spec {
        if !map.contains_key(*name) && !field_is_optional(name) {
            return Err(format!(
                "设置包里的 {key} 缺少字段 {name}（不完整的配置），已拒绝导入"
            ));
        }
    }
    for (name, field) in map {
        match spec.iter().find(|(known, _)| *known == name.as_str()) {
            Some((_, kind)) => {
                if !kind.matches(field) {
                    return Err(format!("设置包里的 {key}.{name} 类型不正确，已拒绝导入"));
                }
            }
            None => {
                return Err(format!(
                    "设置包里的 {key}.{name} 不是可导入的字段，已拒绝导入"
                ));
            }
        }
    }
    Ok(Value::Object(map.clone()))
}

/// 解析并校验整份设置包；返回待写入的 `(键, 归一化后的配置)` 列表。
///
/// 只允许包含部分键（用户可能只想搬其中一两份），但**每个出现的键都必须完整合法**。
fn parse_bundle(bundle: &Value) -> Result<Vec<(&'static str, Value)>, String> {
    let Some(root) = bundle.as_object() else {
        return Err("设置包必须是 JSON 对象".to_string());
    };
    let version = bundle_version(bundle)?;
    let Some(configs) = root.get("configs").and_then(Value::as_object) else {
        return Err("设置包缺少 configs 对象".to_string());
    };
    if configs.is_empty() {
        return Err("设置包的 configs 为空，没有可导入的配置".to_string());
    }
    for name in configs.keys() {
        if !SETTINGS_BUNDLE_KEYS.contains(&name.as_str()) {
            return Err(format!("设置包里出现未知配置项 {name}，已拒绝导入"));
        }
    }
    let mut entries = Vec::new();
    // 按 `SETTINGS_BUNDLE_KEYS` 的**声明顺序**遍历，逐个 `get`：JSON 对象本身不保证键序
    // （`serde_json::Map` 未开 `preserve_order` 时是 `BTreeMap`，键序恒为字节序），
    // 若改成 `for (key, value) in configs` 就会被字典序带走，导入报告的顺序随之变得不可断言。
    for key in SETTINGS_BUNDLE_KEYS {
        let Some(value) = configs.get(key) else {
            continue;
        };
        validate_config(key, value)?;
        entries.push((key, normalized_for_write(key, value, version)));
    }
    Ok(entries)
}

/// 导出设置包（生产路径）。
pub fn export_settings_bundle() -> Value {
    export_settings_bundle_at(&BundlePaths::from_store(), now_ms())
}

/// 导出设置包（可注入路径与时间，供单测使用）。
pub(crate) fn export_settings_bundle_at(paths: &BundlePaths, exported_at: i64) -> Value {
    json!({
        "version": SETTINGS_BUNDLE_VERSION,
        "exportedAt": exported_at,
        "configs": {
            "checkin": pick_config("checkin", &paths.checkin_value()),
            "travel": pick_config("travel", &paths.travel_value()),
            "rotate": pick_config("rotate", &paths.rotate_value()),
            "rateLimit": pick_config("rateLimit", &paths.rate_limit_value()),
        },
    })
}

/// 导入设置包（生产路径）。
pub fn import_settings_bundle(bundle: &Value) -> Result<Value, String> {
    import_settings_bundle_at(&BundlePaths::from_store(), bundle, now_ms())
}

/// 导入设置包（可注入路径与时间，供单测使用）。
pub(crate) fn import_settings_bundle_at(
    paths: &BundlePaths,
    bundle: &Value,
    at_ms: i64,
) -> Result<Value, String> {
    // 先全量校验：任何一项非法都在这里返回，配置文件一个字节都不会动。
    let entries = parse_bundle(bundle)?;
    // 纯串行化守卫（`Mutex<()>`）：中毒不携带数据，取回后继续——回滚记录在本次调用的栈上。
    let _guard = locks::recover(&SETTINGS_BUNDLE_LOCK);

    let backup_dir = paths.backup_root.join(format!("settings-import-{at_ms}"));
    std::fs::create_dir_all(&backup_dir).map_err(|e| format!("创建配置备份目录失败：{e}"))?;

    // 1) 逐份备份：不存在的文件记 None，回滚时按「原本没有」处理（删掉半写产物）。
    let mut snapshots: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    for (key, _) in &entries {
        let key = *key;
        let path = target_path(paths, key).to_path_buf();
        if path.exists() {
            let copy = backup_dir.join(backup_name(key));
            std::fs::copy(&path, &copy).map_err(|e| format!("备份 {key} 配置失败：{e}"))?;
            snapshots.push((path, Some(copy)));
        } else {
            snapshots.push((path, None));
        }
    }

    // 2) 写入：任一失败就整体回滚，不留「一半新一半旧」的配置。
    let mut imported: Vec<&'static str> = Vec::new();
    for (key, cfg) in entries {
        let path = target_path(paths, key);
        let content = serde_json::to_string_pretty(&cfg)
            .map_err(|e| format!("序列化 {key} 配置失败：{e}"))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建数据目录失败：{e}"))?;
        }
        if let Err(e) = atomic_write(path, &content) {
            rollback(&snapshots);
            return Err(format!("写入 {key} 配置失败，已回滚全部改动：{e}"));
        }
        imported.push(key);
    }

    Ok(json!({
        "imported": imported,
        "backupDir": backup_dir.to_string_lossy(),
        "importedAt": at_ms,
    }))
}

/// 用写入前的快照还原：有备份的复制回去，原本不存在的删除。
fn rollback(snapshots: &[(PathBuf, Option<PathBuf>)]) {
    for (path, backup) in snapshots {
        match backup {
            Some(copy) => {
                let _ = std::fs::copy(copy, path);
            }
            None => {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 临时沙箱：四份配置 + 备份目录。每个用例一份，避免并行测试互相干扰。
    fn temp_paths(label: &str) -> BundlePaths {
        let dir = std::env::temp_dir().join(format!(
            "workbuddy-shift-settings-bundle-{label}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        BundlePaths {
            checkin_config: dir.join("auto_checkin_config.json"),
            checkin_logs: dir.join("auto_checkin_logs.json"),
            travel_config: dir.join("auto_travel_config.json"),
            travel_cache: dir.join("travel_cache.json"),
            rotate_config: dir.join("auto_rotate_config.json"),
            rate_limit_config: dir.join("rate_limit_config.json"),
            backup_root: dir.join("backups"),
        }
    }

    fn read_bytes(path: &Path) -> Vec<u8> {
        std::fs::read(path).unwrap_or_default()
    }

    /// 一份**字段齐全**的 `checkin` 段（导入校验要求白名单字段全在、且没有多余字段）。
    ///
    /// `keepalive_days` 由调用方指定：这是版本 1 与版本 2 的唯一语义差异点。
    fn checkin_payload(keepalive_days: i64) -> Value {
        json!({
            "enabled": true,
            "excluded_account_ids": [],
            "checkin_start": "08:30",
            "checkin_end": "10:15",
            "start_hour": 6,
            "end_hour": 12,
            "keepalive_days": keepalive_days,
            "keepalive_max_idle_hours": 72,
            "lazy_refresh_hours": 12,
        })
    }

    /// 写入一组「非默认」配置，确保往返测试不会因为默认值相同而假通过。
    fn seed(paths: &BundlePaths) {
        std::fs::write(
            &paths.checkin_config,
            serde_json::to_string_pretty(&json!({
                "enabled": true,
                "excluded_account_ids": ["acc-1", "acc-2"],
                "checkin_start": "08:30",
                "checkin_end": "10:15",
                "start_hour": 6,
                "end_hour": 12,
                "keepalive_days": 3,
                "keepalive_max_idle_hours": 24,
                "lazy_refresh_hours": 12,
            }))
            .expect("序列化签到配置"),
        )
        .expect("写入签到配置");
        std::fs::write(&paths.travel_config, "{\"enabled\": true}").expect("写入旅行配置");
        std::fs::write(
            &paths.rotate_config,
            serde_json::to_string_pretty(&json!({
                "enabled": true,
                "check_interval_minutes": 7,
                "cooldown_minutes": 90,
                "min_gap_hours": 12,
                "min_urgency_hours": 48,
                "active_guard_minutes": 15,
                "min_remaining_credits": 120,
            }))
            .expect("序列化轮换配置"),
        )
        .expect("写入轮换配置");
        std::fs::write(
            &paths.rate_limit_config,
            serde_json::to_string_pretty(&json!({
                "enabled": false,
                "hookOptOut": true,
                "scanIdeLogs": false,
                "crossClientInfer": false,
            }))
            .expect("序列化限额配置"),
        )
        .expect("写入限额配置");
    }

    #[test]
    fn export_import_round_trip_keeps_four_configs() {
        let source = temp_paths("round-trip-source");
        seed(&source);
        let bundle = export_settings_bundle_at(&source, 1_700_000_000_000);

        assert_eq!(bundle["version"], json!(SETTINGS_BUNDLE_VERSION));
        assert_eq!(bundle["exportedAt"], json!(1_700_000_000_000_i64));
        let configs = bundle["configs"].as_object().expect("configs 必须是对象");
        // 只比集合、不比顺序：`serde_json::Map` 未开 preserve_order 时按键字典序输出，
        // 顺序不是契约的一部分（导入也都按键取值）。
        let mut exported_keys = configs.keys().cloned().collect::<Vec<_>>();
        exported_keys.sort();
        let mut expected_keys = SETTINGS_BUNDLE_KEYS
            .iter()
            .map(|key| key.to_string())
            .collect::<Vec<_>>();
        expected_keys.sort();
        assert_eq!(exported_keys, expected_keys);

        // 导入到另一份空沙箱：结果必须与导出的四份配置逐字一致。
        let target = temp_paths("round-trip-target");
        let report =
            import_settings_bundle_at(&target, &bundle, 1_700_000_100_000).expect("导入必须成功");
        // 报告顺序可以断言：`import_settings_bundle_at` 按 `SETTINGS_BUNDLE_KEYS` 的声明顺序
        // 逐个 `configs.get(key)` 推入，与 JSON 对象的键序无关。
        assert_eq!(
            report["imported"],
            json!(["checkin", "travel", "rotate", "rateLimit"])
        );

        let re_exported = export_settings_bundle_at(&target, 1_700_000_200_000);
        assert_eq!(re_exported["configs"], bundle["configs"]);
        // 备份目录落在备份根下，且包含四份原文件（目标侧原本不存在 → 备份为空目录）。
        assert!(target
            .backup_root
            .join("settings-import-1700000100000")
            .exists());
    }

    #[test]
    fn import_rejects_non_object_payload_without_touching_files() {
        let paths = temp_paths("reject-non-object");
        seed(&paths);
        let before: Vec<Vec<u8>> = [
            &paths.checkin_config,
            &paths.travel_config,
            &paths.rotate_config,
            &paths.rate_limit_config,
        ]
        .iter()
        .map(|path| read_bytes(path.as_path()))
        .collect();

        for payload in [json!("not-a-bundle"), json!([1, 2, 3]), json!(42)] {
            let error =
                import_settings_bundle_at(&paths, &payload, 1).expect_err("非法 JSON 必须被拒绝");
            assert!(error.contains("JSON 对象"), "{error}");
        }

        let after: Vec<Vec<u8>> = [
            &paths.checkin_config,
            &paths.travel_config,
            &paths.rotate_config,
            &paths.rate_limit_config,
        ]
        .iter()
        .map(|path| read_bytes(path.as_path()))
        .collect();
        assert_eq!(before, after, "被拒绝的导入不得改动任何配置文件");
    }

    #[test]
    fn import_rejects_unknown_key_without_touching_files() {
        let paths = temp_paths("reject-unknown-key");
        seed(&paths);
        let before = read_bytes(&paths.checkin_config);

        // 未知配置项（`update` 刻意不在白名单里：那份可能带代理口令）。
        let error = import_settings_bundle_at(
            &paths,
            &json!({ "version": 1, "configs": { "update": { "proxy": "http://example.com" } } }),
            1,
        )
        .expect_err("未知键必须被拒绝");
        assert!(error.contains("未知配置项 update"), "{error}");

        // 已知键里混入未知字段同样拒绝。
        let error = import_settings_bundle_at(
            &paths,
            &json!({ "version": 1, "configs": { "travel": { "enabled": true, "token": "x" } } }),
            1,
        )
        .expect_err("未知字段必须被拒绝");
        assert!(error.contains("token"), "{error}");

        assert_eq!(before, read_bytes(&paths.checkin_config));
    }

    #[test]
    fn import_rejects_partial_config_without_touching_files() {
        let paths = temp_paths("reject-partial");
        seed(&paths);
        let before: Vec<Vec<u8>> = [
            &paths.checkin_config,
            &paths.travel_config,
            &paths.rotate_config,
            &paths.rate_limit_config,
        ]
        .iter()
        .map(|path| read_bytes(path.as_path()))
        .collect();

        // 半截对象（只有 enabled）：整体拒绝，且不写任何一份（含合法的 travel）。
        let error = import_settings_bundle_at(
            &paths,
            &json!({
                "version": 1,
                "configs": {
                    "travel": { "enabled": true },
                    "checkin": { "enabled": true },
                }
            }),
            1,
        )
        .expect_err("半截对象必须被拒绝");
        assert!(error.contains("缺少字段"), "{error}");

        // 类型不符（`"true"` 字符串）：同样拒绝，不被静默降级。
        let error = import_settings_bundle_at(
            &paths,
            &json!({ "version": 1, "configs": { "travel": { "enabled": "true" } } }),
            1,
        )
        .expect_err("类型不符必须被拒绝");
        assert!(error.contains("类型不正确"), "{error}");

        let after: Vec<Vec<u8>> = [
            &paths.checkin_config,
            &paths.travel_config,
            &paths.rotate_config,
            &paths.rate_limit_config,
        ]
        .iter()
        .map(|path| read_bytes(path.as_path()))
        .collect();
        assert_eq!(before, after, "被拒绝的导入不得改动任何配置文件");
    }

    #[test]
    fn import_rejects_unsupported_version() {
        let paths = temp_paths("reject-version");
        seed(&paths);
        let before: Vec<Vec<u8>> = [
            &paths.checkin_config,
            &paths.travel_config,
            &paths.rotate_config,
            &paths.rate_limit_config,
        ]
        .iter()
        .map(|path| read_bytes(path.as_path()))
        .collect();

        // 只接受 1–2：3 与 99 都必须整包拒绝（版本校验在备份与写入之前）。
        for version in [3, 99] {
            let error = import_settings_bundle_at(
                &paths,
                &json!({ "version": version, "configs": { "travel": { "enabled": true } } }),
                1,
            )
            .expect_err("未知版本必须被拒绝");
            assert!(error.contains("版本不受支持"), "{error}");
            // 错误文案要说清接受哪几版（用户才知道该导什么包）。
            assert!(error.contains("1–2"), "{error}");
        }
        // 非数字版本同样拒绝。
        let error = import_settings_bundle_at(
            &paths,
            &json!({ "version": "2", "configs": { "travel": { "enabled": true } } }),
            1,
        )
        .expect_err("字符串版本必须被拒绝");
        assert!(error.contains("版本不受支持"), "{error}");

        let after: Vec<Vec<u8>> = [
            &paths.checkin_config,
            &paths.travel_config,
            &paths.rotate_config,
            &paths.rate_limit_config,
        ]
        .iter()
        .map(|path| read_bytes(path.as_path()))
        .collect();
        assert_eq!(before, after, "被拒绝的导入不得改动任何配置文件");
    }

    /// 版本 1 的包（0.7.4 及更早）：`keepalive_days == 0` 是旧语义「每轮全量轮换」。
    ///
    /// 导入必须把它落成新默认 7 天，并盖上 `keepalive_policy_version: 2`——
    /// 否则同一个 0 会被静默反转成「关闭后台保活」。
    #[test]
    fn import_v1_bundle_migrates_legacy_zero_keepalive_days() {
        let paths = temp_paths("import-v1-keepalive");
        let bundle = json!({
            "version": 1,
            "configs": { "checkin": checkin_payload(0) },
        });
        import_settings_bundle_at(&paths, &bundle, 1_700_000_000_000).expect("版本 1 必须能导入");

        let written: Value = serde_json::from_str(
            &std::fs::read_to_string(&paths.checkin_config).expect("读签到配置"),
        )
        .expect("解析签到配置");
        assert_eq!(
            written.get("keepalive_days").and_then(Value::as_i64),
            Some(KEEPALIVE_DEFAULT_DAYS),
            "旧语义的 0 必须迁移成新默认 7 天：{written}"
        );
        assert_eq!(
            written
                .get(KEEPALIVE_POLICY_VERSION_FIELD)
                .and_then(Value::as_i64),
            Some(KEEPALIVE_POLICY_VERSION),
            "落盘必须带新版本号：{written}"
        );

        // 缺 `version` 的包按 1 处理：同样的旧语义迁移。
        let paths = temp_paths("import-no-version-keepalive");
        import_settings_bundle_at(
            &paths,
            &json!({ "configs": { "checkin": checkin_payload(0) } }),
            1,
        )
        .expect("缺版本号的包按 1 处理");
        let written: Value = serde_json::from_str(
            &std::fs::read_to_string(&paths.checkin_config).expect("读签到配置"),
        )
        .expect("解析签到配置");
        assert_eq!(
            written.get("keepalive_days").and_then(Value::as_i64),
            Some(KEEPALIVE_DEFAULT_DAYS)
        );
    }

    /// 「包形状版本」与「保活语义边界」是两条独立的时间线：判据不得随
    /// [`SETTINGS_BUNDLE_VERSION`] 漂移。
    ///
    /// 这条用例**不引用** `SETTINGS_BUNDLE_VERSION` 作为期望值，所以在包版本涨到 3 之后
    /// 依然会证明「v2 / v3 的 `0` 保留、只有 v1 迁移」——否则将来提版本号时，`version: 2`
    /// 里用户显式关闭的 0 又会被静默改写成 7 天（本轮修掉的反转的镜像版）。
    #[test]
    fn keepalive_semantics_boundary_is_independent_of_bundle_shape_version() {
        assert!(
            bundle_uses_legacy_keepalive_semantics(1),
            "v1（0.7.4 及更早）的 0 是「每轮全量轮换」，必须迁移"
        );
        assert!(
            !bundle_uses_legacy_keepalive_semantics(2),
            "v2 的 0 是用户显式关闭，不得迁移"
        );
        assert!(
            !bundle_uses_legacy_keepalive_semantics(3),
            "未来形状版本 3 的 0 仍是显式关闭：判据不能跟着形状版本走"
        );
        assert!(!bundle_uses_legacy_keepalive_semantics(
            KEEPALIVE_BUNDLE_SEMANTICS_VERSION
        ));
        // 边界值本身是「新语义」，因此不存在「边界自身还要迁移」的歧义。
        assert_eq!(KEEPALIVE_BUNDLE_SEMANTICS_VERSION, 2);

        // 行为侧对照：即使形状版本一路涨，纯函数的结论也不会变。
        for version in [2u64, 3, 4, 99] {
            let mut value = json!({"keepalive_days": 0});
            assert!(
                !rewrite_legacy_keepalive_days(
                    &mut value,
                    bundle_uses_legacy_keepalive_semantics(version)
                ),
                "version={version} 的 0 不得被迁移"
            );
            assert_eq!(value["keepalive_days"], json!(0));
        }
    }

    /// 版本 2 的包：`keepalive_days == 0` 是用户的显式「关闭后台保活」，一个字节都不许改。
    #[test]
    fn import_v2_bundle_keeps_explicit_zero_keepalive_days() {
        let paths = temp_paths("import-v2-keepalive");
        let bundle = json!({
            "version": 2,
            "configs": { "checkin": checkin_payload(0) },
        });
        import_settings_bundle_at(&paths, &bundle, 1_700_000_000_000).expect("版本 2 必须能导入");

        let written: Value = serde_json::from_str(
            &std::fs::read_to_string(&paths.checkin_config).expect("读签到配置"),
        )
        .expect("解析签到配置");
        assert_eq!(
            written.get("keepalive_days").and_then(Value::as_i64),
            Some(0),
            "版本 2 的 0 是显式关闭，不得迁移：{written}"
        );
        assert_eq!(
            written
                .get(KEEPALIVE_POLICY_VERSION_FIELD)
                .and_then(Value::as_i64),
            Some(KEEPALIVE_POLICY_VERSION)
        );
    }

    #[test]
    fn import_older_bundle_without_idle_threshold_uses_default() {
        let paths = temp_paths("import-v2-without-idle-threshold");
        let mut checkin = checkin_payload(0);
        checkin
            .as_object_mut()
            .expect("checkin 配置对象")
            .remove("keepalive_max_idle_hours");
        import_settings_bundle_at(
            &paths,
            &json!({
                "version": 2,
                "configs": { "checkin": checkin },
            }),
            1_700_000_000_000,
        )
        .expect("旧格式设置包缺少新字段时应使用默认值");

        let written: Value = serde_json::from_str(
            &std::fs::read_to_string(&paths.checkin_config).expect("读取签到配置"),
        )
        .expect("解析签到配置");
        assert_eq!(written["keepalive_days"], json!(0));
        assert_eq!(written["keepalive_max_idle_hours"], json!(72));
    }

    /// 老设置包（连 Q1/Q20/Q5 的新字段都没有）必须能导入，且新字段落为出厂默认。
    ///
    /// 这是「设置包版本保持 2、不升 3」的**唯一依据**：新字段全是增量的，缺字段豁免即可
    /// 兼容。用例刻意从 [`checkin_payload`] 里逐个删掉新字段（而不是手写一份短对象），
    /// 保证它和真实老包的形状一致——真实老包只缺这些字段，其它字段是齐的。
    #[test]
    fn import_older_bundle_without_new_keepalive_fields_uses_defaults() {
        let paths = temp_paths("import-bundle-without-new-keepalive-fields");
        let mut checkin = checkin_payload(7);
        let map = checkin.as_object_mut().expect("checkin 配置对象");
        for field in [
            "keepalive_max_idle_hours",
            "keepalive_shard_days",
            "keepalive_only_when_due",
            "keepalive_jitter_min_ms",
            "keepalive_jitter_max_ms",
            // Q5：老包里根本没有保活排除名单，导入后必须是空名单（= 全部参与保活）。
            "keepalive_excluded_account_ids",
        ] {
            map.remove(field);
        }
        import_settings_bundle_at(
            &paths,
            &json!({ "version": 2, "configs": { "checkin": checkin } }),
            1_700_000_000_000,
        )
        .expect("老设置包缺少新增字段时必须能导入");

        let written: Value = serde_json::from_str(
            &std::fs::read_to_string(&paths.checkin_config).expect("读取签到配置"),
        )
        .expect("解析签到配置");
        assert_eq!(written["keepalive_max_idle_hours"], json!(72));
        assert_eq!(
            written["keepalive_shard_days"],
            json!(KEEPALIVE_SHARD_DAYS_DEFAULT)
        );
        assert_eq!(written["keepalive_only_when_due"], json!(false));
        assert_eq!(written["keepalive_jitter_min_ms"], json!(500));
        assert_eq!(written["keepalive_jitter_max_ms"], json!(3_000));
        // Q5：缺字段 → 空名单，且**不会**从签到的 `excluded_account_ids` 回填。
        assert_eq!(written["keepalive_excluded_account_ids"], json!([]));
        // 老字段照常沿用包里的值，不被默认值覆盖。
        assert_eq!(written["keepalive_days"], json!(7));
        assert_eq!(written["lazy_refresh_hours"], json!(12));
    }

    /// Q5：保活独立排除名单必须能进出设置包，且与签到那份名单互不影响。
    ///
    /// 这是「导出即丢」与「两份名单被悄悄合并」两个回归点的锁：
    /// 导出只按白名单取值，漏登记就等于用户换机后名单清空（该账号又开始被保活刷新）。
    #[test]
    fn export_import_round_trip_keeps_keepalive_excluded_accounts() {
        let source = temp_paths("roundtrip-keepalive-excluded-source");
        std::fs::write(
            &source.checkin_config,
            serde_json::to_string_pretty(&merge_checkin_config(&json!({
                "enabled": true,
                "excluded_account_ids": ["acc-checkin-off"],
                "keepalive_excluded_account_ids": ["acc-ka-off", "acc-ka-off-2"],
            })))
            .expect("序列化签到配置"),
        )
        .expect("写入签到配置");

        let bundle = export_settings_bundle_at(&source, 1);
        let exported = &bundle["configs"]["checkin"];
        assert_eq!(
            exported["keepalive_excluded_account_ids"],
            json!(["acc-ka-off", "acc-ka-off-2"]),
            "保活名单必须出现在导出文件里（否则导入回默认空名单 = 导出即丢）"
        );
        assert_eq!(exported["excluded_account_ids"], json!(["acc-checkin-off"]));

        let target = temp_paths("roundtrip-keepalive-excluded-target");
        import_settings_bundle_at(&target, &bundle, 2).expect("自己导出的包必须能导回");
        let written: Value = serde_json::from_str(
            &std::fs::read_to_string(&target.checkin_config).expect("读签到配置"),
        )
        .expect("解析签到配置");
        assert_eq!(
            written["keepalive_excluded_account_ids"],
            json!(["acc-ka-off", "acc-ka-off-2"]),
            "{written}"
        );
        assert_eq!(written["excluded_account_ids"], json!(["acc-checkin-off"]));
    }

    /// 包里的保活名单与保存路径走同一套归一化：去空、去重、忽略非字符串项。
    ///
    /// 注意两条**不同**的口径：导入校验（`field_spec`）要求 TextList 的每一项都是字符串，
    /// 混入数字会让整包被拒；归一化（`apply_id_list`）负责丢掉空串 / 纯空白并去重。
    #[test]
    fn import_normalizes_keepalive_excluded_account_ids() {
        let paths = temp_paths("import-normalized-keepalive-excluded");
        let mut checkin = checkin_payload(7);
        checkin["keepalive_excluded_account_ids"] = json!([" acc-a ", "acc-a", "", "  ", "acc-b"]);
        import_settings_bundle_at(
            &paths,
            &json!({ "version": 2, "configs": { "checkin": checkin } }),
            1,
        )
        .expect("空串 / 重复项不应导致整包拒绝");

        let written: Value = serde_json::from_str(
            &std::fs::read_to_string(&paths.checkin_config).expect("读签到配置"),
        )
        .expect("解析签到配置");
        // `" acc-a "` 与 `"acc-a"` 是两个不同的字符串（保存路径只丢空白项、不 trim 值），
        // 这里断言的是「空串 / 纯空白被丢掉，其余原样保留且去重」。
        assert_eq!(
            written["keepalive_excluded_account_ids"],
            json!([" acc-a ", "acc-a", "acc-b"]),
            "{written}"
        );

        // 非字符串项走的是**导入校验**（类型不符），整包拒绝且不落盘。
        let mut invalid = checkin_payload(7);
        invalid["keepalive_excluded_account_ids"] = json!(["acc-a", 7]);
        let error = import_settings_bundle_at(
            &paths,
            &json!({ "version": 2, "configs": { "checkin": invalid } }),
            2,
        )
        .expect_err("名单里混入非字符串必须被拒绝");
        assert!(
            error.contains("keepalive_excluded_account_ids"),
            "错误文案要指出是哪个字段：{error}"
        );
        let after: Value = serde_json::from_str(
            &std::fs::read_to_string(&paths.checkin_config).expect("读签到配置"),
        )
        .expect("解析签到配置");
        assert_eq!(
            after["keepalive_excluded_account_ids"],
            json!([" acc-a ", "acc-a", "acc-b"]),
            "被拒绝的导入不得改动已落盘的名单"
        );
    }

    /// Q1/Q20 的四个新字段在「导出 → 新机导入」后保持原值（`keepalive_shard_days` 曾是
    /// 导出即丢的字段，这条用例就是那个缺陷的回归锁）。
    #[test]
    fn export_import_round_trip_keeps_new_keepalive_preferences() {
        let source = temp_paths("roundtrip-new-keepalive-source");
        std::fs::write(
            &source.checkin_config,
            serde_json::to_string_pretty(&merge_checkin_config(&json!({
                "keepalive_days": 7,
                "keepalive_shard_days": 11,
                "keepalive_only_when_due": true,
                "keepalive_jitter_min_ms": 0,
                "keepalive_jitter_max_ms": 2_000,
            })))
            .expect("序列化签到配置"),
        )
        .expect("写入签到配置");

        let bundle = export_settings_bundle_at(&source, 1);
        let exported = &bundle["configs"]["checkin"];
        assert_eq!(exported["keepalive_shard_days"], json!(11));
        assert_eq!(exported["keepalive_only_when_due"], json!(true));
        assert_eq!(exported["keepalive_jitter_min_ms"], json!(0));
        assert_eq!(exported["keepalive_jitter_max_ms"], json!(2_000));

        let target = temp_paths("roundtrip-new-keepalive-target");
        import_settings_bundle_at(&target, &bundle, 2).expect("自己导出的包必须能导回");
        let written: Value = serde_json::from_str(
            &std::fs::read_to_string(&target.checkin_config).expect("读签到配置"),
        )
        .expect("解析签到配置");
        assert_eq!(written["keepalive_shard_days"], json!(11), "{written}");
        assert_eq!(written["keepalive_only_when_due"], json!(true), "{written}");
        assert_eq!(written["keepalive_jitter_min_ms"], json!(0), "{written}");
        assert_eq!(
            written["keepalive_jitter_max_ms"],
            json!(2_000),
            "{written}"
        );
    }

    /// 抖动上下限写反的包：导入不失败，落盘时交换成有序区间（保存路径同一套收敛）。
    #[test]
    fn import_swaps_inverted_jitter_bounds() {
        let paths = temp_paths("import-inverted-jitter");
        let mut checkin = checkin_payload(7);
        checkin["keepalive_jitter_min_ms"] = json!(3_000);
        checkin["keepalive_jitter_max_ms"] = json!(500);
        import_settings_bundle_at(
            &paths,
            &json!({ "version": 2, "configs": { "checkin": checkin } }),
            1,
        )
        .expect("区间写反不应导致整包拒绝");

        let written: Value = serde_json::from_str(
            &std::fs::read_to_string(&paths.checkin_config).expect("读取签到配置"),
        )
        .expect("解析签到配置");
        assert_eq!(written["keepalive_jitter_min_ms"], json!(500), "{written}");
        assert_eq!(
            written["keepalive_jitter_max_ms"],
            json!(3_000),
            "{written}"
        );
    }

    #[test]
    fn export_then_import_keeps_explicit_off_round_trip() {
        let source = temp_paths("roundtrip-v2-source");
        std::fs::write(
            &source.checkin_config,
            serde_json::to_string(&merge_checkin_config(&json!({
                "enabled": true,
                "keepalive_days": 0,
            })))
            .expect("序列化签到配置"),
        )
        .expect("写入签到配置");
        let bundle = export_settings_bundle_at(&source, 1);
        assert_eq!(bundle["version"], json!(SETTINGS_BUNDLE_VERSION));

        let target = temp_paths("roundtrip-v2-target");
        import_settings_bundle_at(&target, &bundle, 2).expect("自己导出的包必须能导回");
        let written: Value = serde_json::from_str(
            &std::fs::read_to_string(&target.checkin_config).expect("读签到配置"),
        )
        .expect("解析签到配置");
        assert_eq!(
            written.get("keepalive_days").and_then(Value::as_i64),
            Some(0),
            "往返一轮不得把「关闭」改成「7 天」：{written}"
        );
    }

    #[test]
    fn export_omits_unknown_fields_and_fills_defaults() {
        let paths = temp_paths("export-normalize");
        // 手工塞进额外字段的轮换配置：导出只保留白名单字段。
        std::fs::write(
            &paths.rotate_config,
            "{\"enabled\": true, \"check_interval_minutes\": 9, \"secret\": \"x\"}",
        )
        .expect("写入轮换配置");
        let bundle = export_settings_bundle_at(&paths, 1);
        let rotate = bundle["configs"]["rotate"].as_object().expect("轮换配置");
        assert_eq!(rotate.get("secret"), None);
        assert_eq!(rotate.get("check_interval_minutes"), Some(&json!(9)));
        // 缺失字段用默认值补齐，保证导出结果可以原样导回。
        assert_eq!(rotate.get("cooldown_minutes"), Some(&json!(120)));

        // 内部字段（保活政策版本）不得进导出文件：它不在白名单里，一旦被带出去，
        // 导入侧会按「未知字段」把整份设置包拒掉；而把它加进白名单又会要求它成为必填。
        // 用户偏好字段（分片天数）相反：Q1 修的就是「导出即丢」，因此必须出现在导出文件里。
        std::fs::write(
            &paths.checkin_config,
            "{\"enabled\": true, \"keepalive_days\": 0, \"keepalive_policy_version\": 2, \"keepalive_shard_days\": 11}",
        )
        .expect("写入签到配置");
        let checkin_bundle = export_settings_bundle_at(&paths, 2);
        let checkin = checkin_bundle["configs"]["checkin"]
            .as_object()
            .expect("签到配置");
        assert_eq!(checkin.get("keepalive_policy_version"), None);
        assert_eq!(checkin.get("keepalive_shard_days"), Some(&json!(11)));
        // 白名单里的保活阈值照常导出（0 = 用户显式关闭）。
        assert_eq!(checkin.get("keepalive_days"), Some(&json!(0)));
    }
}
