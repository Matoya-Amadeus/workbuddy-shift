//! 「在 CodeBuddy IDE 中登录该账号」的登录前准备（切号预检拦截后的原生登录入口）。
//!
//! 与 [`super::client_login::prepare_workbuddy_login`] 同构，但官方 IDE 的本地登录态
//! 存在 `state.vscdb` 的 `ItemTable` 中：
//! 1. 若 IDE 当前 live 已是目标账号 → 只打开/聚焦，不动登录态；
//! 2. 当前 live 若是某个受管账号 → 先保存其 IDE 登录态快照（之后可从 Shift 切回）；
//! 3. 关闭 IDE；
//! 4. 备份 `state.vscdb`（含 `-wal` / `-shm`），只删 1–2 条 auth secret 行（等价官方
//!    `revokeServerSession: false` 本地登出：不吊销服务端会话，快照继续有效）；
//! 5. 重新启动 IDE —— 无登录态 → 登录页；任一步失败恢复备份并重开。
//!
//! 依据：CodeBuddy CN `main.js::AuthMainService.logout` 只 `storageService.remove`
//! 当前/旧 key，`revokeServerSession` 默认 false；`getStorageKey()` 与 Shift 的
//! `secret_storage_item_key_for` 同格式。

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::modules::variant::WbVariant;
use crate::modules::{
    account, codebuddy_cn_ide, codebuddy_ide, config, credential_owner, vscode_cn_inject,
};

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
struct StateDbBackup {
    /// `(原路径, 备份路径)`：备份时存在的文件。
    pairs: Vec<(PathBuf, PathBuf)>,
    /// 备份时不存在的伴随文件（-wal / -shm）：回滚时应清掉可能出现的残留。
    absent: Vec<PathBuf>,
}

impl StateDbBackup {
    fn create(db: Option<&Path>, backup_dir: &Path, stamp: &str) -> Result<Self, String> {
        let Some(db) = db else {
            return Ok(Self {
                pairs: Vec::new(),
                absent: Vec::new(),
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
                std::fs::copy(&path, &backup).map_err(|error| {
                    format!("备份 IDE 登录态文件失败（{}）：{error}", path.display())
                })?;
                pairs.push((path, backup));
            } else {
                absent.push(path);
            }
        }
        Ok(Self { pairs, absent })
    }

    /// 尽力恢复原状（删除/启动失败时调用）。
    fn restore(&self) {
        for (original, backup) in self.pairs.iter().rev() {
            if let Some(parent) = original.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::copy(backup, original);
        }
        for path in &self.absent {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// 切号被拦在「CodeBuddy IDE 中尚未登录该账号」时调用：退出 IDE 当前账号并打开登录页。
///
/// 返回不含任何令牌：`{ ok, alreadyLoggedIn, kind, variant, previousAccount,
/// previousSnapshotSaved, removedSecretRows }`。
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
            "removedSecretRows": 0,
        }));
    }

    // 1) 当前 live 若是某个受管账号：先保存其 IDE 登录态快照，保证之后能从 Shift 切回。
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
    let captured =
        vscode_cn_inject::handoff::capture_previous(flavor, &acc, None).map_err(|error| {
            format!("无法保存当前 CodeBuddy IDE 登录态快照（已取消，登录文件未改动）：{error}")
        })?;
    if captured {
        if let Some(previous_acc) = previous.as_ref() {
            let _ = credential_owner::note_handoff_snapshot(
                previous_acc,
                credential_owner::OwnerHolder::CodeBuddyIde,
            );
        }
    }

    // 2) 关闭 IDE（未运行则跳过）。
    if ide_running(flavor) {
        close_ide(flavor)?;
    }

    // 3) 备份 state.vscdb(+wal/shm)，只删登录 secret 行（不吊销服务端会话）。
    let stamp = format!(
        "ide-login-{}-{}-{}",
        flavor_label(flavor),
        config::now_ms(),
        std::process::id()
    );
    let backup_dir = config::store_dir().join("backups");
    let db = vscode_cn_inject::existing_state_db_path_for(flavor.target(), None);
    let backup = StateDbBackup::create(db.as_deref(), &backup_dir, &stamp)?;
    let removed = match vscode_cn_inject::remove_auth_secret_rows_for(flavor.target(), None) {
        Ok(keys) => keys,
        Err(error) => {
            backup.restore();
            return Err(format!("{error}（已恢复原登录态）"));
        }
    };

    // 4) 启动 IDE —— 无登录态 → 登录页；启动失败恢复备份。
    if let Err(error) = launch_ide(flavor) {
        backup.restore();
        return Err(format!(
            "无法启动 CodeBuddy IDE 登录页（已恢复原登录态）：{error}"
        ));
    }

    Ok(json!({
        "ok": true,
        "alreadyLoggedIn": false,
        "kind": "codebuddy-ide",
        "variant": variant.as_str(),
        "previousAccount": previous_account,
        "previousSnapshotSaved": captured,
        "removedSecretRows": removed.len(),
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

    #[test]
    fn state_db_backup_creates_and_restores_wal_shm() {
        let root = std::env::temp_dir().join(format!(
            "wb-ide-db-backup-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let db = root.join("state.vscdb");
        let wal = append_suffix(&db, "-wal");
        std::fs::create_dir_all(&root).expect("建目录");
        std::fs::write(&db, "DB-DATA").expect("写 DB");
        std::fs::write(&wal, "WAL-DATA").expect("写 WAL");
        let backup_dir = root.join("backups");
        let backup = StateDbBackup::create(Some(&db), &backup_dir, "stamp").expect("备份");
        assert_eq!(backup.pairs.len(), 2);
        assert_eq!(backup.absent.len(), 1);
        std::fs::write(&db, "CHANGED").expect("改 DB");
        std::fs::write(&wal, "CHANGED").expect("改 WAL");
        let shm = append_suffix(&db, "-shm");
        std::fs::write(&shm, "STALE").expect("建残留 SHM");
        backup.restore();
        assert_eq!(std::fs::read_to_string(&db).expect("读 DB"), "DB-DATA");
        assert_eq!(std::fs::read_to_string(&wal).expect("读 WAL"), "WAL-DATA");
        assert!(!shm.exists(), "备份时不存在的伴随文件回滚后应清除");
        let _ = std::fs::remove_dir_all(&root);
    }
}
