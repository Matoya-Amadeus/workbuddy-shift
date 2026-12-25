//! IDE 本地登出：只删 `state.vscdb` 里登录态的那 1–2 条受控 secret 行。
//!
//! 依据 CodeBuddy CN `main.js::AuthMainService.logout`：
//! - 官方登出走 `revokeServerSession: false`（默认），即**不吊销服务端会话**；
//! - 本地只 `storageService.remove(getStorageKey(), APPLICATION)`（以及旧 key）。
//!
//! 因此这里只删除当前目标的 auth secret key 与旧 auth secret key，草稿/缓存等其它
//! `secret://` 行原样保留；`state.vscdb` 文件本身与表结构不动，IDE 重启后显示登录页。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::inject::{is_missing_table_error, open_state_db_with_timeout};
use super::safestorage::find_existing_state_db_path;
use super::*;

/// 官方 IDE 旧版登录态 key（`main.js::getLegacyStorageKey` / `Tpi`），一并清理以防残留。
const LEGACY_AUTH_SECRET_KEY: &str = r#"secret://{"extensionId":"tencent-cloud.coding-copilot","key":"Tencent-Cloud.coding-copilot.new.accessToken"}"#;

/// 删除登录行碰到 SQLite 锁冲突时的短重试策略。
///
/// 整段都在 `prepare_codebuddy_ide_login` 的 `credentials.lock` 锁内执行，**不能**复用
/// `inject.rs` 写库用的 5s `busy_timeout` + 多轮重试（最坏约 16s）：那段时间里其它账号
/// 的保活刷新 / 切号写回会抢不到 `credentials.lock` 直接失败。评审约束：单次连接
/// `busy_timeout` ≤ 500ms、整轮总等待（含语句等待与退避）≤ ~1.5s。
#[derive(Clone, Copy)]
struct RemoveAuthBusyPolicy {
    /// 单次连接 `busy_timeout` 上限；实际值还会被剩余预算截断。
    busy_timeout: Duration,
    /// 两次尝试之间的固定退避。
    backoff: Duration,
    /// 从第一次尝试开始计算的总等待预算（含语句等待），到点即放弃并返回 busy 错误。
    budget: Duration,
}

/// 生产策略：单次语句最多等 250ms、退避 120ms、总预算 1.2s（含语句等待），
/// 最坏持锁窗口约 1.2s + 一次调度开销，远小于原来的 ~16s。
const REMOVE_AUTH_POLICY: RemoveAuthBusyPolicy = RemoveAuthBusyPolicy {
    busy_timeout: Duration::from_millis(250),
    backoff: Duration::from_millis(120),
    budget: Duration::from_millis(1200),
};

/// 只读定位现有 `state.vscdb`（不创建目录/文件）；不存在返回 `None`。
pub fn existing_state_db_path_for(
    target: &VscodeSafeStorageTarget,
    user_data_dir: Option<&Path>,
) -> Option<PathBuf> {
    let root = match user_data_dir {
        Some(path) => path.to_path_buf(),
        None => (target.data_dir_resolver)()?,
    };
    find_existing_state_db_path(&root)
}

/// 删除指定 IDE 目标的登录 secret 行（等价官方 `revokeServerSession: false` 本地登出）。
///
/// 返回实际存在的被删 key 列表；DB / 表 / 行不存在时返回空列表（幂等）。
/// 遇到 `SQLITE_BUSY` / `SQLITE_LOCKED` 只在短预算内重试（见 [`REMOVE_AUTH_POLICY`]），
/// 避免长时间占着调用方的 `credentials.lock`；调用方仍应先关闭 IDE。
pub fn remove_auth_secret_rows_for(
    target: &VscodeSafeStorageTarget,
    user_data_dir: Option<&Path>,
) -> Result<Vec<String>, String> {
    remove_auth_secret_rows_with_policy(target, user_data_dir, REMOVE_AUTH_POLICY)
}

