//! IDE 本地登出：只删 `state.vscdb` 里登录态的那 1–2 条受控 secret 行。
//!
//! 依据 CodeBuddy CN `main.js::AuthMainService.logout`：
//! - 官方登出走 `revokeServerSession: false`（默认），即**不吊销服务端会话**；
//! - 本地只 `storageService.remove(getStorageKey(), APPLICATION)`（以及旧 key）。
//!
//! 因此这里只删除当前目标的 auth secret key 与旧 auth secret key，草稿/缓存等其它
//! `secret://` 行原样保留；`state.vscdb` 文件本身与表结构不动，IDE 重启后显示登录页。

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::inject::{is_missing_table_error, open_state_db};
use super::safestorage::find_existing_state_db_path;
use super::*;

/// 官方 IDE 旧版登录态 key（`main.js::getLegacyStorageKey` / `Tpi`），一并清理以防残留。
const LEGACY_AUTH_SECRET_KEY: &str = r#"secret://{"extensionId":"tencent-cloud.coding-copilot","key":"Tencent-Cloud.coding-copilot.new.accessToken"}"#;

/// 删除登录行碰到锁冲突时的总尝试次数与退避（与 `inject.rs` 的写库重试同量级）。
/// `open_state_db` 单次已带 5s `busy_timeout`；这里再按整轮重试兜底偶尔超过 5s 的释放窗口。
const REMOVE_AUTH_ATTEMPTS: u32 = 3;
const REMOVE_AUTH_RETRY_BACKOFF: Duration = Duration::from_millis(300);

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
/// 遇到 `SQLITE_BUSY` / `SQLITE_LOCKED` 做有界重试；调用方仍应先关闭 IDE。
pub fn remove_auth_secret_rows_for(
    target: &VscodeSafeStorageTarget,
    user_data_dir: Option<&Path>,
) -> Result<Vec<String>, String> {
    let mut last_error = String::new();
    for attempt in 0..REMOVE_AUTH_ATTEMPTS {
        match remove_auth_secret_rows_once(target, user_data_dir) {
            Ok(keys) => return Ok(keys),
            Err(error) => {
                if attempt + 1 < REMOVE_AUTH_ATTEMPTS && is_busy_error(&error) {
                    last_error = error;
                    std::thread::sleep(REMOVE_AUTH_RETRY_BACKOFF);
                    continue;
                }
                return Err(error);
            }
        }
    }
    Err(format!("{last_error}（已重试 {REMOVE_AUTH_ATTEMPTS} 次）"))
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
) -> Result<Vec<String>, String> {
    let Some(db_path) = existing_state_db_path_for(target, user_data_dir) else {
        return Ok(Vec::new());
    };
    let conn = open_state_db(&db_path, false)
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
}
