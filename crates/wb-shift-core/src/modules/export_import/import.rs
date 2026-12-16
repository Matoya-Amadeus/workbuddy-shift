//! 导入：解析/预览、合并结果与导入入口。

use super::*;

use crate::modules::auth_file;

/// 凭据字段的第三方别名（按优先级）：BuddyRelay 之类工具导出的是 camelCase。
///
/// 只用于**补齐**规范键，绝不覆盖已有合法 `access_token` / `refresh_token`。
const ACCESS_TOKEN_ALIASES: [&str; 2] = ["accessToken", "token"];
const REFRESH_TOKEN_ALIASES: [&str; 1] = ["refreshToken"];

/// 第三方号池「加密池密文」的前缀：本机无法解密，既不预览成可用凭据，也不入库。
const FOREIGN_CIPHER_PREFIX: &str = "enc:v1:";

/// 归一化一条导入记录：补齐 `access_token` / `refresh_token`，并把第三方字段
/// `expires_at` 映射为 `expiresAt`（毫秒）；其余字段原样保留。
///
/// - 规范键缺失、空串或不是凭据（普通对象 / 数字等）时，按 [`ACCESS_TOKEN_ALIASES`] /
///   [`REFRESH_TOKEN_ALIASES`] 的顺序回退；已有合法规范键时**不覆盖**。
/// - `expiresAt` 缺失 / null / 非数字时，才从 `expires_at` 归一（见 [`expires_at_to_millis`]）；
///   已有合法 `expiresAt` 时**不覆盖**。只影响展示与寿命判断，不改所有权 / 闸门。
/// - 只加键不改名、不裁剪：`$wbEncrypted` 信封、`auth_raw`、来源端自定义字段都必须原样
///   透传到账号库（信封依赖本机 keyblob 才能解密，改写即失效）。
fn normalize_import_record(item: &Value) -> Value {
    let Value::Object(source) = item else {
        return item.clone();
    };
    let mut record = source.clone();
    for (canonical, aliases) in [
        ("access_token", ACCESS_TOKEN_ALIASES.as_slice()),
        ("refresh_token", REFRESH_TOKEN_ALIASES.as_slice()),
    ] {
        if account::secret_value(item, canonical).is_some() {
            continue;
        }
        if let Some(value) = aliases
            .iter()
            .find_map(|alias| account::secret_value(item, alias))
        {
            record.insert(canonical.to_string(), value);
        }
    }
    normalize_expires_at(&mut record);
    Value::Object(record)
}

/// `expiresAt` 是否已经是可用数字：JSON 数字（整数或有限小数）；缺键 / null / 字符串 /
/// 其它类型都算无效，可以从 `expires_at` 补。
fn expires_at_is_valid(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Number(number)) => {
            number.as_i64().is_some() || number.as_f64().is_some_and(f64::is_finite)
        }
        _ => false,
    }
}

/// 仅在 `expiresAt` 缺失或无效时，把 `expires_at` 归一为毫秒并写入 `expiresAt`。
///
/// 第三方号池（如 BuddyRelay）导出 `expires_at`（秒 / 毫秒 / 数字字符串 / RFC3339 /
/// `YYYY-MM-DD HH:MM:SS` UTC）；解析失败或非法值直接忽略，不写 `expiresAt`。
fn normalize_expires_at(record: &mut serde_json::Map<String, Value>) {
    if expires_at_is_valid(record.get("expiresAt")) {
        return;
    }
    let Some(raw) = record.get("expires_at") else {
        return;
    };
    let Some(ms) = expires_at_to_millis(raw) else {
        return;
    };
    record.insert("expiresAt".to_string(), json!(ms));
}

