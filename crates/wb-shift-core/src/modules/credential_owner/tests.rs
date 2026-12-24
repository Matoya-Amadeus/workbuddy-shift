//! credential_owner 单测：闸门矩阵 / inflight marker / 迁移语义 / 事件证据。

use super::gate::{
    check_rt_request_readonly, gate_rt_request, renewal_ownership_snapshot_with_ide_uids,
};
use super::store;
use super::*;
use crate::modules::config::{store_dir, HOME_ENV_VAR};
use crate::modules::refresh_audit::RefreshTrigger;
use serde_json::{json, Value};

struct Sandbox {
    root: std::path::PathBuf,
    previous: Option<std::ffi::OsString>,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "wb-shift-credential-owner-{}-{name}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).expect("创建沙箱目录");
        let previous = std::env::var_os(HOME_ENV_VAR);
        std::env::set_var(HOME_ENV_VAR, &root);
        Self { root, previous }
    }

    fn store(&self) -> std::path::PathBuf {
        crate::modules::config::store_dir()
    }

    fn account(&self, account: &Value) {
        crate::modules::account::save_accounts(std::slice::from_ref(account)).expect("写账号库");
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(HOME_ENV_VAR, value),
            None => std::env::remove_var(HOME_ENV_VAR),
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn lock_env() -> tokio::sync::MutexGuard<'static, ()> {
    crate::modules::TEST_ENV_LOCK.lock().await
}

fn shift_account(id: &str, rt: &str) -> Value {
    json!({
        "id": id,
        "uid": format!("uid-{id}"),
        "variant": "cn",
        "access_token": "at-1",
        "refresh_token": rt,
        "expiresAt": 1_700_000_000_000i64,
    })
}

fn seed(account: &Value, owner: OwnerState, generation: u64, fingerprint: &str) {
    let identity = store::account_key(account).expect("账号键");
    store::update_owner_file(|accounts| {
        accounts.insert(
            identity,
            OwnerRecord::from_legacy_fields(
                owner,
                None,
                generation,
                fingerprint,
                "",
                1,
                "test",
                "test",
            ),
        );
    })
    .expect("写 owner 文件");
}

fn fingerprint(account: &Value) -> String {
    store::fingerprint_of(account)
}

/// holder 维度：显式 `Some(CodeBuddyIde)` 必须原样往返；v1 旧记录缺 `holder` 字段时按
/// WorkBuddy 缺省落到 `workbuddy` 槽（读时惰性迁移，镜像 holder 输出 `workbuddy`）。
#[tokio::test]
async fn holder_roundtrips_and_legacy_records_default_to_workbuddy() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("holder");
    let account = shift_account("acc-holder", "rt-holder");
    sandbox.account(&account);
    let identity = store::account_key(&account).expect("账号键");
    store::update_owner_file(|accounts| {
        accounts.insert(
            identity.clone(),
            OwnerRecord::from_legacy_fields(
                OwnerState::OfficialClient,
                Some(OwnerHolder::CodeBuddyIde),
                1,
                "fp-holder",
                "",
                1,
                "test",
                "test",
            ),
        );
    })
    .expect("写 owner 文件");
    let owner_path = sandbox.store().join(store::CREDENTIAL_OWNER_FILE_NAME);
    let raw: Value =
        serde_json::from_str(&std::fs::read_to_string(&owner_path).expect("读 owner 文件"))
            .expect("解析 owner 文件");
    assert_eq!(
        raw["accounts"][&identity]["holder"],
        json!("codebuddy_ide"),
        "holder 必须以字面量落盘"
    );
    let store::OwnerFileState::Loaded(accounts) = store::read_owner_file() else {
        panic!("owner 文件应可读");
    };
    assert_eq!(
        accounts.get(&identity).unwrap().holder,
        Some(OwnerHolder::CodeBuddyIde),
        "读回必须保留 holder"
    );

    // 旧格式（无 holder 字段）→ 按 WorkBuddy 缺省落到 workbuddy 槽，不因缺字段 fail closed。
    let legacy = format!(
        r#"{{"schemaVersion":1,"accounts":{{"{identity}":{{"owner":"official_client","generation":1,"fingerprint":"fp","updatedAt":1,"updatedBy":"switch","reason":"switch","rtJtiPrefix":""}}}}}}"#
    );
    std::fs::write(&owner_path, legacy).expect("写旧格式 owner 文件");
    let store::OwnerFileState::Loaded(accounts) = store::read_owner_file() else {
        panic!("旧 owner 文件应可读");
    };
    let migrated = accounts.get(&identity).expect("旧记录应存在");
    assert_eq!(
        migrated.slots.workbuddy.state,
        SlotState::OfficialClient,
        "缺 holder 的 v1 记录应惰性迁到 workbuddy 槽"
    );
    assert_eq!(
        migrated.holder,
        Some(OwnerHolder::WorkBuddy),
        "镜像 holder 输出 workbuddy（缺省已物化）"
    );
}

fn gate(account: &Value, trigger: RefreshTrigger) -> RtGateDecision {
    gate_rt_request(account, trigger, None)
}

/// readonly：所有 trigger 都 Block(ReadOnlyDevice)，且事件里 allowed 行数 = 0。
#[tokio::test]
async fn readonly_blocks_every_trigger_with_zero_allowed_events() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("readonly");
    let account = shift_account("acc-readonly", "rt-readonly");
    sandbox.account(&account);
    seed(&account, OwnerState::Shift, 3, &fingerprint(&account));
    store::write_renewal_role(RenewalRole::ReadOnly).expect("写角色");
    for trigger in [
        RefreshTrigger::Keepalive,
        RefreshTrigger::Manual,
        RefreshTrigger::Verify,
        RefreshTrigger::Travel,
        RefreshTrigger::Credits,
        RefreshTrigger::Checkin,
        RefreshTrigger::Rotate,
    ] {
        assert_eq!(
            gate(&account, trigger),
            RtGateDecision::Block(RtBlock::ReadOnlyDevice),
            "readonly 必须阻断 {trigger:?}"
        );
    }
    let events = read_gate_events(&sandbox);
    assert!(!events.is_empty(), "每个入口都要有事件证据");
    assert!(
        events
            .iter()
            .all(|event| event["decision"] == json!("blocked")),
        "readonly 端不允许出现 allowed 行：{events:?}"
    );
    assert!(events
        .iter()
        .all(|event| event["role"] == json!("readonly")));
}

/// owner 文件缺失 = 迁移期：全部 unknown、0 RT。
#[tokio::test]
async fn missing_owner_file_blocks_as_migration() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("migration");
    let account = shift_account("acc-migrate", "rt-migrate");
    sandbox.account(&account);
    assert_eq!(
        gate(&account, RefreshTrigger::Keepalive),
        RtGateDecision::Block(RtBlock::MigrationRequired)
    );
    assert!(super::renewal_ownership_snapshot()["accounts"][0]["allowed"] == json!(false));
}

/// owner 各状态矩阵：unknown / official_client / handoff_pending / response_unknown / revoked。
#[tokio::test]
async fn owner_state_matrix_blocks() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("states");
    let cases = [
        (OwnerState::Unknown, RtBlock::OwnerUnknown),
        (OwnerState::OfficialClient, RtBlock::OfficialClientOwned),
        (OwnerState::HandoffPending, RtBlock::HandoffPending),
        (OwnerState::ResponseUnknown, RtBlock::ResponseUnknown),
        (OwnerState::Revoked, RtBlock::Revoked),
    ];
    for (index, (owner, expected)) in cases.into_iter().enumerate() {
        let account = shift_account(&format!("acc-state-{index}"), "rt-state");
        sandbox.account(&account);
        seed(&account, owner, 2, &fingerprint(&account));
        assert_eq!(
            gate(&account, RefreshTrigger::Manual),
            RtGateDecision::Block(expected),
            "owner={owner:?} 必须被阻断（Manual 也一样）"
        );
    }
}

/// shift + 指纹不一致 => GenerationMismatch；一致 => Allow(当前代次)。
#[tokio::test]
async fn shift_fingerprint_gate_and_allow_generation() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("fingerprint");
    let account = shift_account("acc-fp", "rt-current");
    sandbox.account(&account);
    seed(&account, OwnerState::Shift, 7, "0000000000000000");
    assert_eq!(
        gate(&account, RefreshTrigger::Credits),
        RtGateDecision::Block(RtBlock::GenerationMismatch)
    );
    seed(&account, OwnerState::Shift, 7, &fingerprint(&account));
    assert_eq!(
        gate(&account, RefreshTrigger::Credits),
        RtGateDecision::Allow { generation: 7 }
    );
}

/// 自己刚写的 inflight marker 必须被忽略（否则锁内复判永远 response_unknown）。
#[tokio::test]
async fn own_inflight_marker_is_ignored_but_fresh_other_marker_blocks_in_progress() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("inflight");
    let account = shift_account("acc-inflight", "rt-inflight");
    sandbox.account(&account);
    seed(&account, OwnerState::Shift, 1, &fingerprint(&account));
    let attempt_id =
        begin_inflight_attempt(&account, RefreshTrigger::Keepalive, 1).expect("写 marker");
    assert_eq!(
        gate(&account, RefreshTrigger::Keepalive),
        RtGateDecision::Block(RtBlock::RequestInProgress),
        "另一个刷新正在进行时阻断"
    );
    assert_eq!(
        gate_rt_request(&account, RefreshTrigger::Keepalive, Some(&attempt_id)),
        RtGateDecision::Allow { generation: 1 },
        "必须忽略自己的 attempt"
    );
    assert_eq!(
        check_rt_request_readonly(&account, Some(&attempt_id)),
        RtGateDecision::Allow { generation: 1 }
    );
    // 若把自己 attemptId 当成别人的（模拟串号）也必须 fail closed。
    assert_eq!(
        check_rt_request_readonly(&account, None),
        RtGateDecision::Block(RtBlock::RequestInProgress)
    );
    finish_inflight_attempt(&account, &attempt_id);
    assert_eq!(
        gate(&account, RefreshTrigger::Keepalive),
        RtGateDecision::Allow { generation: 1 },
        "正常收尾后 marker 必须清掉"
    );
}

