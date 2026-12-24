// 重登后同步 IDE 的 owner 迁移用例。

use super::{fingerprint, gate, lock_env, seed, shift_account, Sandbox};
use crate::modules::credential_owner::store;
use crate::modules::credential_owner::{
    note_ide_relogin_synced, note_oauth_relogin, OwnerHolder, OwnerState, RtBlock, RtGateDecision,
};
use crate::modules::refresh_audit::RefreshTrigger;

/// 重登把 owner 复位成 shift 后，IDE 正持有该账号：同步写回成功要迁到
/// official_client + holder=codebuddy_ide，并带上新一代的指纹与 generation。
#[tokio::test]
async fn ide_relogin_sync_moves_shift_owner_to_official_client_codebuddy_ide() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("relogin-ide-sync");
    let account = shift_account("acc-relogin-ide", "rt-relogin-ide");
    sandbox.account(&account);
    seed(&account, OwnerState::Shift, 1, &fingerprint(&account));

    note_oauth_relogin(&account).expect("OAuth 重登");
    note_ide_relogin_synced(&account).expect("同步 IDE 后记 owner");

    let store::OwnerFileState::Loaded(owner) = store::read_owner_file() else {
        panic!("owner 文件应可读");
    };
    let identity = store::account_key(&account).expect("账号键");
    assert_eq!(owner[&identity].owner, OwnerState::OfficialClient);
    assert_eq!(owner[&identity].holder, Some(OwnerHolder::CodeBuddyIde));
    assert_eq!(owner[&identity].fingerprint, fingerprint(&account));
    assert_eq!(owner[&identity].generation, 1);
    // 闸门立刻按「官方客户端持有」阻断 Shift 发 RT（否则两边都刷新互踢）。
    assert_eq!(
        gate(&account, RefreshTrigger::Manual),
        RtGateDecision::Block(RtBlock::OfficialClientOwned)
    );
}
