//! Token 刷新、刷新失败分级与「需重新登录」标记的复核。
//!
//! 对照 server.py `refresh_account_token` / `ensure_fresh_token` /
//! `run_keepalive_cycle`。R5-08（上游 issue #190）在这条链路上补了两件事：
//!
//! 1. **刷新失败分级**（[`classify_refresh_failure`]）：只有「认证被吊销」才写
//!    `needs_relogin`。断网 / 代理挂掉 / 超时 / 5xx / 429 / HTML 错误页属于
//!    「暂时失败」，只写 `refresh_failed_at` / `refresh_failed_reason` 供诊断，
//!    保留原凭据并稍后重试。旧实现把 `code != 0 && code != 200` 一律当成
//!    「需重新登录」，一次网络抖动就会把可用账号永久标红。
//! 2. **认证恢复后的复核**（[`verify_relogin`]）：带标记的账号在任意已认证请求
//!    路径上触发一次侧路复核——真正打一次刷新接口，成功才清除标记。标记只在
//!    「续期成功」时清除，**不得**因为积分查询成功就清除（issue 明确要求）。
//!
//! 复核的三道闸都在本文件内：
//! - 单飞：进程内 `Mutex<HashSet<account_id>>`，同账号同时只有一次（[`VerifySlot`]）；
//! - 冷却：`needs_relogin_checked_at` + 退避阶梯（60s → 5min → 30min → … → 6h 上限）；
//! - 旁路：[`ensure_fresh_token`] 只 `spawn` 复核，不 await，
//!   触发它的那次请求的返回值不受影响。会内联刷新的账号不再 spawn（[`should_spawn_verify`]），
//!   否则同一账号会并发打两次刷新接口，refresh token 轮换会让两次请求互相作废；
//! - 兜底：宿主的 [`run_relogin_verify_sweep`] 每 6 小时扫一轮「已标记未确认」账号
//!   （R14 T25）。原先还有一个「任意已认证请求成功时顺带复核」的
//!   `note_auth_success`，全仓无调用方，已于 R14 删除——留着它只会让读者以为复核
//!   在每次请求后都会发生。
//!
//! # 3. 当前账号不再被「抢刷」（T01）
//!
//! 保活与官方客户端共用同一份 refresh token（现在只处理「到阈值 + 分片命中 + 3 天兜底」的
//! 账号，见 [`run_keepalive_cycle`] 与 `keepalive_should_process`：出厂 7 天阈值、7 个分片、
//! 请求带抖动，`keepalive_days = 0` 表示**关闭**后台主动保活）：客户端刚续期过，本工具再用
//! **账号库里的旧令牌**去刷新，服务端会把客户端手里的新令牌轮换掉——用户看到的现象是
//! 「客户端突然掉登录」。
//!
//! 因此 [`refresh_account_token`] 在**抢到 `credentials.lock` 之后、构造请求之前**重读
//! 官方认证文件（live）并三选一（判定见 [`decide_live_action`]）：
//!
//! - **adopt**：live 里是同一个 uid 且凭据确实更新（`auth_file::CredentialFreshness`）→ 只把快照
//!   回填账号库，**不发刷新请求、不写 live 文件**。这样库内凭据追上客户端，下一轮保活
//!   自然不会再去抢刷；
//! - **skip**：live 文件存在但读不出来（通常是客户端正在写）→ 本次跳过，不改库、不发请求；
//! - **照旧刷新**：文件不存在（该档位没有登录的官方客户端，也就没有「当前账号」）、
//!   或 live 属于别的账号 / 并不更新 → 与改造前逐字一致。
//!
//! 结果通过**只在内存里**的 `refresh_outcome` 字段回传给保活循环（[`refresh_outcome`]），
//! 它永远不进账号库：所有写入都在 `upsert_account` 之后才插入。
//!
//! # 4. 加密信封永不覆盖明文（R6-01）
//!
//! WorkBuddy 5.6 起客户端把 token 换成 `$wbEncrypted` 加密信封。T01 的 adopt 只判
//! 「同 uid + 值不同 + live 更新」，于是**信封被当成「更新的凭据」回填账号库**，把 OAuth
//! 扫码得到的明文覆盖掉；之后积分/签到/旅行全部短路，重登后客户端再续期又复发。
//!
//! 现在 [`decide_live_action`] 在 `differs_from` / `newer_than` **之前**先判信封，并按
//! 账号的凭据来源（[`crate::modules::account::credential_source`]）分流：
//!
//! | live access token | 账号库现状 | 来源 | 动作 | 内存 outcome |
//! | --- | --- | --- | --- | --- |
//! | 明文 | 任意 | 任意 | 照旧 adopt / 刷新 | `adopted` / `refreshed` |
//! | 信封 | 明文未过期 | 任意 | [`LiveAction::KeepPlaintext`] | `kept_plaintext` |
//! | 信封 | 明文已过期 / 无明文 | `oauth` | 照常刷新（独立会话） | `refreshed` |
//! | 信封 | 明文已过期 / 无明文 | `local` / `import` / 判不出 | [`LiveAction::SkipEncrypted`] | `skipped_encrypted` |
//! | 信封 | 已是信封 | 任意 | 跳过，不重复写 | `skipped_encrypted` |
//!
//! 两条跳过分支**只写内存 outcome**：不 `upsert_account`、不写 `needs_relogin`、不发请求。
//! [`apply_live_credentials`] 另有第二道闸（信封不许覆盖明文字符串），防止将来新增调用点
//! 绕过 [`decide_live_action`]。
//!
//! # 5. 信封 refresh token 不再被当成「缺少 refresh token」（R6-02）
//!
//! 信封账号的 `refresh_token` 是对象，`as_str()` 取不到 → 旧实现走「缺 refresh token」
//! 分支，每次启动/保活都补一条**误导性**的「需重新登录」。现在在判空**之前**先判信封
//! （[`has_envelope_credential`]，`access_token` 或 `refresh_token` 任一为信封即命中）：
//! 不写标记、不改库、0 请求，保活计 `skipped` 而不是 `failed`。
//!
//! 历史上已经被误标的账号在下一次刷新/保活路径上**惰性清理**（[`clear_mislabeled_relogin`]）：
//! 只认工具自己生成的两条文案（逐字匹配）且当前确实是信封，其它原因（服务端吊销）一律
//! 不动；不做启动时批量迁移，避免升级后一次性写全库。
//!
//! # 6. `__at_rest` 临时副本绝不刷新（R6-06 契约，由本文件提供守卫）
//!
//! R6-06 解密通道拿到的是**临时账号副本**，内存里带 `"__at_rest": true`。用它去刷新会
//! 用解密出的 refresh token 轮换掉客户端手里的令牌，导致客户端掉登录。因此
//! [`is_at_rest_temp`] 命中时 [`ensure_fresh_token`] / [`refresh_account_token`]
//! **入口第一步**就返回（outcome `skipped_at_rest`），[`run_keepalive_cycle`] 直接跳过。
//!
//! 该标记**只存在于内存**：禁止落盘、禁止进 DTO / 诊断 / 日志，也禁止进
//! `upsert_account` / `apply_live_credentials`。
//!
//! # 7. 凭据事件（R6-01/R6-03 契约）
//!
//! 每个决策点都往 [`crate::modules::credential_events`] 记一条（action 与 `refresh_outcome`
//! 同名，同账号同 action 60s 节流）。诊断包读那 200 条环形日志；桌面 App 没有控制台，
//! 只靠 `eprintln!` 等于不留痕。
//!
//! # 8. 网关拒绝断路器（跨轮 401 不再被刷成每轮一次）
//!
//! 10 分钟节流（[`UNAUTHORIZED_REFRESH_COOLDOWN`]）只能把「每轮 401 刷一次」压成
//! 「每 10 分钟一次」；旅行链路的重试周期是 30 分钟，于是「本轮 401 → 强刷一次」仍然
//! 每轮都成立（≈48 次/天）。根因不是刷得频繁，而是**把「刷新成功后重试仍然 401」当成
//! 了鉴权失效**：刷新已经换来新 token，重试还被拒，说明拒绝来自网关 / Origin / 风控，
//! 而不是凭据过期。继续刷就是持续轮换 refresh token，把账号真正刷死。
//!
//! 因此新增一条独立断路器（[`UNAUTHORIZED_GATEWAY_REJECTION_COOLDOWN`]，6 小时）：
//!
//! 1. [`refresh_after_unauthorized`] 每完成一次由 401 触发的刷新，就在**内存**里留一份
//!    候选快照（trigger / 结论 / prev-new 的 jti 前 8 位）；
//! 2. 调用方用新凭据重试原请求后调用 [`note_gateway_rejection`]；重试仍 401/403 且候选
//!    结论是 `refreshed` / `persist_failed` ⇒ 上锁，写 `gateway_rejected` 审计与一条
//!    6 小时内去重的通知；
//! 3. 冷却期内 [`should_retry_refresh_on_unauthorized`] 返回 `false`、
//!    [`begin_unauthorized_refresh`] 返回 `None`：travel / credits / checkin 的 401 都
//!    不再触发刷新；
//! 4. 结论是 `revoked` 时**不**上锁（那是真要重登，走既有 `needs_relogin` 路径）。
//!
//! 断路器状态**落盘共享**：`<store_dir>/gateway-rejections.json`，形状
//! `{"<账号身份>": <到期时刻 epoch 毫秒>}`，**以文件为准**。为什么不能只记内存：
//! 桌面端与 server 是两个进程，各记一份等于同一账号 6 小时内被刷 2 次；崩溃重启循环下
//! 更是没有上限。判定时读盘并剪掉 `until <= now` 的项；上锁时 `atomic_write` 写入，
//! 写失败只留一行日志、**不影响刷新**（最坏退化成「没有跨进程记忆」）；条目上限
//! [`GATEWAY_REJECTION_MAX_ENTRIES`] 条，超出按到期最早者淘汰。刻意**不**写
//! `accounts.json`：那会与保活/切号的写入互相覆盖，也会把可逆的临时结论固化成账号数据。
//!
//! 复核（[`spawn_verify_relogin`]）**不受**断路器约束：它是给带 `needs_relogin` 标记的账号
//! 做的定时探测，不是 401 触发的踢刷；把它一起掐掉会让账号失去唯一的自愈路径。

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

use crate::modules::account::{
    account_meta, build_auth_headers, credential_source, has_unexpired_plain_token, is_envelope,
    is_envelope_value, secret_value, upsert_account, MISLABELED_RELOGIN_REASONS,
    REVOKED_REASON_PREFIX,
};
use crate::modules::auth_file;
use crate::modules::config::{is_html_failure, norm_ts, now_ms, RunFlagGuard};
use crate::modules::credential_events::{
    self, ACTION_ADOPTED, ACTION_KEPT_PLAINTEXT, ACTION_REFRESHED, ACTION_REFRESH_FAILED,
    ACTION_SKIPPED_ENCRYPTED, REASON_INVALID_GRANT, REASON_MISSING_REFRESH_TOKEN, REASON_OK,
};
use crate::modules::credential_owner::{self, OwnerLookup, OwnerState, RtBlock, RtGateDecision};
use crate::modules::refresh_audit::{
    self, RefreshAuditFields, RefreshAuditOutcome, RefreshTrigger,
};
use crate::modules::variant::WbVariant;

use std::time::{Duration, Instant};

#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

mod keepalive;
/// Q9：「这个账号是否已临期」的唯一判据，供宿主（托盘）复用。
///
/// `keepalive` 模块本身是私有的，这里只把判据与它的结论类型导出去：托盘需要「同一输入得
/// 同一结论」，但它不该看见保活内部的抖动 / 分片 / 轮次实现。
pub use keepalive::policy::{overdue_from_expiry, Overdue};
pub use keepalive::{run_keepalive_cycle, run_keepalive_now, KEEPALIVE_INTERVAL};

/// 后台保活状态的**只读**快照（Q15）：设置页「保活与续期」卡的「后台保活状态」区块。
///
/// 两个宿主（Tauri `get_keepalive_state` 与 `GET /api/keepalive/state`）返回**同一个结构**，
/// 形状由本结构体的 serde 名称唯一决定 —— 不在宿主各写一份逐字段映射（那正是
/// 「桌面端有 `lastCycle`、网页版没有」这类漂移的来源）。
///
/// # 它是只读的，而且必须一直只读
///
/// 前端会按 60 秒轮询这个接口。任何「顺手跑一轮」「顺手补一条状态」的实现都会污染
/// `lastCycle` 这个**观察信号**本身，也会把真正的后台轮次挤到下一轮（Q6 的
/// 「上一轮刚跑过」窗口）。数据来源只有 `keepalive-state.json` 与一个进程内原子量。
#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeepaliveStateSnapshot {
    /// 上一轮记录；`null` = 暂无轮次记录（状态文件不存在 / 损坏 / 从未跑过）。
    pub last_cycle: Option<KeepaliveCycleSnapshot>,
    /// 待重试账号数（上一轮失败、等下一轮再试的条目数）。
    pub retries: usize,
    /// 上一轮是否由**本进程**写入。`false` 且 [`Self::last_cycle`] 很新 = 由另一进程运行
    /// （WebUI / Docker 在跑、桌面端没开），**不是**「没在保活」。
    pub running_in_this_process: bool,
    /// 扫描间隔（毫秒）。前端用它算「2 × 间隔」的健康阈值，不写死 15 分钟：
    /// 唯一的数字来源是 `crate::modules::config::KEEPALIVE_SCAN_INTERVAL`。
    pub scan_interval_ms: i64,
}

/// 一轮保活的可观察结果（Q15 的三行状态里「当前进程 / 轮次健康」两行都用它）。
#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeepaliveCycleSnapshot {
    /// 本轮开始的时刻（epoch 毫秒）。
    pub started_at: i64,
    /// 本轮结束的时刻（epoch 毫秒）；`<= 0` = 没有完成时间，前端不得据此算「多久没跑」。
    pub finished_at: i64,
    /// 本轮实际续期成功的账号数。
    pub processed: usize,
    /// 本轮耗时（毫秒）。
    pub elapsed_ms: i64,
    /// 距「现在」多久（毫秒）。在 core 里**饱和减 + 未来值 clamp 到 0**：
    /// 前端可能在另一台机器上打开 WebUI，浏览器时钟与服务端差几分钟，两侧各算一次
    /// 就会得出「已 X 小时未运行」这种假警告。
    pub age_ms: i64,
}

/// 后台保活状态（只读）。命令名 = ROUTES key = `GET /api/keepalive/state`。
pub fn get_keepalive_state() -> KeepaliveStateSnapshot {
    let snapshot = keepalive::retry::snapshot(&crate::modules::config::store_dir(), now_ms());
    KeepaliveStateSnapshot {
        last_cycle: snapshot.has_cycle.then_some(KeepaliveCycleSnapshot {
            started_at: snapshot.started_at,
            finished_at: snapshot.finished_at,
            processed: snapshot.processed,
            elapsed_ms: snapshot.elapsed_ms,
            age_ms: snapshot.age_ms,
        }),
        retries: snapshot.retries,
        running_in_this_process: snapshot.running_in_this_process,
        scan_interval_ms: snapshot.scan_interval_ms,
    }
}

static RELOGIN_SWEEP_RUNNING: AtomicBool = AtomicBool::new(false);
static UNAUTHORIZED_REFRESH_TIMES: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
/// 「一次由 401 触发的刷新刚拿到新凭据」的候选快照：账号身份 → 快照。
///
/// 用于在「用新凭据重试仍然 401/403」时把审计行补全（trigger / prev-new jti 配对）。
/// 只活一轮（[`UNAUTHORIZED_REFRESH_COOLDOWN`]），**只在内存**：它描述的是「刚刚那次刷新」，
/// 跨进程没有意义（另一个进程根本没有这次刷新的上下文）。
static UNAUTHORIZED_REFRESH_CANDIDATES: OnceLock<
    Mutex<HashMap<String, GatewayRejectionCandidate>>,
> = OnceLock::new();

const UNAUTHORIZED_REFRESH_COOLDOWN: Duration = Duration::from_secs(10 * 60);

/// 「网关拒绝」断路器冷却：6 小时。
///
/// 与 [`UNAUTHORIZED_REFRESH_COOLDOWN`] **是两件事**，不要合并：
/// - 前者是「同账号 10 分钟内只允许一次 401 强刷」的节流；
/// - 后者是「刷新成功、重试仍 401/403 ⇒ 拒绝来自网关而非凭据过期」的断路器。
///
/// 只靠 10 分钟节流时，旅行 30 分钟一轮的 401 仍然每轮都能刷一次（≈48 次/天），
/// 持续轮换正是把账号刷死的机制。断路器把这种形态压到「6 小时一次探测」。
const UNAUTHORIZED_GATEWAY_REJECTION_COOLDOWN: Duration = Duration::from_secs(6 * 60 * 60);

/// 断路器落盘文件：`{"<账号身份>": <到期时刻 epoch 毫秒>}`。
///
/// **以文件为准**：`store_dir/gateway-rejections.json`。桌面端与 server 是两个进程，各自
/// 只记内存的话同一账号 6 小时内会被两边各刷一次；崩溃重启循环下更是没有上限。落盘后
/// 两边读到同一份结论，重启也不会忘。
pub const GATEWAY_REJECTIONS_FILE_NAME: &str = "gateway-rejections.json";
/// 落盘条目上限：超出时按到期时刻**最早**的优先淘汰（它们最快失效，丢掉代价最小）。
pub const GATEWAY_REJECTION_MAX_ENTRIES: usize = 200;
/// 闸门「读改写」的跨进程锁文件名（放在 `<store>/locks/` 下，与其它锁同目录）。
const GATEWAY_REJECTIONS_LOCK_FILE_NAME: &str = "gateway-rejections.lock";
/// 闸门「读改写」的进程内串行守卫。
static GATEWAY_REJECTION_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 单测可拨动的时间源（生产不编译）：让「跨轮 401」用例不必真的 sleep。
///
/// 同时带 `Instant`（内存态预约/候选用）与 epoch 毫秒（落盘文件用）：两者一起拨动，
/// 否则「文件里的到期时刻」与「用例假装的时间」会互相矛盾。
#[cfg(test)]
static UNAUTHORIZED_CLOCK_OVERRIDE: Mutex<Option<UnauthorizedClock>> = Mutex::new(None);

#[cfg(test)]
#[derive(Clone, Copy)]
struct UnauthorizedClock {
    instant: Instant,
    epoch_ms: i64,
}

/// 单测入口：接管/交还 401 刷新节流与断路器的时间源（`None` = 交还给真实时钟）。
///
/// 必须在测试里显式拨动，才能证明「窗口是 6 小时」而不是被 10 分钟的预约顺手挡住。
#[cfg(test)]
pub(crate) fn set_unauthorized_clock_for_test(at: Option<Instant>) {
    *crate::modules::locks::recover(&UNAUTHORIZED_CLOCK_OVERRIDE) =
        at.map(|instant| UnauthorizedClock {
            instant,
            epoch_ms: now_ms(),
        });
}

/// 401 刷新节流与网关拒绝断路器共用的时间源（内存态）。
fn unauthorized_now() -> Instant {
    #[cfg(test)]
    if let Some(clock) = *crate::modules::locks::recover(&UNAUTHORIZED_CLOCK_OVERRIDE) {
        return clock.instant;
    }
    Instant::now()
}

/// 同一时间源的 epoch 毫秒形态（落盘文件用；与 [`unauthorized_now`] 同进同退）。
fn unauthorized_now_ms() -> i64 {
    #[cfg(test)]
    if let Some(clock) = *crate::modules::locks::recover(&UNAUTHORIZED_CLOCK_OVERRIDE) {
        return clock.epoch_ms;
    }
    now_ms()
}

/// 单测里「本进程一共真正发出过多少次刷新请求」的计数器（生产不编译）。
///
/// 验收要求「adopt 时 **0 次**刷新请求」，而请求本身是不可达的（也不该打真实网关），
/// 只能用**发出前的计数不变**来证明「没有发」。放在 `http_request` 调用点前一步，
/// 因此它统计的是「真的要发」，不是「函数被调用」。
#[cfg(test)]
pub(crate) static REFRESH_HTTP_CALLS: AtomicUsize = AtomicUsize::new(0);

/// 单测用的刷新 URL 覆盖：`(账号 id 或 uid, 替换后的 URL)`。
///
/// 非当前账号必须走原刷新路径，而原路径会真的打网关（`www.codebuddy.cn` 等）。单测
/// 改成打本机不可达端口，只验证「尝试过刷新」；**按账号身份匹配**而不是全局生效，
/// 避免并行用例（`refresh_url_follows_account_variant`）读到别人的覆盖值。
#[cfg(test)]
static REFRESH_URL_OVERRIDE: Mutex<Option<(String, String)>> = Mutex::new(None);
#[cfg(test)]
static CREDENTIAL_LOCK_BUSY_ACCOUNT_OVERRIDE: Mutex<Option<String>> = Mutex::new(None);

#[cfg(test)]
pub(crate) struct RefreshUrlOverrideForTest;

#[cfg(test)]
impl RefreshUrlOverrideForTest {
    pub(crate) fn set(account_id: &str, url: String) -> Self {
        *crate::modules::locks::recover(&REFRESH_URL_OVERRIDE) =
            Some((account_id.to_string(), url));
        Self
    }
}

#[cfg(test)]
impl Drop for RefreshUrlOverrideForTest {
    fn drop(&mut self) {
        crate::modules::locks::recover(&REFRESH_URL_OVERRIDE).take();
    }
}

/// 单测用的「可拨动时钟」守卫：`Drop` 时把时间源交还真实时钟。
///
/// 只影响 401 刷新节流与网关拒绝断路器共用的时间源（[`unauthorized_now`] /
/// [`unauthorized_now_ms`]）；审计行里的 `ts` 等仍用真实 `now_ms()`。
#[cfg(test)]
pub(crate) struct UnauthorizedClockForTest {
    previous: Option<Instant>,
}

#[cfg(test)]
impl UnauthorizedClockForTest {
    /// 从 `base` 开始接管时间源。
    pub(crate) fn set(base: Instant) -> Self {
        let previous = crate::modules::locks::recover(&UNAUTHORIZED_CLOCK_OVERRIDE)
            .as_ref()
            .map(|clock| clock.instant);
        set_unauthorized_clock_for_test(Some(base));
        Self { previous }
    }

    /// 把当前（被接管的）时间往前拨 `by`（`Instant` 与 epoch 毫秒一起拨）。
    pub(crate) fn advance(&self, by: Duration) {
        let mut guard = crate::modules::locks::recover(&UNAUTHORIZED_CLOCK_OVERRIDE);
        if let Some(clock) = *guard {
            *guard = Some(UnauthorizedClock {
                instant: clock.instant + by,
                epoch_ms: clock.epoch_ms + by.as_millis().min(i64::MAX as u128) as i64,
            });
        }
    }
}

#[cfg(test)]
impl Drop for UnauthorizedClockForTest {
    fn drop(&mut self) {
        set_unauthorized_clock_for_test(self.previous);
    }
}

/// 本条记录「本次没有真正刷新」的内存标记键（**从不落盘**）。
///
/// 抢不到凭据写入锁时既不能写 `needs_relogin`（那是「账号已失效」的错误结论），也不能
/// 安静地返回成功（保活/复核会报 OK）。因此在返回值里放一个内存标记，让
/// [`refresh_was_skipped`] 的调用方把这次算作「跳过」，不写冷却、不报成功。
const REFRESH_SKIPPED_FIELD: &str = "refresh_skipped";
/// [`REFRESH_SKIPPED_FIELD`] 的唯一取值：抢不到凭据写入锁。
const REFRESH_SKIPPED_LOCK_BUSY: &str = "credential_lock_busy";

/// 本次刷新的**机器可读结果**字段名（**只存在于内存，从不落盘**）。
///
/// 与 [`REFRESH_SKIPPED_FIELD`] 的分工：那个字段只表示「抢不到锁 ⇒ 这次没刷新」，
/// 是给宿主做响应投影用的稳定契约；本字段是**诊断**用的词表，覆盖「走了哪条路径」。
const REFRESH_OUTCOME_FIELD: &str = "refresh_outcome";
/// 采用 live 认证文件的新凭据（没有发刷新请求、没有写 live 文件）。
const REFRESH_OUTCOME_ADOPTED: &str = "adopted";
/// 走完了改造前的刷新路径（成功 / 暂时失败 / 吊销都在此，结论看标记字段）。
const REFRESH_OUTCOME_REFRESHED: &str = "refreshed";
/// live 认证文件存在但读不出来（可能在写）：本次跳过。
const REFRESH_OUTCOME_SKIPPED_LIVE_UNREADABLE: &str = "skipped_live_unreadable";
/// 抢不到 `credentials.lock`：本次跳过。
const REFRESH_OUTCOME_SKIPPED_CREDENTIAL_LOCK: &str = "skipped_credential_lock";
/// live 是加密信封、账号库明文仍有效：保留明文（不回填、不发请求、不落盘，R6-01）。
const REFRESH_OUTCOME_KEPT_PLAINTEXT: &str = "kept_plaintext";
/// 凭据是加密信封且不该刷新（来源非 oauth / 库内已是信封）：不发请求、不改库（R6-01/R6-02）。
const REFRESH_OUTCOME_SKIPPED_ENCRYPTED: &str = "skipped_encrypted";
/// R6-06 的临时账号副本（`__at_rest`）：绝刷新（会轮换掉客户端手里的令牌）。
const REFRESH_OUTCOME_SKIPPED_AT_REST: &str = "skipped_at_rest";
/// Q23：该账号在官方客户端里处于激活态（历史 outcome；新契约由闸门统一给 blocked）。
const REFRESH_OUTCOME_ACTIVE_CLIENT: &str = "active_client";
/// 闸门硬阻断：本次没有发 RT 请求（readonly / owner 不明 / 代次不符 / 结果未知 / 吊销…）。
/// 宿主按 refreshSkipped=闸门机器码 + refreshOutcome="blocked" 投影；0 HTTP、0 账号库写入。
const REFRESH_OUTCOME_BLOCKED: &str = "blocked";
/// 刷新请求结果未知（超时 / 响应丢失 / 写回失败）：owner=response_unknown 并保留 inflight；
/// 同进程下一次调用只重试持久化、不发 HTTP；进程重启后闸门直接阻断。
const REFRESH_OUTCOME_RESPONSE_UNKNOWN: &str = "response_unknown";

/// 本次刷新的机器可读结果；不是本文件产出的对象（或没走到刷新）时返回 `None`。
///
/// 取值是上面全部 `REFRESH_OUTCOME_*` 常量，即：
///
/// - `adopted`：采用 live 快照，没发请求；
/// - `refreshed`：走完了刷新路径（成功与否看标记字段）；
/// - `persist_failed`：续期成功、但新凭据**没写进账号库**（有界重试后仍失败）。
///   此时 `refresh_failed_at` / `refresh_failed_reason` 会给出可操作文案，**不计成功**，
///   也不写 `needs_relogin`（不是账号失效，是本地写不进去，issue #202）；
/// - `kept_plaintext`：live 是信封、库内明文仍可用，保留明文（R6-01）；
/// - `skipped_encrypted`：凭据是信封且不该刷新（R6-01 / R6-02）；
/// - `skipped_live_unreadable`：live 文件存在但读不出来（可能在写）；
/// - `skipped_credential_lock`：抢不到凭据写入锁；
/// - `skipped_at_rest`：R6-06 的临时账号副本，禁止刷新；
/// - `active_client`：该账号正被官方客户端使用（Q23），**自动**续期一律跳过。
///
/// 标记只在返回值里，`upsert_account` 之后才插入，因此**不会**出现在账号库里（单测
/// `adopt_when_live_credentials_are_newer` 同时断言这一点）。
pub fn refresh_outcome(account: &Value) -> Option<&str> {
    account.get(REFRESH_OUTCOME_FIELD).and_then(Value::as_str)
}

/// 获取一次 401 后刷新机会；同账号的强制刷新在 10 分钟内只允许一个进行。
///
/// 网关拒绝断路器上锁期间**直接返回 `None`**：既不占预约、也不刷新。这是「不再每轮
/// 401 都轮换一次令牌」的硬闸门，任何来源（travel / credits / checkin）都走它。
pub fn begin_unauthorized_refresh(account: &Value) -> Option<String> {
    let account_id = account_identity(account)?;
    let now = unauthorized_now();
    if gateway_rejection_active_for(&account_id, unauthorized_now_ms()) {
        return None;
    }
    let reservations = UNAUTHORIZED_REFRESH_TIMES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut reservations = crate::modules::locks::guard(reservations, "401 刷新节流").ok()?;
    if !reserve_unauthorized_refresh(&mut reservations, &account_id, now) {
        return None;
    }
    Some(account_id)
}

fn reserve_unauthorized_refresh(
    reservations: &mut HashMap<String, Instant>,
    account_id: &str,
    now: Instant,
) -> bool {
    reservations.retain(|_, started| {
        now.checked_duration_since(*started)
            .is_some_and(|elapsed| elapsed < UNAUTHORIZED_REFRESH_COOLDOWN)
    });
    if reservations.contains_key(account_id) {
        return false;
    }
    reservations.insert(account_id.to_string(), now);
    true
}

/// 未能发出刷新请求时释放预约，让下一轮可以重试。
pub fn finish_unauthorized_refresh(account_id: &str, result: &Value) {
    if refresh_was_skipped(result) {
        let reservations = UNAUTHORIZED_REFRESH_TIMES.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(mut reservations) = crate::modules::locks::guard(reservations, "401 刷新节流")
        {
            reservations.remove(account_id);
        }
    }
}

pub async fn refresh_after_unauthorized(account: Value, trigger: RefreshTrigger) -> Option<Value> {
    if matches!(
        refresh_outcome(&account),
        Some(REFRESH_OUTCOME_REFRESHED | REFRESH_OUTCOME_PERSIST_FAILED)
    ) || !should_retry_refresh_on_unauthorized(&account)
    {
        return None;
    }
    let reservation = begin_unauthorized_refresh(&account)?;
    let started = unauthorized_now();
    let (refreshed, audit) = refresh_account_token_collect_audit(account, trigger).await;
    finish_unauthorized_refresh(&reservation, &refreshed);
    // Q23：激活态账号这次**没有**真的刷新。用同一份旧 access token 重发原请求只是
    // 再吃一次 401，还会把「网关拒绝」断路器误上锁 6 小时（那本该留给真正的网关问题）。
    if refresh_outcome(&refreshed) == Some(REFRESH_OUTCOME_ACTIVE_CLIENT) {
        return None;
    }
    // 记下这一轮的结论，供「用新凭据重试仍然 401/403」时补全审计与断路器判定。
    remember_gateway_rejection_candidate(&refreshed, trigger, started, audit);
    Some(refreshed)
}

// ---------------------------------------------------------------------------
// 网关拒绝断路器（跨轮 401 强刷的硬闸门）
// ---------------------------------------------------------------------------

/// 一次「由 401 触发」的刷新结果快照。
struct GatewayRejectionCandidate {
    /// 本轮刷新的触发来源（写进 `gateway_rejected` 审计行）。
    trigger: RefreshTrigger,
    /// 本轮刷新的结论：只有 `refreshed` / `persist_failed` 才允许上锁。
    outcome: RefreshAuditOutcome,
    previous_rt_jti: Option<String>,
    new_rt_jti: Option<String>,
    started: Instant,
}

fn gateway_rejection_candidates() -> &'static Mutex<HashMap<String, GatewayRejectionCandidate>> {
    UNAUTHORIZED_REFRESH_CANDIDATES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 该账号此刻是否被「网关拒绝」断路器锁住（冷却期内不再因 401 刷新）。
///
/// 对外公开是给诊断/编排用的只读查询；真正的拦截在
/// [`should_retry_refresh_on_unauthorized`] 与 [`begin_unauthorized_refresh`]。
pub fn gateway_rejection_active(account: &Value) -> bool {
    match account_identity(account) {
        Some(identity) => gateway_rejection_active_for(&identity, unauthorized_now_ms()),
        None => false,
    }
}

/// 闸门判定：**以落盘文件为准**（跨进程、跨重启），只保留 `until > now` 的条目。
///
/// 读不出来 / 内容损坏一律当作「没上锁」：读失败不该变成「永远不续期」，
/// 最坏代价只是该账号多刷一次。
fn gateway_rejection_active_for(identity: &str, now: i64) -> bool {
    load_gateway_rejections(now).contains_key(identity)
}

/// 读盘并剪掉已到期项（不写回：写只在真正上锁时发生，避免每次 401 都落盘）。
fn load_gateway_rejections(now: i64) -> BTreeMap<String, i64> {
    let text = match std::fs::read_to_string(gateway_rejections_file()) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return BTreeMap::new(),
        Err(error) => {
            eprintln!("[refresh] 网关拒绝闸门不可读，本次按未上锁处理：{error}");
            return BTreeMap::new();
        }
    };
    let parsed: serde_json::Map<String, Value> = match serde_json::from_str(&text) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("[refresh] 网关拒绝闸门内容损坏，本次按未上锁处理：{error}");
            return BTreeMap::new();
        }
    };
    parsed
        .into_iter()
        .filter_map(|(identity, until)| {
            let until = until.as_i64().or_else(|| {
                until
                    .as_str()
                    .and_then(|text| text.trim().parse::<i64>().ok())
            })?;
            (until > now).then_some((identity, until))
        })
        .collect()
}

fn gateway_rejections_file() -> std::path::PathBuf {
    crate::modules::config::store_dir().join(GATEWAY_REJECTIONS_FILE_NAME)
}

/// 落盘：按到期时刻保留最近 [`GATEWAY_REJECTION_MAX_ENTRIES`] 条；写失败只留一行日志。
fn save_gateway_rejections(map: &BTreeMap<String, i64>) {
    if map.len() > GATEWAY_REJECTION_MAX_ENTRIES {
        let mut by_until: Vec<(&String, &i64)> = map.iter().collect();
        by_until.sort_by_key(|(identity, until)| (*until, (*identity).clone()));
        let keep: BTreeMap<String, i64> = by_until
            .into_iter()
            .skip(map.len() - GATEWAY_REJECTION_MAX_ENTRIES)
            .map(|(identity, until)| (identity.clone(), *until))
            .collect();
        return write_gateway_rejections(&keep);
    }
    write_gateway_rejections(map);
}

fn write_gateway_rejections(map: &BTreeMap<String, i64>) {
    let path = gateway_rejections_file();
    if let Some(parent) = path.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            eprintln!("[refresh] 网关拒绝闸门目录创建失败（不影响刷新）：{error}");
            return;
        }
    }
    match serde_json::to_string_pretty(map) {
        Ok(content) => {
            if let Err(error) = crate::modules::config::atomic_write(&path, &content) {
                eprintln!("[refresh] 网关拒绝闸门写入失败（不影响刷新）：{error}");
            }
        }
        Err(error) => eprintln!("[refresh] 网关拒绝闸门序列化失败（不影响刷新）：{error}"),
    }
}

/// 上锁；返回 `false` 表示**已经锁着**（此时不重复写审计、不重复提醒）。
///
/// 读改写必须串行：进程内用 [`GATEWAY_REJECTION_WRITE_LOCK`]，跨进程用
/// `<store>/locks/gateway-rejections.lock`。抢不到锁时**放手**（返回 `false`，只留一行
/// 日志）：这次不上锁的代价是「该账号可能再刷一次」，而抢锁失败还要写审计/通知会让结论
/// 与盘上状态不一致。
fn arm_gateway_rejection(identity: &str, now: i64, until: i64) -> bool {
    let _process_guard = crate::modules::locks::recover(&GATEWAY_REJECTION_WRITE_LOCK);
    let _file_guard = match crate::modules::session_link::try_lock_file(
        &crate::modules::config::store_dir()
            .join("locks")
            .join(GATEWAY_REJECTIONS_LOCK_FILE_NAME),
    ) {
        Ok(guard) => guard,
        Err(error) => {
            eprintln!("[refresh] 网关拒绝闸门写入锁不可用，本次不上锁：{error:?}");
            return false;
        }
    };
    let mut armed = load_gateway_rejections(now);
    if armed.contains_key(identity) {
        return false;
    }
    armed.insert(identity.to_string(), until);
    save_gateway_rejections(&armed);
    true
}

fn remember_gateway_rejection_candidate(
    account: &Value,
    trigger: RefreshTrigger,
    started: Instant,
    audit: RefreshRequestAudit,
) {
    let (Some(identity), Some(outcome)) = (account_identity(account), audit.outcome) else {
        return;
    };
    let mut candidates = crate::modules::locks::recover(gateway_rejection_candidates());
    candidates.retain(|_, candidate| {
        started
            .checked_duration_since(candidate.started)
            .is_some_and(|elapsed| elapsed < UNAUTHORIZED_REFRESH_COOLDOWN)
    });
    candidates.insert(
        identity,
        GatewayRejectionCandidate {
            trigger,
            outcome,
            previous_rt_jti: audit.previous_rt_jti,
            new_rt_jti: audit.new_rt_jti,
            started,
        },
    );
}

/// 取出并作废该账号的候选快照（一轮 401 只允许上锁一次）。
fn take_gateway_rejection_candidate(identity: &str) -> Option<GatewayRejectionCandidate> {
    let now = unauthorized_now();
    let mut candidates = crate::modules::locks::recover(gateway_rejection_candidates());
    candidates.retain(|_, candidate| {
        now.checked_duration_since(candidate.started)
            .is_some_and(|elapsed| elapsed < UNAUTHORIZED_REFRESH_COOLDOWN)
    });
    candidates.remove(identity)
}

/// 取这次拒绝的 HTTP 状态：优先传输层状态，其次结构化失败对象里的 `httpStatus`，
/// 最后才是业务码（网关的 401/403 在 JSON 里就是 HTTP 状态）。
fn rejection_status(http_status: Option<u16>, response: &Value) -> Option<u16> {
    http_status
        .or_else(|| {
            response
                .get(crate::modules::config::HTTP_STATUS_FIELD)
                .and_then(Value::as_u64)
                .and_then(|value| u16::try_from(value).ok())
        })
        .or_else(|| {
            response
                .get("code")
                .and_then(Value::as_u64)
                .and_then(|value| u16::try_from(value).ok())
                .filter(|status| matches!(status, 401 | 403))
        })
}

/// 记录「刷新成功后用新凭据重试，仍然被 401/403 拒绝」→ 判定为**网关拒绝**并上锁。
///
/// 判据（三条同时成立才上锁）：
/// 1. 本轮确实有一次**由 401 触发**的刷新（[`refresh_after_unauthorized`] 留下候选）；
/// 2. 那次刷新的结果是 `refreshed` / `persist_failed`（**换到了新凭据**）。`revoked` 走既有的
///    `needs_relogin` 路径，**不**上锁；
/// 3. 重试原请求拿到的是 401/403。
///
/// 为什么这三条等于「网关拒绝」：刷新已经换来一代新令牌，重试仍被拒，说明拒绝来自网关 /
/// Origin / 风控，而不是凭据过期。继续刷新只会持续轮换 refresh token，把账号真正刷死。
///
/// 上锁时写一条 `gateway_rejected` 审计（含 trigger / hop / 重试状态 / jti 前 8 位）与一条
/// 6 小时内去重的通知；**不**写 `needs_relogin`、**不**改 `accounts.json` 任何字段——避免与
/// 保活成功路径互相覆盖。
///
/// `hop` 走审计行的可选 `hop` 字段，**不**另写 error.log：error.log 的
/// `source=… hop=… http_status=…` 行是「逐个请求跳」的取证行，两者混在一起会让按行计数的
/// 判据（如 `three_consecutive_401s` 用例）失真。
pub(crate) fn note_gateway_rejection(
    account: &Value,
    hop: &str,
    http_status: Option<u16>,
    response: &Value,
) -> bool {
    let status = rejection_status(http_status, response);
    if !matches!(status, Some(401 | 403)) {
        return false;
    }
    let Some(identity) = account_identity(account) else {
        return false;
    };
    let Some(candidate) = take_gateway_rejection_candidate(&identity) else {
        return false;
    };
    if !matches!(
        candidate.outcome,
        RefreshAuditOutcome::Refreshed | RefreshAuditOutcome::PersistFailed
    ) {
        return false;
    }
    let now = unauthorized_now();
    let now_ms = unauthorized_now_ms();
    // 到期时刻用**同一时间源**换算，落盘给另一个进程/重启后的自己读。
    let until = now_ms.saturating_add(
        i64::try_from(UNAUTHORIZED_GATEWAY_REJECTION_COOLDOWN.as_millis()).unwrap_or(i64::MAX),
    );
    if !arm_gateway_rejection(&identity, now_ms, until) {
        return false;
    }
    let status = status.unwrap_or_default();
    refresh_audit::record(
        account,
        RefreshAuditFields {
            trigger: candidate.trigger,
            outcome: RefreshAuditOutcome::GatewayRejected,
            http_status: Some(status),
            hop: Some(hop.to_string()),
            previous_rt_jti: candidate.previous_rt_jti,
            new_rt_jti: candidate.new_rt_jti,
            elapsed_ms: now
                .checked_duration_since(candidate.started)
                .map_or(0, |elapsed| {
                    elapsed.as_millis().min(u128::from(u64::MAX)) as u64
                }),
        },
    );
    crate::modules::notifications::record_gateway_rejection(account);
    true
}

pub fn refresh_result_is_revoked(result: &Value) -> bool {
    has_confirmed_revocation(result)
}

/// 内存字段名：R6-06 解密出的**临时账号副本**标记（只存在于内存）。
///
/// 该标记不得落盘、不得进 DTO / 诊断 / 日志；也不是账号库字段（账号库里出现它说明有人
/// 把临时副本写回了，属于事故）。名字带 `__` 前缀是为了在任何序列化/诊断投影里一眼看出
/// 「这是内部标记、不是账号数据」。
///
/// 对外公开是为了让 A 轨（R6-06 解密通道）打标记与这里判标记用**同一个**字符串：
/// 硬编码 `"__at_rest"` 会在改名时静默失配——守卫读不到标记就等于守卫不存在，而那时
/// 临时副本会被真的拿去刷新、把客户端的 refresh token 轮换掉。
pub const AT_REST_FIELD: &str = "__at_rest";

/// 该账号是否为 R6-06 解密通道产出的**临时副本**（见 [`AT_REST_FIELD`]）。
///
/// 守卫语义：临时副本的 token 是本次请求临时解密出来的，用它去打刷新接口会把客户端
/// 手里的 refresh token 轮换掉（客户端直接掉登录）。因此刷新链路上见到它一律**不刷新**。
/// A 轨只调用本函数，不修改 `refresh.rs`。
pub fn is_at_rest_temp(account: &Value) -> bool {
    account.get(AT_REST_FIELD).and_then(Value::as_bool) == Some(true)
}

/// 本次刷新是否因为抢不到凭据写入锁而被跳过（该标记只在内存里，从不落盘）。
pub fn refresh_was_skipped(account: &Value) -> bool {
    refresh_skip_reason(account).is_some()
}

/// 本次刷新被跳过的**机器可读**取值；没被跳过时返回 `None`。
///
/// 宿主（Tauri command / HTTP handler）用它给响应加 `refreshSkipped` 字段：跳过时既不能
/// 报成功（界面会以为令牌已续期），也不能报失败（会让用户以为账号失效）。当前只有
/// [`REFRESH_SKIPPED_LOCK_BUSY`] 一个取值。
pub fn refresh_skip_reason(account: &Value) -> Option<&str> {
    account
        .get(REFRESH_SKIPPED_FIELD)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

/// 本次刷新被跳过的**用户可读**原因（含「未写入任何凭据」的说明）；没被跳过时返回 `None`。
pub fn refresh_skip_message(account: &Value) -> Option<String> {
    refresh_skip_reason(account)?;
    account
        .get("refresh_failed_reason")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// 「刷新令牌」入口的响应投影：`account_meta` + 跳过标记（issue #202）+ 本次走向（Q8）。
///
/// 两个宿主（Tauri `commands::refresh_account_token` 与 HTTP `api_refresh_token`）**共用**
/// 本函数，字段名与取值只有这一处定义：
///
/// - 正常刷新：`account_meta` + `refreshOutcome: "refreshed"`；
/// - 抢不到凭据写入锁：额外带 `refreshSkipped`（机器可读，当前唯一取值
///   `credential_lock_busy`）与 `refreshSkippedReason`（用户可读原因）；
/// - Q8：`refreshOutcome` 是**加法式**字段，取值来自既有的诊断词表（`kept_plaintext` /
///   `skipped_encrypted` / `persist_failed` / `adopted` / `active_client` / …）。
///   单账号「立即续期」必须靠它区分「真刷新」与「一条不发请求地走完了流程」：
///   `kept_plaintext` / `skipped_encrypted` 两支**一个时间戳都没推进**，把它们报成
///   「已续期」就是假成功（Q9 第 4 条与 Q8 同批修）。
///
/// 为什么不复用 `needsRelogin` 之类既有字段：跳过既不是成功也不是「账号失效」，
/// 借用任何一种都会让前端给出错误结论；新字段只在响应里出现，老客户端读到未知字段会
/// 忽略，不构成兼容问题（账号库、列表接口都不带它）。
pub fn refresh_result_meta(account: &Value) -> Value {
    let mut meta = account_meta(account);
    if let Some(reason) = refresh_skip_reason(account) {
        meta["refreshSkipped"] = json!(reason);
        meta["refreshSkippedReason"] = json!(refresh_skip_message(account).unwrap_or_default());
    }
    if let Some(outcome) = refresh_outcome(account) {
        meta["refreshOutcome"] = json!(outcome);
    }
    meta
}

// ---------------------------------------------------------------------------
// R5-08 A：刷新失败分级
// ---------------------------------------------------------------------------

/// 上游「认证被吊销」业务码：`Invalid refresh token` / `Session doesn't have
/// required client`。两个档位都用这个码表示 refresh token 已不可用。
const CODE_REFRESH_REVOKED: i64 = 12153;

/// 刷新失败分类。**只有 [`RefreshFailure::Revoked`] 允许写 `needs_relogin`。**
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshFailure {
    /// 认证已被吊销（refresh token 失效 / 被拒 / 已过期）：必须重新登录。
    Revoked,
    /// 暂时失败（网络、代理、超时、5xx、429、HTML 错误页、响应缺字段）：
    /// 不写标记，保留原凭据，稍后自动重试。
    Temporary,
    /// 无法判断的业务码：保守按暂时失败处理，只写诊断字段。
    Unknown,
}

impl RefreshFailure {
    /// 该分类是否允许写「需重新登录」标记。
    pub fn marks_relogin(self) -> bool {
        matches!(self, Self::Revoked)
    }

    /// 写进诊断字段的分类名（日志/通知里可直接读）。
    pub fn label(self) -> &'static str {
        match self {
            Self::Revoked => "revoked",
            Self::Temporary => "temporary",
            Self::Unknown => "unknown",
        }
    }
}

/// 失败原因里「暂时失败」的说明：明确告诉用户会自动重试，避免被读成需要手动登录。
const TEMPORARY_HINT: &str = "暂时失败，稍后自动重试";

/// 从响应里取 `code`：兼容数字与数字字符串（网关偶发把 `code` 写成字符串）。
fn response_code(resp: &Value) -> Option<i64> {
    resp.get("code")
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
        })
        .or_else(|| {
            resp.get("data").and_then(|data| {
                data.get("code").and_then(|value| {
                    value
                        .as_i64()
                        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
                })
            })
        })
}

/// 从响应里取「相对秒数」（`expiresIn` / `refreshExpiresIn`）：只认正数。
///
/// 兼容数字与数字字符串（网关偶发把数字写成字符串，判据与 [`response_code`] 同源）。
/// `0` / 负数一律视为「没给」：把它们换算成「现在 + 0 秒」等于当场过期，比缺字段更糟。
fn positive_seconds(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    let secs = value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))?;
    (secs > 0).then_some(secs)
}

/// 把响应里所有可读的错误文案拼成一段（`message` / `msg` / `data.*`）。
///
/// 分级只看响应本身，不推断上游故障原因（与上游 #191 的非目标一致）；因此这里
/// 不做任何「根据 code 反推文案」的事，只做取证。
fn response_message(resp: &Value) -> String {
    let mut text = String::new();
    for holder in [Some(resp), resp.get("data")] {
        let Some(holder) = holder else { continue };
        for key in ["message", "msg"] {
            if let Some(value) = holder.get(key).and_then(Value::as_str) {
                let value = value.trim();
                if !value.is_empty() {
                    text.push_str(value);
                    text.push(' ');
                }
            }
        }
    }
    text.trim().to_string()
}

/// 文案是否来自网关的 HTML 错误页。
///
/// 两个来源都要认：
/// - 老形态：`normalize_error_body` 归一化出的「服务端返回 HTML 错误页：<title>」前缀
///   或原始 `<…`；
/// - 新形态：`config::failure` 分类后的固定文案（`登录已失效，需要重新登录` /
///   `服务端返回了网页而不是数据…`）。文案本身不含任何标记，因此**判定不能看文案**，
///   要看 [`is_html_failure`] 读的 `failureKind` 字段。
fn looks_like_html_error(message: &str) -> bool {
    let text = message.trim_start();
    text.starts_with('<') || text.contains("服务端返回 HTML 错误页")
}

/// 文案里是否出现吊销语义。
///
/// 这里的关键词都来自实测：`12153` 的两个官方文案（`invalid_grant: Invalid
/// refresh token`、`Session doesn't have required client`）以及网关的
/// `refresh token expired / revoked`。误判方向是「该提示时不提示」，因此宁可窄一点。
fn has_revocation_semantics(message: &str) -> bool {
    let text = message.to_lowercase();
    if [
        "invalid_grant",
        "invalid refresh token",
        "invalid_refresh_token",
        "required client",
        "revoked",
        "吊销",
        "已失效",
    ]
    .iter()
    .any(|keyword| text.contains(keyword))
    {
        return true;
    }
    // 「refresh token 过期」只有在明确指向 refresh token 时才算吊销：单纯
    // 「access token 过期」是正常续期场景，不能据此要求重新登录。
    (text.contains("refresh token") || text.contains("refresh_token"))
        && (text.contains("expired") || text.contains("过期") || text.contains("失效"))
}

/// 文案里是否出现「传输层/网关」语义（没有 code 时用来兜底判暂时失败）。
fn has_transport_semantics(message: &str) -> bool {
    let text = message.to_lowercase();
    [
        "timed out",
        "timeout",
        "deadline",
        "connection",
        "connect ",
        "dns",
        "proxy",
        "代理",
        "reset by peer",
        "unexpected eof",
        "tls",
        "certificate",
        "bad gateway",
        "gateway",
        "service unavailable",
        "too many requests",
    ]
    .iter()
    .any(|keyword| text.contains(keyword))
}

/// 刷新失败分级。**纯函数**：判据集中在这里，便于按实测补关键词。
///
/// 传入的应当是一次**失败**的刷新响应（`code` 不是 0/200）。成功码会被归到
/// [`RefreshFailure::Unknown`]，调用方不应依赖这一支。
pub fn classify_refresh_failure(resp: &Value) -> RefreshFailure {
    let code = response_code(resp);
    let message = response_message(resp);

    // 网关的 401/5xx 常返回整页 HTML（`http_request` 统一分类成 `failureKind`，
    // 文案是固定短句、不再含标记，所以文案判定与字段判定两条都要走）。这既不是吊销
    // 也不是业务码 —— 先判掉，否则会被下面的 401/403 分支误判成「需重新登录」
    // （issue #94 的教训）。
    if looks_like_html_error(&message) || is_html_failure(resp) {
        return RefreshFailure::Temporary;
    }

    match code {
        // 刷新接口明确说 refresh token 不可用。
        Some(CODE_REFRESH_REVOKED) => return RefreshFailure::Revoked,
        // `http_request` 的传输错误约定：`{"code": -1, "message": ...}`。
        Some(-1) => return RefreshFailure::Temporary,
        // 限流与网关/服务端故障都是可重试的。
        Some(429) => return RefreshFailure::Temporary,
        Some(status) if (500..=599).contains(&status) => return RefreshFailure::Temporary,
        // 401/403：响应是 JSON 且不是 HTML 错误页 —— 刷新接口的鉴权拒绝。
        // 即使文案没写吊销关键词也按吊销处理：继续拿同一个 refresh token 重试
        // 没有意义，只会刷接口（冷却/退避仍然生效）。
        Some(401 | 403) => return RefreshFailure::Revoked,
        _ => {}
    }

    if has_revocation_semantics(&message) {
        return RefreshFailure::Revoked;
    }
    // 缺 `code`（`Value::Null`、非 JSON 响应体、字段被裁剪）或文案是传输层错误：
    // 无法确认凭据状态，按暂时失败处理，绝不给账号标「需重新登录」。
    if code.is_none() || has_transport_semantics(&message) {
        return RefreshFailure::Temporary;
    }
    // 其它业务码（例如网关指纹拦截 10085）：保守按暂时失败，只记诊断字段。
    RefreshFailure::Unknown
}

/// 失败响应 → 给人看的原因文案（分级 + code + 上游原话）。
///
/// 前缀常量住在 `account`（`REVOKED_REASON_PREFIX`）：判定「已确认吊销」的
/// [`crate::modules::account::has_confirmed_revocation`] 要按同一个前缀匹配，而
/// `account` 是 `refresh` 的下层，不能反向依赖。
fn refresh_failure_reason(failure: RefreshFailure, resp: &Value) -> String {
    let code = response_code(resp)
        .map(|code| code.to_string())
        .unwrap_or_else(|| "未知".to_string());
    let message = response_message(resp);
    let message = if message.is_empty() {
        "上游未给出原因".to_string()
    } else {
        message
    };
    match failure {
        RefreshFailure::Revoked => format!("{REVOKED_REASON_PREFIX}{code}）：{message}"),
        RefreshFailure::Temporary => format!("续期{TEMPORARY_HINT}（code={code}）：{message}"),
        RefreshFailure::Unknown => {
            format!("续期结果未知（code={code}）：{message}，{TEMPORARY_HINT}")
        }
    }
}

// ---------------------------------------------------------------------------
// R5-08 A：标记的读写（纯内存，落盘由调用方负责）
// ---------------------------------------------------------------------------

/// 「需重新登录」标记的全部字段（**测试期别名**）。
///
/// Q24 收口后清单的**实义定义**只有一处：`account::RELOGIN_STATE_FIELDS`
/// （`account::clear_relogin_state` 按它逐个清，`account::LOCAL_ACCOUNT_FIELDS` 按它对齐）。
/// 生产代码不再需要在本模块复述一遍，所以这里是 `cfg(test)` 别名：
/// 保留它只为让本模块的用例仍然写 `for key in RELOGIN_FIELDS`，而不是各自手抄六个键名
/// （抄漏一个键的用例会「全过」但什么也没断言）。
///
/// 不加 `cfg(test)` 会得到一条 `dead_code` 警告 —— 只在 `cargo build` 可见，
/// `cargo check --all-targets` 因为编译了测试模块而看不到它。
#[cfg(test)]
const RELOGIN_FIELDS: [&str; 7] = crate::modules::account::RELOGIN_STATE_FIELDS;

/// 暂时失败的诊断字段（不属于标记，清标记时一并清掉）。
const TEMPORARY_FIELDS: [&str; 2] = ["refresh_failed_at", "refresh_failed_reason"];

/// 「需重新登录 / 已确认吊销」的判定**定义在 `account` 模块**，这里只做转出。
///
/// 为什么搬走（Q24 收口）：`account::display::account_meta` 要下发
/// `needsReloginConfirmed` 给卡片用，而 `account` 是 `refresh` 的**下层**。
/// 判定留在这里，展示侧就只能反向依赖，或者各写一份前缀匹配——后者正是 Q24
/// 要消灭的「两套判据」。搬到 `account` 之后，刷新侧的闸门与卡片文案读的是**同一个**
/// 函数（[`crate::modules::account::has_confirmed_revocation`]）。
///
/// `pub use` 而不是纯 `use`：`refresh/keepalive.rs` 一直从 `super` 里取这几个名字
/// （保活候选过滤与重试入队都要用），转出可保持那个调用点一行不改。
pub use crate::modules::account::{
    has_confirmed_revocation, has_envelope_credential, has_relogin_marker, is_deterministic_relogin,
};

/// 写入「需重新登录」标记（仅 [`RefreshFailure::Revoked`] / 缺 refresh token 时调用）。
///
/// 同时把 `needs_relogin_checked_at` 更新为本次尝试时间：刚失败的这一次本身就是
/// 一次「复核」，冷却从这里开始算，避免紧接着再打一次刷新接口。
fn mark_relogin_required(account: &mut Value, reason: String) {
    let now = now_ms();
    let already_marked = has_relogin_marker(account);
    let fail_count = account
        .get("needs_relogin_fail_count")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        + 1;
    account["needs_relogin"] = json!(true);
    account["needs_relogin_reason"] = json!(reason);
    account["needs_relogin_fail_count"] = json!(fail_count);
    account["needs_relogin_checked_at"] = json!(now);
    if !already_marked {
        account["needs_relogin_since"] = json!(now);
    }
    if let Some(map) = account.as_object_mut() {
        for key in TEMPORARY_FIELDS {
            map.remove(key);
        }
    }
}

/// 记录一次「暂时失败」：**不动** `needs_relogin`（原标记保持原样）。
fn mark_temporary_failure(account: &mut Value, reason: String) {
    account["refresh_failed_at"] = json!(now_ms());
    account["refresh_failed_reason"] = json!(reason);
}

/// 清除「需重新登录」标记及其它刷新诊断字段（唯一清除点，只在续期成功 / 惰性清理误标时调用）。
///
/// # 为什么写 `null` 而不是删键（Q24 收口）
///
/// 这些字段已经在 [`crate::modules::account::LOCAL_ACCOUNT_FIELDS`] 里（官方资料重采
/// 必须保留吊销状态，否则下一轮又拿已吊销的 RT 重放）。而继承的语义是「`incoming`
/// 缺键就用旧值补回」——本函数所在的记录随后要过 `upsert_account` → `upsert_account_in`
/// → `inherit_local_fields`，删掉的键会被**盘上那份旧记录**原样补回来：
/// 续期成功了，卡片却继续显示「需重新登录」，而且 `has_confirmed_revocation` 为真，
/// 自动续期被永久关掉，日志里查不到任何异常（issue #190 的形态）。
///
/// 清除动作本身在 [`crate::modules::account::clear_relogin_state`]（导入备份也要用同一份
/// 语义：换了一份凭据，上一代的吊销结论随之作废），这里只负责把「暂时失败」的
/// `TEMPORARY_FIELDS` 一并删掉：它们不在白名单里，删键即可，账号库不该留下空的诊断字段。
fn clear_relogin_marker(account: &mut Value) {
    crate::modules::account::clear_relogin_state(account);
    if let Some(map) = account.as_object_mut() {
        for key in TEMPORARY_FIELDS {
            map.remove(key);
        }
    }
}

// ---------------------------------------------------------------------------
// R6-01 / R6-02：客户端加密信封凭据
// ---------------------------------------------------------------------------

/// R6-02 的历史误标清理只在这里留下**清除动作**；判据（信封判定、误标文案表、
/// 吊销前缀）全部来自 `account`，见文件上方 R5-08 A 段的 `pub use`。
/// 惰性清理 R6-02 的历史误标：**只有**「带标记 + 原因逐字匹配 + 当前确实是信封」三条
/// 同时成立才清，返回是否真的清过（调用方据此决定要不要落盘）。
///
/// 时机是「该账号下一次刷新/保活」，不做启动时批量迁移：升级后一次性写全库既有风险
/// （写坏账号库代价远高于晚清一条标记），也会把用户没在用的账号无谓唤醒。
fn clear_mislabeled_relogin(account: &mut Value) -> bool {
    if !has_relogin_marker(account) {
        return false;
    }
    let reason = account
        .get("needs_relogin_reason")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !MISLABELED_RELOGIN_REASONS.contains(&reason) {
        return false;
    }
    if !has_envelope_credential(account) {
        // 明文账号上的「缺少 refresh token」可能是真的（RT 被删/被吊销），保留标记。
        return false;
    }
    clear_relogin_marker(account);
    true
}

/// 信封凭据的统一返回值：**不落库、不发请求、不写标记**，只带内存 outcome。
///
/// 唯一的例外是 R6-02 的惰性清理：那一支确实要写库（清历史误标），因此单独落盘一次。
/// 注意本函数**不**持 `credentials.lock`：它没有网络请求、也不改凭据，抢锁只会把切号
/// 与真正的刷新挡在门外。
fn skip_encrypted_credential(mut account: Value) -> Value {
    let cleaned = clear_mislabeled_relogin(&mut account);
    if cleaned {
        eprintln!("[refresh] 清理历史误标：信封凭据不再算「缺少 refresh token」");
        let _ = upsert_account(&account);
    }
    account[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_SKIPPED_ENCRYPTED);
    credential_events::record_for_account(&account, ACTION_SKIPPED_ENCRYPTED, REASON_OK);
    eprintln!("[refresh] 跳过刷新：凭据为客户端加密信封态（不改库、不发请求）");
    account
}

// ---------------------------------------------------------------------------
// R5-08 B：复核的闸门（单飞 + 冷却 + 退避）
// ---------------------------------------------------------------------------

/// 首次复核的冷却窗口。
pub const RELOGIN_VERIFY_COOLDOWN_MS: i64 = 60_000;

/// 宿主兜底复核的扫描间隔（R14 T25）：每 6 小时一轮。
///
/// 与 [`verify_cooldown_ms`] 是两层节流：扫描间隔决定「多久看一次全库」，冷却决定
/// 「这个账号这次能不能刷」。两个数字都调大才会显著降低请求量，只调一个没有意义。
pub const RELOGIN_VERIFY_SWEEP_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// 单轮兜底复核的账号上限（R14 T25）。
///
/// 账号库可能很大（有用户 50+ 账号），启动后首轮扫全库会把刷新接口打成突发流量；
/// 取前 20 个已过冷却的账号，剩下的下一轮继续（`should_verify_relogin` 仍会命中）。
pub const RELOGIN_VERIFY_SWEEP_LIMIT: usize = 20;

/// 退避阶梯：60s → 5min → 30min → 1h → 2h → 4h → 6h（封顶）。
///
/// 吊销类失败连续发生时逐步拉长间隔：上游账号确实被吊销时不该每 60s 打一次接口。
const RELOGIN_BACKOFF_LADDER_MS: [i64; 7] = [
    60_000, 300_000, 1_800_000, 3_600_000, 7_200_000, 14_400_000, 21_600_000,
];

/// 当前账号的复核冷却时长（按连续失败次数取退避阶梯，上限 6h）。
pub fn verify_cooldown_ms(account: &Value) -> i64 {
    let fail_count = account
        .get("needs_relogin_fail_count")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let index = if fail_count <= 1 {
        0
    } else {
        (fail_count - 1).min(RELOGIN_BACKOFF_LADDER_MS.len() as i64 - 1) as usize
    };
    RELOGIN_BACKOFF_LADDER_MS[index]
}

/// 现在是否该复核这个账号（纯函数，`now` 由调用方注入便于单测）。
///
/// 条件：带历史未确认标记，且距上次复核（`needs_relogin_checked_at`）已超过冷却窗口。
/// 没有 `needs_relogin_checked_at`（历史标记）时视为「从未复核」，立即复核。
pub fn should_verify_relogin(account: &Value, now: i64) -> bool {
    if !has_relogin_marker(account) || has_confirmed_revocation(account) {
        return false;
    }
    let Some(last_checked_at) = account
        .get("needs_relogin_checked_at")
        .and_then(Value::as_i64)
    else {
        return true;
    };
    now.saturating_sub(last_checked_at) >= verify_cooldown_ms(account)
}

/// 复核前的判定结果。区分「为什么不做」而不是只给布尔值：日志、单测与将来
/// 的界面提示都要能区分「本来就不需要」「刚试过」「正在试」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyPlan {
    /// 该复核：带标记且已过冷却窗口。
    Proceed,
    /// 不带标记：正常账号，零额外请求。
    SkipNoMarker,
    /// 上游已确认吊销，必须由用户重新登录。
    SkipRevoked,
    /// 冷却中（含退避）：本轮不再打刷新接口。
    SkipCooldown,
}

/// 复核判定（纯函数，`now` 由调用方注入便于单测）。
///
/// 与 [`should_verify_relogin`] 同源但更细：`should_verify_relogin` 供批量扫描做
/// 过滤（只要布尔），本函数供 [`verify_relogin`] 给出可读的跳过原因。
pub fn verify_plan(account: &Value, now: i64) -> VerifyPlan {
    if !has_relogin_marker(account) {
        return VerifyPlan::SkipNoMarker;
    }
    if has_confirmed_revocation(account) {
        return VerifyPlan::SkipRevoked;
    }
    if !should_verify_relogin(account, now) {
        return VerifyPlan::SkipCooldown;
    }
    VerifyPlan::Proceed
}

static VERIFY_SLOTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn verify_slots() -> &'static Mutex<HashSet<String>> {
    VERIFY_SLOTS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// 取在飞集合的锁。锁中毒时取回内部数据继续用：单飞是一层优化，
/// 不该因为一次 panic 变成全局不可用（`scripts/check-rust-locks.mjs` 同样禁止
/// 加锁后 unwrap/expect）。
fn lock_verify_slots() -> MutexGuard<'static, HashSet<String>> {
    verify_slots()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 单飞令牌：拿到表示「本进程内该账号的复核由我负责」，Drop 时自动释放。
///
/// 并发合并的意义：账号页/积分页/签到/保活可能同时触发复核，没有这道闸就会
/// 对同一账号打多次 `/auth/token/refresh`（官方接口对并发刷新不友好）。
struct VerifySlot {
    account_id: String,
}

impl Drop for VerifySlot {
    fn drop(&mut self) {
        let mut slots = lock_verify_slots();
        slots.remove(&self.account_id);
    }
}

/// 尝试占用该账号的复核位；已被别人占用时返回 `None`（调用方应当安静跳过）。
fn try_acquire_verify_slot(account_id: &str) -> Option<VerifySlot> {
    let mut slots = lock_verify_slots();
    if !slots.insert(account_id.to_string()) {
        return None;
    }
    Some(VerifySlot {
        account_id: account_id.to_string(),
    })
}

/// 账号的稳定身份（`id` 优先，历史数据回退 `uid`）。
fn account_identity(account: &Value) -> Option<String> {
    for key in ["id", "uid"] {
        if let Some(value) = account.get(key).and_then(Value::as_str) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// 复核结束后回写复核时间与结果（`needs_relogin_checked_at` 是冷却的唯一依据）。
///
/// 写失败必须留一行日志（Q24）：`needs_relogin_checked_at` 没有落盘就等于**冷却没有开始**，
/// 下一次兜底扫描会立刻再复核一次。以前这里 `let _ =` 把错误吞掉，
/// 于是「账号库写不进去」会表现成「刷新接口被频繁调用」，日志里一个字都查不到。
fn record_verify_result(account_id: &str, recovered: bool) {
    let Some(mut account) = crate::modules::account::find_account(account_id) else {
        return;
    };
    if recovered {
        // 成功复核后标记已由 `refresh_account_token` 清除；这里只补「上次复核」。
        clear_relogin_marker(&mut account);
    }
    account["needs_relogin_checked_at"] = json!(now_ms());
    account["needs_relogin_last_result"] = json!(if recovered { "ok" } else { "failed" });
    if let Err(error) = upsert_account(&account) {
        eprintln!("[refresh] 复核结果没能落盘（冷却起点没有推进，下一轮会再复核一次）：{error}");
    }
}

/// 复核一个带「需重新登录」标记的账号：真正打一次刷新接口，成功才清标记。
///
/// 返回值只用于日志/单测，**不是**业务结果：`spawn` 它的那次请求不会等它，
/// 也不会改自己那次的返回值。
///
/// 顺序很重要：
/// 1. 先按 id 读档 → 不存在就跳过（不复活已删除账号）；
/// 2. 冷却检查（`needs_relogin_checked_at` + 退避）——被冷却时**不**打接口；
/// 3. 单飞占位——同账号并发只打一次；
/// 4. 占位后**重读**：期间账号可能被删、标记可能被别的路径清掉、展示字段
///    （备注 / 显示选择）可能被用户改过；重读后的对象作为刷新输入，
///    避免用旧快照覆盖这些字段；
/// 5. 复核 = `refresh_account_token`（吊销才写标记、成功清标记）；
/// 6. 回写 `needs_relogin_checked_at` 与结果。
pub async fn verify_relogin(account_id: &str) -> Value {
    let Some(account) = crate::modules::account::find_account(account_id) else {
        return json!({"accountId": account_id, "skipped": "missing"});
    };
    match verify_plan(&account, now_ms()) {
        VerifyPlan::Proceed => {}
        VerifyPlan::SkipNoMarker => {
            return json!({"accountId": account_id, "skipped": "no_marker"});
        }
        VerifyPlan::SkipRevoked => {
            return json!({"accountId": account_id, "skipped": "revoked"});
        }
        VerifyPlan::SkipCooldown => {
            return json!({"accountId": account_id, "skipped": "cooldown"});
        }
    }
    let Some(_slot) = try_acquire_verify_slot(account_id) else {
        return json!({"accountId": account_id, "skipped": "in_flight"});
    };
    let Some(current) = crate::modules::account::find_account(account_id) else {
        return json!({"accountId": account_id, "skipped": "deleted"});
    };
    if !has_relogin_marker(&current) {
        return json!({"accountId": account_id, "skipped": "no_marker"});
    }
    if has_confirmed_revocation(&current) {
        return json!({"accountId": account_id, "skipped": "revoked"});
    }
    let verified = refresh_account_token_with_trigger(current, RefreshTrigger::Verify).await;
    // 统一闸门的硬阻断（readonly / 官方客户端持有 / owner 不明 / 结果未知 / 已吊销 / 代次不符）：
    // 本次没有打接口，既不是成功也不是「复核失败」——不写冷却起点，如实报跳过原因。
    if refresh_outcome(&verified) == Some(REFRESH_OUTCOME_BLOCKED) {
        let skipped = match refresh_skip_reason(&verified) {
            Some("official_client_owned" | "official_client_active") => "active_client",
            Some(code) => code,
            None => "blocked",
        };
        return json!({
            "accountId": account_id,
            "verified": false,
            "skipped": skipped,
            "reason": verified
                .get("refresh_failed_reason")
                .and_then(Value::as_str),
        });
    }
    if refresh_was_skipped(&verified) {
        // 抢不到凭据写入锁：本次**没有**真正复核。既不能当成成功（会清掉标记、谎报复核通过），
        // 也不能当成失败写冷却（会把真正的自愈往后推）。什么都不写，如实说「跳过了」。
        return json!({
            "accountId": account_id,
            "verified": false,
            "skipped": "credential_lock_busy",
            "reason": verified
                .get("refresh_failed_reason")
                .and_then(Value::as_str)
                .map(str::to_string),
        });
    }
    if refresh_outcome(&verified) == Some(REFRESH_OUTCOME_SKIPPED_LIVE_UNREADABLE) {
        // 认证文件正在被官方客户端写：这次没有打接口，也就没有「复核结论」。
        // 与抢不到锁同一条语义——**不写** `needs_relogin_checked_at`（那是冷却起点，
        // 写了等于谎报「复核失败」），下一轮再试。
        return json!({
            "accountId": account_id,
            "verified": false,
            "skipped": "live_unreadable",
            "reason": Value::Null,
        });
    }
    if refresh_outcome(&verified) == Some(REFRESH_OUTCOME_ACTIVE_CLIENT)
        || (refresh_outcome(&verified) == Some(REFRESH_OUTCOME_BLOCKED)
            && refresh_skip_reason(&verified) == Some("official_client_active"))
    {
        // Q23 / 契约：账号在客户端里激活 → 这次没有打接口，同样不写冷却起点。
        return json!({
            "accountId": account_id,
            "verified": false,
            "skipped": "active_client",
            "reason": Value::Null,
        });
    }
    let recovered = !has_relogin_marker(&verified);
    record_verify_result(account_id, recovered);
    json!({
        "accountId": account_id,
        "verified": recovered,
        "skipped": Value::Null,
        "reason": verified
            .get("needs_relogin_reason")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

/// 旁路 spawn 一次复核：不阻塞调用方，也没有 tokio 运行时时安静跳过。
///
/// 同步上下文（例如 CLI 的一次性调用）里没有 runtime，此时复核留给下一次
/// 带 runtime 的触发点或宿主后台扫描（[`run_relogin_verify_sweep`]）。
fn spawn_verify_relogin(account_id: String) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            let _ = verify_relogin(&account_id).await;
        });
    }
}

/// 兜底扫描：给带标记的账号逐个复核（方案 2）。
///
/// 覆盖「只有后台任务在跑、没有前端请求」的场景。已过冷却的账号才处理，
/// 因此可以按任意间隔调用（宿主按 [`RELOGIN_VERIFY_SWEEP_INTERVAL`] 每 6 小时一轮）。
///
/// 过滤口径（R14 T25）：
/// - 只取 `needs_relogin` 且**未确认吊销**的账号（[`should_verify_relogin`]）；
/// - 已确认吊销（12153 / invalid_grant）永不重试，只能用户手动重登；
/// - 命中 active_client 的账号由 [`verify_relogin`] 在发请求前跳过，且**不推进冷却**；
/// - 单轮最多 [`RELOGIN_VERIFY_SWEEP_LIMIT`] 个，按账号库顺序取前面的。
pub async fn run_relogin_verify_sweep() -> Value {
    let Some(_guard) = RunFlagGuard::try_acquire(&RELOGIN_SWEEP_RUNNING) else {
        return json!({"skipped": "already_running"});
    };
    let now = now_ms();
    let accounts = crate::modules::account::load_accounts();
    let targets = relogin_verify_targets(&accounts, now, RELOGIN_VERIFY_SWEEP_LIMIT);
    let mut results: Vec<Value> = Vec::with_capacity(targets.len());
    for account_id in targets {
        results.push(verify_relogin(&account_id).await);
    }
    let verified = results
        .iter()
        .filter(|result| result.get("verified").and_then(Value::as_bool) == Some(true))
        .count();
    let revoked = results
        .iter()
        .filter(|result| result.get("skipped").and_then(Value::as_str) == Some("revoked"))
        .count();
    let active_client = results
        .iter()
        .filter(|result| result.get("skipped").and_then(Value::as_str) == Some("active_client"))
        .count();
    // 一轮一条：4 次/天不会淹没日志，同时能证明「扫描确实在跑、跑了几个」。
    crate::modules::error_log::record(
        "backend",
        "兜底复核扫描完成",
        &format!(
            "checked={} limit={} verified={} revoked={} active_client={} elapsed_ms={}",
            results.len(),
            RELOGIN_VERIFY_SWEEP_LIMIT,
            verified,
            revoked,
            active_client,
            now_ms().saturating_sub(now)
        ),
    );
    json!({
        "checked": results.len(),
        "limit": RELOGIN_VERIFY_SWEEP_LIMIT,
        "verified": verified,
        "results": results,
    })
}

/// 兜底扫描的**候选筛选**（纯函数，`now` 由调用方注入便于单测）。
///
/// 显式列出而不是内联在 [`run_relogin_verify_sweep`] 里：这段过滤是 T25 的验收核心
/// （只扫未确认、跳过已确认吊销、单轮封顶），直接用账号快照断言比起一个 HTTP 桩便宜。
pub fn relogin_verify_targets(accounts: &[Value], now: i64, limit: usize) -> Vec<String> {
    accounts
        .iter()
        .filter(|account| should_verify_relogin(account, now))
        .filter_map(account_identity)
        .take(limit)
        .collect()
}

// ---------------------------------------------------------------------------
// Q23：客户端激活态账号禁止自动续期
// ---------------------------------------------------------------------------
//
// 服务端 refresh token 一次性轮换 + 重放检测，而官方客户端**每 25 分钟**就轮换一次、
// 并自禁重放；Shift 保活 12 小时才读一次 live —— 只要这个账号在客户端里是「当前登录
// 账号」，账号库里那份 refresh token 几乎注定已被消耗。拿它去刷 = 提交一个已消耗的值，
// 服务端返回 `invalid_grant`（code 12153）并吊销**整个 token family**，用户看到的就是
// 「客户端突然掉登录」。
//
// 因此一切**自动**续期（保活轮次、`ensure_fresh_token` 的临期/闲置/惰性刷新、复核、
// 401 单次刷新）在构造请求之前先判激活态，命中即 `skipped("active_client")`：
// 不发请求、不改账号库、不打日志之外任何持久化痕迹。手动「立即续期」
// （[`RefreshTrigger::Manual`]，单账号入口）**不受约束**——那是用户显式意图，
// 二次确认与「可能使客户端掉登录」的提示由前端负责。
//
// 判定（取值见执行总纲附录 A，不要再自选）：
// - **主判据**：live 认证文件的 uid/email 与账号一致 **且** 官方客户端进程在跑；
// - **辅判据**：live uid/email 与账号一致 **且** `lastUsedAt` 距今 ≤ 2 小时
//   （进程探测不可用或未命中时用它兜底：`is_workbuddy_running` 只有布尔返回值，
//   探测失败与「确实没跑」不可区分，一律退回辅判据）；
// - 两条都不满足 → 不算激活，照旧刷新。
//
// 取舍是**保守优先**：误判「激活」最坏结果是这个账号 28 天后才需要重登（access token
// 还有约 28 天，积分/签到/旅行照常可读）；误刷一次就是整个 family 被吊销。

/// 辅判据的闲置窗口：`lastUsedAt` 距今 ≤ 2 小时算「客户端刚用过这个账号」。
pub(crate) const ACTIVE_CLIENT_IDLE_MS: i64 = 2 * 60 * 60 * 1000;

/// 激活态判定的**纯逻辑**（无 IO，`now` 由调用方注入便于单测逐条覆盖）。
///
/// - `identity_matched`：live 认证文件的 uid/email 与账号一致；
/// - `process_running`：官方客户端进程在跑（探测不到按「否」处理 → 退回辅判据）；
/// - `last_used_at`：账号库里本工具最后一次切到该账号的时刻（缺失 = 从未记录）。
fn active_client_decision(
    identity_matched: bool,
    process_running: bool,
    last_used_at: Option<i64>,
    now: i64,
) -> bool {
    if !identity_matched {
        // 客户端登的是别的号：绝不能判成激活（否则这个账号永远不续期）。
        return false;
    }
    if process_running {
        return true;
    }
    last_used_at.is_some_and(|at| at > 0 && now.saturating_sub(at) <= ACTIVE_CLIENT_IDLE_MS)
}

/// live 认证文件里的 login email（顶层 / `account` / `auth` 三个落点，与导入口径同源）。
fn live_login_email(root: &Value) -> Option<String> {
    let read = |holder: Option<&Value>| {
        holder
            .and_then(|value| value.get("email"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|email| !email.is_empty())
            .map(str::to_string)
    };
    read(Some(root))
        .or_else(|| read(root.get("account")))
        .or_else(|| read(root.get("auth")))
}

/// live 认证文件当前登录的账号是不是它。
///
/// uid 口径**复用** [`auth_file::same_account`]（与切号写回同源，两处各写一份迟早会分裂）；
/// 只有 uid 取不到（历史账号库/认证文件缺 uid）时才退回 email 比对，忽略大小写。
fn live_identity_matches(account: &Value, root: &Value) -> bool {
    if auth_file::same_account(account, root) {
        return true;
    }
    let account_email = account
        .get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|email| !email.is_empty());
    match (account_email, live_login_email(root)) {
        (Some(left), Some(right)) => left.eq_ignore_ascii_case(&right),
        _ => false,
    }
}

/// 该账号此刻是否处于「官方客户端激活态」（只读：读 live 认证文件 + 探测客户端进程）。
///
/// 身份不匹配时**不探测进程**：Windows 的探测在未命中时会起一次 PowerShell（3s 预算），
/// 对「客户端登的是别的号」这种占多数的情况白花不起。
pub(crate) fn account_active_in_client(account: &Value) -> bool {
    let variant = crate::modules::account::variant_of(account);
    let live = match read_live_auth_state(variant) {
        LiveAuthState::Parsed(root) => root,
        // 文件不存在：该档位没有登录的官方客户端 —— 没有「当前账号」，也就没有激活态。
        // 文件读不出来：正在被客户端写，此刻没有任何可信身份（判成激活会让切号期间永不续期）。
        LiveAuthState::Absent | LiveAuthState::Unreadable => return false,
    };
    if !live_identity_matches(account, &live) {
        return false;
    }
    // `lastUsedAt` 是本工具切换时写的本地字段：调用方快照可能缺它（例如只带展示字段的
    // 记录），缺失时再读一次账号库，避免辅判据因快照不完整而恒不成立。
    let last_used_at = account
        .get("lastUsedAt")
        .and_then(Value::as_i64)
        .or_else(|| {
            account_identity(account)
                .as_deref()
                .and_then(crate::modules::account::find_account)
                .and_then(|stored| stored.get("lastUsedAt").and_then(Value::as_i64))
        });
    // 单测里**不做进程探测**：进程表是全机共享的，`cargo test` 与本机真实运行的客户端
    // 会互相干扰（开发机开着 WorkBuddy 时，一批「live 身份匹配」的用例会随机变成激活态），
    // 断言就成了环境彩票。判定逻辑本身由 [`active_client_decision`] 的纯函数用例逐条覆盖；
    // 生产构建（含集成测试）永远走真实探测。
    #[cfg(not(test))]
    let process_running = crate::modules::process::is_workbuddy_running(variant);
    #[cfg(test)]
    let process_running = {
        let _ = variant;
        false
    };
    active_client_decision(true, process_running, last_used_at, now_ms())
}

/// 已读到的 live 根上，能否取出「同身份 + 明文 access token」并回填。
///
/// 与 [`adopt_plaintext_live_credentials`] 的放行条件是同一份函数，不是两份拷贝：
/// 身份只认 [`auth_file::same_account`]（不退回 email）；access token 取不到，或取出来是
/// `$wbEncrypted` 信封，都是 `None`。refresh token 单独是信封而 access token 是明文时仍放行
/// ——现有 adopt 只拦 access token，快照的 `handoffClaimable` 必须跟着这条，不能另加一刀。
///
/// 不读文件、不看设备角色、不看 owner、不看官方客户端进程是否仍在跑。那些由
/// `claim_shift_handoff` 另判：进程还在时交接会失败，但 live 明文仍在，按钮应保持
/// 「尝试安全交接」，而不是改口成 OAuth。
fn plaintext_live_credentials(account: &Value, root: &Value) -> Option<LiveCredentials> {
    if !auth_file::same_account(account, root) {
        return None;
    }
    let credentials = LiveCredentials::from_auth_file(root)?;
    if is_envelope_value(&credentials.access_token) {
        return None;
    }
    Some(credentials)
}

/// 所有权快照用的布尔口径：与 [`adopt_plaintext_live_credentials`] 同真假。
///
/// 调用方已经按档位读过 live 根（`renewal_ownership_snapshot` 每档位只读一次文件），
/// 这里不再碰磁盘。
pub(crate) fn live_root_has_plaintext_credentials(account: &Value, root: &Value) -> bool {
    plaintext_live_credentials(account, root).is_some()
}

/// 读 live 认证文件，取回「同身份 + 明文 + 可读」的凭据回填副本（不发请求、不落盘、不取锁）。
///
/// 安全交接（credential_owner::claim_shift_handoff）与 adopt 路径共用这一份解析口径，
/// 避免两处各写一份信封判定。envelope / 读不出 / 身份不符 => None（必须走 OAuth）。
pub(crate) fn adopt_plaintext_live_credentials(account: &Value) -> Option<Value> {
    let variant = crate::modules::account::variant_of(account);
    let root = match read_live_auth_state(variant) {
        LiveAuthState::Parsed(root) => root,
        LiveAuthState::Absent | LiveAuthState::Unreadable => return None,
    };
    let credentials = plaintext_live_credentials(account, &root)?;
    let mut next = account.clone();
    apply_live_credentials(&mut next, &credentials);
    Some(next)
}

/// 只读对账：live 属于同一账号、是明文、且时间戳更新时回填账号库（0 次刷新请求）。
///
/// # 为什么必须与「该不该续期」解耦
///
/// `keepalive_is_due` 只按「闲置 / 到期」挑账号（默认 12 小时）。客户端在自己的进程里
/// 轮换 refresh token 之后，账号库最长 12 小时不会知道；等真去续期时手上那条已是死票
/// （`12153 invalid_grant` → `revoked` 粘性，只能 OAuth）。对账比续期轻得多（0 HTTP、
/// 不经过 RT 闸门），因此每轮保活都先跑一次，不看 `not_due`。
///
/// 三种处置：
/// - live 是明文且更新 → 回填账号库 + owner=official_client（持有同一代副本、不抢刷）；
/// - live 是信封但确实更新 → `note_live_rotated`：改判所有权阻断，别拿死票去刷；
/// - 客户端已不在用该账号（live 缺失 / 别的 uid）且手上一代已登记 → 收回所有权。
pub(crate) async fn try_adopt_live_only(account: &Value) -> Option<Value> {
    let variant = crate::modules::account::variant_of(account);
    let identity = account_identity(account)?;
    let root = match read_live_auth_state(variant) {
        LiveAuthState::Parsed(root) => root,
        // 文件正在被客户端写：此刻没有任何可信结论，下一轮再来。
        LiveAuthState::Unreadable => return None,
        // 本档位没有登录的客户端：这是「别的账号在用客户端」的常态，不是信号。
        // 什么都不判，交给后面的续期判据（不能在这里收回所有权 —— 那会把所有
        // 非当前账号都当成「客户端已释放」）。
        LiveAuthState::Absent => return None,
    };
    if !auth_file::same_account(account, &root) {
        // live 是**另一个**账号：常态（客户端只登一个号）。只有一种情况要处理 ——
        // 切号留下的 handoff_pending：切走时 live 还是它，现在客户端已经换成别人，
        // 交接对象不存在了，把所有权收回本机，否则该账号永远不可续期（切一次死一个）。
        // 收不回来（指纹对不上等）就维持阻断，交给手工交接 / OAuth。
        if credential_owner::owner_state_lookup(account)
            == credential_owner::OwnerLookup::State(credential_owner::OwnerState::HandoffPending)
        {
            let _ = credential_owner::claim_back_ownership(account);
        }
        return None;
    }
    // 「live 确实更新」只认时间戳，判据与 adopt / 切号写回的新鲜度校验完全同源。
    let _ = auth_file::CredentialFreshness::of_auth_file(&root)
        .newer_than(&auth_file::CredentialFreshness::of_account(account))?;
    // 与刷新路径同序：先同账号进程内互斥，再取凭据写入锁；锁内重读后判定，避免覆盖
    // 并发刷新 / 切号刚写下的那一代。
    let _account_lock = account_refresh_mutex(&identity).await.lock_owned().await;
    let lock = auth_file::try_acquire_credential_write_lock().ok()?;
    let stored =
        crate::modules::account::find_account(&identity).unwrap_or_else(|| account.clone());
    let Some(mut next) = adopt_plaintext_live_credentials(&stored) else {
        drop(lock);
        // 信封：拿不到明文，但「live 更新」已经证明这一代被客户端轮换过。
        let _ = credential_owner::note_live_rotated(&stored);
        return None;
    };
    if next.get("refresh_token") == stored.get("refresh_token") {
        drop(lock);
        return None;
    }
    if persist_account_bounded(&next).await.is_err() {
        drop(lock);
        return None;
    }
    drop(lock);
    // 这一代来自客户端：登记成 official_client（本工具持有同一代副本、不主动刷新）。
    let _ = credential_owner::adopt_from_client(&next);
    next[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_ADOPTED);
    credential_events::record_for_account(&next, ACTION_ADOPTED, REASON_OK);
    Some(next)
}

/// live 认证文件是否已比账号库这一代更新（不看能否解密，只看时间戳）。
///
/// 信封 live 的「接不上」不在于读不到值，而在于没人把「客户端已经轮换过」这件事记下来：
/// owner 仍是 `shift`、指纹仍是旧代，闸门于是照常放行，拿死票去刷。本函数只提供那条
/// 证据，副作用由 `credential_owner::note_live_rotated` 承担。
fn live_rotated_since(account: &Value, variant: WbVariant) -> bool {
    let LiveAuthState::Parsed(root) = read_live_auth_state(variant) else {
        return false;
    };
    if !auth_file::same_account(account, &root) {
        return false;
    }
    auth_file::CredentialFreshness::of_auth_file(&root)
        .newer_than(&auth_file::CredentialFreshness::of_account(account))
        .is_some()
}

/// 闸门 Block 的返回：0 HTTP、0 账号库写入、0 needs_relogin 新标记；只放内存字段。
///
/// 宿主投影（refresh_result_meta 已支持）：refreshSkipped=机器码 /
/// refreshSkippedReason=用户可读文案 / refreshOutcome="blocked"。不含 token / uid。
fn gate_blocked(mut account: Value, block: RtBlock) -> Value {
    let (code, message) = credential_owner::gate_block_user_message(block);
    eprintln!("[refresh] 闸门拦截（{code}）：本次不发 refresh token 请求");
    account[REFRESH_SKIPPED_FIELD] = json!(code);
    account["refresh_failed_at"] = json!(now_ms());
    account["refresh_failed_reason"] = json!(message);
    account[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_BLOCKED);
    account
}

/// 被吊销 / 交接中账号在闸门阻断前的「先从官方客户端只读接回」尝试（ISS-10 决策 #13）。
///
/// 与主路径 adopt（[`decide_live_action`]）的差别：主路径是「库内旧、live 新」时回填；
/// 这里是 owner 已被标成 revoked / handoff_pending 的账号，在闸门发任何 RT 请求之前，
/// 先只读客户端 live 凭据尝试接回。**全程不发刷新请求、不写 live 文件**。
enum RevokedAdopt {
    /// 接回成功：凭据已回填并落盘，owner 转 OfficialClient；本次不发 RT 请求。
    Adopted(Value),
    /// live 是加密信封、拿不到明文：显式落 `needs_relogin` + 可执行文案，不假装接回。
    NeedsRelogin(Value),
    /// 不满足接回条件：live 缺/不可读、跨 uid、凭据不更新、或抢不到凭据写入锁。
    KeepBlocked(Value),
}

async fn try_adopt_revoked_from_client(mut account: Value) -> RevokedAdopt {
    let variant = crate::modules::account::variant_of(&account);
    let live = match read_live_auth_state(variant) {
        // 没有 live 文件 = 该档位没有登录的官方客户端；读不出 = 可能正在写，结论不可靠。
        LiveAuthState::Absent | LiveAuthState::Unreadable => {
            return RevokedAdopt::KeepBlocked(account)
        }
        LiveAuthState::Parsed(root) => root,
    };
    // 双向校验之一：uid 必须一致。跨 uid 一律拒绝接回（live 属于另一个账号），不改库。
    if !auth_file::same_account(&account, &live) {
        account[REFRESH_SKIPPED_FIELD] = json!("adopt_uid_mismatch");
        account["refresh_failed_reason"] = json!("官方客户端当前登录的是另一个账号，未接回凭据。");
        return RevokedAdopt::KeepBlocked(account);
    }
    let Some(credentials) = LiveCredentials::from_auth_file(&live) else {
        return RevokedAdopt::KeepBlocked(account);
    };
    // 信封闸门：拿不到明文时显式降级 needs_relogin，绝不把信封当新凭据回填。
    if is_envelope_value(&credentials.access_token) {
        mark_relogin_required(
            &mut account,
            "官方客户端持有加密凭据，本工具无法解密；请在官方客户端确认登录态有效，或在账号菜单重新登录一次。".to_string(),
        );
        let _ = upsert_account(&account);
        return RevokedAdopt::NeedsRelogin(account);
    }
    // 双向校验之二：live 凭据代次（新鲜度）必须比库里新；相等 / 更旧不接回。
    if auth_file::CredentialFreshness::of_auth_file(&live)
        .newer_than(&auth_file::CredentialFreshness::of_account(&account))
        .is_none()
    {
        return RevokedAdopt::KeepBlocked(account);
    }
    // 凭据写入锁：账号库写回必须在锁序内；抢不到就维持阻断，不写标记。
    let lock = match auth_file::try_acquire_credential_write_lock() {
        Ok(lock) => lock,
        Err(_) => return RevokedAdopt::KeepBlocked(account),
    };
    apply_live_credentials(&mut account, &credentials);
    if persist_account_bounded(&account).await.is_err() {
        // 落盘失败：不转 owner，保持阻断语义（凭据只在内存里，不假装已接回）。
        return RevokedAdopt::KeepBlocked(account);
    }
    // owner 状态在锁外写：持 credentials.lock 期间不得再取任何其它锁（AGENTS.md 第 4 节）。
    drop(lock);
    if let Err(reason) = credential_owner::adopt_from_client(&account) {
        eprintln!("[refresh] 接回后写入 owner 状态失败：{reason}");
    }
    account[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_ADOPTED);
    credential_events::record_for_account(&account, ACTION_ADOPTED, REASON_OK);
    RevokedAdopt::Adopted(account)
}

/// 闸门判定用的账号快照：调用方可能只带展示字段（缺 refresh_token），此时用账号库里的
/// 完整记录算指纹；两处都缺 RT 时仍按原快照判（必然 fail closed）。
fn gate_probe_account(account: &Value) -> Value {
    let has_rt = account
        .get("refresh_token")
        .and_then(Value::as_str)
        .is_some_and(|token| !token.trim().is_empty());
    if has_rt {
        return account.clone();
    }
    if let Some(stored) = account_identity(account)
        .as_deref()
        .and_then(crate::modules::account::find_account)
    {
        return stored;
    }
    account.clone()
}

// ---------------------------------------------------------------------------
// 刷新本体
// ---------------------------------------------------------------------------

/// 刷新接口 URL：域名与路径前缀都按账号自身档位选（缺档位字段 → 国内版，零回归）。
fn refresh_url(account: &Value) -> String {
    // 单测注入：非当前账号的用例必须证明「真的去刷新了」，但不能打真实网关。
    // 只对指定账号生效，其它用例（含 `refresh_url_follows_account_variant`）读到的
    // 仍是按档位拼出来的真实 URL。
    #[cfg(test)]
    if let Some(url) = test_url_override(account) {
        return url;
    }
    let variant = crate::modules::account::variant_of(account);
    format!(
        "{}{}/auth/token/refresh",
        variant.api_endpoint(),
        variant.api_prefix()
    )
}

/// 取单测注入的 URL（仅当账号 id 或 uid 与注入键一致时命中）。
#[cfg(test)]
fn test_url_override(account: &Value) -> Option<String> {
    // `REFRESH_URL_OVERRIDE` 是单测的注入点：中毒只可能来自用例自身 panic，
    // 取回内部值继续用即可（不涉及任何业务状态），因此走 `recover`。
    let guard = crate::modules::locks::recover(&REFRESH_URL_OVERRIDE);
    let (key, url) = guard.as_ref()?;
    let matched = key == "*"
        || ["id", "uid"].iter().any(|field| {
            account
                .get(*field)
                .and_then(Value::as_str)
                .is_some_and(|value| value == key)
        });
    matched.then(|| url.clone())
}

#[cfg(test)]
fn credential_lock_busy_override_matches(account: &Value) -> bool {
    let identity = account_identity(account);
    crate::modules::locks::recover(&CREDENTIAL_LOCK_BUSY_ACCOUNT_OVERRIDE).as_deref()
        == identity.as_deref()
}

/// 构造刷新请求头：鉴权头 + 刷新会话头。
///
/// `X-Auth-Refresh-Source: plugin` 必须保留：两个档位的官方客户端刷新时都发送该头，
/// 缺失时网关会把这次刷新判定成另一个 client 来源，国际版实测返回
/// `invalid_grant: Invalid refresh token`（code 12153）。抽成纯函数是为了让单测
/// 能把这个头固定住，避免将来被顺手删掉。
fn refresh_headers(account: &Value, refresh_token: &str) -> HashMap<String, String> {
    let mut headers = build_auth_headers(account);
    headers.insert("X-Refresh-Token".to_string(), refresh_token.to_string());
    headers.insert("X-Auth-Refresh-Source".to_string(), "plugin".to_string());
    headers
}

/// 官方认证文件（live）的读取结果。
///
/// **必须区分「文件不存在」与「文件在但读不出来」**：
/// - 不存在 → 该档位没有登录的官方客户端，也就没有「当前账号」，保活要照旧刷新
///   （否则这台机器上没装客户端时保活会永久停摆，闲置令牌会被服务端清理）；
/// - 存在但读不出来 → 官方客户端很可能正在写它，此刻任何结论都不可靠，只能跳过本次。
enum LiveAuthState {
    /// 文件不存在。
    Absent,
    /// 文件存在但读/解析失败。
    Unreadable,
    /// 解析成功的认证文件根。
    Parsed(Value),
}

/// 读 live 认证文件，并保留「不存在 / 读不出来」的区别（[`auth_file::read_auth_file`]
/// 把两者都压成 `None`，这里不能用它）。
fn read_live_auth_state(variant: WbVariant) -> LiveAuthState {
    let path = variant.auth_file_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(root) => LiveAuthState::Parsed(root),
            Err(_) => LiveAuthState::Unreadable,
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => LiveAuthState::Absent,
        Err(_) => LiveAuthState::Unreadable,
    }
}

/// live 认证文件里可以回填到账号库的凭据快照。
///
/// token 一律用 [`secret_value`] 取：WorkBuddy 5.6 起 token 可能是 `$wbEncrypted`
/// 信封对象，信封必须**原样**搬运（拆成字符串会静默毁掉登录态）。
struct LiveCredentials {
    /// access token（明文串或加密信封）。
    access_token: Value,
    /// refresh token；live 里没有时保留账号库的原值。
    refresh_token: Option<Value>,
    /// access token 到期时刻（毫秒）。
    expires_at: Option<i64>,
    /// 最近一次续期时刻（毫秒）。
    refreshed_at: Option<i64>,
    /// refresh token 到期时刻（毫秒）。
    refresh_expires_at: Option<i64>,
}

impl LiveCredentials {
    /// 从认证文件根取凭据；连 access token 都取不到时返回 `None`（没什么可 adopt 的）。
    fn from_auth_file(root: &Value) -> Option<Self> {
        let auth = root.get("auth");
        let field = |key: &str| {
            auth.and_then(|inner| secret_value(inner, key))
                .or_else(|| secret_value(root, key))
        };
        let access_token = field("accessToken").or_else(|| field("access_token"))?;
        let refresh_token = field("refreshToken").or_else(|| field("refresh_token"));
        let freshness = auth_file::CredentialFreshness::of_auth_file(root);
        let refresh_expires_at = auth
            .and_then(|inner| norm_ts(inner.get("refreshExpiresAt")))
            .or_else(|| norm_ts(root.get("refreshExpiresAt")));
        Some(Self {
            access_token,
            refresh_token,
            expires_at: freshness.expires_at(),
            refreshed_at: freshness.refreshed_at(),
            refresh_expires_at,
        })
    }

    /// live 的凭据与账号库里的是否**不同**（adopt 的前提之一）。
    ///
    /// 只有一项也不差时不 adopt：没有信息可搬，多写一次账号库只会制造噪声。
    fn differs_from(&self, account: &Value) -> bool {
        let stored_access_token = secret_value(account, "access_token");
        if stored_access_token.as_ref() != Some(&self.access_token) {
            return true;
        }
        match (
            self.refresh_token.as_ref(),
            secret_value(account, "refresh_token"),
        ) {
            (Some(live), Some(stored)) => live != &stored,
            // live 有、库里没有 → 不同；live 没有 → 不算差异（保留库内原值）。
            (Some(_), None) => true,
            (None, _) => false,
        }
    }
}

/// 抢到 `credentials.lock` 之后、构造刷新请求之前的判定结果。
enum LiveAction {
    /// 用 live 快照回填账号库：**不发刷新请求、不写 live 文件**。
    Adopt(LiveCredentials),
    /// live 文件存在但读不出来：本次跳过（不改库、不发请求、不写 `needs_relogin`）。
    SkipUnreadable,
    /// live 是加密信封、账号库里的明文仍有效：**保留明文**，不回填、不发请求、不落盘（R6-01）。
    KeepPlaintext,
    /// live 是加密信封且不该刷新（来源非 `oauth`，或库内已经是信封）：不发请求、不改库（R6-01）。
    SkipEncrypted,
    /// 与改造前一致：照常刷新。
    RefreshAsBefore,
}

/// 判定本次该 adopt / 保留明文 / 跳过 / 照旧刷新（整段判定必须在锁内做，理由见调用点）。
///
/// # 信封闸门的位置（R6-01，不得后移）
///
/// 旧实现只判「同 uid + 值不同 + live 更新」就 adopt，于是 `$wbEncrypted` 信封被当成
/// 「更新的凭据」回填账号库、覆盖掉 OAuth 明文。信封判定必须排在 `differs_from`
/// **之前**：信封与明文字符串必然「不同」，也往往「更新」，走到后面就已经来不及了。
fn decide_live_action(account: &Value, variant: WbVariant) -> LiveAction {
    let live = match read_live_auth_state(variant) {
        // 没有 live 文件 = 该档位没有登录的官方客户端 = 没有「当前账号」。
        LiveAuthState::Absent => return LiveAction::RefreshAsBefore,
        LiveAuthState::Unreadable => return LiveAction::SkipUnreadable,
        LiveAuthState::Parsed(root) => root,
    };
    // 身份口径与切号写回同源（`auth_file::same_account`）：两处若各写一份，
    // 迟早会出现「切号认为同一个账号、刷新认为不是」的分裂。
    if !auth_file::same_account(account, &live) {
        return LiveAction::RefreshAsBefore;
    }
    let Some(credentials) = LiveCredentials::from_auth_file(&live) else {
        return LiveAction::RefreshAsBefore;
    };
    // ── 信封闸门（R6-01）：优先级高于「不同 / 更新」两项判据 ─────────────────
    // `credentials.access_token` 已由 `from_auth_file` 覆盖 `auth.accessToken` 与顶层
    // `accessToken` 两个根，因此这里判一次就够。
    if is_envelope_value(&credentials.access_token) {
        if is_envelope(account, "access_token") {
            // 库里已经是信封：再写一次没有任何信息增量，只会白白重排 JSON。
            return LiveAction::SkipEncrypted;
        }
        if has_unexpired_plain_token(account) {
            // 明文还能用：信封一点价值都没有（还要靠客户端 keyblob 才能解），直接保留明文。
            return LiveAction::KeepPlaintext;
        }
        // 明文已过期 / 没有明文：只有 OAuth 独立会话允许照常刷新；`local` / `import` /
        // 判不出一律跳过——拿库里的旧 refresh token 去刷会把客户端手里的令牌轮换掉。
        return match credential_source(account) {
            source if source.may_refresh_on_envelope() => LiveAction::RefreshAsBefore,
            _ => LiveAction::SkipEncrypted,
        };
    }
    if !credentials.differs_from(account) {
        return LiveAction::RefreshAsBefore;
    }
    // 「live 确实更新」只认两个时间戳（`lastRefreshTime` / `expiresAt`），判据与
    // 切号写回的新鲜度校验完全同源：任一侧缺值不比较，相等不算新。
    if auth_file::CredentialFreshness::of_auth_file(&live)
        .newer_than(&auth_file::CredentialFreshness::of_account(account))
        .is_none()
    {
        return LiveAction::RefreshAsBefore;
    }
    LiveAction::Adopt(credentials)
}

/// 把 live 快照回填到账号记录（纯内存；落盘由调用方 `upsert_account` 负责）。
///
/// # 防御纵深（R6-01）
///
/// 入口再判一次「live 是信封、账号是明文字符串 → 一个字段都不写」。`decide_live_action`
/// 已经挡住了这条路，这里是第二道闸：将来若有新调用点（例如 R6-06 的回填写回）绕过判定
/// 直接调本函数，也不会把明文覆盖成信封。
fn apply_live_credentials(account: &mut Value, credentials: &LiveCredentials) {
    let stored_plain = match account.get("access_token") {
        Some(Value::String(text)) => !text.trim().is_empty(),
        _ => false,
    };
    if is_envelope_value(&credentials.access_token) && stored_plain {
        eprintln!("[refresh] 拒绝用加密信封覆盖账号库明文（防御分支，未写入任何字段）");
        return;
    }
    account["access_token"] = credentials.access_token.clone();
    if let Some(refresh_token) = &credentials.refresh_token {
        account["refresh_token"] = refresh_token.clone();
    }
    if let Some(expires_at) = credentials.expires_at {
        account["expiresAt"] = json!(expires_at);
    }
    if let Some(refreshed_at) = credentials.refreshed_at {
        account["refreshedAt"] = json!(refreshed_at);
    }
    if let Some(refresh_expires_at) = credentials.refresh_expires_at {
        account["refreshExpiresAt"] = json!(refresh_expires_at);
    }
    // 官方客户端用这份凭据续期成功（live 比库内更新就是证据），所以「需重新登录」
    // 与暂时失败诊断都已经过时：与真正续期成功同一语义，一起清掉。
    // 这是 [`clear_relogin_marker`] 的第二个调用点，判据仍然是
    // 「凭据已被证明续期过」，没有放宽「只有续期成功才清标记」的约束。
    clear_relogin_marker(account);
}

static ACCOUNT_REFRESH_LOCKS: OnceLock<Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>> =
    OnceLock::new();

/// 获取同账号进程内异步互斥体：同一进程并发刷新同一账号时串行排队，避免重复打刷新接口。
async fn account_refresh_mutex(account_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    let locks = ACCOUNT_REFRESH_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    // 映射只保存 Weak<tokio::sync::Mutex<()>> 句柄用于进程内按账号排队，不含任何业务状态；
    // 即使维护映射时发生 panic 导致锁中毒，清理失效弱引用并按账号重建互斥体即可安全恢复。
    // 同步 MutexGuard 在本函数内（任何 .await 之前）即刻释放，不会跨 await 持有。
    let mut guard = crate::modules::locks::recover(locks);
    guard.retain(|_, weak| weak.strong_count() > 0);
    if let Some(existing) = guard.get(account_id).and_then(Weak::upgrade) {
        return existing;
    }
    let mutex = Arc::new(tokio::sync::Mutex::new(()));
    guard.insert(account_id.to_string(), Arc::downgrade(&mutex));
    mutex
}

/// 账号快照与 `accounts.json` 盘上最新记录的对账结果。
#[derive(Debug, Clone, PartialEq)]
enum StoredReconcile {
    /// 盘上凭据已是客户端加密信封：不刷新、不覆盖，转交信封跳过流程。
    SkipEncrypted(Value),
    /// 盘上已有可用新凭据（并发刷新 / 重登刚写入）：直接采信盘上记录，零请求不回写。
    Adopt(Value),
    /// 盘上同一对令牌已被标记 `needs_relogin`：直接采信已标记记录，避免重复请求。
    AdoptMarked(Value),
    /// 使用合并后的基础记录继续后续判定或刷新。
    Proceed(Value),
}

/// 将调用方快照与 `accounts.json` 中的最新记录对账（纯函数，`now` 由调用方注入）。
fn reconcile_with_stored_account(
    input: &Value,
    stored: Option<Value>,
    now: i64,
) -> StoredReconcile {
    let Some(stored) = stored else {
        return StoredReconcile::Proceed(input.clone());
    };
    if has_envelope_credential(&stored) {
        return StoredReconcile::SkipEncrypted(stored);
    }

    let in_at = input
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("");
    let in_rt = input
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or("");
    let in_exp = input.get("expiresAt").and_then(Value::as_i64);
    let in_refreshed = input.get("refreshedAt").and_then(Value::as_i64);

    let st_at = stored
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("");
    let st_rt = stored
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or("");
    let st_exp = stored.get("expiresAt").and_then(Value::as_i64);
    let st_refreshed = stored.get("refreshedAt").and_then(Value::as_i64);

    let tokens_differ = st_at != in_at || st_rt != in_rt;

    if !has_relogin_marker(&stored)
        && !st_at.is_empty()
        && (!st_rt.is_empty() || st_exp.is_some_and(|e| e > now))
        && (has_relogin_marker(input)
            || (in_rt.is_empty() && !st_rt.is_empty())
            || (tokens_differ
                && (st_refreshed > in_refreshed
                    || (st_refreshed == in_refreshed && st_exp > in_exp))))
    {
        return StoredReconcile::Adopt(stored);
    }

    if !has_relogin_marker(input) && has_relogin_marker(&stored) && st_at == in_at && st_rt == in_rt
    {
        return StoredReconcile::AdoptMarked(stored);
    }

    let input_strictly_newer = in_refreshed > st_refreshed
        || (in_refreshed == st_refreshed && in_exp > st_exp)
        || (!in_rt.is_empty() && st_rt.is_empty())
        || (!has_relogin_marker(input) && has_relogin_marker(&stored) && tokens_differ);
    let base = if input_strictly_newer {
        input.clone()
    } else {
        stored
    };
    StoredReconcile::Proceed(base)
}

// ---------------------------------------------------------------------------
// 续期成功门槛与写回新鲜度（issue #202 家族，T1）
//
// 四件事在同一段临界区里，必须一起看：
// 1. **成功 = 新凭据成功落盘**：服务端一旦轮换 refresh token，本地没写成功就等于把账号
//    写坏（下次拿已消耗的旧 RT 去刷 → 直接 `needs_relogin`）。因此落盘要有界重试，
//    失败时保留进程内新凭据、给可操作诊断，且**不计成功**。
// 2. **写回前核对代次**：保活可能在读快照之后挂很久，期间用户用官方 OAuth 重登了同一
//    UID；旧任务随后整条写回会把新登录态盖掉。写回前重读盘上记录比指纹，不一致就放弃。
// 3. **传输结果未知不算失败**：`code == -1` 时服务端可能已经轮换，先对账再定性。
// 4. 刷新期限的优先级与 `norm_ts(0)` 的修正见 `apply_refresh_response`。
// ---------------------------------------------------------------------------

/// 账号库写入的重试次数上限（含首次尝试）。
///
/// 有界是硬要求：账号库写入失败多半是磁盘满/权限/杀软占用，无限重试会把持锁窗口
/// （最长 30s 的网络请求之外）继续拉长，用户点切号会一直拿到 busy。3 次足够吃掉
/// 「杀软瞬时占用」这类几毫秒的抖动。
const PERSIST_ATTEMPTS: usize = 3;

/// 两次落盘重试之间的等待（毫秒）。
const PERSIST_RETRY_DELAY_MS: u64 = 40;

/// 落盘失败的后续动作说明：明确「凭据没丢、会自动重试、该查什么」。
const PERSIST_FAILURE_HINT: &str =
    "本次新凭据已保留在内存，稍后自动重试；请检查磁盘空间与账号库文件权限";

/// 本次续期成功、但新凭据**没有**成功落盘（内存里留着，等待下一次重试）。
///
/// 取值与凭据事件的 action **同名**（[`credential_events::ACTION_PERSIST_FAILED`]，见该模块
/// 「两套词表不许各漂各的」的契约）：宿主/保活据此**不计成功**（`refresh_failed_at` 同时会
/// 被写上，走既有「暂时失败」展示通道），诊断包按同一取值给出「未计入成功」的次数。
const REFRESH_OUTCOME_PERSIST_FAILED: &str = credential_events::ACTION_PERSIST_FAILED;

/// 账号凭据的「代次指纹」：身份 + 档位 + 一对令牌。
///
/// 为什么用这三项而不是新造一个 `generation` 字段：账号库的持久化键属于稳定契约
/// （`docs/ARCHITECTURE.md` 的「数据存储」），为了识别代次加字段等于改变用户数据格式。
/// 现成字段已经足够：换号会改 `uid`，换档位会改 `variant`，而任何一次续期/重登都必然
/// 改 `access_token`（服务端每次轮换）。三者任一不同就说明「盘上是另一代凭据」。
#[derive(Debug, Clone, PartialEq, Eq)]
struct CredentialFingerprint {
    uid: String,
    variant: String,
    access_token: String,
    refresh_token: String,
}

/// token 的文本形态：字符串原样取，加密信封等对象用 JSON 串（仅用于比较，不落盘）。
fn credential_token_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

fn credential_fingerprint(account: &Value) -> CredentialFingerprint {
    CredentialFingerprint {
        uid: account
            .get("uid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        variant: crate::modules::account::variant_of(account)
            .as_str()
            .to_string(),
        access_token: credential_token_text(account.get("access_token")),
        refresh_token: credential_token_text(account.get("refresh_token")),
    }
}

/// 「已拿到、但还没写进账号库」的新凭据（issue #202 第 1 条 ①）。
///
/// 只在落盘失败后存在，进程退出即消失（不落盘、不进诊断协议）。
#[derive(Debug, Clone)]
struct PendingCredentials {
    /// 本次续期**已消耗掉**的那个 refresh token。
    ///
    /// 这是缓存的失效条件：调用方手里的 RT 只有还等于这个值，才说明「他拿的是旧一代」，
    /// 才允许用缓存里的新凭据替换；一旦有人（用户重登 / 另一次刷新）写入了别的值，
    /// 值就对不上，缓存自然失效 —— 不会把过期凭据塞回新登录态。
    consumed_refresh_token: String,
    access_token: Value,
    refresh_token: Option<Value>,
    expires_at: Option<i64>,
    refreshed_at: Option<i64>,
    refresh_expires_at: Option<i64>,
}

/// 进程内「已拿到但没落盘」的凭据，键是账号身份（`id` 优先、回退 `uid`）。
static PENDING_CREDENTIALS: OnceLock<Mutex<HashMap<String, PendingCredentials>>> = OnceLock::new();

/// 取进程内待落盘缓存的锁。
///
/// 用 `locks::recover` 是允许的那一类（可重建缓存）：临界区里只做 `HashMap` 的插入/删除，
/// 值可以整条重算，中毒后取回内部值继续不会读到「写了一半」的业务状态；
/// 而且**绝不在持锁期间 await**（所有调用都在同步块里取完就放）。
fn pending_credentials_store() -> MutexGuard<'static, HashMap<String, PendingCredentials>> {
    crate::modules::locks::recover(PENDING_CREDENTIALS.get_or_init(|| Mutex::new(HashMap::new())))
}

/// 记下本次续期拿到的凭据（落盘成功前先存，保证后续调用一定能读到新一代）。
fn remember_pending_credentials(identity: &str, consumed_refresh_token: &str, account: &Value) {
    let pending = PendingCredentials {
        consumed_refresh_token: consumed_refresh_token.to_string(),
        access_token: account.get("access_token").cloned().unwrap_or(Value::Null),
        refresh_token: account.get("refresh_token").cloned(),
        expires_at: account.get("expiresAt").and_then(Value::as_i64),
        refreshed_at: account.get("refreshedAt").and_then(Value::as_i64),
        refresh_expires_at: account.get("refreshExpiresAt").and_then(Value::as_i64),
    };
    pending_credentials_store().insert(identity.to_string(), pending);
}

/// 丢弃待落盘缓存（落盘成功、或盘上已换成另一代时调用）。
fn forget_pending_credentials(identity: &str) {
    pending_credentials_store().remove(identity);
}

/// 丢弃某账号的进程内待落盘凭据（登录态被**整代**替换时调用，如原位重登）。
///
/// 为什么需要显式清理：落盘失败留下的那一代只有在「调用方手里的 RT 仍是那次被消耗的值」
/// 时才会被 [`overlay_pending_credentials`] 采用，重登后新 RT 必然不等于它，缓存理论上
/// 会自己失效。但用户刚重新登录、盘上已经是全新一代，把一个注定不会被采用的缓存留在
/// 进程里，只会在下次排查「这个账号到底用哪一代令牌」时多出一条无法解释的状态。
///
/// 按账号身份（`id` 优先、回退 `uid`，与缓存键同口径）整体删除；没有缓存时是空操作。
pub fn discard_pending_credentials(account: &Value) {
    if let Some(identity) = account_identity(account) {
        forget_pending_credentials(&identity);
    }
}

/// 若调用方手里的 RT 仍是「已被消耗」的那一个，用进程内新凭据替换（返回是否替换过）。
///
/// 三个分支必须分清：
/// - RT 等于 `consumed_refresh_token` → **替换**（调用方拿的是旧一代）；
/// - RT 已经等于缓存里的新 RT → 什么都不做（缓存还有用：下一次落盘要用它）；
/// - 其它值 → 缓存**失效**并删除（盘上/调用方已有更新的一代，留着只会将来误覆盖）。
fn overlay_pending_credentials(account: &mut Value) -> bool {
    let Some(identity) = account_identity(account) else {
        return false;
    };
    let current_rt = account
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let pending = {
        let store = pending_credentials_store();
        match store.get(&identity) {
            Some(pending) => pending.clone(),
            None => return false,
        }
    };
    if current_rt != pending.consumed_refresh_token {
        let already_new = pending
            .refresh_token
            .as_ref()
            .and_then(Value::as_str)
            .is_some_and(|rt| rt == current_rt);
        if !already_new {
            eprintln!("[refresh] 丢弃进程内待落盘凭据：账号已是更新的一代");
            forget_pending_credentials(&identity);
        }
        return false;
    }
    if !pending.access_token.is_null() {
        account["access_token"] = pending.access_token;
    }
    if let Some(refresh_token) = pending.refresh_token {
        account["refresh_token"] = refresh_token;
    }
    if let Some(expires_at) = pending.expires_at {
        account["expiresAt"] = json!(expires_at);
    }
    if let Some(refreshed_at) = pending.refreshed_at {
        account["refreshedAt"] = json!(refreshed_at);
    }
    if let Some(refresh_expires_at) = pending.refresh_expires_at {
        account["refreshExpiresAt"] = json!(refresh_expires_at);
    }
    eprintln!("[refresh] 采用进程内待落盘的新凭据（上一次落盘失败，本次继续重试）");
    true
}

/// 带界重试的账号库写入：`Ok(())` 表示盘上**确实**已经是这份记录。
async fn persist_account_bounded(account: &Value) -> std::io::Result<()> {
    let mut last_error: Option<std::io::Error> = None;
    for attempt in 1..=PERSIST_ATTEMPTS {
        match upsert_account(account) {
            Ok(()) => return Ok(()),
            Err(error) => {
                eprintln!(
                    "[refresh] 账号库写入失败（第 {attempt}/{PERSIST_ATTEMPTS} 次）：{error}"
                );
                last_error = Some(error);
                if attempt < PERSIST_ATTEMPTS {
                    tokio::time::sleep(std::time::Duration::from_millis(PERSIST_RETRY_DELAY_MS))
                        .await;
                }
            }
        }
    }
    Err(last_error.unwrap_or_else(|| std::io::Error::other("账号库写入失败")))
}

/// 同账号是否有「已拿到、但还没写进账号库」的新一代凭据（落盘失败后的恢复入口）。
///
/// 判据与 [`overlay_pending_credentials`] 同源：调用方手里的 RT 仍是那次**已消耗**的值，
/// 或已经是缓存里的新 RT。两者都说明「这一代新凭据只存在于本进程内存」。
fn pending_credentials_ready(account: &Value) -> bool {
    let Some(identity) = account_identity(account) else {
        return false;
    };
    let current_rt = account
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let store = pending_credentials_store();
    store.get(&identity).is_some_and(|pending| {
        current_rt == pending.consumed_refresh_token
            || pending
                .refresh_token
                .as_ref()
                .and_then(Value::as_str)
                .is_some_and(|rt| rt == current_rt)
    })
}

/// 落盘失败后的「仅重试持久化」：**不发 HTTP、不再消耗 refresh token**。
///
/// CONTRACT-V2-FROZEN 第 1.3 / F20 节：刷新成功但写回失败时保留 inflight；同进程下一次
/// 调用必须先把这一代写进账号库，写成功才清 inflight 并推进 owner 代次。进程重启后
/// inflight 残留会让闸门直接阻断（response_unknown），绝不在旧 RT 上重试。
async fn retry_pending_persistence(mut account: Value, _trigger: RefreshTrigger) -> Value {
    let identity = account_identity(&account);
    match credential_owner::owner_state_lookup(&account) {
        OwnerLookup::State(OwnerState::Shift | OwnerState::ResponseUnknown) => {}
        OwnerLookup::State(OwnerState::Revoked) => {
            // 吊销粘性：这一代 pending 凭据已无意义，丢弃并如实阻断。
            if let Some(identity) = identity.as_deref() {
                forget_pending_credentials(identity);
            }
            return gate_blocked(account, RtBlock::Revoked);
        }
        lookup => {
            let block = match lookup {
                OwnerLookup::Missing => RtBlock::MigrationRequired,
                OwnerLookup::Unavailable => RtBlock::OwnerStateUnavailable,
                OwnerLookup::NoIdentity => RtBlock::OwnerUnknown,
                OwnerLookup::State(OwnerState::OfficialClient) => RtBlock::OfficialClientOwned,
                OwnerLookup::State(OwnerState::HandoffPending) => RtBlock::HandoffPending,
                _ => RtBlock::OwnerUnknown,
            };
            return gate_blocked(account, block);
        }
    }
    let lock = match auth_file::try_acquire_credential_write_lock() {
        Ok(lock) => lock,
        Err(reason) => return refresh_skipped_by_credential_lock(account, reason),
    };
    let result = persist_account_bounded(&account).await;
    drop(lock);
    match result {
        Ok(()) => {
            if let Some(identity) = identity.as_deref() {
                forget_pending_credentials(identity);
            }
            credential_owner::clear_inflight_attempt(&account);
            let _ = credential_owner::commit_refresh_success(&account, 0);
            account[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_REFRESHED);
            credential_events::record_for_account(&account, ACTION_REFRESHED, REASON_OK);
            eprintln!("[refresh] 落盘重试成功：采用进程内待落盘的新一代凭据（未发 HTTP）");
            account
        }
        Err(error) => {
            account["refresh_failed_at"] = json!(now_ms());
            account["refresh_failed_reason"] = json!(persist_failure_message(&error));
            account[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_PERSIST_FAILED);
            let _ = credential_owner::record_refresh_response_unknown(&account, "persist_failed");
            // 保留 inflight：重启后闸门阻断。
            account
        }
    }
}

/// 单测「模拟进程重启」：清掉全部进程内状态（磁盘文件保留）。
///
/// 生产不编译。用途：响应丢失 / 写回失败用例在断言「重启后旧代重试 HTTP=0」前，
/// 必须让进程内 pending 凭据、401 预约与网关拒绝候选都消失，否则测的是同进程恢复。
#[cfg(test)]
pub(crate) fn reset_process_state_for_test() {
    pending_credentials_store().clear();
    if let Some(reservations) = UNAUTHORIZED_REFRESH_TIMES.get() {
        crate::modules::locks::recover(reservations).clear();
    }
    if let Some(candidates) = UNAUTHORIZED_REFRESH_CANDIDATES.get() {
        crate::modules::locks::recover(candidates).clear();
    }
    set_unauthorized_clock_for_test(None);
}

/// 锁内写回的结论。
#[derive(Debug)]
enum WriteBack {
    /// 本次结果已落盘。
    Persisted,
    /// 盘上凭据已是另一代：放弃凭据写回，保留现状（一个字节都不写）。
    Stale,
    /// 有界重试后仍然写不进去。
    Failed(std::io::Error),
}

/// 锁内「核对代次 + 写回」的唯一入口（issue #202 第 1 条 ② / 第 2 条）。
///
/// `baseline` 是**进入临界区那一刻**盘上的指纹（`None` = 当时盘上还没有这条记录）。
/// 写回前重读一次：指纹变了说明期间有人写入了新一代（用户用官方 OAuth 重登同一 UID /
/// 另一次刷新成功），此时：
///
/// - **凭据字段一律不写**——写下去就是拿旧快照覆盖刚重登的登录态；
/// - **`needs_relogin` 也不写**——那条结论是对「已被顶掉的那一代」做出的，扣到新登录态上
///   会让用户刚登完就看到「登录已失效」；
/// - 只记一行诊断日志，盘上一个字节都不动。
async fn persist_refresh_result(
    identity: Option<&str>,
    baseline: Option<&CredentialFingerprint>,
    updated: &Value,
) -> WriteBack {
    if let (Some(identity), Some(baseline)) = (identity, baseline) {
        if let Some(current) = crate::modules::account::find_account(identity) {
            if credential_fingerprint(&current) != *baseline {
                eprintln!(
                    "[refresh] 放弃写回：盘上凭据已是另一代（UID/档位/令牌指纹与本次基线不一致），保留现状"
                );
                return WriteBack::Stale;
            }
        }
    }
    match persist_account_bounded(updated).await {
        Ok(()) => WriteBack::Persisted,
        Err(error) => WriteBack::Failed(error),
    }
}

/// 传输结果未知（`code == -1`）时的本地对账（issue #202 第 4 条）。
///
/// 请求可能已经到达服务端并轮换了 refresh token，「确定失败」是错误结论（会在界面上
/// 显示成账号有问题）。这里只用**本地事实**判断「是否已经出现新一代凭据」，不再发请求：
///
/// - 盘上记录的指纹与基线不同 → 已出现新一代（重登 / 另一次刷新成功），采信它；
/// - 官方登录态（live 认证文件）比库内更新 → 回填后落盘。
///
/// 返回 `(账号, 是否需要落盘)`；`None` = 本地没有任何新代次的证据 → 按暂时失败处理。
fn reconcile_transport_unknown(
    account: &Value,
    baseline: Option<&CredentialFingerprint>,
) -> Option<(Value, bool)> {
    let stored = account_identity(account)
        .as_deref()
        .and_then(crate::modules::account::find_account);
    if let Some(current) = stored {
        let newer = match baseline {
            Some(baseline) => credential_fingerprint(&current) != *baseline,
            // 进临界区时盘上还没有记录，现在有了：期间确实有人写入了新一代。
            None => true,
        };
        if newer {
            return Some((current, false));
        }
    }
    match decide_live_action(account, crate::modules::account::variant_of(account)) {
        LiveAction::Adopt(credentials) => {
            let mut next = account.clone();
            apply_live_credentials(&mut next, &credentials);
            Some((next, true))
        }
        _ => None,
    }
}

/// 落盘失败的用户可见文案（走既有 `refresh_failed_reason` 通道，不新造协议）。
fn persist_failure_message(error: &std::io::Error) -> String {
    format!("续期成功但账号库写入失败（{error}），{PERSIST_FAILURE_HINT}")
}

/// 刷新单账号 token（POST /v2/plugin/auth/token/refresh），成功则落盘并返回新账号。
///
/// 失败按 [`classify_refresh_failure`] 分级：
/// - `Revoked` / 缺 refresh token → 写 `needs_relogin`（确实无法续期）；
/// - `Temporary` / `Unknown` → **不写标记**，只写 `refresh_failed_at` /
///   `refresh_failed_reason`，保留原凭据等下一次重试。
///
/// 成功是**唯一**清除标记的地方（`needs_relogin` / reason / since / 退避计数一起清）；
/// 唯一的另一种「凭据被证明续期过」是 adopt（见下），它清的是同一批字段。
///
/// # 当前账号不再被抢刷（T01）+ 信封分流（R6-01/R6-02）
///
/// 入口先过两道「不刷新」闸门（都在抢锁之前，因为它们既不发请求也不改凭据）：
/// 1. `__at_rest` 临时副本（R6-06）→ 直接返回，outcome `skipped_at_rest`；
/// 2. 凭据是加密信封（`access_token` 或 `refresh_token`）→ 直接返回，outcome
///    `skipped_encrypted`；顺带惰性清理 R6-02 的历史误标。
///
/// 然后获取同账号进程内锁与跨进程 `credentials.lock`，在锁内重读 `accounts.json` 对账，
/// 再判定 live 认证文件（[`decide_live_action`]）：
/// - live 是明文且更新 → **adopt**：只回填账号库，不发请求、不写 live；
/// - live 是信封且库内明文仍有效 → **保留明文**（`kept_plaintext`）；
/// - live 是信封且不该刷新 → **跳过**（`skipped_encrypted`）；
/// - live 存在但读不出来 → **跳过本次**（不落盘、不写标记）；
/// - 其它情况 → 与改造前逐字一致，照常刷新。
///
/// # 凭据写入互斥（issue #202）
///
/// 整个「读快照 → 打刷新接口 → 写回账号库」都在 `locks/credentials.lock` 里完成，
/// 与切号写回共用同一把锁。两条硬约束：
///
/// 1. **必须在发出刷新请求之前抢到锁**。刷新会轮换 refresh token：若先打接口再抢锁，
///    抢不到就只能丢弃新令牌，而服务端已经把旧令牌作废 —— 那等于把账号写成
///    「需重新登录」，比原来那个 bug 更糟；
/// 2. **抢不到就立即失败**（不等待、不降级继续）：不调用 `upsert_account`、不写
///    `needs_relogin`，只在返回值里放一个内存标记供保活/复核判定为「跳过」。
pub async fn refresh_account_token(account: Value) -> Value {
    refresh_account_token_with_trigger(account, RefreshTrigger::Manual).await
}

pub async fn refresh_account_token_with_trigger(account: Value, trigger: RefreshTrigger) -> Value {
    refresh_account_token_collect_audit(account, trigger)
        .await
        .0
}

/// 刷新一次，并把本次请求的审计要素一起交回给调用方。
///
/// 拆出这一层是为了让 [`refresh_after_unauthorized`] 拿到 `prevRtJti` / `newRtJti` 与
/// 结论：断路器上锁时要在 `gateway_rejected` 审计行里补齐令牌代次配对，而那两个值
/// 只在刷新内部算得出来。对外契约（返回值与原 `refresh_account_token_with_trigger`
/// 逐字一致）由上层包装保持。
async fn refresh_account_token_collect_audit(
    account: Value,
    trigger: RefreshTrigger,
) -> (Value, RefreshRequestAudit) {
    let started = Instant::now();
    let mut audit = RefreshRequestAudit::default();
    let mut fresh = refresh_account_token_inner(account, trigger, &mut audit).await;
    if let Some(outcome) = audit.outcome.or_else(|| match refresh_outcome(&fresh) {
        Some(REFRESH_OUTCOME_SKIPPED_CREDENTIAL_LOCK) => Some(RefreshAuditOutcome::SkippedLock),
        Some(REFRESH_OUTCOME_SKIPPED_ENCRYPTED | REFRESH_OUTCOME_KEPT_PLAINTEXT) => {
            Some(RefreshAuditOutcome::SkippedEnvelope)
        }
        _ => None,
    }) {
        refresh_audit::record(
            &fresh,
            RefreshAuditFields {
                trigger,
                outcome,
                http_status: audit.http_status,
                hop: None,
                previous_rt_jti: audit.previous_rt_jti.clone(),
                new_rt_jti: audit.new_rt_jti.clone(),
                elapsed_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
            },
        );
    }
    // 5.14.2：只有刷新本身已被 401/403 判为吊销后，才追加一次只读 `sessions/status` 探测，
    // 命中 `session_revoked` 时把账号的失效原因细分开；任何失败/超时均不改原有结论。
    if audit.probe_session_status
        && has_confirmed_revocation(&fresh)
        && probe_session_revoked(&fresh).await == SessionProbeOutcome::Revoked
    {
        if let Some(updated) = upgrade_session_revoked(&fresh) {
            fresh = updated;
        }
    }
    (fresh, audit)
}

/// 只有实际请求结果可产生 refreshed 审计行。并发对账采用本地代次时不会凭空多一条请求。
#[derive(Default)]
struct RefreshRequestAudit {
    outcome: Option<RefreshAuditOutcome>,
    http_status: Option<u16>,
    previous_rt_jti: Option<String>,
    new_rt_jti: Option<String>,
    /// 本次刷新已被 401/403 拒绝并按吊销处理 → 可追加 `session_revoked` 细归因探测。
    probe_session_status: bool,
}

// ---------------------------------------------------------------------------
// 5.14.2：续期 401/403 被拒后的 session_revoked 细归因
// ---------------------------------------------------------------------------
//
// 对齐官方 `SessionRevokedGate` 的只读探测：只在**已经** 401/403 失败并写入「需重新登录」后，
// 用当前（已过期的）access token 发一次 `GET /auth/sessions/status`（3s 超时、不刷新、不重试）。
// 只有 `HTTP 200` + 数字 `code != 0` + `reason == "session_revoked"` 才给账号追加一个可选字段
// `needs_relogin_kind = "session_revoked"`；其余响应 / 异常 / 超时全部保持现状（无新字段、无新请求日志）。
// 成功路径、保活/签到/切号判定（只读 `has_confirmed_revocation`）均不受影响。

const SESSION_STATUS_PATH: &str = "/auth/sessions/status";
const SESSION_STATUS_TIMEOUT: Duration = Duration::from_secs(3);
const SESSION_PROBE_MEMO_TTL: Duration = Duration::from_secs(30);
const SESSION_PROBE_KILL_SWITCH_ENV: &str = "WB_SHIFT_SESSION_STATUS_PROBE";
const NEEDS_RELOGIN_KIND_FIELD: &str = "needs_relogin_kind";
const SESSION_REVOKED_KIND: &str = "session_revoked";
const SESSION_REVOKED_SUFFIX: &str = "（服务端确认会话已被移除）";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionProbeOutcome {
    Revoked,
    NotRevoked,
    Inconclusive,
}

#[derive(Clone)]
struct SessionProbeMemo {
    at: Instant,
    outcome: SessionProbeOutcome,
    token_fp: String,
}

fn session_probe_memo() -> &'static Mutex<HashMap<String, SessionProbeMemo>> {
    static MEMO: OnceLock<Mutex<HashMap<String, SessionProbeMemo>>> = OnceLock::new();
    MEMO.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 单测注入：避免 `sessions/status` 探测打到真实网关；与 `REFRESH_URL_OVERRIDE` 分离。
#[cfg(test)]
static SESSION_STATUS_URL_OVERRIDE: Mutex<Option<(String, String)>> = Mutex::new(None);

#[cfg(test)]
pub(crate) struct SessionStatusUrlOverrideForTest;

#[cfg(test)]
impl SessionStatusUrlOverrideForTest {
    pub(crate) fn set(account_id: &str, url: String) -> Self {
        *crate::modules::locks::recover(&SESSION_STATUS_URL_OVERRIDE) =
            Some((account_id.to_string(), url));
        Self
    }
}

#[cfg(test)]
impl Drop for SessionStatusUrlOverrideForTest {
    fn drop(&mut self) {
        crate::modules::locks::recover(&SESSION_STATUS_URL_OVERRIDE).take();
    }
}

#[cfg(test)]
fn test_session_status_url_override(account: &Value) -> Option<String> {
    let guard = crate::modules::locks::recover(&SESSION_STATUS_URL_OVERRIDE);
    let (key, url) = guard.as_ref()?;
    let matched = key == "*"
        || ["id", "uid"].iter().any(|field| {
            account
                .get(*field)
                .and_then(Value::as_str)
                .is_some_and(|value| value == key)
        });
    matched.then(|| url.clone())
}

fn session_status_url(account: &Value) -> String {
    #[cfg(test)]
    if let Some(url) = test_session_status_url_override(account) {
        return url;
    }
    let variant = crate::modules::account::variant_of(account);
    format!(
        "{}{}{}",
        variant.api_endpoint(),
        variant.api_prefix(),
        SESSION_STATUS_PATH
    )
}

/// 当前（已过期但仍可读的）明文 access token 的摘要；信封 / 临时副本 / 缺失一律 None（不探测）。
fn session_probe_token_fp(account: &Value) -> Option<String> {
    if is_at_rest_temp(account) || has_envelope_credential(account) {
        return None;
    }
    let token = account
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())?;
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    Some(format!("{:x}", hasher.finalize()))
}

fn session_status_headers(account: &Value, token: &str) -> HashMap<String, String> {
    let mut headers = HashMap::new();
    headers.insert(
        "Authorization".to_string(),
        format!("Bearer {}", token.trim()),
    );
    headers.insert("Accept".to_string(), "application/json".to_string());
    if let Some(domain) = account
        .get("domain")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|domain| !domain.is_empty())
    {
        headers.insert("X-Domain".to_string(), domain.to_string());
    }
    headers
}

/// 与官方 `readRevokedResult` 对齐（但更保守：非 200 不当作「已定论不吊销」，只按不确定处理）。
fn interpret_session_status(
    transport_completed: bool,
    status: Option<u16>,
    body: &Value,
) -> SessionProbeOutcome {
    if !transport_completed || status != Some(200) {
        return SessionProbeOutcome::Inconclusive;
    }
    let Some(code) = body.get("code").and_then(Value::as_i64) else {
        return SessionProbeOutcome::NotRevoked;
    };
    if code != 0 && body.get("reason").and_then(Value::as_str) == Some(SESSION_REVOKED_KIND) {
        SessionProbeOutcome::Revoked
    } else {
        SessionProbeOutcome::NotRevoked
    }
}

fn cached_session_probe(identity: &str, token_fp: &str) -> Option<SessionProbeOutcome> {
    let guard = crate::modules::locks::recover(session_probe_memo());
    let memo = guard.get(identity)?;
    (memo.token_fp == token_fp && memo.at.elapsed() < SESSION_PROBE_MEMO_TTL)
        .then_some(memo.outcome)
}

fn record_session_probe(identity: &str, token_fp: &str, outcome: SessionProbeOutcome) {
    let mut guard = crate::modules::locks::recover(session_probe_memo());
    guard.insert(
        identity.to_string(),
        SessionProbeMemo {
            at: Instant::now(),
            outcome,
            token_fp: token_fp.to_string(),
        },
    );
}

async fn probe_session_revoked(account: &Value) -> SessionProbeOutcome {
    if std::env::var(SESSION_PROBE_KILL_SWITCH_ENV).is_ok_and(|value| value == "0") {
        return SessionProbeOutcome::Inconclusive;
    }
    // 单测里凡是用本地 stub 替换了刷新 URL 的账号，若没显式提供 status 覆盖地址就跳过探测，
    // 避免测试打到真实网关（生产不编译这段）。
    #[cfg(test)]
    if test_session_status_url_override(account).is_none() && test_url_override(account).is_some() {
        return SessionProbeOutcome::Inconclusive;
    }
    let Some(token_fp) = session_probe_token_fp(account) else {
        return SessionProbeOutcome::Inconclusive;
    };
    let Some(identity) = account_identity(account) else {
        return SessionProbeOutcome::Inconclusive;
    };
    if let Some(outcome) = cached_session_probe(&identity, &token_fp) {
        return outcome;
    }
    // 同账号单飞（复用刷新账号锁；此时刷新内层已释放 credentials.lock / 账号锁）。
    let lock = account_refresh_mutex(&identity).await;
    let _guard = lock.lock_owned().await;
    if let Some(outcome) = cached_session_probe(&identity, &token_fp) {
        return outcome;
    }
    let Some(token) = account
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
    else {
        return SessionProbeOutcome::Inconclusive;
    };
    let headers = session_status_headers(account, &token);
    let url = session_status_url(account);
    let outcome = match tokio::time::timeout(
        SESSION_STATUS_TIMEOUT,
        crate::modules::config::http_request_with_status_classified(
            &url,
            "GET",
            None,
            Some(&headers),
        ),
    )
    .await
    {
        Ok(response) => interpret_session_status(
            matches!(
                response.transport,
                crate::modules::config::HttpTransportState::Completed
            ),
            response.status,
            &response.body,
        ),
        Err(_) => SessionProbeOutcome::Inconclusive,
    };
    record_session_probe(&identity, &token_fp, outcome);
    outcome
}

/// 纯内存写入细分标记（保留原有吊销前缀，只追加后缀）；已带标记则返回 false。
fn mark_session_revoked_kind(account: &mut Value) -> bool {
    if account
        .get(NEEDS_RELOGIN_KIND_FIELD)
        .and_then(Value::as_str)
        == Some(SESSION_REVOKED_KIND)
    {
        return false;
    }
    account[NEEDS_RELOGIN_KIND_FIELD] = json!(SESSION_REVOKED_KIND);
    if let Some(reason) = account
        .get("needs_relogin_reason")
        .and_then(Value::as_str)
        .map(str::to_string)
    {
        if !reason.is_empty() && !reason.contains(SESSION_REVOKED_SUFFIX) {
            account["needs_relogin_reason"] = json!(format!("{reason}{SESSION_REVOKED_SUFFIX}"));
        }
    }
    true
}

/// 把一次已落盘的 401/403 吊销结果升级为 `session_revoked` 细分；期间有人重登/刷新/改号则放弃。
fn upgrade_session_revoked(fresh: &Value) -> Option<Value> {
    if fresh.get("needs_relogin").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let reason = fresh.get("needs_relogin_reason").and_then(Value::as_str)?;
    if !reason.starts_with(REVOKED_REASON_PREFIX) {
        return None;
    }
    if fresh.get(NEEDS_RELOGIN_KIND_FIELD).and_then(Value::as_str) == Some(SESSION_REVOKED_KIND) {
        return None;
    }
    let identity = account_identity(fresh)?;
    let stored = crate::modules::account::find_account(&identity)?;
    if stored.get("needs_relogin").and_then(Value::as_bool) != Some(true)
        || stored.get("needs_relogin_checked_at") != fresh.get("needs_relogin_checked_at")
        || stored.get("access_token").and_then(Value::as_str)
            != fresh.get("access_token").and_then(Value::as_str)
    {
        return None;
    }
    let mut to_store = stored;
    if !mark_session_revoked_kind(&mut to_store) {
        return None;
    }
    if let Err(error) = crate::modules::account::upsert_account(&to_store) {
        eprintln!("[refresh] session_revoked 归因写入失败（仅影响文案细分）：{error}");
        return None;
    }
    let mut updated = fresh.clone();
    mark_session_revoked_kind(&mut updated);
    eprintln!("[refresh] 续期被拒后确认 session_revoked，已更新失效原因");
    Some(updated)
}

async fn refresh_account_token_inner(
    mut account: Value,
    trigger: RefreshTrigger,
    audit: &mut RefreshRequestAudit,
) -> Value {
    if has_confirmed_revocation(&account) {
        return account;
    }
    // 输入快照可能落后于盘上（并发刷新/切号/重登刚写回）：盘上已是确定性吊销时直接
    // 返回盘上记录，避免重复进入闸门/再次尝试（复核与 401 重试都走这里）。
    if let Some(stored) = account_identity(&account)
        .as_deref()
        .and_then(crate::modules::account::find_account)
    {
        if has_confirmed_revocation(&stored) {
            return stored;
        }
    }
    // ⓪ R6-06 契约：解密出的临时副本绝刷新（会轮换掉客户端手里的令牌）。
    if is_at_rest_temp(&account) {
        account[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_SKIPPED_AT_REST);
        return account;
    }
    // ⓪' R6-02：信封凭据不是「缺少 refresh token」。必须在下面 `rt.is_empty()` 之前判，
    // 否则信封的 refresh_token（对象）取 `as_str()` 得空串，会走进「缺 RT」分支误标重登。
    if has_envelope_credential(&account) {
        return skip_encrypted_credential(account);
    }
    // ⓪'' Q23：客户端激活态不再在这里分「自动 / 手动」两套规则。唯一的刷新闸门
    // （credential_owner::gate_rt_request）对 Manual 与自动触发执行**完全相同**的
    // owner/代次判定；命中激活态时由闸门持久化 owner=official_client 并阻断（0 HTTP）。
    // 旧的 `trigger != RefreshTrigger::Manual` 绕过已按 CONTRACT-V2-FROZEN 第 2 节删除。
    // 同账号进程内互斥：让同进程并发刷新排队，后进者在锁内通过 `accounts.json` 对账直接 adopt。
    let account_id = account_identity(&account);
    let _account_lock = match account_id.as_deref() {
        Some(id) => Some(account_refresh_mutex(id).await.lock_owned().await),
        None => None,
    };
    // 排队期间前一次请求可能轮换成功却写盘失败。拿到单账号锁后才读取待落盘凭据，
    // 让后进者看到内存中已替换的 RT（issue #202）。
    overlay_pending_credentials(&mut account);
    // 上一次刷新成功但写回账号库失败：同进程下一次调用**只重试持久化、不发 HTTP**
    // （CONTRACT-V2-FROZEN 第 1.3 / F20 节）。必须排在闸门之前：此时 owner 已是
    // response_unknown，先过闸门会把可本地恢复的账号判死。
    if pending_credentials_ready(&account) {
        return retry_pending_persistence(account, trigger).await;
    }
    // ⓪''' 快照落后于盘上（并发刷新/切号/重登刚写回）：先做**零请求**对账，能采信盘上
    // 记录就直接返回（adopt），避免 stale 快照被闸门判成 generation_mismatch 把正常
    // 并发误伤成阻断；盘上已吊销/信封也在这里一次处理。
    if let Some(stored) = account_id
        .as_deref()
        .and_then(crate::modules::account::find_account)
    {
        // 输入快照缺 RT 时不在这里 adopt：下面的「缺 refresh token」分支会沿用既有语义
        // （先把盘上 RT 补进本次请求再刷新），否则调用方会拿到一份没续期过的旧凭据。
        let input_has_rt = account
            .get("refresh_token")
            .and_then(Value::as_str)
            .is_some_and(|token| !token.trim().is_empty());
        match reconcile_with_stored_account(&account, Some(stored), now_ms()) {
            StoredReconcile::SkipEncrypted(s) => return skip_encrypted_credential(s),
            StoredReconcile::Adopt(s) | StoredReconcile::AdoptMarked(s) if !input_has_rt => {
                account = s;
            }
            StoredReconcile::Adopt(mut s) => {
                s[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_ADOPTED);
                credential_events::record_for_account(&s, ACTION_ADOPTED, REASON_OK);
                return s;
            }
            StoredReconcile::AdoptMarked(mut s) => {
                s[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_REFRESHED);
                return s;
            }
            StoredReconcile::Proceed(merged) => account = merged,
        }
    }
    let mut previous_access_token = account
        .get("access_token")
        .and_then(|value| value.as_str())
        .map(str::to_string);
    let mut rt = account
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_default();
    if rt.is_empty() {
        if let Some(stored) = account_id
            .as_deref()
            .and_then(crate::modules::account::find_account)
        {
            if has_confirmed_revocation(&stored) {
                return stored;
            }
            match reconcile_with_stored_account(&account, Some(stored.clone()), now_ms()) {
                StoredReconcile::SkipEncrypted(s) => {
                    return skip_encrypted_credential(s);
                }
                _ => {
                    let disk_rt = stored
                        .get("refresh_token")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if !disk_rt.is_empty() {
                        account = stored;
                        previous_access_token = account
                            .get("access_token")
                            .and_then(|value| value.as_str())
                            .map(str::to_string);
                        rt = disk_rt;
                    }
                }
            }
        }
    }
    if rt.is_empty() {
        // 没有 refresh token 属于「确实无法续期」，按吊销处理。
        //
        // 这里是凭据写入互斥的**明确豁免**：不持 `credentials.lock` 就 `upsert_account`。
        // 与文件头「两个写入入口必须共用同一把锁」的差别有两点：
        // ① 那把锁要防的是「服务端已经把 refresh token 轮换掉、盘上还是旧的」这种双写竞态，
        //    没有 refresh token 连刷新请求都发不出去，根本不存在「已被轮换的新令牌被丢弃」，
        //    这里写下的只是一条「需重新登录」标记 + 未改动的原凭据；
        // ② `upsert_account` 是「重新 load 全量账号库 → 只替换本账号 → 整文件原子写」的读改写，
        //    不是把整份账号库覆盖成手里的旧快照，因此不会像主路径那样用过期快照盖掉别人的写入。
        // 主路径（下面抢锁那段）之所以必须持锁，是因为它中间要 await 一次会轮换令牌的 HTTP 请求。
        // 走到这里已经排除了信封（上面 ⓪'），所以这条标记是真的「RT 被删/被吊销」。
        //
        // 这里**故意不调用** [`forget_pending_credentials`]（5 条落盘路径中不删缓存的两处之一，
        // 另一处是上面的 `LiveAction::Adopt` 分支）。为什么不删：紧跟着的 `upsert_account` 是
        // `let _ =`，写盘失败会被吞掉；此时盘上仍是「上一代凭据 + 没有标记」的样子，而进程内
        // 那条 pending 凭据是上一次刷新**已拿到**的新一代副本。删掉它等于把这一代彻底丢了，
        // 下一次调用只能拿盘上那条早被服务端轮换掉的 refresh_token 去刷 —— 精确复现 issue #202。
        //
        // 什么时候会被清（三条路，都有人主动收尾，不需要在这里兜底）：
        // ① 下一次成功落盘：`WriteBack::Persisted`、或 `code == -1` 对账后 `persist_account_bounded` 成功；
        // ② 发现盘上已是另一代：`WriteBack::Stale`，或 `overlay_pending_credentials` 判定缓存失效；
        // ③ 账号被删除：`account::delete_account` → [`discard_pending_credentials`]。
        mark_relogin_required(&mut account, MISLABELED_RELOGIN_REASONS[0].to_string());
        let _ = upsert_account(&account);
        credential_events::record_for_account(
            &account,
            ACTION_REFRESH_FAILED,
            REASON_MISSING_REFRESH_TOKEN,
        );
        audit.outcome = Some(RefreshAuditOutcome::Revoked);
        return account;
    }

    // ① 锁外预判闸门：任何 trigger（含 Manual）同规则；Block 时 0 HTTP、0 账号库写入。
    // 闸门内部只写它自己的 owner 迁移证据与 gate-events，不碰 credentials.lock。
    let generation =
        match credential_owner::gate_rt_request(&gate_probe_account(&account), trigger, None) {
            RtGateDecision::Allow { generation } => generation,
            // 被吊销 / 交接中：阻断前先尝试只读从官方客户端接回（决策 #13）；不满足条件
            // （缺/不可读、跨 uid、信封、凭据不更新、锁忙）才落既有阻断或 needs_relogin。
            RtGateDecision::Block(block @ (RtBlock::Revoked | RtBlock::HandoffPending)) => {
                match try_adopt_revoked_from_client(account).await {
                    RevokedAdopt::Adopted(next) | RevokedAdopt::NeedsRelogin(next) => return next,
                    RevokedAdopt::KeepBlocked(next) => return gate_blocked(next, block),
                }
            }
            RtGateDecision::Block(block) => return gate_blocked(account, block),
        };
    // ② 写单次消费日志：落盘成功才允许构造请求（写失败 => blocked inflight_write_failed）。
    // 必须先写 inflight、后抢 credentials.lock —— 持锁期间不得再取任何其它锁（AGENTS.md 第 4 节）。
    let attempt_id = match credential_owner::begin_inflight_attempt(&account, trigger, generation) {
        Ok(attempt_id) => attempt_id,
        Err(block) => return gate_blocked(account, block),
    };

    // ③ 抢 credentials.lock：抢不到时立刻清掉 inflight（确认没发请求）并立即失败。
    #[cfg(test)]
    if credential_lock_busy_override_matches(&account) {
        credential_owner::finish_inflight_attempt(&account, &attempt_id);
        return refresh_skipped_by_credential_lock(account, "测试注入：凭据锁忙".to_string());
    }

    let lock = match auth_file::try_acquire_credential_write_lock() {
        Ok(lock) => lock,
        Err(reason) => {
            credential_owner::finish_inflight_attempt(&account, &attempt_id);
            return refresh_skipped_by_credential_lock(account, reason);
        }
    };

    // ② 锁内重读 `accounts.json` 并对账：同账号并发刷新/切换/重登可能刚把最新凭据或标记落盘，
    // 必须在 `decide_live_action` 与发出刷新请求之前完成，否则会拿旧 RT 再刷一次把新令牌顶废。
    let stored = account_id
        .as_deref()
        .and_then(crate::modules::account::find_account);
    if let Some(stored) = stored
        .as_ref()
        .filter(|account| has_confirmed_revocation(account))
    {
        let mut stored = stored.clone();
        stored[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_REFRESHED);
        drop(lock);
        credential_owner::finish_inflight_attempt(&stored, &attempt_id);
        return stored;
    }
    // 写回基线：进入临界区那一刻盘上的凭据代次（`None` = 当时盘上还没有这条记录）。
    // `credentials.lock` 只挡住切号与刷新，官方 OAuth 重登并不经过它，因此请求返回后
    // 盘上可能已经是另一代 —— 写回前必须拿这份基线核对（见 `persist_refresh_result`）。
    let baseline = stored.as_ref().map(credential_fingerprint);
    match reconcile_with_stored_account(&account, stored, now_ms()) {
        StoredReconcile::SkipEncrypted(s) => {
            drop(lock);
            credential_owner::finish_inflight_attempt(&s, &attempt_id);
            return skip_encrypted_credential(s);
        }
        StoredReconcile::Adopt(mut s) => {
            drop(lock);
            credential_owner::finish_inflight_attempt(&s, &attempt_id);
            let recovered_token = s.get("access_token").and_then(Value::as_str);
            if cfg!(windows) && recovered_token != previous_access_token.as_deref() {
                let _ = crate::modules::codebuddy_cli::sync_windows_env_for_account(
                    &s,
                    previous_access_token.as_deref(),
                );
            }
            s[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_ADOPTED);
            credential_events::record_for_account(&s, ACTION_ADOPTED, REASON_OK);
            return s;
        }
        StoredReconcile::AdoptMarked(mut s) => {
            drop(lock);
            credential_owner::finish_inflight_attempt(&s, &attempt_id);
            s[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_REFRESHED);
            return s;
        }
        StoredReconcile::Proceed(merged) => {
            account = merged;
            previous_access_token = account
                .get("access_token")
                .and_then(|value| value.as_str())
                .map(str::to_string);
            rt = account
                .get("refresh_token")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_default();
        }
    }

    // ③ 锁内重读 live 认证文件，先判定「这是不是当前登录的账号」。
    //
    // 必须在锁内、且必须在构造请求之前：`credentials.lock` 是「谁在改本机凭据」的唯一
    // 互斥，锁外读到的新鲜度可能在这之后被一次切号改掉；而一旦发出刷新请求，服务端就会
    // 轮换 refresh token——那条路不能回头。
    match decide_live_action(&account, crate::modules::account::variant_of(&account)) {
        LiveAction::Adopt(credentials) => {
            apply_live_credentials(&mut account, &credentials);
            // 这里**故意不调用** [`forget_pending_credentials`]（5 条落盘路径中不删缓存的两处
            // 之一，另一处是「缺 refresh token 按吊销处理」）。为什么不删：紧跟着的
            // `upsert_account` 是 `let _ =`，写盘失败会被吞掉；此时盘上还是旧一代，进程内那条
            // pending 凭据是新凭据的**唯一副本**。删了它，下一次调用就只能拿盘上那条已被服务端
            // 轮换掉的 refresh_token 去刷 —— 精确复现 issue #202。
            //
            // 什么时候会被清（三条路，都有人主动收尾，不需要在这里兜底）：
            // ① 下一次成功落盘：`WriteBack::Persisted`、或 `code == -1` 对账后
            //    `persist_account_bounded` 成功；
            // ② 发现盘上已是另一代：`WriteBack::Stale`，或 `overlay_pending_credentials` 判定失效；
            // ③ 账号被删除：`account::delete_account` → [`discard_pending_credentials`]。
            let _ = upsert_account(&account);
            // 与刷新成功路径对齐：账号库落盘后把新 access 同步给 CLI settings。
            //
            // 改造前当前账号一定会走真刷新，末尾（见函数尾部）会把新 access token 写进
            // CLI settings env；adopt 提前 return 之后那段不再执行，若不同步，CLI 会一直
            // 停在旧 access token 上，直到下一次切号或真刷新。
            //
            // 位置必须在 `drop(lock)` 之后：持 `credentials.lock` 期间不得再取 CLI 侧的
            // 锁（`ensure_no_process_env_override` / settings 读改写会取另一把），
            // 否则与切号写回形成锁序反转。诊断字段仍在同步之后写，`account` 不能提前 move。
            drop(lock);
            credential_owner::finish_inflight_attempt(&account, &attempt_id);
            if cfg!(windows) {
                let _ = crate::modules::codebuddy_cli::sync_windows_env_for_account(
                    &account,
                    previous_access_token.as_deref(),
                );
            }
            // 诊断字段在落盘之后插入：它只属于本次调用，永远不进账号库。
            account[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_ADOPTED);
            eprintln!("[refresh] 采用官方客户端的新凭据：未发刷新请求、未写认证文件");
            credential_events::record_for_account(&account, ACTION_ADOPTED, REASON_OK);
            return account;
        }
        LiveAction::SkipUnreadable => {
            // 不 `upsert_account`、不写 `needs_relogin`、不发请求：文件正在被写时，
            // 任何持久化结论都可能是错的；本次凭据仍可用，等下一次保活再看。
            drop(lock);
            credential_owner::finish_inflight_attempt(&account, &attempt_id);
            account[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_SKIPPED_LIVE_UNREADABLE);
            eprintln!("[refresh] 跳过刷新：认证文件存在但无法解析（可能正在被客户端写入）");
            return account;
        }
        LiveAction::KeepPlaintext => {
            // R6-01：live 是信封、库内明文仍有效 → 明文比信封值钱（信封还要客户端 keyblob
            // 才能解）。不 `upsert_account`（否则会把 adopt 的旧行为又带回来）、不写
            // `needs_relogin`、不发请求；只留一个内存诊断值供保活与诊断包区分。
            //
            // P0：但「live 更新」本身就是客户端已经轮换 refresh token 的证据。此时若
            // owner 仍是 shift，闸门按旧指纹判「代次一致」放行，下一次续期就发一条死 RT
            // （12153 → revoked 粘性）。因此这里把所有权改判给客户端 —— 改判要写 owner
            // 文件，必须在 `drop(lock)` 之后做（持 credentials.lock 期间不得再取其它锁）。
            let rotated =
                live_rotated_since(&account, crate::modules::account::variant_of(&account));
            drop(lock);
            credential_owner::finish_inflight_attempt(&account, &attempt_id);
            if rotated {
                if let Err(reason) = credential_owner::note_live_rotated(&account) {
                    eprintln!("[refresh] live 已轮换但所有权改判失败：{reason}");
                }
            }
            account[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_KEPT_PLAINTEXT);
            eprintln!("[refresh] 保留账号库明文：官方客户端已换用加密信封凭据");
            credential_events::record_for_account(&account, ACTION_KEPT_PLAINTEXT, REASON_OK);
            return account;
        }
        LiveAction::SkipEncrypted => {
            // R6-01：live 是信封且不该刷新（来源非 oauth / 库内已是信封）。
            // 与 KeepPlaintext 同一处置：不发请求、不改库、不写标记。
            // 同上：live 更新时把所有权改判给客户端，避免后续续期拿死票去撞。
            let rotated =
                live_rotated_since(&account, crate::modules::account::variant_of(&account));
            drop(lock);
            credential_owner::finish_inflight_attempt(&account, &attempt_id);
            if rotated {
                if let Err(reason) = credential_owner::note_live_rotated(&account) {
                    eprintln!("[refresh] live 已轮换但所有权改判失败：{reason}");
                }
            }
            account[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_SKIPPED_ENCRYPTED);
            eprintln!("[refresh] 跳过刷新：凭据为客户端加密信封态（不改库、不发请求）");
            credential_events::record_for_account(&account, ACTION_SKIPPED_ENCRYPTED, REASON_OK);
            return account;
        }
        LiveAction::RefreshAsBefore => {}
    }

    // ④ 持锁后、构造请求前的**只读**复判：持 credentials.lock 期间不得再取任何其它锁
    // （AGENTS.md 第 4 节 / auth_file/sync.rs 文件头），因此这里只做无锁原子读
    // （owner / inflight 文件整份替换，读一致），不写迁移证据。
    if let RtGateDecision::Block(block) =
        credential_owner::check_rt_request_readonly(&account, Some(&attempt_id))
    {
        drop(lock);
        credential_owner::finish_inflight_attempt(&account, &attempt_id);
        // 事件证据在锁外补写（重新读当前状态，保证 gate-events 有这一条 blocked）。
        let _ = credential_owner::gate_rt_request(&account, trigger, Some(&attempt_id));
        return gate_blocked(account, block);
    }

    let headers = refresh_headers(&account, &rt);
    audit.previous_rt_jti = refresh_audit::jti_prefix(&rt);
    // 刷新必须走账号自身档位的域名：把国际版 token 打到国内网关等于登录失效。
    let url = refresh_url(&account);
    // 单测据这个计数器断言「adopt 时 0 次刷新请求」（生产不编译）。
    #[cfg(test)]
    REFRESH_HTTP_CALLS.fetch_add(1, Ordering::SeqCst);
    let response = crate::modules::config::http_request_with_status_classified(
        &url,
        "POST",
        Some(json!({})),
        Some(&headers),
    )
    .await;
    let resp = response.body;
    audit.http_status = response.status;
    audit.outcome = Some(RefreshAuditOutcome::Temporary);

    // ③' 传输分类（契约第 3 节 / F20）：
    // - NotSent：连接失败 / 请求未构造 => **确认没发出**，沿用 temporary 失败通道，可安全重试；
    // - Unknown：超时 / 响应体丢失 => 服务端可能已消费 refresh token。先做纯本地对账
    //   （已有新一代证据就按成功处理）；否则 owner=response_unknown、**保留 inflight**，
    //   同进程下一次只重试持久化、进程重启后闸门直接阻断，绝不在旧代上重试 HTTP。
    match response.transport {
        crate::modules::config::HttpTransportState::NotSent => {
            // 确认未发出：下面按既有 temporary 失败处理（不写 needs_relogin）。
        }
        crate::modules::config::HttpTransportState::Unknown => {
            if let Some((mut reconciled, needs_persist)) =
                reconcile_transport_unknown(&account, baseline.as_ref())
            {
                let persisted = if needs_persist {
                    persist_account_bounded(&reconciled).await.is_ok()
                } else {
                    true
                };
                if persisted {
                    if let Some(key) = account_id.as_deref() {
                        forget_pending_credentials(key);
                    }
                    drop(lock);
                    if credential_owner::commit_refresh_success(&reconciled, generation).is_ok() {
                        credential_owner::finish_inflight_attempt(&reconciled, &attempt_id);
                    }
                    reconciled[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_ADOPTED);
                    credential_events::record_for_account(&reconciled, ACTION_ADOPTED, REASON_OK);
                    eprintln!(
                        "[refresh] 传输结果未知，但本地已出现新一代凭据：按已对账处理（不标失败）"
                    );
                    return reconciled;
                }
                // 对账到了新凭据却写不进去：保留在内存里继续走正常收尾（不标失败、不标吊销）。
                eprintln!("[refresh] 传输结果未知且对账到的凭据没能落盘：按暂时失败处理");
                account = reconciled;
            }
            // 本地无法证明新一代：持久化 response_unknown 证据；**不清 inflight**。
            account[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_RESPONSE_UNKNOWN);
            account["refresh_failed_at"] = json!(now_ms());
            account["refresh_failed_reason"] =
                json!("上一次续期请求结果未知（超时或响应丢失），已停止该账号的自动续期；请重新登录（OAuth）恢复。");
            drop(lock);
            let _ =
                credential_owner::record_refresh_response_unknown(&account, "transport_unknown");
            return account;
        }
        crate::modules::config::HttpTransportState::Completed => {}
    }

    let recovered = apply_refresh_response(&mut account, &resp);
    let revoked = !recovered && classify_refresh_failure(&resp).marks_relogin();
    if revoked && matches!(rejection_status(audit.http_status, &resp), Some(401 | 403)) {
        audit.probe_session_status = true;
    }
    if recovered {
        audit.outcome = Some(RefreshAuditOutcome::Refreshed);
        audit.new_rt_jti = account
            .get("refresh_token")
            .and_then(Value::as_str)
            .and_then(refresh_audit::jti_prefix);
    } else if revoked {
        audit.outcome = Some(RefreshAuditOutcome::Revoked);
    }
    // 成功时先把新凭据放进进程内缓存，再落盘：落盘失败的下一次调用必须拿到这一代，
    // 不能交出已被服务端消耗的旧 RT（issue #202 第 1 条 ①）。
    if recovered {
        if let Some(key) = account_id.as_deref() {
            remember_pending_credentials(key, &rt, &account);
        }
    }
    // 写回（含代次核对与有界重试）：**落盘成功才算成功**（issue #202 第 1 条 ②）。
    let write_back =
        persist_refresh_result(account_id.as_deref(), baseline.as_ref(), &account).await;
    let persisted = match write_back {
        WriteBack::Persisted => {
            if let Some(key) = account_id.as_deref() {
                forget_pending_credentials(key);
            }
            true
        }
        WriteBack::Stale => {
            // 盘上已换成新一代凭据（用户用官方 OAuth 重登了同一 UID）：保留现状，
            // 手里的旧快照一个字段都不写，并按「已采用盘上新凭据」返回。
            if let Some(key) = account_id.as_deref() {
                forget_pending_credentials(key);
            }
            drop(lock);
            let mut adopted = account_id
                .as_deref()
                .and_then(crate::modules::account::find_account)
                .unwrap_or(account);
            credential_owner::finish_inflight_attempt(&adopted, &attempt_id);
            adopted[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_ADOPTED);
            credential_events::record_for_account(&adopted, ACTION_ADOPTED, REASON_OK);
            return adopted;
        }
        WriteBack::Failed(error) => {
            if recovered {
                audit.outcome = Some(RefreshAuditOutcome::PersistFailed);
                // 服务端已经轮换、本地没写成功：不能报成功，也不能写 `needs_relogin`
                // （那不是用户的问题）。用既有「暂时失败」通道给出可操作文案：
                // 保活/积分页据此显示「稍后重试」，成功计数不加一。
                account["refresh_failed_at"] = json!(now_ms());
                account["refresh_failed_reason"] = json!(persist_failure_message(&error));
                account[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_PERSIST_FAILED);
                eprintln!(
                    "[refresh] 续期成功但账号库写入失败（已重试 {PERSIST_ATTEMPTS} 次）：{error}"
                );
            }
            false
        }
    };
    // 「是否需要用户处置」由分级函数直接给出，不看标记是否存在：账号可能本来就带着上一次
    // 的标记，用「有没有标记」判断会把一次断网记成 `refresh_failed`。
    // 诊断字段同样在落盘之后插入（生产路径的取值见 `REFRESH_OUTCOME_REFRESHED`）。
    // 落盘失败的那条分支已经写了 `refreshed_persist_failed`，不能覆盖掉。
    if persisted || !recovered {
        account[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_REFRESHED);
    }
    // ④ 账号库已经落盘，临界区到此结束；后面的 owner 迁移 / inflight 清理 / CLI 同步
    // 都必须在 drop(credentials.lock) 之后做（持锁期间不得再取 owner 文件锁）。
    drop(lock);
    // 结果已处置时的 owner 迁移与 inflight 清理（CONTRACT-V2-FROZEN 第 1.3 / 3 节）：
    // - 成功且已落盘 => 清 inflight + shift 代次 +1（fingerprint=新 RT）；
    // - 成功但写回失败 => owner=response_unknown 且**保留 inflight**（重启后闸门阻断）；
    // - 吊销 => 清 inflight + owner=revoked（粘性，只有 OAuth 清除）；
    // - 暂时失败 / 确认未发出 => 清 inflight，owner 不变（沿既有 temporary 通道）。
    if recovered && persisted {
        // 先写 owner 状态、成功后才删 marker（审计 P1-1）：反序崩溃会留下
        // 「盘上新代 vs owner 旧指纹」=> 永久 GenerationMismatch，账号再也刷不了。
        match credential_owner::commit_refresh_success(&account, generation) {
            Ok(_) => credential_owner::finish_inflight_attempt(&account, &attempt_id),
            Err(error) => {
                eprintln!(
                    "[refresh] owner 代次写入失败，保留 inflight 以便重启后 fail closed：{error}"
                );
            }
        }
    } else if recovered {
        let _ = credential_owner::record_refresh_response_unknown(&account, "persist_failed");
    } else if revoked {
        // 先写 revoked 再删 marker：反序崩溃会让「已吊销」的账号在 marker 消失后再发一次。
        match credential_owner::record_refresh_revoked(&account) {
            Ok(()) => credential_owner::finish_inflight_attempt(&account, &attempt_id),
            Err(error) => {
                eprintln!("[refresh] revoked owner 状态写入失败，保留 inflight：{error}");
            }
        }
    } else {
        credential_owner::finish_inflight_attempt(&account, &attempt_id);
    }
    // 凭据事件（R6-01/R6-03 契约）在锁外记：临界区只该覆盖「写凭据」，
    // 不要把另一个文件的读改写也塞进 `credentials.lock`。
    // - 成功 → `refreshed/ok`，**但只在新凭据确实落盘时记**（issue #202：没落盘不算成功，
    //   否则诊断计数会把「本地没写成功」显示成一切正常）；
    // - **只**给「需要用户处置」的失败记 `refresh_failed/invalid_grant`（吊销）；
    //   断网 / 5xx / 429 这类**暂时**失败**刻意不记**：保活每天都会跑，暂时失败会把
    //   200 条环形窗口刷满，反而把真正的吊销挤出去（诊断包另有 `[刷新与保活]` 计数）；
    // - 续期成功但没落盘 → `persist_failed/account_write_failed`（issue #202）：既不能算
    //   成功，也不是账号失效，必须单独一档，否则这条故障在诊断包里完全不可见。
    if recovered && persisted {
        credential_events::record_for_account(&account, ACTION_REFRESHED, REASON_OK);
    } else if revoked {
        credential_events::record_for_account(
            &account,
            ACTION_REFRESH_FAILED,
            REASON_INVALID_GRANT,
        );
    } else if recovered {
        credential_events::record_for_account(
            &account,
            credential_events::ACTION_PERSIST_FAILED,
            credential_events::REASON_ACCOUNT_WRITE_FAILED,
        );
    }
    // Windows 不执行 apiKeyHelper；当前 CLI 账号刷新后同步 settings env。
    // 同步失败不阻断 WorkBuddy 保活；状态接口会根据 settings 与账号库是否
    // 一致显示“待同步”，避免把认证配置错误混入账号数据。
    // 只在续期**成功且已落盘**时同步：暂时失败时 token 没变，同步是纯噪声。
    if recovered && persisted && cfg!(windows) {
        let _ = crate::modules::codebuddy_cli::sync_windows_env_for_account(
            &account,
            previous_access_token.as_deref(),
        );
    }
    account
}

/// 抢不到凭据写入锁时的返回：**不落盘、不写 `needs_relogin`**，只放内存诊断标记。
///
/// 刻意不调用 `upsert_account`：抢不到锁说明另有写入正在进行，任何读改写都可能拿旧快照
/// 覆盖它的结果 —— 正是 issue #202 的原始故障。
fn refresh_skipped_by_credential_lock(mut account: Value, reason: String) -> Value {
    eprintln!("[refresh] 跳过刷新：{reason}");
    account[REFRESH_SKIPPED_FIELD] = json!(REFRESH_SKIPPED_LOCK_BUSY);
    // 与「暂时失败」同形：宿主据此提示「稍后重试」，且不写任何持久化字段。
    account["refresh_failed_at"] = json!(now_ms());
    account["refresh_failed_reason"] = json!(reason);
    // 诊断取值：保活据此报 `skipped`（而不是 `temporary_failed`——账号本身没失败）。
    account[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_SKIPPED_CREDENTIAL_LOCK);
    account
}

/// 把一次刷新响应**应用到账号对象**上（纯逻辑，不做 IO，便于单测）。
///
/// 这是分级与标记的唯一落点，三条路径：
/// - 成功（`code` 为 0/200 且带 `accessToken`）→ 更新凭据 + 清除标记，返回 `true`；
/// - 失败 → [`classify_refresh_failure`] 分级：`Revoked` 写标记，其余只写诊断字段，
///   返回 `false`；
/// - `code` 是成功码但缺 `accessToken` → 无法确认凭据状态，按暂时失败处理（不写标记），
///   返回 `false`。
///
/// 返回值是本函数唯一表示「续期成功」的信号，调用方用它决定是否同步 CLI 配置。
fn apply_refresh_response(account: &mut Value, resp: &Value) -> bool {
    let code = response_code(resp).unwrap_or(-1);
    if code != 0 && code != 200 {
        let failure = classify_refresh_failure(resp);
        let reason = refresh_failure_reason(failure, resp);
        if failure.marks_relogin() {
            mark_relogin_required(account, reason);
        } else {
            // 断网 / 代理 / 5xx / 429 等：原标记保持原样，只记诊断字段。
            mark_temporary_failure(account, reason);
        }
        return false;
    }

    let data = resp.get("data").cloned().unwrap_or_else(|| json!({}));
    let new_at = data
        .get("accessToken")
        .and_then(|v| v.as_str())
        .or_else(|| data.get("access_token").and_then(|v| v.as_str()))
        .map(|s| s.to_string());
    let Some(new_at) = new_at else {
        // 响应缺字段：无法确认凭据状态（可能是网关裁剪/错误页），按暂时失败处理，
        // 绝不给账号标「需重新登录」。
        mark_temporary_failure(
            account,
            format!("刷新响应缺少 accessToken（{TEMPORARY_HINT}）"),
        );
        return false;
    };

    account["access_token"] = json!(new_at);
    if let Some(new_rt) = data
        .get("refreshToken")
        .and_then(|v| v.as_str())
        .or_else(|| data.get("refresh_token").and_then(|v| v.as_str()))
    {
        account["refresh_token"] = json!(new_rt);
    }
    // 官方接口只返回相对 expiresIn（秒），需换算为绝对时间戳。
    // 优先级：本次响应的绝对 `expiresAt` → 本次响应的相对 `expiresIn` → 保留库内旧值。
    // `norm_ts` 已把 0 / 负数 / 非法值视为「没给」，因此 `expiresAt: 0` 会正确地
    // 落到 `expiresIn` 上（issue #202 第 3 条）。
    let new_exp = norm_ts(data.get("expiresAt").or_else(|| data.get("expires_at")))
        .or_else(|| positive_seconds(data.get("expiresIn")).map(|secs| now_ms() + secs * 1000));
    if let Some(v) = new_exp {
        account["expiresAt"] = json!(v);
    }
    // refresh token 的有效期：**本次轮换响应**给的才有效，旧值只是兜底（issue #202 第 3 条）。
    //
    // 旧实现的优先级是倒的：先取绝对 `refreshExpiresAt`、取不到就立刻退到 `auth_raw`
    // 里的旧值，最后才看本次的 `refreshExpiresIn`——于是「响应只给相对有效期」时，
    // 一个过时的旧绝对时间会把本次有效值顶掉。正确顺序：
    //   1. 响应绝对 `refreshExpiresAt`（秒/毫秒都认）；
    //   2. 响应相对 `refreshExpiresIn`（秒）；
    //   3. 旧值（`auth_raw.refreshExpiresAt` → 账号库现有 `refreshExpiresAt`）。
    let response_rt_exp = norm_ts(
        data.get("refreshExpiresAt")
            .or_else(|| data.get("refresh_expires_at")),
    )
    .or_else(|| positive_seconds(data.get("refreshExpiresIn")).map(|secs| now_ms() + secs * 1000));
    let fallback_rt_exp = norm_ts(
        account
            .get("auth_raw")
            .and_then(|a| a.get("refreshExpiresAt")),
    )
    .or_else(|| norm_ts(account.get("refreshExpiresAt")));
    let new_rt_exp = response_rt_exp.or(fallback_rt_exp);
    if let Some(v) = new_rt_exp {
        account["refreshExpiresAt"] = json!(v);
    }
    account["refreshedAt"] = json!(now_ms());
    // 唯一清除点：续期成功才清「需重新登录」及全部刷新诊断字段。
    clear_relogin_marker(account);
    true
}

/// 惰性刷新：expiresAt 缺失或剩余 < lazy_refresh_hours 则刷新。返回最新账号。
///
/// R5-08：带「需重新登录」标记的账号在这里顺带触发一次侧路复核。选这里作为
/// 触发点的原因：积分查询（`credits::http::authenticated_post`）、签到轮次、
/// 旅行轮次都要先过这道闸，覆盖面比逐个在成功分支加钩子更广，而且不需要改动
/// 那些模块。复核是 `spawn` 出去的，本次请求的时延与返回值都不受影响。
///
/// **判定顺序很重要**：先算出「本次会不会内联刷新」。会内联刷新时**不再** spawn
/// 复核——那次内联刷新本身就是一次复核（成功清标记 / 吊销写标记），再 spawn 一次
/// 就等于对同一账号并发打两次 `/auth/token/refresh`；官方刷新带 refresh token
/// 轮换，并发刷新会互相把对方的 refresh token 作废，反而制造「需重新登录」。
pub async fn ensure_fresh_token(account: Value, cfg: &Value) -> Value {
    ensure_fresh_token_with_trigger(account, cfg, RefreshTrigger::Manual).await
}

pub async fn ensure_fresh_token_with_trigger(
    mut account: Value,
    cfg: &Value,
    trigger: RefreshTrigger,
) -> Value {
    // R6-06 契约：解密出的临时副本（`__at_rest`）**绝不刷新**。
    // 它的 refresh token 是客户端手里那份的副本，用它刷新会把客户端的令牌轮换掉、
    // 让用户掉登录。必须在函数入口第一步返回：后面的 `stale` 判定与旁路复核都不能跑。
    if is_at_rest_temp(&account) {
        account[REFRESH_OUTCOME_FIELD] = json!(REFRESH_OUTCOME_SKIPPED_AT_REST);
        return account;
    }
    // 上一次续期成功但落盘失败时留在进程内的新凭据（issue #202）：必须在**过期判定之前**
    // 换上。否则 stale 判定读到的是盘上那份旧 expiresAt，可能判成「还新鲜」直接把旧 RT
    // 交回调用方——而那个 RT 已被服务端消耗。
    overlay_pending_credentials(&mut account);
    let now = now_ms();
    if let Some(stored) = account_identity(&account)
        .as_deref()
        .and_then(crate::modules::account::find_account)
    {
        account = match reconcile_with_stored_account(&account, Some(stored), now) {
            StoredReconcile::Adopt(s)
            | StoredReconcile::AdoptMarked(s)
            | StoredReconcile::SkipEncrypted(s)
            | StoredReconcile::Proceed(s) => s,
        };
    }
    let lazy_h = cfg
        .get("lazy_refresh_hours")
        .and_then(|v| v.as_i64())
        .unwrap_or(24);
    let exp = account.get("expiresAt").and_then(|v| v.as_i64());
    let now = now_ms();
    let stale = match exp {
        Some(e) => now >= e || e - now < lazy_h * 3600 * 1000,
        None => true,
    };
    let has_rt = !account
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .is_empty();
    // Q24：已确认吊销的账号**不再参与**任何自动路径。这里把两条闸门都写实：
    // `should_verify_relogin` 目前对确认吊销恒为 false，但那是复核闸门的内部实现，
    // 将来改退避策略时很容易让它重新变 true —— 那时这里就是唯一还能兜住的地方。
    let confirmed_revoked = has_confirmed_revocation(&account);
    let in_relogin_cooldown = has_relogin_marker(&account) && !should_verify_relogin(&account, now);
    let will_refresh = stale && has_rt && !in_relogin_cooldown && !confirmed_revoked;
    // 只有「本次不会内联刷新」「确实有 refresh token 可试」且不在冷却窗口内时才旁路复核：
    // 没有 refresh token 的账号刷新必然失败，spawn 出去也只是白读一次账号库。
    if !confirmed_revoked
        && !in_relogin_cooldown
        && should_spawn_verify(stale, has_rt, has_relogin_marker(&account))
    {
        if let Some(account_id) = account_identity(&account) {
            spawn_verify_relogin(account_id);
        }
    }
    if will_refresh {
        account = refresh_account_token_with_trigger(account, trigger).await;
    }
    account
}

/// 401 未授权后是否允许再打一次刷新接口做重试（纯只读守卫，供调用方共享）。
///
/// 覆盖四类「不应继续用 refresh token 重试」的场景：
/// - `__at_rest` 临时副本 / 加密信封 / 缺少 `refresh_token`；
/// - 调用方手里的记录或盘上最新记录已成加密信封；
/// - 调用方手里的记录或盘上最新记录带 `needs_relogin` 且仍在退避冷却窗口内；
/// - **该账号的网关拒绝断路器已上锁**（6 小时内不再因 401 刷新，见
///   [`note_gateway_rejection`]）。
pub(crate) fn should_retry_refresh_on_unauthorized(account: &Value) -> bool {
    if is_at_rest_temp(account) || has_envelope_credential(account) {
        return false;
    }
    if account
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .is_empty()
    {
        return false;
    }
    // 断路器只判断「刷新成功、重试仍被拒」这一种形态，与凭据是否过期无关，
    // 因此必须独立于下面的 `needs_relogin` 冷却检查。
    if gateway_rejection_active(account) {
        return false;
    }
    let now = now_ms();
    let blocked_by_marker_cooldown = |record: &Value| {
        has_envelope_credential(record)
            // Q24：确认吊销 = 永久不再重试（复核闸门将来若放宽，这里仍然拦得住）。
            || has_confirmed_revocation(record)
            || (has_relogin_marker(record) && !should_verify_relogin(record, now))
    };
    if blocked_by_marker_cooldown(account) {
        return false;
    }
    if let Some(stored) = account_identity(account)
        .as_deref()
        .and_then(crate::modules::account::find_account)
    {
        if blocked_by_marker_cooldown(&stored) {
            return false;
        }
    }
    true
}

/// `ensure_fresh_token` 是否应当旁路复核（纯函数，便于单测固定「内联刷新时不 spawn」）。
///
/// - `stale`：本次会不会内联刷新（token 过期 / 临期 / 缺 expiresAt）；
/// - `has_rt`：有 refresh token 可试；
/// - `marked`：带「需重新登录」标记。
///
/// 三条同时成立才复核：会内联刷新的账号由那次刷新自己完成复核，重复 spawn 会让
/// 同一账号并发打两次刷新接口，而 refresh token 轮换会因此互相作废。
fn should_spawn_verify(stale: bool, has_rt: bool, marked: bool) -> bool {
    !stale && has_rt && marked
}

#[cfg(test)]
mod tests {
    use super::keepalive::{policy::*, run_keepalive_cycle_at, KEEPALIVE_LOCK_FILE};
    use super::*;
    // -----------------------------------------------------------------------
    // 迁移期测试 seed（契约 §3：owner 文件缺失 => 全部 unknown 零 RT）
    // -----------------------------------------------------------------------
    //
    // 既有刷新/保活用例关心的是刷新内部逻辑，不是「首次升级迁移期」本身。契约要求
    // owner 缺失时阻断所有 RT，因此这些用例必须先 seed owner=shift（**真实写 owner
    // 文件 + 真实 RT 指纹**，闸门仍然逐条判定，没有放宽）。需要测试「owner 缺失 /
    // 非 shift」行为的用例请直接调用 `super::` 下的真入口。
    fn seed_gate_owner(account: &Value) {
        if is_at_rest_temp(account) {
            return;
        }
        // 调用方快照可能缺 refresh_token（要靠账号库补齐）：seed 也用同一份 probe。
        credential_owner::seed_owner_shift_for_test(&gate_probe_account(account));
    }

    async fn refresh_account_token(account: Value) -> Value {
        seed_gate_owner(&account);
        super::refresh_account_token(account).await
    }

    async fn refresh_account_token_with_trigger(account: Value, trigger: RefreshTrigger) -> Value {
        seed_gate_owner(&account);
        super::refresh_account_token_with_trigger(account, trigger).await
    }

    async fn ensure_fresh_token(account: Value, cfg: &Value) -> Value {
        seed_gate_owner(&account);
        super::ensure_fresh_token(account, cfg).await
    }

    async fn ensure_fresh_token_with_trigger(
        account: Value,
        cfg: &Value,
        trigger: RefreshTrigger,
    ) -> Value {
        seed_gate_owner(&account);
        super::ensure_fresh_token_with_trigger(account, cfg, trigger).await
    }

    async fn refresh_after_unauthorized(account: Value, trigger: RefreshTrigger) -> Option<Value> {
        seed_gate_owner(&account);
        super::refresh_after_unauthorized(account, trigger).await
    }

    use crate::modules::config::load_checkin_config;
    use crate::modules::session_link::try_lock_file;
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::sync::Barrier;

    /// 「标记字段已被清掉」：键缺失 **或** 值为 `null`。
    ///
    /// Q24 起清标记写的是显式 `null` 而不是删键（见 `account::clear_relogin_state`：
    /// 删掉的键会被 `inherit_local_fields` 从盘上的旧记录里补回来）。`null` 与缺键在全部
    /// 读侧等价（[`has_relogin_marker`] 只看 `true`），所以断言也按「等价」写，
    /// 不再逐个 `.is_none()`——那种写法把实现细节（删键 vs 写空值）当成了契约。
    ///
    /// 落盘后的记录里不应再有 `null`（`inherit_local_fields` 收尾会摘掉），
    /// 因此同一个断言对「内存里刚清过」与「从账号库读回来」两种形态都成立。
    fn marker_gone(account: &Value, key: &str) -> bool {
        account.get(key).is_none_or(Value::is_null)
    }

    /// 六个标记字段全部消失（清标记的唯一判据，供多条用例复用）。
    fn assert_relogin_marker_gone(account: &Value, context: &str) {
        for key in RELOGIN_FIELDS {
            assert!(
                marker_gone(account, key),
                "{context}：`{key}` 仍带值 —— {account}"
            );
        }
        assert!(
            !has_relogin_marker(account),
            "{context}：仍判定为需重新登录"
        );
    }

    // -----------------------------------------------------------------------
    // 分级（R5-08 A）
    // -----------------------------------------------------------------------

    /// 12153 / invalid_grant / 401 吊销语义 → Revoked（只有这一类能写标记）。
    #[test]
    fn classify_revoked_failures() {
        let cases = [
            json!({"code": 12153, "message": "invalid_grant: Invalid refresh token"}),
            json!({"code": 12153, "message": "Session doesn't have required client"}),
            json!({"code": 400, "message": "invalid_grant"}),
            json!({"code": 400, "message": "Invalid refresh token"}),
            json!({"code": 400, "message": "refresh token expired"}),
            json!({"code": 401, "message": "refresh token has been revoked"}),
            json!({"code": 403, "message": "refresh_token 已过期"}),
            // 字符串 code 也不能漏（网关偶发把 code 写成字符串）。
            json!({"code": "12153", "message": "invalid_grant"}),
        ];
        for resp in cases {
            assert_eq!(
                classify_refresh_failure(&resp),
                RefreshFailure::Revoked,
                "应当判为吊销：{resp}"
            );
        }
    }

    /// 断网 / 5xx / 429 / 超时 / HTML 错误页 → Temporary（绝不写标记）。
    #[test]
    fn classify_temporary_failures() {
        let cases = [
            // `http_request` 的传输错误约定。
            json!({"code": -1, "message": "error sending request for url (...) <- connection closed before message completed"}),
            json!({"code": -1, "message": "operation timed out"}),
            // 网关/服务端故障。
            json!({"code": 500, "message": "Internal Server Error"}),
            json!({"code": 502, "message": "Bad Gateway"}),
            json!({"code": 503}),
            json!({"code": 429, "message": "Too Many Requests"}),
            // 2xx 但响应体不是 JSON（`http_request` 返回 Null）。
            Value::Null,
            // 网关整页 HTML（401/502 都会这样）——必须优先按 HTML 判掉。
            json!({"code": 401, "message": "服务端返回 HTML 错误页：502 Bad Gateway"}),
            json!({"code": 502, "message": "<html><head><title>502</title></head></html>"}),
            // 缺 code 但文案是传输层错误。
            json!({"message": "dns error: failed to lookup address information"}),
        ];
        for resp in cases {
            assert_eq!(
                classify_refresh_failure(&resp),
                RefreshFailure::Temporary,
                "应当判为暂时失败：{resp}"
            );
        }
    }

    /// 其它业务码（无法判断）→ Unknown：保守按暂时失败处理，不写标记。
    #[test]
    fn classify_unknown_business_codes() {
        let resp = json!({"code": 10085, "message": "客户端指纹校验未通过"});
        let failure = classify_refresh_failure(&resp);
        assert_eq!(failure, RefreshFailure::Unknown);
        assert!(!failure.marks_relogin(), "Unknown 不得写 needs_relogin");
    }

    /// 只有 Revoked 允许写标记。
    #[test]
    fn only_revoked_marks_relogin() {
        assert!(RefreshFailure::Revoked.marks_relogin());
        assert!(!RefreshFailure::Temporary.marks_relogin());
        assert!(!RefreshFailure::Unknown.marks_relogin());
        assert_eq!(RefreshFailure::Temporary.label(), "temporary");
    }

    /// 原因文案必须能看出「续期被拒」与「稍后自动重试」的差别。
    #[test]
    fn reason_text_distinguishes_revoked_and_temporary() {
        let revoked = json!({"code": 12153, "message": "invalid_grant"});
        let text = refresh_failure_reason(classify_refresh_failure(&revoked), &revoked);
        assert!(text.contains("续期被拒"), "{text}");
        assert!(text.contains("12153"), "{text}");

        let offline = json!({"code": -1, "message": "connection refused"});
        let text = refresh_failure_reason(classify_refresh_failure(&offline), &offline);
        assert!(text.contains("暂时失败"), "{text}");
        assert!(text.contains("自动重试"), "{text}");
        assert!(!text.contains("重新登录"), "{text}");
    }

    // -----------------------------------------------------------------------
    // 标记读写：断网不标 / 401 标 / 成功清
    // -----------------------------------------------------------------------

    /// 断网（连接错误）不得写「需重新登录」，只写诊断字段。
    #[test]
    fn offline_failure_does_not_mark_relogin() {
        let mut account = json!({"id": "acc-offline", "access_token": "at", "refresh_token": "rt"});
        let resp = json!({"code": -1, "message": "error sending request <- connection refused"});
        let failure = classify_refresh_failure(&resp);
        assert!(!failure.marks_relogin());
        mark_temporary_failure(&mut account, refresh_failure_reason(failure, &resp));

        assert!(!has_relogin_marker(&account), "断网不得写 needs_relogin");
        assert!(account.get("needs_relogin_reason").is_none());
        assert!(account.get("refresh_failed_at").is_some());
        assert_eq!(
            account.get("refresh_failed_reason").and_then(Value::as_str),
            Some(refresh_failure_reason(failure, &resp).as_str())
        );
    }

    /// 401 吊销语义要写标记，并带上「续期被拒」的原因与起始时间。
    #[test]
    fn revoked_failure_marks_relogin() {
        let mut account = json!({"id": "acc-revoked", "access_token": "at", "refresh_token": "rt"});
        let resp = json!({"code": 12153, "message": "invalid_grant: Invalid refresh token"});
        let failure = classify_refresh_failure(&resp);
        assert!(failure.marks_relogin());
        mark_relogin_required(&mut account, refresh_failure_reason(failure, &resp));

        assert!(has_relogin_marker(&account));
        let reason = account
            .get("needs_relogin_reason")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(reason.contains("续期被拒"), "{reason}");
        assert!(account.get("needs_relogin_since").is_some());
        assert_eq!(
            account
                .get("needs_relogin_fail_count")
                .and_then(Value::as_i64),
            Some(1)
        );
        // 刚失败这一次就是一次「复核」，冷却从这里起算。
        assert!(account.get("needs_relogin_checked_at").is_some());
    }

    /// 已有标记时遇到暂时失败：原标记与原因**保持原样**（不被临时错误覆盖）。
    #[test]
    fn temporary_failure_keeps_existing_marker() {
        let mut account = json!({
            "id": "acc-keep",
            "access_token": "at",
            "refresh_token": "rt",
            "needs_relogin": true,
            "needs_relogin_reason": "续期被拒（code=12153）：invalid_grant",
            "needs_relogin_since": 1_700_000_000_000i64,
        });
        let resp = json!({"code": 502, "message": "Bad Gateway"});
        mark_temporary_failure(
            &mut account,
            refresh_failure_reason(classify_refresh_failure(&resp), &resp),
        );

        assert!(has_relogin_marker(&account));
        assert_eq!(
            account.get("needs_relogin_reason").and_then(Value::as_str),
            Some("续期被拒（code=12153）：invalid_grant"),
            "暂时失败不得覆盖原标记原因"
        );
        assert_eq!(
            account.get("needs_relogin_since").and_then(Value::as_i64),
            Some(1_700_000_000_000i64)
        );
        assert!(account.get("refresh_failed_at").is_some());
    }

    /// 续期成功后标记与全部诊断字段一起清掉，不留旧 reason / 旧起始时间。
    #[test]
    fn success_clears_relogin_marker() {
        let mut account = json!({
            "id": "acc-recovered",
            "access_token": "at",
            "refresh_token": "rt",
            "needs_relogin": true,
            "needs_relogin_reason": "续期被拒（code=12153）：invalid_grant",
            "needs_relogin_since": 1_700_000_000_000i64,
            "needs_relogin_fail_count": 3,
            "needs_relogin_last_result": "failed",
            "refresh_failed_at": 1_700_000_100_000i64,
            "refresh_failed_reason": "续期暂时失败（code=-1）",
        });
        clear_relogin_marker(&mut account);

        assert!(!has_relogin_marker(&account));
        assert_relogin_marker_gone(&account, "续期成功后清标记");
        for key in TEMPORARY_FIELDS {
            assert!(account.get(key).is_none(), "{key} 应当被清除：{account}");
        }
        // 凭据字段不受影响。
        assert_eq!(
            account.get("access_token").and_then(Value::as_str),
            Some("at")
        );
    }

    // -----------------------------------------------------------------------
    // 生产分支：刷新响应落到账号对象上的真实路径（`apply_refresh_response`）
    // -----------------------------------------------------------------------

    /// 断网（连接错误）走真实分支：不写标记、不动凭据、只留诊断字段。
    #[test]
    fn refresh_response_connection_error_does_not_mark_relogin() {
        let mut account = json!({
            "id": "acc-offline-live",
            "access_token": "old-at",
            "refresh_token": "old-rt",
        });
        let resp = json!({
            "code": -1,
            "message": "error sending request for url (...) <- connection refused",
        });

        assert!(
            !apply_refresh_response(&mut account, &resp),
            "断网不算续期成功"
        );

        assert!(!has_relogin_marker(&account), "断网不得写 needs_relogin");
        assert!(
            account.get("needs_relogin_reason").is_none(),
            "断网不得写 needs_relogin_reason"
        );
        // 凭据必须原样保留：临时失败不该让账号不可用。
        assert_eq!(
            account.get("access_token").and_then(Value::as_str),
            Some("old-at")
        );
        assert_eq!(
            account.get("refresh_token").and_then(Value::as_str),
            Some("old-rt")
        );
        // 只留诊断字段。
        assert!(account
            .get("refresh_failed_at")
            .and_then(Value::as_i64)
            .is_some());
        let reason = account
            .get("refresh_failed_reason")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(reason.contains("暂时失败"), "{reason}");
        assert!(
            account.get("refreshedAt").is_none(),
            "失败不得写 refreshedAt"
        );
    }

    /// 401（鉴权拒绝）走真实分支：写标记 + 「续期被拒」原因。
    #[test]
    fn refresh_response_unauthorized_marks_relogin() {
        let mut account = json!({
            "id": "acc-401-live",
            "access_token": "old-at",
            "refresh_token": "old-rt",
        });
        let resp = json!({"code": 401, "message": "Unauthorized"});

        assert!(!apply_refresh_response(&mut account, &resp));

        assert!(has_relogin_marker(&account), "401 必须写 needs_relogin");
        let reason = account
            .get("needs_relogin_reason")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(reason.contains("续期被拒"), "{reason}");
        assert!(account.get("needs_relogin_since").is_some());
        // 冷却起点必须落下，否则复核会立刻重试。
        assert!(account.get("needs_relogin_checked_at").is_some());
        // 吊销时不保留「暂时失败」的诊断字段。
        assert!(account.get("refresh_failed_at").is_none());
    }

    /// 12153 吊销业务码走真实分支：同样写标记。
    #[test]
    fn refresh_response_revoked_code_marks_relogin() {
        let mut account = json!({"id": "acc-12153-live", "refresh_token": "old-rt"});
        let resp = json!({"code": 12153, "message": "invalid_grant: Invalid refresh token"});

        assert!(!apply_refresh_response(&mut account, &resp));
        assert!(has_relogin_marker(&account));
        assert_eq!(
            account
                .get("needs_relogin_fail_count")
                .and_then(Value::as_i64),
            Some(1)
        );
    }

    /// 成功响应走真实分支：换发凭据 + **清除**旧标记，一次全清。
    #[test]
    fn refresh_response_success_clears_stale_marker() {
        let mut account = json!({
            "id": "acc-recover-live",
            "access_token": "old-at",
            "refresh_token": "old-rt",
            "needs_relogin": true,
            "needs_relogin_reason": "续期被拒（code=12153）：invalid_grant",
            "needs_relogin_since": 1_700_000_000_000i64,
            "needs_relogin_fail_count": 3,
            "needs_relogin_checked_at": 1_700_000_600_000i64,
            "needs_relogin_last_result": "failed",
            "refresh_failed_at": 1_700_000_700_000i64,
            "refresh_failed_reason": "续期暂时失败（code=-1）",
        });
        let resp = json!({
            "code": 0,
            "data": {"accessToken": "new-at", "refreshToken": "new-rt", "expiresIn": 7200},
        });
        let before = now_ms();

        assert!(
            apply_refresh_response(&mut account, &resp),
            "成功应返回 true"
        );

        assert!(!has_relogin_marker(&account), "成功必须清除标记");
        assert_relogin_marker_gone(&account, "apply_refresh_response 成功后");
        for key in TEMPORARY_FIELDS {
            assert!(account.get(key).is_none(), "{key} 应当被清除：{account}");
        }
        assert_eq!(
            account.get("access_token").and_then(Value::as_str),
            Some("new-at")
        );
        assert_eq!(
            account.get("refresh_token").and_then(Value::as_str),
            Some("new-rt")
        );
        let expires_at = account
            .get("expiresAt")
            .and_then(Value::as_i64)
            .unwrap_or_default();
        assert!(
            expires_at >= before + 7_200_000,
            "expiresIn 应换算成绝对时间戳：{expires_at}"
        );
        assert!(account.get("refreshedAt").and_then(Value::as_i64).is_some());
    }

    /// 成功码但缺 accessToken（网关裁剪 / 错误页）：按暂时失败，绝不写标记。
    #[test]
    fn refresh_response_success_without_access_token_is_temporary() {
        let mut account = json!({
            "id": "acc-hollow",
            "access_token": "old-at",
            "refresh_token": "old-rt",
        });
        let resp = json!({"code": 0, "data": {}});

        assert!(
            !apply_refresh_response(&mut account, &resp),
            "缺 accessToken 不算成功"
        );

        assert!(!has_relogin_marker(&account), "缺字段不得写标记");
        assert_eq!(
            account.get("access_token").and_then(Value::as_str),
            Some("old-at")
        );
        let reason = account
            .get("refresh_failed_reason")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(reason.contains("accessToken"), "{reason}");
    }

    /// 网关 HTML 错误页（502）：暂时失败，不写标记。
    #[test]
    fn refresh_response_html_error_page_is_temporary() {
        let mut account = json!({"id": "acc-html", "refresh_token": "old-rt"});
        let resp = json!({"code": 502, "message": "服务端返回 HTML 错误页：502 Bad Gateway"});

        assert!(!apply_refresh_response(&mut account, &resp));
        assert!(!has_relogin_marker(&account), "网关错误页不得写标记");
    }

    /// 真实链路回归（issue #189）：`http_request` 分类出的 HTML 失败对象进刷新分级后，
    /// 仍然是「暂时失败」——**不是** `Revoked`，且原因文案里没有网页正文。
    ///
    /// 分类器把文案换成了固定短句（不再含 `<`），所以判定必须靠 `failureKind`；
    /// 这条用例钉住「换了文案也没把 401 登录页判成吊销」。
    #[test]
    fn classified_login_page_keeps_temporary_grading() {
        let login_page = crate::modules::config::failure_response(
            401,
            "<!DOCTYPE html><html><body><form id=\"login\">扫码登录</form></body></html>",
        );
        assert!(crate::modules::config::is_html_failure(&login_page));

        let failure = classify_refresh_failure(&login_page);
        assert_eq!(
            failure,
            RefreshFailure::Temporary,
            "401 的登录页是「暂时失败」，不是吊销：{login_page}"
        );
        assert!(!failure.marks_relogin());

        let mut account = json!({"id": "acc-classified-html", "refresh_token": "old-rt"});
        assert!(!apply_refresh_response(&mut account, &login_page));
        assert!(
            !has_relogin_marker(&account),
            "HTML 登录页不得写 needs_relogin"
        );

        let reason = account
            .get("refresh_failed_reason")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(reason.contains("暂时失败"), "{reason}");
        assert!(!reason.contains('<'), "原因文案不得含标签：{reason}");
        assert!(
            !reason.to_ascii_lowercase().contains("<html"),
            "原因文案不得含 <html：{reason}"
        );
    }

    /// 同一套分类器不能把**正常 JSON** 的 401 判丢：吊销依旧是吊销。
    ///
    /// 与上一条用例成对：证明「净化文案」只影响 HTML 分支，业务码分支一个都没动。
    #[test]
    fn classified_json_unauthorized_still_marks_relogin() {
        let json_401 = crate::modules::config::sanitize_error_payload(
            401,
            json!({"code": 401, "message": "Unauthorized"}),
            None,
        );
        assert_eq!(
            classify_refresh_failure(&json_401),
            RefreshFailure::Revoked,
            "JSON 里的 401 必须仍然是吊销：{json_401}"
        );

        let mut account = json!({"id": "acc-json-401", "refresh_token": "old-rt"});
        assert!(!apply_refresh_response(&mut account, &json_401));
        assert!(has_relogin_marker(&account));
    }

    /// JSON 里夹带整页 HTML（`{"code":401,"message":"<html>…"}`）：按网页处理，
    /// 不写标记，文案换成固定短句。
    #[test]
    fn json_error_carrying_html_stays_temporary() {
        let wrapped = crate::modules::config::sanitize_error_payload(
            401,
            json!({"code": 401, "message": "<html><body>扫码登录</body></html>"}),
            None,
        );
        let failure = classify_refresh_failure(&wrapped);
        assert_eq!(
            failure,
            RefreshFailure::Temporary,
            "夹带网页的 401 不得判成吊销：{wrapped}"
        );
    }

    /// 已带标记时又遇暂时失败：标记与原因原样保留（复核失败不能反过来洗白或改写）。
    #[test]
    fn refresh_response_temporary_failure_keeps_existing_marker() {
        let mut account = json!({
            "id": "acc-marked-offline",
            "refresh_token": "old-rt",
            "needs_relogin": true,
            "needs_relogin_reason": "续期被拒（code=12153）：invalid_grant",
            "needs_relogin_fail_count": 2,
        });
        let resp = json!({"code": -1, "message": "connection reset by peer"});

        assert!(!apply_refresh_response(&mut account, &resp));

        assert!(has_relogin_marker(&account));
        assert_eq!(
            account.get("needs_relogin_reason").and_then(Value::as_str),
            Some("续期被拒（code=12153）：invalid_grant"),
            "暂时失败不得覆盖原原因"
        );
        assert_eq!(
            account
                .get("needs_relogin_fail_count")
                .and_then(Value::as_i64),
            Some(2),
            "暂时失败不得累加吊销计数（否则退避会被网络抖动推长）"
        );
    }

    // -----------------------------------------------------------------------
    // 触发点闸门
    // -----------------------------------------------------------------------

    /// 复核判定：无标记 → 跳过；冷却中 → 跳过；过冷却 → 复核。
    #[test]
    fn verify_plan_picks_skip_reasons() {
        let now = 1_700_000_000_000i64;
        assert_eq!(
            verify_plan(&json!({"id": "clean"}), now),
            VerifyPlan::SkipNoMarker
        );
        assert_eq!(
            verify_plan(
                &json!({"id": "cooling", "needs_relogin": true, "needs_relogin_checked_at": now - 1_000}),
                now
            ),
            VerifyPlan::SkipCooldown
        );
        assert_eq!(
            verify_plan(
                &json!({"id": "ready", "needs_relogin": true, "needs_relogin_checked_at": now - 60_000}),
                now
            ),
            VerifyPlan::Proceed
        );
        // 历史标记（无 checked_at）→ 立即复核。
        assert_eq!(
            verify_plan(&json!({"id": "legacy", "needs_relogin": true}), now),
            VerifyPlan::Proceed
        );
    }

    /// 触发闸门：会内联刷新的账号**不再** spawn 复核（否则同账号并发两次刷新）。
    #[test]
    fn verify_is_not_spawned_when_inline_refresh_runs() {
        // stale=true 且带标记 → 内联刷新自己就是复核，不 spawn。
        assert!(!should_spawn_verify(true, true, true));
        // stale=true 但没有 RT → 内联也不会刷（无 RT 分支只写标记），同样不 spawn。
        assert!(!should_spawn_verify(true, false, true));
        // 不 stale：token 还早，靠旁路复核自愈。
        assert!(should_spawn_verify(false, true, true));
        // 不 stale 但没 RT：刷新必然失败，白读账号库。
        assert!(!should_spawn_verify(false, false, true));
        // 正常账号零额外请求。
        assert!(!should_spawn_verify(false, true, false));
    }

    /// 标记字段**必须**进入「本地字段继承白名单」（Q24 收口，原用例方向已反转）。
    ///
    /// 历史沿革值得写下来，否则下一次「为什么标记要在白名单里」又会被当成错误改回去：
    /// - 改造前（issue #190 的护栏）真实约束是「标记**不得**进白名单」，因为清标记靠删键，
    ///   白名单会把删掉的键从盘上旧记录补回来 → 续期成功但卡片永久显示「需重新登录」；
    /// - Q24 的现场是反过来的：官方资料重采（自动导入本机登录态）用采集结果整体替换记录，
    ///   采集结果里没有这些键 ⇒ 吊销标记与 `fail_count` 被整条删掉 ⇒ 下一轮自动续期又拿
    ///   已吊销的 RT 重放一次（放大器）。两害相权：**保留标记**才是对的，因为重放是真实
    ///   的网络请求，而「标记复活」有确定性解法（清标记写 `null` 挡住继承）。
    ///
    /// 所以现在的约束是成对的两条，缺一条就会静默回归：
    /// 1. 本用例：六个标记键 **都在** `LOCAL_ACCOUNT_FIELDS` 里；
    /// 2. `clear_marker_is_not_resurrected_by_inheritance`：清除必须写 `null` 而不是删键。
    #[test]
    fn marker_fields_are_local_account_fields() {
        for key in RELOGIN_FIELDS {
            assert!(
                crate::modules::account::LOCAL_ACCOUNT_FIELDS.contains(&key),
                "`{key}` 必须在 LOCAL_ACCOUNT_FIELDS 里：否则官方资料重采会删掉吊销标记，\
                 下一轮自动续期又拿废票重放（Q24 放大器回归）"
            );
        }
        // 反证：白名单不能被清空，否则上面那条循环会「全过」而毫无意义。
        assert!(
            !crate::modules::account::LOCAL_ACCOUNT_FIELDS.is_empty(),
            "白名单为空说明已被清空，本用例失去意义，需同步调整"
        );
        // 「暂时失败」的诊断字段仍然**不得**进来：它们只属于本次调用，进白名单就会被旧值
        // 补回、长期沉在盘上，让卡片一直显示「续期未保存」。
        for key in TEMPORARY_FIELDS {
            assert!(
                !crate::modules::account::LOCAL_ACCOUNT_FIELDS.contains(&key),
                "`{key}` 不得进入 LOCAL_ACCOUNT_FIELDS：它是本次调用的诊断字段"
            );
        }
        // T01 的诊断字段同理：它只属于本次调用，进白名单就会被旧值补回、长期沉在盘上。
        assert!(
            !crate::modules::account::LOCAL_ACCOUNT_FIELDS.contains(&REFRESH_OUTCOME_FIELD),
            "`{REFRESH_OUTCOME_FIELD}` 不得进入 LOCAL_ACCOUNT_FIELDS"
        );
    }

    // -----------------------------------------------------------------------
    // 冷却 / 退避（R5-08 B）
    // -----------------------------------------------------------------------

    /// 60s 内不重复复核；过 60s 才允许；没有标记的账号永远不触发。
    #[test]
    fn verify_respects_sixty_second_cooldown() {
        let now = 1_700_000_000_000i64;
        let marked = |checked_at: Option<i64>| {
            let mut account = json!({"id": "acc-cd", "needs_relogin": true});
            if let Some(value) = checked_at {
                account["needs_relogin_checked_at"] = json!(value);
            }
            account
        };

        // 刚复核过（30s 前）→ 冷却中，不打接口。
        assert!(!should_verify_relogin(&marked(Some(now - 30_000)), now));
        // 边界：正好 60s → 允许。
        assert!(should_verify_relogin(&marked(Some(now - 60_000)), now));
        // 61s 前 → 允许。
        assert!(should_verify_relogin(&marked(Some(now - 61_000)), now));
        // 历史标记没有 checked_at → 视为从未复核，立即复核。
        assert!(should_verify_relogin(&marked(None), now));
        // 没有标记 → 永不触发（正常账号零额外请求）。
        assert!(!should_verify_relogin(
            &json!({"id": "acc-clean", "needs_relogin_checked_at": 0}),
            now
        ));
    }

    /// 退避阶梯：60s → 5min → 30min → … → 6h 封顶。
    #[test]
    fn verify_backoff_ladder_grows_and_caps() {
        let cooldown = |fail_count: i64| {
            verify_cooldown_ms(&json!({
                "needs_relogin": true,
                "needs_relogin_fail_count": fail_count,
            }))
        };
        assert_eq!(cooldown(0), 60_000, "无计数（历史标记）按首次冷却");
        assert_eq!(cooldown(1), 60_000);
        assert_eq!(cooldown(2), 300_000);
        assert_eq!(cooldown(3), 1_800_000);
        assert_eq!(cooldown(4), 3_600_000);
        assert_eq!(cooldown(99), 21_600_000, "上限 6h");
    }

    /// 退避生效在 `should_verify_relogin` 上：连续失败后 1 分钟内不再复核。
    #[test]
    fn cooldown_follows_backoff_after_repeated_failures() {
        let now = 1_700_000_000_000i64;
        let account = json!({
            "id": "acc-backoff",
            "needs_relogin": true,
            "needs_relogin_fail_count": 2,
            "needs_relogin_checked_at": now - 60_000,
        });
        // 第 2 次失败后的冷却窗口是 5min：过 60s 仍不复核。
        assert!(!should_verify_relogin(&account, now));
        assert!(should_verify_relogin(&account, now + 240_000));
    }

    // -----------------------------------------------------------------------
    // 并发单飞（R5-08 B）
    // -----------------------------------------------------------------------

    /// 两个并发复核只有一个拿到位（= 只打一次刷新接口）。
    #[test]
    fn verify_slot_is_single_flight() {
        let account_id = format!("acc-single-flight-{}", uuid::Uuid::new_v4());
        let barrier = Arc::new(Barrier::new(2));
        let (tx, rx) = std::sync::mpsc::channel();
        let mut handles = Vec::new();
        for _ in 0..2 {
            let account_id = account_id.clone();
            let barrier = Arc::clone(&barrier);
            let tx = tx.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let slot = try_acquire_verify_slot(&account_id);
                let _ = tx.send(slot.is_some());
                // 两个线程都拿到结果之后再释放，保证第二条一定撞上在飞集合。
                std::thread::sleep(std::time::Duration::from_millis(80));
                drop(slot);
            }));
        }
        drop(tx);
        let acquired: Vec<bool> = rx.iter().collect();
        for handle in handles {
            let _ = handle.join();
        }
        assert_eq!(
            acquired.iter().filter(|value| **value).count(),
            1,
            "同账号并发复核只允许一次拿到位：{acquired:?}"
        );
        // 释放后可以再次复核（不会永久卡死）。
        let slot = try_acquire_verify_slot(&account_id);
        assert!(slot.is_some(), "释放后应当能重新占用");
    }

    /// 令牌 Drop 即释放：异常路径（提前 return）不会把账号永久锁在「在飞」。
    #[test]
    fn verify_slot_released_on_drop() {
        let account_id = format!("acc-slot-drop-{}", uuid::Uuid::new_v4());
        {
            let slot = try_acquire_verify_slot(&account_id);
            assert!(slot.is_some());
            assert!(
                try_acquire_verify_slot(&account_id).is_none(),
                "占位期间第二次获取必须失败"
            );
        }
        assert!(
            try_acquire_verify_slot(&account_id).is_some(),
            "Drop 后必须释放"
        );
    }

    // -----------------------------------------------------------------------
    // 保留原有断言
    // -----------------------------------------------------------------------

    #[test]
    fn refresh_url_follows_account_variant() {
        // 旧账号（无档位字段）→ 国内版，与改造前逐字一致。
        assert_eq!(
            refresh_url(&json!({"uid": "u-1"})),
            format!(
                "{}/v2/plugin/auth/token/refresh",
                crate::modules::variant::WbVariant::Cn.api_endpoint()
            )
        );
        assert_eq!(
            refresh_url(&json!({"uid": "u-1", "access_token": "t"})),
            "https://www.codebuddy.cn/v2/plugin/auth/token/refresh"
        );
        // 国际版账号 → 国际版域名。
        assert_eq!(
            refresh_url(&json!({"uid": "u-2", "variant": "ai"})),
            format!(
                "{}/v2/plugin/auth/token/refresh",
                crate::modules::variant::WbVariant::Ai.api_endpoint()
            )
        );
        assert_ne!(
            refresh_url(&json!({"variant": "ai"})),
            refresh_url(&json!({"variant": "cn"}))
        );
    }

    /// AC11：刷新请求头必须带 `X-Auth-Refresh-Source: plugin`，两个档位都覆盖。
    ///
    /// 断言为 `Some("plugin")`：头被删掉时为 `None`，用例立即失败，不会被写成恒真。
    #[test]
    fn refresh_headers_always_declare_plugin_refresh_source() {
        let cases = [
            // 国内版：旧账号（无档位字段）与显式档位各一例。
            json!({"uid": "u-cn", "access_token": "at", "refresh_token": "rt"}),
            json!({"uid": "u-cn", "access_token": "at", "variant": "cn"}),
            // 国际版：D1 的失败现场。
            json!({"uid": "u-ai", "access_token": "at", "variant": "ai"}),
        ];
        for account in cases {
            let headers = refresh_headers(&account, "rt-value");
            assert_eq!(
                headers.get("X-Auth-Refresh-Source").map(String::as_str),
                Some("plugin"),
                "刷新请求头缺少 X-Auth-Refresh-Source: plugin（{account}）"
            );
            // 刷新会话头不能被这次改动挤掉。
            assert_eq!(
                headers.get("X-Refresh-Token").map(String::as_str),
                Some("rt-value")
            );
            // 刷新不带 platform 查询参数/头：官方刷新同样不带（research §2 已推翻旧假设）。
            assert!(!headers.contains_key("platform"));
        }
    }

    // -----------------------------------------------------------------------
    // #202：抢不到凭据写入锁时的失败语义
    // -----------------------------------------------------------------------

    /// 抢不到锁：只放内存标记——不写 `needs_relogin`、不动凭据、不写 `refreshedAt`。
    ///
    /// 落盘由 `refresh_account_token` 保证（该分支不调用 `upsert_account`）；这里固定
    /// 返回值本身的形状，避免将来把「跳过」写成「吊销」或「成功」。
    #[test]
    fn credential_lock_busy_skips_refresh_without_marking_relogin() {
        let account = json!({
            "id": "acc-lock-busy",
            "access_token": "old-at",
            "refresh_token": "old-rt",
            "expiresAt": 1_700_000_000_000i64,
        });
        let skipped = refresh_skipped_by_credential_lock(
            account.clone(),
            auth_file::CREDENTIAL_LOCK_BUSY_MESSAGE.to_string(),
        );

        assert!(
            refresh_was_skipped(&skipped),
            "必须留下「本次没有刷新」的标记"
        );
        assert!(
            !has_relogin_marker(&skipped),
            "抢不到锁不是「需重新登录」：账号本身没被吊销"
        );
        // 凭据原样保留：调用方还会拿它继续发请求，不能被清空或改写成空串。
        assert_eq!(skipped["access_token"], "old-at");
        assert_eq!(skipped["refresh_token"], "old-rt");
        assert_eq!(skipped["expiresAt"], 1_700_000_000_000i64);
        assert!(
            skipped.get("refreshedAt").is_none(),
            "没有刷新就不能写刷新时刻"
        );
        // 与「暂时失败」同形：保活据此报 temporary_failed，而不是 ok。
        assert!(skipped
            .get("refresh_failed_at")
            .and_then(Value::as_i64)
            .is_some());
        assert_eq!(
            skipped["refresh_failed_reason"],
            auth_file::CREDENTIAL_LOCK_BUSY_MESSAGE
        );
        // 正常账号不带这个标记，否则复核/保活会把正常结果也当成「跳过」。
        assert!(!refresh_was_skipped(&account));
    }

    /// 「刷新令牌」入口的响应投影：跳过时带可识别字段，正常刷新一个字都不多。
    #[test]
    fn refresh_result_meta_exposes_skip_marker_only_when_skipped() {
        let account = json!({
            "id": "acc-202-meta",
            "uid": "uid-202",
            "nickname": "示例账号",
            "access_token": "old-at",
            "refresh_token": "old-rt",
        });

        // 正常刷新：响应形态与改造前完全一致（不多出任何字段）。
        let normal = refresh_result_meta(&account);
        assert!(normal.get("refreshSkipped").is_none());
        assert!(normal.get("refreshSkippedReason").is_none());
        assert_eq!(normal["uid"], "uid-202");

        // 跳过：两个字段都要能被前端读到，且原因里带「未写入任何凭据」。
        let skipped = refresh_skipped_by_credential_lock(
            account,
            auth_file::CREDENTIAL_LOCK_BUSY_MESSAGE.to_string(),
        );
        assert_eq!(
            refresh_skip_reason(&skipped),
            Some(REFRESH_SKIPPED_LOCK_BUSY),
            "机器可读取值必须稳定"
        );
        let meta = refresh_result_meta(&skipped);
        assert_eq!(meta["refreshSkipped"], REFRESH_SKIPPED_LOCK_BUSY);
        assert_eq!(
            meta["refreshSkippedReason"],
            auth_file::CREDENTIAL_LOCK_BUSY_MESSAGE
        );
        // 元数据本身不含 token：响应投影不能把凭据漏给浏览器。
        assert!(meta.get("access_token").is_none());
        assert!(meta.get("refresh_token").is_none());
    }

    // -----------------------------------------------------------------------
    // T01：当前账号不再被抢刷（adopt / skip / 非当前账号回归）
    // -----------------------------------------------------------------------

    /// 环境变量串行守卫：`WB_SHIFT_HOME` 是**进程级**状态，而 `cargo test` 默认多线程并行，
    /// 两个用例同时改它就会读到对方的沙箱（一个用例的 live 文件落进另一个的目录）。
    ///
    /// 委托给 crate 级共享锁 [`crate::modules::TEST_ENV_LOCK`]，避免不同模块并行跑测试时
    /// 互相覆盖 `WB_SHIFT_HOME`。用 `tokio::sync::Mutex` 而不是 `std::sync::Mutex`：守卫必须
    /// **跨 await 持有**（被测函数内部要 await 一次刷新请求），而那正是 `std` 版会触发
    /// `clippy::await_holding_lock` 的形态——异步互斥量表达的本来就是「跨 await 的临界区」，
    /// 不需要额外豁免。
    ///
    /// 顺带丢掉中毒语义：`tokio` 的锁不中毒，某个用例 panic 不会让后来者拿到
    /// `PoisonError`，因此也不必再走 `locks::recover` 那条「中毒后取回 `()`」的路径。
    async fn lock_env() -> tokio::sync::MutexGuard<'static, ()> {
        crate::modules::TEST_ENV_LOCK.lock().await
    }

    /// 临时家目录夹具：把 `WB_SHIFT_HOME` 指向临时目录，`Drop` 时恢复原值并删掉目录。
    ///
    /// 必须**恢复原值**而不是一律 `remove_var`：同进程里别的入口（外部脚本、其它用例）
    /// 可能已经设过它，无条件删掉会让后续代码读写真实家目录。
    struct SandboxHome {
        root: PathBuf,
        previous: Option<OsString>,
    }

    impl SandboxHome {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "workbuddy-shift-refresh-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&root).expect("创建沙箱家目录");
            let previous = std::env::var_os(crate::modules::config::HOME_ENV_VAR);
            std::env::set_var(crate::modules::config::HOME_ENV_VAR, &root);
            Self { root, previous }
        }
    }

    impl Drop for SandboxHome {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(crate::modules::config::HOME_ENV_VAR, value),
                None => std::env::remove_var(crate::modules::config::HOME_ENV_VAR),
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// 在沙箱里写一份 live 认证文件（路径由**生产实现**算，`WB_SHIFT_HOME` 已生效）。
    fn write_live_auth_file(variant: WbVariant, content: &str) -> PathBuf {
        let path = variant.auth_file_path();
        std::fs::create_dir_all(path.parent().expect("认证文件必须有父目录"))
            .expect("创建认证文件目录");
        std::fs::write(&path, content).expect("写入 live 认证文件");
        path
    }

    /// live 认证文件的 JSON 文本（字段形状与官方客户端一致：`account.uid` + `auth.*`）。
    fn live_auth_json(
        uid: &str,
        access_token: &str,
        refresh_token: &str,
        last_refresh_time: i64,
        expires_at: i64,
    ) -> String {
        serde_json::to_string_pretty(&json!({
            "account": {"uid": uid},
            "auth": {
                "accessToken": access_token,
                "refreshToken": refresh_token,
                "lastRefreshTime": last_refresh_time,
                "expiresAt": expires_at,
            },
        }))
        .expect("序列化 live 认证文件")
    }

    /// 验收 1：库内旧、live 新（同一个 uid）→ adopt：回填账号库、**0 次刷新请求**、
    /// live 文件一个字节都不动。
    #[tokio::test]
    async fn adopt_when_live_credentials_are_newer() {
        // 守卫跨 await 持有：`WB_SHIFT_HOME` 是进程级变量，放锁后另一个并行用例会改掉它，
        // 本用例就会读到（并写进）对方的沙箱。
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let variant = WbVariant::Cn;

        // 13 位毫秒基准（现实的 `refreshedAt` / `expiresAt`，且必须是过去时刻：
        // `normalize_refresh_ts` 会把未来时刻当「未知」丢弃）。
        const STORE_REFRESHED_AT: i64 = 1_700_000_000_000;
        const LIVE_REFRESHED_AT: i64 = STORE_REFRESHED_AT + 60_000;
        const LIVE_EXPIRES_AT: i64 = STORE_REFRESHED_AT + 7_200_000;

        let account = json!({
            "id": "acc-adopt",
            "uid": "uid-adopt",
            "variant": "cn",
            "access_token": "at-old",
            "refresh_token": "rt-old",
            "expiresAt": STORE_REFRESHED_AT + 3_600_000i64,
            "refreshedAt": STORE_REFRESHED_AT,
        });
        crate::modules::account::save_accounts(std::slice::from_ref(&account))
            .expect("写入沙箱账号库");

        let live_path = write_live_auth_file(
            variant,
            &live_auth_json(
                "uid-adopt",
                "at-new",
                "rt-new",
                LIVE_REFRESHED_AT,
                LIVE_EXPIRES_AT,
            ),
        );
        let live_before = std::fs::read(&live_path).expect("读取 live 认证文件");

        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let refreshed = refresh_account_token(account).await;

        assert_eq!(
            refresh_outcome(&refreshed),
            Some(REFRESH_OUTCOME_ADOPTED),
            "同一个 uid 且 live 更新时必须走 adopt"
        );
        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before,
            "adopt 绝不允许发刷新请求（否则会顶掉客户端手上的新令牌）"
        );
        assert_eq!(
            std::fs::read(&live_path).expect("读取 live 认证文件"),
            live_before,
            "adopt 只读 live：一个字节都不许写"
        );

        let stored = crate::modules::account::load_accounts();
        assert_eq!(stored.len(), 1, "adopt 不得追加/删除账号");
        assert_eq!(stored[0]["access_token"], "at-new", "库内 AT 必须追上 live");
        assert_eq!(
            stored[0]["refresh_token"], "rt-new",
            "库内 RT 必须追上 live"
        );
        assert_eq!(stored[0]["refreshedAt"], LIVE_REFRESHED_AT);
        assert_eq!(stored[0]["expiresAt"], LIVE_EXPIRES_AT);
        assert!(
            stored[0].get(REFRESH_OUTCOME_FIELD).is_none(),
            "诊断字段只在内存里：落盘就等于给账号库加了一个永久字段"
        );
        assert!(!has_relogin_marker(&stored[0]));
    }

    /// ISS-10 决策 #13：被吊销账号 + 客户端同 uid、且凭据代次更新 → 只读接回（adopt），
    /// 而不是落 `needs_relogin`；0 刷新请求、live 文件一字节不动；owner 转 OfficialClient。
    #[tokio::test]
    async fn revoked_adopts_same_uid_newer_live_credentials() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let variant = WbVariant::Cn;

        const STORE_REFRESHED_AT: i64 = 1_700_000_000_000;
        const LIVE_REFRESHED_AT: i64 = STORE_REFRESHED_AT + 60_000;
        const LIVE_EXPIRES_AT: i64 = STORE_REFRESHED_AT + 7_200_000;

        let account = json!({
            "id": "acc-revoked-adopt",
            "uid": "uid-revoked-adopt",
            "variant": "cn",
            "access_token": "at-old",
            "refresh_token": "rt-old",
            "expiresAt": STORE_REFRESHED_AT + 3_600_000i64,
            "refreshedAt": STORE_REFRESHED_AT,
        });
        crate::modules::account::save_accounts(std::slice::from_ref(&account))
            .expect("写入沙箱账号库");
        credential_owner::seed_owner_state_for_test(&account, OwnerState::Revoked);

        let live_path = write_live_auth_file(
            variant,
            &live_auth_json(
                "uid-revoked-adopt",
                "at-new",
                "rt-new",
                LIVE_REFRESHED_AT,
                LIVE_EXPIRES_AT,
            ),
        );
        let live_before = std::fs::read(&live_path).expect("读取 live 认证文件");

        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        // 直调生产入口：测试包装器会先把 owner 覆盖成 Shift，冲掉这里种的 Revoked。
        let adopted = super::refresh_account_token(account).await;

        assert_eq!(
            refresh_outcome(&adopted),
            Some(REFRESH_OUTCOME_ADOPTED),
            "同 uid 且 live 更新时被吊销账号必须走 adopt"
        );
        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before,
            "adopt 绝不允许发刷新请求"
        );
        assert_eq!(
            std::fs::read(&live_path).expect("读取 live 认证文件"),
            live_before,
            "接回只读 live：一个字节都不许写"
        );

        let stored = crate::modules::account::load_accounts();
        assert_eq!(stored.len(), 1, "adopt 不得追加/删除账号");
        assert_eq!(stored[0]["access_token"], "at-new");
        assert_eq!(stored[0]["refresh_token"], "rt-new");
        assert_eq!(stored[0]["refreshedAt"], LIVE_REFRESHED_AT);
        assert!(!has_relogin_marker(&stored[0]));

        let records = match credential_owner::read_owner_file() {
            credential_owner::OwnerFileState::Loaded(records) => records,
            other => panic!("owner 文件必须已加载：{other:?}"),
        };
        let key = credential_owner::account_key(&stored[0]).expect("账号键");
        assert_eq!(
            records[&key].owner,
            OwnerState::OfficialClient,
            "接回后 owner 必须记为 official_client"
        );
    }

    /// ISS-10 决策 #13：live 属于另一个 uid（跨账号）→ 必须拒绝接回：不回填凭据、不转
    /// owner、维持既有阻断，绝不把 A 的凭据写进 B。
    #[tokio::test]
    async fn revoked_rejects_cross_uid_live_credentials() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let variant = WbVariant::Cn;

        const STORE_REFRESHED_AT: i64 = 1_700_000_000_000;
        const LIVE_REFRESHED_AT: i64 = STORE_REFRESHED_AT + 60_000;

        let account = json!({
            "id": "acc-revoked-cross",
            "uid": "uid-revoked-cross",
            "variant": "cn",
            "access_token": "at-old",
            "refresh_token": "rt-old",
            "expiresAt": STORE_REFRESHED_AT + 3_600_000i64,
            "refreshedAt": STORE_REFRESHED_AT,
        });
        crate::modules::account::save_accounts(std::slice::from_ref(&account))
            .expect("写入沙箱账号库");
        credential_owner::seed_owner_state_for_test(&account, OwnerState::Revoked);

        // live 是另一个账号（uid-live-other），时间戳更新但身份不符。
        write_live_auth_file(
            variant,
            &live_auth_json(
                "uid-live-other",
                "at-other",
                "rt-other",
                LIVE_REFRESHED_AT,
                STORE_REFRESHED_AT + 7_200_000,
            ),
        );

        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        // 直调生产入口：测试包装器会先把 owner 覆盖成 Shift，冲掉这里种的 Revoked。
        let blocked = super::refresh_account_token(account).await;

        assert_eq!(
            refresh_outcome(&blocked),
            Some(REFRESH_OUTCOME_BLOCKED),
            "跨 uid 必须拒绝接回，落既有阻断"
        );
        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before,
            "被拒时不得发刷新请求"
        );

        let stored = crate::modules::account::load_accounts();
        assert_eq!(
            stored[0]["access_token"], "at-old",
            "跨 uid 不得回填 live 凭据"
        );
        assert_eq!(stored[0]["refresh_token"], "rt-old");
        let records = match credential_owner::read_owner_file() {
            credential_owner::OwnerFileState::Loaded(records) => records,
            other => panic!("owner 文件必须已加载：{other:?}"),
        };
        let key = credential_owner::account_key(&stored[0]).expect("账号键");
        assert_eq!(
            records[&key].owner,
            OwnerState::Revoked,
            "跨 uid 拒绝后 owner 必须保持 revoked"
        );
    }

    /// ISS-10 决策 #13：live 是加密信封（`$wbEncrypted`）、拿不到明文 → 显式降到
    /// `needs_relogin` 并给可执行文案，绝不假装接回；库内明文不被信封覆盖。
    #[tokio::test]
    async fn revoked_downgrades_to_relogin_when_live_is_envelope() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let variant = WbVariant::Cn;

        const STORE_REFRESHED_AT: i64 = 1_700_000_000_000;
        const LIVE_REFRESHED_AT: i64 = STORE_REFRESHED_AT + 60_000;

        let account = json!({
            "id": "acc-revoked-envelope",
            "uid": "uid-revoked-envelope",
            "variant": "cn",
            "access_token": "at-plain",
            "refresh_token": "rt-plain",
            "expiresAt": STORE_REFRESHED_AT + 3_600_000i64,
            "refreshedAt": STORE_REFRESHED_AT,
        });
        crate::modules::account::save_accounts(std::slice::from_ref(&account))
            .expect("写入沙箱账号库");
        credential_owner::seed_owner_state_for_test(&account, OwnerState::HandoffPending);

        let envelope = serde_json::json!({
            "account": { "uid": "uid-revoked-envelope" },
            "auth": {
                "accessToken": { "$wbEncrypted": "ciphertext", "envelope": "v1" },
                "refreshToken": { "$wbEncrypted": "rt-ciphertext", "envelope": "v1" },
                "lastRefreshTime": LIVE_REFRESHED_AT,
                "expiresAt": STORE_REFRESHED_AT + 7_200_000,
            },
        });
        write_live_auth_file(
            variant,
            &serde_json::to_string_pretty(&envelope).expect("序列化信封"),
        );

        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        // 直调生产入口：测试包装器会先把 owner 覆盖成 Shift，冲掉这里种的 HandoffPending。
        let downgraded = super::refresh_account_token(account).await;

        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before,
            "信封不可解时不得发刷新请求"
        );
        assert!(
            has_relogin_marker(&downgraded),
            "信封拿不到明文时必须显式落 needs_relogin"
        );
        let reason = downgraded
            .get("needs_relogin_reason")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(!reason.is_empty(), "降级必须带可执行文案");

        let stored = crate::modules::account::load_accounts();
        assert_eq!(
            stored[0]["access_token"], "at-plain",
            "库内明文不得被信封覆盖"
        );
    }

    /// 验收 2：live 文件存在但内容不是合法 JSON → 跳过本次：不发请求、不改账号库、
    /// 不写 `needs_relogin`（文件可能正在被官方客户端写，任何结论都不可靠）。
    #[tokio::test]
    async fn skip_when_live_unreadable() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let variant = WbVariant::Cn;

        let account = json!({
            "id": "acc-skip",
            "uid": "uid-skip",
            "variant": "cn",
            "access_token": "at-skip",
            "refresh_token": "rt-skip",
            "expiresAt": 1_700_000_000_000i64,
        });
        crate::modules::account::save_accounts(std::slice::from_ref(&account))
            .expect("写入沙箱账号库");
        let accounts_before =
            std::fs::read(crate::modules::config::accounts_file()).expect("读取账号库");

        let live_path = write_live_auth_file(variant, "{ 这不是合法 JSON");
        let live_before = std::fs::read(&live_path).expect("读取 live 认证文件");

        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let skipped = refresh_account_token(account).await;

        assert_eq!(
            refresh_outcome(&skipped),
            Some(REFRESH_OUTCOME_SKIPPED_LIVE_UNREADABLE),
            "文件在但读不出来必须跳过，不能退化成照常刷新"
        );
        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before,
            "跳过时不得发刷新请求"
        );
        assert!(
            !refresh_was_skipped(&skipped),
            "live 读不出来是另一种跳过，不要挤占「抢不到锁」的稳定标记"
        );
        assert!(
            !has_relogin_marker(&skipped),
            "live 读不出来不是「需重新登录」：账号本身没被吊销"
        );
        assert!(
            skipped.get("refresh_failed_at").is_none(),
            "跳过不是失败：不写暂时失败诊断"
        );
        assert_eq!(
            std::fs::read(crate::modules::config::accounts_file()).expect("读取账号库"),
            accounts_before,
            "跳过必须逐字节不动账号库"
        );
        assert_eq!(
            std::fs::read(&live_path).expect("读取 live 认证文件"),
            live_before,
            "跳过不得改写 live 认证文件"
        );
    }

    /// 验收 3（回归）：live 属于**别的**账号 → 与改造前逐字一致：照常去刷新。
    ///
    /// 网络部分换成「本机不可达端口」（`REFRESH_URL_OVERRIDE` 按账号身份命中），
    /// 因此只验证「尝试过刷新」，绝不触碰真实网关。
    #[tokio::test]
    async fn non_current_account_still_refreshes() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let variant = WbVariant::Cn;

        let account = json!({
            "id": "acc-t01-non-current",
            "uid": "uid-store",
            "variant": "cn",
            "access_token": "at-store",
            "refresh_token": "rt-store",
            "expiresAt": 1_700_000_000_000i64,
        });
        crate::modules::account::save_accounts(std::slice::from_ref(&account))
            .expect("写入沙箱账号库");
        // 客户端当前登录的是另一个账号（uid 不同）。
        write_live_auth_file(
            variant,
            &live_auth_json(
                "uid-other",
                "at-other",
                "rt-other",
                1_700_000_100_000,
                1_700_000_900_000,
            ),
        );

        // 覆盖值按账号 id 匹配：即使本用例 panic 未清理，别的用例也读不到它。
        let _ = crate::modules::locks::recover(&REFRESH_URL_OVERRIDE).replace((
            "acc-t01-non-current".to_string(),
            "http://127.0.0.1:1/v2/plugin/auth/token/refresh".to_string(),
        ));
        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let fresh = refresh_account_token(account).await;
        let _ = crate::modules::locks::recover(&REFRESH_URL_OVERRIDE).take();

        assert_eq!(
            refresh_outcome(&fresh),
            Some(REFRESH_OUTCOME_REFRESHED),
            "非当前账号仍走改造前的刷新路径"
        );
        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before + 1,
            "必须真的尝试过刷新（连不上是本机端口，不是没发）"
        );
        // 连接失败 = 暂时失败：与改造前同一分级（不写 needs_relogin，保留原凭据）。
        assert!(
            !has_relogin_marker(&fresh),
            "连不上不是吊销：不得标「需重新登录」"
        );
        assert_eq!(
            fresh["access_token"], "at-store",
            "失败时原凭据必须原样保留"
        );
        assert_eq!(fresh["refresh_token"], "rt-store");
        assert!(
            fresh.get("refresh_failed_at").is_some(),
            "暂时失败要留诊断字段，供积分页/保活区分「稍后重试」"
        );
    }

    // -----------------------------------------------------------------------
    // R6-01：加密信封永不覆盖明文，按来源分流
    // -----------------------------------------------------------------------

    /// live 文件的 JSON 文本，token 允许是任意 JSON（明文串或 `$wbEncrypted` 信封）。
    ///
    /// 与 [`live_auth_json`] 同形，只有 token 的类型不同：R6-01 的判定完全依赖
    /// 「值本身是不是信封对象」，所以这里必须能把对象塞进 `accessToken`。
    fn live_auth_json_values(
        uid: &str,
        access_token: Value,
        refresh_token: Value,
        last_refresh_time: i64,
        expires_at: i64,
    ) -> String {
        serde_json::to_string_pretty(&json!({
            "account": {"uid": uid},
            "auth": {
                "accessToken": access_token,
                "refreshToken": refresh_token,
                "lastRefreshTime": last_refresh_time,
                "expiresAt": expires_at,
            },
        }))
        .expect("序列化 live 认证文件")
    }

    /// 一份 WorkBuddy 5.6 形态的加密信封（`$wbEncrypted` 包装；本工具不解密，只看形态）。
    fn envelope() -> Value {
        json!({
            "$wbEncrypted": true,
            "envelope": "AAECAwQFBgcICQoLDA0ODw==",
            "keyId": "0123456789abcdef",
            "suite": 1,
        })
    }

    /// 把某个账号写进沙箱账号库，返回写入后的账号库字节（用于「一个字节都不许动」的断言）。
    ///
    /// 同时 seed owner=shift：迁移期契约要求 owner 缺失时阻断全部 RT，而本文件绝大多数
    /// 用例关心的是刷新/保活内部逻辑，不是首次升级现场。需要验证「owner 缺失 => 0 RT」的
    /// 用例不要走本 helper（直接写账号库并断言 blocked）。
    fn seed_accounts(account: &Value) -> Vec<u8> {
        crate::modules::account::save_accounts(std::slice::from_ref(account))
            .expect("写入沙箱账号库");
        seed_gate_owner(account);
        std::fs::read(crate::modules::config::accounts_file()).expect("读取账号库")
    }

    /// 多账号批量 seed：直接 save_accounts 的用例（保活矩阵等）用它补 owner=shift。
    fn seed_gate_owners(accounts: &[Value]) {
        for account in accounts {
            seed_gate_owner(account);
        }
    }

    /// 单测里把刷新请求引到本机不可达端口（只对指定账号生效，绝不打真实网关）。
    fn override_refresh_url(account_id: &str) {
        let _ = crate::modules::locks::recover(&REFRESH_URL_OVERRIDE).replace((
            account_id.to_string(),
            "http://127.0.0.1:1/v2/plugin/auth/token/refresh".to_string(),
        ));
    }

    fn clear_refresh_url_override() {
        let _ = crate::modules::locks::recover(&REFRESH_URL_OVERRIDE).take();
    }

    /// 验收 1：live 是信封、账号库明文未过期 → 保留明文。
    ///
    /// 三条同时成立才算过：账号库**逐字节不变**（既没被信封覆盖、也没被重排 JSON）、
    /// **0 次刷新请求**、内存 outcome 是 `kept_plaintext`。
    #[tokio::test]
    async fn keep_plaintext_when_live_is_envelope_and_stored_plaintext_is_valid() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let variant = WbVariant::Cn;

        let account = json!({
            "id": "acc-r6-keep",
            "uid": "uid-r6-keep",
            "variant": "cn",
            "access_token": "at-plain",
            "refresh_token": "rt-plain",
            // 明文仍有效（未来时刻），因此信封毫无价值。
            "expiresAt": now_ms() + 86_400_000i64,
        });
        let accounts_before = seed_accounts(&account);
        let live_path = write_live_auth_file(
            variant,
            &live_auth_json_values(
                "uid-r6-keep",
                envelope(),
                envelope(),
                now_ms() - 60_000,
                now_ms() + 7_200_000,
            ),
        );
        let live_before = std::fs::read(&live_path).expect("读取 live 认证文件");

        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let kept = refresh_account_token(account).await;

        assert_eq!(
            refresh_outcome(&kept),
            Some(REFRESH_OUTCOME_KEPT_PLAINTEXT),
            "live 是信封、库内明文仍有效时必须保留明文"
        );
        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before,
            "保留明文不得发刷新请求"
        );
        assert_eq!(
            std::fs::read(crate::modules::config::accounts_file()).expect("读取账号库"),
            accounts_before,
            "保留明文必须逐字节不动账号库（信封覆盖明文正是 R6-01 的原始故障）"
        );
        assert_eq!(
            std::fs::read(&live_path).expect("读取 live 认证文件"),
            live_before,
            "不得改写 live 认证文件"
        );
        assert!(!has_relogin_marker(&kept), "保留明文不是失败，不得写标记");
        // 事件日志：账号序号从 1 开始，action 与 outcome 同名。
        let events = crate::modules::credential_events::recent(10);
        assert_eq!(events[0]["action"], json!("kept_plaintext"));
        assert_eq!(events[0]["account"], json!(1));
        assert_eq!(events[0]["variant"], json!("cn"));
    }

    /// 验收 2：live 是信封、明文已过期、来源 `oauth` → 独立会话照常刷新。
    ///
    /// 网络换成「本机不可达端口」，只验证**确实发出了刷新请求**（计数 +1），绝不碰真实网关。
    #[tokio::test]
    async fn oauth_account_still_refreshes_when_live_is_envelope() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let variant = WbVariant::Cn;

        let account = json!({
            "id": "acc-r6-oauth",
            "uid": "uid-r6-oauth",
            "variant": "cn",
            "credentialSource": "oauth",
            // 明文已过期 → 信封出现时 oauth 账号要自己续期（独立会话）。
            "access_token": "at-expired",
            "refresh_token": "rt-live",
            "expiresAt": 1_700_000_000_000i64,
        });
        seed_accounts(&account);
        write_live_auth_file(
            variant,
            &live_auth_json_values(
                "uid-r6-oauth",
                envelope(),
                envelope(),
                now_ms() - 60_000,
                now_ms() + 7_200_000,
            ),
        );
        override_refresh_url("acc-r6-oauth");

        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let refreshed = refresh_account_token(account).await;
        clear_refresh_url_override();

        assert_eq!(
            refresh_outcome(&refreshed),
            Some(REFRESH_OUTCOME_REFRESHED),
            "oauth 账号必须走改造前的刷新路径"
        );
        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before + 1,
            "必须真的尝试过刷新（连不上是本机端口，不是没发）"
        );
        // 连不上 = 暂时失败：不写「需重新登录」，原凭据原样保留。
        assert!(!has_relogin_marker(&refreshed));
        assert_eq!(refreshed["access_token"], "at-expired");
    }

    // -----------------------------------------------------------------------
    // Q8：单账号「立即续期」的结果投影 + 两支跳过的「不推进时间戳」
    // -----------------------------------------------------------------------

    /// Q8：`refresh_result_meta` 把本次走向（`refreshOutcome`）投给宿主，且不泄露凭据。
    ///
    /// 宿主的两个入口（Tauri `refresh_account_token` / HTTP `api_refresh_token`）共用本函数，
    /// 前端「立即续期」靠它区分「真刷新」与「一条请求都没发」。
    #[test]
    fn refresh_result_meta_projects_outcome() {
        // 真刷新：带 `refreshed`，没有 `refreshSkipped`（跳过字段只在真跳过时出现）。
        let refreshed = refresh_result_meta(&json!({
            "id": "acc-meta-1",
            "access_token": "SECRET",
            "refresh_token": "SECRET2",
            "refresh_outcome": REFRESH_OUTCOME_REFRESHED,
        }));
        assert_eq!(refreshed["refreshOutcome"], json!("refreshed"));
        assert!(
            refreshed.get("refreshSkipped").is_none(),
            "没跳过就不该有跳过标记：{refreshed}"
        );
        assert!(refreshed.get("access_token").is_none(), "不得泄露 token");
        assert!(refreshed.get("refresh_token").is_none(), "不得泄露 token");

        // 跳过 + 抢不到锁：两个字段同时出现（跳过原因与走向是两件事，缺一不可）。
        let skipped = refresh_result_meta(&json!({
            "id": "acc-meta-2",
            "refresh_outcome": REFRESH_OUTCOME_SKIPPED_CREDENTIAL_LOCK,
            "refresh_skipped": REFRESH_SKIPPED_LOCK_BUSY,
        }));
        assert_eq!(
            skipped["refreshOutcome"],
            json!(REFRESH_OUTCOME_SKIPPED_CREDENTIAL_LOCK)
        );
        assert_eq!(skipped["refreshSkipped"], json!(REFRESH_SKIPPED_LOCK_BUSY));

        // 老形态（账号对象不是刷新产出的，没有 outcome）：保持改造前逐字一致，键缺省。
        let plain = refresh_result_meta(&json!({"id": "acc-meta-3"}));
        assert!(
            plain.get("refreshOutcome").is_none(),
            "没有走向就不要凭空造一个：{plain}"
        );
        assert_eq!(plain["needsRelogin"], false);
        assert_eq!(plain["needsReloginConfirmed"], false);
    }

    /// Q8（与 Q9 第 4 条同批）：`kept_plaintext` **不推进任何时间戳**、不算成功。
    ///
    /// 判据不能只看「账号库字节不变」——那只证明没落盘；要证明的是**返回给宿主的对象**
    /// 里三个时间戳一个都没动（`refreshedAt` / `expiresAt` / `refreshExpiresAt`），否则
    /// 前端按 `expiresAt` 展示「有效期至 …」时会显示一个假的新时间。
    #[tokio::test]
    async fn kept_plaintext_does_not_advance_timestamps() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let variant = WbVariant::Cn;

        // 三个时间戳都给固定值：任何推进都能被看见。
        let expires_at = now_ms() + 86_400_000i64;
        let refresh_expires_at = now_ms() + 30 * 86_400_000i64;
        let refreshed_at = now_ms() - 3_600_000i64;
        let account = json!({
            "id": "acc-q8-keep",
            "uid": "uid-q8-keep",
            "variant": "cn",
            "access_token": "at-plain",
            "refresh_token": "rt-plain",
            "expiresAt": expires_at,
            "refreshExpiresAt": refresh_expires_at,
            "refreshedAt": refreshed_at,
        });
        seed_accounts(&account);
        write_live_auth_file(
            variant,
            &live_auth_json_values(
                "uid-q8-keep",
                envelope(),
                envelope(),
                now_ms() - 60_000,
                now_ms() + 7_200_000,
            ),
        );

        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let kept = refresh_account_token(account).await;

        assert_eq!(
            refresh_outcome(&kept),
            Some(REFRESH_OUTCOME_KEPT_PLAINTEXT),
            "live 信封 + 明文有效 → 保留明文"
        );
        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before,
            "保留明文不得发刷新请求"
        );
        for (key, expected) in [
            ("expiresAt", expires_at),
            ("refreshExpiresAt", refresh_expires_at),
            ("refreshedAt", refreshed_at),
        ] {
            assert_eq!(
                kept.get(key).and_then(Value::as_i64),
                Some(expected),
                "`kept_plaintext` 不得推进 `{key}`（推进了就是假成功）：{kept}"
            );
        }
        assert!(!has_relogin_marker(&kept), "保留明文不是失败");
        assert!(
            kept.get("refresh_failed_reason").is_none(),
            "保留明文不是失败，不得写失败原因：{kept}"
        );
        // 投影给宿主时同样是「无需续期」，而不是成功。
        let meta = refresh_result_meta(&kept);
        assert_eq!(
            meta["refreshOutcome"],
            json!(REFRESH_OUTCOME_KEPT_PLAINTEXT)
        );
    }

    /// Q8：`skipped_encrypted` 同样不推进时间戳（信封账号不是坏了，但也没续期）。
    #[tokio::test]
    async fn skipped_encrypted_does_not_advance_timestamps() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let variant = WbVariant::Cn;

        let expires_at = 1_700_000_000_000i64;
        let refresh_expires_at = 1_700_500_000_000i64;
        let refreshed_at = 1_699_000_000_000i64;
        let account = json!({
            "id": "acc-q8-skip",
            "uid": "uid-q8-skip",
            "variant": "cn",
            "credentialSource": "local",
            "access_token": "at-expired",
            "refresh_token": "rt-shared",
            "expiresAt": expires_at,
            "refreshExpiresAt": refresh_expires_at,
            "refreshedAt": refreshed_at,
        });
        seed_accounts(&account);
        write_live_auth_file(
            variant,
            &live_auth_json_values(
                "uid-q8-skip",
                envelope(),
                envelope(),
                now_ms() - 60_000,
                now_ms() + 7_200_000,
            ),
        );

        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let skipped = refresh_account_token(account).await;

        assert_eq!(
            refresh_outcome(&skipped),
            Some(REFRESH_OUTCOME_SKIPPED_ENCRYPTED)
        );
        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before,
            "跳过不得发刷新请求"
        );
        for (key, expected) in [
            ("expiresAt", expires_at),
            ("refreshExpiresAt", refresh_expires_at),
            ("refreshedAt", refreshed_at),
        ] {
            assert_eq!(
                skipped.get(key).and_then(Value::as_i64),
                Some(expected),
                "`skipped_encrypted` 不得推进 `{key}`：{skipped}"
            );
        }
        assert!(
            skipped.get("refresh_failed_reason").is_none(),
            "跳过不是失败，不得写失败原因：{skipped}"
        );
    }

    // -----------------------------------------------------------------------
    // Q24 收口：吊销标记不得被官方重采抹掉，也不得被继承复活
    // -----------------------------------------------------------------------

    /// Q24 的放大器：官方资料重采（自动导入本机登录态）不得抹掉吊销标记与退避计数。
    ///
    /// 现场：账号被服务端吊销 → 标记 + `fail_count = 7` → 本机登录态被重新采集（采集结果
    /// 里永远没有这六个键）→ 标记整条消失 → 下一轮自动续期又拿已吊销的 RT 重放一次，
    /// 退避阶梯从 0 重新开始（实测 9 / 7 / 9 / 9 反复涨）。修法是把六个键纳入
    /// `account::LOCAL_ACCOUNT_FIELDS`，本条用例逐键钉住「重采后还在」。
    #[tokio::test]
    async fn marker_state_survives_recollect() {
        // 守卫跨 await 持有：`WB_SHIFT_HOME` 是进程级变量，放锁后另一个并行用例会改掉它，
        // 本用例就会读到（并写进）对方的沙箱。先拿锁再改 env，顺序不能反。
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let marked = json!({
            "id": "acc-amp-1",
            "uid": "uid-amp-1",
            "variant": "cn",
            "access_token": "at-dead",
            "refresh_token": "rt-dead",
            "expiresAt": 1_700_000_000_000i64,
            "needs_relogin": true,
            "needs_relogin_reason": "续期被拒（code=12153）：invalid_grant",
            "needs_relogin_since": 1_700_000_000_000i64,
            "needs_relogin_fail_count": 7,
            "needs_relogin_last_result": "revoked",
            "needs_relogin_checked_at": 1_700_000_600_000i64,
        });
        crate::modules::account::save_accounts(std::slice::from_ref(&marked))
            .expect("写入沙箱账号库");

        // 重采：只有官方资料与凭据，**一个标记键都不带**（就是放大器的那次写入）。
        let recollected = json!({
            "id": "acc-amp-1",
            "uid": "uid-amp-1",
            "variant": "cn",
            "nickname": "重采后的昵称",
            "access_token": "at-dead",
            "refresh_token": "rt-dead",
            "expiresAt": 1_700_000_000_000i64,
        });
        crate::modules::account::save_collected_account(recollected).expect("重采写回");

        let stored = crate::modules::account::load_accounts();
        assert_eq!(stored.len(), 1);
        let stored = &stored[0];
        assert_eq!(
            stored["nickname"],
            json!("重采后的昵称"),
            "官方资料仍应更新"
        );
        assert!(
            has_relogin_marker(stored),
            "吊销标记被官方重采抹掉了（Q24 放大器回归）：{stored}"
        );
        assert_eq!(
            stored["needs_relogin_fail_count"],
            json!(7),
            "退避计数归零会让下一轮复核从最短冷却起步：{stored}"
        );
        assert_eq!(
            stored["needs_relogin_reason"],
            json!("续期被拒（code=12153）：invalid_grant")
        );
        assert_eq!(
            stored["needs_relogin_since"],
            json!(1_700_000_000_000i64),
            "起始时间必须保留：卡片 tooltip 靠它说「从什么时候开始失效」"
        );
        assert_eq!(
            stored["needs_relogin_checked_at"],
            json!(1_700_000_600_000i64),
            "复核冷却起点必须保留，否则重采一次就等于「从未复核过」"
        );
        assert!(has_confirmed_revocation(stored), "重采后仍是已确认吊销");
    }

    /// Q24：续期成功后标记**不能被继承复活**（issue #190 的形态）。
    ///
    /// 标记已在白名单里（见上一条），所以清标记必须写显式 `null` 而不是删键；删掉的键会在
    /// 同一次 `upsert_account` 的继承阶段被盘上那份旧记录补回来 —— 表现为「换了 Token，
    /// 卡片一直显示需重新登录，自动续期被永久关掉」，且没有任何报错。
    #[tokio::test]
    async fn clear_marker_is_not_resurrected_by_inheritance() {
        // 守卫跨 await 持有：`WB_SHIFT_HOME` 是进程级变量，放锁后另一个并行用例会改掉它，
        // 本用例就会读到（并写进）对方的沙箱。先拿锁再改 env，顺序不能反。
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let marked = json!({
            "id": "acc-norevive",
            "uid": "uid-norevive",
            "variant": "cn",
            "access_token": "at-old",
            "refresh_token": "rt-old",
            "needs_relogin": true,
            "needs_relogin_reason": "续期被拒（code=12153）：invalid_grant",
            "needs_relogin_since": 1_700_000_000_000i64,
            "needs_relogin_fail_count": 3,
            "needs_relogin_last_result": "revoked",
            "needs_relogin_checked_at": 1_700_000_600_000i64,
            "refresh_failed_reason": "续期暂时失败（code=-1）",
        });
        crate::modules::account::save_accounts(std::slice::from_ref(&marked))
            .expect("写入沙箱账号库");

        // 续期成功：清标记（写 null）+ 新凭据，然后按刷新路径回写。
        let mut renewed = marked.clone();
        clear_relogin_marker(&mut renewed);
        renewed["access_token"] = json!("at-new");
        renewed["refresh_token"] = json!("rt-new");
        renewed["refreshedAt"] = json!(now_ms());
        crate::modules::account::upsert_account(&renewed).expect("回写续期结果");

        let stored = crate::modules::account::load_accounts();
        assert_eq!(stored.len(), 1);
        let stored = &stored[0];
        assert_eq!(stored["access_token"], json!("at-new"), "新凭据应当落盘");
        assert_relogin_marker_gone(stored, "续期成功后标记不得被继承复活");
        assert!(
            !has_confirmed_revocation(stored),
            "标记复活会让自动续期被永久关掉（issue #190）：{stored}"
        );
        assert!(
            stored.get("refresh_failed_reason").is_none(),
            "暂时失败的诊断字段仍走删键：{stored}"
        );
        // `null` 哨兵只用于挡继承，不该沉淀到账号库里。
        for key in RELOGIN_FIELDS {
            assert!(
                stored.get(key).is_none(),
                "`{key}` 不该带着 null 落在盘上（继承收尾应已摘除）：{stored}"
            );
        }
    }

    /// 验收 3：live 是信封、明文已过期、来源 `local` → 跳过。
    ///
    /// `local` 与客户端共用 refresh 会话，用库里的旧 RT 去刷会把客户端顶掉；因此
    /// 0 请求 + 账号库逐字节不变 + outcome `skipped_encrypted`。
    #[tokio::test]
    async fn local_account_skips_when_live_is_envelope() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let variant = WbVariant::Cn;

        let account = json!({
            "id": "acc-r6-local",
            "uid": "uid-r6-local",
            "variant": "cn",
            "credentialSource": "local",
            "access_token": "at-expired",
            "refresh_token": "rt-shared",
            "expiresAt": 1_700_000_000_000i64,
        });
        let accounts_before = seed_accounts(&account);
        write_live_auth_file(
            variant,
            &live_auth_json_values(
                "uid-r6-local",
                envelope(),
                envelope(),
                now_ms() - 60_000,
                now_ms() + 7_200_000,
            ),
        );

        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let skipped = refresh_account_token(account).await;

        assert_eq!(
            refresh_outcome(&skipped),
            Some(REFRESH_OUTCOME_SKIPPED_ENCRYPTED),
            "local 账号遇到 live 信封必须跳过（不能抢刷客户端会话）"
        );
        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before,
            "跳过不得发刷新请求"
        );
        assert_eq!(
            std::fs::read(crate::modules::config::accounts_file()).expect("读取账号库"),
            accounts_before,
            "跳过必须逐字节不动账号库"
        );
        assert!(
            !has_relogin_marker(&skipped),
            "跳过不是「需重新登录」：账号本身没被吊销"
        );
        let summary = run_keepalive_now(None).await;
        assert_eq!(summary["accounts"][0]["reason"], "official_client");
        assert_eq!(REFRESH_HTTP_CALLS.load(Ordering::SeqCst), calls_before);
    }

    /// 判不出来源（无 `credentialSource`、`auth_raw` 也不是认证文件形状）时按 `local` 保守处理。
    #[tokio::test]
    async fn unknown_source_is_treated_as_local_when_live_is_envelope() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let variant = WbVariant::Cn;

        let account = json!({
            "id": "acc-r6-unknown",
            "uid": "uid-r6-unknown",
            "variant": "cn",
            "access_token": "at-expired",
            "refresh_token": "rt-shared",
            "expiresAt": 1_700_000_000_000i64,
        });
        seed_accounts(&account);
        write_live_auth_file(
            variant,
            &live_auth_json_values(
                "uid-r6-unknown",
                envelope(),
                envelope(),
                now_ms() - 60_000,
                now_ms() + 7_200_000,
            ),
        );

        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let skipped = refresh_account_token(account).await;
        assert_eq!(
            refresh_outcome(&skipped),
            Some(REFRESH_OUTCOME_SKIPPED_ENCRYPTED)
        );
        assert_eq!(REFRESH_HTTP_CALLS.load(Ordering::SeqCst), calls_before);
    }

    /// 验收 5：`apply_live_credentials` 的防御分支——信封不得覆盖明文字符串。
    ///
    /// 直接调私有函数，模拟「将来新增调用点绕过了 `decide_live_action`」。
    #[test]
    fn apply_live_credentials_refuses_to_overwrite_plaintext_with_envelope() {
        let mut account = json!({
            "id": "acc-r6-guard",
            "access_token": "at-plain",
            "refresh_token": "rt-plain",
            "expiresAt": 1_700_000_000_000i64,
        });
        let before = account.clone();
        let credentials = LiveCredentials {
            access_token: envelope(),
            refresh_token: Some(envelope()),
            expires_at: Some(1_800_000_000_000),
            refreshed_at: Some(1_790_000_000_000),
            refresh_expires_at: Some(1_900_000_000_000),
        };

        apply_live_credentials(&mut account, &credentials);

        assert_eq!(account, before, "防御分支必须一个字段都不写");
        assert_eq!(account["access_token"], "at-plain");
    }

    /// 防御分支不该误伤正常 adopt：live 是明文时照常回填（回归 T01 行为）。
    #[test]
    fn apply_live_credentials_still_applies_plaintext() {
        let mut account = json!({"id": "acc-r6-apply", "access_token": "at-old"});
        let credentials = LiveCredentials {
            access_token: json!("at-new"),
            refresh_token: Some(json!("rt-new")),
            expires_at: Some(1_800_000_000_000),
            refreshed_at: Some(1_790_000_000_000),
            refresh_expires_at: None,
        };

        apply_live_credentials(&mut account, &credentials);

        assert_eq!(account["access_token"], "at-new");
        assert_eq!(account["refresh_token"], "rt-new");
        assert_eq!(account["expiresAt"], json!(1_800_000_000_000i64));
    }

    /// 信封判定的回归：必须同时认 `access_token` 与 `refresh_token` 两个字段。
    #[test]
    fn envelope_detection_covers_both_credential_fields() {
        assert!(has_envelope_credential(
            &json!({"refresh_token": envelope()})
        ));
        assert!(has_envelope_credential(
            &json!({"access_token": envelope()})
        ));
        assert!(!has_envelope_credential(
            &json!({"access_token": "at", "refresh_token": "rt"})
        ));
        assert!(!has_envelope_credential(&json!({})));
    }

    // -----------------------------------------------------------------------
    // R6-02：信封 refresh token 不再被误标「缺少 refresh token」
    // -----------------------------------------------------------------------

    /// 验收 6：信封账号 → 不写 `needs_relogin`、不 upsert、0 请求。
    #[tokio::test]
    async fn envelope_credentials_are_skipped_without_marking_relogin() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();

        let account = json!({
            "id": "acc-r6-envelope",
            "uid": "uid-r6-envelope",
            "variant": "cn",
            "access_token": envelope(),
            "refresh_token": envelope(),
            "expiresAt": 1_700_000_000_000i64,
        });
        let accounts_before = seed_accounts(&account);

        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let skipped = refresh_account_token(account).await;

        assert_eq!(
            refresh_outcome(&skipped),
            Some(REFRESH_OUTCOME_SKIPPED_ENCRYPTED)
        );
        assert_eq!(REFRESH_HTTP_CALLS.load(Ordering::SeqCst), calls_before);
        assert!(
            !has_relogin_marker(&skipped),
            "信封不是「缺少 refresh token」：不得写 needs_relogin"
        );
        assert!(
            skipped.get("needs_relogin_reason").is_none(),
            "更不得写下误导性原因"
        );
        assert_eq!(
            std::fs::read(crate::modules::config::accounts_file()).expect("读取账号库"),
            accounts_before,
            "不得 upsert（账号库逐字节不变）"
        );
    }

    /// 验收 7a：历史误标 + 信封 → 标记被**精确**清除（且真的落盘）。
    #[tokio::test]
    async fn stale_mislabel_is_cleared_for_envelope_accounts() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();

        let mut account = json!({
            "id": "acc-r6-mislabel",
            "uid": "uid-r6-mislabel",
            "variant": "cn",
            "access_token": envelope(),
            "refresh_token": envelope(),
            "expiresAt": 1_700_000_000_000i64,
            "needs_relogin": true,
            "needs_relogin_since": 1_700_000_000_000i64,
            "needs_relogin_fail_count": 7,
            "needs_relogin_last_result": "failed",
        });
        account["needs_relogin_reason"] = json!(MISLABELED_RELOGIN_REASONS[0]);
        seed_accounts(&account);

        let _ = refresh_account_token(account).await;

        let stored = crate::modules::account::load_accounts();
        assert_eq!(stored.len(), 1);
        for key in RELOGIN_FIELDS.iter().chain(TEMPORARY_FIELDS.iter()) {
            assert!(
                stored[0].get(*key).is_none(),
                "历史误标必须连同配套字段一起清掉：`{key}` 仍在"
            );
        }
        // 凭据原样保留：清标记不是「改凭据」。
        assert!(is_envelope(&stored[0], "access_token"));
    }

    /// 验收 7b：同一条误标文案挂在**明文**账号上（真吊销 / 真缺 RT）→ 保留标记。
    #[test]
    fn mislabel_is_kept_for_plaintext_accounts() {
        let mut account = json!({
            "id": "acc-r6-revoked",
            "access_token": "at",
            "refresh_token": "rt",
            "needs_relogin": true,
        });
        account["needs_relogin_reason"] = json!(MISLABELED_RELOGIN_REASONS[0]);

        assert!(
            !clear_mislabeled_relogin(&mut account),
            "明文账号上的「缺少 refresh token」可能是真的，不得清"
        );
        assert!(has_relogin_marker(&account));
        assert_eq!(
            account["needs_relogin_reason"],
            json!(MISLABELED_RELOGIN_REASONS[0])
        );
    }

    /// 验收 7c：原因不是工具生成的那两条（服务端吊销）→ 一律不动。
    #[test]
    fn other_relogin_reasons_are_never_touched() {
        for reason in [
            "续期被拒（code=12153）：invalid_grant: Invalid refresh token",
            // 前缀相同但**不是**逐字相等：不许按「包含」放宽。
            "缺少 refresh token，无法刷新",
            "",
        ] {
            let mut account = json!({
                "access_token": envelope(),
                "refresh_token": envelope(),
                "needs_relogin": true,
                "needs_relogin_reason": reason,
            });
            assert!(
                !clear_mislabeled_relogin(&mut account),
                "只允许清工具生成的两条精确文案，`{reason}` 不得清"
            );
            assert!(has_relogin_marker(&account));
        }
    }

    /// 验收 8：保活汇总里信封账号计 `skipped`，**不计** `failed`，也不写标记。
    #[tokio::test]
    async fn keepalive_counts_envelope_accounts_as_skipped() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();

        let account = json!({
            "id": "acc-r6-keepalive",
            "uid": "uid-r6-keepalive",
            "variant": "cn",
            "access_token": envelope(),
            "refresh_token": envelope(),
            // 已过期 → 无论分片轮到谁都会进入候选（`剩余 < hard_floor` 这条硬兜底恒成立），
            // 因此这个用例不依赖「今天是哪一片」（0.7.5 起出厂阈值是 7 天，不再是 0=全量）。
            "expiresAt": 1_700_000_000_000i64,
        });
        seed_accounts(&account);

        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let summary = run_keepalive_cycle().await;
        let refreshed = summary["refreshed"].as_array().cloned().unwrap_or_default();

        assert_eq!(refreshed.len(), 1, "保活必须扫到该账号：{summary}");
        assert_eq!(
            refreshed[0]["status"], "skipped",
            "信封账号计 skipped（不是 failed）：{summary}"
        );
        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before,
            "保活不得对信封账号发刷新请求"
        );
        let stored = crate::modules::account::load_accounts();
        assert!(!has_relogin_marker(&stored[0]), "不得写「需重新登录」");
    }

    // -----------------------------------------------------------------------
    // R6-06 契约：`__at_rest` 临时副本绝不刷新
    // -----------------------------------------------------------------------

    /// 验收 10：临时副本走 `refresh_account_token` / `ensure_fresh_token` 都是 0 请求、不改库。
    #[tokio::test]
    async fn at_rest_temp_account_is_never_refreshed() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();

        let account = json!({
            "id": "acc-r6-at-rest",
            "uid": "uid-r6-at-rest",
            "variant": "cn",
            // 临时副本的凭据是解密出的明文，且必然「临期」——最容易触发刷新的形态。
            "access_token": "at-decrypted",
            "refresh_token": "rt-decrypted",
            "expiresAt": 1_700_000_000_000i64,
            "__at_rest": true,
        });
        // 账号库里是**去掉标记**的同一账号（临时副本永远不落盘）。
        let accounts_before = seed_accounts(&json!({
            "id": "acc-r6-at-rest",
            "uid": "uid-r6-at-rest",
            "variant": "cn",
            "access_token": "at-decrypted",
            "refresh_token": "rt-decrypted",
            "expiresAt": 1_700_000_000_000i64,
        }));

        assert!(is_at_rest_temp(&account), "标记必须可被守卫读到");

        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let refreshed = refresh_account_token(account.clone()).await;
        assert_eq!(
            refresh_outcome(&refreshed),
            Some(REFRESH_OUTCOME_SKIPPED_AT_REST)
        );

        let ensured = ensure_fresh_token(account, &json!({"lazy_refresh_hours": 24})).await;
        assert_eq!(
            refresh_outcome(&ensured),
            Some(REFRESH_OUTCOME_SKIPPED_AT_REST),
            "ensure_fresh_token 也必须在入口直接返回"
        );

        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before,
            "临时副本绝不允许发刷新请求（会轮换掉客户端的令牌）"
        );
        assert_eq!(
            std::fs::read(crate::modules::config::accounts_file()).expect("读取账号库"),
            accounts_before,
            "临时副本不得写进账号库"
        );
    }

    /// 普通账号不带 `__at_rest`，守卫不得误伤（回归）。
    #[test]
    fn at_rest_guard_ignores_normal_accounts() {
        assert!(!is_at_rest_temp(&json!({"id": "acc"})));
        assert!(!is_at_rest_temp(&json!({"id": "acc", "__at_rest": false})));
        assert!(!is_at_rest_temp(&json!({"id": "acc", "__at_rest": "true"})));
        assert!(is_at_rest_temp(&json!({"id": "acc", "__at_rest": true})));
    }

    // -----------------------------------------------------------------------
    // 并发锁 / 盘上对账 / 冷却闸门 / 401 重试守卫
    // -----------------------------------------------------------------------

    struct RefreshUrlOverrideGuard;

    impl RefreshUrlOverrideGuard {
        fn set(account_id: &str, url: String) -> Self {
            let _ = crate::modules::locks::recover(&REFRESH_URL_OVERRIDE)
                .replace((account_id.to_string(), url));
            Self
        }
    }

    impl Drop for RefreshUrlOverrideGuard {
        fn drop(&mut self) {
            clear_refresh_url_override();
        }
    }

    struct CredentialLockBusyOverrideGuard;

    impl CredentialLockBusyOverrideGuard {
        fn set(account_id: &str) -> Self {
            *crate::modules::locks::recover(&CREDENTIAL_LOCK_BUSY_ACCOUNT_OVERRIDE) =
                Some(account_id.to_string());
            Self
        }
    }

    impl Drop for CredentialLockBusyOverrideGuard {
        fn drop(&mut self) {
            crate::modules::locks::recover(&CREDENTIAL_LOCK_BUSY_ACCOUNT_OVERRIDE).take();
        }
    }

    async fn read_http_request(socket: &mut tokio::net::TcpStream) {
        use tokio::io::AsyncReadExt;
        let mut collected = Vec::with_capacity(1024);
        let mut chunk = [0u8; 1024];
        loop {
            match socket.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    collected.extend_from_slice(&chunk[..n]);
                    if let Some(header_end) = collected
                        .windows(4)
                        .position(|window| window == b"\r\n\r\n")
                    {
                        let headers = String::from_utf8_lossy(&collected[..header_end]);
                        let content_len = headers
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.trim()
                                    .eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        if collected.len() >= header_end + 4 + content_len {
                            break;
                        }
                    }
                }
            }
        }
    }

    async fn spawn_mock_refresh_server(
        responses: Vec<(u16, Value)>,
        delay_ms: u64,
    ) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定本地测试端口");
        let addr = listener.local_addr().expect("读取本地测试端口");
        let url = format!("http://{addr}/v2/plugin/auth/token/refresh");
        let served = Arc::new(AtomicUsize::new(0));
        let served_clone = Arc::clone(&served);
        let handle = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            for (status, body) in responses {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                read_http_request(&mut socket).await;
                if delay_ms > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                }
                served_clone.fetch_add(1, Ordering::SeqCst);
                let payload = serde_json::to_string(&body).expect("序列化 mock 响应");
                let reason = match status {
                    200 => "OK",
                    401 => "Unauthorized",
                    _ => "Error",
                };
                let reply = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        (url, served, handle)
    }

    /// `reconcile_with_stored_account` 全分支矩阵。
    #[test]
    fn reconcile_with_stored_account_matrix() {
        let now = 1_700_000_000_000i64;
        let base_input = json!({
            "id": "acc-rec",
            "access_token": "AT1",
            "refresh_token": "RT1",
            "expiresAt": now + 10_000,
            "refreshedAt": now - 10_000,
        });

        // 1. 盘上不存在 -> Proceed(input)
        assert_eq!(
            reconcile_with_stored_account(&base_input, None, now),
            StoredReconcile::Proceed(base_input.clone())
        );

        // 2. 盘上是加密信封 -> SkipEncrypted(stored)
        let stored_env = json!({
            "id": "acc-rec",
            "access_token": envelope(),
            "refresh_token": envelope(),
        });
        assert_eq!(
            reconcile_with_stored_account(&base_input, Some(stored_env.clone()), now),
            StoredReconcile::SkipEncrypted(stored_env)
        );

        // 3. 盘上无标记且可用 + input 带标记 -> Adopt(stored)
        let marked_input = json!({
            "id": "acc-rec",
            "access_token": "AT1",
            "refresh_token": "RT1",
            "expiresAt": now + 10_000,
            "refreshedAt": now - 10_000,
            "needs_relogin": true,
        });
        let stored_clean = json!({
            "id": "acc-rec",
            "access_token": "AT1",
            "refresh_token": "RT1",
            "expiresAt": now + 10_000,
            "refreshedAt": now - 10_000,
            "note": "disk",
        });
        assert_eq!(
            reconcile_with_stored_account(&marked_input, Some(stored_clean.clone()), now),
            StoredReconcile::Adopt(stored_clean.clone())
        );

        // 3b. 盘上无标记且未过期（即使无 RT）+ input 带标记 -> Adopt(stored)
        let stored_at_only_valid = json!({
            "id": "acc-rec",
            "access_token": "AT-fresh",
            "refresh_token": "",
            "expiresAt": now + 60_000,
        });
        assert_eq!(
            reconcile_with_stored_account(&marked_input, Some(stored_at_only_valid.clone()), now),
            StoredReconcile::Adopt(stored_at_only_valid)
        );

        // 3c. input 缺 RT 而盘上有 RT -> Adopt(stored)
        let no_rt_input = json!({
            "id": "acc-rec",
            "access_token": "AT1",
            "refresh_token": "",
        });
        assert_eq!(
            reconcile_with_stored_account(&no_rt_input, Some(stored_clean.clone()), now),
            StoredReconcile::Adopt(stored_clean.clone())
        );

        // 3d. token 变化且盘上 refreshedAt 更新 -> Adopt(stored)
        let stored_newer_refreshed = json!({
            "id": "acc-rec",
            "access_token": "AT2",
            "refresh_token": "RT2",
            "expiresAt": now + 10_000,
            "refreshedAt": now - 5_000,
        });
        assert_eq!(
            reconcile_with_stored_account(&base_input, Some(stored_newer_refreshed.clone()), now),
            StoredReconcile::Adopt(stored_newer_refreshed)
        );

        // 3e. token 变化且 refreshedAt 相同、盘上 expiresAt 更新 -> Adopt(stored)
        let stored_newer_exp = json!({
            "id": "acc-rec",
            "access_token": "AT2",
            "refresh_token": "RT2",
            "expiresAt": now + 50_000,
            "refreshedAt": now - 10_000,
        });
        assert_eq!(
            reconcile_with_stored_account(&base_input, Some(stored_newer_exp.clone()), now),
            StoredReconcile::Adopt(stored_newer_exp)
        );

        // 4. input 无标记、盘上同对 token 已标 needs_relogin -> AdoptMarked(stored)
        let stored_marked_same = json!({
            "id": "acc-rec",
            "access_token": "AT1",
            "refresh_token": "RT1",
            "expiresAt": now + 10_000,
            "refreshedAt": now - 10_000,
            "needs_relogin": true,
            "needs_relogin_fail_count": 1,
        });
        assert_eq!(
            reconcile_with_stored_account(&base_input, Some(stored_marked_same.clone()), now),
            StoredReconcile::AdoptMarked(stored_marked_same.clone())
        );

        // 4b. input 也带 needs_relogin（例如 verify_relogin 到点重试）-> Proceed(stored)，不走 AdoptMarked
        assert_eq!(
            reconcile_with_stored_account(&marked_input, Some(stored_marked_same.clone()), now),
            StoredReconcile::Proceed(stored_marked_same.clone())
        );

        // 5. Proceed 分支选择规则：同新旧优先取盘上；input 严格更新时保留 input
        assert_eq!(
            reconcile_with_stored_account(&base_input, Some(stored_clean.clone()), now),
            StoredReconcile::Proceed(stored_clean.clone())
        );

        let newer_input = json!({
            "id": "acc-rec",
            "access_token": "AT2",
            "refresh_token": "RT2",
            "expiresAt": now + 20_000,
            "refreshedAt": now,
        });
        assert_eq!(
            reconcile_with_stored_account(&newer_input, Some(stored_clean.clone()), now),
            StoredReconcile::Proceed(newer_input.clone())
        );

        let newer_exp_input = json!({
            "id": "acc-rec",
            "access_token": "AT2",
            "refresh_token": "RT2",
            "expiresAt": now + 30_000,
            "refreshedAt": now - 10_000,
        });
        assert_eq!(
            reconcile_with_stored_account(&newer_exp_input, Some(stored_clean), now),
            StoredReconcile::Proceed(newer_exp_input)
        );

        let stored_without_rt = json!({
            "id": "acc-rec",
            "access_token": "AT1",
            "refresh_token": "",
            "expiresAt": now - 1_000,
            "refreshedAt": now,
        });
        assert_eq!(
            reconcile_with_stored_account(&base_input, Some(stored_without_rt), now),
            StoredReconcile::Proceed(base_input.clone())
        );

        // input 无标记且带不同新 token，而盘上旧 token 带标记 -> 保留 input
        let fresh_diff_input = json!({
            "id": "acc-rec",
            "access_token": "AT-oauth-new",
            "refresh_token": "RT-oauth-new",
        });
        assert_eq!(
            reconcile_with_stored_account(&fresh_diff_input, Some(stored_marked_same), now),
            StoredReconcile::Proceed(fresh_diff_input)
        );
    }

    /// 并发 `refresh_account_token` 同账号只发 1 次 HTTP 请求，两者都拿到 AT2/RT2，盘上保持 RT2。
    #[tokio::test]
    async fn concurrent_refresh_same_account_coalesces_to_single_http_call() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let now = now_ms();

        let account = json!({
            "id": "acc-concurrent",
            "uid": "uid-concurrent",
            "variant": "cn",
            "access_token": "AT1",
            "refresh_token": "RT1",
            "expiresAt": now + 1_000,
            "refreshedAt": now - 100_000,
        });
        seed_accounts(&account);

        let (url, server_calls, server_handle) = spawn_mock_refresh_server(
            vec![
                (
                    200,
                    json!({
                        "code": 0,
                        "data": {
                            "accessToken": "AT2",
                            "refreshToken": "RT2",
                            "expiresIn": 7200
                        }
                    }),
                ),
                (
                    401,
                    json!({
                        "code": 12153,
                        "message": "invalid_grant: Invalid refresh token"
                    }),
                ),
            ],
            30,
        )
        .await;
        let _override_guard = RefreshUrlOverrideGuard::set("acc-concurrent", url);

        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let (r1, r2) = tokio::join!(
            refresh_account_token(account.clone()),
            refresh_account_token(account),
        );
        server_handle.abort();

        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before + 1,
            "同账号并发刷新必须合并成 1 次 HTTP 请求"
        );
        assert_eq!(server_calls.load(Ordering::SeqCst), 1);
        for res in [&r1, &r2] {
            assert_eq!(res["access_token"], "AT2");
            assert_eq!(res["refresh_token"], "RT2");
            assert!(!has_relogin_marker(res));
        }
        let outcomes = [refresh_outcome(&r1), refresh_outcome(&r2)];
        assert!(outcomes.contains(&Some(REFRESH_OUTCOME_REFRESHED)));
        assert!(outcomes.contains(&Some(REFRESH_OUTCOME_ADOPTED)));

        let stored = crate::modules::account::load_accounts();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0]["access_token"], "AT2");
        assert_eq!(stored[0]["refresh_token"], "RT2");
        assert!(!has_relogin_marker(&stored[0]));
        assert!(stored[0].get(REFRESH_OUTCOME_FIELD).is_none());
    }

    /// 并发 `refresh_account_token` 遇到 12153 吊销时只打 1 次接口，后进者直接采信已标记录。
    #[tokio::test]
    async fn concurrent_refresh_revoked_adopts_marked_without_duplicate_call() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let now = now_ms();

        let account = json!({
            "id": "acc-concurrent-revoked",
            "uid": "uid-concurrent-revoked",
            "variant": "cn",
            "access_token": "AT1",
            "refresh_token": "RT1",
            "expiresAt": now + 1_000,
            "refreshedAt": now - 100_000,
        });
        seed_accounts(&account);

        let (url, server_calls, server_handle) = spawn_mock_refresh_server(
            vec![
                (
                    401,
                    json!({
                        "code": 12153,
                        "message": "invalid_grant: Invalid refresh token"
                    }),
                ),
                (
                    401,
                    json!({
                        "code": 12153,
                        "message": "duplicate call should not happen"
                    }),
                ),
            ],
            30,
        )
        .await;
        let _override_guard = RefreshUrlOverrideGuard::set("acc-concurrent-revoked", url);

        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let (r1, r2) = tokio::join!(
            refresh_account_token(account.clone()),
            refresh_account_token(account),
        );
        server_handle.abort();

        assert_eq!(REFRESH_HTTP_CALLS.load(Ordering::SeqCst), calls_before + 1);
        assert_eq!(server_calls.load(Ordering::SeqCst), 1);
        for res in [&r1, &r2] {
            assert!(has_relogin_marker(res));
            assert_eq!(res["needs_relogin_fail_count"], json!(1));
            assert_eq!(refresh_outcome(res), Some(REFRESH_OUTCOME_REFRESHED));
        }

        let stored = crate::modules::account::load_accounts();
        assert_eq!(stored.len(), 1);
        assert!(has_relogin_marker(&stored[0]));
        assert_eq!(stored[0]["needs_relogin_fail_count"], json!(1));
    }

    #[tokio::test]
    async fn confirmed_revocation_requires_a_new_login_across_refresh_entrypoints() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let id = "confirmed-revoked";
        let mut account = refresh_fixture(
            id,
            &uuid::Uuid::new_v4().simple().to_string(),
            &uuid::Uuid::new_v4().simple().to_string(),
        );
        let reason = refresh_failure_reason(
            RefreshFailure::Revoked,
            &json!({"code": 12153, "message": "invalid_grant: refresh token revoked"}),
        );
        mark_relogin_required(&mut account, reason);
        account["needs_relogin_checked_at"] = json!(now_ms() - DAY_MS);
        let before = seed_accounts(&account);
        override_refresh_url(id);
        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);

        let _ = verify_relogin(id).await;
        let _ =
            ensure_fresh_token_with_trigger(account.clone(), &json!({}), RefreshTrigger::Travel)
                .await;
        let _ = refresh_after_unauthorized(account.clone(), RefreshTrigger::Credits).await;
        let _ = refresh_account_token(account).await;
        clear_refresh_url_override();

        assert_eq!(REFRESH_HTTP_CALLS.load(Ordering::SeqCst) - calls_before, 0);
        assert!(
            std::fs::read(crate::modules::config::accounts_file()).expect("读回沙箱账号库")
                == before
        );
    }

    /// 传入快照缺 RT 时先查盘上记录：信封走跳过，有 RT 则用盘上记录继续刷新，均缺才标重登。
    #[tokio::test]
    async fn refresh_missing_rt_checks_disk_before_marking_relogin() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let now = now_ms();

        // 1. 盘上是加密信封 -> 跳过且不写 needs_relogin
        let disk_env = json!({
            "id": "acc-empty-rt-env",
            "uid": "uid-empty-rt-env",
            "variant": "cn",
            "access_token": envelope(),
            "refresh_token": envelope(),
        });
        seed_accounts(&disk_env);
        let stale_empty = json!({
            "id": "acc-empty-rt-env",
            "uid": "uid-empty-rt-env",
            "variant": "cn",
            "access_token": "AT1",
            "refresh_token": "",
        });
        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let res_env = refresh_account_token(stale_empty).await;
        assert_eq!(
            refresh_outcome(&res_env),
            Some(REFRESH_OUTCOME_SKIPPED_ENCRYPTED)
        );
        assert!(!has_relogin_marker(&res_env));
        assert_eq!(REFRESH_HTTP_CALLS.load(Ordering::SeqCst), calls_before);

        // 2. 盘上有可用 RT -> 用盘上记录继续刷新成功
        let disk_valid = json!({
            "id": "acc-empty-rt-recover",
            "uid": "uid-empty-rt-recover",
            "variant": "cn",
            "access_token": "AT1",
            "refresh_token": "RT-disk",
            "expiresAt": now + 1_000,
        });
        seed_accounts(&disk_valid);
        let (url, _, server_handle) = spawn_mock_refresh_server(
            vec![(
                200,
                json!({
                    "code": 0,
                    "data": {
                        "accessToken": "AT2",
                        "refreshToken": "RT2",
                        "expiresIn": 7200
                    }
                }),
            )],
            0,
        )
        .await;
        let _override_guard = RefreshUrlOverrideGuard::set("acc-empty-rt-recover", url);
        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let res_recover = refresh_account_token(json!({
            "id": "acc-empty-rt-recover",
            "uid": "uid-empty-rt-recover",
            "variant": "cn",
            "access_token": "AT1",
            "refresh_token": "",
        }))
        .await;
        server_handle.abort();
        assert_eq!(REFRESH_HTTP_CALLS.load(Ordering::SeqCst), calls_before + 1);
        assert_eq!(res_recover["access_token"], "AT2");
        assert_eq!(res_recover["refresh_token"], "RT2");
        assert!(!has_relogin_marker(&res_recover));

        // 3. 盘上同样缺 RT -> 写入「缺少 refresh token」标记
        let disk_missing = json!({
            "id": "acc-both-missing-rt",
            "uid": "uid-both-missing-rt",
            "variant": "cn",
            "access_token": "AT1",
            "refresh_token": "",
        });
        seed_accounts(&disk_missing);
        let res_missing = refresh_account_token(disk_missing).await;
        assert!(has_relogin_marker(&res_missing));
        assert_eq!(
            res_missing["needs_relogin_reason"],
            json!(MISLABELED_RELOGIN_REASONS[0])
        );
    }

    /// `should_retry_refresh_on_unauthorized` + `ensure_fresh_token` 遵守冷却窗口并在退避过期后允许重试。
    #[tokio::test]
    async fn cooldown_gate_and_401_retry_predicate_respect_backoff() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let now = now_ms();
        let cfg = json!({"lazy_refresh_hours": 24});

        // 1. 守卫纯逻辑与盘上记录检查
        assert!(!should_retry_refresh_on_unauthorized(&json!({
            "id": "acc-retry-guard",
            "access_token": "AT1",
            "refresh_token": "RT1",
            "__at_rest": true,
        })));
        assert!(!should_retry_refresh_on_unauthorized(&json!({
            "id": "acc-retry-guard",
            "access_token": envelope(),
            "refresh_token": "RT1",
        })));
        assert!(!should_retry_refresh_on_unauthorized(&json!({
            "id": "acc-retry-guard",
            "access_token": "AT1",
            "refresh_token": "",
        })));
        assert!(!should_retry_refresh_on_unauthorized(&json!({
            "id": "acc-retry-guard",
            "access_token": "AT1",
            "refresh_token": "RT1",
            "needs_relogin": true,
            "needs_relogin_fail_count": 1,
            "needs_relogin_checked_at": now - 10_000,
        })));
        assert!(!should_retry_refresh_on_unauthorized(&json!({
            "id": "acc-retry-guard",
            "access_token": "AT1",
            "refresh_token": "RT1",
            "needs_relogin": true,
            "needs_relogin_fail_count": 2,
            "needs_relogin_checked_at": now - 60_000,
        })));
        assert!(should_retry_refresh_on_unauthorized(&json!({
            "id": "acc-retry-guard",
            "access_token": "AT1",
            "refresh_token": "RT1",
            "needs_relogin": true,
            "needs_relogin_fail_count": 1,
            "needs_relogin_checked_at": now - 120_000,
        })));

        // 内存快照无标记，但盘上记录处于冷却窗口内 -> 拒绝 401 重试
        seed_accounts(&json!({
            "id": "acc-disk-cooling",
            "uid": "uid-disk-cooling",
            "variant": "cn",
            "access_token": "AT1",
            "refresh_token": "RT1",
            "expiresAt": now - 1_000,
            "needs_relogin": true,
            "needs_relogin_fail_count": 1,
            "needs_relogin_checked_at": now - 10_000,
        }));
        let unmarked_snap = json!({
            "id": "acc-disk-cooling",
            "uid": "uid-disk-cooling",
            "variant": "cn",
            "access_token": "AT1",
            "refresh_token": "RT1",
            "expiresAt": now - 1_000,
        });
        assert!(!should_retry_refresh_on_unauthorized(&unmarked_snap));

        // 盘上冷却期内调用 ensure_fresh_token -> 0 HTTP 请求
        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let cooling_res = ensure_fresh_token(unmarked_snap.clone(), &cfg).await;
        assert_eq!(REFRESH_HTTP_CALLS.load(Ordering::SeqCst), calls_before);
        assert!(has_relogin_marker(&cooling_res));

        // 盘上已有未过期（28 天）新凭据而输入快照过期 -> ensure_fresh_token 对账采信，0 请求
        seed_accounts(&json!({
            "id": "acc-disk-fresh",
            "uid": "uid-disk-fresh",
            "variant": "cn",
            "access_token": "AT2",
            "refresh_token": "RT2",
            "expiresAt": now + 28 * 24 * 3600 * 1000i64,
            "refreshedAt": now - 1_000,
        }));
        let stale_snap = json!({
            "id": "acc-disk-fresh",
            "uid": "uid-disk-fresh",
            "variant": "cn",
            "access_token": "AT1",
            "refresh_token": "RT1",
            "expiresAt": now - 10_000,
            "refreshedAt": now - 100_000,
        });
        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let adopted_res = ensure_fresh_token(stale_snap, &cfg).await;
        assert_eq!(REFRESH_HTTP_CALLS.load(Ordering::SeqCst), calls_before);
        assert_eq!(adopted_res["access_token"], "AT2");
        assert_eq!(adopted_res["refresh_token"], "RT2");

        // 冷却窗口过期后：should_retry_refresh_on_unauthorized 为 true 且 ensure_fresh_token 允许重试并自愈
        let expired_backoff_account = json!({
            "id": "acc-backoff-expired",
            "uid": "uid-backoff-expired",
            "variant": "cn",
            "access_token": "AT1",
            "refresh_token": "RT1",
            "expiresAt": now - 1_000,
            "refreshedAt": now - 200_000,
            "needs_relogin": true,
            "needs_relogin_fail_count": 1,
            "needs_relogin_checked_at": now - 120_000,
        });
        seed_accounts(&expired_backoff_account);
        assert!(should_retry_refresh_on_unauthorized(
            &expired_backoff_account
        ));

        let (url, server_calls, server_handle) = spawn_mock_refresh_server(
            vec![(
                200,
                json!({
                    "code": 0,
                    "data": {
                        "accessToken": "AT2",
                        "refreshToken": "RT2",
                        "expiresIn": 28 * 24 * 3600
                    }
                }),
            )],
            0,
        )
        .await;
        let _override_guard = RefreshUrlOverrideGuard::set("acc-backoff-expired", url);
        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let recovered = ensure_fresh_token(expired_backoff_account, &cfg).await;
        server_handle.abort();

        assert_eq!(REFRESH_HTTP_CALLS.load(Ordering::SeqCst), calls_before + 1);
        assert_eq!(server_calls.load(Ordering::SeqCst), 1);
        assert_eq!(recovered["access_token"], "AT2");
        assert_eq!(recovered["refresh_token"], "RT2");
        assert!(!has_relogin_marker(&recovered));
        let stored = crate::modules::account::find_account("acc-backoff-expired")
            .expect("自愈后盘上记录必须存在");
        assert_eq!(stored["access_token"], "AT2");
        assert_eq!(stored["refresh_token"], "RT2");
        assert!(!has_relogin_marker(&stored));

        // 内存明文、盘上已成加密信封 -> 拒绝 401 重试
        seed_accounts(&json!({
            "id": "acc-disk-envelope",
            "uid": "uid-disk-envelope",
            "variant": "cn",
            "access_token": envelope(),
            "refresh_token": envelope(),
        }));
        assert!(!should_retry_refresh_on_unauthorized(&json!({
            "id": "acc-disk-envelope",
            "uid": "uid-disk-envelope",
            "variant": "cn",
            "access_token": "AT1",
            "refresh_token": "RT1",
        })));

        // 默认 24h 惰性刷新窗口保持不变：剩余 25h 不刷新，剩余 23h 才刷新
        let fresh_25h = json!({
            "id": "acc-window-25h",
            "uid": "uid-window-25h",
            "variant": "cn",
            "access_token": "AT1",
            "refresh_token": "RT1",
            "expiresAt": now + 25 * 3600 * 1000,
        });
        seed_accounts(&fresh_25h);
        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let kept_25h = ensure_fresh_token(fresh_25h, &cfg).await;
        assert_eq!(REFRESH_HTTP_CALLS.load(Ordering::SeqCst), calls_before);
        assert_eq!(kept_25h["access_token"], "AT1");
    }

    // -----------------------------------------------------------------------
    // 保活策略：阈值 / 比例兜底 / 分片 / 抖动（纯函数，不碰 IO）
    // -----------------------------------------------------------------------

    /// 构造只含保活两字段的配置（其余键与判定无关）。
    fn keepalive_cfg(days: i64, shard_days: i64) -> Value {
        json!({
            "keepalive_days": days,
            "keepalive_max_idle_hours": 720,
            "keepalive_shard_days": shard_days,
            "keepalive_policy_version": 2,
        })
    }

    /// 固定时钟：2023-11-14T22:13:20Z（`/86400000 % 7 == 5`，分片用例靠它固定「今天」）。
    const KEEPALIVE_NOW: i64 = 1_700_000_000_000;

    /// 28 天寿命 + 指定剩余时间的账号（`refreshedAt` 由寿命反推）。
    fn account_with_remaining(remaining_ms: i64, lifetime_ms: i64) -> Value {
        let expires_at = KEEPALIVE_NOW + remaining_ms;
        json!({
            "expiresAt": expires_at,
            "refreshedAt": expires_at - lifetime_ms,
        })
    }

    #[test]
    fn keepalive_idle_window_covers_long_lived_accounts_and_ignores_shards() {
        let cfg = json!({
            "keepalive_days": 7,
            "keepalive_max_idle_hours": 12,
            "keepalive_shard_days": 7,
            "keepalive_policy_version": 3,
        });
        let idle_13h = json!({
            "id": "acc-1",
            "expiresAt": KEEPALIVE_NOW + 27 * DAY_MS,
            "refreshedAt": KEEPALIVE_NOW - 13 * HOUR_MS,
        });
        let idle_1h = json!({
            "id": "acc-1",
            "expiresAt": KEEPALIVE_NOW + 27 * DAY_MS,
            "refreshedAt": KEEPALIVE_NOW - HOUR_MS,
        });

        assert!(keepalive_should_process(&idle_13h, &cfg, KEEPALIVE_NOW));
        assert!(!keepalive_should_process(&idle_1h, &cfg, KEEPALIVE_NOW));
        assert!(keepalive_should_process(
            &json!({
                "expiresAt": KEEPALIVE_NOW + 27 * DAY_MS,
                "createdAt": KEEPALIVE_NOW - 13 * HOUR_MS,
            }),
            &cfg,
            KEEPALIVE_NOW,
        ));
        assert!(keepalive_should_process(&json!({}), &cfg, KEEPALIVE_NOW));
        assert_ne!(
            keepalive_shard("acc-1", 7),
            keepalive_today_shard(KEEPALIVE_NOW, 7)
        );

        let near_expiration = json!({
            "id": "acc-1",
            "expiresAt": KEEPALIVE_NOW + 10 * 60_000,
            "refreshedAt": KEEPALIVE_NOW - HOUR_MS,
        });
        assert!(keepalive_is_due(&near_expiration, &cfg, KEEPALIVE_NOW));

        let disabled = json!({
            "keepalive_days": 0,
            "keepalive_max_idle_hours": 12,
            "keepalive_policy_version": 2,
        });
        assert!(!keepalive_is_due(&idle_13h, &disabled, KEEPALIVE_NOW));
        assert!(!keepalive_should_process(
            &idle_13h,
            &disabled,
            KEEPALIVE_NOW
        ));
        assert!(!keepalive_should_process(
            &near_expiration,
            &disabled,
            KEEPALIVE_NOW
        ));

        assert_eq!(
            keepalive_idle_threshold_ms(&json!({"keepalive_max_idle_hours": 0})),
            HOUR_MS
        );
        assert_eq!(
            keepalive_idle_threshold_ms(&json!({"keepalive_max_idle_hours": 9999})),
            720 * HOUR_MS
        );
        println!("expires=+27d renewed=-13h process=true (other shard); renewed=-1h process=false; created=-13h process=true; missing timestamps process=true; explicit disabled process=false");
    }

    #[test]
    fn keepalive_overdue_alerts_use_idle_threshold_and_skip_relogin_accounts() {
        let cfg = json!({
            "keepalive_days": 7,
            "keepalive_max_idle_hours": 12,
            "keepalive_policy_version": 3,
        });
        let accounts = vec![
            json!({
                "refreshedAt": KEEPALIVE_NOW - 25 * HOUR_MS,
            }),
            json!({
                "refreshedAt": KEEPALIVE_NOW - 23 * HOUR_MS,
            }),
            json!({
                "refreshedAt": KEEPALIVE_NOW - 48 * HOUR_MS,
                "needs_relogin": true,
            }),
            json!({}),
        ];
        let alerts = keepalive_overdue_accounts(&accounts, &cfg, KEEPALIVE_NOW);
        assert_eq!(alerts.len(), 2);
        assert_eq!(alerts[0]["account"], json!(1));
        assert_eq!(alerts[0]["hours"], json!(25));
        assert_eq!(alerts[0]["thresholdHours"], json!(24));
        assert_eq!(alerts[1]["account"], json!(4));
        assert!(alerts[1]["hours"].is_null());

        let disabled = json!({
            "keepalive_days": 0,
            "keepalive_policy_version": 2,
            "keepalive_max_idle_hours": 12,
        });
        assert!(keepalive_overdue_accounts(&accounts, &disabled, KEEPALIVE_NOW).is_empty());

        let short = json!({
            "keepalive_days": 7,
            "keepalive_policy_version": 3,
            "keepalive_max_idle_hours": 1,
        });
        assert_eq!(
            keepalive_overdue_accounts(&accounts[..1], &short, KEEPALIVE_NOW)[0]["thresholdHours"],
            json!(6)
        );
    }

    /// 阈值矩阵：N 天内才轮换；N=0 是「关闭」，不再全量。
    #[test]
    fn keepalive_threshold_matrix() {
        const DAYS_28: i64 = 28 * DAY_MS;
        let cfg = keepalive_cfg(7, 7);

        // 剩余 20 天（寿命 28 天 → 比例兜底 7 天，min 仍是 7 天）→ 不动。
        assert!(
            !keepalive_is_due(
                &account_with_remaining(20 * DAY_MS, DAYS_28),
                &cfg,
                KEEPALIVE_NOW
            ),
            "剩余 20 天远大于 7 天阈值，不得进入候选"
        );
        // 剩余 6 天 → 进入候选。
        assert!(keepalive_is_due(
            &account_with_remaining(6 * DAY_MS, DAYS_28),
            &cfg,
            KEEPALIVE_NOW
        ));
        // 已过期 → 必然进入候选。
        assert!(keepalive_is_due(
            &account_with_remaining(-DAY_MS, DAYS_28),
            &cfg,
            KEEPALIVE_NOW
        ));
        // `expiresAt` 缺失 → 算不出到期时间，按「该续期」处理（与改造前一致）。
        assert!(keepalive_is_due(
            &json!({"refreshedAt": KEEPALIVE_NOW}),
            &cfg,
            KEEPALIVE_NOW
        ));

        // N=0 = 关闭后台保活：连「已过期」都不进候选（惰性续期与 401 重试另有入口）。
        let disabled = keepalive_cfg(0, 7);
        for remaining in [20 * DAY_MS, 6 * DAY_MS, -DAY_MS] {
            assert!(
                !keepalive_is_due(
                    &account_with_remaining(remaining, DAYS_28),
                    &disabled,
                    KEEPALIVE_NOW
                ),
                "keepalive_days=0 必须关闭主动保活（remaining={remaining}）"
            );
        }
        assert!(!keepalive_is_due(&json!({}), &disabled, KEEPALIVE_NOW));

        // 缺字段的配置按出厂默认 7 天（生产路径上 `load_checkin_config` 总会补齐）。
        assert!(keepalive_is_due(
            &account_with_remaining(6 * DAY_MS, DAYS_28),
            &json!({}),
            KEEPALIVE_NOW
        ));
    }

    /// 比例兜底：短寿命档位的阈值自动缩到寿命的 25%，既不「永远 due」也不「永远不 due」。
    #[test]
    fn keepalive_lifetime_ratio_backstop() {
        // 寿命 2 小时 → 阈值 30 分钟。
        assert_eq!(
            keepalive_effective_threshold_ms(7, Some(2 * 3600 * 1000)),
            30 * 60 * 1000
        );
        // 剩余 90 分钟 > 30 分钟 → 不轮换（若没有比例兜底，7 天阈值会让它恒为 due）。
        let cfg = keepalive_cfg(7, 7);
        let lifetime = 2 * 3600 * 1000;
        assert!(!keepalive_is_due(
            &account_with_remaining(90 * 60 * 1000, lifetime),
            &cfg,
            KEEPALIVE_NOW
        ));
        // 剩余 20 分钟 < 30 分钟 → 轮换。
        assert!(keepalive_is_due(
            &account_with_remaining(20 * 60 * 1000, lifetime),
            &cfg,
            KEEPALIVE_NOW
        ));

        // 寿命 28 天时退化成 N 天阈值本身（比例兜底不放大阈值）。
        assert_eq!(
            keepalive_effective_threshold_ms(7, Some(28 * DAY_MS)),
            7 * DAY_MS
        );
        // `refreshedAt` 缺失：只认 N 天，不做比例兜底。
        assert_eq!(keepalive_effective_threshold_ms(7, None), 7 * DAY_MS);
        // 寿命 0 / 负值同样视为算不出寿命。
        assert_eq!(keepalive_effective_threshold_ms(7, Some(0)), 7 * DAY_MS);
        // N=0 恒为关闭，比例兜底不得把它变成正数。
        assert_eq!(
            keepalive_effective_threshold_ms(0, Some(2 * 3600 * 1000)),
            0
        );
        assert_eq!(keepalive_effective_threshold_ms(-3, None), 0);
    }

    /// 分片：同一 id 稳定、7 个分片铺满、`shard_match` 与 `hard_floor` 两条分支各覆盖一次。
    #[test]
    fn keepalive_sharding_spreads_and_has_hard_floor() {
        // 稳定可复现：换版本、换机器都必须是同一个分片（FNV-1a 固定常量）。
        assert_eq!(keepalive_shard("acc-0", 7), 5);
        assert_eq!(keepalive_shard("acc-0", 7), 5);
        assert_eq!(keepalive_shard("acc-1", 7), 2);

        // 7 个 id 在 7 个分片上正好各占一个（构造的分布，锁住哈希实现）。
        let shards: Vec<u32> = [
            "acc-0", "acc-1", "acc-2", "acc-3", "acc-4", "acc-6", "acc-7",
        ]
        .iter()
        .map(|id| keepalive_shard(id, 7))
        .collect();
        assert_eq!(shards, vec![5, 2, 4, 1, 0, 6, 3]);

        // 分片数退化情形绝不除零。
        assert_eq!(keepalive_shard("acc-0", 0), 0);
        assert_eq!(keepalive_shard("acc-0", 1), 0);

        // 当天分片：`now / 86400000 % shards`。
        assert_eq!(keepalive_today_shard(KEEPALIVE_NOW, 7), 5);
        assert_eq!(keepalive_today_shard(KEEPALIVE_NOW + DAY_MS, 7), 6);
        assert_eq!(keepalive_today_shard(KEEPALIVE_NOW, 0), 0);

        // 配置里的分片数收敛到 1–30。
        assert_eq!(keepalive_shard_count(&keepalive_cfg(7, 7)), 7);
        assert_eq!(keepalive_shard_count(&json!({})), 7);
        assert_eq!(keepalive_shard_count(&keepalive_cfg(7, 0)), 1);
        assert_eq!(keepalive_shard_count(&keepalive_cfg(7, -5)), 1);
        assert_eq!(keepalive_shard_count(&keepalive_cfg(7, 999)), 30);

        // 分支一：due + 分片正好命中「今天」→ 处理（acc-0 的分片 == 今天的分片 5）。
        let cfg = keepalive_cfg(7, 7);
        let on_shard = json!({
            "id": "acc-0",
            "expiresAt": KEEPALIVE_NOW + 6 * DAY_MS,
            "refreshedAt": KEEPALIVE_NOW + 6 * DAY_MS - 28 * DAY_MS,
        });
        assert!(keepalive_should_process(&on_shard, &cfg, KEEPALIVE_NOW));

        // 分支二：due 但分片不是今天 → 本轮不动（剩余 6 天，硬兜底 3 天没触发）。
        let off_shard = json!({
            "id": "acc-1",
            "expiresAt": KEEPALIVE_NOW + 6 * DAY_MS,
            "refreshedAt": KEEPALIVE_NOW + 6 * DAY_MS - 28 * DAY_MS,
        });
        assert!(!keepalive_should_process(&off_shard, &cfg, KEEPALIVE_NOW));

        // 分支三：分片不匹配但剩余不足硬兜底 3 天 → 仍然处理（应用多日未启动的保险）。
        let urgent = json!({
            "id": "acc-1",
            "expiresAt": KEEPALIVE_NOW + DAY_MS,
            "refreshedAt": KEEPALIVE_NOW + DAY_MS - 28 * DAY_MS,
        });
        assert!(keepalive_should_process(&urgent, &cfg, KEEPALIVE_NOW));

        // 阈值没到 → 连分片都不看（剩余 20 天且分片命中今天也不处理）。
        let not_due = json!({
            "id": "acc-0",
            "expiresAt": KEEPALIVE_NOW + 20 * DAY_MS,
            "refreshedAt": KEEPALIVE_NOW + 20 * DAY_MS - 28 * DAY_MS,
        });
        assert!(!keepalive_should_process(&not_due, &cfg, KEEPALIVE_NOW));

        // 分片数 = 1：每天都是同一个分片，等价于关闭分片（阈值仍然生效）。
        let single = keepalive_cfg(7, 1);
        assert!(keepalive_should_process(&off_shard, &single, KEEPALIVE_NOW));

        // `expiresAt` 缺失：永远 due，但**只按分片**摊开。7 个 id 铺满 7 个分片，
        // 所以「今天」只有分片 5 的那个账号被处理（否则这批账号每轮都被全量轮换）。
        let no_expiry: Vec<Value> = [
            "acc-0", "acc-1", "acc-2", "acc-3", "acc-4", "acc-6", "acc-7",
        ]
        .iter()
        .map(|id| json!({"id": id, "refreshedAt": KEEPALIVE_NOW}))
        .collect();
        let processed: Vec<&Value> = no_expiry
            .iter()
            .filter(|acc| keepalive_should_process(acc, &cfg, KEEPALIVE_NOW))
            .collect();
        assert_eq!(processed.len(), 1, "无 expiresAt 的账号也必须摊到某一天");
        assert_eq!(processed[0]["id"], "acc-0");
    }

    /// 账号之间的抖动：同 seed 确定、落在 `[min, max]`、`min == max` 退化。
    #[test]
    fn keepalive_jitter_is_deterministic_and_bounded() {
        // 同 seed 同结果（生产路径只 sleep 一次，纯函数必须可断言）。
        assert_eq!(
            jitter_delay_ms(42, 500, 3_000),
            jitter_delay_ms(42, 500, 3_000)
        );
        // 大量 seed 都落在区间内（含两端）。
        for seed in 0..2_000u64 {
            for (min, max) in [(500u64, 3_000u64), (0, 120_000), (0, 0), (7, 7)] {
                let value = jitter_delay_ms(seed, min, max);
                assert!(
                    value >= min && value <= max,
                    "seed={seed} min={min} max={max} value={value}"
                );
            }
        }
        // 退化：min == max 直接返回该值（不消耗哈希）。
        assert_eq!(jitter_delay_ms(0, 1_500, 1_500), 1_500);
        assert_eq!(jitter_delay_ms(u64::MAX, 0, 0), 0);
        // 参数写反也按区间处理，不 panic、不越界。
        assert_eq!(jitter_delay_ms(9, 100, 100), 100);
        assert!((5..=10).contains(&jitter_delay_ms(9, 10, 5)));

        // 实际用于账号间隔的抖动落在 500–3000ms。
        for seed in [0u64, 1, 2, 99, u64::MAX] {
            // Q20：账号间抖动改由配置驱动，缺省区间仍是 500–3000ms。
            let account = keepalive_account_delay_ms(&json!({}), seed);
            assert!((500..=3_000).contains(&account), "seed={seed} {account}");
        }
    }

    /// 保活整体：**未到期的账号零请求，到期的账号照常发一次**。
    ///
    /// 走真实的 `run_keepalive_cycle`（沙箱账号库 + 沙箱家目录）。两个账号构成对照：
    /// - 未到期（剩余 20 天 / 阈值 7 天）→ 必须**既不进候选、也不打接口**；
    /// - 阳性对照（剩余 2 天 < 硬兜底 3 天）→ 必须处理，**且与「今天轮到哪一片」无关**。
    ///
    /// 为什么必须有阳性对照：只断言「零请求」会在判据被改成恒 `false` 时依然绿（QA 抓到的
    /// 假绿）。这里先直接断言 `keepalive_is_due` 为假（证明用例不是靠分片没命中才过），
    /// 再断言阳性对照真的产生了一次请求，两者共同锁住「筛的是到期，不是分片」。
    #[tokio::test]
    async fn keepalive_cycle_only_touches_due_accounts() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let now = now_ms();
        crate::modules::config::save_checkin_config(&json!({
            "keepalive_max_idle_hours": 720,
        }))
        .expect("设置 30 天闲置窗口，隔离到期阈值用例");
        // 与 `run_keepalive_cycle` 内部读到的是同一份配置（出厂 7 天阈值 / 7 个分片）。
        let cfg = load_checkin_config();

        // 剩余 20 天、寿命 28 天 → 阈值 7 天，远未到期。
        let not_due = json!({
            "id": "acc-keepalive-not-due",
            "uid": "uid-keepalive-not-due",
            "variant": "cn",
            "access_token": "at-not-due",
            "refresh_token": "rt-not-due",
            "expiresAt": now + 20 * DAY_MS,
            "refreshedAt": now - 3_600_000,
        });
        // 阳性对照：剩余 2 天 → 命中「剩余 < min(effective, 3 天)」硬兜底，不受分片影响。
        let urgent = json!({
            "id": "acc-keepalive-urgent",
            "uid": "uid-keepalive-urgent",
            "variant": "cn",
            "access_token": "at-urgent",
            "refresh_token": "rt-urgent",
            "expiresAt": now + 2 * DAY_MS,
            "refreshedAt": now + 2 * DAY_MS - 28 * DAY_MS,
        });
        crate::modules::account::save_accounts(&[not_due.clone(), urgent.clone()])
            .expect("写入沙箱账号库");

        // 判据自证：未到期的那个是「阈值没过」，不是「分片没命中」。
        assert!(
            !keepalive_is_due(&not_due, &cfg, now),
            "夹具必须落在阈值之外（出厂 7 天）"
        );
        assert!(!keepalive_should_process(&not_due, &cfg, now));
        assert!(
            keepalive_should_process(&urgent, &cfg, now),
            "剩余不足硬兜底 3 天必须处理，与今天是哪一片无关"
        );

        override_refresh_url("acc-keepalive-urgent");
        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let summary = run_keepalive_cycle().await;
        clear_refresh_url_override();

        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before + 1,
            "只有硬兜底那个账号该打接口（未到期的零请求）：{summary}"
        );
        assert_eq!(summary["checked"], 2, "{summary}");
        assert_eq!(
            summary["refreshed"].as_array().map(Vec::len),
            Some(1),
            "候选只能是到期的那个账号：{summary}"
        );

        // 未到期的账号一个字段都不许被动过（也没有任何失败诊断）。
        let stored = crate::modules::account::find_account("acc-keepalive-not-due")
            .expect("未到期账号必须还在库里");
        assert_eq!(stored["access_token"], "at-not-due");
        assert!(
            stored.get("refresh_failed_at").is_none(),
            "未到期账号不该被碰到：{stored}"
        );
        // 阳性对照确实尝试过刷新（本机不可达端口 → 暂时失败，不是「没发」）。
        let urgent_stored = crate::modules::account::find_account("acc-keepalive-urgent")
            .expect("阳性对照必须还在库里");
        assert!(
            urgent_stored
                .get("refresh_failed_at")
                .is_some_and(|value| value.is_i64()),
            "到期的账号必须真的尝试过刷新：{urgent_stored}"
        );
    }

    #[tokio::test]
    async fn keepalive_cycle_concludes_every_account_and_reports_user_disabled() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let now = now_ms();
        let cfg = json!({
            "keepalive_days": 7,
            "keepalive_max_idle_hours": 12,
            "keepalive_shard_days": 7,
            "excluded_account_ids": ["acc-invariant-0"],
        });
        crate::modules::config::save_checkin_config(&cfg).expect("写入沙箱保活配置");

        let accounts: Vec<Value> = (0..12)
            .map(|index| {
                let (expires_at, refreshed_at) = match index {
                    0..=3 => (now + 27 * DAY_MS, now - 13 * HOUR_MS),
                    4..=7 => (now + 10 * 60_000, now - HOUR_MS),
                    _ => (now + 27 * DAY_MS, now - HOUR_MS),
                };
                json!({
                    "id": format!("acc-invariant-{index}"),
                    "variant": "cn",
                    "access_token": uuid::Uuid::new_v4().simple().to_string(),
                    "refresh_token": uuid::Uuid::new_v4().simple().to_string(),
                    "expiresAt": expires_at,
                    "refreshedAt": refreshed_at,
                })
            })
            .collect();
        crate::modules::account::save_accounts(&accounts).expect("写入 12 个沙箱账号");
        seed_gate_owners(&accounts);
        let response = json!({"code": 0, "data": {
            "accessToken": uuid::Uuid::new_v4().simple().to_string(),
            "refreshToken": uuid::Uuid::new_v4().simple().to_string(),
            "expiresIn": 7200,
        }});
        let (url, requests, server) = spawn_mock_refresh_server(vec![(200, response); 8], 0).await;
        let _url_override = RefreshUrlOverrideGuard::set("*", url);

        let enabled = run_keepalive_cycle().await;
        server.abort();
        let conclusions = enabled["accounts"].as_array().expect("逐账号结论");
        assert_eq!(enabled["checked"], json!(12), "{enabled}");
        assert_eq!(enabled["candidates"], json!(8), "{enabled}");
        assert_eq!(enabled["processed"], json!(8), "{enabled}");
        assert_eq!(requests.load(Ordering::SeqCst), 8);
        assert_eq!(enabled["skipped"]["not_due"], json!(4), "{enabled}");
        assert_eq!(conclusions.len(), 12, "{enabled}");
        assert_eq!(
            conclusions[0]["status"], "processed",
            "关闭自动签到仍应保活"
        );
        assert!(conclusions
            .iter()
            .all(|entry| { entry["status"] == "processed" || entry["status"] == "skipped" }));

        crate::modules::config::save_checkin_config(&json!({
            "keepalive_days": 0,
            "keepalive_max_idle_hours": 12,
        }))
        .expect("保存用户显式关闭");
        let disabled = run_keepalive_cycle().await;
        assert_eq!(disabled["checked"], json!(12), "{disabled}");
        assert_eq!(disabled["candidates"], json!(0), "{disabled}");
        assert_eq!(disabled["processed"], json!(0), "{disabled}");
        assert_eq!(
            disabled["skipped"]["user_disabled"],
            json!(12),
            "{disabled}"
        );
        assert_eq!(disabled["accounts"].as_array().map(Vec::len), Some(12));
        println!(
            "enabled: checked=12 candidates=8 processed=8 not_due=4; disabled: user_disabled=12"
        );
    }

    #[tokio::test]
    async fn hourly_keepalive_retries_lock_busy_and_temporary_failure() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let id = "keepalive-retry";
        let mut account = refresh_fixture(
            id,
            &uuid::Uuid::new_v4().simple().to_string(),
            &uuid::Uuid::new_v4().simple().to_string(),
        );
        account["expiresAt"] = json!(now_ms() + 27 * DAY_MS);
        // 出厂闲置默认已是 72 小时：这里把上次活动压到 80 小时前，保证按闲置判定进入候选。
        account["refreshedAt"] = json!(now_ms() - 80 * HOUR_MS);
        let before = seed_accounts(&account);
        let (url, requests, server) = spawn_mock_refresh_server(
            vec![
                (503, json!({"code": 503, "message": "unavailable"})),
                (
                    200,
                    json!({"code": 0, "data": {
                        "accessToken": uuid::Uuid::new_v4().simple().to_string(),
                        "refreshToken": uuid::Uuid::new_v4().simple().to_string(),
                        "expiresIn": 7200,
                    }}),
                ),
            ],
            0,
        )
        .await;
        let _override_guard = RefreshUrlOverrideGuard::set(id, url);

        let lock = auth_file::try_acquire_credential_write_lock().expect("模拟切号持锁");
        let skipped = run_keepalive_cycle().await;
        assert_eq!(skipped["skipped"]["lock_busy"], 1);
        assert_eq!(requests.load(Ordering::SeqCst), 0);
        assert!(
            std::fs::read(crate::modules::config::accounts_file()).expect("读回沙箱账号库")
                == before
        );
        drop(lock);
        let failed = run_keepalive_cycle().await;
        assert_eq!(failed["skipped"]["temp_failed"], 1);
        let retried = run_keepalive_cycle().await;
        assert_eq!(retried["processed"], 1);
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        server.abort();
        println!("cycle outcomes: lock_busy -> temp_failed -> processed; mock requests=2");
    }

    #[tokio::test]
    async fn keepalive_lock_busy_retries_across_shard_rollover() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let next_day = (now_ms().div_euclid(DAY_MS) + 1) * DAY_MS;
        let first_tick = next_day - 2 * HOUR_MS;
        let id = (0..100)
            .map(|index| format!("retry-across-day-{index}"))
            .find(|id| keepalive_shard(id, 7) == keepalive_today_shard(first_tick, 7))
            .unwrap();
        let mut account = refresh_fixture(
            &id,
            &uuid::Uuid::new_v4().simple().to_string(),
            &uuid::Uuid::new_v4().simple().to_string(),
        );
        account["expiresAt"] = Value::Null;
        account["refreshedAt"] = json!(first_tick - HOUR_MS);
        seed_accounts(&account);
        assert!(keepalive_should_process(
            &account,
            &load_checkin_config(),
            first_tick
        ));
        assert!(!keepalive_should_process(
            &account,
            &load_checkin_config(),
            next_day
        ));

        let (url, calls, server) = spawn_mock_refresh_server(
            vec![(
                200,
                json!({"code": 0, "data": {
                    "accessToken": uuid::Uuid::new_v4().simple().to_string(),
                    "refreshToken": uuid::Uuid::new_v4().simple().to_string(),
                    "expiresIn": 7200,
                }}),
            )],
            0,
        )
        .await;
        let _override_guard = RefreshUrlOverrideGuard::set(&id, url);
        for now in [first_tick, first_tick + HOUR_MS] {
            let lock = auth_file::try_acquire_credential_write_lock().expect("模拟切号持锁");
            let summary = run_keepalive_cycle_at(false, now, None).await;
            drop(lock);
            assert_eq!(summary["skipped"]["lock_busy"], 1);
        }
        let summary = run_keepalive_cycle_at(false, next_day, None).await;
        server.abort();
        assert_eq!(summary["processed"], 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        println!("two locked ticks, next day shard changed, processed=1 upstream_mock_requests=1");
    }

    #[tokio::test]
    async fn keepalive_cross_process_lock_skips_candidates_without_writing() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let now = now_ms();
        crate::modules::config::save_checkin_config(&json!({
            "keepalive_days": 7,
            "keepalive_max_idle_hours": 12,
        }))
        .expect("写入沙箱保活配置");
        let account = json!({
            "id": "acc-keepalive-lock",
            "variant": "cn",
            "expiresAt": now + 27 * DAY_MS,
            "refreshedAt": now - 13 * HOUR_MS,
        });
        seed_gate_owner(&account);
        crate::modules::account::save_accounts(std::slice::from_ref(&account))
            .expect("写入沙箱账号");
        let before = crate::modules::account::load_accounts();
        let lock_path = crate::modules::config::store_dir()
            .join("locks")
            .join(KEEPALIVE_LOCK_FILE);
        let held = try_lock_file(&lock_path).expect("模拟另一个宿主持有保活锁");

        let summary = run_keepalive_cycle().await;

        assert_eq!(summary["checked"], json!(1), "{summary}");
        assert_eq!(summary["candidates"], json!(1), "{summary}");
        assert_eq!(summary["processed"], json!(0), "{summary}");
        assert_eq!(summary["skipped"]["lock_busy"], json!(1), "{summary}");
        assert_eq!(crate::modules::account::load_accounts(), before);
        drop(held);
    }

    #[tokio::test]
    async fn manual_keepalive_refreshes_all_eligible_accounts_serially_and_skips_marked_or_busy() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let now = now_ms();
        crate::modules::config::save_checkin_config(&json!({
            "keepalive_days": 0,
            "keepalive_max_idle_hours": 12,
        }))
        .expect("关闭自动保活，手动续期仍应生效");

        let mut accounts = Vec::new();
        for index in 0..11 {
            let id = format!("manual-keepalive-{index}");
            let access = format!("synthetic-access-{}", uuid::Uuid::new_v4().simple());
            let refresh = format!("synthetic-refresh-{}", uuid::Uuid::new_v4().simple());
            let mut account = refresh_fixture(&id, &access, &refresh);
            account["expiresAt"] = json!(now + 27 * DAY_MS);
            account["refreshedAt"] = json!(now - HOUR_MS);
            accounts.push(account);
        }
        let relogin_id = "manual-keepalive-needs-relogin";
        let relogin_access = format!("synthetic-access-{}", uuid::Uuid::new_v4().simple());
        let relogin_refresh = format!("synthetic-refresh-{}", uuid::Uuid::new_v4().simple());
        let mut relogin = refresh_fixture(relogin_id, &relogin_access, &relogin_refresh);
        relogin["needs_relogin"] = json!(true);
        accounts.push(relogin);
        crate::modules::account::save_accounts(&accounts).expect("写入 12 个沙箱账号");
        seed_gate_owners(&accounts);
        let before = crate::modules::account::load_accounts();

        let next_access = format!("synthetic-access-{}", uuid::Uuid::new_v4().simple());
        let next_refresh = format!("synthetic-refresh-{}", uuid::Uuid::new_v4().simple());
        let (status, response) = match success_response(&next_access, &next_refresh) {
            MockReply::Json(status, response) => (status, response),
            MockReply::Hangup => unreachable!("成功 mock 必须返回 JSON"),
        };
        let (url, server_calls, server) =
            spawn_mock_refresh_server((0..10).map(|_| (status, response.clone())).collect(), 0)
                .await;
        let _url_override = RefreshUrlOverrideGuard::set("*", url);
        let _lock_busy_override = CredentialLockBusyOverrideGuard::set("manual-keepalive-0");
        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);

        let summary = run_keepalive_now(None).await;
        server.abort();

        assert_eq!(summary["checked"], json!(12), "{summary}");
        assert_eq!(summary["candidates"], json!(11), "{summary}");
        assert_eq!(summary["successful"], json!(10), "{summary}");
        assert_eq!(summary["skippedTotal"], json!(2), "{summary}");
        assert_eq!(summary["skipped"]["lock_busy"], json!(1), "{summary}");
        assert_eq!(summary["needsRelogin"], json!(1), "{summary}");
        assert_eq!(server_calls.load(Ordering::SeqCst), 10);
        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before + 10,
            "十个账号各发出一次请求"
        );
        let after = crate::modules::account::load_accounts();
        assert!(
            after[0]["refresh_token"] == before[0]["refresh_token"],
            "凭据锁忙账号不得写入账号库"
        );
        assert!(
            after[11]["refresh_token"] == before[11]["refresh_token"]
                && after[11]["needs_relogin"] == json!(true),
            "需重登账号不得参与本轮或被改写"
        );
        assert!(
            summary["accounts"].as_array().is_some_and(|rows| {
                rows.iter().any(|row| {
                    row["account"] == json!(1)
                        && row["status"] == json!("skipped")
                        && row["reason"] == json!("lock_busy")
                }) && rows.iter().any(|row| {
                    row["account"] == json!(12)
                        && row["status"] == json!("skipped")
                        && row["reason"] == json!("revoked")
                })
            }),
            "每个未续期账号都必须有明确结论"
        );
        println!("checked=12 successful=10 lock_busy=1 needsRelogin=1 upstream_mock_requests=10");
    }

    /// Q19：手动续期的作用范围跟随 `variant` 参数，缺省仍是全量。
    ///
    /// 现场：账号库 2 个国内版 + 1 个国际版。三个账号都**没有**刷新凭据，手动轮次会以
    /// `missing_refresh_token` 跳过它们 —— 这样本用例断言的是「范围过滤」本身，
    /// 不会因为 mock 服务器/网络把结论搅浑（0 请求、0 写入）。
    ///
    /// 两条断言各锁一个方向：
    /// - `Some(Cn)` 只处理该档位（界面口径：按钮写着「续期当前档位（11）」，明细也必须是 11 行）；
    /// - `None` 保持全量（旧调用方 —— CLI、未升级的入口、后台 `run_keepalive_cycle` 的口径）。
    #[tokio::test]
    async fn manual_keepalive_scope_follows_variant_and_defaults_to_all() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        crate::modules::config::save_checkin_config(&json!({
            "keepalive_days": 0,
            "keepalive_max_idle_hours": 12,
        }))
        .expect("关闭自动保活，手动续期仍应生效");

        let cn_accounts = [
            refresh_fixture("acc-scope-cn-1", "AT-cn-1", ""),
            refresh_fixture("acc-scope-cn-2", "AT-cn-2", ""),
        ];
        let mut ai_account = refresh_fixture("acc-scope-ai-1", "AT-ai-1", "");
        ai_account["variant"] = json!("ai");
        crate::modules::account::save_accounts(&[
            cn_accounts[0].clone(),
            cn_accounts[1].clone(),
            ai_account,
        ])
        .expect("写入沙箱账号库");
        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);

        let cn_only = run_keepalive_now(Some(WbVariant::Cn)).await;
        assert_eq!(cn_only["variant"], json!("cn"), "{cn_only}");
        assert_eq!(
            cn_only["checked"],
            json!(2),
            "只处理 2 个国内版账号：{cn_only}"
        );
        let cn_rows = cn_only["accounts"].as_array().expect("明细必须是数组");
        assert_eq!(cn_rows.len(), 2, "{cn_only}");
        let mut cn_ids: Vec<&str> = cn_rows
            .iter()
            .map(|row| row["accountId"].as_str().unwrap_or_default())
            .collect();
        cn_ids.sort_unstable();
        assert_eq!(
            cn_ids,
            vec!["acc-scope-cn-1", "acc-scope-cn-2"],
            "国际版账号不得出现在国内版续期明细里：{cn_only}"
        );

        let ai_only = run_keepalive_now(Some(WbVariant::Ai)).await;
        assert_eq!(ai_only["variant"], json!("ai"), "{ai_only}");
        assert_eq!(
            ai_only["checked"],
            json!(1),
            "只处理 1 个国际版账号：{ai_only}"
        );
        assert_eq!(
            ai_only["accounts"][0]["accountId"],
            json!("acc-scope-ai-1"),
            "{ai_only}"
        );

        // 旧调用方（不传 variant）行为不变：全量 3 个。
        let full = run_keepalive_now(None).await;
        assert_eq!(full["variant"], Value::Null, "缺省必须标注为全量：{full}");
        assert_eq!(full["checked"], json!(3), "不传 variant 仍是全量：{full}");
        assert_eq!(
            full["skipped"]["missing_refresh_token"],
            json!(3),
            "三个账号都缺刷新凭据，0 请求：{full}"
        );

        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before,
            "三个账号都没有刷新凭据，任何范围下都不得发出请求"
        );
    }

    /// Q6：`keepalive-state.json` 是跨进程的「上一轮刚跑过」契约，坏文件只降级不拒跑。
    ///
    /// 三个相位各锁一条验收：
    /// 1. 本进程真正跑完一轮 → 状态文件按文档形状落盘（`version` / `lastCycle`）；
    /// 2. 另一个进程 1 秒前刚跑完（`finishedAt` 与本进程记的不是同一个值）→ 整轮跳过，
    ///    **连账号库都不扫**（`checked == 0`）、0 请求；
    /// 3. 状态文件被写坏 → 降级为空状态，照常扫描（`checked == 1`，不是 `recent_cycle`）。
    ///
    /// 为什么不让相位 2 用「本进程刚跑完」来构造：那条路径由进程内
    /// `LOCAL_LAST_FINISHED_AT` 放行（同进程的 tick 应该跑），跨进程窗口才是被测契约。
    #[tokio::test]
    async fn keepalive_state_file_blocks_duplicate_cross_process_cycle() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let now = now_ms();
        let id = format!("keepalive-state-{}", uuid::Uuid::new_v4().simple());
        let mut account = refresh_fixture(
            &id,
            &uuid::Uuid::new_v4().simple().to_string(),
            &uuid::Uuid::new_v4().simple().to_string(),
        );
        // 到期时间未知 + 闲置很久：出厂口径（默认 72 小时闲置）下该续期（不依赖分片日）。
        account["expiresAt"] = Value::Null;
        account["refreshedAt"] = json!(now - 80 * HOUR_MS);
        seed_accounts(&account);
        let cfg = load_checkin_config();
        assert!(keepalive_should_process(&account, &cfg, now));

        let (url, calls, server) = spawn_mock_refresh_server(
            vec![(
                200,
                json!({"code": 0, "data": {
                    "accessToken": uuid::Uuid::new_v4().simple().to_string(),
                    "refreshToken": uuid::Uuid::new_v4().simple().to_string(),
                    "expiresIn": 7200,
                }}),
            )],
            0,
        )
        .await;
        let _override_guard = RefreshUrlOverrideGuard::set(&id, url);
        // 状态文件路径是文档契约的一部分（`docs/ARCHITECTURE.md` 数据存储表）。
        let state_path = crate::modules::config::store_dir().join("keepalive-state.json");

        // 相位 1：真的跑一轮，状态文件必须落盘。
        let first = run_keepalive_cycle_at(false, now, None).await;
        assert_eq!(first["processed"], json!(1), "{first}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let raw: Value = serde_json::from_str(
            &std::fs::read_to_string(&state_path).expect("后台轮次必须写 keepalive-state.json"),
        )
        .expect("状态文件必须是 JSON");
        assert_eq!(raw["version"], json!(1), "{raw}");
        assert!(
            raw["lastCycle"]["finishedAt"].as_i64().unwrap_or_default() >= now,
            "必须记下本轮结束时刻：{raw}"
        );
        assert_eq!(raw["lastCycle"]["processed"], json!(1), "{raw}");

        // 相位 2：模拟另一个进程 1 秒前刚跑完。
        let other_finished = now - 1_000;
        std::fs::write(
            &state_path,
            json!({
                "version": 1,
                "lastCycle": {
                    "startedAt": other_finished - 500,
                    "finishedAt": other_finished,
                    "processed": 1,
                    "elapsedMs": 500,
                },
                "retries": {},
            })
            .to_string(),
        )
        .expect("写入另一进程的状态文件");
        let blocked = run_keepalive_cycle_at(false, now, None).await;
        assert_eq!(
            blocked["skipped"],
            json!({"recent_cycle": 1}),
            "跨进程窗口内必须整轮跳过：{blocked}"
        );
        assert_eq!(
            blocked["checked"],
            json!(0),
            "跳过的轮次连库都不扫：{blocked}"
        );
        assert_eq!(blocked["accounts"], json!([]), "{blocked}");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "跳过的一轮不得发请求");

        // 相位 3：状态文件写坏（半截 JSON）→ 空状态降级，照常扫描。
        std::fs::write(&state_path, "{\"version\": 1, \"lastCycle\": {").expect("写坏状态文件");
        let recovered = run_keepalive_cycle_at(false, now, None).await;
        assert_eq!(
            recovered["skipped"].get("recent_cycle"),
            None,
            "坏文件不得挡住本轮：{recovered}"
        );
        assert_eq!(
            recovered["checked"],
            json!(1),
            "坏文件降级为空状态后必须照常扫库：{recovered}"
        );
        server.abort();
        println!(
            "keepalive state: cycle -> recent_cycle blocked -> corrupt degraded; mock requests=1"
        );
    }

    #[tokio::test]
    async fn refresh_wrapper_records_trigger_without_credentials() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let account = json!({
            "id": "acc-audit-missing-credentials",
            "uid": "uid-audit-missing-credentials",
            "variant": "cn",
        });
        crate::modules::account::save_accounts(std::slice::from_ref(&account))
            .expect("写入沙箱账号");

        let result = refresh_account_token_with_trigger(account, RefreshTrigger::Verify).await;

        assert!(has_relogin_marker(&result));
        let audit_path = crate::modules::config::store_dir()
            .join(crate::modules::refresh_audit::REFRESH_AUDIT_FILE_NAME);
        let audit: Value =
            serde_json::from_str(&std::fs::read_to_string(audit_path).expect("读取沙箱刷新审计"))
                .expect("解析刷新审计");
        assert_eq!(audit["account"], json!(1));
        assert_eq!(audit["trigger"], json!("verify"));
        assert_eq!(audit["outcome"], json!("revoked"));
        assert!(audit["httpStatus"].is_null());
        assert!(audit.get("uid").is_none());
        assert!(audit.get("refreshToken").is_none());
    }

    #[tokio::test]
    async fn two_refreshes_inside_sixty_seconds_keep_two_audit_rows() {
        use base64::Engine;

        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let id = "acc-audit-throttle-window";
        let synthetic_rt = |jti: &str| {
            let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(json!({"jti": jti}).to_string());
            format!("e30.{claims}.{}", uuid::Uuid::new_v4().simple())
        };
        let account = refresh_fixture(
            id,
            &uuid::Uuid::new_v4().simple().to_string(),
            &synthetic_rt("old00001-fixture"),
        );
        seed_accounts(&account);
        let responses = ["new00002-fixture", "new00003-fixture"].map(|jti| {
            (
                200,
                json!({"code": 0, "data": {
                    "accessToken": uuid::Uuid::new_v4().simple().to_string(),
                    "refreshToken": synthetic_rt(jti),
                    "expiresIn": 7200,
                }}),
            )
        });
        let (url, calls, server) = spawn_mock_refresh_server(responses.into(), 0).await;
        let _override_guard = RefreshUrlOverrideGuard::set(id, url);

        let _ = refresh_account_token_with_trigger(account.clone(), RefreshTrigger::Travel).await;
        // 旧快照只能采用账号库的新代次，不产生虚假的 refreshed 审计行。
        let _ = refresh_account_token_with_trigger(account, RefreshTrigger::Travel).await;
        let current = crate::modules::account::find_account(id).expect("重读已轮换账号");
        let _ = refresh_account_token_with_trigger(current, RefreshTrigger::Travel).await;
        server.abort();
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        let events = credential_events::recent(10);
        let refreshed = events
            .iter()
            .filter(|e| e["action"] == "refreshed")
            .collect::<Vec<_>>();
        assert_eq!(refreshed.len(), 1, "凭据事件仍受 60 秒节流");
        assert_eq!(refreshed[0]["count"], json!(2));
        let audit_path = crate::modules::config::store_dir()
            .join(crate::modules::refresh_audit::REFRESH_AUDIT_FILE_NAME);
        let audit = std::fs::read_to_string(audit_path).expect("读取沙箱刷新审计");
        let rows: Vec<Value> = audit
            .lines()
            .map(|line| serde_json::from_str(line).expect("解析脱敏审计"))
            .collect();
        assert_eq!(rows.len(), 2, "刷新审计不受凭据事件节流");
        assert!(rows
            .iter()
            .all(|row| row["httpStatus"] == 200 && row["outcome"] == "refreshed"));
        assert_eq!(rows[0]["prevRtJti"], "old00001");
        assert_eq!(rows[0]["newRtJti"], rows[1]["prevRtJti"]);
        assert_eq!(rows[1]["newRtJti"], "new00003");
        println!("credential_events.refreshed=1 count=2 refresh_audit.refreshed=2 jti_pair=true");
    }

    #[test]
    fn unauthorized_refresh_reservation_expires_after_ten_minutes_per_account() {
        let start = Instant::now();
        let mut reservations = HashMap::new();
        assert!(reserve_unauthorized_refresh(
            &mut reservations,
            "acc-1",
            start
        ));
        assert!(!reserve_unauthorized_refresh(
            &mut reservations,
            "acc-1",
            start + Duration::from_secs(9 * 60)
        ));
        assert!(reserve_unauthorized_refresh(
            &mut reservations,
            "acc-2",
            start + Duration::from_secs(9 * 60)
        ));
        assert!(reserve_unauthorized_refresh(
            &mut reservations,
            "acc-1",
            start + UNAUTHORIZED_REFRESH_COOLDOWN
        ));
    }

    // -----------------------------------------------------------------------
    // 网关拒绝断路器：跨轮 401 不再被「每轮强刷一次」
    // -----------------------------------------------------------------------

    /// 合成一条带 jti 的 refresh token（只为让审计行的 jti 前 8 位可断言，不是真令牌）。
    fn synthetic_rt(jti: &str) -> String {
        use base64::Engine;
        let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(json!({"jti": jti}).to_string());
        format!("e30.{claims}.{}", uuid::Uuid::new_v4().simple())
    }

    /// 一个刷新成功的 200 响应（服务端轮换 RT）。
    fn refresh_success_payload(access_token: &str, refresh_token: &str) -> Value {
        json!({"code": 0, "data": {
            "accessToken": access_token,
            "refreshToken": refresh_token,
            "expiresIn": 7200,
            "refreshExpiresIn": 172800,
        }})
    }

    /// 重试（用新凭据）后仍被拒的那个响应 —— 401/403 的形态与网关返回一致。
    fn unauthorized_rejection(code: i64) -> Value {
        json!({"code": code, "message": "unauthorized"})
    }

    fn audit_rows() -> Vec<Value> {
        let path = crate::modules::config::store_dir()
            .join(crate::modules::refresh_audit::REFRESH_AUDIT_FILE_NAME);
        match std::fs::read_to_string(path) {
            Ok(text) => text
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(|line| serde_json::from_str(line).expect("解析脱敏刷新审计"))
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    /// 核心验收：同一账号 4 轮、每轮间隔 30 分钟、每轮请求都 401 ——
    /// 总刷新次数必须是 **1**；第 5 轮（6 小时后）才允许再来一次。
    #[tokio::test]
    async fn gateway_rejection_breaker_stops_cross_round_refresh() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let id = "acc-gateway-401-rounds";
        let account = refresh_fixture(id, "AT-gw-1", &synthetic_rt("gwold001"));
        seed_accounts(&account);

        let replies = [
            refresh_success_payload("AT-gw-2", &synthetic_rt("gwnew002")),
            refresh_success_payload("AT-gw-3", &synthetic_rt("gwnew003")),
        ];
        let (url, served, server) =
            spawn_mock_refresh_server(replies.into_iter().map(|body| (200, body)).collect(), 0)
                .await;
        let _url_override = RefreshUrlOverrideGuard::set(id, url);
        let clock = UnauthorizedClockForTest::set(Instant::now());
        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let rejection = unauthorized_rejection(401);

        // 第 1 轮：允许刷新；刷新成功但重试仍 401 ⇒ 上锁。
        let current = crate::modules::account::find_account(id).expect("读取沙箱账号");
        let refreshed = refresh_after_unauthorized(current, RefreshTrigger::Travel)
            .await
            .expect("第 1 轮应允许一次 401 强刷");
        assert!(
            note_gateway_rejection(&refreshed, "status", Some(401), &rejection),
            "刷新成功但重试仍 401 必须上锁"
        );
        assert!(gateway_rejection_active(&refreshed));
        let refreshes_after_first = REFRESH_HTTP_CALLS.load(Ordering::SeqCst) - calls_before;
        assert_eq!(refreshes_after_first, 1, "第 1 轮只刷一次");

        // 第 2–4 轮：每轮间隔 30 分钟，全部 401，但都不再触发刷新。
        for round in 2..=4 {
            clock.advance(Duration::from_secs(30 * 60));
            let current = crate::modules::account::find_account(id).expect("读取沙箱账号");
            assert!(
                !should_retry_refresh_on_unauthorized(&current),
                "第 {round} 轮：冷却期内 401 不得再触发刷新"
            );
            assert!(
                begin_unauthorized_refresh(&current).is_none(),
                "第 {round} 轮：冷却期内不占预约、不刷新"
            );
            assert!(
                refresh_after_unauthorized(current, RefreshTrigger::Travel)
                    .await
                    .is_none(),
                "第 {round} 轮：冷却期内 401 强刷必须被掐死"
            );
        }
        let refreshes_after_four_rounds = REFRESH_HTTP_CALLS.load(Ordering::SeqCst) - calls_before;
        assert_eq!(
            refreshes_after_four_rounds, 1,
            "4 轮 × 30 分钟跨轮 401 只允许 1 次刷新（旧实现是 4 次）"
        );

        // 第 5 轮：6 小时后冷却到期，允许再来一次新的尝试。
        clock.advance(Duration::from_secs(6 * 3600 - 90 * 60));
        let current = crate::modules::account::find_account(id).expect("读取沙箱账号");
        assert!(
            should_retry_refresh_on_unauthorized(&current),
            "冷却到期后必须允许新的尝试"
        );
        assert!(
            refresh_after_unauthorized(current, RefreshTrigger::Travel)
                .await
                .is_some(),
            "第 5 轮（6 小时后）应允许再刷一次"
        );
        let refreshes_after_fifth = REFRESH_HTTP_CALLS.load(Ordering::SeqCst) - calls_before;
        assert_eq!(refreshes_after_fifth, 2, "第 5 轮后累计刷新 2 次");
        server.abort();
        assert_eq!(served.load(Ordering::SeqCst), 2);

        // 审计：出现 gateway_rejected，且 hop / 重试状态 / jti 配对都正确。
        let rows = audit_rows();
        let rejected = rows
            .iter()
            .find(|row| row["outcome"] == "gateway_rejected")
            .unwrap_or_else(|| panic!("审计里必须出现 outcome=gateway_rejected：{rows:?}"));
        assert_eq!(rejected["trigger"], "travel", "{rejected}");
        assert_eq!(rejected["hop"], "status", "{rejected}");
        assert_eq!(rejected["httpStatus"], 401, "{rejected}");
        assert_eq!(rejected["prevRtJti"], "gwold001", "{rejected}");
        assert_eq!(rejected["newRtJti"], "gwnew002", "{rejected}");
        assert!(rejected.get("refreshToken").is_none(), "{rejected}");
        // 通知：同一账号 6 小时内只发一条。
        let notices = crate::modules::notifications::list_at(&crate::modules::config::store_dir())
            .expect("读取沙箱通知存档");
        let gateway_notices = notices
            .iter()
            .filter(|notice| {
                notice.title == crate::modules::notifications::GATEWAY_REJECTION_NOTIFICATION_TITLE
            })
            .count();
        assert_eq!(gateway_notices, 1, "{notices:?}");
        println!(
            "rounds=5 interval_min=30 forced_refresh_requests={refreshes_after_fifth} \
             refreshes_before_6h={refreshes_after_four_rounds} gateway_rejected_audit=1 notices=1"
        );
    }

    /// 刷新返回 revoked（真要重登）时**不得**上锁，也不得写通知。
    #[tokio::test]
    async fn revoked_refresh_does_not_arm_gateway_breaker() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let id = "acc-gateway-revoked";
        let account = refresh_fixture(id, "AT-rev-1", &synthetic_rt("rev00001"));
        seed_accounts(&account);

        let (url, served, server) = spawn_mock_refresh_server(
            vec![(401, json!({"code": 12153, "message": "invalid_grant"}))],
            0,
        )
        .await;
        let _url_override = RefreshUrlOverrideGuard::set(id, url);
        let _clock = UnauthorizedClockForTest::set(Instant::now());
        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);

        let current = crate::modules::account::find_account(id).expect("读取沙箱账号");
        let refreshed = refresh_after_unauthorized(current, RefreshTrigger::Credits)
            .await
            .expect("revoked 也是真的发过一次刷新");
        server.abort();
        assert_eq!(served.load(Ordering::SeqCst), 1);
        assert_eq!(REFRESH_HTTP_CALLS.load(Ordering::SeqCst) - calls_before, 1);
        assert!(
            refresh_result_is_revoked(&refreshed),
            "本用例要的是 revoked 结论：{refreshed}"
        );

        // 即便调用方再报一次「重试仍 401」，也不得上锁。
        assert!(
            !note_gateway_rejection(
                &refreshed,
                "summary",
                Some(401),
                &unauthorized_rejection(401)
            ),
            "revoked 不得上锁（那是真要重登）"
        );
        assert!(
            !gateway_rejection_active(&refreshed),
            "revoked 之后断路器必须保持未上锁"
        );
        let notices = crate::modules::notifications::list_at(&crate::modules::config::store_dir())
            .expect("读取沙箱通知存档");
        assert!(
            notices.iter().all(|notice| {
                notice.title != crate::modules::notifications::GATEWAY_REJECTION_NOTIFICATION_TITLE
            }),
            "revoked 不得写网关拒绝通知：{notices:?}"
        );
        assert!(
            !audit_rows()
                .iter()
                .any(|row| row["outcome"] == "gateway_rejected"),
            "revoked 不得写 gateway_rejected 审计"
        );
        println!("revoked_refresh_requests=1 breaker_armed=false gateway_notices=0");
    }

    /// 窗口必须**真的是 6 小时**：4 轮排在 t0 / +11m / +22m / +33m（每轮都已经越过 10 分钟
    /// 预约），只允许刷 1 次；第 5 轮 t0+6h+1s 才放行。
    ///
    /// 这条用例是「窗口尺寸」的真红→绿：只缩短预约（10 分钟）挡不住它，必须有一条独立的
    /// 6 小时闸门。用 11 分钟间隔而不是 30 分钟，就是为了让「>> 预约窗口」这一点无争议。
    #[tokio::test]
    async fn gateway_breaker_window_is_six_hours() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let id = "acc-gateway-window";
        let account = refresh_fixture(id, "AT-win-1", &synthetic_rt("win00001"));
        seed_accounts(&account);

        let replies = [
            refresh_success_payload("AT-win-2", &synthetic_rt("win00002")),
            refresh_success_payload("AT-win-3", &synthetic_rt("win00003")),
        ];
        let (url, served, server) =
            spawn_mock_refresh_server(replies.into_iter().map(|body| (200, body)).collect(), 0)
                .await;
        let _url_override = RefreshUrlOverrideGuard::set(id, url);
        let clock = UnauthorizedClockForTest::set(Instant::now());
        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let rejection = unauthorized_rejection(401);

        let current = crate::modules::account::find_account(id).expect("读取沙箱账号");
        let refreshed = refresh_after_unauthorized(current, RefreshTrigger::Travel)
            .await
            .expect("t0 应允许一次 401 强刷");
        assert!(note_gateway_rejection(
            &refreshed,
            "status",
            Some(401),
            &rejection
        ));
        let mut hits = REFRESH_HTTP_CALLS.load(Ordering::SeqCst) - calls_before;
        assert_eq!(hits, 1);

        // +11m / +22m / +33m：每一轮都已越过 10 分钟预约，仍必须被 6 小时窗口挡住。
        for round in 1..=3 {
            clock.advance(Duration::from_secs(11 * 60));
            let current = crate::modules::account::find_account(id).expect("读取沙箱账号");
            assert!(
                refresh_after_unauthorized(current, RefreshTrigger::Travel)
                    .await
                    .is_none(),
                "第 {} 轮（t0+{}m）必须被 6 小时窗口挡住",
                round + 1,
                (round as u64) * 11
            );
        }
        hits = REFRESH_HTTP_CALLS.load(Ordering::SeqCst) - calls_before;
        assert_eq!(
            hits, 1,
            "t0+33m 仍在窗口内：只允许 1 次刷新（10 分钟预约挡不住这里）"
        );

        // t0+6h+1s：窗口到期，放行一次。
        clock.advance(Duration::from_secs(6 * 3600 + 1 - 33 * 60));
        let current = crate::modules::account::find_account(id).expect("读取沙箱账号");
        assert!(
            refresh_after_unauthorized(current, RefreshTrigger::Travel)
                .await
                .is_some(),
            "t0+6h+1s 窗口到期后应放行一次"
        );
        hits = REFRESH_HTTP_CALLS.load(Ordering::SeqCst) - calls_before;
        assert_eq!(hits, 2, "窗口到期后累计 2 次");
        server.abort();
        assert_eq!(served.load(Ordering::SeqCst), 2);
        println!("window_ok: forced_refresh_requests_at_33m=1 at_6h_plus_1s=2");
    }

    /// 上锁只发生一次：同一账号连续两次判定为网关拒绝时，不重复写审计、不重复发通知，
    /// 且审计行/通知里不含 URL、令牌、邮箱、账号 id，账号库也不写 `needs_relogin`。
    #[tokio::test]
    async fn gateway_rejection_arms_once_and_writes_one_audit_row() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let id = "acc-gateway-arm-once";
        let account = refresh_fixture(id, "AT-arm-1", &synthetic_rt("arm00001"));
        seed_accounts(&account);

        let (url, served, server) = spawn_mock_refresh_server(
            vec![(
                200,
                refresh_success_payload("AT-arm-2", &synthetic_rt("arm00002")),
            )],
            0,
        )
        .await;
        let _url_override = RefreshUrlOverrideGuard::set(id, url);
        let _clock = UnauthorizedClockForTest::set(Instant::now());

        let current = crate::modules::account::find_account(id).expect("读取沙箱账号");
        let refreshed = refresh_after_unauthorized(current, RefreshTrigger::Credits)
            .await
            .expect("首轮应允许刷新");
        // 快照在**刷新落盘之后**才取：刷新本身当然会写账号库；这里要证的是
        // 「断路器上锁**不**写账号库任何字段」。
        let accounts_after_refresh =
            std::fs::read(crate::modules::config::accounts_file()).expect("读取账号库");
        // 第一次判定：上锁。
        assert!(note_gateway_rejection(
            &refreshed,
            "summary",
            Some(401),
            &unauthorized_rejection(401)
        ));
        // 第二次判定（同账号、同一轮之外再来一次）：已锁着 ⇒ 不重复写审计/通知。
        assert!(
            !note_gateway_rejection(
                &refreshed,
                "summary",
                Some(401),
                &unauthorized_rejection(401)
            ),
            "已上锁时不得重复上锁"
        );
        server.abort();
        assert_eq!(served.load(Ordering::SeqCst), 1);

        let rows = audit_rows();
        let rejected: Vec<&Value> = rows
            .iter()
            .filter(|row| row["outcome"] == "gateway_rejected")
            .collect();
        assert_eq!(rejected.len(), 1, "只允许 1 行 gateway_rejected：{rows:?}");
        let row = rejected[0];
        assert_eq!(row.as_object().expect("审计对象").len(), 9, "{row}");
        assert_eq!(row["trigger"], "credits", "{row}");
        assert_eq!(row["hop"], "summary", "{row}");
        assert_eq!(row["httpStatus"], 401, "{row}");
        assert_eq!(row["prevRtJti"], "arm00001", "{row}");
        assert_eq!(row["newRtJti"], "arm00002", "{row}");
        let text = row.to_string();
        for forbidden in [
            "AT-arm",
            "RT-arm",
            "refresh_token",
            "access_token",
            "http://",
            "e30.",
            "@",
        ] {
            assert!(!text.contains(forbidden), "审计行不得含 {forbidden}：{row}");
        }

        let notices = crate::modules::notifications::list_at(&crate::modules::config::store_dir())
            .expect("读取沙箱通知存档");
        assert_eq!(
            notices
                .iter()
                .filter(|notice| {
                    notice.title
                        == crate::modules::notifications::GATEWAY_REJECTION_NOTIFICATION_TITLE
                })
                .count(),
            1,
            "{notices:?}"
        );

        // 账号库逐字节不变：不写 needs_relogin、不改任何字段。
        assert_eq!(
            std::fs::read(crate::modules::config::accounts_file()).expect("读取账号库"),
            accounts_after_refresh,
            "断路器不得写账号库（会与保活成功路径互相覆盖）"
        );
        let stored = crate::modules::account::find_account(id).expect("重读账号");
        assert!(
            stored.get("needs_relogin").is_none(),
            "断路器不得写 needs_relogin：{stored}"
        );
        // 闸门已落盘，且条目数很少（跨进程共享的那一份）。
        let gate: Value = serde_json::from_str(
            &std::fs::read_to_string(
                crate::modules::config::store_dir()
                    .join(crate::modules::refresh::GATEWAY_REJECTIONS_FILE_NAME),
            )
            .expect("读取网关拒绝闸门"),
        )
        .expect("解析网关拒绝闸门");
        assert_eq!(gate.as_object().expect("闸门对象").len(), 1, "{gate}");
        assert!(gate.get(id).and_then(Value::as_i64).is_some(), "{gate}");
        println!("armed_once audit_rows=1 notices=1 accounts_unchanged=true gate_entries=1");
    }

    /// 闸门落盘：另一个进程（这里用「重新读盘」模拟）也能读到同一结论，
    /// 且到期后自动失效、上限淘汰按到期最早者优先。
    #[tokio::test]
    async fn gateway_rejection_gate_is_shared_and_bounded_on_disk() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let now = unauthorized_now_ms();

        assert!(arm_gateway_rejection("acc-shared-a", now, now + 1000));
        // 已锁着：重复上锁返回 false，且不改写到更晚的时刻。
        assert!(!arm_gateway_rejection("acc-shared-a", now, now + 999_000));
        assert!(gateway_rejection_active_for("acc-shared-a", now));
        assert!(!gateway_rejection_active_for("acc-shared-a", now + 1000));
        // 到期项被剪掉：再次上锁成功。
        assert!(arm_gateway_rejection(
            "acc-shared-a",
            now + 1000,
            now + 2000
        ));
        assert!(gateway_rejection_active_for("acc-shared-a", now + 1999));
        assert!(!gateway_rejection_active_for("acc-shared-a", now + 2000));

        // 上限淘汰：写入 200 + 5 条，最终只保留 200 条，且留下的是到期最晚的那批。
        let base = now + 10_000;
        for index in 0..(GATEWAY_REJECTION_MAX_ENTRIES + 5) {
            assert!(arm_gateway_rejection(
                &format!("acc-cap-{index:03}"),
                base,
                base + 1_000 + index as i64
            ));
        }
        let kept = load_gateway_rejections(base);
        assert_eq!(kept.len(), GATEWAY_REJECTION_MAX_ENTRIES, "{kept:?}");
        assert!(!kept.contains_key("acc-cap-000"), "到期最早者应被淘汰");
        assert!(kept.contains_key(&format!("acc-cap-{:03}", GATEWAY_REJECTION_MAX_ENTRIES + 4)));
        println!("gate_shared=true cap={GATEWAY_REJECTION_MAX_ENTRIES}");
    }

    /// 闸门必须扛住**重启**与**另一个进程**：结论只在盘上，内存里没有第二份。
    ///
    /// 桌面端与 server 是两个进程，各自只记内存的话同一账号 6 小时内会被两边各刷一次；
    /// 崩溃重启循环下更是没有上限。所以这里显式验证三件事：
    /// ① 清掉全部进程内状态（`UNAUTHORIZED_REFRESH_CANDIDATES` 是唯一还带状态的东西）后
    ///    判定仍然成立 —— 说明结论来自文件而不是内存；
    /// ② 只用文件系统读同一份文件（模拟另一个进程），能看到该账号且 `until` 落在 6 小时内；
    /// ③ 文件里只有内部 account id 与毫秒时间戳，没有账号名 / 邮箱 / 令牌。
    #[tokio::test]
    async fn gateway_breaker_survives_restart_and_is_shared_across_processes() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let id = "acc-gateway-restart";
        let account = refresh_fixture(id, "AT-restart-1", &synthetic_rt("restart1"));
        seed_accounts(&account);

        let now = unauthorized_now_ms();
        let cooldown_ms = i64::try_from(UNAUTHORIZED_GATEWAY_REJECTION_COOLDOWN.as_millis())
            .expect("冷却窗口可换算成毫秒");
        assert!(arm_gateway_rejection(id, now, now + cooldown_ms));

        // ① 模拟重启：把进程内唯一的状态（候选快照）清空，闸门判定必须照旧成立。
        crate::modules::locks::recover(gateway_rejection_candidates()).clear();
        assert!(
            gateway_rejection_active_for(id, now + 1),
            "重启后判定必须来自盘上文件"
        );
        assert!(gateway_rejection_active(&account), "公开查询同样要读盘");
        assert!(
            !should_retry_refresh_on_unauthorized(&account),
            "重启后同一个 401 仍然不得触发刷新"
        );

        // ② 另一个进程：只经文件系统读同一份文件。
        let path = crate::modules::config::store_dir().join(GATEWAY_REJECTIONS_FILE_NAME);
        let text = std::fs::read_to_string(&path).expect("读取网关拒绝闸门");
        let other_process: BTreeMap<String, i64> =
            serde_json::from_str(&text).expect("另一个进程解析闸门");
        let until_in_file = *other_process
            .get(id)
            .unwrap_or_else(|| panic!("另一个进程必须能看到该账号：{text}"));
        assert!(
            until_in_file > now && until_in_file <= now + cooldown_ms,
            "until 必须落在 6 小时窗口内：until={until_in_file} now={now}"
        );
        // 到期后同一条目自然失效（不需要任何内存状态参与）。
        assert!(!gateway_rejection_active_for(id, until_in_file));

        // ③ 文件内容只允许内部 account id + 毫秒时间戳。
        for forbidden in [
            "AT-restart",
            "e30.",
            "@",
            "uid-",
            "refresh_token",
            "access_token",
            "acc@",
        ] {
            assert!(
                !text.contains(forbidden),
                "闸门文件不得含 {forbidden}：{text}"
            );
        }
        println!(
            "restart_survives=true other_process_sees_account=true gate_bytes={}",
            text.len()
        );
    }

    /// 一个账号上锁不影响另一个账号的 401 刷新（断路器是**按账号**的）。
    #[tokio::test]
    async fn gateway_breaker_allows_other_accounts() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let locked_id = "acc-gateway-locked";
        let free_id = "acc-gateway-free";
        let locked = refresh_fixture(locked_id, "AT-lock-1", &synthetic_rt("lock0001"));
        let free = refresh_fixture(free_id, "AT-free-1", &synthetic_rt("free0001"));
        crate::modules::account::save_accounts(&[locked.clone(), free.clone()])
            .expect("写入两个沙箱账号");

        let replies = [
            refresh_success_payload("AT-lock-2", &synthetic_rt("lock0002")),
            refresh_success_payload("AT-free-2", &synthetic_rt("free0002")),
        ];
        let (url, served, server) =
            spawn_mock_refresh_server(replies.into_iter().map(|body| (200, body)).collect(), 0)
                .await;
        let _url_override = RefreshUrlOverrideGuard::set("*", url);
        let _clock = UnauthorizedClockForTest::set(Instant::now());
        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let rejection = unauthorized_rejection(401);

        // 账号 A：刷新成功但重试仍 401 ⇒ 上锁。
        let refreshed = refresh_after_unauthorized(locked.clone(), RefreshTrigger::Travel)
            .await
            .expect("A 首次应允许刷新");
        assert!(note_gateway_rejection(
            &refreshed,
            "status",
            Some(401),
            &rejection
        ));
        assert!(gateway_rejection_active(&refreshed));

        // 账号 B：不受 A 的锁影响。
        let current = crate::modules::account::find_account(free_id).expect("读取沙箱账号 B");
        assert!(
            should_retry_refresh_on_unauthorized(&current),
            "B 不应被 A 的断路器拦住"
        );
        assert!(
            refresh_after_unauthorized(current, RefreshTrigger::Credits)
                .await
                .is_some(),
            "B 的 401 仍应允许刷新一次"
        );

        // 回头再确认 A 仍被锁着。
        let locked_now = crate::modules::account::find_account(locked_id).expect("读取沙箱账号 A");
        assert!(gateway_rejection_active(&locked_now));
        assert!(!should_retry_refresh_on_unauthorized(&locked_now));
        server.abort();
        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst) - calls_before,
            2,
            "A、B 各刷一次"
        );
        assert_eq!(served.load(Ordering::SeqCst), 2);
        println!("locked_account_blocked=true other_account_refreshed=true refresh_requests=2");
    }

    // -----------------------------------------------------------------------
    // T1（issue #202 家族）：续期成功门槛、写回新鲜度、期限优先级、传输未知对账
    // -----------------------------------------------------------------------

    /// mock 刷新服务的回复方式。
    enum MockReply {
        /// 正常回一份 JSON。
        Json(u16, Value),
        /// **一个字节都不回直接断开**：`reqwest` 得到传输错误 → `http_request` 返回 `code == -1`。
        Hangup,
    }

    /// 起一个只服务 1 个请求的 mock 刷新服务，并在「请求已到达、响应还没回」的窗口里执行
    /// `hook`。
    ///
    /// `hook` 是这个用例组的关键：它精确复现「刷新请求在飞行中，用户用官方 OAuth 重登了
    /// 同一 UID」——重登走 `save_collected_account`，**不经过** `credentials.lock`，
    /// 因此只有把账号库改动夹在请求窗口里，才能证明写回前的代次核对真的生效。
    async fn spawn_refresh_server_with_hook<F>(
        reply: MockReply,
        hook: F,
    ) -> (String, tokio::task::JoinHandle<()>)
    where
        F: Fn() + Send + 'static,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定本地测试端口");
        let addr = listener.local_addr().expect("读取本地测试端口");
        let url = format!("http://{addr}/v2/plugin/auth/token/refresh");
        let handle = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            read_http_request(&mut socket).await;
            hook();
            match reply {
                MockReply::Hangup => {
                    let _ = socket.shutdown().await;
                }
                MockReply::Json(status, body) => {
                    let payload = serde_json::to_string(&body).expect("序列化 mock 响应");
                    let reason = if status == 200 { "OK" } else { "Error" };
                    let reply = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                    let _ = socket.shutdown().await;
                }
            }
        });
        (url, handle)
    }

    /// 刷新成功的 mock 响应（服务端轮换 RT）。
    fn success_response(access_token: &str, refresh_token: &str) -> MockReply {
        MockReply::Json(
            200,
            json!({
                "code": 0,
                "data": {
                    "accessToken": access_token,
                    "refreshToken": refresh_token,
                    "expiresIn": 7200,
                }
            }),
        )
    }

    /// 一个带完整凭据的账号（用于刷新链路用例）。
    fn refresh_fixture(id: &str, access_token: &str, refresh_token: &str) -> Value {
        let now = now_ms();
        json!({
            "id": id,
            "uid": format!("uid-{id}"),
            "variant": "cn",
            "access_token": access_token,
            "refresh_token": refresh_token,
            "expiresAt": now + 60_000,
            "refreshedAt": now - 100_000,
        })
    }

    /// 用例 B-1：落盘第一次失败 → 有界重试后成功，凭据落盘且计为成功。
    ///
    /// 旧实现是 `let _ = upsert_account(&account);`：保存错误被吞掉，界面/计数仍报成功，
    /// 而服务端已经把旧 RT 作废 —— 下次直接用旧 RT 刷成 `needs_relogin`。
    #[tokio::test]
    async fn refresh_retries_bounded_persist_and_succeeds() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let account = refresh_fixture("acc-persist-retry", "AT1", "RT1");
        seed_accounts(&account);

        let (url, server) =
            spawn_refresh_server_with_hook(success_response("AT2", "RT2"), || {}).await;
        let _override_guard = RefreshUrlOverrideGuard::set("acc-persist-retry", url);
        crate::modules::account::fail_injection::fail_next_saves(1);
        let result = refresh_account_token(account).await;
        crate::modules::account::fail_injection::clear();
        server.abort();

        assert_eq!(result["access_token"], "AT2", "{result}");
        assert_eq!(result["refresh_token"], "RT2", "{result}");
        assert_eq!(
            refresh_outcome(&result),
            Some(REFRESH_OUTCOME_REFRESHED),
            "落盘最终成功 → 正常成功路径：{result}"
        );
        assert!(
            result.get("refresh_failed_at").is_none(),
            "首次失败被重试救回：不该留失败诊断：{result}"
        );
        assert!(!has_relogin_marker(&result));

        let stored =
            crate::modules::account::find_account("acc-persist-retry").expect("账号必须还在库里");
        assert_eq!(stored["access_token"], "AT2", "新凭据必须落盘：{stored}");
        assert_eq!(stored["refresh_token"], "RT2", "{stored}");
        assert!(!has_relogin_marker(&stored));
    }

    /// 用例 B-2：落盘**持续**失败 → 有界重试后停在可诊断状态，不写 `needs_relogin`，
    /// 且成功计数不加一（outcome 是 `refreshed_persist_failed` + `refresh_failed_at`）。
    #[tokio::test]
    async fn refresh_persist_failure_is_bounded_and_not_counted_as_success() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let account = refresh_fixture("acc-persist-fail", "AT1", "RT1");
        seed_accounts(&account);

        let (url, server) =
            spawn_refresh_server_with_hook(success_response("AT2", "RT2"), || {}).await;
        let _override_guard = RefreshUrlOverrideGuard::set("acc-persist-fail", url);
        crate::modules::account::fail_injection::fail_next_saves(10);
        let result = refresh_account_token(account).await;
        let remaining = crate::modules::account::fail_injection::remaining();
        crate::modules::account::fail_injection::clear();
        server.abort();

        assert_eq!(
            remaining,
            10 - PERSIST_ATTEMPTS,
            "重试必须**有界**：注入 10 次只允许消费 {PERSIST_ATTEMPTS} 次"
        );
        assert_eq!(
            refresh_outcome(&result),
            Some(REFRESH_OUTCOME_PERSIST_FAILED),
            "没落盘就不算成功：{result}"
        );
        assert!(
            !has_relogin_marker(&result),
            "本地写不进去不是「账号失效」：不得写 needs_relogin：{result}"
        );
        assert!(
            result
                .get("refresh_failed_at")
                .is_some_and(|value| value.is_i64()),
            "必须留下失败诊断（保活/积分页据此显示「稍后重试」）：{result}"
        );
        let reason = result["refresh_failed_reason"].as_str().unwrap_or_default();
        assert!(reason.contains("账号库写入失败"), "{reason}");
        assert!(reason.contains("稍后自动重试"), "{reason}");

        // 盘上仍是旧一代（一次都没写进去），且没有被标记成需重登。
        let stored =
            crate::modules::account::find_account("acc-persist-fail").expect("账号必须还在库里");
        assert_eq!(stored["access_token"], "AT1", "{stored}");
        assert!(!has_relogin_marker(&stored), "{stored}");

        // 诊断通道必须看得见：事件日志记 `persist_failed/account_write_failed`，
        // 且**没有**记成 `refreshed`（否则诊断会把「没落盘」显示成一切正常）。
        let events = credential_events::recent(credential_events::MAX_EVENTS);
        let actions: Vec<(&str, &str)> = events
            .iter()
            .filter_map(|event| {
                Some((
                    event.get("action")?.as_str()?,
                    event.get("reason")?.as_str()?,
                ))
            })
            .collect();
        assert!(
            actions.contains(&(
                credential_events::ACTION_PERSIST_FAILED,
                credential_events::REASON_ACCOUNT_WRITE_FAILED
            )),
            "落盘失败必须留下 persist_failed 事件：{actions:?}"
        );
        assert!(
            !actions
                .iter()
                .any(|(action, _)| *action == credential_events::ACTION_REFRESHED),
            "没落盘就不许记 refreshed：{actions:?}"
        );
    }

    /// 用例 B-3：落盘失败后，**同一账号的后续调用**必须拿到新凭据，而不是被消耗的旧 RT。
    #[tokio::test]
    async fn pending_credentials_are_reused_after_persist_failure() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let stale = refresh_fixture("acc-pending", "AT1", "RT1");
        seed_accounts(&stale);

        let (url, server) =
            spawn_refresh_server_with_hook(success_response("AT2", "RT2"), || {}).await;
        let _override_guard = RefreshUrlOverrideGuard::set("acc-pending", url);
        crate::modules::account::fail_injection::fail_next_saves(10);
        let first = refresh_account_token(stale.clone()).await;
        server.abort();

        assert_eq!(
            refresh_outcome(&first),
            Some(REFRESH_OUTCOME_PERSIST_FAILED)
        );
        assert_eq!(first["refresh_token"], "RT2", "{first}");

        // 第二次调用：调用方手里还是**旧**快照（RT1 = 已被服务端消耗的那一个）。
        // 刷新请求本身打不通（本机不可达端口），但只要缓存生效，返回的必须已是 RT2。
        override_refresh_url("acc-pending");
        let second = refresh_account_token(stale).await;
        clear_refresh_url_override();
        crate::modules::account::fail_injection::clear();

        assert_eq!(
            second["access_token"], "AT2",
            "后续调用必须拿到新一代 access token：{second}"
        );
        assert_eq!(
            second["refresh_token"], "RT2",
            "绝不能把已被消耗的旧 RT 再交出去：{second}"
        );
        assert!(!has_relogin_marker(&second), "{second}");
    }

    #[tokio::test]
    async fn waiting_refresh_uses_pending_rotation_after_first_write_fails() {
        use base64::Engine;

        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let id = "pending-concurrent";
        let synthetic_rt = |jti: &str| {
            let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(json!({"jti": jti}).to_string());
            format!("e30.{claims}.{}", uuid::Uuid::new_v4().simple())
        };
        let account = refresh_fixture(
            id,
            &uuid::Uuid::new_v4().simple().to_string(),
            &synthetic_rt("first001-qa"),
        );
        seed_accounts(&account);
        let rotated_rt = synthetic_rt("rotated2-qa");
        let next = json!({"code": 0, "data": {
            "accessToken": uuid::Uuid::new_v4().simple().to_string(),
            "refreshToken": rotated_rt.clone(),
            "expiresIn": 7200,
        }});
        let (url, requests, server) =
            spawn_mock_refresh_server(vec![(200, next), (503, json!({"code": 503}))], 30).await;
        let _override_guard = RefreshUrlOverrideGuard::set(id, url);
        crate::modules::account::fail_injection::fail_next_saves(10);
        let (first, second) = tokio::join!(
            refresh_account_token(account.clone()),
            refresh_account_token(account),
        );
        crate::modules::account::fail_injection::clear();
        server.abort();
        assert_eq!(
            refresh_outcome(&first),
            Some(REFRESH_OUTCOME_PERSIST_FAILED)
        );

        // 契约（F20）：排队调用拿到内存中的新一代后**只重试持久化、不再发 HTTP**——
        // 旧 RT 不能在结果未知时再上送一次；因此 mock 只应收到第一次刷新那 1 个请求。
        assert_eq!(
            requests.load(Ordering::SeqCst),
            1,
            "排队调用不得对上游再发一次刷新请求"
        );
        assert_eq!(
            refresh_outcome(&second),
            Some(REFRESH_OUTCOME_PERSIST_FAILED),
            "写盘仍失败时按 persist_failed 返回，不得报成功：{second}"
        );
        assert_eq!(
            second["refresh_token"], rotated_rt,
            "排队调用必须使用内存中的新一代凭据（旧 RT 不得再被上送）"
        );

        let path = crate::modules::config::store_dir()
            .join(crate::modules::refresh_audit::REFRESH_AUDIT_FILE_NAME);
        let text = std::fs::read_to_string(path).expect("读取脱敏刷新审计");
        let audit: Vec<Value> = text
            .lines()
            .map(|row| serde_json::from_str(row).unwrap())
            .collect();
        assert_eq!(audit.len(), 1, "只有第一次真的发出了 HTTP 请求：{audit:?}");
        assert_eq!(audit[0]["prevRtJti"], "first001", "{audit:?}");
    }

    /// 用例 B-3b：删除账号必须顺手清掉它的进程内待落盘凭据。
    ///
    /// 造数走真实链路（与 B-3 同一套）：落盘失败 → `remember_pending_credentials` 留下一条 →
    /// 从生产入口 `account::delete_account` 删号。缓存键是 `account_identity`（`id` 优先、
    /// 回退 `uid`），所以删号时必须拿整条记录、而不是 `account_id` 字符串去算键。
    ///
    /// 不清的后果不是泄漏（上界「每账号 1 条」，`HashMap` insert 覆盖），而是脏状态留到进程
    /// 退出：下次排查「这个账号到底用哪一代令牌」会多出一条无法解释的记录。
    #[tokio::test]
    async fn deleting_account_clears_pending_credentials() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        const DELETED_ID: &str = "acc-pending-deleted";
        let stale = refresh_fixture(DELETED_ID, "AT1", "RT1");
        seed_accounts(&stale);

        let (url, server) =
            spawn_refresh_server_with_hook(success_response("AT2", "RT2"), || {}).await;
        let _override_guard = RefreshUrlOverrideGuard::set(DELETED_ID, url);
        crate::modules::account::fail_injection::fail_next_saves(10);
        let first = refresh_account_token(stale).await;
        server.abort();
        crate::modules::account::fail_injection::clear();

        assert_eq!(
            refresh_outcome(&first),
            Some(REFRESH_OUTCOME_PERSIST_FAILED),
            "{first}"
        );
        assert!(
            pending_credentials_store().contains_key(DELETED_ID),
            "造数：落盘失败后进程内必须留着一条待落盘凭据"
        );

        crate::modules::account::delete_account(DELETED_ID).expect("删除沙箱里的账号");

        assert!(
            crate::modules::account::find_account(DELETED_ID).is_none(),
            "账号本身必须已从账号库删除"
        );
        assert!(
            !pending_credentials_store().contains_key(DELETED_ID),
            "删除账号后不得再留着它的待落盘凭据"
        );
    }

    /// 用例 B-4：旧快照 + 期间同 UID 新登录 → 写回被拒，盘上代次不倒退。
    #[tokio::test]
    async fn stale_snapshot_write_back_is_rejected_after_relogin() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let stale = refresh_fixture("acc-stale-writeback", "AT1", "RT1");
        seed_accounts(&stale);

        // 请求在飞行中时，用户用官方 OAuth 重登了同一 UID（新的 id 复用、新的令牌）。
        let relogin = json!({
            "id": "acc-stale-writeback",
            "uid": "uid-acc-stale-writeback",
            "variant": "cn",
            "access_token": "AT-oauth",
            "refresh_token": "RT-oauth",
            "expiresAt": now_ms() + 3_600_000,
            "refreshedAt": now_ms() + 1_000,
        });
        let relogin_for_hook = relogin.clone();
        let (url, server) = spawn_refresh_server_with_hook(
            // 旧一代的 RT 已被轮换/顶掉 → 服务端回吊销。
            MockReply::Json(
                401,
                json!({"code": 12153, "message": "invalid_grant: Invalid refresh token"}),
            ),
            move || {
                crate::modules::account::save_accounts(std::slice::from_ref(&relogin_for_hook))
                    .expect("模拟重登写入账号库");
            },
        )
        .await;
        let _override_guard = RefreshUrlOverrideGuard::set("acc-stale-writeback", url);

        let result = refresh_account_token(stale).await;
        server.abort();

        let stored =
            crate::modules::account::find_account("acc-stale-writeback").expect("账号必须还在库里");
        assert_eq!(
            stored["access_token"], "AT-oauth",
            "旧任务不得把旧快照写回、盖掉刚重登的凭据：{stored}"
        );
        assert_eq!(stored["refresh_token"], "RT-oauth", "{stored}");
        assert!(
            !has_relogin_marker(&stored),
            "对已被顶掉的那一代做的结论不许扣到新登录态上：{stored}"
        );
        // 返回值是盘上的新登录态（adopt），不是旧一代的失败结论。
        assert_eq!(result["access_token"], "AT-oauth", "{result}");
        assert!(!has_relogin_marker(&result), "{result}");
        assert_eq!(refresh_outcome(&result), Some(REFRESH_OUTCOME_ADOPTED));
    }

    /// 用例 B-5：`code == -1` 且本地已出现新代次 → 判为已成功对账，不标失败。
    #[tokio::test]
    async fn transport_unknown_with_new_generation_is_reconciled_as_success() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let stale = refresh_fixture("acc-unknown-newer", "AT1", "RT1");
        seed_accounts(&stale);

        let relogin = json!({
            "id": "acc-unknown-newer",
            "uid": "uid-acc-unknown-newer",
            "variant": "cn",
            "access_token": "AT-oauth",
            "refresh_token": "RT-oauth",
            "expiresAt": now_ms() + 3_600_000,
            "refreshedAt": now_ms() + 1_000,
        });
        let relogin_for_hook = relogin.clone();
        let (url, server) = spawn_refresh_server_with_hook(MockReply::Hangup, move || {
            crate::modules::account::save_accounts(std::slice::from_ref(&relogin_for_hook))
                .expect("模拟重登写入账号库");
        })
        .await;
        let _override_guard = RefreshUrlOverrideGuard::set("acc-unknown-newer", url);

        let result = refresh_account_token(stale).await;
        server.abort();

        assert_eq!(
            result["access_token"], "AT-oauth",
            "对账到新一代凭据就该采信它：{result}"
        );
        assert_eq!(refresh_outcome(&result), Some(REFRESH_OUTCOME_ADOPTED));
        assert!(
            result.get("refresh_failed_at").is_none(),
            "传输未知 + 已出现新代次不是失败：{result}"
        );
        assert!(!has_relogin_marker(&result), "{result}");
        let stored =
            crate::modules::account::find_account("acc-unknown-newer").expect("账号必须还在库里");
        assert_eq!(stored["access_token"], "AT-oauth", "{stored}");
    }

    /// 用例 B-6：`code == -1` 且**没有**新代次 → 暂时失败（不写 `needs_relogin`）。
    #[tokio::test]
    async fn transport_unknown_without_new_generation_is_temporary() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let account = refresh_fixture("acc-unknown-plain", "AT1", "RT1");
        seed_accounts(&account);

        // 本机不可达端口：连接直接失败，`http_request` 返回 `code == -1`。
        override_refresh_url("acc-unknown-plain");
        let result = refresh_account_token(account).await;
        clear_refresh_url_override();

        assert!(
            result
                .get("refresh_failed_at")
                .is_some_and(|value| value.is_i64()),
            "没有新代次就是暂时失败，要留诊断：{result}"
        );
        assert!(
            !has_relogin_marker(&result),
            "传输错误不是吊销：不得写 needs_relogin：{result}"
        );
        assert_eq!(
            result["access_token"], "AT1",
            "暂时失败必须保留原凭据：{result}"
        );
        assert_eq!(result["refresh_token"], "RT1", "{result}");
        assert_eq!(refresh_outcome(&result), Some(REFRESH_OUTCOME_REFRESHED));
    }

    /// F20 核心验收：上游已消费 RT 但响应丢失（请求到达后连接被断开）=> 模拟进程重启后，
    /// 旧代 RT 的重试 HTTP 次数必须为 0（先 request_in_progress，残余 marker 过期后
    /// response_unknown），而不是拿旧 RT 再刷一次。
    #[tokio::test]
    async fn response_lost_after_upstream_consumption_never_replays_old_generation() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let account = refresh_fixture("acc-response-lost", "AT1", "RT1");
        seed_accounts(&account);

        // mock：读到请求后**不写响应**直接断开连接 => 传输层 Unknown（请求可能已被服务端消费）。
        let (url, server) = spawn_refresh_server_with_hook(MockReply::Hangup, || {}).await;
        let _override_guard = RefreshUrlOverrideGuard::set("acc-response-lost", url);
        let calls_before = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let first = refresh_account_token(account.clone()).await;
        server.abort();

        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before + 1,
            "第一次请求确实发出：{first}"
        );
        assert_eq!(
            refresh_outcome(&first),
            Some(REFRESH_OUTCOME_RESPONSE_UNKNOWN),
            "响应丢失必须按结果未知处理：{first}"
        );
        assert!(
            matches!(
                crate::modules::credential_owner::read_inflight_marker("acc-response-lost"),
                crate::modules::credential_owner::InflightMarkerState::Present(_)
            ),
            "结果未知必须保留持久 inflight marker（重启后据此 fail closed）"
        );

        // 模拟进程重启：只清进程内状态；marker / owner 状态都在盘上。
        reset_process_state_for_test();
        let calls_after_restart = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let second = refresh_account_token(account.clone()).await;
        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_after_restart,
            "重启后旧代 RT 的重试次数必须为 0：{second}"
        );
        assert_eq!(
            refresh_outcome(&second),
            Some(REFRESH_OUTCOME_BLOCKED),
            "{second}"
        );
        assert_eq!(
            refresh_skip_reason(&second),
            Some("request_in_progress"),
            "5 分钟内的 marker 先按「另一个刷新进行中」阻断：{second}"
        );

        // 把 marker 拨老（模拟崩溃残留超过 5 分钟）：仍必须 0 请求，并升级为 response_unknown。
        let dir = crate::modules::config::store_dir().join("inflight");
        for entry in std::fs::read_dir(&dir).expect("读 inflight 目录").flatten() {
            let path = entry.path();
            if path.extension().and_then(|v| v.to_str()) != Some("json") {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("读 marker");
            let mut value: Value = serde_json::from_str(&text).expect("解析 marker");
            value["startedAt"] = json!(1_600_000_000_000i64);
            std::fs::write(&path, value.to_string()).expect("写回旧 marker");
        }
        let calls_before_stale = REFRESH_HTTP_CALLS.load(Ordering::SeqCst);
        let third = refresh_account_token(account).await;
        assert_eq!(
            REFRESH_HTTP_CALLS.load(Ordering::SeqCst),
            calls_before_stale,
            "残余 marker 过期后也只能阻断，不得重放旧代：{third}"
        );
        assert_eq!(
            refresh_outcome(&third),
            Some(REFRESH_OUTCOME_BLOCKED),
            "{third}"
        );
        assert_eq!(
            refresh_skip_reason(&third),
            Some("response_unknown"),
            "{third}"
        );
    }

    /// 用例 B-7：刷新期限的优先级与 `0` 占位值。
    ///
    /// 旧实现有两处错：① `norm_ts(0)` 返回 `Some(0)`，把「未设置」当成有效时刻；
    /// ② 先取绝对字段、取不到就退到 `auth_raw` 的**旧值**，最后才看本次的
    /// `refreshExpiresIn` —— 于是「响应只给相对有效期」时会被过时旧值顶掉。
    #[test]
    fn refresh_response_expiry_priority_and_zero_placeholder() {
        let now = now_ms();
        let base = json!({
            "id": "acc-exp",
            "refresh_token": "RT1",
            "refreshExpiresAt": 1_600_000_000_000i64,
            "auth_raw": {"refreshExpiresAt": 1_600_000_000_000i64},
        });

        // 1. `refreshExpiresAt: 0`（占位值）+ `refreshExpiresIn` → 用相对值，不用 0、不用旧值。
        let mut account = base.clone();
        let ok = apply_refresh_response(
            &mut account,
            &json!({
                "code": 0,
                "data": {
                    "accessToken": "AT2",
                    "refreshToken": "RT2",
                    "refreshExpiresAt": 0,
                    "refreshExpiresIn": 3600,
                }
            }),
        );
        assert!(ok, "成功响应必须返回 true");
        let exp = account["refreshExpiresAt"]
            .as_i64()
            .expect("必须写明到期时刻");
        assert!(
            (exp - (now + 3_600_000)).abs() < 60_000,
            "应当是「现在 + 3600s」，实际 {exp}"
        );

        // 2. 只给相对值、且账上带着**过时**的旧绝对时间 → 本次相对值优先。
        let mut account = base.clone();
        assert!(apply_refresh_response(
            &mut account,
            &json!({
                "code": 0,
                "data": {"accessToken": "AT2", "refreshToken": "RT2", "refreshExpiresIn": 60}
            })
        ));
        let exp = account["refreshExpiresAt"]
            .as_i64()
            .expect("必须写明到期时刻");
        assert!(
            (exp - (now + 60_000)).abs() < 60_000,
            "本次响应的相对有效期必须压过旧值，实际 {exp}"
        );

        // 3. 本次响应给了绝对时间 → 绝对时间优先于相对值。
        let mut account = base.clone();
        let absolute = now + 7_200_000;
        assert!(apply_refresh_response(
            &mut account,
            &json!({
                "code": 0,
                "data": {
                    "accessToken": "AT2",
                    "refreshToken": "RT2",
                    "refreshExpiresAt": absolute,
                    "refreshExpiresIn": 60,
                }
            })
        ));
        assert_eq!(account["refreshExpiresAt"].as_i64(), Some(absolute));

        // 4. 两个字段都没有 → 沿用旧值（绝不写成 0/现在）。
        let mut account = base.clone();
        assert!(apply_refresh_response(
            &mut account,
            &json!({"code": 0, "data": {"accessToken": "AT2", "refreshToken": "RT2"}})
        ));
        assert_eq!(
            account["refreshExpiresAt"].as_i64(),
            Some(1_600_000_000_000),
            "没有本次有效期时保留旧值"
        );

        // 5. `refreshExpiresAt` 非法（负数 / 字符串垃圾）同样退到相对值。
        for placeholder in [json!(-1), json!("not-a-ts")] {
            let mut account = base.clone();
            assert!(apply_refresh_response(
                &mut account,
                &json!({
                    "code": 0,
                    "data": {
                        "accessToken": "AT2",
                        "refreshToken": "RT2",
                        "refreshExpiresAt": placeholder,
                        "refreshExpiresIn": 120,
                    }
                })
            ));
            let exp = account["refreshExpiresAt"]
                .as_i64()
                .expect("必须写明到期时刻");
            assert!(
                (exp - (now + 120_000)).abs() < 60_000,
                "非法占位值 {placeholder} 不得压掉本次相对有效期，实际 {exp}"
            );
        }

        // 6. `expiresAt: 0`（access token 的占位值）→ 落到 `expiresIn` 上。
        let mut account = base.clone();
        assert!(apply_refresh_response(
            &mut account,
            &json!({
                "code": 0,
                "data": {"accessToken": "AT2", "refreshToken": "RT2", "expiresAt": 0, "expiresIn": 7200}
            })
        ));
        let exp = account["expiresAt"].as_i64().expect("必须写明到期时刻");
        assert!(
            (exp - (now + 7_200_000)).abs() < 60_000,
            "expiresAt=0 必须退到 expiresIn，实际 {exp}"
        );
    }

    // -----------------------------------------------------------------------
    // 进程内待落盘凭据（`PENDING_CREDENTIALS`）的生命周期
    //
    // 上面 B-3 只覆盖「一次落盘失败 + 紧接着的第二次调用」，本组补的是
    // **长时间多账号运行**才会暴露的两件事：失效条件是否真的删条目、条目数上界。
    // -----------------------------------------------------------------------

    /// 落盘失败留下的那一代，**不得**跨重登继续生效。
    ///
    /// 场景：第一次续期拿到 AT2/RT2 但落盘失败（缓存以 RT1 为「已消耗」）；用户随后用
    /// 官方客户端重登，凭据换成第四代。此时缓存的失效条件（调用方手里的 RT 仍是 RT1）
    /// 不成立，且缓存里的 RT2 也不是盘上那一代 —— 必须**删除**，既不能替换，也不能留着。
    #[test]
    fn pending_credentials_do_not_survive_a_relogin() {
        let identity = "acc-pending-lifecycle-relogin";
        let prior = json!({
            "id": identity,
            "uid": "uid-pending-lifecycle",
            "variant": "cn",
            "access_token": "AT1",
            "refresh_token": "RT1",
            "expiresAt": now_ms(),
        });
        let mut renewed = prior.clone();
        renewed["access_token"] = json!("AT2");
        renewed["refresh_token"] = json!("RT2");
        remember_pending_credentials(identity, "RT1", &renewed);
        assert!(
            pending_credentials_store().contains_key(identity),
            "前置条件：落盘失败后缓存里必须有条目"
        );

        let mut relogged = prior.clone();
        relogged["access_token"] = json!("AT-oauth");
        relogged["refresh_token"] = json!("RT-oauth");
        assert!(
            !overlay_pending_credentials(&mut relogged),
            "重登后的账号不许被上一代的缓存替换"
        );
        assert_eq!(relogged["refresh_token"], "RT-oauth", "{relogged}");
        assert_eq!(relogged["access_token"], "AT-oauth", "{relogged}");
        assert!(
            !pending_credentials_store().contains_key(identity),
            "盘上已是另一代时必须删条目：留着只会在将来误覆盖新登录态"
        );
        forget_pending_credentials(identity);
    }

    /// 条目数上界：**每个账号身份最多 1 条**，不是「每次调用新增一条」。
    ///
    /// 键是账号身份（`id` 优先、回退 `uid`），重复失败是整条覆盖。这条钉住「长期保活
    /// 反复落盘失败也不会让表随调用次数增长」，以及「不同账号互不覆盖」。
    #[test]
    fn pending_credentials_are_bounded_to_one_entry_per_account() {
        let first = "acc-pending-bound-first";
        let second = "acc-pending-bound-second";
        for round in 0..20 {
            let account = json!({
                "id": first,
                "uid": "uid-pending-bound",
                "variant": "cn",
                "access_token": format!("AT-{round}"),
                "refresh_token": format!("RT-{round}"),
            });
            remember_pending_credentials(first, &format!("consumed-{round}"), &account);
        }
        let (entries, consumed) = {
            let store = pending_credentials_store();
            (
                store.keys().filter(|key| key.as_str() == first).count(),
                store
                    .get(first)
                    .map(|pending| pending.consumed_refresh_token.clone()),
            )
        };
        assert_eq!(entries, 1, "同一账号重复失败只能有 1 条");
        assert_eq!(
            consumed.as_deref(),
            Some("consumed-19"),
            "后一次失败必须整条覆盖前一次（否则会拿更旧的一代去对账）"
        );

        remember_pending_credentials(second, "consumed-second", &json!({"access_token": "AT-b"}));
        {
            let store = pending_credentials_store();
            assert!(
                store.contains_key(first) && store.contains_key(second),
                "键是账号身份：另一个账号不得覆盖第一个"
            );
        }
        forget_pending_credentials(first);
        forget_pending_credentials(second);
    }

    // -----------------------------------------------------------------------
    // Q23：客户端激活态账号禁止自动续期
    // -----------------------------------------------------------------------

    /// 纯判定矩阵：身份不匹配一律不算激活；进程在跑、或 2 小时内用过才算。
    ///
    /// 两条判据的边界（恰好 2 小时 / 超 1 毫秒）都在这里锁定，改常量必须改这条用例。
    #[test]
    fn active_client_decision_matrix() {
        const NOW: i64 = 1_763_000_000_000;
        assert!(
            !active_client_decision(false, true, Some(NOW), NOW),
            "live 登录的是别的号：绝不能判成激活（否则这个账号永远不续期）"
        );
        assert!(!active_client_decision(false, false, Some(NOW), NOW));
        assert!(
            active_client_decision(true, true, None, NOW),
            "主判据：身份匹配 + 客户端进程在跑"
        );
        assert!(
            active_client_decision(true, false, Some(NOW - ACTIVE_CLIENT_IDLE_MS), NOW),
            "辅判据：lastUsedAt 恰好 2 小时前仍算激活"
        );
        assert!(
            !active_client_decision(true, false, Some(NOW - ACTIVE_CLIENT_IDLE_MS - 1), NOW),
            "超过 2 小时且进程没在跑 → 不算激活，照旧续期"
        );
        assert!(
            !active_client_decision(true, false, None, NOW),
            "没有 lastUsedAt 也没有进程 → 不算激活"
        );
        assert!(
            !active_client_decision(true, false, Some(0), NOW),
            "非正时间戳等于「从未记录」，不能当激活"
        );
    }

    /// live 身份匹配：uid 优先（与切号写回同源），缺 uid 时退回 email（忽略大小写）。
    #[test]
    fn live_identity_matches_uid_then_email() {
        let account = json!({"id": "acc-id", "uid": "uid-1", "email": "User@Example.com"});
        assert!(live_identity_matches(
            &account,
            &json!({"account": {"uid": "uid-1"}})
        ));
        assert!(!live_identity_matches(
            &account,
            &json!({"account": {"uid": "uid-2"}})
        ));
        // 账号只有 email（历史数据 / 只带展示字段的记录）时，live 的三个落点都要认。
        let email_only = json!({"id": "acc-mail", "email": "user@example.com"});
        assert!(live_identity_matches(
            &email_only,
            &json!({"email": "USER@example.com"})
        ));
        assert!(live_identity_matches(
            &email_only,
            &json!({"account": {"email": "user@example.com"}})
        ));
        assert!(live_identity_matches(
            &email_only,
            &json!({"auth": {"email": "user@example.com"}})
        ));
        assert!(!live_identity_matches(
            &email_only,
            &json!({"email": "other@example.com"})
        ));
        // 两边都取不到身份：按「不是同一个」处理（宁可不拦也不误刷？不——这里是判激活，
        // 判不出身份就不许判激活，否则会把别人的账号永久停掉）。
        assert!(!live_identity_matches(
            &json!({"id": "acc-none"}),
            &json!({"email": "user@example.com"})
        ));
    }

    /// Q23 夹具：账号库里这条记录正被官方客户端使用。
    ///
    /// - live 认证文件里 `account.uid` 与它一致（判据 1 成立）；
    /// - `lastUsedAt` = 1 分钟前（辅判据成立，**不依赖**跑测试的机器上装没装客户端）；
    /// - 剩余不足硬兜底 3 天（本轮一定是保活候选，闸门失效就会真的发请求）。
    fn active_client_fixture(id: &str) -> Value {
        let now = now_ms();
        json!({
            "id": id,
            "uid": format!("uid-{id}"),
            "variant": "cn",
            "access_token": "at-active",
            "refresh_token": "rt-active",
            "expiresAt": now + 2 * DAY_MS,
            "refreshedAt": now + 2 * DAY_MS - 28 * DAY_MS,
            "lastUsedAt": now - 60_000,
        })
    }

    /// 把 live 认证文件写成「当前登录的就是这个 uid」。
    fn write_active_live_auth(account: &Value) {
        let uid = account["uid"].as_str().expect("夹具必须有 uid");
        let now = now_ms();
        write_live_auth_file(
            WbVariant::Cn,
            &live_auth_json(uid, "at-live", "rt-live", now, now + HOUR_MS),
        );
    }

    /// live 写成「同一个 uid、**同一对令牌**」：`differs_from` 为假，因此不会走 adopt，
    /// 手动续期能真的打到刷新接口（这里要验的是闸门是否放行，不是 adopt 是否生效）。
    fn write_same_credentials_live_auth(account: &Value) {
        let uid = account["uid"].as_str().expect("夹具必须有 uid");
        write_live_auth_file(
            WbVariant::Cn,
            &live_auth_json(
                uid,
                account["access_token"].as_str().expect("夹具必须有 AT"),
                account["refresh_token"].as_str().expect("夹具必须有 RT"),
                account["refreshedAt"]
                    .as_i64()
                    .expect("夹具必须有 refreshedAt"),
                account["expiresAt"].as_i64().expect("夹具必须有 expiresAt"),
            ),
        );
    }

    /// 验收 1（保活）：客户端激活态账号在保活轮次里 **0 次**刷新请求。
    ///
    /// 契约变化（本轮补丁）：旧实现整轮跳过、账号库一个字节不改，于是「客户端已经轮换
    /// 过这一代」这件事永远没人记下来。现在改成 **只读回填**：仍然 0 次刷新请求，但要把
    /// live 的新凭据接进账号库，并把所有权记成 official_client（客户端持有，本工具不抢刷）。
    #[tokio::test]
    async fn keepalive_adopts_active_client_new_credentials_with_zero_requests() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let account = active_client_fixture("acc-active-keepalive");
        write_active_live_auth(&account);
        let before = seed_accounts(&account);

        let response = json!({"code": 0, "data": {
            "accessToken": "AT-new", "refreshToken": "RT-new", "expiresIn": 7200,
        }});
        let (url, requests, server) =
            spawn_mock_refresh_server(vec![(200, response.clone()), (200, response)], 0).await;
        let _url_guard = RefreshUrlOverrideGuard::set("*", url);

        let summary = run_keepalive_cycle().await;
        server.abort();

        assert_eq!(
            requests.load(Ordering::SeqCst),
            0,
            "激活态账号必须 0 次刷新请求（一次重放就吊销整个令牌族）：{summary}"
        );
        assert_eq!(summary["processed"], json!(1), "{summary}");
        assert_eq!(summary["needsRelogin"], json!(0), "{summary}");
        let account_row = &summary["accounts"][0];
        assert_eq!(account_row["status"], "processed", "{summary}");
        assert_eq!(account_row["outcome"], "live_adopted", "{summary}");

        // 「客户端写入之后及时接上」的验收点：账号库里必须是 live 新一代的令牌。
        let after: Value = serde_json::from_str(
            &std::fs::read_to_string(crate::modules::config::accounts_file()).expect("读取账号库"),
        )
        .expect("账号库是 JSON");
        assert_eq!(
            after[0]["refresh_token"],
            json!("rt-live"),
            "必须回填客户端新一代的 refresh token：{after}"
        );
        assert_eq!(after[0]["access_token"], json!("at-live"), "{after}");
        assert_ne!(
            std::fs::read(crate::modules::config::accounts_file()).expect("读取账号库"),
            before,
            "回填必须真的写进账号库（否则下一次续期仍是死票）"
        );
        // 凭证事件里也不能出现任何「续期过 / 续期失败」的结论。
        assert!(
            credential_events::recent(10)
                .iter()
                .all(|event| event["action"] != ACTION_REFRESHED
                    && event["action"] != ACTION_REFRESH_FAILED),
            "只读回填不得记成 refreshed / refresh_failed"
        );
    }

    /// 契约（CONTRACT-V2-FROZEN 第 2 节）：Manual **不得**绕过 active-client 闸门。
    ///
    /// 旧实现把 Manual 当逃生口；v2 之后手动「立即续期」与自动触发走完全相同的
    /// owner/代次判定，命中 active_client 时 0 请求、0 账号库写入，只在响应里给
    /// refreshSkipped=official_client_active 与恢复文案（恢复靠安全交接或 OAuth）。
    #[tokio::test]
    async fn manual_refresh_is_blocked_by_same_active_client_gate() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let account = active_client_fixture("acc-active-manual");
        write_same_credentials_live_auth(&account);
        seed_accounts(&account);

        let response = json!({"code": 0, "data": {
            "accessToken": "AT-forced", "refreshToken": "RT-forced", "expiresIn": 7200,
        }});
        let (url, requests, server) =
            spawn_mock_refresh_server(vec![(200, response), (200, json!({"code": 0}))], 0).await;
        let _url_guard = RefreshUrlOverrideGuard::set("*", url);

        let refreshed = refresh_account_token(account).await;
        server.abort();

        assert_eq!(
            requests.load(Ordering::SeqCst),
            0,
            "Manual 与自动触发同规则：active_client 必须 0 请求"
        );
        assert_eq!(refresh_outcome(&refreshed), Some(REFRESH_OUTCOME_BLOCKED));
        assert_eq!(
            refresh_skip_reason(&refreshed),
            Some("official_client_active")
        );
    }

    /// 验收 2（惰性刷新）：积分/签到/旅行入口（`ensure_fresh_token`）同样 0 次请求。
    #[tokio::test]
    async fn ensure_fresh_token_skips_active_client_account() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let mut account = active_client_fixture("acc-active-lazy");
        // 让 access token 落到「临期」：闸门失效时 `ensure_fresh_token` 必然去刷新。
        account["expiresAt"] = json!(now_ms() + 60_000);
        write_active_live_auth(&account);
        seed_accounts(&account);

        let response = json!({"code": 0, "data": {
            "accessToken": "AT-new", "refreshToken": "RT-new", "expiresIn": 7200,
        }});
        let (url, requests, server) =
            spawn_mock_refresh_server(vec![(200, response.clone()), (200, response)], 0).await;
        let _url_guard = RefreshUrlOverrideGuard::set("*", url);

        let ensured = ensure_fresh_token_with_trigger(
            account.clone(),
            &json!({"lazy_refresh_hours": 24}),
            RefreshTrigger::Credits,
        )
        .await;
        server.abort();

        assert_eq!(
            requests.load(Ordering::SeqCst),
            0,
            "临期判定命中也不许对激活态账号发刷新请求"
        );
        assert_eq!(refresh_outcome(&ensured), Some(REFRESH_OUTCOME_BLOCKED));
        assert_eq!(
            refresh_skip_reason(&ensured),
            Some("official_client_active"),
            "激活态由统一闸门阻断（机器码 official_client_active）"
        );
        assert_eq!(
            ensured["access_token"], "at-active",
            "跳过时不得改动凭据，调用方照常拿原 access token 去查询"
        );
    }

    /// 验收 3（复核）：带未确认标记的激活态账号复核时 0 请求，且**不写冷却起点**
    /// （写了就等于把「客户端还开着」谎报成「复核失败」，客户端退出后还要白等一个退避窗口）。
    #[tokio::test]
    async fn verify_relogin_skips_active_client_without_advancing_cooldown() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let now = now_ms();
        let mut account = active_client_fixture("acc-active-verify");
        account["needs_relogin"] = json!(true);
        account["needs_relogin_reason"] = json!("刷新失败：invalid_grant（历史文案，未确认）");
        account["needs_relogin_since"] = json!(now - 10 * DAY_MS);
        account["needs_relogin_fail_count"] = json!(2);
        // 冷却早已过去：不写闸门的话这里一定会发起复核请求。
        account["needs_relogin_checked_at"] = json!(now - 10 * HOUR_MS);
        write_active_live_auth(&account);
        seed_accounts(&account);

        let response = json!({"code": 0, "data": {
            "accessToken": "AT-new", "refreshToken": "RT-new", "expiresIn": 7200,
        }});
        let (url, requests, server) =
            spawn_mock_refresh_server(vec![(200, response.clone()), (200, response)], 0).await;
        let _url_guard = RefreshUrlOverrideGuard::set("*", url);

        let result = verify_relogin("acc-active-verify").await;
        server.abort();

        assert_eq!(
            requests.load(Ordering::SeqCst),
            0,
            "激活态账号复核必须 0 请求：{result}"
        );
        assert_eq!(result["skipped"], "active_client", "{result}");
        assert_eq!(result["verified"], json!(false), "{result}");
        let stored =
            crate::modules::account::find_account("acc-active-verify").expect("账号仍在库里");
        assert_eq!(
            stored["needs_relogin_checked_at"],
            json!(now - 10 * HOUR_MS),
            "跳过不是「复核失败」：冷却起点一个字都不许动：{stored}"
        );
        assert_eq!(
            stored["needs_relogin_fail_count"],
            json!(2),
            "跳过不得让失败计数膨胀：{stored}"
        );
    }

    /// 反向对照：live 登录的是**别的**账号时不算激活，保活照旧刷新。
    ///
    /// 没有这条对照，上面几条「0 请求」在闸门被改成恒 `true` 时也依然会绿。
    #[tokio::test]
    async fn keepalive_still_refreshes_when_live_belongs_to_another_account() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let account = active_client_fixture("acc-active-other");
        let now = now_ms();
        // live 里是另一个 uid：客户端登的是别的号，不能判这个账号激活。
        write_live_auth_file(
            WbVariant::Cn,
            &live_auth_json("uid-someone-else", "at-live", "rt-live", now, now + HOUR_MS),
        );
        seed_accounts(&account);

        let response = json!({"code": 0, "data": {
            "accessToken": "AT-new", "refreshToken": "RT-new", "expiresIn": 7200,
        }});
        let (url, requests, server) =
            spawn_mock_refresh_server(vec![(200, response.clone()), (200, response)], 0).await;
        let _url_guard = RefreshUrlOverrideGuard::set("*", url);

        let summary = run_keepalive_cycle().await;
        server.abort();

        assert_eq!(
            requests.load(Ordering::SeqCst),
            1,
            "live 属于别的账号时必须照旧续期：{summary}"
        );
        assert_eq!(summary["processed"], json!(1), "{summary}");
        assert!(
            summary["skipped"].get("active_client").is_none(),
            "不该出现 active_client 跳过：{summary}"
        );
    }

    // -----------------------------------------------------------------------
    // Q24：已确认吊销后永久停止自动重试
    // -----------------------------------------------------------------------

    /// 服务端确认吊销的标记（`12153`，刷新分级器写下的原样文案）。
    const CONFIRMED_REASON: &str = "续期被拒（code=12153）：invalid_grant: Invalid refresh token";

    /// Q24 夹具：已确认吊销的账号（令牌齐全，因此「不发请求」只能来自闸门，
    /// 不是「没有 refresh token 可试」）。
    fn confirmed_revoked_fixture(id: &str) -> Value {
        json!({
            "id": id,
            "uid": format!("uid-{id}"),
            "variant": "cn",
            "access_token": "at-revoked",
            "refresh_token": "rt-revoked",
            "expiresAt": now_ms() - 60_000,
            "refreshedAt": now_ms() - 30 * DAY_MS,
            "needs_relogin": true,
            "needs_relogin_reason": CONFIRMED_REASON,
            "needs_relogin_since": now_ms() - 3 * DAY_MS,
            "needs_relogin_fail_count": 9,
            "needs_relogin_checked_at": now_ms() - 10 * HOUR_MS,
            "needs_relogin_last_result": "failed",
        })
    }

    /// 确定性判定：吊销前缀算，缺 refresh token（明文且**现在仍然没有** RT）也算。
    #[test]
    fn deterministic_relogin_covers_revoked_and_missing_token() {
        let revoked = confirmed_revoked_fixture("acc-det-revoked");
        assert!(is_deterministic_relogin(&revoked));
        assert!(has_confirmed_revocation(&revoked));

        // 缺 refresh token：明文、现在也没有 RT → 确定性。
        let mut no_rt = json!({
            "id": "acc-det-nort",
            "access_token": "at",
            "needs_relogin": true,
        });
        no_rt["needs_relogin_reason"] = json!(MISLABELED_RELOGIN_REASONS[0]);
        assert!(has_confirmed_revocation(&no_rt));

        // RT 被补回来（重新导入 / 采纳 live）→ 立刻恢复自动续期，不许永久停用。
        let mut restored = no_rt.clone();
        restored["refresh_token"] = json!("rt-restored");
        assert!(
            !has_confirmed_revocation(&restored),
            "RT 回来后必须允许自动续期，否则账号被永久停在「已确认吊销」"
        );

        // 信封账号上的同一条文案是 R6-02 的历史误标 → 不算确定性，留给惰性清理。
        let mut envelope_acc = json!({
            "id": "acc-det-envelope",
            "access_token": envelope(),
            "refresh_token": envelope(),
            "needs_relogin": true,
        });
        envelope_acc["needs_relogin_reason"] = json!(MISLABELED_RELOGIN_REASONS[0]);
        assert!(
            !has_confirmed_revocation(&envelope_acc),
            "信封账号的「缺 RT」是误标，判成确定性会让 R6-02 的清理路径永远走不到"
        );

        // 历史文案（没有前缀）仍然算「未确认」，保留一次自愈机会。
        let mut historical = confirmed_revoked_fixture("acc-det-historical");
        historical["needs_relogin_reason"] = json!("刷新失败：invalid_grant");
        assert!(!has_confirmed_revocation(&historical));
    }

    /// 验收 1（复核）：确认吊销的账号**不再复核**——0 请求，且
    /// `needs_relogin_fail_count` / `needs_relogin_checked_at` 一个字都不动。
    #[tokio::test]
    async fn confirmed_revocation_stops_verify_and_keeps_fail_count() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let account = confirmed_revoked_fixture("acc-confirmed-verify");
        let fail_count = account["needs_relogin_fail_count"].clone();
        let checked_at = account["needs_relogin_checked_at"].clone();
        seed_accounts(&account);

        // 冷却是唯一可能拦住的「软」理由：这里让它早就过期，只剩确定性判定能拦住。
        assert!(!should_verify_relogin(&account, now_ms()));
        assert_eq!(verify_plan(&account, now_ms()), VerifyPlan::SkipRevoked);

        let response = json!({"code": 0, "data": {
            "accessToken": "AT-new", "refreshToken": "RT-new", "expiresIn": 7200,
        }});
        let (url, requests, server) =
            spawn_mock_refresh_server(vec![(200, response.clone()), (200, response)], 0).await;
        let _url_guard = RefreshUrlOverrideGuard::set("*", url);

        let result = verify_relogin("acc-confirmed-verify").await;
        server.abort();

        assert_eq!(
            requests.load(Ordering::SeqCst),
            0,
            "确认吊销的账号一次复核请求都不许发：{result}"
        );
        assert_eq!(result["skipped"], "revoked", "{result}");
        let stored =
            crate::modules::account::find_account("acc-confirmed-verify").expect("账号仍在库里");
        assert_eq!(
            stored["needs_relogin_fail_count"], fail_count,
            "失败计数不得再增长：{stored}"
        );
        assert_eq!(
            stored["needs_relogin_checked_at"], checked_at,
            "复核时间不得再被推进：{stored}"
        );
    }

    /// 验收 2（惰性刷新 + 401 重试链）：确认吊销的账号两条路都不再发请求。
    #[tokio::test]
    async fn confirmed_revocation_blocks_lazy_refresh_and_unauthorized_retry() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let account = confirmed_revoked_fixture("acc-confirmed-lazy");
        seed_accounts(&account);

        let response = json!({"code": 0, "data": {
            "accessToken": "AT-new", "refreshToken": "RT-new", "expiresIn": 7200,
        }});
        let (url, requests, server) =
            spawn_mock_refresh_server(vec![(200, response.clone()), (200, response)], 0).await;
        let _url_guard = RefreshUrlOverrideGuard::set("*", url);

        let ensured = ensure_fresh_token_with_trigger(
            account.clone(),
            &json!({"lazy_refresh_hours": 24}),
            RefreshTrigger::Credits,
        )
        .await;
        assert_eq!(
            requests.load(Ordering::SeqCst),
            0,
            "确认吊销的账号不许走惰性刷新"
        );
        assert_eq!(
            ensured["access_token"], "at-revoked",
            "凭据不得被改动（只保留给用户手动重登）"
        );

        // 401 单次刷新重试链：前置守卫必须为假，且 `refresh_after_unauthorized` 直接放弃。
        assert!(
            !should_retry_refresh_on_unauthorized(&account),
            "确认吊销的账号不许再走 401 刷新重试"
        );
        let retried = refresh_after_unauthorized(account.clone(), RefreshTrigger::Credits).await;
        assert!(retried.is_none(), "401 重试链必须直接放弃，不刷新");
        assert_eq!(
            requests.load(Ordering::SeqCst),
            0,
            "两条自动路径合计 0 次请求"
        );
        server.abort();

        let stored =
            crate::modules::account::find_account("acc-confirmed-lazy").expect("账号仍在库里");
        assert_eq!(stored["needs_relogin_fail_count"], json!(9));
    }

    /// 验收 3（保活）：确认吊销的账号被逐账号过滤，0 请求、账号库逐字节不变。
    #[tokio::test]
    async fn confirmed_revocation_is_skipped_by_keepalive() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let account = confirmed_revoked_fixture("acc-confirmed-keepalive");
        let before = seed_accounts(&account);

        let response = json!({"code": 0, "data": {
            "accessToken": "AT-new", "refreshToken": "RT-new", "expiresIn": 7200,
        }});
        let (url, requests, server) =
            spawn_mock_refresh_server(vec![(200, response.clone()), (200, response)], 0).await;
        let _url_guard = RefreshUrlOverrideGuard::set("*", url);

        let summary = run_keepalive_cycle().await;
        server.abort();

        assert_eq!(
            requests.load(Ordering::SeqCst),
            0,
            "保活不得再请求确认吊销的账号：{summary}"
        );
        assert_eq!(summary["skipped"]["revoked"], json!(1), "{summary}");
        assert_eq!(summary["candidates"], json!(0), "{summary}");
        assert_eq!(
            std::fs::read(crate::modules::config::accounts_file()).expect("读取账号库"),
            before,
            "保活跳过时账号库必须逐字节不变（fail_count / checked_at 都不许动）"
        );
    }

    /// 验收 4（Q24 的真正病根）：**缺 refresh token** 的明文账号也是确定性结论。
    ///
    /// 改前它被当成「未确认」→ 每个退避窗口复核一次 → `needs_relogin_checked_at` 持续
    /// 更新、`needs_relogin_fail_count` 一路涨（实测 9 / 7 / 9 / 9），而每次复核都不可能成功。
    #[tokio::test]
    async fn missing_refresh_token_mark_stops_the_endless_verify_loop() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let checked_at = now_ms() - 10 * HOUR_MS;
        let mut account = json!({
            "id": "acc-nort-verify",
            "uid": "uid-nort-verify",
            "variant": "cn",
            "access_token": "at-nort",
            "expiresAt": now_ms() + 20 * DAY_MS,
            "refreshedAt": now_ms() - 20 * DAY_MS,
            "needs_relogin": true,
            "needs_relogin_since": now_ms() - 5 * DAY_MS,
            "needs_relogin_fail_count": 9,
            // 冷却早已过期：改前这里会立刻再复核一次并再写一次标记。
            "needs_relogin_checked_at": checked_at,
        });
        account["needs_relogin_reason"] = json!(MISLABELED_RELOGIN_REASONS[0]);
        seed_accounts(&account);

        assert!(has_confirmed_revocation(&account));
        assert!(
            !should_verify_relogin(&account, now_ms()),
            "确定性结论不得再复核"
        );

        let response = json!({"code": 0, "data": {
            "accessToken": "AT-new", "refreshToken": "RT-new", "expiresIn": 7200,
        }});
        let (url, requests, server) =
            spawn_mock_refresh_server(vec![(200, response.clone()), (200, response)], 0).await;
        let _url_guard = RefreshUrlOverrideGuard::set("*", url);

        let result = verify_relogin("acc-nort-verify").await;
        server.abort();

        assert_eq!(result["skipped"], "revoked", "{result}");
        assert_eq!(requests.load(Ordering::SeqCst), 0);
        let stored =
            crate::modules::account::find_account("acc-nort-verify").expect("账号仍在库里");
        assert_eq!(
            stored["needs_relogin_fail_count"],
            json!(9),
            "失败计数不再膨胀：{stored}"
        );
        assert_eq!(
            stored["needs_relogin_checked_at"],
            json!(checked_at),
            "复核时间不再推进（这正是「每 6 小时重试一次」的表现）：{stored}"
        );
    }

    /// 反向对照：**未确认**的历史标记仍然按退避自愈（Q24 不许把自愈路径一起掐掉）。
    #[tokio::test]
    async fn unconfirmed_relogin_mark_still_self_heals() {
        let _env = lock_env().await;
        let _sandbox = SandboxHome::new();
        let mut account = json!({
            "id": "acc-unconfirmed-verify",
            "uid": "uid-unconfirmed-verify",
            "variant": "cn",
            "access_token": "at-old",
            "refresh_token": "rt-old",
            "expiresAt": now_ms() - 60_000,
            "refreshedAt": now_ms() - 30 * DAY_MS,
            "needs_relogin": true,
            "needs_relogin_since": now_ms() - 2 * DAY_MS,
            "needs_relogin_fail_count": 2,
            "needs_relogin_checked_at": now_ms() - 10 * HOUR_MS,
        });
        // 历史文案（没有吊销前缀）：不是确定性结论，必须保留一次复核机会。
        account["needs_relogin_reason"] = json!("刷新失败：invalid_grant");
        seed_accounts(&account);
        assert!(!has_confirmed_revocation(&account));
        assert!(should_verify_relogin(&account, now_ms()));

        let response = json!({"code": 0, "data": {
            "accessToken": "AT-healed", "refreshToken": "RT-healed", "expiresIn": 7200,
        }});
        let (url, requests, server) =
            spawn_mock_refresh_server(vec![(200, response.clone()), (200, response)], 0).await;
        let _url_guard = RefreshUrlOverrideGuard::set("*", url);

        let result = verify_relogin("acc-unconfirmed-verify").await;
        server.abort();

        assert_eq!(
            requests.load(Ordering::SeqCst),
            1,
            "未确认标记必须真的复核一次"
        );
        assert_eq!(result["verified"], json!(true), "{result}");
        let stored =
            crate::modules::account::find_account("acc-unconfirmed-verify").expect("账号仍在库里");
        assert!(!has_relogin_marker(&stored), "自愈后标记必须清掉：{stored}");
        assert_eq!(stored["access_token"], "AT-healed");
    }
}

#[cfg(test)]
mod relogin_sweep_selection_tests {
    use super::*;
    use serde_json::json;

    fn marked(id: &str, reason: &str, checked_at: Option<i64>) -> Value {
        let mut account = json!({
            "id": id,
            "uid": id,
            "needs_relogin": true,
            "needs_relogin_reason": reason,
            "access_token": "AT",
            "refresh_token": "RT",
        });
        if let Some(at) = checked_at {
            account["needs_relogin_checked_at"] = json!(at);
        }
        account
    }

    /// T25：只扫「已标记但未确认」，已确认吊销与冷却中的账号一个都不能进候选。
    #[test]
    fn sweep_targets_only_unconfirmed_marked_accounts() {
        let now = 1_800_000_000_000_i64;
        let accounts = vec![
            json!({"id": "healthy", "uid": "healthy", "refresh_token": "RT"}),
            marked(
                "unconfirmed",
                "刷新失败：网络异常（历史文案，未确认）",
                Some(now - 10 * 3_600_000),
            ),
            marked(
                "cooling",
                "刷新失败：网络异常（历史文案，未确认）",
                Some(now - 1_000),
            ),
            marked(
                "revoked",
                &format!("{REVOKED_REASON_PREFIX}：12153"),
                Some(now - 10 * 3_600_000),
            ),
            json!({
                "id": "no-rt",
                "uid": "no-rt",
                "needs_relogin": true,
                "needs_relogin_reason": MISLABELED_RELOGIN_REASONS[0],
                "access_token": "AT",
            }),
        ];
        let targets = relogin_verify_targets(&accounts, now, RELOGIN_VERIFY_SWEEP_LIMIT);
        assert_eq!(targets, vec!["unconfirmed".to_string()]);
    }

    /// 单轮封顶：账号库再大也只取前 `limit` 个，剩下的下一轮继续。
    #[test]
    fn sweep_targets_are_capped_by_limit() {
        let now = 1_800_000_000_000_i64;
        let accounts: Vec<Value> = (0..5)
            .map(|index| {
                marked(
                    &format!("acc-{index}"),
                    "历史文案",
                    Some(now - 10 * 3_600_000),
                )
            })
            .collect();
        let targets = relogin_verify_targets(&accounts, now, 2);
        assert_eq!(targets, vec!["acc-0".to_string(), "acc-1".to_string()]);
    }
}

#[cfg(test)]
mod session_probe_tests {
    use super::*;

    #[test]
    fn interpret_session_status_follows_official_rules() {
        let revoked = json!({"code": 1, "reason": "session_revoked"});
        assert_eq!(
            interpret_session_status(true, Some(200), &revoked),
            SessionProbeOutcome::Revoked
        );
        // 必须 code != 0 且 reason == "session_revoked"；code 必须是数字。
        assert_eq!(
            interpret_session_status(
                true,
                Some(200),
                &json!({"code": 0, "reason": "session_revoked"})
            ),
            SessionProbeOutcome::NotRevoked
        );
        assert_eq!(
            interpret_session_status(
                true,
                Some(200),
                &json!({"code": "1", "reason": "session_revoked"})
            ),
            SessionProbeOutcome::NotRevoked
        );
        assert_eq!(
            interpret_session_status(true, Some(200), &json!({"code": 1, "reason": "other"})),
            SessionProbeOutcome::NotRevoked
        );
        // 非 200 / 传输失败 / 超时一律不确定，不改动原有结论。
        for status in [None, Some(401), Some(403), Some(500)] {
            assert_eq!(
                interpret_session_status(true, status, &revoked),
                SessionProbeOutcome::Inconclusive
            );
        }
        assert_eq!(
            interpret_session_status(false, Some(200), &revoked),
            SessionProbeOutcome::Inconclusive
        );
    }

    #[test]
    fn mark_session_revoked_kind_appends_suffix_once_and_is_deterministic() {
        let mut account = json!({
            "id": "acc-1",
            "needs_relogin": true,
            "needs_relogin_reason": format!("{REVOKED_REASON_PREFIX}401）：Unauthorized"),
        });
        assert!(mark_session_revoked_kind(&mut account));
        assert_eq!(
            account.get("needs_relogin_kind").and_then(Value::as_str),
            Some("session_revoked")
        );
        let reason = account
            .get("needs_relogin_reason")
            .and_then(Value::as_str)
            .unwrap();
        assert!(reason.starts_with(REVOKED_REASON_PREFIX));
        assert!(reason.ends_with(SESSION_REVOKED_SUFFIX));
        assert!(has_confirmed_revocation(&account));
        // 幂等：再次调用不再追加后缀。
        assert!(!mark_session_revoked_kind(&mut account));
        assert_eq!(
            account
                .get("needs_relogin_reason")
                .and_then(Value::as_str)
                .unwrap()
                .matches(SESSION_REVOKED_SUFFIX)
                .count(),
            1
        );

        let meta = crate::modules::account::account_meta(&account);
        assert_eq!(
            meta.get("needsRelogin").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            meta.get("needsReloginKind").and_then(Value::as_str),
            Some("session_revoked")
        );
        // 普通吊销（无 kind）不下发该键，旧文案/旧行为不变。
        let plain = json!({
            "id": "acc-2",
            "needs_relogin": true,
            "needs_relogin_reason": format!("{REVOKED_REASON_PREFIX}401）：Unauthorized"),
        });
        let plain_meta = crate::modules::account::account_meta(&plain);
        assert!(!plain_meta
            .as_object()
            .unwrap()
            .contains_key("needsReloginKind"));

        // 重登/成功续期清除标记时，kind 一并被清（不会残留在账号库）。
        let mut cleared = account.clone();
        crate::modules::account::clear_relogin_state(&mut cleared);
        assert!(cleared.get("needs_relogin_kind").is_none_or(Value::is_null));
    }

    #[tokio::test]
    async fn probe_reads_session_revoked_without_touching_refresh_token() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<String>();
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let _ = tx.send(String::from_utf8_lossy(&buf[..n]).to_string());
            let body = r#"{"code":1,"reason":"session_revoked"}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        });
        let account = json!({
            "id": "probe-test-account",
            "uid": "probe-uid",
            "variant": "cn",
            "access_token": "AT-PROBE",
            "refresh_token": "RT-PROBE",
            "domain": "www.codebuddy.cn",
        });
        let _override = SessionStatusUrlOverrideForTest::set(
            "probe-test-account",
            format!("http://{addr}/v2/plugin/auth/sessions/status"),
        );

        let outcome = probe_session_revoked(&account).await;
        assert_eq!(outcome, SessionProbeOutcome::Revoked);
        let request = rx.await.unwrap();
        let lower = request.to_lowercase();
        assert!(
            request.starts_with("GET /v2/plugin/auth/sessions/status "),
            "{request}"
        );
        assert!(
            lower.contains("authorization: bearer at-probe"),
            "{request}"
        );
        assert!(lower.contains("x-domain: www.codebuddy.cn"), "{request}");
        assert!(
            !request.contains("RT-PROBE"),
            "探测绝不能携带 refresh token"
        );
        // 30s 内同 token 复用缓存：不再发起第二次请求。
        assert_eq!(
            probe_session_revoked(&account).await,
            SessionProbeOutcome::Revoked
        );
        handle.await.unwrap();
    }
}