/// 把 `expires_at` 的常见形态折算成毫秒时间戳。
///
/// - 数值：`< 100_000_000_000` 视为秒（×1000），否则视为毫秒原样；
/// - 字符串：纯数字串按同一规则；RFC3339 用 `chrono::DateTime::parse_from_rfc3339`；
///   `YYYY-MM-DD HH:MM:SS` 按 UTC 解析；
/// - 其余类型 / 非法值返回 `None`（调用方忽略，不写 `expiresAt`）。
fn expires_at_to_millis(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => {
            if let Some(raw) = number.as_i64() {
                Some(epoch_to_millis(raw))
            } else {
                number
                    .as_f64()
                    .filter(|f| f.is_finite())
                    .map(|f| epoch_to_millis(f as i64))
            }
        }
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Ok(raw) = trimmed.parse::<i64>() {
                return Some(epoch_to_millis(raw));
            }
            if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(trimmed) {
                return Some(parsed.timestamp_millis());
            }
            chrono::NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S")
                .ok()
                .map(|dt| dt.and_utc().timestamp_millis())
        }
        _ => None,
    }
}

/// 秒 / 毫秒二选一：小于 `100_000_000_000` 的值按秒（×1000），否则原样按毫秒。
fn epoch_to_millis(raw: i64) -> i64 {
    if raw < 100_000_000_000 {
        raw.saturating_mul(1000)
    } else {
        raw
    }
}

/// 该字段值是否为第三方加密池密文（`enc:v1:` 前缀，允许前导空白）。
///
/// 这类字符串既不是明文凭据、也不是 WorkBuddy 的 `$wbEncrypted` 信封：本机无法解密，
/// 导入后只会得到一条「看似有 token、实际不可用」的账号，因此单独识别并明确提示。
pub(super) fn is_foreign_ciphertext(value: &Value) -> bool {
    value
        .as_str()
        .map(str::trim_start)
        .is_some_and(|text| text.starts_with(FOREIGN_CIPHER_PREFIX))
}

/// 解析导出/导入文件文本：必须是 JSON 数组，或 `{ "accounts": [...] }` 包装对象。
///
/// 每项都会先经 [`normalize_import_record`] 归一化（第三方号池的 camelCase 凭据字段），
/// 预览与合并共用这份结果，保证「预览说有凭据」与「导入真的入库」口径一致。
/// 失败时返回带位置的明确错误文案（非法 JSON / 非数组 / 元素不是对象）。
pub fn parse_accounts_json(text: &str) -> Result<Vec<Value>, String> {
    if text.trim().is_empty() {
        return Err("文件内容为空".to_string());
    }
    let parsed: Value =
        serde_json::from_str(text).map_err(|e| format!("文件不是合法的 JSON：{e}"))?;
    let array = match &parsed {
        Value::Array(array) => array,
        // 第三方号池常见 `{ "accounts": [...] }` 包装：只认这一层，别的一律当非数组。
        Value::Object(map) => map
            .get("accounts")
            .and_then(Value::as_array)
            .ok_or_else(|| "文件内容应为 JSON 数组（账号列表）".to_string())?,
        _ => return Err("文件内容应为 JSON 数组（账号列表）".to_string()),
    };
    for (index, item) in array.iter().enumerate() {
        if !item.is_object() {
            return Err(format!("文件第 {} 项不是合法的账号对象", index + 1));
        }
    }
    Ok(array.iter().map(normalize_import_record).collect())
}

/// 生成导入文件的脱敏预览（含文件内索引，不含 token）。
///
/// 展示字段（uid/nickname/email）一律走 `account::display_value` 折叠，与账号
/// 列表接口同口径：WorkBuddy 5.6 加密信封等对象/数组不得漏进前端渲染路径，
/// 否则会被当作 React 子节点渲染导致整树卸载（issue #100）。
/// `encrypted` 标记 access_token 为加密信封：可导入，但仅切换可用。
/// `foreignEncrypted` 标记第三方号池的 `enc:v1:` 密文：本机无法解密，既不算有凭据、
/// 也不入库（前端据此展示「加密池密文」而不是「缺少 token」）。
pub fn preview_accounts(text: &str) -> Result<Value, String> {
    let array = parse_accounts_json(text)?;
    let items: Vec<Value> = array
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let foreign_encrypted = item.get("access_token").is_some_and(is_foreign_ciphertext);
            json!({
                "index": index,
                "uid": account::display_value(item, "uid"),
                "nickname": account::display_value(item, "nickname"),
                "email": account::display_value(item, "email"),
                "hasToken": !foreign_encrypted
                    && account::secret_value(item, "access_token").is_some(),
                "encrypted": account::is_envelope(item, "access_token"),
                "foreignEncrypted": foreign_encrypted,
            })
        })
        .collect();
    Ok(json!({ "accounts": items, "total": array.len() }))
}

