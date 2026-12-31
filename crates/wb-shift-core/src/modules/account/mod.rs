//! 账号存储：读取/写入 `~/.workbuddy-shift/accounts.json`，与 Python 版共享数据目录。
//!
//! 对照 server.py `load_accounts` / `save_accounts` / `find_account` /
//! `account_display_name` / `account_meta`。

use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;

use crate::modules::config::{accounts_file, atomic_write, now_ms};
use crate::modules::variant::WbVariant;

/// 判断字段是否为 WorkBuddy 5.6 加密信封对象（`{$wbEncrypted, envelope}`）。
///
/// 导出导入预览与采集共用同一判定，不要在调用方复制实现。
pub fn is_envelope(v: &Value, key: &str) -> bool {
    v.get(key).is_some_and(is_envelope_value)
}

/// 判断一个**已取出的值**是否为加密信封对象。
///
/// 与 [`is_envelope`] 同源（后者转发到这里），供「凭据已经被 `secret_value` 取出来、
/// 只剩值本身」的场景使用（刷新侧判定 live 快照即为此，R6-01）。不要在调用方另写一份
/// `map.contains_key("$wbEncrypted")`：信封形态一旦演化，两处会分裂。
pub fn is_envelope_value(value: &Value) -> bool {
    matches!(value, Value::Object(map) if map.contains_key("$wbEncrypted"))
}

/// 是否持有未过期的明文 access_token（OAuth 扫码所得形态）。
/// 无 expiresAt 时视为有效（保守：不因缺字段丢弃明文凭据）。
///
/// 刷新侧（`refresh::decide_live_action`）判 live 信封闸门时共用本函数：口径必须与
/// 「本机重导入的信封不得覆盖未过期明文」完全一致，否则会出现「采集认为明文有效、
/// 刷新认为已过期」的分裂（R6-01）。
pub fn has_unexpired_plain_token(acc: &Value) -> bool {
    let Some(Value::String(s)) = acc.get("access_token") else {
        return false;
    };
    if s.trim().is_empty() {
        return false;
    }
    match acc.get("expiresAt").and_then(|v| v.as_i64()) {
        Some(exp) => exp > now_ms(),
        None => true,
    }
}

