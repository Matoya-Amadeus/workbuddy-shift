//! 重登成功后把新一代凭据同步进「正以该账号登录的 IDE（A 方案）。
//!
//! 扫码重登换掉整个授权 family：旧一代 RT 在服务端立即失效。若 CodeBuddy IDE 此刻
//! 正登录着同一个 uid，它手里仍是上一代 — 下一次自己刷新就会拿到 401 / 12153。
//! 因此重登写回账号库、`note_oauth_relogin` 复位 owner=shift 之后：
//!
//! - IDE 当前登录的不是这个账号（或读不到 secret）→ 不动 IDE，owner 保持 `shift`；
//! - IDE 正是这个账号 → 运行中先关停（运行中的 IDE 会用内存旧代覆写 secret）→ 持凭据
//!   写锁重读账号库校验 → `build_session_json` 重建新代 secret 注入 → 若刚才在运行则
//!   重新拉起 → 所有权记 `official_client` + `holder=codebuddy_ide`（IDE 才是持有者，
//!   Shift 的闸门随即停止替它发 RT）。
//!
//! 任一失败都只记日志、不把重登结果判失败：新代已写进账号库，下次切号按 `owner=shift`
//! 的明文路径仍会把新代写进 IDE。

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::modules::account::{self, get_str, variant_of};
use crate::modules::error_log;
use crate::modules::variant::WbVariant;
use crate::modules::vscode_cn_inject::CodeBuddyIdeFlavor;
use crate::modules::{
    auth_file, codebuddy_cn_ide, codebuddy_ide, credential_owner, vscode_cn_inject,
};

/// 重登后同步 IDE 的统一日志标签。
pub(crate) const IDE_RELOGIN_SYNC_LOG_LABEL: &str = "重登后同步IDE";

/// 重登后是否需要把新代凭据写回 IDE。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdeReloginSyncPlan {
    /// IDE 当前登录的不是该账号（未登录 / 别的账号 / 读不到）→ 不动 IDE。
    Skip,
    /// IDE 正以该账号登录 → 写回新代并把 owner 迁到 `official_client`。
    Sync,
}

/// 纯决策：重登账号 uid 与 IDE 当前登录 uid 必须逐字相等且非空。
pub(crate) fn ide_relogin_sync_plan(
    target_uid: Option<&str>,
    ide_uid: Option<&str>,
) -> IdeReloginSyncPlan {
    let Some(target) = target_uid.map(str::trim).filter(|uid| !uid.is_empty()) else {
        return IdeReloginSyncPlan::Skip;
    };
    match ide_uid.map(str::trim) {
        Some(current) if current == target => IdeReloginSyncPlan::Sync,
        _ => IdeReloginSyncPlan::Skip,
    }
}

/// 账号档位对应的 IDE：国内版 → CodeBuddy CN；国际版 → CodeBuddy。
pub(crate) fn ide_flavor_for(variant: WbVariant) -> CodeBuddyIdeFlavor {
    match variant {
        WbVariant::Cn => CodeBuddyIdeFlavor::Cn,
        WbVariant::Ai => CodeBuddyIdeFlavor::Intl,
    }
}

/// 同步结果（供调用方与测试断言；日志在函数内部落盘）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IdeReloginSyncOutcome {
    /// IDE 当前不是该账号，未动 IDE（owner 保持 shift）。
    Skipped,
    /// 新代已写入 IDE 并记 owner=official_client + holder=codebuddy_ide。
    Synced { restarted: bool },
    /// 决定同步但写回失败（owner 保持 shift，仅记日志）。
    Failed(String),
}

fn ide_is_running(flavor: CodeBuddyIdeFlavor) -> bool {
    match flavor {
        CodeBuddyIdeFlavor::Cn => codebuddy_cn_ide::is_codebuddy_cn_running(),
        CodeBuddyIdeFlavor::Intl => codebuddy_ide::is_codebuddy_ide_running(),
    }
}

