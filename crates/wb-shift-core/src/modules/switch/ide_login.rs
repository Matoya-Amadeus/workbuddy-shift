//! 「在 CodeBuddy IDE 中登录该账号」的登录前准备（切号被拦后的恢复辅助入口）。
//!
//! 官方 IDE 本地登录态有两处：`state.vscdb` 的 secret 行，与扩展宿主在
//! `CodeBuddyExtension/Data/Public/auth/` 写的 `Tencent-Cloud.genie-ide*.info` 文件
//! （只删 secret 行时扩展宿主启动后会从该文件把会话写回，IDE 不会停在登录页，见
//! [`super::ide_legacy_auth`]）。流程：目标已是 live → 只打开；否则关 IDE → 备份
//! `state.vscdb(+wal/shm)`、移开扩展宿主登录态文件、只删 1–2 条 auth secret 行 →
//! 重开 IDE 进入登录页；任一步失败恢复备份、尽量重开并如实报告。
//!
//! 不保存 IDE 登录态快照（原 `cnide-*` 明文快照属 owner v2 交接体系，见 #143），
//! 不登记所有权槽位，不吊销服务端会话，不是免登切号。
//!
//! 依据：CodeBuddy CN `main.js::AuthMainService.logout` 只 `storageService.remove`
//! 当前/旧 key（`revokeServerSession` 默认 false）；`getStorageKey()` 与 Shift 的
//! `secret_storage_item_key_for` 同格式。

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::modules::variant::WbVariant;
use crate::modules::{
    account, auth_file, codebuddy_cn_ide, codebuddy_ide, config, vscode_cn_inject,
};

use super::ide_legacy_auth::archive_legacy_ide_auth_files;

/// 当前 IDE 登录态 uid（CN / 国际版各自探测）。
fn active_ide_uid(flavor: vscode_cn_inject::CodeBuddyIdeFlavor) -> Option<String> {
    match flavor {
        vscode_cn_inject::CodeBuddyIdeFlavor::Cn => codebuddy_cn_ide::active_cn_ide_uid(),
        vscode_cn_inject::CodeBuddyIdeFlavor::Intl => codebuddy_ide::active_intl_ide_uid(),
    }
}

fn ide_running(flavor: vscode_cn_inject::CodeBuddyIdeFlavor) -> bool {
    match flavor {
        vscode_cn_inject::CodeBuddyIdeFlavor::Cn => codebuddy_cn_ide::is_codebuddy_cn_running(),
        vscode_cn_inject::CodeBuddyIdeFlavor::Intl => codebuddy_ide::is_codebuddy_ide_running(),
    }
}

fn close_ide(flavor: vscode_cn_inject::CodeBuddyIdeFlavor) -> Result<(), String> {
    match flavor {
        vscode_cn_inject::CodeBuddyIdeFlavor::Cn => codebuddy_cn_ide::close_codebuddy_cn(20),
        vscode_cn_inject::CodeBuddyIdeFlavor::Intl => codebuddy_ide::close_codebuddy_ide(20),
    }
}

fn launch_ide(flavor: vscode_cn_inject::CodeBuddyIdeFlavor) -> Result<(), String> {
    match flavor {
        vscode_cn_inject::CodeBuddyIdeFlavor::Cn => codebuddy_cn_ide::launch_codebuddy_cn(),
        vscode_cn_inject::CodeBuddyIdeFlavor::Intl => codebuddy_ide::launch_codebuddy_ide(),
    }
}

fn flavor_label(flavor: vscode_cn_inject::CodeBuddyIdeFlavor) -> &'static str {
    match flavor {
        vscode_cn_inject::CodeBuddyIdeFlavor::Cn => "cn",
        vscode_cn_inject::CodeBuddyIdeFlavor::Intl => "intl",
    }
}

/// `state.vscdb` 及 WAL/SHM 的备份与回滚记录（只复制，不改动原文件）。
pub(super) struct StateDbBackup {
    /// `(原路径, 备份路径)`：备份时存在的文件。
    pairs: Vec<(PathBuf, PathBuf)>,
    /// 备份时不存在的伴随文件（-wal / -shm）：回滚时应清掉可能出现的残留。
    absent: Vec<PathBuf>,
    /// 备份目录（回滚失败时明确提示备份位置）。
    backup_dir: PathBuf,
}

