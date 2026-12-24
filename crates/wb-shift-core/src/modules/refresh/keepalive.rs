//! 计划与手动保活共用的逐账号轮次，由宿主按扫描间隔（15 分钟）调用。
//!
//! # 两个入口的区别
//!
//! - [`run_keepalive_cycle`]：后台轮次。受「到期 / 闲置 / 分片 / 启停」四个判据约束，
//!   并且读写跨进程状态文件（[`retry`]）：上一轮刚跑过就整轮静默跳过，失败账号落盘重试。
//! - [`run_keepalive_now`]：手动「立即保活」。用户显式意图，绕过时间判据，**不读也不写**
//!   跨进程状态（否则一次手动触发会把后台轮次挤到下一轮）。
//!
//! # 为什么 tick 是 15 分钟（Q1）
//!
//! 扫描节奏曾经是 1 小时常量，用户把「续期间隔」调到下限 1 小时时实际要 1–2 小时才轮到。
//! 15 分钟来自 `config::KEEPALIVE_SCAN_INTERVAL`（**唯一取值来源**，两个宿主与这里的
//! 重复轮次窗口都引用它），并配套三件事：抢不到 `keepalive.lock` 静默跳过、
//! 空轮不写 `error_log`、跨进程「刚跑过」窗口（[`retry::recent_cycle_window_ms`]）。

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::{Duration, Instant};

use crate::modules::account::{account_display_name, load_accounts, variant_of};
use crate::modules::config::{load_checkin_config, now_ms, store_dir, RunFlagGuard};
use crate::modules::refresh_audit::RefreshTrigger;
use crate::modules::session_link::{try_lock_file, FileLock, LockError};
use crate::modules::variant::WbVariant;

use super::{
    has_confirmed_revocation, has_envelope_credential, has_relogin_marker, is_at_rest_temp,
    refresh_account_token_with_trigger, refresh_outcome, refresh_skip_reason,
    REFRESH_OUTCOME_ACTIVE_CLIENT, REFRESH_OUTCOME_ADOPTED, REFRESH_OUTCOME_BLOCKED,
    REFRESH_OUTCOME_KEPT_PLAINTEXT, REFRESH_OUTCOME_PERSIST_FAILED,
    REFRESH_OUTCOME_RESPONSE_UNKNOWN, REFRESH_OUTCOME_SKIPPED_AT_REST,
    REFRESH_OUTCOME_SKIPPED_CREDENTIAL_LOCK, REFRESH_OUTCOME_SKIPPED_ENCRYPTED,
    REFRESH_OUTCOME_SKIPPED_LIVE_UNREADABLE,
};

pub(super) mod policy;
/// `pub(super)`（而不是私有）只为 Q15：`refresh.rs` 的只读包装 `get_keepalive_state`
/// 要能调到 [`retry::snapshot`]。除此之外 retry 仍只在本模块内使用。
pub(super) mod retry;
pub use crate::modules::config::KEEPALIVE_SCAN_INTERVAL;
use policy::{
    fnv1a_64, keepalive_account_delay_ms, keepalive_account_excluded, keepalive_is_due,
    keepalive_overdue_accounts, keepalive_seed, keepalive_shard_key, keepalive_should_process,
    keepalive_user_disabled, keepalive_wait,
};
use retry::{CycleMark, KeepaliveState, RetryLedger};

/// 旧名字：`refresh.rs` 的 `pub use` 仍导出它（该文件这一轮由 Q19/Q24 的同事负责）。
///
/// 值与 [`KEEPALIVE_SCAN_INTERVAL`] **是同一个常量**，不存在第二份数字。两个宿主已经改为
/// 直接用 `modules::config::KEEPALIVE_SCAN_INTERVAL`；下次改 `refresh.rs` 时把这条别名和
/// 它的 `pub use` 一起删掉即可。
pub const KEEPALIVE_INTERVAL: Duration = KEEPALIVE_SCAN_INTERVAL;

pub(super) const KEEPALIVE_LOCK_FILE: &str = "keepalive.lock";
static KEEPALIVE_RUNNING: AtomicBool = AtomicBool::new(false);

/// 本进程「这一轮从何时开始」的毫秒时间戳；`0` = 本进程没有正在跑的轮次。
///
/// 用途（Q7）：抢不到轮次锁的一方要能说出「后台轮次已经跑了多久」。同进程里连点两次
/// 「续期」是最常见的现场（第一次持锁、第二次立刻被挡），而**手动轮次不写状态文件**，
/// 所以这条信息只能留在进程内 —— 它不参与任何调度判定，只是一个观察值。
static CYCLE_STARTED_AT_MS: AtomicI64 = AtomicI64::new(0);

/// 标记「本进程正在跑一轮」并记下开始时刻（Q7）。
///
/// 清除靠 [`Drop`]：正常结束、`return` 提前退出（「上一轮刚跑过」整轮跳过）与 panic
/// 展开都会走到，不需要在每个出口手写一遍复位。
struct CycleRunningMark;

impl CycleRunningMark {
    fn start(started_at_ms: i64) -> Self {
        CYCLE_STARTED_AT_MS.store(started_at_ms, Ordering::SeqCst);
        Self
    }
}

impl Drop for CycleRunningMark {
    fn drop(&mut self) {
        CYCLE_STARTED_AT_MS.store(0, Ordering::SeqCst);
    }
}

/// 抢不到轮次锁时的结构化结论（Q7）。
///
/// 改造前只有一个 `&'static str`，前端除了「无法取得保活锁」什么都写不出来：用户既不知道
/// 后台正在跑，也不知道跑了多久，只能反复点。现在带上「正在跑的那一轮从何时开始」，
/// 前端据此写「后台轮次进行中，已运行 N 分钟」。
///
/// **不承诺剩余时间**：剩余时间要用账号数或上一轮的 `elapsedMs` 估算，两者在真实场景里
/// （账号集中到期、单账号最长 30s 超时）都不靠谱，猜错的「还剩 2 分钟」比不写更糟。
struct CycleLockFailure {
    reason: &'static str,
    /// 正在跑的那一轮的起始时刻（毫秒时间戳）。拿不到就是 `None` —— 前端只写「进行中」。
    running_since_ms: Option<i64>,
    /// `lock_unavailable` 的底层原因（建目录 / 打开文件失败），给用户可排障的说明。
    detail: Option<String>,
}

