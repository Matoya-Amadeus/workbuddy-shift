//! 「在 WorkBuddy 中登录该账号」的登录前准备（切号被拦后的恢复辅助入口）。
//!
//! 官方客户端以当前 live 认证文件为登录态：直接打开只会恢复上次账号，不会出现登录页。
//! 本模块按官方客户端行为准备登录现场：
//! 1. 当前 live 若是某个受管账号：先保存其桌面端登录态快照（之后切回时校验通过可恢复）；
//! 2. 关闭 WorkBuddy；
//! 3. 把当前认证文件移到 Shift 备份目录（**不写** `.logged-out`：不主动吊销旧会话，
//!    也让登录态快照的校验保持有效；客户端启动发现没有认证文件会进入登录页）；
//! 4. 重新启动 WorkBuddy —— 用户用目标账号扫码登录一次即可。
//!
//! 本入口只是切号被拦后的**手动恢复辅助**：需要用户确认、扫码登录一次，不是免登切号修复。
//!
//! 若 WorkBuddy 当前 live 已是目标账号：只打开/聚焦，不改动登录态。
//!
//! 失败路径：任一步失败必须把已移走的认证文件放回原处并如实报告回滚结果；回滚失败时
//! 保留备份并明确告知备份位置，绝不谎报「已恢复」。
//!
//! 锁：仅在移走/恢复认证文件的临界区持 `credentials.lock`（锁内不再取任何其它锁，
//! 遵守 `credentials.lock → session-ops → session-links` 顺序）；关/开客户端与
//! handoff 快照（会取 `credential-owner.lock`）都在锁外完成，宿主用 `SwitchState` 防并发。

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
            let rollback = restore_archived(&moved);
            let rollback_note = match rollback {
                Ok(()) => String::new(),
                Err(rollback_error) => format!(
                    "；已移走文件的回滚也失败（{rollback_error}），备份保留在 {}",
                    backup_dir.display()
                ),
            };
            return Err(format!(
                "移开认证文件失败（{}）：{error}{rollback_note}",
                path.display()
            ));
        }
        moved.push((path, dest));
    }
    Ok(moved)
}