/// 过期残留 marker（>5 分钟）且盘上凭据没前进 => response_unknown 并持久化。
#[tokio::test]
async fn stale_inflight_marker_blocks_response_unknown() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("stale");
    let account = shift_account("acc-stale", "rt-stale");
    sandbox.account(&account);
    seed(&account, OwnerState::Shift, 4, &fingerprint(&account));
    let _attempt = begin_inflight_attempt(&account, RefreshTrigger::Travel, 4).expect("写 marker");
    // 模拟一次进程重启后的内存态（pending 凭据/时间源清空，磁盘文件保留）。
    crate::modules::refresh::reset_process_state_for_test();
    // 把 marker 的 startedAt 拨老（直接改文件内容）。
    let path = store::marker_path_at(&store_dir(), "acc-stale");
    let text = std::fs::read_to_string(&path).expect("读 marker");
    let mut marker: Value = serde_json::from_str(&text).expect("解析");
    marker["startedAt"] = json!(1_600_000_000_000i64);
    std::fs::write(&path, marker.to_string()).expect("写回旧 marker");
    assert_eq!(
        gate(&account, RefreshTrigger::Travel),
        RtGateDecision::Block(RtBlock::ResponseUnknown)
    );
}

/// 刷新成功落盘后 owner 代次 +1、fingerprint=新 RT；revoked 粘性只有 OAuth 清除。
#[tokio::test]
async fn commit_advances_generation_and_revoked_is_sticky_until_oauth() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("commit");
    let mut account = shift_account("acc-commit", "rt-old");
    sandbox.account(&account);
    seed(&account, OwnerState::Shift, 1, &fingerprint(&account));
    account["refresh_token"] = json!("rt-new");
    account["access_token"] = json!("at-new");
    let generation = commit_refresh_success(&account, 1).expect("提交成功");
    assert_eq!(generation, 2);
    assert_eq!(
        gate(&account, RefreshTrigger::Keepalive),
        RtGateDecision::Allow { generation: 2 }
    );
    record_refresh_revoked(&account).expect("记吊销");
    assert_eq!(
        gate(&account, RefreshTrigger::Manual),
        RtGateDecision::Block(RtBlock::Revoked)
    );
    // 续期成功与导入都不得把 revoked 洗白。
    assert_eq!(commit_refresh_success(&account, 2).expect("不崩"), 2);
    note_import(&account);
    note_switch_outcome(&account, None, false, OwnerHolder::WorkBuddy).expect("不崩");
    assert_eq!(
        gate(&account, RefreshTrigger::Manual),
        RtGateDecision::Block(RtBlock::Revoked)
    );
    // OAuth 重登是唯一清除路径。
    account["refresh_token"] = json!("rt-oauth");
    note_oauth_relogin(&account).expect("OAuth 写回");
    assert_eq!(
        gate(&account, RefreshTrigger::Manual),
        RtGateDecision::Allow { generation: 1 }
    );
}

/// 导入 => unknown/gen 0（revoked 保持）；官方 live 导入 => official_client。
#[tokio::test]
async fn import_states() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("import");
    let account = shift_account("acc-import", "rt-import");
    sandbox.account(&account);
    seed(&account, OwnerState::Shift, 5, &fingerprint(&account));
    note_import(&account);
    assert_eq!(
        gate(&account, RefreshTrigger::Keepalive),
        RtGateDecision::Block(RtBlock::OwnerUnknown)
    );
    note_import_local(&account).expect("官方 live 导入");
    assert_eq!(
        gate(&account, RefreshTrigger::Keepalive),
        RtGateDecision::Block(RtBlock::OfficialClientOwned)
    );
}

/// 闸门事件固定 8 字段且不含 token / uid / 邮箱 / 路径。
#[tokio::test]
async fn gate_events_have_fixed_redacted_fields() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("events");
    let account = shift_account("acc-event", "rt-event");
    sandbox.account(&account);
    seed(&account, OwnerState::Shift, 1, &fingerprint(&account));
    let _ = gate(&account, RefreshTrigger::Keepalive);
    let events = read_gate_events(&sandbox);
    let event = events.last().expect("至少一条事件");
    let object = event.as_object().expect("对象");
    assert_eq!(object.len(), 8, "固定 8 字段：{event}");
    assert_eq!(event["decision"], json!("allowed"));
    assert_eq!(event["trigger"], json!("keepalive"));
    assert_eq!(event["account"], json!(1));
    for forbidden in ["uid", "email", "token", "path", "refreshToken"] {
        assert!(event.get(forbidden).is_none(), "{event}");
    }
}

/// 切号前置：shift 也要求指纹一致；official_client 只在“目标是当前 live 账号”时放行。
#[tokio::test]
async fn switch_precondition_requires_shift_fingerprint_and_live_noop() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("switch-precondition");
    let account = shift_account("acc-switch-pre", "rt-1");
    sandbox.account(&account);
    seed(&account, OwnerState::Shift, 1, &fingerprint(&account));

    assert!(
        switch_precondition(&account, false).is_ok(),
        "shift + 指纹一致应允许切号"
    );
    let mut tampered = account.clone();
    tampered["refresh_token"] = json!("rt-other");
    assert!(
        switch_precondition(&tampered, false).is_err(),
        "账号库被改成另一代（GenerationMismatch）时不得写进客户端"
    );

    seed(
        &account,
        OwnerState::OfficialClient,
        1,
        &fingerprint(&account),
    );
    assert!(
        switch_precondition(&account, false).is_err(),
        "official_client 非空操作切换必须拒绝（旧 RT 可能已被客户端轮换）"
    );
    assert!(
        switch_precondition(&account, true).is_ok(),
        "目标就是当前 live 账号时是空操作，允许"
    );

    let revoked = shift_account("acc-switch-revoked", "rt-r");
    sandbox.account(&revoked);
    seed(&revoked, OwnerState::Shift, 1, &fingerprint(&revoked));
    // 分槽后：revoked 属于该账号在 WorkBuddy 槽的凭据（shift 槽无 family）。
    store::update_owner_file(|accounts| {
        let record = accounts
            .get_mut(&store::account_key(&revoked).expect("键"))
            .expect("记录存在");
        record.slots.shift = SlotRecord::absent();
        record.slots.workbuddy.state = SlotState::Revoked;
        record.slots.workbuddy.fingerprint = fingerprint(&revoked);
    })
    .expect("设 workbuddy revoked");
    assert!(
        switch_precondition(&revoked, true).is_err(),
        "revoked 粘性：即使空操作也不得洗白"
    );
}

/// 分槽隔离（Phase 1）：切号结果 / 快照登记 / live 轮换 / 刷新 / 重登 / 采纳 / 导入
/// 都只动自己那个槽，另一客户端槽与 shift 槽互不影响。
#[tokio::test]
async fn holder_slots_are_isolated_across_switch_rotated_and_oauth() {
    let _env = lock_env().await;
    let _sandbox = Sandbox::new("holder-transitions");
    let target = shift_account("acc-h-target", "rt-h-target");
    let previous = shift_account("acc-h-previous", "rt-h-previous");
    crate::modules::account::save_accounts(&[target.clone(), previous.clone()]).expect("写账号库");
    let target_id = store::account_key(&target).unwrap();
    let previous_id = store::account_key(&previous).unwrap();
    let read = || -> std::collections::BTreeMap<String, OwnerRecord> {
        let store::OwnerFileState::Loaded(owner) = store::read_owner_file() else {
            panic!("owner 文件应可读");
        };
        owner
    };

    // IDE 切号（verified）：只写 codebuddy_ide 槽；workbuddy 槽与 shift 槽保持 absent。
    note_switch_outcome(&target, Some(&previous), true, OwnerHolder::CodeBuddyIde)
        .expect("记录 IDE 切号");
    let owner = read();
    for id in [&target_id, &previous_id] {
        assert_eq!(
            owner[id].slots.codebuddy_ide.state,
            SlotState::OfficialClient
        );
        assert!(
            owner[id].slots.workbuddy.is_absent(),
            "不得牵连 workbuddy 槽"
        );
        assert!(owner[id].slots.shift.is_absent(), "不得建立 shift 槽");
    }

    // 快照登记只翻同一客户端槽。
    note_handoff_snapshot(&previous, OwnerHolder::CodeBuddyIde).expect("记录快照");
    let owner = read();
    assert_eq!(
        owner[&previous_id].slots.codebuddy_ide.state,
        SlotState::OfficialClient
    );

    // 桌面端切号（未验证交接）：只写 workbuddy 槽；已经存在的 codebuddy_ide 槽原样保留。
    let ide_before = read()[&target_id].slots.codebuddy_ide.clone();
    note_switch_outcome(&target, Some(&previous), false, OwnerHolder::WorkBuddy)
        .expect("记录桌面切号");
    let owner = read();
    assert_eq!(
        owner[&target_id].slots.workbuddy.state,
        SlotState::OfficialClient
    );
    assert_eq!(
        owner[&target_id].slots.codebuddy_ide, ide_before,
        "IDE 槽不得被桌面端切号改写"
    );
    assert_eq!(
        owner[&previous_id].slots.workbuddy.state,
        SlotState::HandoffPending
    );
    assert_eq!(
        owner[&previous_id].slots.codebuddy_ide.state,
        SlotState::OfficialClient,
        "previous 的 IDE 槽同样不得被桌面端切号改写"
    );

    // live 轮换（IDE 侧）只更新 ide 槽：workbuddy 槽保留，不被「顶掉」。
    let wb_before = read()[&target_id].slots.workbuddy.clone();
    note_live_rotated(&target, OwnerHolder::CodeBuddyIde).expect("live_rotated(ide)");
    let owner = read();
    assert_eq!(
        owner[&target_id].slots.workbuddy, wb_before,
        "live_rotated 不得动 workbuddy 槽"
    );
    assert_eq!(
        owner[&target_id].slots.codebuddy_ide.state,
        SlotState::OfficialClient
    );

    // 刷新成功只写 shift 槽；两个客户端槽保持原样（双端授权可并存）。
    let wb_before = read()[&target_id].slots.workbuddy.clone();
    let ide_before = read()[&target_id].slots.codebuddy_ide.clone();
    commit_refresh_success(&target, 1).expect("刷新成功");
    let owner = read();
    assert_eq!(owner[&target_id].slots.shift.state, SlotState::Shift);
    assert_eq!(owner[&target_id].slots.workbuddy, wb_before);
    assert_eq!(owner[&target_id].slots.codebuddy_ide, ide_before);

    // OAuth 重登：只重置 shift 槽；客户端槽保留（snapshot 清理走 *_replacing 的指纹选择）。
    let wb_before = read()[&target_id].slots.workbuddy.clone();
    let ide_before = read()[&target_id].slots.codebuddy_ide.clone();
    note_oauth_relogin(&target).expect("OAuth 重登");
    let owner = read();
    assert_eq!(owner[&target_id].slots.shift.state, SlotState::Shift);
    assert_eq!(owner[&target_id].slots.shift.generation, 1);
    assert_eq!(
        owner[&target_id].slots.workbuddy, wb_before,
        "重登不得重置 workbuddy 槽"
    );
    assert_eq!(
        owner[&target_id].slots.codebuddy_ide, ide_before,
        "重登不得重置 ide 槽"
    );

    // 桌面端采纳 / 本地导入：只写 workbuddy 槽，不动 ide 槽。
    note_import_local(&target).expect("note_import_local");
    let owner = read();
    assert_eq!(
        owner[&target_id].slots.workbuddy.state,
        SlotState::OfficialClient
    );
    assert_eq!(
        owner[&target_id].slots.codebuddy_ide, ide_before,
        "本地导入不得动 ide 槽"
    );
    assert!(
        owner[&target_id].slots.shift.is_absent(),
        "本地导入清 shift 槽"
    );
}