/// 仅本机维护的账号字段：不来自官方采集，**也不允许被官方数据覆盖**。
///
/// 三处写回路径共用这一份白名单：
/// 1. [`store::upsert_account_in`]——刷新 Token / 切换回写（`updated` 缺键时继承旧值）；
/// 2. [`identity::upsert_collected_account`]——扫码添加 / 自动导入本机登录态；
/// 3. `export_import::import::merge_import_record`——导入备份（旧备份缺键时保留本地值）。
///
/// **新增任何「本地元数据」字段（未来的标签、置顶、备注等级…）必须加进这里**，
/// 否则「刷新 Token」会拿官方数据把整条记录覆盖掉、用户刚填的东西直接消失。
/// R5-04 的 `mark` 就是踩了这个坑：漏掉一处，标记在刷新后被冲掉（见两处 `preserve_mark` 单测）。
///
/// `lastUsedAt` / `lastUsedClient`（issue #184「最近切换」）同理：切换时写入，官方资料
/// 重采（刷新 Token / 扫码重登 / 导入备份）都必须保留，否则每刷新一次官方资料，卡片上的
/// 「最近切换」徽标就会集体消失。写入入口只有 [`display::touch_last_used`]。
///
/// 白名单的一致性由 `tests/store.rs` 的 `local_account_fields_*` 不变量测试守住：
/// 加字段而忘了给样例值时，那条测试会直接失败并指出字段名。
///
/// # 吊销状态（`needs_relogin*`，Q24）为什么也在白名单里
///
/// [`RELOGIN_STATE_FIELDS`] 是**刷新侧**写的认证状态，不是官方资料字段。把它们收进白名单
/// 是为了堵住 Q24 的放大器：官方资料重采（自动导入本机登录态）会用采集结果整体替换记录，
/// 采集结果里永远没有这些键 ⇒ 标记与 `needs_relogin_fail_count` 被整条删掉 ⇒ 下一轮自动
/// 续期又拿已吊销的 RT 重放一次，退避计数从 0 重新开始（实测 9 / 7 / 9 / 9 反复涨）。
///
/// 代价是**清标记不能再靠删键**：本函数的语义是「`incoming` 缺这个键就用旧值补回」，续期
/// 成功时删掉的键会在同一次 `upsert` 的继承阶段被旧值复活（issue #190 的形态：换了 Token
/// 卡片还显示「需重新登录」，`has_confirmed_revocation` 为真，自动续期被永久关掉，且没有
/// 任何编译错误或运行时报错）。所以：
///
/// 1. 清除一侧统一走 [`clear_relogin_state`]，写**显式 `null`** 而不是删键 —— `null` 让
///    「已清」成为 `incoming` 已有的键，继承阶段不会覆盖它；`has_relogin_marker` 只看
///    `true`，`null` 与缺键在全部读侧等价；
/// 2. 继承阶段结束后把这类哨兵 `null` 摘掉（见 [`inherit_local_fields`] 末尾），账号库与
///    导出文件里不会长期沉淀 `needs_relogin: null`。
///
/// 两条由 `refresh::tests` 的 `marker_state_survives_recollect` /
/// `clear_marker_is_not_resurrected_by_inheritance` 成对守住，改任一侧前先读它们。
pub const LOCAL_ACCOUNT_FIELDS: [&str; 13] = [
    "note",
    "displayField",
    "mark",
    "lastUsedAt",
    "lastUsedClient",
    // R6-01：凭据来源（`oauth` / `local` / `import`）。本机维护字段——刷新 Token 的
    // `updated` 对象天然不带它，不继承就会被清空，账号随即退回「判不出」，
    // 而判不出按 `local` 处理会让 OAuth 账号莫名停止刷新。
    "credentialSource",
    // Q24：刷新侧写的吊销状态（下方 `RELOGIN_STATE_FIELDS` 的六个键，逐个列在这里是因为
    // 常量数组不能拼接；`relogin_state_fields_are_all_local` 用例把两份清单钉在一起）。
    "needs_relogin",
    "needs_relogin_reason",
    "needs_relogin_since",
    "needs_relogin_fail_count",
    "needs_relogin_last_result",
    "needs_relogin_checked_at",
    // 5.14.2 适配：续期 401/403 后探测到服务端 `session_revoked` 时的细分标记
    // （可选；缺省=旧行为）。
    "needs_relogin_kind",
];

/// 「需重新登录」标记的**全部**字段（六个），是 [`LOCAL_ACCOUNT_FIELDS`] 的子集。
///
/// 单独一份的用途只有两个，但两个都必须同源：
/// - [`clear_relogin_state`] 按它逐个写 `null`（漏一个键，那个键就会被继承复活）；
/// - 导入备份时按它把旧吊销结论整个作废（见 `export_import::import::merge_import_record`：
///   导入等于换了一份凭据，上一代凭据的吊销结论不该跟着新凭据）。
///
/// `needs_relogin_checked_at` 也在这里：它虽然不是「标记」本身（读侧只在标记为真时看它），
/// 但它同样会随官方重采被整条删掉，而它决定了复核退避阶梯的起点。
pub const RELOGIN_STATE_FIELDS: [&str; 7] = [
    "needs_relogin",
    "needs_relogin_reason",
    "needs_relogin_since",
    "needs_relogin_fail_count",
    "needs_relogin_last_result",
    "needs_relogin_checked_at",
    "needs_relogin_kind",
];

/// 把 `existing` 里的本地字段补进 `incoming`：`incoming` 已有的键保持原样（以新数据为准）。
///
/// 三处写回路径的行为差异只体现在「哪些键算本地字段」，所以循环体收敛在这里，
/// 避免三份手写循环各自漂移。
///
/// 收尾会把 [`RELOGIN_STATE_FIELDS`] 里的 `null` 摘掉（见 [`clear_relogin_state`]）：
/// `null` 只是在继承阶段挡住旧值复活的哨兵，不该落进账号库、导出文件或前端快照。
pub fn inherit_local_fields(existing: &Value, incoming: &mut Value) {
    let Some(obj) = incoming.as_object_mut() else {
        return;
    };
    for key in LOCAL_ACCOUNT_FIELDS {
        if !obj.contains_key(key) {
            if let Some(value) = existing.get(key) {
                obj.insert(key.to_string(), value.clone());
            }
        }
    }
    for key in RELOGIN_STATE_FIELDS {
        if obj.get(key).is_some_and(Value::is_null) {
            obj.remove(key);
        }
    }
}