/// 「正在跑的那一轮」的起始时刻（Q7）。
///
/// 两个来源，按可信度取：
/// 1. `local_started_at_ms > 0` = **同进程**自己记的开始时刻（[`CYCLE_STARTED_AT_MS`]），
///    精确且不依赖磁盘；
/// 2. 跨进程：`keepalive-state.json` 里 `finishedAt == 0` 的「进行中」标记（写在
///    [`run_keepalive_cycle_at`] 抢到锁之后）；
/// 3. 都拿不到 → `None`。
///
/// 跨进程标记要多过一道时效检查：超过一个扫描间隔的「进行中」标记属于**已经死掉**的那一轮
/// （进程崩溃 / 被 kill，`finishedAt` 永远写不上了）。照它算会报出「已运行 8 小时」，
/// 所以宁可省略时长，也不给一个明显错的数字。
fn running_since_ms(local_started_at_ms: i64, root: &Path, now: i64) -> Option<i64> {
    if local_started_at_ms > 0 {
        return Some(local_started_at_ms);
    }
    let state = KeepaliveState::load(root);
    let started_at = state
        .last_cycle
        .filter(|cycle| cycle.started_at > 0 && cycle.finished_at == 0)
        .map(|cycle| cycle.started_at)?;
    // `max(0)`：`saturating_sub` 对 i64 只在下界饱和，另一进程时钟领先时 `age` 会是负数。
    let age = now.saturating_sub(started_at).max(0);
    (0..=retry::scan_interval_ms())
        .contains(&age)
        .then_some(started_at)
}

/// 把抢锁失败的结论补进结果（Q7）：只在最外层**追加**字段，旧字段一个都不动。
///
/// 前端按「有没有 `reason`」区分「这一轮跑了」与「这一轮根本没开始」，其余计数照旧读，
/// 因此旧客户端（不认识新字段）也不会被这次改动影响。
fn with_lock_failure(mut summary: Value, failure: Option<&CycleLockFailure>, now: i64) -> Value {
    let Some(failure) = failure else {
        return summary;
    };
    // `ok: false` = 这一轮**没有开始**（清单口径）。成功的一轮不加 `ok`：成功路径的形状是
    // 0.8.x 以来的契约，逐字不变；客户端判「有没有 `reason`」就够了，这里再给一个布尔值
    // 只是让「先看 ok 再看原因」的调用方少写一次 `get`。
    summary["ok"] = json!(false);
    summary["reason"] = json!(failure.reason);
    if let Some(since) = failure.running_since_ms {
        summary["runningSinceMs"] = json!(since);
        // `max(0)`：另一进程时钟领先时 `since` 可能在未来，报「已运行 -3 分钟」比不报更糟。
        summary["runningForMs"] = json!(now.saturating_sub(since).max(0));
    }
    if let Some(detail) = &failure.detail {
        summary["lockError"] = json!(detail);
    }
    summary
}

/// 本轮是否应整轮静默跳过（Q6 的「上一轮刚跑过」）。
///
/// `finishedAt == 0` = 另一轮**正在跑**的标记（Q7 的写入点）。能调用到这里说明轮次锁
/// 已经在手，所以那条标记只可能属于一轮已经死掉（进程崩溃 / 被 kill）的扫库 —— 让它
/// 拦住新一轮等于一次崩溃白停一个窗口，因此按「没有上一轮记录」处理。
fn cycle_is_blocked(state: &KeepaliveState, now: i64) -> bool {
    let in_progress = state.last_cycle.is_some_and(|cycle| cycle.finished_at == 0);
    !in_progress && state.blocks_new_cycle(now)
}

/// 把「本轮正在跑」写进状态文件（Q7）：另一进程抢锁失败时据此算出已运行时长。
///
/// `finishedAt` 留 `0` = 进行中。这份标记**不参与调度**：抢到锁之后再读到「进行中」
/// 的标记，只可能是那一轮的进程已经死了（见 [`run_keepalive_cycle_at`] 的 `stalled` 判定），
/// 不会拦住新一轮。写失败也不影响本轮 —— 只是少一条时长提示，不值得为它记日志刷屏。
fn mark_cycle_in_progress(root: &Path, state: &KeepaliveState, started_at_ms: i64) {
    let running = KeepaliveState {
        last_cycle: Some(CycleMark {
            started_at: started_at_ms,
            finished_at: 0,
            processed: 0,
            elapsed_ms: 0,
        }),
        retries: state.retries.clone(),
    };
    drop(running.store(root));
}