/// OAuth 重登后旧代令牌已被服务端取代：该 uid 的 IDE 登录态快照必须一并清除，
/// 否则下次切回按快照写回的是死令牌（IDE 401）。
#[tokio::test]
async fn oauth_relogin_forgets_ide_handoff_snapshots() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("oauth-forget-ide");
    let account = shift_account("acc-oauth-ide", "rt-oauth-ide");
    let uid = account["uid"].as_str().expect("uid").to_string();
    let flavor = crate::modules::vscode_cn_inject::CodeBuddyIdeFlavor::Cn;
    let path = {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(format!("{}|{}", flavor.secret_key(), uid).as_bytes());
        let mut name = String::with_capacity(16);
        for byte in digest.iter().take(8) {
            name.push_str(&format!("{byte:02x}"));
        }
        sandbox
            .store()
            .join("credential-owner-handoffs")
            .join(format!("cnide-{name}.json"))
    };
    std::fs::create_dir_all(path.parent().expect("父目录")).expect("建快照目录");
    std::fs::write(&path, "{}").expect("写快照占位");
    note_oauth_relogin(&account).expect("OAuth 重登");
    assert!(
        !path.exists(),
        "OAuth 重登后必须清除该 uid 的 IDE 登录态快照"
    );
}

/// 读模型把「谁持有」与 IDE 侧实时状态合并：
/// - `holder` 原样下发（缺省为 null）；
/// - 有可用 IDE 登录态快照的账号 `handoffAvailable=true`；
/// - IDE 当前登录的账号 `live=true`；
/// - holder=codebuddy_ide 且无快照、非 live 时给出 IDE 专用恢复文案（不再提示安全交接）。
#[tokio::test]
async fn snapshot_exposes_holder_and_merges_ide_live_and_handoff() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("ide-snapshot");
    let account = shift_account("acc-ide", "rt-ide");
    let uid = account["uid"].as_str().expect("uid").to_string();
    crate::modules::account::save_accounts(std::slice::from_ref(&account)).expect("写账号库");
    let identity = store::account_key(&account).unwrap();
    let write_record = |holder: Option<OwnerHolder>| {
        store::update_owner_file(|accounts| {
            accounts.insert(
                identity.clone(),
                OwnerRecord::from_legacy_fields(
                    OwnerState::OfficialClient,
                    holder,
                    1,
                    "fp-ide",
                    "",
                    1,
                    "switch_handoff",
                    "handoff_snapshot",
                ),
            );
        })
        .expect("写 owner");
    };

    // 1) holder=codebuddy_ide、无快照、非 live → holder 下发 + IDE 专用恢复文案
    write_record(Some(OwnerHolder::CodeBuddyIde));
    let entry = renewal_ownership_snapshot_with_ide_uids(None, None)["accounts"][0].clone();
    assert_eq!(entry["holder"], json!("codebuddy_ide"));
    assert_eq!(entry["handoffAvailable"], json!(false));
    assert_eq!(entry["live"], json!(false));
    let recovery = entry["recovery"].as_str().unwrap_or("");
    assert!(
        recovery.contains("CodeBuddy IDE"),
        "无快照时恢复文案应指明 IDE 持有: {recovery}"
    );

    // 2) 放入一份可用 IDE 快照 → handoffAvailable=true
    let now = crate::modules::config::now_ms();
    let future = now + 30 * 24 * 3600 * 1000;
    let flavor = crate::modules::vscode_cn_inject::CodeBuddyIdeFlavor::Cn;
    let snap_path = {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(format!("{}|{}", flavor.secret_key(), uid).as_bytes());
        let mut name = String::with_capacity(16);
        for byte in digest.iter().take(8) {
            name.push_str(&format!("{byte:02x}"));
        }
        sandbox
            .store()
            .join("credential-owner-handoffs")
            .join(format!("cnide-{name}.json"))
    };
    std::fs::create_dir_all(snap_path.parent().expect("父目录")).expect("建快照目录");
    let secret = json!({
        "account": { "uid": uid },
        "auth": { "refreshToken": "rt-ide", "refreshExpiresAt": future },
    })
    .to_string();
    let payload = json!({
        "schemaVersion": 1,
        "flavor": "cn",
        "uid": uid,
        "capturedAt": now,
        "refreshExpiresAt": future,
        "secret": secret,
    });
    std::fs::write(&snap_path, payload.to_string()).expect("写 IDE 快照");
    let entry = renewal_ownership_snapshot_with_ide_uids(None, None)["accounts"][0].clone();
    assert_eq!(entry["holder"], json!("codebuddy_ide"));
    assert_eq!(
        entry["handoffAvailable"],
        json!(true),
        "可用 IDE 快照必须让 handoffAvailable=true（UI 显示可切回）"
    );

    // 3) IDE 当前登录的就是该账号 → live=true；别的 uid 不算（注入桩，不读本机真实 IDE 状态）
    let entry =
        renewal_ownership_snapshot_with_ide_uids(Some(uid.clone()), None)["accounts"][0].clone();
    assert_eq!(entry["live"], json!(true), "IDE 当前登录账号应计入 live");
    let entry = renewal_ownership_snapshot_with_ide_uids(Some("someone-else".to_string()), None)
        ["accounts"][0]
        .clone();
    assert_eq!(entry["live"], json!(false), "别的 uid 不得计入 live");

    // 4) 旧记录缺 holder → 按 WorkBuddy 缺省落到 workbuddy 槽，下发 workbuddy
    write_record(None);
    let entry = renewal_ownership_snapshot_with_ide_uids(None, None)["accounts"][0].clone();
    assert_eq!(
        entry["holder"],
        json!("workbuddy"),
        "缺 holder 按 WorkBuddy 缺省下发"
    );
}

/// snapshot 覆盖账号库全部账号（owner 表缺失的也出现为 unknown/allowed=false）。
#[tokio::test]
async fn ownership_snapshot_covers_all_accounts() {
    let _env = lock_env().await;
    let _sandbox = Sandbox::new("snapshot");
    let first = shift_account("acc-snap-1", "rt-1");
    let second = shift_account("acc-snap-2", "rt-2");
    crate::modules::account::save_accounts(&[first.clone(), second.clone()]).expect("写账号库");
    seed(&first, OwnerState::Shift, 1, &fingerprint(&first));
    let snapshot = renewal_ownership_snapshot();
    let entries = snapshot["accounts"].as_array().expect("数组");
    assert_eq!(entries.len(), 2);
    let unknown = entries
        .iter()
        .find(|entry| entry["accountId"] == json!("acc-snap-2"))
        .expect("第二个账号");
    assert_eq!(unknown["owner"], json!("unknown"));
    assert_eq!(unknown["allowed"], json!(false));
    assert!(unknown.get("uid").is_none(), "快照不得含 uid");
}

/// save_renewal_role 只接受白名单键 role。
#[tokio::test]
async fn save_role_rejects_invalid_values() {
    let _env = lock_env().await;
    let _sandbox = Sandbox::new("role");
    assert!(save_renewal_role(&json!({"role": "primary"})).is_ok());
    assert_eq!(load_renewal_role_with_defaults()["role"], json!("primary"));
    let error = save_renewal_role(&json!({"role": "owner"})).expect_err("非法角色");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
}