/// 清除吊销状态：把 [`RELOGIN_STATE_FIELDS`] 逐个写成**显式 `null`**（不是删键）。
///
/// 唯一清除点，三处调用方：
/// 1. `refresh::clear_relogin_marker`——续期成功、惰性清理 R6-02 历史误标；
/// 2. `export_import::import::merge_import_record`——导入备份（换成了新凭据）；
/// 3. `relogin`（原位重登）**不用**它：那边以目标记录为基底重建，直接删键更彻底，
///    见 `relogin::CLEARED_FIELDS`。
///
/// 为什么要写 `null`：见 [`LOCAL_ACCOUNT_FIELDS`] 的「代价」段。继承阶段只补缺键，
/// 显式 `null` 正好表达「这一代记录**主动清掉了**它」，随后由 [`inherit_local_fields`]
/// 收尾摘除，盘上不留空值。
pub fn clear_relogin_state(record: &mut Value) {
    let Some(obj) = record.as_object_mut() else {
        return;
    };
    for key in RELOGIN_STATE_FIELDS {
        obj.insert(key.to_string(), Value::Null);
    }
}

// ---------------------------------------------------------------------------
// 「需重新登录」标记的判定（Q24）
//
// 判定必须住在 `account`（本模块）而不是 `refresh`：`display::account_meta` 要下发
// `needsReloginConfirmed`，而 `account` 是 `refresh` 的**下层**（`refresh` 已经
// `use crate::modules::account::*`），反向 import 会把依赖方向掉个头。
// 所以判据放在这里，`refresh` 侧改为复用（见 `refresh.rs` 顶部的 `pub use`），
// 同一份判据只有这一处定义，前后端不会各写一版。
// ---------------------------------------------------------------------------

/// 上游「认证被吊销」失败原因的文案前缀（由刷新分级器写入）。
///
/// 与 `refresh::refresh_failure_reason` 的 `RefreshFailure::Revoked` 分支同源：判定
/// 「确定性吊销」时按**前缀**匹配，服务端换文案尾部不会让判定失效。
pub const REVOKED_REASON_PREFIX: &str = "续期被拒（code=";

/// 工具自己生成的「缺少 refresh token」文案（R6-02 历史误标**逐字**匹配表）。
///
/// 两条分别来自 `refresh_account_token`（刷新）与 `run_keepalive_cycle`（保活）。
/// 只有**逐字相等**才允许清理：服务端吊销也有自己的文案（`续期被拒（code=…）`），
/// 放宽成「包含关键词」会误清真实吊销标记。
pub const MISLABELED_RELOGIN_REASONS: [&str; 2] = [
    "缺少 refresh token，无法刷新，需重新登录",
    "缺少 refresh token，无法保活，需重新登录",
];

/// 账号是否带「需重新登录」标记。
pub fn has_relogin_marker(account: &Value) -> bool {
    account.get("needs_relogin").and_then(Value::as_bool) == Some(true)
}

/// 账号的凭据里是否有加密信封（`access_token` **或** `refresh_token` 是信封对象）。
///
/// R6-02 的判据就是它：信封的 `refresh_token` 是对象，`as_str()` 取不到 → 旧实现误判成
/// 「缺少 refresh token」并写「需重新登录」。两个字段都要认——只判 `refresh_token` 会漏掉
/// 「access 是信封、refresh 缺失」这种形态，只判 `access_token` 会漏掉反向形态。
pub fn has_envelope_credential(account: &Value) -> bool {
    is_envelope(account, "refresh_token") || is_envelope(account, "access_token")
}

/// 账号是否有可用的**明文** refresh token（加密信封对象不算）。
fn has_plain_refresh_token(account: &Value) -> bool {
    account
        .get("refresh_token")
        .and_then(Value::as_str)
        .is_some_and(|token| !token.trim().is_empty())
}