fn remove_auth_secret_rows_with_policy(
    target: &VscodeSafeStorageTarget,
    user_data_dir: Option<&Path>,
    policy: RemoveAuthBusyPolicy,
) -> Result<Vec<String>, String> {
    let started = Instant::now();
    let mut attempts: u32 = 0;
    let mut last_error = String::new();
    loop {
        let remaining = policy.budget.saturating_sub(started.elapsed());
        if attempts > 0 && remaining.is_zero() {
            return Err(budget_exhausted(&last_error, policy.budget, attempts));
        }
        // 剩余预算不足时把本次 busy_timeout 截短，保证总等待不超过预算。
        let timeout = policy.busy_timeout.min(remaining);
        attempts += 1;
        match remove_auth_secret_rows_once(target, user_data_dir, timeout) {
            Ok(keys) => return Ok(keys),
            Err(error) => {
                if !is_busy_error(&error) {
                    return Err(error);
                }
                last_error = error;
                let remaining = policy.budget.saturating_sub(started.elapsed());
                if remaining.is_zero() || remaining < policy.backoff {
                    return Err(budget_exhausted(&last_error, policy.budget, attempts));
                }
                std::thread::sleep(policy.backoff.min(remaining));
            }
        }
    }
}

fn budget_exhausted(last_error: &str, budget: Duration, attempts: u32) -> String {
    format!(
        "{last_error}（state.vscdb 被占用，等待预算 {}ms 用尽，共尝试 {attempts} 次）",
        budget.as_millis()
    )
}

fn is_busy_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("database is locked")
        || lower.contains("database table is locked")
        || lower.contains("sqlite_busy")
        || lower.contains("sqlite_locked")
}