impl StateDbBackup {
    pub(super) fn create(
        db: Option<&Path>,
        backup_dir: &Path,
        stamp: &str,
    ) -> Result<Self, String> {
        let Some(db) = db else {
            return Ok(Self {
                pairs: Vec::new(),
                absent: Vec::new(),
                backup_dir: backup_dir.to_path_buf(),
            });
        };
        std::fs::create_dir_all(backup_dir)
            .map_err(|error| format!("创建 IDE 登录态备份目录失败：{error}"))?;
        let db_name = db
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("state.vscdb");
        let mut pairs = Vec::new();
        let mut absent = Vec::new();
        for (suffix, path) in [
            ("", db.to_path_buf()),
            ("-wal", append_suffix(db, "-wal")),
            ("-shm", append_suffix(db, "-shm")),
        ] {
            let backup = backup_dir.join(format!("{stamp}-{suffix}{db_name}"));
            if path.exists() {
                if let Err(error) = std::fs::copy(&path, &backup) {
                    for (_, written) in &pairs {
                        let _ = std::fs::remove_file(written);
                    }
                    return Err(format!(
                        "备份 IDE 登录态文件失败（{}）：{error}",
                        path.display()
                    ));
                }
                pairs.push((path, backup));
            } else {
                absent.push(path);
            }
        }
        Ok(Self {
            pairs,
            absent,
            backup_dir: backup_dir.to_path_buf(),
        })
    }

    fn location(&self) -> String {
        let files: Vec<String> = self
            .pairs
            .iter()
            .map(|(_, backup)| backup.display().to_string())
            .collect();
        if files.is_empty() {
            self.backup_dir.display().to_string()
        } else {
            files.join("、")
        }
    }

    /// 恢复原状；任何 copy/remove 失败都收集并返回 `Err`，不静默吞掉。
    pub(super) fn restore(&self) -> Result<(), String> {
        let mut errors: Vec<String> = Vec::new();
        for (original, backup) in self.pairs.iter().rev() {
            if let Some(parent) = original.parent() {
                if let Err(error) = std::fs::create_dir_all(parent) {
                    errors.push(format!("创建目录失败（{}）：{error}", parent.display()));
                    continue;
                }
            }
            if !backup.exists() {
                errors.push(format!("备份文件不存在（{}）", backup.display()));
                continue;
            }
            if let Err(error) = std::fs::copy(backup, original) {
                errors.push(format!(
                    "恢复登录态文件失败（{} → {}）：{error}",
                    backup.display(),
                    original.display()
                ));
            }
        }
        for path in &self.absent {
            if !path.exists() {
                continue;
            }
            if let Err(error) = std::fs::remove_file(path) {
                errors.push(format!(
                    "清理回滚残留文件失败（{}）：{error}",
                    path.display()
                ));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("；"))
        }
    }