/// 单条导入记录的合并动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MergeOutcome {
    /// 追加为新账号。
    Appended,
    /// 覆盖同 uid 的本地账号（保留导入记录原样）。
    Overwritten,
    /// 缺少可导入凭据（缺失 / 空串 / 普通对象），跳过。
    Skipped,
}

/// 导入记录补齐凭据来源（R6-01）。
///
/// 口径（见 `执行默认`）：**导出/导入保留该字段**——备份自带 `credentialSource` 时原样保留
/// （同一台机器导出再导入，账号的刷新策略不该被改写）。备份**没有**该字段（旧备份、第三方
/// 号池导出）时按 [`account::CredentialSource::Import`] 保守处理：备份无法区分来源，而
/// 误判成 `oauth` 会让本工具用导入的旧 refresh token 去刷，把另一台机器上的客户端顶掉。
///
/// 必须在 `inherit_local_fields` **之前**调用：一旦这里补上了键，本地值的继承就不会生效——
/// 这正是「备份里的 token 已经替换了本地 token，来源也随之变成 import」的正确语义。
fn apply_import_credential_source(record: &mut Value) {
    if account::explicit_credential_source(record).is_some() {
        return;
    }
    account::set_credential_source(record, account::CredentialSource::Import);
}

/// 纯函数：把一条导入记录合并进账号列表。
///
/// 按 uid 去重：同 uid 覆盖（保留导入记录原样）；uid 缺失或无法匹配则追加。
/// 凭据判定与采集口径一致（`account::secret_value`）：非空明文串或
/// `$wbEncrypted` 加密信封均可入库，缺失 / 空串 / 普通对象跳过；
/// 第三方 `enc:v1:` 密文同样跳过（本机解不开，写进账号库等于留下一条不可用凭据）。
pub(super) fn merge_import_record(accounts: &mut Vec<Value>, item: &Value) -> MergeOutcome {
    let Some(token) = account::secret_value(item, "access_token") else {
        return MergeOutcome::Skipped;
    };
    if is_foreign_ciphertext(&token) {
        return MergeOutcome::Skipped;
    }
    if let Some(uid) = account::get_str(item, "uid").as_deref() {
        if let Some(existing) = accounts
            .iter_mut()
            .find(|a| account::get_str(a, "uid").as_deref() == Some(uid))
        {
            let mut replaced = item.clone();
            // 凭据来源：备份带了就保留，没带就按 `import`（见 `apply_import_credential_source`）。
            apply_import_credential_source(&mut replaced);
            // 吊销状态（Q24）：导入 = **换了一份凭据**，上一代凭据的「已确认吊销」结论不
            // 该跟着这批新 token 走。必须在继承**之前**写空值：`needs_relogin*` 已进
            // `account::LOCAL_ACCOUNT_FIELDS`（官方重采不得抹掉吊销标记），不显式挡一下，
            // 继承阶段就会把本地标记原样补回来 —— 用户明明刚导入了一份好凭据，卡片却
            // 一直显示「需重新登录（已确认吊销）」，且自动续期被永久关掉。
            account::clear_relogin_state(&mut replaced);
            // 本地展示字段（备注 / 显示选择 / 标记）：备份未携带时保留本地值；
            // 备份自带则以备份为准（导入即恢复用户当时的展示配置）。
            // 白名单见 `account::LOCAL_ACCOUNT_FIELDS`——导入**旧备份**（不含 mark）时
            // 漏掉 `mark` 会把本地标记整条覆盖掉（R5-04）。
            account::inherit_local_fields(existing, &mut replaced);
            // 账号库不允许出现无 id 记录（删除按 id、列表 key、导出选择都依赖
            // id）：优先保留本地 id；本地也是无 id 的历史脏数据时补一个。
            if account::get_str(&replaced, "id").is_none() {
                replaced["id"] = account::get_str(existing, "id")
                    .map(Value::String)
                    .unwrap_or_else(|| Value::String(uuid::Uuid::new_v4().to_string()));
            }
            *existing = replaced;
            return MergeOutcome::Overwritten;
        }
    }
    // 追加同样必须带 id：缺 id 的记录在刷新回写时无法被按 id 覆盖，会被
    // 反复追加副本（issue #111）。
    let mut appended = item.clone();
    apply_import_credential_source(&mut appended);
    if account::get_str(&appended, "id").is_none() {
        appended["id"] = Value::String(uuid::Uuid::new_v4().to_string());
    }
    accounts.push(appended);
    MergeOutcome::Appended
}

