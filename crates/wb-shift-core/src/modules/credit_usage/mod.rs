//! 本地积分观察快照与统计投影。
//!
//! WorkBuddy 只返回当前资源余额，没有可复用的历史账单序列。因此这里把
//! 成功查询到的余额保存为本地观察值，再用相邻快照的正向下降量推导“观察到
//! 的消耗”。首次快照和余额增加只建立新的基线，不产生负数消耗。

use chrono::{Datelike, Duration as ChronoDuration, Local, NaiveDate, TimeZone};
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use crate::modules::account::{account_display_name, load_accounts, variant_of};
use crate::modules::config::{
    atomic_write, credit_usage_snapshots_file, load_checkin_logs, now_ms, store_dir,
    CHECKIN_LOG_KEEP_DAYS,
};
use crate::modules::locks;
use crate::modules::official_usage;
use crate::modules::session_link::{try_lock_file, FileLock, LockError};
use crate::modules::variant::WbVariant;

pub const CREDIT_SNAPSHOT_RETENTION_DAYS: i64 = 90;
pub const CREDIT_SNAPSHOT_MAX_RECORDS: usize = 5_000;
pub const CREDIT_SNAPSHOT_DEDUPE_WINDOW_MS: i64 = 5 * 60 * 1000;
const CREDIT_STATS_MAX_EVENTS: usize = 200;

/// 快照写的跨进程锁文件（落 `<store>/locks/`）：桌面端与 WebUI/CLI 是两个进程，
/// 进程内 `Mutex` 串行不了「读文件 → 去重 → 写回」这段读改写；不跨进程互斥时两个宿主
/// 同时刷新积分会各自读到同一份旧快照、各写一条同值记录。
const SNAPSHOT_FILE_LOCK_NAME: &str = "credit_usage_snapshots.lock";
/// 抢跨进程快照锁的退避次数与间隔：锁只覆盖一次毫秒级读写，等待上限约 1 秒。
const SNAPSHOT_FILE_LOCK_RETRIES: usize = 50;
const SNAPSHOT_FILE_LOCK_RETRY_WAIT: Duration = Duration::from_millis(20);

static SNAPSHOT_WRITE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug)]
struct Snapshot {
    ts: i64,
    account_id: String,
    account_name: String,
    total: f64,
    remaining: f64,
    /// 快照所属档位；旧数据无该字段时按国内版解释（零迁移）。
    variant: WbVariant,
    /// 余额口径签名（`"summary"` / `"resources"`）；旧数据无该字段时按 `resources`
    /// （旧明细求和口径）解释（零迁移）。口径不同的相邻快照只换基线、不计消耗。
    basis: String,
}

#[derive(Clone, Debug)]
struct UsageEvent {
    ts: i64,
    date: String,
    account_id: String,
    /// 该次消耗所属档位（取自产生下降区间的快照）。
    variant: WbVariant,
    amount: f64,
}

#[derive(Clone, Debug)]
struct CheckinEvent {
    ts: i64,
    date: String,
    account_id: Option<String>,
    account_name: String,
    result: String,
    error: Option<String>,
}

fn non_empty_string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(String::from)
}

fn number(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(value)) => value.as_f64(),
        Some(Value::String(value)) => value.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn snapshot_from_value(value: &Value) -> Option<Snapshot> {
    let account_id = non_empty_string(value.get("accountId"))?;
    let ts = value.get("ts").and_then(Value::as_i64)?;
    let total = number(value.get("total"))?.max(0.0);
    let remaining = number(value.get("remaining"))?.max(0.0);
    Some(Snapshot {
        ts,
        account_id,
        account_name: non_empty_string(value.get("accountName"))
            .unwrap_or_else(|| "unknown".to_string()),
        total,
        remaining,
        // 旧快照没有 `variant` 字段：按国内版解释（历史数据零迁移）。
        variant: WbVariant::parse(value.get("variant").and_then(Value::as_str)),
        // 旧快照没有 `basis` 字段：按旧明细求和口径（`resources`）解释（零迁移）。
        basis: non_empty_string(value.get("basis")).unwrap_or_else(|| "resources".to_string()),
    })
}

fn snapshot_value(
    ts: i64,
    account_id: &str,
    account_name: &str,
    total: f64,
    remaining: f64,
    variant: WbVariant,
    basis: &str,
) -> Value {
    json!({
        "ts": ts,
        "accountId": account_id,
        "accountName": account_name,
        "total": total.max(0.0),
        "remaining": remaining.max(0.0),
        "variant": variant.as_str(),
        "basis": basis,
    })
}

/// 读取本地观察快照；文件缺失或损坏时返回空列表。
pub fn load_snapshots() -> Vec<Value> {
    let path = credit_usage_snapshots_file();
    if let Ok(text) = std::fs::read_to_string(path) {
        if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&text) {
            return items;
        }
    }
    vec![]
}

fn should_suppress_duplicate(
    snapshots: &[Value],
    account_id: &str,
    total: f64,
    remaining: f64,
    at_ms: i64,
    basis: &str,
) -> bool {
    let Some(latest) = snapshots
        .iter()
        .filter_map(snapshot_from_value)
        .filter(|snapshot| snapshot.account_id == account_id)
        .max_by_key(|snapshot| snapshot.ts)
    else {
        return false;
    };

    // 按绝对间隔比较：并发写者或跨进程时钟差可能让磁盘上已落盘的记录比本次 `at_ms`
    // 略新；只认 `latest.ts <= at_ms` 会把它当成「不是重复」再插一条同值快照。
    (at_ms - latest.ts).abs() <= CREDIT_SNAPSHOT_DEDUPE_WINDOW_MS
        && (latest.total - total).abs() < f64::EPSILON
        && (latest.remaining - remaining).abs() < f64::EPSILON
        // 同值但口径不同不能去重：否则换口径的基线快照被吞，下一条同口径快照的
        // 下降会被跨口径规则误跳（丢真实消耗）。
        && latest.basis == basis
}

