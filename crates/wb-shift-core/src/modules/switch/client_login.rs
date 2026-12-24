//! 「在 WorkBuddy 中登录该账号」的登录前准备（切号预检拦截后的原生登录入口）。
//!
//! 官方客户端以当前 live 认证文件为登录态：直接打开只会恢复上次账号，不会出现登录页。
//! 本模块按官方客户端行为准备登录现场：
//! 1. 当前 live 若是某个受管账号：先保存其桌面端登录态快照（之后可从 Shift 切回，无需重登）；
//! 2. 关闭 WorkBuddy；
//! 3. 把当前认证文件移到 Shift 备份目录（**不写** `.logged-out`：不主动吊销旧会话，
//!    也让登录态快照的校验保持有效；客户端启动发现没有认证文件会进入登录页）；
//! 4. 重新启动 WorkBuddy —— 用户用目标账号扫码登录一次即可。
//!
//! 若 WorkBuddy 当前 live 已是目标账号：只打开/聚焦，不改动登录态。

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::modules::variant::WbVariant;
use crate::modules::{account, auth_file, credential_owner, process};

/// 把当前 live 认证文件移到 `backup_dir`；任一步失败会回滚已移动的文件。
/// 返回 `(原路径, 备份路径)` 列表。
pub(super) fn archive_auth_files(
    variant: WbVariant,
    backup_dir: &Path,
    stamp: &str,
) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    std::fs::create_dir_all(backup_dir).map_err(|error| format!("创建备份目录失败：{error}"))?;
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (index, path) in variant.auth_file_write_targets().into_iter().enumerate() {
        if !path.exists() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("workbuddy-desktop.info");
        let dest = backup_dir.join(format!("{stamp}-{index}-{name}"));
        if let Err(error) = std::fs::rename(&path, &dest) {
            restore_archived(&moved);
            return Err(format!("移开认证文件失败（{}）：{error}", path.display()));
        }
        moved.push((path, dest));
    }
    Ok(moved)
}

/// 启动失败 / 移开失败时把已移走的认证文件放回原处（尽力而为）。
fn restore_archived(moved: &[(PathBuf, PathBuf)]) {
    for (original, backup) in moved.iter().rev() {
        if !original.exists() && backup.exists() {
            let _ = std::fs::rename(backup, original);
        }
    }
}