/// 纯函数：解析文件文本并按选中索引把记录合并进账号列表，返回计数。
///
/// 不做文件读写，便于单测。索引越界视为跳过。
pub fn merge_import_records(
    accounts: &mut Vec<Value>,
    text: &str,
    indexes: &[usize],
) -> Result<ImportResult, String> {
    let array = parse_accounts_json(text)?;
    let mut result = ImportResult::default();
    for &index in indexes {
        match array.get(index) {
            None => result.skipped += 1,
            Some(item) => match merge_import_record(accounts, item) {
                MergeOutcome::Appended => result.imported += 1,
                MergeOutcome::Overwritten => {
                    result.imported += 1;
                    result.overwritten += 1;
                }
                MergeOutcome::Skipped => result.skipped += 1,
            },
        }
    }
    Ok(result)
}

/// 导入：读账号库 → 合并 → 写回，返回计数。
///
/// **不做探活**（Q25 之前的既有行为）：离线导入、旧调用方、以及"只想先备份账号"的
/// 场景都走这条路径。要带探活请用 [`import_accounts_probed`]。
pub fn import_accounts(text: &str, indexes: &[usize]) -> Result<ImportResult, String> {
    // 与刷新/切号共用 credentials.lock：导入是整条记录的替换，不能和「刷新拿到新代
    // 正在写回」交叉读写，否则会用导入快照盖掉刚续期的新令牌（issue #202 的形态）。
    // 抢不到就立即失败、一个字节都不写；owner 状态（另一把锁）在释放凭据锁之后写。
    let lock = auth_file::try_acquire_credential_write_lock()
        .map_err(|reason| format!("凭据写入正忙（{reason}），本次导入未改动账号库；请稍后重试"))?;
    let mut accounts = account::load_accounts();
    let before = ownership_snapshot(&accounts);
    let result = merge_import_records(&mut accounts, text, indexes)?;
    account::save_accounts(&accounts).map_err(|e| format!("保存账号库失败：{e}"))?;
    drop(lock);
    note_imported_ownership(&before, &accounts);
    Ok(result)
}

/// 导入前快照：账号 id → 明文 RT 指纹（用于识别本次真正新增/替换的账号）。
pub(super) fn ownership_snapshot(accounts: &[Value]) -> Vec<(String, String)> {
    accounts
        .iter()
        .filter_map(|account| {
            account::get_str(account, "id").map(|id| {
                (
                    id,
                    crate::modules::credential_owner::credential_fingerprint_of(account),
                )
            })
        })
        .collect()
}

/// 导入落盘后的所有权迁移：**任何新增或凭据变化的账号一律标 unknown（零 RT）**。
///
/// 旧导出/备份/第三方号池里的 RT 无法证明代次，也不能证明没有被别的客户端消费过；
/// 它只能作为“账号资料备份”入库，不能直接获得刷新能力。已确认吊销的账号保持 revoked
/// —— 导入不得把“已拒绝的 family”洗白（用户必须重新 OAuth 授权才能恢复）。
pub(super) fn note_imported_ownership(before: &[(String, String)], accounts: &[Value]) {
    for account in accounts {
        let Some(id) = account::get_str(account, "id") else {
            continue;
        };
        let fingerprint = crate::modules::credential_owner::credential_fingerprint_of(account);
        let unchanged = before
            .iter()
            .any(|(before_id, before_fp)| before_id == &id && before_fp == &fingerprint);
        if !unchanged {
            crate::modules::credential_owner::note_import(account);
        }
    }
}

