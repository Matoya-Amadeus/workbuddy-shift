// 重登后同步 IDE：纯决策单测。

use super::super::ide_sync::{ide_flavor_for, ide_relogin_sync_plan, IdeReloginSyncPlan};
use crate::modules::variant::WbVariant;
use crate::modules::vscode_cn_inject::CodeBuddyIdeFlavor;

/// 只有 IDE 当前登录 uid 与重登账号 uid 逐字相等才同步；未登录 / 空 uid / 别的账号一律跳过。
#[test]
fn sync_plan_only_when_ide_is_logged_in_as_the_relogin_account() {
    assert_eq!(
        ide_relogin_sync_plan(Some("u-1"), Some("u-1")),
        IdeReloginSyncPlan::Sync
    );
    assert_eq!(
        ide_relogin_sync_plan(Some("u-1"), Some("u-2")),
        IdeReloginSyncPlan::Skip
    );
    assert_eq!(
        ide_relogin_sync_plan(Some("u-1"), None),
        IdeReloginSyncPlan::Skip
    );
    assert_eq!(
        ide_relogin_sync_plan(None, Some("u-1")),
        IdeReloginSyncPlan::Skip
    );
    assert_eq!(
        ide_relogin_sync_plan(Some("   "), Some("   ")),
        IdeReloginSyncPlan::Skip,
        "空白 uid 不算同一账号"
    );
}

/// 账号档位决定同步到哪一个 IDE：国内版 → CN IDE，国际版 → 国际版 IDE。
#[test]
fn relogin_ide_flavor_follows_account_variant() {
    assert_eq!(ide_flavor_for(WbVariant::Cn), CodeBuddyIdeFlavor::Cn);
    assert_eq!(ide_flavor_for(WbVariant::Ai), CodeBuddyIdeFlavor::Intl);
}