fn read_gate_events(sandbox: &Sandbox) -> Vec<Value> {
    let path = sandbox.store().join(REFRESH_GATE_EVENTS_FILE_NAME);
    match std::fs::read_to_string(&path) {
        Ok(text) => text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).expect("解析事件行"))
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// 切号把 live 交给 target 时，**被切走的**那条记录必须用自己的账号当种子。
///
/// 旧实现在 `or_insert_with` 里统一用 target 算指纹与 jti，于是 previous 的新记录带着
/// target 的 RT 指纹（实测现场：两个不同账号的 fingerprint / rtJtiPrefix 完全相同）。
/// 该账号此后一律判 `generation_mismatch`、永久无法续期，诊断包里的 jti 也指向别人。
#[tokio::test]
async fn switch_outcome_seeds_previous_record_with_its_own_fingerprint() {
    let _env = lock_env().await;
    let _sandbox = Sandbox::new("switch-seed");
    let target = shift_account("acc-target", "rt-target");
    let previous = shift_account("acc-previous", "rt-previous");
    crate::modules::account::save_accounts(&[target.clone(), previous.clone()]).expect("写账号库");

    note_switch_outcome(&target, Some(&previous), false, OwnerHolder::WorkBuddy)
        .expect("记录切号结果");

    let store::OwnerFileState::Loaded(owner) = store::read_owner_file() else {
        panic!("owner 文件必须可读");
    };
    let previous_id = store::account_key(&previous).expect("previous 键");
    let target_id = store::account_key(&target).expect("target 键");
    let previous_record = owner.get(&previous_id).expect("previous 必须有记录");
    let target_record = owner.get(&target_id).expect("target 必须有记录");

    assert_eq!(previous_record.owner, OwnerState::HandoffPending);
    assert_eq!(
        previous_record.fingerprint,
        fingerprint(&previous),
        "previous 记录必须带自己的 RT 指纹"
    );
    assert_ne!(
        previous_record.fingerprint,
        fingerprint(&target),
        "previous 记录不得带 target 的指纹（跨账号串号）"
    );
    assert_eq!(
        target_record.fingerprint,
        fingerprint(&target),
        "target 记录带自己的指纹"
    );
}

/// 已验证交接：把 adopt 到的那一代登记为 previous 记录指纹，切回时能收回并放行。
///
/// 这是「切走就切不回」的修复点：旧的 `note_switch_outcome` 对 previous 不更新指纹，
/// 记录里停在 adopt 之前的旧代；切回时 `claim_back_ownership` 永远判不一致，只能 OAuth。
#[tokio::test]
async fn verified_switch_records_handoff_generation_and_allows_switch_back() {
    let _env = lock_env().await;
    let _sandbox = Sandbox::new("switch-back");
    let target = shift_account("acc-back-target", "rt-target");
    let mut previous = shift_account("acc-back-previous", "rt-old");
    crate::modules::account::save_accounts(&[target.clone(), previous.clone()]).expect("写账号库");

    // 交接前 adopt 到了客户端的新一代：账号库换成 rt-adopted，owner 记录还停在旧代。
    let old_fingerprint = fingerprint(&previous);
    previous["refresh_token"] = json!("rt-adopted");
    crate::modules::account::upsert_account(&previous).expect("回填 adopt");
    seed(&previous, OwnerState::Shift, 2, &old_fingerprint);

    note_switch_outcome(&target, Some(&previous), true, OwnerHolder::WorkBuddy)
        .expect("记录切号结果");

    let store::OwnerFileState::Loaded(owner) = store::read_owner_file() else {
        panic!("owner 文件必须可读");
    };
    let key = store::account_key(&previous).expect("previous 键");
    let record = owner.get(&key).expect("previous 必须有记录");
    assert_eq!(record.owner, OwnerState::OfficialClient);
    assert_eq!(
        record.fingerprint,
        fingerprint(&previous),
        "必须登记「交接时那一代」，而不是 adopt 之前的旧指纹"
    );

    assert!(claim_back_for_switch(&previous), "指纹一致应收回所有权");
    assert!(
        switch_precondition(&previous, false).is_ok(),
        "收回后必须允许切回"
    );

    // 账号库被换成另一代（比如被别的程序改过）时不得收回。
    let mut tampered = previous.clone();
    tampered["refresh_token"] = json!("rt-other");
    assert!(
        !claim_back_for_switch(&tampered),
        "指纹不一致不得收回（会把未登记的代次写进客户端）"
    );
}

/// 未验证交接（信封 live / 读不出）即使指纹一致，也不在切号前置里收回。
#[tokio::test]
async fn handoff_pending_is_not_claimed_for_switch() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("handoff-no-claim");
    let account = shift_account("acc-hp", "rt-hp");
    sandbox.account(&account);
    seed(
        &account,
        OwnerState::HandoffPending,
        1,
        &fingerprint(&account),
    );

    assert!(
        !claim_back_for_switch(&account),
        "未验证交接拿不到客户端那一代，不得在切号时收回"
    );
    assert!(
        switch_precondition(&account, false).is_err(),
        "仍未验证交接时必须阻断，走安全交接 / OAuth"
    );
}

/// 有登录态快照时：`handoff_pending` 改判 `official_client`，前置闸放行；`revoked` 不受影响。
#[tokio::test]
async fn handoff_snapshot_allows_switch_back_without_clearing_revoked() {
    let _env = lock_env().await;
    let _sandbox = Sandbox::new("handoff-snapshot");
    let account = shift_account("acc-handoff", "rt-handoff");
    _sandbox.account(&account);
    seed(&account, OwnerState::HandoffPending, 1, "");

    assert!(
        switch_precondition_with_handoff(&account, false, true).is_ok(),
        "已有可用快照时，交接中的账号也允许按快照切回"
    );
    note_handoff_snapshot(&account, OwnerHolder::WorkBuddy).expect("记录快照");
    assert_eq!(
        owner_state_lookup(&account),
        OwnerLookup::State(OwnerState::OfficialClient)
    );
    assert!(
        switch_precondition_with_handoff(&account, false, true).is_ok(),
        "有可用快照时必须允许切回（走快照写回，不走 OAuth）"
    );
    assert!(
        switch_precondition_with_handoff(&account, false, false).is_err(),
        "没有快照时仍必须阻断，避免把库里的旧 RT 写回"
    );

    // 吊销粘性：有快照也不能把 revoked 洗成 official_client。
    let revoked = shift_account("acc-revoked", "rt-revoked");
    _sandbox.account(&revoked);
    seed(&revoked, OwnerState::Revoked, 1, "");
    let _ = note_handoff_snapshot(&revoked, OwnerHolder::WorkBuddy);
    assert_eq!(
        owner_state_lookup(&revoked),
        OwnerLookup::State(OwnerState::Revoked),
        "revoked 只能由 OAuth 清除"
    );
}

/// issue #113：`handoffClaimable` 与 `adopt_plaintext_live_credentials` 同真假。
///
/// 账号库始终是明文。变的是 live 认证文件：信封 / 同账号明文 / 别人 / 缺失 / 损坏。
/// 只读角色和 revoked 不改这个布尔——它们由 `claim_shift_handoff` 另拒，快照只回答
/// 「live 明文能不能 adopt」。
#[tokio::test]
async fn snapshot_handoff_claimable_matches_plaintext_adopt() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("handoff-claimable");
    let account = shift_account("acc-claim", "rt-store");
    sandbox.account(&account);
    seed(&account, OwnerState::Unknown, 0, "");

    let check = |live: bool, claimable: bool| {
        let snapshot = renewal_ownership_snapshot();
        let entry = snapshot["accounts"]
            .as_array()
            .expect("accounts")
            .iter()
            .find(|item| item["accountId"] == json!("acc-claim"))
            .expect("acc-claim");
        assert_eq!(entry["live"], json!(live));
        assert_eq!(entry["handoffClaimable"], json!(claimable));
        assert_eq!(
            crate::modules::refresh::adopt_plaintext_live_credentials(&account).is_some(),
            claimable,
            "快照必须与 adopt_plaintext_live_credentials 同真假"
        );
    };

    check(false, false);

    write_live_auth("not-json");
    check(false, false);

    write_live_auth(&live_auth_body(
        "uid-other",
        json!("at-other"),
        json!("rt-other"),
    ));
    check(false, false);

    write_live_auth(&live_auth_body(
        "uid-acc-claim",
        json!({ "$wbEncrypted": true, "envelope": "AA==" }),
        json!({ "$wbEncrypted": true, "envelope": "BB==" }),
    ));
    check(true, false);

    write_live_auth(&live_auth_body(
        "uid-acc-claim",
        json!("at-live"),
        json!({ "$wbEncrypted": true, "envelope": "rt-envelope" }),
    ));
    check(true, true);

    write_live_auth(&live_auth_body(
        "uid-acc-claim",
        json!("at-live"),
        json!("rt-live"),
    ));
    check(true, true);

    write_live_auth(
        &serde_json::to_string(&json!({
            "account": {"uid": "uid-acc-claim"},
            "auth": {}
        }))
        .expect("序列化缺 token 的 live 文件"),
    );
    check(true, false);

    // 只读角色、revoked 都不改这个布尔：快照只回答「live 明文能不能 adopt」。
    store::write_renewal_role(RenewalRole::ReadOnly).expect("写只读角色");
    write_live_auth(&live_auth_body(
        "uid-acc-claim",
        json!("at-live"),
        json!("rt-live"),
    ));
    {
        let snapshot = renewal_ownership_snapshot();
        let entry = snapshot["accounts"][0].clone();
        assert_eq!(snapshot["role"], json!("readonly"));
        assert_eq!(entry["allowed"], json!(false));
        assert_eq!(entry["handoffClaimable"], json!(true));
        assert!(crate::modules::refresh::adopt_plaintext_live_credentials(&account).is_some());
    }

    store::write_renewal_role(RenewalRole::Primary).expect("写回主机");
    seed(&account, OwnerState::Revoked, 1, "");
    {
        let entry = renewal_ownership_snapshot()["accounts"][0].clone();
        assert_eq!(entry["owner"], json!("revoked"));
        assert_eq!(entry["handoffClaimable"], json!(true));
    }
}

fn live_auth_path() -> std::path::PathBuf {
    crate::modules::variant::WbVariant::Cn.auth_file_path()
}