/// 切号被拦在「WorkBuddy 中尚未登录该账号」时调用：退出 WorkBuddy 当前账号并打开登录页。
///
/// 返回不含任何令牌：`{ ok, alreadyLoggedIn, kind, variant, previousAccount,
/// previousSnapshotSaved, movedAuthFiles }`。
pub fn prepare_workbuddy_login(account_id: &str) -> Result<Value, String> {
    let acc =
        account::find_account(account_id).ok_or_else(|| format!("账号不存在: {account_id}"))?;
    let uid = account::get_str(&acc, "uid").unwrap_or_default();
    if uid.trim().is_empty() {
        return Err("账号缺少 uid，无法在 WorkBuddy 中登录".to_string());
    }
    let variant = account::variant_of(&acc);

    // 目标已是 WorkBuddy 当前 live 账号：只打开 / 聚焦，不动登录态。
    if let Some(root) = auth_file::read_auth_file(variant) {
        if auth_file::same_account(&acc, &root) {
            crate::modules::launcher::open(
                crate::modules::launcher::ClientKind::Workbuddy,
                variant,
            )?;
            return Ok(json!({
                "ok": true,
                "alreadyLoggedIn": true,
                "kind": "workbuddy",
                "variant": variant.as_str(),
                "previousAccount": "",
                "previousSnapshotSaved": false,
                "movedAuthFiles": 0,
            }));
        }
    }

    // 1) 当前 live 若是某个受管账号：先保存桌面端快照，保证之后能从 Shift 切回。
    let previous = auth_file::read_auth_file(variant).and_then(|root| {
        account::load_accounts().into_iter().find(|candidate| {
            account::variant_of(candidate) == variant && auth_file::same_account(candidate, &root)
        })
    });
    let previous_account = previous
        .as_ref()
        .map(account::account_display_name)
        .unwrap_or_default();
    let mut previous_snapshot_saved = false;
    if let Some(previous_acc) = previous.as_ref() {
        credential_owner::handoff::capture(variant, previous_acc).map_err(|error| {
            format!("无法保存当前 WorkBuddy 登录态快照（已取消，登录文件未改动）：{error}")
        })?;
        previous_snapshot_saved = true;
        let _ = credential_owner::note_handoff_snapshot(
            previous_acc,
            credential_owner::OwnerHolder::WorkBuddy,
        );
    }

    // 2) 关闭 WorkBuddy（未运行则跳过）。
    if process::is_workbuddy_running(variant) {
        process::close_workbuddy(variant, 20)?;
    }

    // 3) 移开当前认证文件（不写 `.logged-out`）。
    let stamp = format!(
        "workbuddy-login-{}-{}",
        crate::modules::config::now_ms(),
        std::process::id()
    );
    let backup_dir = crate::modules::config::store_dir().join("backups");
    let archived = archive_auth_files(variant, &backup_dir, &stamp)?;

    // 4) 重新启动 WorkBuddy —— 无认证文件 → 进入登录页；启动失败恢复原文件。
    if let Err(error) = process::launch_workbuddy(variant, None) {
        restore_archived(&archived);
        return Err(format!(
            "无法启动 WorkBuddy 登录页（已恢复原认证文件）：{error}"
        ));
    }

    Ok(json!({
        "ok": true,
        "alreadyLoggedIn": false,
        "kind": "workbuddy",
        "variant": variant.as_str(),
        "previousAccount": previous_account,
        "previousSnapshotSaved": previous_snapshot_saved,
        "movedAuthFiles": archived.len(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::config::HOME_ENV_VAR;

    /// 把当前 live 认证文件移到备份目录：原文件消失、备份内容原样；可回滚恢复。
    #[tokio::test]
    async fn archive_auth_files_moves_live_auth_and_can_restore() {
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!(
            "wb-prepare-login-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let previous_home = std::env::var_os(HOME_ENV_VAR);
        std::env::set_var(HOME_ENV_VAR, &root);
        let auth_dir = root.join(".workbuddy").join("auth");
        std::fs::create_dir_all(&auth_dir).expect("建 auth 目录");
        let auth_file = auth_dir.join("workbuddy-desktop.info");
        std::fs::write(&auth_file, "{\"account\":{\"uid\":\"u1\"}}").expect("写认证文件");
        // 迁移标记：让国内版走 `<data_root>/auth/` 新位置。
        std::fs::write(auth_dir.join("workbuddy-desktop.info.migrated"), "{}").expect("写迁移标记");
        assert_eq!(
            WbVariant::Cn.auth_file_write_targets(),
            vec![auth_file.clone()],
            "夹具应命中迁移后的认证文件"
        );

        let backup_dir = root.join(".workbuddy-shift").join("backups");
        let moved =
            archive_auth_files(WbVariant::Cn, &backup_dir, "stamp-test").expect("移开认证文件");
        assert_eq!(moved.len(), 1, "应移开 1 个文件");
        assert!(
            !auth_file.exists(),
            "原认证文件必须已移走（客户端才会进登录页）"
        );
        assert!(moved[0].1.exists(), "备份必须存在");
        assert_eq!(
            std::fs::read_to_string(&moved[0].1).expect("读备份"),
            "{\"account\":{\"uid\":\"u1\"}}"
        );
        assert!(
            !auth_file.with_extension("info.logged-out").exists(),
            "不得写 logged-out 标记（不能吊销旧会话 / 让快照失效）"
        );
        // 清理迁移标记勿误伤：.migrated 留在原地（客户端仍按新布局读写）。
        assert!(auth_dir.join("workbuddy-desktop.info.migrated").exists());

        // 回滚：恢复原路径。
        restore_archived(&moved);
        assert!(auth_file.exists(), "回滚后原认证文件应恢复");
        assert!(!moved[0].1.exists(), "回滚后备份文件应已移回");

        match previous_home {
            Some(value) => std::env::set_var(HOME_ENV_VAR, value),
            None => std::env::remove_var(HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 不存在的账号：直接返回可读错误，不触碰任何文件 / 进程。
    #[test]
    fn prepare_workbuddy_login_rejects_unknown_account() {
        let error = prepare_workbuddy_login("no-such-account-id").expect_err("未知账号应拒绝");
        assert!(error.contains("账号不存在"), "{error}");
    }
}
