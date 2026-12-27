//! IDE 扩展宿主本地登录态文件（`Public/auth/Tencent-Cloud.genie-ide*.info`）的定位与移开。
//!
//! 官方 CodeBuddy IDE 除了把会话写在 `state.vscdb` 的 secret 行，扩展宿主还会在
//! `CodeBuddyExtension/Data/Public/auth/` 落一份 `<扩展>.info` 登录态文件。真机实测
//! （WorkBuddy Code 国际版 5.x，Windows）：只删 `state.vscdb` 的 auth secret 行后启动 IDE，
//! 扩展宿主会在十余秒内从该文件把会话重新写回 secret 存储（日志
//! `Session adopted from storage written by extension host`），IDE 不会停在登录页。
//! 因此「IDE 本地登出 → 登录页」必须把这份登录态文件也移开备份（等价桌面端的 auth
//! 文件）：不吊销服务端会话、不碰 `state.vscdb` 里其它 secret 行，失败时原样移回。

use std::path::{Path, PathBuf};

use crate::modules::variant::WbVariant;
use crate::modules::vscode_cn_inject::CodeBuddyIdeFlavor;

/// 扩展宿主登录态文件名前缀（国内版带 `-cn`，国际版无后缀；可能再有 `@domain` 尾缀）。
const IDE_AUTH_FILE_PREFIX: &str = "tencent-cloud.genie-ide";
/// VS Code CodeBuddy 插件（5.x）扩展宿主登录态文件名前缀（实测
/// `Public/auth/Tencent-Cloud.coding-copilot@vscode.info`；只删 `state.vscdb` secret 行时
/// 插件启动后会从该文件把会话写回，和 IDE 的 `genie-ide*.info` 是同一机制）。
const VSCODE_EXT_AUTH_FILE_PREFIX: &str = "tencent-cloud.coding-copilot";

/// 旧登录态目录（`CodeBuddyExtension/Data/Public/auth`）下匹配文件名前缀的 `.info` 文件。
fn auth_files_with_prefix(prefix_lower: &str) -> Vec<PathBuf> {
    let dir = WbVariant::legacy_public_auth_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| {
                        let lower = name.to_ascii_lowercase();
                        lower.starts_with(prefix_lower) && lower.ends_with(".info")
                    })
                    .unwrap_or(false)
        })
        .collect();
    files.sort();
    files
}

/// 当前 IDE 档位在旧登录态目录下的扩展宿主登录态文件（按路径排序；目录/文件缺失返回空）。
pub(super) fn legacy_ide_auth_files(flavor: CodeBuddyIdeFlavor) -> Vec<PathBuf> {
    auth_files_with_prefix(IDE_AUTH_FILE_PREFIX)
        .into_iter()
        .filter(|path| legacy_ide_auth_file_matches(flavor, path))
        .collect()
}

fn legacy_ide_auth_file_matches(flavor: CodeBuddyIdeFlavor, path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    if !lower.starts_with(IDE_AUTH_FILE_PREFIX) || !lower.ends_with(".info") {
        return false;
    }
    // 国内版文件名形如 `Tencent-Cloud.genie-ide-cn.info` /
    // `Tencent-Cloud.genie-ide-cn@codebuddycn.info`；国际版 `Tencent-Cloud.genie-ide.info`。
    let is_cn = lower.starts_with(&format!("{IDE_AUTH_FILE_PREFIX}-cn"));
    match flavor {
        CodeBuddyIdeFlavor::Cn => is_cn,
        CodeBuddyIdeFlavor::Intl => !is_cn,
    }
}

/// 把当前档位的扩展宿主登录态文件 rename 到 `backup_dir`；任一步失败回滚已移动的文件。
///
/// 返回 `(原路径, 备份路径)` 列表（供成功后清理或失败后移回）。
pub(super) fn archive_legacy_ide_auth_files(
    flavor: CodeBuddyIdeFlavor,
    backup_dir: &Path,
    stamp: &str,
) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let files = legacy_ide_auth_files(flavor);
    archive_auth_files(files, backup_dir, stamp, "IDE 本地登录态文件")
}