#[derive(Clone, Copy)]
enum Conclusion {
    Processed(&'static str),
    Skipped(&'static str),
}

impl Conclusion {
    fn retry_next_cycle(self) -> bool {
        matches!(
            self,
            Self::Skipped("lock_busy" | "temp_failed" | "persist_failed")
        )
    }

    fn from_refresh(account: &Value) -> Self {
        match refresh_outcome(account) {
            Some(REFRESH_OUTCOME_SKIPPED_CREDENTIAL_LOCK) => Self::Skipped("lock_busy"),
            Some(REFRESH_OUTCOME_SKIPPED_ENCRYPTED) if !has_envelope_credential(account) => {
                Self::Skipped("official_client")
            }
            Some(REFRESH_OUTCOME_SKIPPED_ENCRYPTED) => Self::Skipped("envelope"),
            Some(REFRESH_OUTCOME_SKIPPED_LIVE_UNREADABLE) => Self::Skipped("live_unreadable"),
            Some(REFRESH_OUTCOME_KEPT_PLAINTEXT) => Self::Skipped("official_client"),
            Some(REFRESH_OUTCOME_SKIPPED_AT_REST) => Self::Skipped("at_rest"),
            // Q23：账号正被官方客户端使用 —— 本轮 0 请求、0 写入，结论单列一档，
            // 便于结果面板与日志区分「因为激活态跳过」和「因为其它原因跳过」。
            Some(REFRESH_OUTCOME_ACTIVE_CLIENT) => Self::Skipped("active_client"),
            // 闸门硬阻断：0 HTTP / 0 账号库写入。reason 取闸门机器码并映射到保活既有词表，
            // 让「只读设备 / owner 不明 / 官方客户端持有」在轮次汇总里可区分。
            Some(REFRESH_OUTCOME_BLOCKED) => Self::Skipped(match refresh_skip_reason(account) {
                Some("readonly_device") => "readonly_device",
                Some("official_client_owned" | "official_client_active") => "official_client",
                Some("handoff_pending") => "handoff_pending",
                Some("response_unknown") => "response_unknown",
                Some("revoked") => "revoked",
                Some("generation_mismatch") => "generation_mismatch",
                Some("request_in_progress") => "request_in_progress",
                Some("owner_unknown" | "migration_required" | "owner_state_unavailable") => {
                    "owner_unknown"
                }
                _ => "blocked",
            }),
            Some(REFRESH_OUTCOME_RESPONSE_UNKNOWN) => Self::Skipped("response_unknown"),
            _ if has_relogin_marker(account) => Self::Skipped("revoked"),
            Some(REFRESH_OUTCOME_PERSIST_FAILED) => Self::Skipped("persist_failed"),
            Some(REFRESH_OUTCOME_ADOPTED) => Self::Processed("adopted"),
            _ if account.get("refresh_failed_at").is_some_and(Value::is_i64) => {
                Self::Skipped("temp_failed")
            }
            _ => Self::Processed("refreshed"),
        }
    }

    fn row(self, account: &Value, number: usize) -> Value {
        let mut row = json!({
            "account": number,
            "accountId": account.get("id").and_then(Value::as_str),
        });
        match self {
            Self::Processed(outcome) => {
                row["status"] = json!("processed");
                row["outcome"] = json!(outcome);
            }
            Self::Skipped(reason) => {
                row["status"] = json!("skipped");
                row["reason"] = json!(reason);
            }
        }
        row
    }

    fn legacy_result(self, account: &Value) -> Value {
        let status = match self {
            Self::Processed("adopted") => "adopted",
            Self::Processed(_) => "ok",
            Self::Skipped("revoked") => "failed",
            Self::Skipped("temp_failed" | "persist_failed") => "temporary_failed",
            Self::Skipped("official_client")
                if refresh_outcome(account) == Some(REFRESH_OUTCOME_KEPT_PLAINTEXT) =>
            {
                "kept_plaintext"
            }
            Self::Skipped(_) => "skipped",
        };
        json!({"email": account_display_name(account), "status": status})
    }
}

fn keepalive_skip_reason(
    account: &Value,
    cfg: &Value,
    now: i64,
    manual: bool,
    retry: bool,
) -> Option<&'static str> {
    if !manual && keepalive_user_disabled(cfg) {
        Some("user_disabled")
    } else if keepalive_account_excluded(account, cfg) {
        // Q5：排除是用户对这个账号的**显式意图**，手动轮次也遵守（与「关闭保活」不同：
        // 那个是全局开关，用户点「立即保活」就是要求绕过它一次）。账号卡片上的单账号
        // 「立即续期」走的是另一条路径（`refresh_account_token`），不经过这里，因此永远
        // 不受本名单限制——用户点某个账号就是显式要求续它。
        //
        // 放在 `at_rest` / `revoked` 之前：被排除的账号本轮不会被碰，报「临时解密副本」
        // 之类的中间态只会让用户以为「再等等就会续」，而实际上它永远不会。
        Some("excluded")
    } else if is_at_rest_temp(account) {
        Some("at_rest")
    } else if has_relogin_marker(account) {
        Some("revoked")
    } else if manual {
        (!has_envelope_credential(account) && !has_refresh_token(account))
            .then_some("missing_refresh_token")
    } else if retry {
        None
    } else if !keepalive_is_due(account, cfg, now) {
        Some("not_due")
    } else if !keepalive_should_process(account, cfg, now) {
        Some("shard")
    } else {
        None
    }
}

fn has_refresh_token(account: &Value) -> bool {
    account
        .get("refresh_token")
        .and_then(Value::as_str)
        .is_some_and(|token| !token.trim().is_empty())
}

#[derive(Default)]
struct KeepaliveReport {
    /// 本轮的作用范围：`None` = 全量账号库，`Some` = 只处理该档位（Q19 手动续期）。
    ///
    /// 只用于结果与日志标注，**不参与**跳过判定：范围过滤在取候选快照时一次做完，
    /// 免得「算完再过滤」把 `candidates` / `skipped` 的计数口径搞成两套。
    variant: Option<WbVariant>,
    candidates: usize,
    /// 真正发出去的续期请求数（`candidates` 是「本轮判定该处理」的数量，两者可能不等：
    /// 抢不到轮次锁时 `candidates > 0` 但 `requests == 0`）。
    requests: usize,
    processed: usize,
    skipped: BTreeMap<&'static str, usize>,
    accounts: Vec<Value>,
    refreshed: Vec<Value>,
}

impl KeepaliveReport {
    fn record(&mut self, account: &Value, number: usize, result: Conclusion) {
        match result {
            Conclusion::Processed(_) => self.processed += 1,
            Conclusion::Skipped(reason) => *self.skipped.entry(reason).or_default() += 1,
        }
        self.accounts.push(result.row(account, number));
    }