fn close_ide(flavor: CodeBuddyIdeFlavor) -> Result<(), String> {
    match flavor {
        CodeBuddyIdeFlavor::Cn => codebuddy_cn_ide::close_codebuddy_cn(20),
        CodeBuddyIdeFlavor::Intl => codebuddy_ide::close_codebuddy_ide(20),
    }
}

fn launch_ide(flavor: CodeBuddyIdeFlavor) -> Result<(), String> {
    match flavor {
        CodeBuddyIdeFlavor::Cn => codebuddy_cn_ide::launch_codebuddy_cn(),
        CodeBuddyIdeFlavor::Intl => codebuddy_ide::launch_codebuddy_ide(),
    }
}

fn active_ide_uid(flavor: CodeBuddyIdeFlavor) -> Option<String> {
    match flavor {
        CodeBuddyIdeFlavor::Cn => codebuddy_cn_ide::active_cn_ide_uid(),
        CodeBuddyIdeFlavor::Intl => codebuddy_ide::active_intl_ide_uid(),
    }
}

fn build_session_for(flavor: CodeBuddyIdeFlavor, account: &Value) -> String {
    match flavor {
        CodeBuddyIdeFlavor::Cn => codebuddy_cn_ide::build_session_json(account),
        CodeBuddyIdeFlavor::Intl => codebuddy_ide::build_session_json(account),
    }
}

fn ide_data_dir(flavor: CodeBuddyIdeFlavor) -> Option<PathBuf> {
    match flavor {
        CodeBuddyIdeFlavor::Cn => vscode_cn_inject::codebuddy_cn_data_dir(),
        CodeBuddyIdeFlavor::Intl => vscode_cn_inject::codebuddy_ide_data_dir(flavor),
    }
}

fn inject_session(
    flavor: CodeBuddyIdeFlavor,
    session: &str,
    data_dir: &Path,
) -> Result<(), String> {
    let path = match flavor {
        CodeBuddyIdeFlavor::Cn => {
            vscode_cn_inject::inject_codebuddy_cn_secret(session, Some(data_dir))
        }
        CodeBuddyIdeFlavor::Intl => {
            vscode_cn_inject::inject_codebuddy_ide_secret(flavor, session, Some(data_dir))
        }
    }?;
    eprintln!(
        "[relogin] 已把重登新代写入 {}：{}",
        flavor.product_label(),
        path.display()
    );
    Ok(())
}

fn mark_active_account(flavor: CodeBuddyIdeFlavor, account_id: &str) {
    let result = match flavor {
        CodeBuddyIdeFlavor::Cn => codebuddy_cn_ide::set_active_account_id(account_id),
        CodeBuddyIdeFlavor::Intl => codebuddy_ide::set_active_account_id(account_id),
    };
    if let Err(error) = result {
        eprintln!("[relogin] 写入 IDE 当前账号标记失败（不影响已注入的 secret）：{error}");
    }
}

fn failure_detail(saved: &Value, flavor: CodeBuddyIdeFlavor, reason: &str) -> String {
    format!(
        "accountId={} flavor={} result=failed ownerAfter=shift reason={reason}",
        get_str(saved, "id").unwrap_or_else(|| "-".to_string()),
        flavor.product_label(),
    )
}