// ---------------------------------------------------------------------------
// Q25：导入前的只读探活
//
// 现象：导入 11 个账号后 11 秒内 4 个直接 `invalid_grant`——旧实现只做格式校验，
// 已被服务端消耗/吊销的 token 照样写进账号库，失败要等下一次切换或续期才暴露。
//
// 三条硬约束（执行总纲附录 A 已拍板，不要自选）：
//
// 1. **只发一次请求、绝不触发续期**。这里刻意**不用** `credits::http::authenticated_post*`
//    与 `official_usage::fetch_account_usage`：它们内部都会走 `ensure_fresh_token_with_trigger`
//    并在 401 时调一次刷新接口。刷新本身就是一次轮换（会引爆 Q23/Q24 治的病），
//    拿它当探活等于用一颗炸弹去测另一颗炸弹。因此这里自写最小请求：直接用
//    `account::build_auth_headers` 构造 Bearer，配 `config::http_request_with_status` 发一次，
//    只按**传输层状态码**判定结论，失败也不重试、不刷新。
// 2. **结论只做标记与提示，不阻止导入**（已拍板）：用户可能只想先备份账号。废票由
//    Q23/Q24 在刷新路径上拦住，不靠导入拦截。
// 3. **网络失败按"未知"**：TLS/超时/DNS 失败都不能把一个可用账号标成失效。
//
// 判定口径：200 = 有效；401 = 失效（需重新登录）；403 = 未知（权限不足 ≠ 失效）；
// 其它状态码 / 网络失败 / 超时 = 未知。
//
// 请求方法说明（与"只发一次 GET"的字面差异，已登记）：官方用量接口
// `billing/meter/get-user-request-usage` 是 **POST 查询**接口（全仓既有取数路径
// `official_usage` 也只用 POST）。对它发 GET 会拿到 405/404，探活结论会一律落成
// "未知"，等于让这条止血措施失效——那比方法名不一致严重得多。所以这里用 POST +
// 最小 body（`pageSize: 1`），**不变量仍是"每个账号只发一次、绝不刷新"**。
// ---------------------------------------------------------------------------

/// 探活结论：token 有效。
pub const PROBE_STATUS_VALID: &str = "valid";
/// 探活结论：服务端明确拒绝（401），账号需重新登录。
pub const PROBE_STATUS_INVALID: &str = "invalid";
/// 探活结论：无法判定（403 / 其它状态码 / 网络失败 / 超时 / 未探活）。
pub const PROBE_STATUS_UNKNOWN: &str = "unknown";

/// 探活并发上限（附录 A：请求节奏池默认 3）。
const PROBE_CONCURRENCY: usize = 3;
/// 单个账号探活的抖动下界（毫秒，附录 A：200–600ms）。
const PROBE_JITTER_MIN_MS: u64 = 200;
/// 单个账号探活的抖动上界（毫秒）。
const PROBE_JITTER_MAX_MS: u64 = 600;
/// 单个账号探活的超时：必须远小于全局 30s 客户端超时，一个慢账号不能拖住整批导入。
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// 单账号探活结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ProbeOutcome {
    /// `valid` / `invalid` / `unknown`（见 `PROBE_STATUS_*`）。
    pub(super) status: &'static str,
    /// 传输层状态码；未发出请求或网络失败时为 `None`。
    pub(super) http_status: Option<u16>,
    /// 可读原因（未知态必填，用于"为什么不判定"）。
    pub(super) reason: Option<String>,
}