    fn finish(mut self, started: Instant, cfg: &Value, manual: bool) -> Value {
        let checked = self.accounts.len();
        let skipped_total: usize = self.skipped.values().sum();
        let needs_relogin = self.skipped.get("revoked").copied().unwrap_or(0);
        let failed: usize = ["temp_failed", "persist_failed"]
            .iter()
            .filter_map(|reason| self.skipped.get(reason))
            .sum();
        let elapsed_ms = started.elapsed().as_millis();
        // 手动轮次的作用范围要能从日志里读出来：后台 `checked=12` 与手动 `checked=11`
        // 的差异是**预期**（后台全量、手动跟随界面档位），不写 scope 会被当成漏刷。
        let scope = self.variant.map(WbVariant::as_str).unwrap_or("all");
        // Q1：15 分钟粒度下「空轮」与「抢不到轮次锁」都不得写日志，否则每 15 分钟 × 2 进程
        // 会产生大量噪声，把真正需要排查的失败淹掉。只有真的发过请求的轮次才留一行。
        if self.requests > 0 {
            crate::modules::error_log::record(
                "backend",
                if manual {
                    "手动保活轮次完成"
                } else {
                    "后台保活轮次完成"
                },
                &format!(
                    "checked={checked} candidates={} requests={} processed={} skipped={skipped_total} skipped_by_reason={} scope={scope} elapsed_ms={elapsed_ms} pid={}",
                    self.candidates,
                    self.requests,
                    self.processed,
                    json!(self.skipped),
                    std::process::id()
                ),
            );
        }
        let overdue_accounts = keepalive_overdue_accounts(&load_accounts(), cfg, now_ms());
        self.accounts.sort_by_key(|row| row["account"].as_u64());
        json!({
            "checked": checked,
            "candidates": self.candidates,
            "processed": self.processed,
            "successful": self.processed,
            "needsRelogin": needs_relogin,
            "failed": failed,
            "skippedTotal": skipped_total,
            "skipped": self.skipped,
            "elapsedMs": elapsed_ms,
            // `null` = 全量（旧调用方）；`"cn"` / `"ai"` = 本次只作用该档位。
            // 前端据此在结果面板标题写清范围，不靠「行数对不对」反推。
            "variant": self.variant.map(WbVariant::as_str),
            "overdueAccounts": overdue_accounts,
            "accounts": self.accounts,
            "refreshed": self.refreshed,
        })
    }
}

/// 「上一轮刚跑过」的整轮结论（Q6）。
///
/// 形状与正常轮次一致（前端 / 托盘不必区分），差别只有 `skipped: {"recent_cycle": 1}`：
/// 不扫库（`accounts` 为空）、不发请求、不写 `error_log`。`overdueAccounts` 也留空——
/// 提醒的去重键在通知存档里，跳过的这一轮不该重复提醒，也不该把上一轮的提醒清掉。
fn recent_cycle_summary(started: Instant) -> Value {
    json!({
        "checked": 0,
        "candidates": 0,
        "processed": 0,
        "successful": 0,
        "needsRelogin": 0,
        "failed": 0,
        "skippedTotal": 1,
        "skipped": {"recent_cycle": 1},
        "elapsedMs": started.elapsed().as_millis(),
        "variant": null,
        "overdueAccounts": [],
        "accounts": [],
        "refreshed": [],
    })
}

/// 启动时和之后每个扫描间隔（15 分钟）执行，按到期和距上次续期的时间筛选账号。
pub async fn run_keepalive_cycle() -> Value {
    // 后台保活**永远全量**（用户已拍板）：档位是界面概念，保活是「账号还活着」的事。
    run_keepalive_cycle_at(false, now_ms(), None).await
}

/// 按账号串行续期，绕过后台保活的时间窗、分片和启停设置。
///
/// `variant` 是**可选**作用范围，缺省行为与改造前逐字一致：
/// - `None` = 全量账号库（旧调用方、CLI、任何未升级的入口）；
/// - `Some(v)` = 只处理该档位的账号，供账号页「续期当前档位」使用（Q19：
///   按钮并排摆放但范围不同，手动入口必须跟随用户看得见的列表）。
///
/// **抢不到轮次锁时**（Q7）返回的结果在既有计数之外多两个字段，两个宿主逐字同形：
/// - `reason`：`lock_busy`（后台轮次正在跑）或 `lock_unavailable`（锁文件本身不可用）；
/// - `runningSinceMs` / `runningForMs`：那一轮的起始时刻与已运行毫秒数（拿不到就省略，
///   绝不估剩余时间）；`lock_unavailable` 另外带 `lockError`（底层原因，供排障）。
pub async fn run_keepalive_now(variant: Option<WbVariant>) -> Value {
    run_keepalive_cycle_at(true, now_ms(), variant).await
}

fn try_cycle_lock(
    root: &Path,
    guard: Option<&RunFlagGuard<'_>>,
    enabled: bool,
) -> Result<Option<FileLock>, CycleLockFailure> {
    if !enabled {
        return Ok(None);
    }
    if guard.is_none() {
        // 同进程已有一轮在跑：`runningSinceMs` 由调用点从 [`CYCLE_STARTED_AT_MS`] 补上。
        return Err(CycleLockFailure {
            reason: "lock_busy",
            running_since_ms: None,
            detail: None,
        });
    }
    try_lock_file(&root.join("locks").join(KEEPALIVE_LOCK_FILE))
        .map(Some)
        .map_err(|error| match error {
            LockError::Busy => CycleLockFailure {
                reason: "lock_busy",
                running_since_ms: None,
                detail: None,
            },
            LockError::Unavailable(detail) => CycleLockFailure {
                reason: "lock_unavailable",
                running_since_ms: None,
                detail: Some(detail),
            },
        })
}

pub(super) async fn run_keepalive_cycle_at(
    manual: bool,
    now: i64,
    variant: Option<WbVariant>,
) -> Value {
    let started = Instant::now();
    let cfg = load_checkin_config();
    let root = store_dir();
    let guard = RunFlagGuard::try_acquire(&KEEPALIVE_RUNNING);
    // 先尝试轮次锁，再取候选快照。接棒的一方会看到上一轮写入的 refreshedAt。
    let cycle_lock = try_cycle_lock(
        &root,
        guard.as_ref(),
        manual || !keepalive_user_disabled(&cfg),
    )
    // Q7：抢锁失败时补上「正在跑的那一轮从何时开始」，前端据此显示已运行时长。
    .map_err(|mut failure| {
        failure.running_since_ms =
            running_since_ms(CYCLE_STARTED_AT_MS.load(Ordering::SeqCst), &root, now);
        failure
    });
    // 抢到轮次锁 = 这一轮由本进程跑：记下开始时刻，供同进程的下一次点击读出已运行时长。
    // 标记的清除交给 `Drop`（提前 `return` 的「上一轮刚跑过」分支也会走到）。
    let _running_mark = cycle_lock.is_ok().then(|| CycleRunningMark::start(now));
    let trigger = if manual {
        RefreshTrigger::Manual
    } else {
        RefreshTrigger::Keepalive
    };
    let track_state = !manual && guard.is_some() && cycle_lock.is_ok();
    // 跨进程状态只在「后台轮次 + 真的拿到轮次锁」时读写：手动轮次是用户显式意图，
    // 既不读「上一轮刚跑过」，也不推进 `finishedAt`（否则会把后台轮次挤到下一轮）。
    let state = if track_state {
        KeepaliveState::load(&root)
    } else {
        KeepaliveState::default()
    };
    // `finishedAt == 0` = 另一轮**正在跑**的标记（Q7 的写入点，见 `cycle_is_blocked`）：
    // 抢到锁之后再读到它，说明那一轮已经死了，不该拦住新一轮。
    if track_state && cycle_is_blocked(&state, now) {
        // Q6：另一个进程刚跑过——整轮静默跳过，连库都不扫，更不写 error_log。
        drop(cycle_lock);
        return recent_cycle_summary(started);
    }
    if track_state {
        mark_cycle_in_progress(&root, &state, now);
    }
    let pending = state.retries;
    // 作用范围在**取快照时**一次过滤（与 `checkin::run_checkin_all` 同一口径）：
    // 序号 `account` 也随之按过滤后的列表重新编号，明细行数与标题计数才自洽。
    let mut accounts: Vec<_> = load_accounts()
        .into_iter()
        .filter(|account| variant.is_none_or(|scope| variant_of(account) == scope))
        .enumerate()
        .collect();
    // 被切号或其它刷新挡住的账号下一轮优先，跨分片日也不会重新排到下一次。
    accounts.sort_by_key(|(_, account)| !pending.contains(account));
    // `retries` 只保留仍在账号库里的条目：删号后不得永久占位。
    let known: HashSet<String> = accounts
        .iter()
        .filter_map(|(_, account)| RetryLedger::key_of(account))
        .collect();
    let mut report = KeepaliveReport {
        variant,
        ..KeepaliveReport::default()
    };
    let mut next_retries = pending;
    let mut delayed_between_accounts = false;

    for (index, account) in accounts {
        let number = index + 1;
        // P0：与「该不该续期」解耦的零请求 live 对账，必须排在 `keepalive_skip_reason` 之前。
        // 客户端随时可能在自己的进程里轮换 refresh token，而 `keepalive_is_due` 只看
        // 闲置 / 到期（默认 12h），这段时间账号库这一代一直是死的（实测：live 已到 16:23
        // 那一代，库内停在 16:00，随后账号被刷成 revoked）。
        // 对账 0 HTTP，比续期轻得多；`not_due` 的账号同样要跑。
        if !is_at_rest_temp(&account) {
            if let Some(adopted) = super::try_adopt_live_only(&account).await {
                // 已回填客户端新一代：不再走本轮续期判据，也不留在重试表里。
                if track_state {
                    next_retries.remove(&adopted);
                }
                report.record(&adopted, number, Conclusion::Processed("live_adopted"));
                continue;
            }
            // CodeBuddy IDE（CN / 国际版）的 state.vscdb 对账：桌面端 live 未接管时，
            // 读 IDE 当前 secret，客户端已轮换到新一代就回填账号库，避免隔天拿死票被刷成 revoked。
            if let Some(adopted) = super::try_adopt_from_ide_only(&account).await {
                if track_state {
                    next_retries.remove(&adopted);
                }
                report.record(&adopted, number, Conclusion::Processed("ide_adopted"));
                continue;
            }
        }
        // 重试表里的账号**到点才**绕过「到期 / 分片」判据；`retryAt` 未到时不重试，
        // 但账号若本来就到期了，仍按正常判据进本轮（不会被重试表锁住）。
        let retry_ready = track_state && next_retries.ready(&account, now);
        if let Some(reason) = keepalive_skip_reason(&account, &cfg, now, manual, retry_ready) {
            report.record(&account, number, Conclusion::Skipped(reason));
            continue;
        }
        report.candidates += 1;
        if let Err(failure) = &cycle_lock {
            report.record(&account, number, Conclusion::Skipped(failure.reason));
            continue;
        }

        // 第一条续期启动即发起。其后的后台请求保留账号间抖动（区间来自配置，Q20）。
        if !manual && !has_envelope_credential(&account) && has_refresh_token(&account) {
            if delayed_between_accounts {
                let seed = keepalive_seed(fnv1a_64(&keepalive_shard_key(&account)));
                keepalive_wait(keepalive_account_delay_ms(&cfg, seed)).await;
            }
            delayed_between_accounts = true;
        }
        // 落盘失败时返回值可能带内存中的新时间。下一轮拿盘上时间匹配，
        // 因此记请求前的时间，识别在别处已成功续期的账号。
        let renewed_at = policy::last_renewed_at(&account);
        // 单测：契约要求 owner 缺失时零 RT；既有保活轮次用例关心的是「哪些账号该被处理」
        // 而不是迁移期本身，因此这里 seed owner=shift（真实写 owner 文件 + 真实指纹）。
        #[cfg(test)]
        crate::modules::credential_owner::seed_owner_shift_for_test(&account);
        report.requests += 1;
        let fresh = refresh_account_token_with_trigger(account, trigger).await;
        let conclusion = Conclusion::from_refresh(&fresh);
        // Q24：已确认吊销（12153 / invalid_grant）的账号**不入重试表**。
        // 入表等于承诺「下一轮再试一次」，而这个结论永远不会变；成功的账号则把旧条目清掉。
        if track_state {
            if has_confirmed_revocation(&fresh) || matches!(conclusion, Conclusion::Processed(_)) {
                next_retries.remove(&fresh);
            } else if conclusion.retry_next_cycle() {
                next_retries.add(&fresh, renewed_at, now);
            }
        }
        report.record(&fresh, number, conclusion);
        if !manual {
            report.refreshed.push(conclusion.legacy_result(&fresh));
        }
    }

    // Q7：抢锁失败时在结果最外层追加 `reason` / `runningSinceMs` / `runningForMs`
    // （`lock_unavailable` 还有 `lockError`）。成功的一轮形状逐字不变。
    let summary = with_lock_failure(
        report.finish(started, &cfg, manual),
        cycle_lock.as_ref().err(),
        now,
    );
    if track_state {
        next_retries.retain_known(&known);
        let elapsed_ms = summary
            .get("elapsedMs")
            .and_then(Value::as_i64)
            .unwrap_or_default();
        let processed = summary
            .get("processed")
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or_default();
        let finished_at = now.saturating_add(elapsed_ms);
        let state = KeepaliveState {
            last_cycle: Some(CycleMark {
                started_at: now,
                finished_at,
                processed,
                elapsed_ms,
            }),
            retries: next_retries,
        };
        match state.store(&root) {
            Ok(()) => KeepaliveState::remember_local_finish(finished_at),
            // 状态文件是优化不是事实源：写不进去只影响「下一轮会不会重复扫」，
            // 保活本身照常（本轮结果已经在 summary 里）。留一行日志便于排查磁盘/权限。
            Err(error) => crate::modules::error_log::record(
                "backend",
                "保活轮次状态写入失败",
                &error.to_string(),
            ),
        }
    }
    drop(cycle_lock);
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const NOW: i64 = 1_765_000_000_000;

    fn temp_root(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "workbuddy-shift-keepalive-q7-{label}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        dir
    }

    /// 状态文件里的一条标记（只造 Q7 关心的两个时刻）。
    fn store_mark(root: &Path, started_at: i64, finished_at: i64) {
        let state = KeepaliveState {
            last_cycle: Some(CycleMark {
                started_at,
                finished_at,
                ..CycleMark::default()
            }),
            retries: RetryLedger::default(),
        };
        state.store(root).expect("写保活状态");
    }

    /// Q1：两个宿主的循环、core 的重复轮次窗口必须是**同一个常量**。
    ///
    /// 这条规则唯一可被破坏的方式，是有人在某个宿主里写下 `Duration::from_secs(60 * 60)`
    /// 之类的字面量——只断言常量值发现不了，所以这里直接读宿主源码断言「引用了共享常量」。
    /// 找不到宿主源码（单独拷贝 crate、发布 tarball）时跳过源码断言，常量值断言仍生效。
    #[test]
    fn hosts_share_the_same_scan_interval_constant() {
        assert_eq!(KEEPALIVE_SCAN_INTERVAL, Duration::from_secs(15 * 60));
        assert_eq!(
            KEEPALIVE_INTERVAL, KEEPALIVE_SCAN_INTERVAL,
            "旧名字（KEEPALIVE_INTERVAL）必须与共享常量同值"
        );
        assert_eq!(retry::scan_interval_ms(), 15 * 60 * 1000);
        assert_eq!(retry::recent_cycle_window_ms(), 12 * 60 * 1000);

        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for (label, rel) in [
            ("desktop", "src-tauri/src/lib.rs"),
            ("server", "crates/wb-shift-server/src/main.rs"),
        ] {
            let path = repo_root.join(rel);
            let Ok(text) = std::fs::read_to_string(&path) else {
                println!("跳过 {label} 宿主源码断言：{} 不存在", path.display());
                continue;
            };
            assert!(
                text.lines().any(|line| {
                    line.contains("tokio::time::interval(")
                        && line.contains("KEEPALIVE_SCAN_INTERVAL")
                }),
                "{label} 的保活循环必须用共享常量 KEEPALIVE_SCAN_INTERVAL 建立 interval"
            );
            assert!(
                !text.contains("KEEPALIVE_INTERVAL)") && !text.contains("KEEPALIVE_INTERVAL;"),
                "{label} 不得再引用旧名字 KEEPALIVE_INTERVAL"
            );
        }
    }

    /// 「上一轮刚跑过」的整轮结论：0 请求、0 账号、不写 error_log，只报一个原因。
    #[test]
    fn recent_cycle_summary_is_empty_but_explains_itself() {
        let summary = recent_cycle_summary(Instant::now());
        assert_eq!(summary["checked"], json!(0));
        assert_eq!(summary["candidates"], json!(0));
        assert_eq!(summary["processed"], json!(0));
        assert_eq!(summary["skippedTotal"], json!(1));
        assert_eq!(summary["skipped"], json!({"recent_cycle": 1}));
        assert_eq!(summary["accounts"], json!([]));
        assert_eq!(summary["refreshed"], json!([]));
        assert_eq!(summary["overdueAccounts"], json!([]));
        // 形状与正常轮次一致：前端 / 托盘只按 `skipped` 读原因，不必区分「跳过的一轮」。
        // 这里逐字段比对，**不调用** `finish`——它会 `load_accounts()` 读账号库，
        // 单测不允许碰真实账号（沙箱只在集成用例里搭）。
        let expected = [
            "checked",
            "candidates",
            "processed",
            "successful",
            "needsRelogin",
            "failed",
            "skippedTotal",
            "skipped",
            "elapsedMs",
            "variant",
            "overdueAccounts",
            "accounts",
            "refreshed",
        ];
        let mut actual = summary
            .as_object()
            .expect("对象")
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        actual.sort_unstable();
        let mut expected = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(actual, expected);
    }

    /// 空轮 / 抢锁失败不写 error_log：`requests == 0` 时 `finish` 不落日志行。
    ///
    /// 只断言「不加日志」需要读日志文件；这里断言的是**判据本身**——`requests` 只在真的
    /// 调用刷新前自增，跳过分支（含 `lock_busy`）不会 +1。
    #[test]
    fn only_rounds_with_requests_count_as_non_empty() {
        let mut report = KeepaliveReport::default();
        report.record(&json!({"id": "a"}), 1, Conclusion::Skipped("lock_busy"));
        report.record(&json!({"id": "b"}), 2, Conclusion::Skipped("not_due"));
        assert_eq!(report.requests, 0, "跳过不产生请求");
        assert_eq!(report.candidates, 0);
    }

    /// Q5：被排除的账号在**后台与手动**两个轮次里都是 `excluded`，且不会发请求。
    ///
    /// 三条边界一起锁住：
    /// 1. 后台轮次：排除优先于 `not_due` / `shard`（被排除的账号本来可能「该续」）；
    /// 2. 手动轮次：`manual` 会绕过全局「关闭保活」，但**不绕过排除名单**；
    /// 3. 未排除的账号不受影响：同一个 `cfg` 下它是候选，不给「排除」以外的跳过原因。
    ///
    /// 单测只调纯判定（`keepalive_skip_reason`），不跑轮次：`run_keepalive_cycle_at` 会读真实
    /// 账号库与数据目录，单测不允许碰（沙箱只在集成用例里搭）。
    #[test]
    fn excluded_accounts_skip_in_both_background_and_manual_rounds() {
        let now = 1_765_000_000_000_i64;
        let hour = 3_600_000_i64;
        // 一个「现在就到期」的账号：不被排除时两个轮次都该处理。
        let account = json!({
            "id": "acc-excluded",
            "expiresAt": now + hour,
            "refreshedAt": now - 30 * 24 * hour,
            "refresh_token": "rt-excluded",
        });
        let free = json!({"id": "acc-free", "refresh_token": "rt-free"});
        let base = json!({
            "keepalive_days": 7,
            "keepalive_max_idle_hours": 72,
            "keepalive_shard_days": 7,
            "keepalive_policy_version": 4,
            "keepalive_excluded_account_ids": [],
        });

        // 未被排除的对照：后台与手动两个轮次都是候选（不给任何跳过原因）。
        assert_eq!(
            keepalive_skip_reason(&account, &base, now, false, false),
            None,
            "排除名单为空时不得凭空跳过"
        );
        assert_eq!(
            keepalive_skip_reason(&account, &base, now, true, false),
            None
        );

        let mut excluded_cfg = base.clone();
        excluded_cfg["keepalive_excluded_account_ids"] = json!(["acc-other", "acc-excluded"]);
        // 后台轮次：命中排除名单（优先于到期 / 闲置 / 分片的结论）。
        assert_eq!(
            keepalive_skip_reason(&account, &excluded_cfg, now, false, false),
            Some("excluded")
        );
        // 手动轮次（「立即保活」）同样命中：排除是用户显式意图，manual 不绕过。
        assert_eq!(
            keepalive_skip_reason(&account, &excluded_cfg, now, true, false),
            Some("excluded")
        );
        // 重试表里的账号也照样被排除：到点重试不等于用户改主意。
        assert_eq!(
            keepalive_skip_reason(&account, &excluded_cfg, now, false, true),
            Some("excluded")
        );

        // 全局「关闭保活」仍被 manual 绕过（沿用现状），但排除名单不被绕过：
        // 同一份关闭配置下，manual 对未排除账号返回 None、对排除账号仍返回 excluded。
        let mut disabled = base.clone();
        disabled["keepalive_days"] = json!(0);
        assert_eq!(
            keepalive_skip_reason(&free, &disabled, now, false, false),
            Some("user_disabled")
        );
        assert_eq!(
            keepalive_skip_reason(&free, &disabled, now, true, false),
            None,
            "手动轮次必须继续绕过全局关闭"
        );
        disabled["keepalive_excluded_account_ids"] = json!(["acc-excluded"]);
        assert_eq!(
            keepalive_skip_reason(&account, &disabled, now, true, false),
            Some("excluded"),
            "关闭 + 排除时，manual 仍要遵守排除名单"
        );

        // 签到名单与本名单无关：填满签到那份不影响保活判定。
        let mut checkin_only = base.clone();
        checkin_only["excluded_account_ids"] = json!(["acc-excluded"]);
        assert_eq!(
            keepalive_skip_reason(&account, &checkin_only, now, false, false),
            None
        );
    }

    /// Q7：抢锁失败的结果要带「谁在跑、跑了多久」，且**不承诺**剩余时间。
    ///
    /// 清单明确「不写预计剩余时间」：剩余时间只能用账号数或上一轮 `elapsedMs` 估，
    /// 在「账号集中到期 + 单账号 30s 超时」的现场会被系统性低估，猜错比不写更糟。
    /// 所以这里连字段名都拦：出现 `remaining*` / `eta*` 就是越界。
    #[test]
    fn lock_busy_carries_running_duration_and_never_an_estimate() {
        let started_at = NOW - 4 * 60_000;
        let failure = CycleLockFailure {
            reason: "lock_busy",
            running_since_ms: Some(started_at),
            detail: None,
        };
        let summary = with_lock_failure(
            json!({"checked": 0, "candidates": 3, "accounts": []}),
            Some(&failure),
            NOW,
        );

        assert_eq!(summary["reason"], json!("lock_busy"));
        assert_eq!(summary["runningSinceMs"], json!(started_at));
        assert_eq!(summary["runningForMs"], json!(4 * 60_000));
        // 旧字段一个不动：前端与托盘仍按原有字段读计数。
        assert_eq!(summary["checked"], json!(0));
        assert_eq!(summary["candidates"], json!(3));
        assert!(
            summary.get("lockError").is_none(),
            "busy 不是真实错误，不带底层原因"
        );

        let keys: Vec<&str> = summary
            .as_object()
            .expect("结果必须是对象")
            .keys()
            .map(String::as_str)
            .collect();
        assert!(
            keys.iter().all(|key| !key.contains("remaining")
                && !key.contains("eta")
                && !key.contains("left")),
            "结果里不得出现任何剩余时间字段（清单：不承诺预计剩余时间）：{keys:?}"
        );

        // 整份响应逐字段钉住：前端面板与 QA 读的就是这一份，改名 / 加字段必须同步改这条断言。
        assert_eq!(
            summary,
            json!({
                "ok": false,
                "checked": 0,
                "candidates": 3,
                "accounts": [],
                "reason": "lock_busy",
                "runningSinceMs": started_at,
                "runningForMs": 4 * 60_000i64,
            }),
            "抢锁失败的响应形状就是前端契约"
        );
    }

    /// 拿不到开始时刻时就省略时长：**宁可只说「进行中」，也不给一个假数字**。
    #[test]
    fn lock_busy_without_a_start_time_omits_the_duration() {
        let failure = CycleLockFailure {
            reason: "lock_busy",
            running_since_ms: None,
            detail: None,
        };
        let summary = with_lock_failure(json!({"checked": 0}), Some(&failure), NOW);
        assert_eq!(summary["reason"], json!("lock_busy"));
        assert!(summary.get("runningSinceMs").is_none());
        assert!(summary.get("runningForMs").is_none());
    }

    /// 另一进程时钟领先（开始时刻在未来）：已运行按 0 报，不出现负数。
    #[test]
    fn future_start_time_never_reports_negative_elapsed() {
        let failure = CycleLockFailure {
            reason: "lock_busy",
            running_since_ms: Some(NOW + 60_000),
            detail: None,
        };
        let summary = with_lock_failure(json!({}), Some(&failure), NOW);
        assert_eq!(summary["runningForMs"], json!(0));
    }

    /// `lock_unavailable` 是**真实错误**（锁文件建不出来）：保留分支，改带底层原因供排障。
    #[test]
    fn lock_unavailable_keeps_the_branch_and_carries_the_reason() {
        let failure = CycleLockFailure {
            reason: "lock_unavailable",
            running_since_ms: None,
            detail: Some("拒绝访问 (os error 5)".to_string()),
        };
        let summary = with_lock_failure(json!({"checked": 0}), Some(&failure), NOW);
        assert_eq!(summary["reason"], json!("lock_unavailable"));
        assert_eq!(summary["lockError"], json!("拒绝访问 (os error 5)"));
        assert!(summary.get("runningForMs").is_none());
    }

    /// 成功的一轮形状逐字不变：加字段只在抢锁失败那条路径上发生。
    #[test]
    fn successful_round_shape_is_untouched() {
        let summary = with_lock_failure(json!({"checked": 2, "processed": 2}), None, NOW);
        assert_eq!(summary, json!({"checked": 2, "processed": 2}));
    }

    /// 「正在跑的那一轮」的起始时刻：同进程优先，其次才是跨进程的「进行中」标记。
    ///
    /// 跨进程标记必须过时效检查：超过一个扫描间隔还写着 `finishedAt == 0`，那一轮已经
    /// 死掉了（进程崩溃 / 被 kill），照它算会显示「已运行 8 小时」。
    #[test]
    fn running_since_prefers_the_process_mark_and_ignores_dead_ones() {
        let root = temp_root("running-since");
        // 什么都没有：省略时长。
        assert_eq!(running_since_ms(0, &root, NOW), None);

        // 跨进程「进行中」标记（`finishedAt == 0`）：回报它的起始时刻。
        let live_started_at = NOW - 3 * 60_000;
        store_mark(&root, live_started_at, 0);
        assert_eq!(running_since_ms(0, &root, NOW), Some(live_started_at));

        // 同进程的开始时刻更可信（手动轮次根本不写状态文件）。
        assert_eq!(running_since_ms(NOW - 1_000, &root, NOW), Some(NOW - 1_000));

        // 已完成的上一轮不是「正在跑」。
        store_mark(&root, live_started_at, live_started_at + 1_000);
        assert_eq!(running_since_ms(0, &root, NOW), None);

        // 超过一个扫描间隔的「进行中」标记 = 死掉的那一轮，不给时长。
        let dead_started_at = NOW - retry::scan_interval_ms() - 1;
        store_mark(&root, dead_started_at, 0);
        assert_eq!(running_since_ms(0, &root, NOW), None);

        // 边界：恰好一个扫描间隔内仍然算「正在跑」（长轮次是 Q7 的现场，不能一刀切掉）。
        store_mark(&root, NOW - retry::scan_interval_ms(), 0);
        assert_eq!(
            running_since_ms(0, &root, NOW),
            Some(NOW - retry::scan_interval_ms())
        );

        // 未来的开始时刻（另一进程时钟领先）：仍然认为「正在跑」，时长由调用点夹到 0。
        store_mark(&root, NOW + 60_000, 0);
        assert_eq!(running_since_ms(0, &root, NOW), Some(NOW + 60_000));
    }

    /// 「进行中」标记在场时不得拦住新一轮：能抢到轮次锁就说明那一轮已经死了。
    ///
    /// 这条是 Q7 引入开始标记的**安全前提**——否则一次崩溃会让跨进程的下一轮白停一个窗口。
    #[test]
    fn in_progress_mark_never_blocks_a_cycle_that_holds_the_lock() {
        let root = temp_root("stalled-mark");
        let just_started = NOW - 1_000;
        store_mark(&root, just_started, 0);
        let state = KeepaliveState::load(&root);

        // 直接调用 Q6 的判定时会拦住（`startedAt` 落在窗口内）——这正是必须另外判 `finishedAt` 的原因。
        assert!(state.blocks_new_cycle(NOW), "窗口内确实会判成重复");
        assert!(
            !cycle_is_blocked(&state, NOW),
            "已经抢到轮次锁时，「进行中」标记不得拦住新一轮"
        );

        // 上一轮真的跑完了（`finishedAt > 0`）时，Q6 的窗口照旧生效。
        store_mark(&root, just_started, just_started + 1_000);
        let finished = KeepaliveState::load(&root);
        assert!(
            cycle_is_blocked(&finished, NOW),
            "已完成的上一轮仍要拦重复轮次"
        );
    }

    /// 开始标记的形状：只写 `startedAt`、`finishedAt` 留 0，`retries` 原样带上。
    #[test]
    fn in_progress_mark_keeps_the_retry_ledger() {
        let root = temp_root("in-progress");
        let mut retries = RetryLedger::default();
        retries.add(
            &json!({"id": "acc-1", "variant": "cn", "refreshedAt": NOW - 5_000}),
            Some(NOW - 5_000),
            NOW,
        );
        let state = KeepaliveState {
            last_cycle: None,
            retries,
        };

        mark_cycle_in_progress(&root, &state, NOW);
        let loaded = KeepaliveState::load(&root);

        assert_eq!(
            loaded.last_cycle,
            Some(CycleMark {
                started_at: NOW,
                finished_at: 0,
                ..CycleMark::default()
            })
        );
        assert_eq!(loaded.retries, state.retries, "开始标记不得丢掉重试表");
    }
}
