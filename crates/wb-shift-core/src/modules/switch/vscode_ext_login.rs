//! 「在 VS Code 中登录该账号」的登录前准备（切号被拦后的恢复辅助入口）。
//!
//! 插件 5.x 的登录态由两处组成：VS Code `User/globalStorage/state.vscdb` 的 secret 行
//! （`secret://{"extensionId":"tencent-cloud.coding-copilot","key":"Tencent-Cloud.coding-copilot.new.accessToken"}`）
//! 与扩展宿主本地文件 `CodeBuddyExtension/Data/Public/auth/Tencent-Cloud.coding-copilot@vscode.info`
//! （实测只删 secret 行时插件启动会从该文件恢复登录态）。流程与 `prepare_codebuddy_ide_login`
//! 同构：目标已是 live 账号 → 只打开/聚焦；否则优雅关闭 VS Code → 备份 `state.vscdb(+wal/shm)`
//! 并移开扩展宿主 auth 文件、清 `activeAccountId` 回退来源、只删插件 auth secret 行 →
//! 重新打开进登录页；任一步失败按序恢复备份与移开文件、尽量重开并如实报告。
//!
//! 不保存登录态快照，不写凭据，不登记/变更所有权槽，不吊销服务端会话；遵守
//! 「官方客户端持有期间 Shift 不后台续期」的设计，不触碰续期闸门。

use std::path::PathBuf;

use serde_json::{json, Value};

use crate::modules::{account, auth_file, config, vscode_ext};

use super::ide_legacy_auth::archive_vscode_ext_auth_files;
use super::ide_login::StateDbBackup;

/// 失败回滚：恢复 `state.vscdb` 备份、移回的扩展宿主登录态文件与 `vscode_ext.json`
/// 快照 → 原先在运行则尽量重开。
fn rollback_and_describe(
    backup: &StateDbBackup,
    moved: &[(PathBuf, PathBuf)],
    state_previous: Option<&[u8]>,
    was_running: bool,
    original: String,
) -> String {
    let mut message = original;
    // 回滚也要在 credentials.lock 内完成；锁内不再取其它锁。
    let restore = match auth_file::try_acquire_credential_write_lock() {
        Ok(_credential_lock) => {
            let db_restore = backup.restore();
            let files_restore = super::client_login::restore_archived(moved);
            vscode_ext::restore_active_account_state(state_previous);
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
            let _ = backup.discard();
            let _ = super::client_login::discard_archived(moved);
        }
        Err(error) => {
            message.push_str(&format!(
                "；且恢复原登录态失败：{error}（备份仍保留在 {}）",
                backup.location()
            ));
        }
    }
    if was_running {
        match vscode_ext::open_vscode() {
            Ok(()) => message.push_str("；已重新打开 VS Code"),
            Err(error) => message.push_str(&format!("；且重新打开 VS Code 失败：{error}")),
        }
    }
    message
}