/// 把 VS Code 插件 5.x 的扩展宿主登录态文件（`coding-copilot*.info`）移开备份。
pub(super) fn archive_vscode_ext_auth_files(
    backup_dir: &Path,
    stamp: &str,
) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let files = auth_files_with_prefix(VSCODE_EXT_AUTH_FILE_PREFIX);
    archive_auth_files(files, backup_dir, stamp, "VS Code 插件本地登录态文件")
}

fn archive_auth_files(
    files: Vec<PathBuf>,
    backup_dir: &Path,
    stamp: &str,
    label: &str,
) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    std::fs::create_dir_all(backup_dir)
        .map_err(|error| format!("创建登录态备份目录失败：{error}"))?;
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (index, path) in files.into_iter().enumerate() {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("auth.info");
        let dest = backup_dir.join(format!("{stamp}-legacy-{index}-{name}"));
        if let Err(error) = std::fs::rename(&path, &dest) {
            let rollback = super::client_login::restore_archived(&moved);
            let note = match rollback {
                Ok(()) => String::new(),
                Err(rollback_error) => format!(
                    "；已移走文件的回滚也失败（{rollback_error}），备份保留在 {}",
                    backup_dir.display()
                ),
            };
            return Err(format!(
                "移开 {label} 失败（{}）：{error}{note}",
                path.display()
            ));
        }
        moved.push((path, dest));
    }
    Ok(moved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::config::HOME_ENV_VAR;

    fn write_public_auth_file(name: &str) {
        let dir = WbVariant::legacy_public_auth_dir();
        std::fs::create_dir_all(&dir).expect("建 Public/auth 目录");
        std::fs::write(dir.join(name), "{\"account\":{}}").expect("写测试登录态文件");
    }

    fn file_names(files: &[PathBuf]) -> Vec<String> {
        files
            .iter()
            .map(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default()
                    .to_string()
            })
            .collect()
    }

    /// 只匹配当前档位的扩展宿主登录态文件：国内版只认 `-cn*`，国际版只认非 `-cn`；
    /// 桌面端 `workbuddy-desktop*.info` 与无关文件不动。
    #[tokio::test]
    async fn legacy_ide_auth_files_match_only_current_flavor() {
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!(
            "wb-ide-legacy-auth-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let previous_home = std::env::var_os(HOME_ENV_VAR);
        std::env::set_var(HOME_ENV_VAR, &root);
        write_public_auth_file("Tencent-Cloud.genie-ide.info");
        write_public_auth_file("Tencent-Cloud.genie-ide@codebuddy.ai.info");
        write_public_auth_file("Tencent-Cloud.genie-ide-cn.info");
        write_public_auth_file("Tencent-Cloud.genie-ide-cn@codebuddycn.info");
        write_public_auth_file("workbuddy-desktop.info");
        write_public_auth_file("notes.info");

        assert_eq!(
            file_names(&legacy_ide_auth_files(CodeBuddyIdeFlavor::Intl)),
            vec![
                "Tencent-Cloud.genie-ide.info".to_string(),
                "Tencent-Cloud.genie-ide@codebuddy.ai.info".to_string(),
            ],
            "国际版只应是扩展宿主国际版登录态文件"
        );
        assert_eq!(
            file_names(&legacy_ide_auth_files(CodeBuddyIdeFlavor::Cn)),
            vec![
                "Tencent-Cloud.genie-ide-cn.info".to_string(),
                "Tencent-Cloud.genie-ide-cn@codebuddycn.info".to_string(),
            ],
            "国内版只应是扩展宿主国内版登录态文件"
        );

        match previous_home {
            Some(value) => std::env::set_var(HOME_ENV_VAR, value),
            None => std::env::remove_var(HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 移开 → 回滚能把原文件放回、失败不静默；成功后清理会删掉备份副本。
    #[tokio::test]
    async fn archive_legacy_ide_auth_files_moves_restores_and_discards() {
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!(
            "wb-ide-legacy-auth-move-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let previous_home = std::env::var_os(HOME_ENV_VAR);
        std::env::set_var(HOME_ENV_VAR, &root);
        write_public_auth_file("Tencent-Cloud.genie-ide-cn@codebuddycn.info");
        write_public_auth_file("Tencent-Cloud.genie-ide.info");
        write_public_auth_file("workbuddy-desktop.info");
        let auth_dir = WbVariant::legacy_public_auth_dir();
        let backup_dir = root.join(".workbuddy-shift").join("backups");

        let moved = archive_legacy_ide_auth_files(CodeBuddyIdeFlavor::Cn, &backup_dir, "stamp-ide")
            .expect("移开国内版 IDE 登录态文件");
        assert_eq!(moved.len(), 1, "只移国内版 IDE 登录态文件");
        assert!(
            !moved[0].0.exists(),
            "原文件必须已移走（否则 IDE 会静默恢复登录）"
        );
        assert!(moved[0].1.exists(), "备份必须存在");
        assert!(
            auth_dir.join("Tencent-Cloud.genie-ide.info").exists(),
            "国际版登录态文件不得被国内版准备移走"
        );
        assert!(
            auth_dir.join("workbuddy-desktop.info").exists(),
            "桌面端登录态文件不得被 IDE 准备移走"
        );

        super::super::client_login::restore_archived(&moved).expect("回滚成功");
        assert!(moved[0].0.exists(), "回滚后原文件应恢复");
        assert!(!moved[0].1.exists(), "回滚后备份应已移回");

        let moved =
            archive_legacy_ide_auth_files(CodeBuddyIdeFlavor::Intl, &backup_dir, "stamp-intl")
                .expect("移开国际版 IDE 登录态文件");
        assert_eq!(moved.len(), 1);
        super::super::client_login::discard_archived(&moved).expect("清理备份");
        assert!(!moved[0].1.exists(), "成功后备份副本应被清理");

        match previous_home {
            Some(value) => std::env::set_var(HOME_ENV_VAR, value),
            None => std::env::remove_var(HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&root);
    }
    /// VS Code 插件 5.x 的扩展宿主登录态文件（`coding-copilot*.info`）按自己的前缀匹配：
    /// 不会误移 IDE 的 `genie-ide*.info` 或桌面端 `workbuddy-desktop*.info`，且可回滚/清理。
    #[tokio::test]
    async fn vscode_ext_auth_files_archive_restore_and_discard() {
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!(
            "wb-vscode-ext-legacy-auth-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let previous_home = std::env::var_os(HOME_ENV_VAR);
        std::env::set_var(HOME_ENV_VAR, &root);
        write_public_auth_file("Tencent-Cloud.coding-copilot@vscode.info");
        write_public_auth_file("Tencent-Cloud.genie-ide-cn@codebuddycn.info");
        write_public_auth_file("workbuddy-desktop.info");
        let auth_dir = WbVariant::legacy_public_auth_dir();
        let backup_dir = root.join(".workbuddy-shift").join("backups");

        let moved =
            archive_vscode_ext_auth_files(&backup_dir, "stamp-ext").expect("移开插件登录态");
        assert_eq!(moved.len(), 1, "只移插件扩展宿主登录态文件");
        assert!(
            !auth_dir
                .join("Tencent-Cloud.coding-copilot@vscode.info")
                .exists(),
            "原文件必须已移走，否则插件启动后会从它恢复登录态"
        );
        assert!(auth_dir
            .join("Tencent-Cloud.genie-ide-cn@codebuddycn.info")
            .exists());
        assert!(auth_dir.join("workbuddy-desktop.info").exists());

        super::super::client_login::restore_archived(&moved).expect("回滚成功");
        assert!(auth_dir
            .join("Tencent-Cloud.coding-copilot@vscode.info")
            .exists());
        let moved = archive_vscode_ext_auth_files(&backup_dir, "stamp-ext-2").expect("再移开");
        super::super::client_login::discard_archived(&moved).expect("清理备份");
        assert!(!moved[0].1.exists(), "成功后备份副本应被清理");

        match previous_home {
            Some(value) => std::env::set_var(HOME_ENV_VAR, value),
            None => std::env::remove_var(HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