fn write_live_auth(body: &str) {
    let path = live_auth_path();
    std::fs::create_dir_all(path.parent().expect("认证文件有父目录")).expect("创建认证目录");
    std::fs::write(&path, body).expect("写 live 认证文件");
}

fn live_auth_body(uid: &str, access_token: Value, refresh_token: Value) -> String {
    serde_json::to_string(&json!({
        "account": {"uid": uid},
        "auth": {
            "accessToken": access_token,
            "refreshToken": refresh_token,
        }
    }))
    .expect("序列化 live 认证文件")
}

/// 带 `jti` 的假 refresh token（只用于验证 `rt_jti_prefix` 落盘，不含真实令牌）。
fn fake_rt_with_jti(jti: &str) -> String {
    use base64::Engine;
    let enc = |bytes: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    format!(
        "{}.{}.sig",
        enc(br#"{"alg":"HS256"}"#),
        enc(format!(r#"{{"jti":"{jti}"}}"#).as_bytes())
    )
}

#[tokio::test]
async fn switch_outcome_updates_rt_jti_prefix_for_target_and_previous() {
    let _env = lock_env().await;
    let _sandbox = Sandbox::new("switch-jti");
    let target = shift_account("acc-jti-target", &fake_rt_with_jti("target-jti-12345678"));
    let previous = shift_account("acc-jti-previous", &fake_rt_with_jti("prev-jti-abcdefgh"));
    crate::modules::account::save_accounts(&[target.clone(), previous.clone()]).expect("写账号库");
    // 两条记录先带上旧代次的 jti 前缀（模拟此前刷新过），切号后必须随当前 RT 更新。
    for acc in [&target, &previous] {
        seed(acc, OwnerState::Shift, 1, &fingerprint(acc));
        let identity = store::account_key(acc).expect("键");
        store::update_owner_file(|accounts| {
            accounts.get_mut(&identity).expect("记录存在").rt_jti_prefix = "oldprefix".to_string();
        })
        .expect("写旧前缀");
    }

    note_switch_outcome(&target, Some(&previous), true, OwnerHolder::CodeBuddyIde)
        .expect("记录切号结果");

    let store::OwnerFileState::Loaded(owner) = store::read_owner_file() else {
        panic!("owner 文件必须可读");
    };
    let target_record = owner
        .get(&store::account_key(&target).expect("target 键"))
        .expect("target 记录");
    let previous_record = owner
        .get(&store::account_key(&previous).expect("previous 键"))
        .expect("previous 记录");
    assert_eq!(
        target_record.rt_jti_prefix, "target-j",
        "target 记录的 rt_jti_prefix 必须是当前 RT 的 jti 前 8 位"
    );
    assert_eq!(
        previous_record.rt_jti_prefix, "prev-jti",
        "previous 记录的 rt_jti_prefix 必须是自己当前 RT 的前缀（不串号）"
    );
}

#[tokio::test]
async fn note_handoff_snapshot_updates_rt_jti_prefix() {
    let _env = lock_env().await;
    let _sandbox = Sandbox::new("handoff-jti");
    let account = shift_account("acc-jti-snap", &fake_rt_with_jti("snap-jti-87654321"));
    crate::modules::account::save_accounts(std::slice::from_ref(&account)).expect("写账号库");
    // 预置 handoff_pending（seed 不带 jti 前缀；分槽后落在传快照的同一客户端槽），
    // 模拟「先切走、后采集到快照」的时序。
    seed_with_holder(
        &account,
        OwnerState::HandoffPending,
        1,
        &fingerprint(&account),
        Some(OwnerHolder::CodeBuddyIde),
    );

    note_handoff_snapshot(&account, OwnerHolder::CodeBuddyIde).expect("记录快照");

    let store::OwnerFileState::Loaded(owner) = store::read_owner_file() else {
        panic!("owner 文件必须可读");
    };
    let record = owner
        .get(&store::account_key(&account).expect("账号键"))
        .expect("记录存在");
    assert_eq!(record.owner, OwnerState::OfficialClient);
    assert_eq!(record.rt_jti_prefix, "snap-jti");
}

#[tokio::test]
async fn switch_outcome_keeps_existing_rt_jti_prefix_when_token_has_no_jti() {
    let _env = lock_env().await;
    let _sandbox = Sandbox::new("switch-jti-keep");
    let target = shift_account("acc-jti-keep", "opaque-rt-without-jti");
    crate::modules::account::save_accounts(std::slice::from_ref(&target)).expect("写账号库");
    let identity = store::account_key(&target).expect("键");
    // 先确保有记录
    seed(&target, OwnerState::Shift, 1, &fingerprint(&target));
    store::update_owner_file(|accounts| {
        let record = accounts.get_mut(&identity).expect("记录存在");
        record.slots.shift.rt_jti_prefix = "oldprefix".to_string();
    })
    .expect("写 owner");

    note_switch_outcome(&target, None, false, OwnerHolder::CodeBuddyIde).expect("记录切号结果");

    let store::OwnerFileState::Loaded(owner) = store::read_owner_file() else {
        panic!("owner 文件必须可读");
    };
    let record = owner.get(&identity).expect("记录存在");
    assert_eq!(
        record.rt_jti_prefix, "oldprefix",
        "不透明 RT（无 jti）不得把已登记的前缀清空"
    );
}

/// 带 holder 的 seed：旧 `seed` 把 holder 置空（按 WorkBuddy 缺省），holder 相关用例用这个。
fn seed_with_holder(
    account: &Value,
    owner: OwnerState,
    generation: u64,
    fingerprint: &str,
    holder: Option<OwnerHolder>,
) {
    let identity = store::account_key(account).expect("账号键");
    store::update_owner_file(|accounts| {
        accounts.insert(
            identity,
            OwnerRecord::from_legacy_fields(
                owner,
                holder,
                generation,
                fingerprint,
                "",
                1,
                "test",
                "test",
            ),
        );
    })
    .expect("写 owner 文件");
}

/// Phase 0 holder 守卫：`holder=codebuddy_ide` 的账号即便账号库 RT 指纹与记录一致，也不得
/// 被切号前置收回成 shift（否则接下来明文写给 WorkBuddy = 同一 family 两端先后使用 → 12153）。
#[tokio::test]
async fn claim_back_refuses_codebuddy_ide_holder_even_when_fingerprint_matches() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("claim-back-ide-holder");
    let account = shift_account("acc-ide-claim", "rt-ide-claim");
    sandbox.account(&account);
    seed_with_holder(
        &account,
        OwnerState::OfficialClient,
        1,
        &fingerprint(&account),
        Some(OwnerHolder::CodeBuddyIde),
    );

    assert!(
        !claim_back_for_switch(&account),
        "桌面端切号前置不得收回 IDE 持有的凭据"
    );
    assert_eq!(
        owner_state_lookup(&account),
        OwnerLookup::State(OwnerState::OfficialClient),
        "记录保持 official_client（不得被洗成 shift）"
    );

    // 桌面端前置闸给专属文案：提示在 WorkBuddy 中登录该账号一次，不再误导到「安全交接」。
    let gate_error = switch_precondition_with_handoff(&account, false, false)
        .expect_err("IDE 持有且 WorkBuddy 无快照 → 应被拦");
    assert!(
        gate_error.contains("CodeBuddy IDE") && gate_error.contains("WorkBuddy"),
        "{gate_error}"
    );
    assert!(
        !gate_error.contains("安全交接"),
        "不能把 holder=codebuddy_ide 的账号导向安全交接（对 IDE 必然失败）: {gate_error}"
    );

    // 只读预检与执行闸门同一结论、同一文案。
    let precheck = desktop_switch_precheck(&account, false, false).expect_err("预检应被拦");
    assert_eq!(precheck, gate_error);

    // 直接调用 claim_back_ownership（IDE 切号后自愈 / 保活对账路径）仍允许：IDE 已释放
    // 该账号时可以把 family 收回 Shift；限制只在「桌面端切号前置」这条会写给 WorkBuddy 的入口。
    claim_back_ownership(&account).expect("自愈/对账路径的直接收回仍应允许");
    assert_eq!(
        owner_state_lookup(&account),
        OwnerLookup::State(OwnerState::Shift)
    );
}

/// 只读预检与切号执行的前置闸同序：workbuddy 槽可收回时放行、指纹不一致时拦截、Shift 需
/// 指纹匹配。
#[tokio::test]
async fn workbuddy_precheck_matches_claim_back_and_shift_paths() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("workbuddy-precheck");
    let account = shift_account("acc-wb-pre", "rt-wb-pre");
    sandbox.account(&account);

    // official_client + holder=WorkBuddy + 指纹一致 → 切号会先 claim_back 成功，预检放行。
    seed_with_holder(
        &account,
        OwnerState::OfficialClient,
        1,
        &fingerprint(&account),
        Some(OwnerHolder::WorkBuddy),
    );
    assert!(
        desktop_switch_precheck(&account, false, false).is_ok(),
        "指纹一致且可收回的 workbuddy 槽应与 execute.rs 同序放行"
    );
    assert!(
        desktop_switch_precheck(&account, true, false).is_ok(),
        "live → Noop"
    );
    assert!(
        desktop_switch_precheck(&account, false, true).is_ok(),
        "有桌面端快照 → Snapshot"
    );

    // 指纹不一致（无法证明是最后登记的那一代）→ 拦截 + 通用交接文案。
    let mut tampered = account.clone();
    tampered["refresh_token"] = json!("rt-other");
    let blocked = desktop_switch_precheck(&tampered, false, false).expect_err("指纹不一致不能放行");
    assert!(blocked.contains("安全交接"), "{blocked}");

    // Shift 槽：指纹一致放行、不一致 → GenerationMismatch。
    seed(&account, OwnerState::Shift, 1, &fingerprint(&account));
    assert!(desktop_switch_precheck(&account, false, false).is_ok());
    assert!(
        desktop_switch_precheck(&tampered, false, false).is_err(),
        "Shift 槽指纹不一致必须拦截"
    );
}

/// 所有权快照下发逐客户端 `switch` 预检：WorkBuddy 与 CodeBuddy IDE 各自独立判定，文案按
/// 持有者区分（IDE 持有 → WorkBuddy 提示在 WorkBuddy 登录；WorkBuddy 持有 → IDE 提示在 IDE 登录）。
#[tokio::test]
async fn snapshot_switch_checks_are_per_client() {
    let _env = lock_env().await;
    let _sandbox = Sandbox::new("snapshot-switch-checks");
    let account = shift_account("acc-switch-check", "rt-switch-check");
    let uid = account["uid"].as_str().expect("uid").to_string();
    crate::modules::account::save_accounts(std::slice::from_ref(&account)).expect("写账号库");

    // 1) holder=codebuddy_ide、非 live、无快照 → WorkBuddy 拦住且文案指向「在 WorkBuddy 中登录」
    seed_with_holder(
        &account,
        OwnerState::OfficialClient,
        1,
        &fingerprint(&account),
        Some(OwnerHolder::CodeBuddyIde),
    );
    let entry = renewal_ownership_snapshot_with_ide_uids(None, None)["accounts"][0].clone();
    assert_eq!(entry["switch"]["workbuddy"]["allowed"], json!(false));
    let message = entry["switch"]["workbuddy"]["message"]
        .as_str()
        .unwrap_or("");
    assert!(
        message.contains("WorkBuddy") && message.contains("CodeBuddy IDE"),
        "workbuddy 预检文案: {message}"
    );
    assert_eq!(entry["switch"]["codebuddy_ide"]["allowed"], json!(false));
    let ide_message = entry["switch"]["codebuddy_ide"]["message"]
        .as_str()
        .unwrap_or("");
    assert!(
        ide_message.contains("CodeBuddy"),
        "ide 预检文案: {ide_message}"
    );

    // 2) IDE 当前 live 该账号 → codebuddy_ide 可切（Noop），WorkBuddy 仍被拦
    let entry =
        renewal_ownership_snapshot_with_ide_uids(Some(uid.clone()), None)["accounts"][0].clone();
    assert_eq!(entry["switch"]["codebuddy_ide"]["allowed"], json!(true));
    assert!(entry["switch"]["codebuddy_ide"]["message"].is_null());
    assert_eq!(entry["switch"]["workbuddy"]["allowed"], json!(false));

    // 3) Shift 槽且指纹一致 → 两端预检均放行（切号走明文并转移所有权）
    seed(&account, OwnerState::Shift, 1, &fingerprint(&account));
    let entry = renewal_ownership_snapshot_with_ide_uids(None, None)["accounts"][0].clone();
    assert_eq!(entry["switch"]["workbuddy"]["allowed"], json!(true));
    assert_eq!(entry["switch"]["codebuddy_ide"]["allowed"], json!(true));

    // 4) holder=workbuddy 且指纹一致 → WorkBuddy 可收回放行；IDE 被拦并提示在 IDE 中登录
    seed_with_holder(
        &account,
        OwnerState::OfficialClient,
        1,
        &fingerprint(&account),
        Some(OwnerHolder::WorkBuddy),
    );
    let entry = renewal_ownership_snapshot_with_ide_uids(None, None)["accounts"][0].clone();
    assert_eq!(entry["switch"]["workbuddy"]["allowed"], json!(true));
    assert_eq!(entry["switch"]["codebuddy_ide"]["allowed"], json!(false));
    let ide_message = entry["switch"]["codebuddy_ide"]["message"]
        .as_str()
        .unwrap_or("");
    assert!(
        ide_message.contains("CodeBuddy IDE") && ide_message.contains("WorkBuddy"),
        "ide 预检文案应按 WorkBuddy 持有者给出: {ide_message}"
    );
}

// ---------------------------------------------------------------------------
// Phase 1 分槽模型：迁移 / 备份 / 选择性快照清理 / 槽隔离
// ---------------------------------------------------------------------------

/// 测试用：桌面端快照文件路径（`sha256(uid)` 前 16 字节 hex）。
fn desktop_snapshot_path(store_root: &std::path::Path, uid: &str) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(uid.as_bytes());
    let mut name = String::with_capacity(32);
    for byte in digest.iter().take(16) {
        name.push_str(&format!("{byte:02x}"));
    }
    store_root
        .join("credential-owner-handoffs")
        .join(format!("{name}.json"))
}