/// 把已移走的认证文件放回原处；任何一步失败都返回 `Err`，不静默吞掉。
///
/// 只处理「原路径不存在且备份还在」的项；原路径已存在视为冲突并报错，避免覆盖
/// 在故障窗口里由客户端重新写出的新认证文件。
///
/// 同时供 `switch::ide_legacy_auth`（IDE 扩展宿主登录态文件的回滚）复用：两者都是
/// 「rename 到备份目录 → 失败/清理时移回或删除」的同一套语义。
pub(super) fn restore_archived(moved: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    let mut errors: Vec<String> = Vec::new();
    for (original, backup) in moved.iter().rev() {
        if original.exists() {
            if backup.exists() {
                errors.push(format!(
                    "原路径已存在新文件，未覆盖（{}；备份仍在 {}）",
                    original.display(),
                    backup.display()
                ));
            }
            continue;
        }
        if !backup.exists() {
            errors.push(format!("备份文件不存在，无法恢复（{}）", backup.display()));
            continue;
        }
        if let Err(error) = std::fs::rename(backup, original) {
            errors.push(format!(
                "恢复认证文件失败（{} → {}）：{error}",
                backup.display(),
                original.display()
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("；"))
    }
}

/// 成功后清理备份副本：先前登录态已由 `credential_owner::handoff` 快照保存（若为受管账号）
/// 或用户已明确要求切换登录，备份不再保留，避免登录态副本长期留在 `backups/`。
///
/// 与 [`restore_archived`] 同属「移开 → 恢复/清理」语义，IDE 登录态准备也复用本函数。
pub(super) fn discard_archived(moved: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    let mut errors: Vec<String> = Vec::new();
    for (_, backup) in moved {
        if backup.exists() {
            if let Err(error) = std::fs::remove_file(backup) {
                errors.push(format!("清理备份失败（{}）：{error}", backup.display()));
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("；"))
    }
}

fn backup_paths_note(moved: &[(PathBuf, PathBuf)], backup_dir: &Path) -> String {
    let paths: Vec<String> = moved
        .iter()
        .map(|(_, backup)| backup.display().to_string())
        .collect();
    if paths.is_empty() {
        format!("备份目录：{}", backup_dir.display())
    } else {
        format!("备份保留在：{}", paths.join("、"))
    }
}

/// live 认证文件里的 access/refresh token 必须都是 `$wbEncrypted` 信封，才允许调用既有
/// handoff 保存登录态快照；明文 token 一律不落盘（#143 结论 / #151 条件 5）。
fn live_tokens_are_enveloped(variant: WbVariant) -> bool {
    let Some(root) = auth_file::read_auth_file(variant) else {
        return false;
    };
    let Some(auth) = root.get("auth").and_then(Value::as_object) else {
        return false;
    };
    ["accessToken", "refreshToken"].iter().all(|key| {
        auth.get(*key)
            .and_then(Value::as_object)
            .is_some_and(|token| token.contains_key("$wbEncrypted"))
    })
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
                "backupCleaned": true,
            }));
        }
    }

    // 1) 当前 live 若是某个受管账号：只有 access/refresh token 均为加密信封时才走既有
    //    handoff 能力保存快照；明文 token 一律不落盘（#143 结论）。handoff 内部会取
    //    credential-owner.lock，因此必须在 credentials.lock 之外调用，遵守锁顺序。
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
        if live_tokens_are_enveloped(variant) {
            credential_owner::handoff::capture(variant, previous_acc).map_err(|error| {
                format!("无法保存当前 WorkBuddy 登录态快照（已取消，登录文件未改动）：{error}")
            })?;
            previous_snapshot_saved = true;
            credential_owner::note_handoff_snapshot(previous_acc)?;
        }
    }

    // 2) 关闭 WorkBuddy（未运行则跳过）。
    let was_running = process::is_workbuddy_running(variant);
    if was_running {
        process::close_workbuddy(variant, 20)?;
    }

    // 3) 移开当前认证文件（不写 `.logged-out`）；credentials.lock 只覆盖这一步，锁内不取其它锁。
    let stamp = format!(
        "workbuddy-login-{}-{}",
        crate::modules::config::now_ms(),
        std::process::id()
    );
    let backup_dir = crate::modules::config::store_dir().join("backups");
    let archived = match auth_file::try_acquire_credential_write_lock() {
        Ok(_credential_lock) => match archive_auth_files(variant, &backup_dir, &stamp) {
            Ok(moved) => moved,
            Err(error) => {
                let reopen = if was_running {
                    match process::launch_workbuddy(variant, None) {
                        Ok(()) => "；已重新打开 WorkBuddy",
                        Err(_) => "；且重新打开 WorkBuddy 失败",
                    }
                } else {
                    ""
                };
                return Err(format!("{error}{reopen}"));
            }
        },
        Err(lock_error) => {
            let reopen = if was_running {
                match process::launch_workbuddy(variant, None) {
                    Ok(()) => "；已重新打开 WorkBuddy",
                    Err(_) => "；且重新打开 WorkBuddy 失败",
                }
            } else {
                ""
            };
            return Err(format!(
                "无法获取凭据写入锁，未改动认证文件（{lock_error}）{reopen}"
            ));
        }
    };

    // 4) 重新启动 WorkBuddy —— 无认证文件 → 进入登录页；启动失败恢复原文件并如实报告。
    if let Err(error) = process::launch_workbuddy(variant, None) {
        let restore_result = match auth_file::try_acquire_credential_write_lock() {
            Ok(_credential_lock) => restore_archived(&archived),
            Err(lock_error) => Err(format!("无法获取凭据写入锁：{lock_error}")),
        };
        return Err(match restore_result {
            Ok(()) => format!("无法启动 WorkBuddy 登录页（已恢复原认证文件）：{error}"),
            Err(rollback_error) => format!(
                "无法启动 WorkBuddy 登录页：{error}；且恢复原认证文件失败：{rollback_error}；{}",
                backup_paths_note(&archived, &backup_dir)
            ),
        });
    }

    // 5) 登录页已打开：成功后才清理已移走的备份副本（避免备份长期堆积/泄漏）。
    let backup_cleaned = discard_archived(&archived).is_ok();

    Ok(json!({
        "ok": true,
        "alreadyLoggedIn": false,
        "kind": "workbuddy",
        "variant": variant.as_str(),
        "previousAccount": previous_account,
        "previousSnapshotSaved": previous_snapshot_saved,
        "movedAuthFiles": archived.len(),
        "backupCleaned": backup_cleaned,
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

        // 回滚：恢复原路径，并确认如实返回 Ok。
        restore_archived(&moved).expect("回滚应成功");
        assert!(auth_file.exists(), "回滚后原认证文件应恢复");
        assert!(!moved[0].1.exists(), "回滚后备份文件应已移回");

        match previous_home {
            Some(value) => std::env::set_var(HOME_ENV_VAR, value),
            None => std::env::remove_var(HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 回滚失败必须返回 Err，不得静默当作恢复成功。
    #[test]
    fn restore_archived_reports_failure_instead_of_swallowing_it() {
        let root =
            std::env::temp_dir().join(format!("wb-restore-fail-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).expect("建目录");
        let original = root.join("workbuddy-desktop.info");
        let missing_backup = root.join("missing-backup.info");
        let error = restore_archived(&[(original.clone(), missing_backup)])
            .expect_err("备份缺失时回滚必须报错");
        assert!(error.contains("备份文件不存在"), "{error}");

        // 原路径已有文件时也报冲突，不覆盖。
        let backup = root.join("backup.info");
        std::fs::write(&original, "new").expect("写原文件");
        std::fs::write(&backup, "old").expect("写备份");
        let error = restore_archived(&[(original.clone(), backup)])
            .expect_err("原路径已存在时必须报告冲突");
        assert!(error.contains("原路径已存在"), "{error}");
        assert_eq!(std::fs::read_to_string(&original).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 成功后清理备份副本；备份不存在时也不报错（幂等）。
    #[test]
    fn discard_archived_removes_backup_files() {
        let root = std::env::temp_dir().join(format!(
            "wb-discard-backup-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).expect("建目录");
        let original = root.join("original.info");
        let backup = root.join("backup.info");
        std::fs::write(&backup, "{}").expect("写备份");
        discard_archived(&[(original, backup.clone())]).expect("清理成功");
        assert!(!backup.exists());
        discard_archived(&[(root.join("a"), backup)]).expect("重复清理幂等");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 不存在的账号：直接返回可读错误，不触碰任何文件 / 进程。
    #[test]
    fn prepare_workbuddy_login_rejects_unknown_account() {
        let error = prepare_workbuddy_login("no-such-account-id").expect_err("未知账号应拒绝");
        assert!(error.contains("账号不存在"), "{error}");
    }

    /// 只有 access/refresh token 都是 `$wbEncrypted` 信封时才允许保存既有 handoff 快照；
    /// 明文 token 一律不落盘（#151 条件 5）。
    #[tokio::test]
    async fn live_tokens_are_enveloped_rejects_plaintext_tokens() {
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!(
            "wb-prepare-login-envelope-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let previous_home = std::env::var_os(HOME_ENV_VAR);
        std::env::set_var(HOME_ENV_VAR, &root);
        let auth_dir = root.join(".workbuddy").join("auth");
        std::fs::create_dir_all(&auth_dir).expect("建 auth 目录");
        std::fs::write(auth_dir.join("workbuddy-desktop.info.migrated"), "{}").expect("写迁移标记");
        let auth_file = auth_dir.join("workbuddy-desktop.info");
        let envelope = json!({"$wbEncrypted": 1, "envelope": "blob"});
        std::fs::write(
            &auth_file,
            json!({
                "account": {"uid": "u1"},
                "auth": {"accessToken": "at-plain", "refreshToken": "rt-plain"}
            })
            .to_string(),
        )
        .expect("写明文认证文件");
        assert!(
            !live_tokens_are_enveloped(WbVariant::Cn),
            "明文 AT/RT 不得走 handoff 快照"
        );
        std::fs::write(
            &auth_file,
            json!({
                "account": {"uid": "u1"},
                "auth": {"accessToken": envelope, "refreshToken": envelope}
            })
            .to_string(),
        )
        .expect("写信封认证文件");
        assert!(
            live_tokens_are_enveloped(WbVariant::Cn),
            "信封 token 可以走既有 handoff 快照"
        );
        match previous_home {
            Some(value) => std::env::set_var(HOME_ENV_VAR, value),
            None => std::env::remove_var(HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