/// 这条标记是不是**确定性**结论（继续自动重试永远不会成功，只能由用户重新登录）。
///
/// 两种来源都算确定性，除了它们之外一律不算（历史文案 / `needs_relogin_reason` 缺失的
/// 旧数据仍然按「未确认」处理，保留一次自愈机会）：
///
/// 1. 刷新分级器写的吊销前缀 [`REVOKED_REASON_PREFIX`]（服务端 12153 / `invalid_grant`）；
/// 2. **缺少 refresh token**（[`MISLABELED_RELOGIN_REASONS`] 第 0 条）**且现在确实还没有
///    明文 RT**：没有 refresh token 连请求都构造不出来，复核永远不会成功。
///    两个限定条件是必须的：信封账号那一档是 R6-02 的**历史误标**（要留给
///    `skip_encrypted_credential` 惰性清掉），而 RT 被重新导入 / 从 live 采纳补回来之后
///    必须立刻恢复自动续期，否则账号会被永久停在「已确认吊销」。
pub fn is_deterministic_relogin(account: &Value) -> bool {
    // 5.14.2：续期 401/403 后经 `/auth/sessions/status` 确认 `session_revoked` 的账号，
    // 与吊销前缀一样属于确定性结论（服务端已移除该会话）。
    if account
        .get("needs_relogin_kind")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind == "session_revoked")
    {
        return true;
    }
    let Some(reason) = account.get("needs_relogin_reason").and_then(Value::as_str) else {
        return false;
    };
    if reason.starts_with(REVOKED_REASON_PREFIX) {
        return true;
    }
    reason == MISLABELED_RELOGIN_REASONS[0]
        && !has_envelope_credential(account)
        && !has_plain_refresh_token(account)
}

/// 账号是否已被确认吊销（确定性结论）：带标记 **且** 原因是确定性那两种之一。
///
/// Q24：命中它的账号**永久停止**自动刷新、复核与重试入队，只保留用户手动「重新登录」。
/// 之前只认吊销前缀，于是「缺少 refresh token」这类同样是确定性的标记会被当成
/// 「未确认」反复复核：每过一个退避窗口就写一次 `needs_relogin_checked_at`、
/// `needs_relogin_fail_count` 一路涨（实测 9 / 7 / 9 / 9），而每次复核都不可能成功。
///
/// Q24 收口：同一个判据也决定卡片文案——确认吊销显示「需重新登录（已确认吊销）」，
/// 未确认（历史文案 / 旧数据）仍显示「需重新登录」。两处**必须**同源，见
/// [`display::account_meta`] 下发的 `needsReloginConfirmed`。
pub fn has_confirmed_revocation(account: &Value) -> bool {
    has_relogin_marker(account) && is_deterministic_relogin(account)
}

// 手动添加账号（token 方式）已随 UI 入口「手动添加」一并下线；
// `identity_email` 中的 "手动添加" 占位过滤保留，用于兼容历史手动添加的旧账号。

mod credential_presence;
mod display;
mod identity;
mod source;
mod store;

pub use credential_presence::has_any_credential;
pub use display::{
    account_display_name, account_meta, build_auth_headers, current_account_summary, display_value,
    envelope_token_error, get_str, mark_meta, touch_last_used, touch_last_used_in,
    update_account_display, update_account_display_in, LAST_USED_CLIENTS, MARK_COLORS,
    MARK_TEXT_MAX_CHARS,
};
pub use identity::{
    enterprise_id_of, is_enterprise_account, save_collected_account, secret_value,
    upsert_collected_account, variant_of,
};
pub use source::{
    credential_source, explicit_credential_source, set_credential_source, CredentialSource,
    CREDENTIAL_SOURCE_FIELD,
};
pub use store::{
    accounts_file_in, delete_account, find_account, import_local, load_accounts, load_accounts_at,
    save_accounts, save_accounts_at, upsert_account,
};

/// 单测用的落盘失败注入点（只在 `cfg(test)` 下存在，见 [`store::fail_injection`]）。
#[cfg(test)]
pub(crate) use store::fail_injection;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use super::display::*;
    use super::store::*;
    include!("tests/store.rs");
    include!("tests/display.rs");
    include!("tests/credential_presence.rs");
    include!("tests/current_summary.rs");
}