/// 测试用：IDE 快照文件路径（`cnide-<sha256(flavor|uid) 前 8 字节 hex>.json`）。
fn ide_snapshot_path(
    store_root: &std::path::Path,
    flavor: crate::modules::vscode_cn_inject::CodeBuddyIdeFlavor,
    uid: &str,
) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{}|{}", flavor.secret_key(), uid).as_bytes());
    let mut name = String::with_capacity(16);
    for byte in digest.iter().take(8) {
        name.push_str(&format!("{byte:02x}"));
    }
    store_root
        .join("credential-owner-handoffs")
        .join(format!("cnide-{name}.json"))
}

fn write_dummy_snapshot(path: &std::path::Path) {
    std::fs::create_dir_all(path.parent().expect("父目录")).expect("建快照目录");
    std::fs::write(path, "{}").expect("写快照占位");
}

/// v1 owner 文件读时惰性迁移到三槽（不写盘）；首次写 v2 前备份 `.bak-v1`，并写出
/// `slots` + v1 兼容镜像字段。
#[tokio::test]
async fn v1_owner_file_migrates_lazily_and_serializes_v2_with_backup() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("v1-migrate");
    let root = sandbox.store();
    std::fs::create_dir_all(&root).expect("建 store");
    let raw = json!({
        "schemaVersion": 1,
        "accounts": {
            "a-shift": {"owner":"shift","generation":2,"fingerprint":"fp-shift","updatedAt":10,"updatedBy":"refresh","reason":"refresh_ok","rtJtiPrefix":"jshift"},
            "a-ide": {"owner":"official_client","holder":"codebuddy_ide","generation":1,"fingerprint":"fp-ide","updatedAt":11,"updatedBy":"switch","reason":"switch","rtJtiPrefix":""},
            "a-wb": {"owner":"official_client","generation":1,"fingerprint":"fp-wb","updatedAt":12,"updatedBy":"switch","reason":"switch","rtJtiPrefix":""},
            "a-rev": {"owner":"revoked","generation":1,"fingerprint":"fp-rev","updatedAt":13,"updatedBy":"refresh","reason":"revoked","rtJtiPrefix":""},
            "a-hp": {"owner":"handoff_pending","holder":"codebuddy_ide","generation":2,"fingerprint":"fp-hp","updatedAt":14,"updatedBy":"switch","reason":"switch","rtJtiPrefix":""},
        }
    });
    let owner_path = root.join(store::CREDENTIAL_OWNER_FILE_NAME);
    let raw_text = serde_json::to_string_pretty(&raw).unwrap();
    std::fs::write(&owner_path, &raw_text).expect("写 v1 owner 文件");

    // 读时惰性迁移（不写盘）。
    let store::OwnerFileState::Loaded(accounts) = store::read_owner_file() else {
        panic!("v1 owner 文件应可读");
    };
    assert_eq!(accounts["a-shift"].slots.shift.state, SlotState::Shift);
    assert_eq!(accounts["a-shift"].slots.shift.generation, 2);
    assert_eq!(accounts["a-shift"].slots.shift.rt_jti_prefix, "jshift");
    assert!(accounts["a-shift"].slots.workbuddy.is_absent());
    assert_eq!(accounts["a-shift"].owner, OwnerState::Shift);
    assert_eq!(
        accounts["a-ide"].slots.codebuddy_ide.state,
        SlotState::OfficialClient
    );
    assert_eq!(accounts["a-ide"].slots.codebuddy_ide.fingerprint, "fp-ide");
    assert_eq!(accounts["a-ide"].holder, Some(OwnerHolder::CodeBuddyIde));
    assert_eq!(accounts["a-ide"].owner, OwnerState::OfficialClient);
    assert_eq!(
        accounts["a-wb"].slots.workbuddy.state,
        SlotState::OfficialClient
    );
    assert_eq!(accounts["a-wb"].holder, Some(OwnerHolder::WorkBuddy));
    assert_eq!(accounts["a-rev"].slots.shift.state, SlotState::Revoked);
    assert_eq!(accounts["a-rev"].owner, OwnerState::Revoked);
    assert_eq!(
        accounts["a-hp"].slots.codebuddy_ide.state,
        SlotState::HandoffPending
    );
    assert_eq!(accounts["a-hp"].generation, 2);
    assert_eq!(
        std::fs::read_to_string(&owner_path).expect("读回原文"),
        raw_text,
        "读不得改写 v1 文件（惰性迁移）"
    );

    // 首次写盘：备份原 v1 文件 + 写 v2（slots + 兼容镜像）。
    store::update_owner_file(|_accounts| {}).expect("写 v2");
    let backup_path = root.join(format!("{}.bak-v1", store::CREDENTIAL_OWNER_FILE_NAME));
    assert_eq!(
        std::fs::read_to_string(&backup_path).expect("v1 备份应存在"),
        raw_text,
        "首次写 v2 前必须保留 v1 原文备份"
    );
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(&owner_path).expect("读 v2"))
            .expect("解析 v2");
    assert_eq!(written["schemaVersion"], json!(2));
    assert_eq!(
        written["accounts"]["a-ide"]["slots"]["codebuddy_ide"]["state"],
        json!("official_client")
    );
    assert_eq!(
        written["accounts"]["a-ide"]["holder"],
        json!("codebuddy_ide")
    );
    assert_eq!(
        written["accounts"]["a-ide"]["owner"],
        json!("official_client")
    );
    assert_eq!(
        written["accounts"]["a-shift"]["slots"]["shift"]["fingerprint"],
        json!("fp-shift")
    );
    assert_eq!(written["accounts"]["a-shift"]["owner"], json!("shift"));
    assert!(written["accounts"]["a-shift"].get("holder").is_none());
    assert_eq!(written["accounts"]["a-wb"]["holder"], json!("workbuddy"));
    assert_eq!(written["accounts"]["a-rev"]["owner"], json!("revoked"));

    // 第二次写不覆盖已有备份。
    std::fs::write(&backup_path, "keep-me").expect("改备份内容");
    store::update_owner_file(|_accounts| {}).expect("再写 v2");
    assert_eq!(
        std::fs::read_to_string(&backup_path).expect("读备份"),
        "keep-me",
        "v1 备份只写一次"
    );
}