impl ProbeOutcome {
    fn new(status: &'static str, http_status: Option<u16>, reason: Option<String>) -> Self {
        Self {
            status,
            http_status,
            reason,
        }
    }

    /// 未发出请求（凭据不可用于探活）。
    fn not_probed(reason: &str) -> Self {
        Self::new(PROBE_STATUS_UNKNOWN, None, Some(reason.to_string()))
    }

    /// 已发出请求但无法判定。
    fn unknown(http_status: Option<u16>, reason: String) -> Self {
        Self::new(PROBE_STATUS_UNKNOWN, http_status, Some(reason))
    }
}

/// 单测用：把探活目标 URL 指到本地桩（默认按档位走官方用量接口）。
#[cfg(test)]
static PROBE_URL_OVERRIDE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// 单测用：设置/清除探活 URL 覆盖。
#[cfg(test)]
pub(super) fn set_probe_url_override(url: Option<String>) {
    // 仅测试夹具使用；中毒只可能来自用例 panic，可安全恢复。
    *crate::modules::locks::recover(&PROBE_URL_OVERRIDE) = url;
}

/// 取本次探活的目标 URL。
///
/// 默认按档位选官方用量接口（与 `official_usage::official_usage_url_for` 同一对常量，
/// 不在这里另写一份域名）。**不做路径候选回落**：探活只允许发一次请求，
/// 404 也只落"未知"。
fn probe_url(account: &Value) -> String {
    #[cfg(test)]
    if let Some(url) = crate::modules::locks::recover(&PROBE_URL_OVERRIDE).clone() {
        return url;
    }
    match account::variant_of(account) {
        crate::modules::variant::WbVariant::Cn => {
            crate::modules::official_usage::OFFICIAL_USAGE_URL.to_string()
        }
        crate::modules::variant::WbVariant::Ai => {
            crate::modules::official_usage::AI_OFFICIAL_USAGE_URL.to_string()
        }
    }
}

/// 从 URL 里取出 `scheme://host[:port]`，用作 `Origin` / `Referer`。
///
/// 必须跟着**本次请求的 host** 走：网关会校验 Origin 与 Host 的一致性，
/// 国际版账号带上国内 Origin 会被直接拒（与 `credits::http::request_origin` 同口径）。
fn origin_of(url: &str) -> &str {
    let Some(scheme_end) = url.find("://") else {
        return url;
    };
    let rest = &url[scheme_end + 3..];
    match rest.find('/') {
        Some(index) => &url[..scheme_end + 3 + index],
        None => url,
    }
}

/// 探活请求头：与 `credits::http::resource_auth_headers` 同一组（后者是 `pub(super)`，
/// 跨模块取不到，这里按同一口径复制一份；改一处必须同步另一处）。
///
/// `Authorization` 由 `account::build_auth_headers` 产出；调用前必须确认
/// access token 是**明文**——信封态会产出空 `Bearer`，那种请求必然 401，
/// 会把"无法探活"误判成"已失效"。
fn probe_headers(account: &Value, origin: &str) -> std::collections::HashMap<String, String> {
    let mut headers = account::build_auth_headers(account);
    headers.insert("X-Client-Platform".to_string(), "web".to_string());
    headers.insert(
        "Accept".to_string(),
        "application/json, text/plain, */*".to_string(),
    );
    headers.insert("Origin".to_string(), origin.to_string());
    headers.insert(
        "Referer".to_string(),
        format!("{origin}/profile/plans-usage"),
    );
    headers
}

/// 探活请求体：官方用量接口的最小查询（当天窗口、只取 1 条）。
fn probe_body() -> Value {
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    json!({
        "startTime": format!("{today} 00:00:00"),
        "endTime": format!("{today} 23:59:59"),
        "pageNum": 1,
        "pageSize": 1,
    })
}

/// 单次探活的抖动（200–600ms）：避免 N 个账号在同一毫秒打同一个网关。
///
/// 不引入 `rand` 依赖（新依赖要改 Cargo.lock，收益不抵成本）：纳秒位足以把同批请求
/// 打散到毫秒级不同时刻，抖动本身只是"别撞一起"，不需要密码学随机。
fn probe_jitter_ms() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos() as u64)
        .unwrap_or(0);
    let span = PROBE_JITTER_MAX_MS - PROBE_JITTER_MIN_MS + 1;
    PROBE_JITTER_MIN_MS + nanos % span
}