/// 重登成功后的 IDE 同步入口（见模块文档）。只记日志、不返回错误：失败不得影响重登结果。
pub(crate) fn sync_relogin_credentials_to_ide(saved: &Value) -> IdeReloginSyncOutcome {
    let Some(uid) = get_str(saved, "uid") else {
        return IdeReloginSyncOutcome::Skipped;
    };
    let flavor = ide_flavor_for(variant_of(saved));
    let ide_uid = active_ide_uid(flavor);
    if ide_relogin_sync_plan(Some(&uid), ide_uid.as_deref()) == IdeReloginSyncPlan::Skip {
        return IdeReloginSyncOutcome::Skipped;
    }

    let was_running = ide_is_running(flavor);
    if was_running {
        if let Err(error) = close_ide(flavor) {
            let reason = format!("关闭 {} 失败：{error}", flavor.product_label());
            error_log::record(
                "backend",
                IDE_RELOGIN_SYNC_LOG_LABEL,
                &failure_detail(saved, flavor, &reason),
            );
            return IdeReloginSyncOutcome::Failed(reason);
        }
    }

    let result = write_new_generation_to_ide(saved, &uid, flavor);

    if was_running {
        if let Err(error) = launch_ide(flavor) {
            eprintln!(
                "[relogin] 重登凭据已处理，但重新拉起 {} 失败：{error}",
                flavor.product_label()
            );
        }
    }

    match result {
        Ok(()) => {
            error_log::record(
                "backend",
                IDE_RELOGIN_SYNC_LOG_LABEL,
                &format!(
                    "accountId={} flavor={} result=synced ownerAfter=official_client holder=codebuddy_ide restarted={was_running}",
                    get_str(saved, "id").unwrap_or_else(|| "-".to_string()),
                    flavor.product_label(),
                ),
            );
            IdeReloginSyncOutcome::Synced {
                restarted: was_running,
            }
        }
        Err(reason) => {
            error_log::record(
                "backend",
                IDE_RELOGIN_SYNC_LOG_LABEL,
                &failure_detail(saved, flavor, &reason),
            );
            IdeReloginSyncOutcome::Failed(reason)
        }
    }
}

/// 持凭据写锁重读账号库 → 校验仍是同一账号同一档位 → 确认 IDE 仍登录着它 → 注入新代
/// secret → 释放写锁 → 落 owner（`note_ide_relogin_synced`）。
fn write_new_generation_to_ide(
    saved: &Value,
    uid: &str,
    flavor: CodeBuddyIdeFlavor,
) -> Result<(), String> {
    // 与切号/刷新共用 credentials 写锁：锁内重读账号库，写进 IDE 的必须是最新那一代。
    let write_lock = auth_file::try_acquire_credential_write_lock()?;
    let key = get_str(saved, "id")
        .or_else(|| get_str(saved, "uid"))
        .ok_or_else(|| "重登记录缺少 id/uid".to_string())?;
    let fresh = account::find_account(&key)
        .ok_or_else(|| "目标账号已不存在（可能刚被删除）".to_string())?;
    if get_str(&fresh, "uid").as_deref() != Some(uid) {
        return Err("账号库里的 uid 与重登账号不一致，已放弃覆盖 IDE".to_string());
    }
    if ide_flavor_for(variant_of(&fresh)) != flavor {
        return Err("账号档位在写入前发生变化，已放弃覆盖 IDE".to_string());
    }
    // 关停 IDE 与取锁之间可能被另一个进程切号：写前再确认一次 IDE 仍是该账号。
    let current = active_ide_uid(flavor);
    if ide_relogin_sync_plan(Some(uid), current.as_deref()) != IdeReloginSyncPlan::Sync {
        return Err("IDE 当前登录账号已不是该账号，已放弃覆盖".to_string());
    }
    let data_dir = ide_data_dir(flavor)
        .ok_or_else(|| format!("无法定位 {} 数据目录", flavor.product_label()))?;
    let session = build_session_for(flavor, &fresh);
    inject_session(flavor, &session, &data_dir)?;
    if let Some(id) = get_str(&fresh, "id") {
        mark_active_account(flavor, &id);
    }
    // 锁序：owner 落盘会取 credential-owner.lock，必须在释放 credentials.lock 之后。
    drop(write_lock);
    credential_owner::note_ide_relogin_synced(&fresh)
        .map_err(|error| format!("新代凭据已写入 IDE，但续期所有权状态写入失败：{error}"))
}