/// 重登（带旧指纹）：只清「槽指纹 == 旧指纹」那一个客户端的快照；另一客户端独立 family
/// 的快照保留（修「重登一端清掉另一端快照」）。
#[tokio::test]
async fn oauth_relogin_replacing_clears_only_same_family_snapshot() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("relogin-replacing");
    let account = shift_account("acc-repl", "rt-repl");
    let uid = account["uid"].as_str().expect("uid").to_string();
    let flavor = crate::modules::vscode_cn_inject::CodeBuddyIdeFlavor::Cn;
    let desktop_path = desktop_snapshot_path(&sandbox.store(), &uid);
    let ide_path = ide_snapshot_path(&sandbox.store(), flavor, &uid);
    let old_fp = fingerprint(&account);

    // A) 旧指纹属于 codebuddy_ide 槽：只删 IDE 快照，桌面端快照保留；槽状态均原样。
    seed_with_holder(
        &account,
        OwnerState::OfficialClient,
        1,
        &old_fp,
        Some(OwnerHolder::CodeBuddyIde),
    );
    store::update_owner_file(|accounts| {
        let record = accounts
            .get_mut(&store::account_key(&account).expect("键"))
            .expect("记录");
        record.slots.workbuddy.state = SlotState::OfficialClient;
        record.slots.workbuddy.fingerprint = "other-family".to_string();
    })
    .expect("设 workbuddy 槽");
    write_dummy_snapshot(&desktop_path);
    write_dummy_snapshot(&ide_path);
    note_oauth_relogin_replacing(&account, Some(&old_fp)).expect("重登（旧指纹=ide）");
    assert!(!ide_path.exists(), "同指纹的 IDE 快照必须被清掉");
    assert!(
        desktop_path.exists(),
        "另一客户端（不同指纹）的快照必须保留"
    );
    let store::OwnerFileState::Loaded(owner) = store::read_owner_file() else {
        panic!("可读");
    };
    let record = &owner[&store::account_key(&account).expect("键")];
    assert_eq!(record.slots.shift.state, SlotState::Shift);
    assert_eq!(record.slots.shift.generation, 1);
    assert_eq!(record.slots.shift.fingerprint, old_fp);
    assert_eq!(record.slots.workbuddy.state, SlotState::OfficialClient);
    assert_eq!(record.slots.codebuddy_ide.state, SlotState::OfficialClient);
    assert_eq!(record.slots.codebuddy_ide.fingerprint, old_fp);

    // B) 旧指纹属于 workbuddy 槽：只删桌面端快照，IDE 快照保留。
    seed_with_holder(
        &account,
        OwnerState::OfficialClient,
        1,
        &old_fp,
        Some(OwnerHolder::WorkBuddy),
    );
    store::update_owner_file(|accounts| {
        let record = accounts
            .get_mut(&store::account_key(&account).expect("键"))
            .expect("记录");
        record.slots.codebuddy_ide.state = SlotState::OfficialClient;
        record.slots.codebuddy_ide.fingerprint = "other-family".to_string();
    })
    .expect("设 ide 槽");
    write_dummy_snapshot(&desktop_path);
    write_dummy_snapshot(&ide_path);
    note_oauth_relogin_replacing(&account, Some(&old_fp)).expect("重登（旧指纹=workbuddy）");
    assert!(!desktop_path.exists(), "同指纹的桌面端快照必须被清掉");
    assert!(
        ide_path.exists(),
        "另一客户端（不同指纹）的 IDE 快照必须保留"
    );

    // C) 旧指纹与两槽都不同（或为空）→ 两边快照都保留。
    seed_with_holder(
        &account,
        OwnerState::OfficialClient,
        1,
        "unrelated-fp",
        Some(OwnerHolder::WorkBuddy),
    );
    write_dummy_snapshot(&desktop_path);
    write_dummy_snapshot(&ide_path);
    note_oauth_relogin_replacing(&account, Some("")).expect("重登（空旧指纹）");
    assert!(desktop_path.exists(), "空旧指纹不得删任何快照");
    assert!(ide_path.exists(), "空旧指纹不得删任何快照");
}

/// 重登后同步 IDE：shift 槽清空、ide 槽记新代；只清 IDE 快照，桌面端快照保留。
#[tokio::test]
async fn ide_relogin_synced_keeps_desktop_snapshot_and_clears_ide_snapshot() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("ide-relogin-keep-desktop");
    let account = shift_account("acc-sync", "rt-sync");
    let uid = account["uid"].as_str().expect("uid").to_string();
    let flavor = crate::modules::vscode_cn_inject::CodeBuddyIdeFlavor::Cn;
    let desktop_path = desktop_snapshot_path(&sandbox.store(), &uid);
    let ide_path = ide_snapshot_path(&sandbox.store(), flavor, &uid);
    write_dummy_snapshot(&desktop_path);
    write_dummy_snapshot(&ide_path);

    note_oauth_relogin_replacing(&account, Some("")).expect("重登（不清快照）");
    note_ide_relogin_synced(&account).expect("同步 IDE");

    assert!(!ide_path.exists(), "新代写入 IDE 后旧 IDE 快照应被取代");
    assert!(desktop_path.exists(), "桌面端快照不得被 IDE 同步删除");
    let store::OwnerFileState::Loaded(owner) = store::read_owner_file() else {
        panic!("可读");
    };
    let record = &owner[&store::account_key(&account).expect("键")];
    assert!(
        record.slots.shift.is_absent(),
        "新 family 交给 IDE 后 shift 槽必须清空（否则两边刷同一 family）"
    );
    assert_eq!(record.slots.codebuddy_ide.state, SlotState::OfficialClient);
    assert_eq!(
        record.slots.codebuddy_ide.fingerprint,
        fingerprint(&account)
    );
    assert_eq!(record.slots.codebuddy_ide.generation, 1);
}

/// 明文写回成功后的 family 转移：清 shift 槽、在目标客户端槽登记实际代次；另一客户端槽不动。
#[tokio::test]
async fn shift_family_transfer_clears_shift_slot_and_records_client_generation() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("shift-transfer");
    let account = shift_account("acc-xfer", "rt-xfer");
    sandbox.account(&account);
    seed(&account, OwnerState::Shift, 3, &fingerprint(&account));
    store::update_owner_file(|accounts| {
        let record = accounts
            .get_mut(&store::account_key(&account).expect("键"))
            .expect("记录");
        record.slots.codebuddy_ide.state = SlotState::OfficialClient;
        record.slots.codebuddy_ide.generation = 2;
        record.slots.codebuddy_ide.fingerprint = "ide-own-family".to_string();
    })
    .expect("设 ide 槽");

    note_shift_family_transferred(&account, OwnerHolder::WorkBuddy).expect("转移给 WorkBuddy");

    let store::OwnerFileState::Loaded(owner) = store::read_owner_file() else {
        panic!("可读");
    };
    let record = &owner[&store::account_key(&account).expect("键")];
    assert!(record.slots.shift.is_absent(), "shift 槽必须清空");
    assert_eq!(record.slots.workbuddy.state, SlotState::OfficialClient);
    assert_eq!(record.slots.workbuddy.fingerprint, fingerprint(&account));
    assert_eq!(
        record.slots.workbuddy.generation, 3,
        "目标槽沿用 shift 槽代次（至少为转移时的代次）"
    );
    assert_eq!(
        record.slots.codebuddy_ide.state,
        SlotState::OfficialClient,
        "另一客户端槽保持原样"
    );
    assert_eq!(record.slots.codebuddy_ide.fingerprint, "ide-own-family");
}