/// 响应体里的业务码（`code` 或 `data.code`，数字或数字串）。
fn probe_business_code(response: &Value) -> Option<i64> {
    fn parse_code(value: &Value) -> Option<i64> {
        value
            .as_i64()
            .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
    }
    response
        .get("code")
        .and_then(parse_code)
        .or_else(|| response.get("data")?.get("code").and_then(parse_code))
}

/// 状态码 + 响应体 → 探活结论。
///
/// 传输层状态码优先：网关的 401/403 是权威信号，响应体可能只是被净化的错误页。
/// 2xx 时再看业务码兜底（部分网关先回 200 再在 body 里写 401）。
pub(super) fn classify_probe(status: Option<u16>, response: &Value) -> ProbeOutcome {
    match status {
        None => ProbeOutcome::unknown(
            None,
            "网络失败或请求未完成，无法判定（未标记为失效）".to_string(),
        ),
        Some(401) => ProbeOutcome::new(
            PROBE_STATUS_INVALID,
            Some(401),
            Some("服务端返回 401：凭据已被消耗或吊销，需重新登录".to_string()),
        ),
        Some(403) => ProbeOutcome::unknown(
            Some(403),
            "服务端返回 403（权限不足），不等于凭据失效".to_string(),
        ),
        Some(code) if (200..300).contains(&code) => match probe_business_code(response) {
            Some(401) => ProbeOutcome::new(
                PROBE_STATUS_INVALID,
                Some(code),
                Some("接口业务码 401：凭据已失效，需重新登录".to_string()),
            ),
            Some(403) => ProbeOutcome::unknown(
                Some(code),
                "接口业务码 403（权限不足），不等于凭据失效".to_string(),
            ),
            _ => ProbeOutcome::new(PROBE_STATUS_VALID, Some(code), None),
        },
        Some(code) => {
            ProbeOutcome::unknown(Some(code), format!("接口返回 {code}，无法判定凭据是否有效"))
        }
    }
}

/// 探活单条导入记录：**最多发一次请求，绝不刷新、绝不重试**。
async fn probe_record(record: &Value) -> ProbeOutcome {
    // 凭据不可用于探活时一个字节都不发：信封态（`$wbEncrypted`）与第三方 `enc:v1:`
    // 密文本机解不开，发出去只会得到"空 Bearer + 401"这种假结论。
    let Some(token) = account::secret_value(record, "access_token") else {
        return ProbeOutcome::not_probed("凭据缺失，无法探活（未标记为失效）");
    };
    if account::is_envelope_value(&token) {
        return ProbeOutcome::not_probed("凭据为 WorkBuddy 加密信封，无法探活（未标记为失效）");
    }
    if is_foreign_ciphertext(&token) {
        return ProbeOutcome::not_probed("凭据为第三方加密池密文，本机无法探活（未标记为失效）");
    }

    let url = probe_url(record);
    let headers = probe_headers(record, origin_of(&url));

    tokio::time::sleep(std::time::Duration::from_millis(probe_jitter_ms())).await;
    let request = crate::modules::config::http_request_with_status(
        &url,
        "POST",
        Some(probe_body()),
        Some(&headers),
    );
    match tokio::time::timeout(PROBE_TIMEOUT, request).await {
        Ok((response, status)) => classify_probe(status, &response),
        Err(_) => ProbeOutcome::unknown(
            None,
            format!(
                "探活超时（{}s），无法判定（未标记为失效）",
                PROBE_TIMEOUT.as_secs()
            ),
        ),
    }
}