fn remove_auth_secret_rows_once(
    target: &VscodeSafeStorageTarget,
    user_data_dir: Option<&Path>,
    busy_timeout: Duration,
) -> Result<Vec<String>, String> {
    let Some(db_path) = existing_state_db_path_for(target, user_data_dir) else {
        return Ok(Vec::new());
    };
    let conn = open_state_db_with_timeout(&db_path, false, busy_timeout)
        .map_err(|error| format!("打开 state.vscdb 失败：{error}"))?;
    let current_key = secret_storage_item_key_for(target);
    let keys = [current_key.as_str(), LEGACY_AUTH_SECRET_KEY];

    let existing: Vec<String> = {
        let mut stmt = match conn.prepare("SELECT key FROM ItemTable WHERE key = ?1 OR key = ?2") {
            Ok(stmt) => stmt,
            Err(error) if is_missing_table_error(&error) => return Ok(Vec::new()),
            Err(error) => return Err(format!("查询 state.vscdb 失败：{error}")),
        };
        let rows = match stmt.query_map(rusqlite::params![keys[0], keys[1]], |row| {
            row.get::<_, String>(0)
        }) {
            Ok(rows) => rows.filter_map(Result::ok).collect(),
            Err(error) if is_missing_table_error(&error) => return Ok(Vec::new()),
            Err(error) => return Err(format!("查询 state.vscdb 失败：{error}")),
        };
        rows
    };
    if existing.is_empty() {
        return Ok(Vec::new());
    }
    conn.execute(
        "DELETE FROM ItemTable WHERE key = ?1 OR key = ?2",
        rusqlite::params![keys[0], keys[1]],
    )
    .map(|_| existing)
    .map_err(|error| format!("删除 IDE 登录态失败：{error}（请确认 IDE 已完全退出后重试）"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::config::HOME_ENV_VAR;

    fn insert(db: &Path, key: &str, value: &str) {
        let conn = rusqlite::Connection::open(db).expect("打开测试库");
        conn.execute(
            "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
            rusqlite::params![key, value],
        )
        .expect("插入行");
    }

    fn all_keys(db: &Path) -> Vec<String> {
        let conn = rusqlite::Connection::open(db).expect("打开测试库");
        let mut stmt = conn.prepare("SELECT key FROM ItemTable").expect("prepare");
        stmt.query_map([], |row| row.get::<_, String>(0))
            .expect("query")
            .filter_map(Result::ok)
            .collect()
    }

    /// 本地登出只删当前/旧 auth 两行，其它 secret（草稿/缓存）原样保留；重复调用幂等。
    #[tokio::test]
    async fn remove_auth_secret_rows_deletes_only_auth_keys() {
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!(
            "wb-ide-auth-reset-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let previous_home = std::env::var_os(HOME_ENV_VAR);
        std::env::set_var(HOME_ENV_VAR, &root);
        let db = resolve_state_db_path_for(&CODEBUDDY_CN_TARGET, Some(&root)).expect("建库路径");
        {
            let conn = rusqlite::Connection::open(&db).expect("打开库");
            conn.execute(
                "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT PRIMARY KEY, value TEXT)",
                [],
            )
            .expect("建表");
        }
        let auth_key = secret_storage_item_key_for(&CODEBUDDY_CN_TARGET);
        let other_key = r#"secret://{"extensionId":"tencent-cloud.coding-copilot","key":"chatInputDraft:__new__"}"#;
        let cache_key = r#"secret://{"extensionId":"tencent-cloud.coding-copilot","key":"CodeBuddy-Product-Cache"}"#;
        insert(&db, &auth_key, "auth-row");
        insert(&db, LEGACY_AUTH_SECRET_KEY, "legacy-row");
        insert(&db, other_key, "draft-row");
        insert(&db, cache_key, "cache-row");

        assert_eq!(
            existing_state_db_path_for(&CODEBUDDY_CN_TARGET, Some(&root)),
            Some(db.clone())
        );
        let removed =
            remove_auth_secret_rows_for(&CODEBUDDY_CN_TARGET, Some(&root)).expect("删除 auth 行");
        assert_eq!(removed.len(), 2, "应删当前 + 旧 auth 两行");
        assert!(removed.contains(&auth_key));
        assert!(removed.contains(&LEGACY_AUTH_SECRET_KEY.to_string()));
        let remaining = all_keys(&db);
        assert_eq!(remaining.len(), 2, "其它 secret 行必须保留");
        assert!(remaining.contains(&other_key.to_string()));
        assert!(remaining.contains(&cache_key.to_string()));

        // 幂等：再删一次无副作用。
        assert!(
            remove_auth_secret_rows_for(&CODEBUDDY_CN_TARGET, Some(&root))
                .expect("幂等")
                .is_empty()
        );
        assert_eq!(all_keys(&db).len(), 2);

        match previous_home {
            Some(value) => std::env::set_var(HOME_ENV_VAR, value),
            None => std::env::remove_var(HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 库不存在 / 表不存在时返回空列表（不创建文件、不报错）。
    #[tokio::test]
    async fn remove_auth_secret_rows_handles_missing_db_and_table() {
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!(
            "wb-ide-auth-reset-empty-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let previous_home = std::env::var_os(HOME_ENV_VAR);
        std::env::set_var(HOME_ENV_VAR, &root);
        assert_eq!(
            existing_state_db_path_for(&CODEBUDDY_CN_TARGET, Some(&root)),
            None
        );
        assert!(
            remove_auth_secret_rows_for(&CODEBUDDY_CN_TARGET, Some(&root))
                .expect("缺库")
                .is_empty()
        );
        // 建一个空库（无 ItemTable 表）。
        let db = resolve_state_db_path_for(&CODEBUDDY_CN_TARGET, Some(&root)).expect("库路径");
        let conn = rusqlite::Connection::open(&db).expect("建一个无 ItemTable 的空库");
        drop(conn);
        assert!(db.exists(), "空库已创建");
        assert!(
            remove_auth_secret_rows_for(&CODEBUDDY_CN_TARGET, Some(&root))
                .expect("缺表")
                .is_empty()
        );

        match previous_home {
            Some(value) => std::env::set_var(HOME_ENV_VAR, value),
            None => std::env::remove_var(HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn busy_error_classifier_matches_sqlite_lock_messages_only() {
        assert!(is_busy_error("查询 state.vscdb 失败：database is locked"));
        assert!(is_busy_error("SQLITE_BUSY"));
        assert!(!is_busy_error(
            "查询 state.vscdb 失败：no such table: ItemTable"
        ));
        assert!(!is_busy_error("删除 IDE 登录态失败：disk I/O error"));
    }

    /// 在另一条连接上持有 `state.vscdb` 独占锁 `hold` 时长后释放。
    fn hold_exclusive_lock(db: &Path, hold: Duration) -> std::thread::JoinHandle<()> {
        let db = db.to_path_buf();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
        let handle = std::thread::spawn(move || {
            let conn = rusqlite::Connection::open(&db).expect("打开占用连接");
            conn.execute_batch("BEGIN EXCLUSIVE").expect("取得独占锁");
            ready_tx.send(()).expect("通知持锁成功");
            std::thread::sleep(hold);
            let _ = conn.execute_batch("ROLLBACK");
        });
        ready_rx.recv().expect("等待占用方持锁");
        handle
    }

    /// 生产重试策略必须满足评审约束：单次 busy_timeout ≤ 500ms、总预算 ≤ 1.5s
    /// （原实现 3×5s + 2×300ms ≈ 16s 会把其它账号的刷新/写回挡在 `credentials.lock` 外）。
    #[test]
    fn remove_auth_busy_policy_is_short_enough_for_credentials_lock() {
        assert!(REMOVE_AUTH_POLICY.busy_timeout <= Duration::from_millis(500));
        assert!(REMOVE_AUTH_POLICY.budget <= Duration::from_millis(1500));
    }

    /// SQLite busy 场景：短占用时重试仍能成功；长期占用时在预算内放弃且不让持锁方久等。
    #[tokio::test]
    async fn remove_auth_secret_rows_retries_brief_busy_and_gives_up_within_budget() {
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!(
            "wb-ide-auth-reset-busy-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let previous_home = std::env::var_os(HOME_ENV_VAR);
        std::env::set_var(HOME_ENV_VAR, &root);
        let db = resolve_state_db_path_for(&CODEBUDDY_CN_TARGET, Some(&root)).expect("库路径");
        {
            let conn = rusqlite::Connection::open(&db).expect("打开库");
            conn.execute(
                "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT PRIMARY KEY, value TEXT)",
                [],
            )
            .expect("建表");
        }
        let auth_key = secret_storage_item_key_for(&CODEBUDDY_CN_TARGET);
        insert(&db, &auth_key, "auth-row");

        // 场景一：另一连接短暂独占 ~250ms，生产策略在预算内重试成功且总等待受限。
        let holder = hold_exclusive_lock(&db, Duration::from_millis(250));
        let started = Instant::now();
        let removed = remove_auth_secret_rows_for(&CODEBUDDY_CN_TARGET, Some(&root))
            .expect("短 busy 应重试成功");
        let elapsed = started.elapsed();
        holder.join().expect("占用线程正常退出");
        assert_eq!(removed, vec![auth_key.clone()]);
        assert!(
            elapsed < Duration::from_millis(1500),
            "busy 重试总等待必须有界（<1.5s），实际 {elapsed:?}"
        );

        // 场景二：锁长期不释放 → 在预算内放弃并报 busy（用小策略缩短用例耗时）。
        {
            let holder = rusqlite::Connection::open(&db).expect("占用连接");
            holder.execute_batch("BEGIN EXCLUSIVE").expect("取得独占锁");
            let short = RemoveAuthBusyPolicy {
                busy_timeout: Duration::from_millis(60),
                backoff: Duration::from_millis(40),
                budget: Duration::from_millis(300),
            };
            let started = Instant::now();
            let error =
                remove_auth_secret_rows_with_policy(&CODEBUDDY_CN_TARGET, Some(&root), short)
                    .expect_err("长期占用必须在预算内失败");
            let elapsed = started.elapsed();
            assert!(is_busy_error(&error), "{error}");
            assert!(
                error.contains("等待预算") || error.contains("database is locked"),
                "错误应说明 busy 与预算：{error}"
            );
            assert!(
                elapsed < Duration::from_millis(900),
                "放弃等待必须有界（预算 300ms），实际 {elapsed:?}"
            );
            let _ = holder.execute_batch("ROLLBACK");
        }
        // 锁释放后仍能正常删除（证明场景二只是预算用尽，不是数据被破坏）。
        assert!(
            remove_auth_secret_rows_for(&CODEBUDDY_CN_TARGET, Some(&root))
                .expect("释放锁后应成功")
                .is_empty(),
            "场景一已删除 auth 行"
        );

        match previous_home {
            Some(value) => std::env::set_var(HOME_ENV_VAR, value),
            None => std::env::remove_var(HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