fn normalize_snapshots(snapshots: &[Value], at_ms: i64) -> Vec<Value> {
    let cutoff = at_ms.saturating_sub(CREDIT_SNAPSHOT_RETENTION_DAYS * 24 * 3600 * 1000);
    let mut kept: Vec<Value> = snapshots
        .iter()
        .filter_map(|value| {
            let snapshot = snapshot_from_value(value)?;
            // 只按保留期过滤，不按 `ts <= at_ms` 截断：时间戳略新于本次 `at_ms` 的记录
            // 属于另一位并发写者，删掉它等于丢掉一条已落盘的观察。
            (snapshot.ts >= cutoff).then_some(value.clone())
        })
        .collect();
    // 按时间升序后再截断上限，保证丢弃的永远是最旧记录（并发写入不再保证文件内有序）。
    kept.sort_by_key(|value| snapshot_from_value(value).map(|snapshot| snapshot.ts));
    if kept.len() > CREDIT_SNAPSHOT_MAX_RECORDS {
        kept.drain(..kept.len() - CREDIT_SNAPSHOT_MAX_RECORDS);
    }
    kept
}

/// 跨进程快照写互斥的获取结果。
enum SnapshotFileLock {
    /// 已持有；随值离开作用域自动释放。
    Held(FileLock),
    /// 等满退避时间仍被其它进程占用：放弃本次写入（对方会写下同一次观察）。
    Busy,
    /// 锁文件不可用（权限 / 磁盘）：退回进程内互斥继续写，不让积分统计整条失效。
    Unavailable,
}

fn acquire_snapshot_file_lock() -> SnapshotFileLock {
    let path = store_dir().join("locks").join(SNAPSHOT_FILE_LOCK_NAME);
    for attempt in 0..SNAPSHOT_FILE_LOCK_RETRIES {
        match try_lock_file(&path) {
            Ok(lock) => return SnapshotFileLock::Held(lock),
            Err(LockError::Busy) => {
                if attempt + 1 < SNAPSHOT_FILE_LOCK_RETRIES {
                    std::thread::sleep(SNAPSHOT_FILE_LOCK_RETRY_WAIT);
                }
            }
            Err(LockError::Unavailable(reason)) => {
                eprintln!("[积分统计] 无法建立快照写入互斥，退回进程内串行：{reason}");
                return SnapshotFileLock::Unavailable;
            }
        }
    }
    SnapshotFileLock::Busy
}

/// 写入一个成功的资源观察值。
///
/// 同一账号同一资源值在短时间内只保留一条；资源值发生变化时立即保留，
/// 这样余额下降可以归因到新快照。返回值表示本次是否实际写入。
pub fn record_snapshot(
    account_id: &str,
    account_name: &str,
    total: f64,
    remaining: f64,
    variant: WbVariant,
    basis: &str,
) -> bool {
    let account_id = account_id.trim();
    if account_id.is_empty() {
        return false;
    }

    // 纯串行化守卫（`Mutex<()>`）：中毒不携带数据，取回后继续写快照。
    let _guard = locks::recover(&SNAPSHOT_WRITE_LOCK);
    // 跨进程互斥覆盖「读快照 → 去重判定 → 原子写回」。拿不到（其它进程正在写）就放弃
    // 本次观察：对方写下的正是同一次取样，不会丢余额变化。
    let _file_lock = match acquire_snapshot_file_lock() {
        SnapshotFileLock::Held(lock) => Some(lock),
        SnapshotFileLock::Busy => return false,
        SnapshotFileLock::Unavailable => None,
    };
    // 时间戳在持锁之后取：锁外先取再等锁时，可能比先落盘的记录更旧，去重窗口与
    // 归一化都会错位。
    let at_ms = now_ms();
    let snapshots = load_snapshots();
    if should_suppress_duplicate(&snapshots, account_id, total, remaining, at_ms, basis) {
        return false;
    }

    let mut kept = normalize_snapshots(&snapshots, at_ms);
    kept.push(snapshot_value(
        at_ms,
        account_id,
        account_name.trim(),
        total,
        remaining,
        variant,
        basis,
    ));
    if kept.len() > CREDIT_SNAPSHOT_MAX_RECORDS {
        kept.drain(..kept.len() - CREDIT_SNAPSHOT_MAX_RECORDS);
    }

    if let Err(error) = std::fs::create_dir_all(store_dir()).and_then(|_| {
        let content = serde_json::to_string_pretty(&kept).unwrap_or_default();
        atomic_write(&credit_usage_snapshots_file(), &content)
    }) {
        eprintln!("[积分统计] 保存积分快照失败: {error}");
        return false;
    }
    true
}

mod collect;
mod project;

pub use project::get_statistics;

#[cfg(test)]
mod tests {
    use super::*;

    use super::collect::*;
    use super::project::*;
    include!("tests/project.rs");
    include!("tests/dedupe.rs");
}