    /// 删除备份副本（成功启动登录页后调用，避免整库副本长期留在 `backups/`）。
    pub(super) fn discard(&self) -> Result<(), String> {
        let mut errors: Vec<String> = Vec::new();
        for (_, backup) in &self.pairs {
            if !backup.exists() {
                continue;
            }
            if let Err(error) = std::fs::remove_file(backup) {
                errors.push(format!("清理备份失败（{}）：{error}", backup.display()));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("；"))
        }
    }
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// 备份位置描述：整库备份副本 + 已移开的 IDE 扩展宿主登录态文件备份。
fn backup_location(backup: &StateDbBackup, moved: &[(PathBuf, PathBuf)]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let db_location = backup.location();
    if !db_location.is_empty() {
        parts.push(db_location);
    }
    for (_, dest) in moved {
        parts.push(dest.display().to_string());
    }
    if parts.is_empty() {
        backup.backup_dir.display().to_string()
    } else {
        parts.join("、")
    }
}

/// 失败回滚：恢复备份（整库副本 + 移开的登录态文件，失败如实报告）→ 若 IDE 之前正在
/// 运行则尝试重开。
///
/// 返回拼好的用户可见错误：原始失败原因 + 回滚结果 + 重开结果；绝不把失败说成成功。
fn rollback_and_describe(
    backup: &StateDbBackup,
    moved: &[(PathBuf, PathBuf)],
    flavor: vscode_cn_inject::CodeBuddyIdeFlavor,
    was_running: bool,
    original: String,
) -> String {
    let mut message = original;
    // 回滚也要在 credentials.lock 内完成；锁内不再取其它锁。
    let restore = match auth_file::try_acquire_credential_write_lock() {
        Ok(_credential_lock) => {
            let db_restore = backup.restore();
            let files_restore = super::client_login::restore_archived(moved);
            match (db_restore, files_restore) {
                (Ok(()), Ok(())) => Ok(()),
                (Err(error), Ok(())) => Err(error),
                (Ok(()), Err(error)) => Err(error),
                (Err(db_error), Err(files_error)) => Err(format!("{db_error}；{files_error}")),
            }
        }
        Err(lock_error) => Err(format!("无法获取凭据写入锁：{lock_error}")),
    };
    match restore {
        Ok(()) => {
            message.push_str("；已恢复原登录态备份");
            // 回滚成功后备份副本已无保留价值（备份自身的副本）；清理失败不掩盖主错误，
            // 残留文件由存储管理页「登录态备份」分类兜底清理（前缀已登记）。
            let _ = backup.discard();
            let _ = super::client_login::discard_archived(moved);
        }
        Err(error) => {
            message.push_str(&format!(
                "；且恢复原登录态失败：{error}（备份仍保留在 {}）",
                backup_location(backup, moved)
            ));
        }
    }
    if was_running {
        match launch_ide(flavor) {
            Ok(()) => message.push_str("；已重新打开 IDE"),
            Err(error) => message.push_str(&format!("；且重新打开 IDE 失败：{error}")),
        }
    }
    message
}

/// 切号被拦在「CodeBuddy IDE 中尚未登录该账号」时调用：退出 IDE 当前账号并打开登录页。
///
/// 返回不含任何令牌：`{ ok, alreadyLoggedIn, kind, variant, previousAccount,
/// previousSnapshotSaved, removedSecretRows, backupCleaned }`。
pub fn prepare_codebuddy_ide_login(account_id: &str) -> Result<Value, String> {
    let acc =
        account::find_account(account_id).ok_or_else(|| format!("账号不存在: {account_id}"))?;
    let uid = account::get_str(&acc, "uid").unwrap_or_default();
    if uid.trim().is_empty() {
        return Err("账号缺少 uid，无法在 CodeBuddy IDE 中登录".to_string());
    }
    let variant = account::variant_of(&acc);
    let flavor = match variant {
        WbVariant::Cn => vscode_cn_inject::CodeBuddyIdeFlavor::Cn,
        WbVariant::Ai => vscode_cn_inject::CodeBuddyIdeFlavor::Intl,
    };

    // 目标已是 IDE 当前 live 账号：只打开 / 聚焦，不动登录态。
    let active_uid = active_ide_uid(flavor);
    if active_uid.as_deref().map(str::trim) == Some(uid.trim()) {
        crate::modules::launcher::open(
            crate::modules::launcher::ClientKind::CodebuddyIde,
            variant,
        )?;
        return Ok(json!({
            "ok": true,
            "alreadyLoggedIn": true,
            "kind": "codebuddy-ide",
            "variant": variant.as_str(),
            "previousAccount": "",
            "previousSnapshotSaved": false,
            "movedAuthFiles": 0,
            "removedSecretRows": 0,
            "backupCleaned": true,
        }));
    }

    // 当前 live 账号用于回执展示（不保存快照；原 IDE 登录态由官方本地登出流程清除）。
    let previous = active_uid.as_deref().and_then(|current| {
        let current = current.trim();
        account::load_accounts().into_iter().find(|candidate| {
            account::variant_of(candidate) == variant
                && account::get_str(candidate, "uid")
                    .map(|candidate_uid| candidate_uid.trim() == current)
                    .unwrap_or(false)
        })
    });
    let previous_account = previous
        .as_ref()
        .map(account::account_display_name)
        .unwrap_or_default();

    // 关闭 IDE（未运行则跳过；关/开进程不持 credentials.lock）。
    let was_running = ide_running(flavor);
    if was_running {
        close_ide(flavor)?;
    }

    // 备份 state.vscdb(+wal/shm)、移开扩展宿主登录态文件、只删登录 secret 行
    // （不吊销服务端会话）。credentials.lock 只覆盖这三步的短临界区，锁内不取其它锁；
    // SQLite busy 重试上限由 remove_auth_secret_rows_for 的短预算策略控制（单次
    // busy_timeout ≤ 250ms、总等待 ≤ 1.2s），不会长时间持锁挡住其它账号的刷新/写回。
    let stamp = format!(
        "ide-login-{}-{}-{}",
        flavor_label(flavor),
        config::now_ms(),
        std::process::id()
    );
    let backup_dir = config::store_dir().join("backups");
    let db = vscode_cn_inject::existing_state_db_path_for(flavor.target(), None);
    let locked = match auth_file::try_acquire_credential_write_lock() {
        Ok(_credential_lock) => match StateDbBackup::create(db.as_deref(), &backup_dir, &stamp) {
            Ok(backup) => match archive_legacy_ide_auth_files(flavor, &backup_dir, &stamp) {
                Ok(moved) => {
                    let removed =
                        vscode_cn_inject::remove_auth_secret_rows_for(flavor.target(), None);
                    Ok((backup, moved, removed))
                }
                Err(error) => {
                    // 文件移动失败时 archive 已回滚已移动部分；原库未改动，DB 备份副本清掉即可。
                    let _ = backup.discard();
                    Err(error)
                }
            },
            Err(error) => Err(error),
        },
        Err(lock_error) => Err(format!(
            "无法获取凭据写入锁，未改动 IDE 登录态（{lock_error}）"
        )),
    };
    let (backup, moved, removed_result) = match locked {
        Ok(value) => value,
        Err(error) => {
            let reopen = if was_running {
                match launch_ide(flavor) {
                    Ok(()) => "；已重新打开 IDE",
                    Err(_) => "；且重新打开 IDE 失败",
                }
            } else {
                ""
            };
            return Err(format!("{error}{reopen}"));
        }
    };
    let removed = match removed_result {
        Ok(keys) => keys,
        Err(error) => {
            return Err(rollback_and_describe(
                &backup,
                &moved,
                flavor,
                was_running,
                format!("删除 IDE 本地登录态失败：{error}"),
            ));
        }
    };

    // 启动 IDE —— 无登录态 → 登录页；启动失败恢复备份（整库副本 + 移开的登录态文件）
    // 并重开 IDE（如实报告）。
    if let Err(error) = launch_ide(flavor) {
        return Err(rollback_and_describe(
            &backup,
            &moved,
            flavor,
            was_running,
            format!("无法启动 CodeBuddy IDE 登录页：{error}"),
        ));
    }

    // 成功打开登录页：清理整库备份副本与移开的旧登录态文件（含旧 secret/令牌，
    // 不能长期留在 backups/）。
    let db_cleaned = backup.discard().is_ok();
    let files_cleaned = super::client_login::discard_archived(&moved).is_ok();
    let backup_cleaned = db_cleaned && files_cleaned;

    Ok(json!({
        "ok": true,
        "alreadyLoggedIn": false,
        "kind": "codebuddy-ide",
        "variant": variant.as_str(),
        "previousAccount": previous_account,
        "previousSnapshotSaved": false,
        "movedAuthFiles": moved.len(),
        "removedSecretRows": removed.len(),
        "backupCleaned": backup_cleaned,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_codebuddy_ide_login_rejects_unknown_account() {
        let error = prepare_codebuddy_ide_login("no-such-account-id").expect_err("未知账号应拒绝");
        assert!(error.contains("账号不存在"), "{error}");
    }

    /// WAL 真帧：未 checkpoint 的 WAL 帧必须随备份一起恢复，否则恢复后的库会缺行。
    #[test]
    fn state_db_backup_restores_uncheckpointed_wal_frames() {
        let root =
            std::env::temp_dir().join(format!("wb-ide-db-wal-{}", uuid::Uuid::new_v4().simple()));
        let db = root.join("state.vscdb");
        let backup_dir = root.join("backups");
        std::fs::create_dir_all(&root).expect("建目录");
        {
            let writer = rusqlite::Connection::open(&db).expect("打开 writer");
            writer
                .pragma_update(None, "journal_mode", "WAL")
                .expect("WAL 模式");
            writer
                .pragma_update(None, "wal_autocheckpoint", 0)
                .expect("关自动 checkpoint");
            writer
                .execute_batch(
                    "CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT);\
                     INSERT INTO ItemTable (key, value) VALUES ('auth-key', 'auth-value');\
                     INSERT INTO ItemTable (key, value) VALUES ('draft-key', 'draft-value');",
                )
                .expect("写入行");
            // 在连接仍打开、WAL 帧尚未 checkpoint 的现场做备份：证明备份副本包含 -wal 帧。
            let wal = append_suffix(&db, "-wal");
            assert!(
                wal.exists() && std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0) > 0,
                "夹具必须真的把 WAL 帧写进 -wal 文件"
            );

            let backup = StateDbBackup::create(Some(&db), &backup_dir, "stamp").expect("备份");
            assert_eq!(backup.pairs.len(), 3, "db / wal / shm 都应被备份");
            drop(writer);

            // 模拟备份后被改动/丢失：删除原库及伴随文件，再从备份恢复。
            let _ = std::fs::remove_file(&db);
            let _ = std::fs::remove_file(append_suffix(&db, "-wal"));
            let _ = std::fs::remove_file(append_suffix(&db, "-shm"));
            backup.restore().expect("回滚应成功");

            let restored = rusqlite::Connection::open(&db).expect("打开恢复库");
            let mut stmt = restored
                .prepare("SELECT key FROM ItemTable ORDER BY key")
                .expect("prepare");
            let keys: Vec<String> = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .expect("query")
                .filter_map(Result::ok)
                .collect();
            assert_eq!(keys, vec!["auth-key", "draft-key"], "WAL 帧里的行必须恢复");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn state_db_backup_restore_reports_errors_instead_of_swallowing_them() {
        let root = std::env::temp_dir().join(format!(
            "wb-ide-db-restore-err-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).expect("建目录");
        let original = root.join("state.vscdb");
        let missing_backup = root.join("missing.db");
        let backup = StateDbBackup {
            pairs: vec![(original, missing_backup)],
            absent: Vec::new(),
            backup_dir: root.join("backups"),
        };
        let error = backup
            .restore()
            .expect_err("备份缺失时恢复必须报错，不能静默成功");
        assert!(error.contains("备份文件不存在"), "{error}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