/// `note_live_rotated`：明文确认不同 family 时保留 shift 槽（双端独立授权并存）；
/// 信封读不到指纹（live_fp 空）时保守把 shift family 转给观察到的客户端槽。
#[tokio::test]
async fn note_live_rotated_keeps_independent_shift_and_transfers_envelope_conservatively() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("live-rotated-slots");
    let plain = shift_account("acc-rot-plain", "rt-live-new");
    sandbox.account(&plain);
    seed(&plain, OwnerState::Shift, 2, "shift-family-fp");
    note_live_rotated(&plain, OwnerHolder::WorkBuddy).expect("live_rotated(plain)");
    let store::OwnerFileState::Loaded(owner) = store::read_owner_file() else {
        panic!("可读");
    };
    let record = &owner[&store::account_key(&plain).expect("键")];
    assert_eq!(
        record.slots.shift.state,
        SlotState::Shift,
        "live 明文指纹与 shift 指纹不同 → 独立 family，shift 槽必须保留"
    );
    assert_eq!(record.slots.workbuddy.state, SlotState::OfficialClient);
    assert_eq!(record.slots.workbuddy.fingerprint, fingerprint(&plain));

    // 信封（无明文 RT → fingerprint 为空）：无法证明独立，保守转移给 WorkBuddy 槽。
    let envelope = json!({
        "id": "acc-rot-env",
        "uid": "uid-env",
        "variant": "cn",
        "access_token": "at-env",
        "refresh_token": {"$wbEncrypted": {"keyId": "k1"}},
    });
    sandbox.account(&envelope);
    seed(&envelope, OwnerState::Shift, 4, "shift-fp-for-env");
    note_live_rotated(&envelope, OwnerHolder::WorkBuddy).expect("live_rotated(envelope)");
    let store::OwnerFileState::Loaded(owner) = store::read_owner_file() else {
        panic!("可读");
    };
    let record = &owner[&store::account_key(&envelope).expect("键")];
    assert!(
        record.slots.shift.is_absent(),
        "信封无法证明独立 → shift 槽清空"
    );
    assert_eq!(record.slots.workbuddy.state, SlotState::OfficialClient);
    assert_eq!(record.slots.workbuddy.fingerprint, "shift-fp-for-env");

    // 信封但 workbuddy 槽已登记「与 shift 不同」的指纹（独立 family 证据）→ 保留 shift 槽。
    let env2 = json!({
        "id": "acc-rot-env2",
        "uid": "uid-env2",
        "variant": "cn",
        "access_token": "at-env2",
        "refresh_token": {"$wbEncrypted": {"keyId": "k2"}},
    });
    sandbox.account(&env2);
    seed(&env2, OwnerState::Shift, 4, "shift-family-fp2");
    store::update_owner_file(|accounts| {
        let record = accounts
            .get_mut(&store::account_key(&env2).expect("键"))
            .expect("记录");
        record.slots.workbuddy.state = SlotState::OfficialClient;
        record.slots.workbuddy.fingerprint = "workbuddy-own-family".to_string();
    })
    .expect("设 workbuddy 槽");
    note_live_rotated(&env2, OwnerHolder::WorkBuddy).expect("live_rotated(envelope 独立)");
    let store::OwnerFileState::Loaded(owner) = store::read_owner_file() else {
        panic!("可读");
    };
    let record = &owner[&store::account_key(&env2).expect("键")];
    assert_eq!(
        record.slots.shift.state,
        SlotState::Shift,
        "已有独立 family 证据（不同指纹）时信封更新不得抢走 shift family"
    );
    assert_eq!(record.slots.workbuddy.fingerprint, "workbuddy-own-family");
}

/// 收回：`claim_back_ownership` 依次尝试两客户端槽；`claim_back_for_switch`（桌面端切号）
/// 只碰 WorkBuddy 自己的槽（IDE 槽的凭据不经桌面端路径收回）。
#[tokio::test]
async fn claim_back_scopes_to_matching_client_slot() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("claim-back-slots");
    let account = shift_account("acc-claim-slots", "rt-claim");
    sandbox.account(&account);
    let fp = fingerprint(&account);
    let set_both = |wb_fp: &str, ide_fp: &str| {
        store::update_owner_file(|accounts| {
            let record = accounts
                .entry(store::account_key(&account).expect("键"))
                .or_insert_with(|| OwnerRecord::from_slots(AccountSlots::empty()));
            record.slots.shift = SlotRecord::absent();
            record.slots.workbuddy.state = SlotState::OfficialClient;
            record.slots.workbuddy.fingerprint = wb_fp.to_string();
            record.slots.codebuddy_ide.state = SlotState::OfficialClient;
            record.slots.codebuddy_ide.fingerprint = ide_fp.to_string();
        })
        .expect("设槽");
    };

    // workbuddy 指纹匹配、ide 不匹配：桌面端切号收回只动 workbuddy 槽。
    set_both(&fp, "ide-other-family");
    assert!(claim_back_for_switch(&account), "workbuddy 槽可收回应放行");
    let store::OwnerFileState::Loaded(owner) = store::read_owner_file() else {
        panic!("可读");
    };
    let record = &owner[&store::account_key(&account).expect("键")];
    assert_eq!(record.slots.shift.state, SlotState::Shift);
    assert_eq!(record.slots.shift.fingerprint, fp);
    assert!(record.slots.workbuddy.is_absent());
    assert_eq!(
        record.slots.codebuddy_ide.state,
        SlotState::OfficialClient,
        "IDE 槽不得被桌面端收回"
    );
    assert_eq!(record.slots.codebuddy_ide.fingerprint, "ide-other-family");

    // 只有 ide 指纹匹配：claim_back_for_switch 拒绝；claim_back_ownership（自愈路径）收回 ide 槽。
    set_both("wb-other-family", &fp);
    assert!(
        !claim_back_for_switch(&account),
        "桌面端切号不得收回 IDE 槽的凭据"
    );
    claim_back_ownership(&account).expect("自愈路径可收回 ide 槽");
    let store::OwnerFileState::Loaded(owner) = store::read_owner_file() else {
        panic!("可读");
    };
    let record = &owner[&store::account_key(&account).expect("键")];
    assert_eq!(record.slots.shift.state, SlotState::Shift);
    assert!(record.slots.codebuddy_ide.is_absent());
    assert_eq!(
        record.slots.workbuddy.state,
        SlotState::OfficialClient,
        "workbuddy 槽保持原样"
    );
}

/// 槽记录缺失（升级过渡 / 记录被清）但该客户端自己的快照可用：仍允许按快照切回
/// （快照可用本身证明该客户端曾持有该账号；不要求先迁出槽记录）。
#[tokio::test]
async fn snapshot_fallback_allows_switch_when_ide_slot_record_missing() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("snapshot-fallback-ide");
    let account = shift_account("acc-fb", "rt-ide");
    let uid = account["uid"].as_str().expect("uid").to_string();
    sandbox.account(&account);
    // 记录里没有 codebuddy_ide 槽（只有 workbuddy 槽）。
    seed_with_holder(
        &account,
        OwnerState::OfficialClient,
        1,
        "wb-fp",
        Some(OwnerHolder::WorkBuddy),
    );
    let now = crate::modules::config::now_ms();
    let future = now + 30 * 24 * 3600 * 1000;
    let flavor = crate::modules::vscode_cn_inject::CodeBuddyIdeFlavor::Cn;
    let snap_path = ide_snapshot_path(&sandbox.store(), flavor, &uid);
    std::fs::create_dir_all(snap_path.parent().expect("父目录")).expect("建快照目录");
    let secret = json!({
        "account": { "uid": uid },
        "auth": { "refreshToken": "rt-ide", "refreshExpiresAt": future },
    })
    .to_string();
    let payload = json!({
        "schemaVersion": 1,
        "flavor": "cn",
        "uid": uid,
        "capturedAt": now,
        "refreshExpiresAt": future,
        "secret": secret,
    });
    std::fs::write(&snap_path, payload.to_string()).expect("写 IDE 快照");

    assert_eq!(
        ide_switch_plan(&account, false).expect("槽缺失但快照可用应放行快照切回"),
        ClientSwitchPath::Snapshot
    );
    let entry = renewal_ownership_snapshot_with_ide_uids(None, None)["accounts"][0].clone();
    assert_eq!(
        entry["switch"]["codebuddy_ide"]["allowed"],
        json!(true),
        "预检与执行一致：快照可切"
    );
    assert_eq!(entry["switch"]["workbuddy"]["allowed"], json!(false));
}

/// 双端各自授权并存（Shift shift 槽 + IDE 槽）+ IDE 有自身快照：切 IDE 优先原样恢复
/// IDE 自己的快照（不把 shift family 写过去覆盖，也不清 shift 槽）。
#[tokio::test]
async fn snapshot_preferred_over_shift_transfer_when_client_holds_own_snapshot() {
    let _env = lock_env().await;
    let sandbox = Sandbox::new("snapshot-preferred-dual");
    let account = shift_account("acc-dual", "rt-dual");
    let uid = account["uid"].as_str().expect("uid").to_string();
    sandbox.account(&account);
    seed(&account, OwnerState::Shift, 5, &fingerprint(&account));
    store::update_owner_file(|accounts| {
        let record = accounts
            .get_mut(&store::account_key(&account).expect("键"))
            .expect("记录");
        record.slots.codebuddy_ide.state = SlotState::OfficialClient;
        record.slots.codebuddy_ide.generation = 2;
        record.slots.codebuddy_ide.fingerprint = "ide-own-family".to_string();
    })
    .expect("设 ide 槽");
    let now = crate::modules::config::now_ms();
    let future = now + 30 * 24 * 3600 * 1000;
    let flavor = crate::modules::vscode_cn_inject::CodeBuddyIdeFlavor::Cn;
    let snap_path = ide_snapshot_path(&sandbox.store(), flavor, &uid);
    std::fs::create_dir_all(snap_path.parent().expect("父目录")).expect("建快照目录");
    let secret = json!({
        "account": { "uid": uid },
        "auth": { "refreshToken": "rt-ide-own", "refreshExpiresAt": future },
    })
    .to_string();
    let payload = json!({
        "schemaVersion": 1,
        "flavor": "cn",
        "uid": uid,
        "capturedAt": now,
        "refreshExpiresAt": future,
        "secret": secret,
    });
    std::fs::write(&snap_path, payload.to_string()).expect("写 IDE 快照");

    assert_eq!(
        ide_switch_plan(&account, false).expect("应走自身快照"),
        ClientSwitchPath::Snapshot,
        "有自身快照的客户端优先原样恢复快照，不拿 shift family 覆盖"
    );
    let store::OwnerFileState::Loaded(owner) = store::read_owner_file() else {
        panic!("可读");
    };
    let record = &owner[&store::account_key(&account).expect("键")];
    assert_eq!(
        record.slots.shift.state,
        SlotState::Shift,
        "只读预检不得改槽"
    );
    assert_eq!(record.slots.codebuddy_ide.fingerprint, "ide-own-family");

    // WorkBuddy 槽 absent 且无桌面快照（shift 槽持有）：WorkBuddy 路径仍走 shift 明文转移。
    assert_eq!(
        desktop_switch_plan(&account, false).expect("shift 槽可移交 WorkBuddy"),
        ClientSwitchPath::PlaintextTransfer
    );
}

mod ide_relogin_sync;

mod snapshot_variant;