/// 把一条探活结论投影成导入结果里的逐账号条目（脱敏：不含 token）。
fn probe_value(index: usize, record: &Value, outcome: &ProbeOutcome) -> Value {
    json!({
        "index": index,
        "accountId": account::get_str(record, "id"),
        "uid": account::display_value(record, "uid"),
        "nickname": account::display_value(record, "nickname"),
        "email": account::display_value(record, "email"),
        "status": outcome.status,
        "httpStatus": outcome.http_status,
        "reason": outcome.reason,
    })
}

/// 并发（上限 [`PROBE_CONCURRENCY`]）探活选中记录，按 `indexes` 顺序返回逐账号条目。
///
/// 单个账号失败（网络 / 超时 / 异常状态码）只影响它自己那一条，不会中断整次导入。
/// `pub(super)`：明文导入与加密导入共用这一份实现（「每账号一次请求」只能有一处）。
pub(super) async fn probe_records(records: &[Value], indexes: &[usize]) -> Vec<Value> {
    // 去重但保序：同一个索引被重复勾选时不该探两次（每次都是一次真实请求）。
    let mut unique: Vec<usize> = Vec::with_capacity(indexes.len());
    for &index in indexes {
        if records.get(index).is_some() && !unique.contains(&index) {
            unique.push(index);
        }
    }

    let mut probes: Vec<Value> = Vec::with_capacity(unique.len());
    // 用 `chunks` + `tokio::join!` 而不是 `spawn`：并发度固定为 3，不依赖调用方一定在
    // tokio runtime 的 `spawn` 上下文里，也不引入 JoinSet 的错误分支。
    for chunk in unique.chunks(PROBE_CONCURRENCY) {
        match chunk {
            [first] => {
                let outcome = probe_record(&records[*first]).await;
                probes.push(probe_value(*first, &records[*first], &outcome));
            }
            [first, second] => {
                let (a, b) = tokio::join!(
                    probe_record(&records[*first]),
                    probe_record(&records[*second])
                );
                probes.push(probe_value(*first, &records[*first], &a));
                probes.push(probe_value(*second, &records[*second], &b));
            }
            [first, second, third] => {
                let (a, b, c) = tokio::join!(
                    probe_record(&records[*first]),
                    probe_record(&records[*second]),
                    probe_record(&records[*third])
                );
                probes.push(probe_value(*first, &records[*first], &a));
                probes.push(probe_value(*second, &records[*second], &b));
                probes.push(probe_value(*third, &records[*third], &c));
            }
            // `PROBE_CONCURRENCY == 3` 且 `chunks` 的块长 ∈ 1..=3，其余分支不可达。
            _ => {}
        }
    }
    probes
}

/// 导入（带探活）：解析 → **先探活** → 合并 → 写回。
///
/// - `skip_probe = true` 时行为与改造前**逐字一致**（`import_accounts` 那条路径），
///   离线导入、旧调用方都靠它；
/// - 探活结论只进 `ImportResult::probes`，**不改变** imported / skipped / overwritten，
///   也不会因为"已失效"就拒绝导入（已拍板：用户可能只想先备份）；
/// - 探活在写账号库**之前**完成，所以"探活期间被用户关掉进程"不会留下半条账号。
pub async fn import_accounts_probed(
    text: &str,
    indexes: &[usize],
    skip_probe: bool,
) -> Result<ImportResult, String> {
    if skip_probe {
        return import_accounts(text, indexes);
    }
    let records = parse_accounts_json(text)?;
    let probes = probe_records(&records, indexes).await;
    // 探活可能持续十几秒；合并/写回这一段必须与刷新写回互斥（见 import_accounts 注释）。
    let lock = auth_file::try_acquire_credential_write_lock()
        .map_err(|reason| format!("凭据写入正忙（{reason}），本次导入未改动账号库；请稍后重试"))?;
    let mut accounts = account::load_accounts();
    let before = ownership_snapshot(&accounts);
    let mut result = merge_import_records(&mut accounts, text, indexes)?;
    result.probes = probes;
    account::save_accounts(&accounts).map_err(|e| format!("保存账号库失败：{e}"))?;
    drop(lock);
    note_imported_ownership(&before, &accounts);
    Ok(result)
}