/// 切号被拦在「VS Code 中尚未登录该账号」时调用：退出插件当前账号并打开登录页。
///
/// 返回不含任何令牌：`{ ok, alreadyLoggedIn, kind, variant, previousAccount,
/// previousSnapshotSaved, movedAuthFiles, removedSecretRows, backupCleaned }`。
pub fn prepare_vscode_ext_login(account_id: &str) -> Result<Value, String> {
    let acc =
        account::find_account(account_id).ok_or_else(|| format!("账号不存在: {account_id}"))?;
    let uid = account::get_str(&acc, "uid").unwrap_or_default();
    if uid.trim().is_empty() {
        return Err("账号缺少 uid，无法在 VS Code 中登录".to_string());
    }
    let variant = account::variant_of(&acc);

    // 目标已是插件当前 live 账号：只打开 / 聚焦，不动登录态。
    let active_uid = vscode_ext::active_ext_uid();
    if active_uid.as_deref().map(str::trim) == Some(uid.trim()) {
        vscode_ext::open_vscode()?;
        return Ok(json!({
            "ok": true,
            "alreadyLoggedIn": true,
            "kind": "vscode-ext",
            "variant": variant.as_str(),
            "previousAccount": "",
            "previousSnapshotSaved": false,
            "movedAuthFiles": 0,
            "removedSecretRows": 0,
            "backupCleaned": true,
        }));
    }

    // 当前 live 账号用于回执展示（不保存快照；原插件登录态由本地登出清除）。
    let previous = active_uid.as_deref().and_then(|current| {
        let current = current.trim();
        account::load_accounts().into_iter().find(|candidate| {
            account::get_str(candidate, "uid")
                .map(|candidate_uid| candidate_uid.trim() == current)
                .unwrap_or(false)
        })
    });
    let previous_account = previous
        .as_ref()
        .map(account::account_display_name)
        .unwrap_or_default();

    let db = vscode_ext::existing_state_db_path().ok_or_else(|| {
        "未找到 VS Code 状态数据库（state.vscdb）；请先打开一次 VS Code 并安装 CodeBuddy 插件后再试。"
            .to_string()
    })?;

    // 关闭 VS Code（未运行则跳过；关/开进程不持 credentials.lock）。
    let was_running = vscode_ext::is_vscode_running();
    if was_running {
        vscode_ext::close_vscode_for_switch(true)?;
    }

    // 备份 state.vscdb(+wal/shm)、移开扩展宿主登录态文件 `coding-copilot*.info`、
    // 清 activeAccountId 回退来源、只删登录 secret 行（不吊销服务端）。
    let stamp = format!(
        "vscode-ext-login-{}-{}",
        config::now_ms(),
        std::process::id()
    );
    let backup_dir = config::store_dir().join("backups");
    let prepared = match auth_file::try_acquire_credential_write_lock() {
        Ok(_credential_lock) => match StateDbBackup::create(Some(&db), &backup_dir, &stamp) {
            Ok(backup) => match archive_vscode_ext_auth_files(&backup_dir, &stamp) {
                Ok(moved) => match vscode_ext::clear_active_account_state() {
                    Ok(state_previous) => match vscode_ext::remove_ext_auth_secret_rows() {
                        Ok(removed) => Ok((backup, state_previous, moved, removed)),
                        Err(error) => {
                            vscode_ext::restore_active_account_state(state_previous.as_deref());
                            let db_restore = backup.restore();
                            let files_restore = super::client_login::restore_archived(&moved);
                            let restore = match (db_restore, files_restore) {
                                (Ok(()), Ok(())) => Ok(()),
                                (Err(error), Ok(())) => Err(error),
                                (Ok(()), Err(error)) => Err(error),
                                (Err(db_error), Err(files_error)) => {
                                    Err(format!("{db_error}；{files_error}"))
                                }
                            };
                            let message = match restore {
                                Ok(()) => {
                                    let _ = backup.discard();
                                    let _ = super::client_login::discard_archived(&moved);
                                    format!(
                                        "删除 VS Code 插件本地登录态失败：{error}；已恢复原登录态备份"
                                    )
                                }
                                Err(restore_error) => format!(
                                    "删除 VS Code 插件本地登录态失败：{error}；且恢复原登录态失败：{restore_error}（备份仍保留在 {}）",
                                    backup.location()
                                ),
                            };
                            Err(message)
                        }
                    },
                    Err(error) => {
                        let files_restore = super::client_login::restore_archived(&moved);
                        let restore_note = match files_restore {
                            Ok(()) => {
                                let _ = super::client_login::discard_archived(&moved);
                                let _ = backup.discard();
                                String::new()
                            }
                            Err(files_error) => {
                                format!("；且移回扩展宿主登录态文件失败：{files_error}")
                            }
                        };
                        Err(format!("{error}{restore_note}"))
                    }
                },
                Err(error) => {
                    let _ = backup.discard();
                    Err(error)
                }
            },
            Err(error) => Err(error),
        },
        Err(lock_error) => Err(format!(
            "无法获取凭据写入锁，未改动 VS Code 登录态（{lock_error}）"
        )),
    };
    let (backup, state_previous, moved, removed) = match prepared {
        Ok(value) => value,
        Err(error) => {
            let message = if was_running {
                match vscode_ext::open_vscode() {
                    Ok(()) => format!("{error}；已重新打开 VS Code"),
                    Err(reopen_error) => {
                        format!("{error}；且重新打开 VS Code 失败：{reopen_error}")
                    }
                }
            } else {
                error
            };
            return Err(message);
        }
    };

    // 打开 VS Code 登录页；启动失败则恢复备份与状态快照并尽量重开（如实报告）。
    if let Err(error) = vscode_ext::open_vscode() {
        return Err(rollback_and_describe(
            &backup,
            &moved,
            state_previous.as_deref(),
            was_running,
            format!("打开 VS Code 登录页失败：{error}"),
        ));
    }

    // 成功进入登录页：清理备份副本（含旧 secret/扩展宿主登录态文件，不能长期留在 backups/）。
    let db_cleaned = backup.discard().is_ok();
    let files_cleaned = super::client_login::discard_archived(&moved).is_ok();
    let backup_cleaned = db_cleaned && files_cleaned;
    Ok(json!({
        "ok": true,
        "alreadyLoggedIn": false,
        "kind": "vscode-ext",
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
    fn prepare_vscode_ext_login_rejects_unknown_account() {
        let error = prepare_vscode_ext_login("no-such-account-id").expect_err("未知账号应拒绝");
        assert!(error.contains("账号不存在"), "{error}");
    }
}
