//! owner v2 影子模拟的纯判定层（#143 影子观察期）：按已确认迁移对照表对比 v1/v2 判定。

use serde_json::{json, Value};

use super::shadow_model::{
    parse_v1, parse_v2, ShadowSlotState, ShadowSlots, V1File, V2File, V2Record,
};
use super::store::OwnerState;

fn allow(reason: &str) -> String {
    format!("allow:{reason}")
}

fn block(reason: &str) -> String {
    format!("block:{reason}")
}

fn v1_verdicts_for(state: OwnerState) -> [String; 3] {
    let shared = match state {
        OwnerState::Shift => allow("allowed"),
        OwnerState::OfficialClient => block("official_client_owned"),
        OwnerState::HandoffPending => block("handoff_pending"),
        OwnerState::Unknown => block("owner_unknown"),
        OwnerState::Revoked => block("revoked"),
        OwnerState::ResponseUnknown => block("response_unknown"),
    };
    [shared.clone(), shared, allow("v1_ide_no_owner_gate")]
}

fn v1_unavailable_verdicts() -> [String; 3] {
    [
        block("owner_state_unavailable"),
        block("owner_state_unavailable"),
        allow("v1_ide_no_owner_gate"),
    ]
}

fn v1_missing_verdicts() -> [String; 3] {
    [
        block("migration_required"),
        block("migration_required"),
        allow("v1_ide_no_owner_gate"),
    ]
}

fn v2_refresh(slots: &ShadowSlots) -> String {
    match slots.shift {
        ShadowSlotState::Revoked => block("revoked"),
        ShadowSlotState::ResponseUnknown => block("response_unknown"),
        ShadowSlotState::HandoffPending => block("handoff_pending"),
        ShadowSlotState::OfficialClient => block("official_client_owned"),
        ShadowSlotState::Absent => {
            if slots.workbuddy == ShadowSlotState::HandoffPending
                || slots.codebuddy_ide == ShadowSlotState::HandoffPending
            {
                block("handoff_pending")
            } else {
                block("official_client_owned")
            }
        }
        ShadowSlotState::Unknown => block("owner_unknown"),
        ShadowSlotState::Shift => allow("allowed"),
    }
}

fn v2_shift_fallback(slots: &ShadowSlots) -> String {
    match slots.shift {
        ShadowSlotState::Shift => allow("plaintext_transfer"),
        ShadowSlotState::OfficialClient => block("official_client_owned"),
        ShadowSlotState::HandoffPending => block("handoff_pending"),
        ShadowSlotState::Unknown => block("owner_unknown"),
        ShadowSlotState::Revoked => block("revoked"),
        ShadowSlotState::ResponseUnknown => block("response_unknown"),
        ShadowSlotState::Absent => block("need_login"),
    }
}

fn v2_switch_workbuddy(slots: &ShadowSlots) -> String {
    // 基线：目标非 live、无可用快照、allow_reclaim 保守关闭。
    match slots.workbuddy {
        ShadowSlotState::Shift => allow("plaintext_transfer"),
        ShadowSlotState::OfficialClient => block("official_client_owned"),
        ShadowSlotState::HandoffPending => block("handoff_pending"),
        ShadowSlotState::Revoked => block("revoked"),
        ShadowSlotState::ResponseUnknown => block("response_unknown"),
        ShadowSlotState::Unknown => block("owner_unknown"),
        ShadowSlotState::Absent => v2_shift_fallback(slots),
    }
}

fn v2_switch_ide(slots: &ShadowSlots, legacy_from_v1: bool) -> String {
    if slots.shift == ShadowSlotState::Shift {
        return allow("plaintext_transfer");
    }
    if legacy_from_v1 {
        // 旧 v1 记录未显式写 v2 `codebuddy_ide` 槽：保留 v1 IDE 路径，不因迁移新增阻断。
        return allow("legacy_v1_path");
    }
    match slots.codebuddy_ide {
        ShadowSlotState::OfficialClient => block("official_client_owned"),
        ShadowSlotState::HandoffPending => block("handoff_pending"),
        ShadowSlotState::Revoked => block("revoked"),
        ShadowSlotState::ResponseUnknown => block("response_unknown"),
        ShadowSlotState::Unknown => block("owner_unknown"),
        ShadowSlotState::Absent => block("need_login"),
        ShadowSlotState::Shift => allow("plaintext_transfer"),
    }
}

fn v2_verdicts_for(slots: &ShadowSlots, legacy_from_v1: bool) -> [String; 3] {
    [
        v2_refresh(slots),
        v2_switch_workbuddy(slots),
        v2_switch_ide(slots, legacy_from_v1),
    ]
}

fn v2_unavailable_verdicts() -> [String; 3] {
    [
        block("owner_state_unavailable"),
        block("owner_state_unavailable"),
        block("owner_state_unavailable"),
    ]
}

fn v2_missing_verdicts() -> [String; 3] {
    [
        block("migration_required"),
        block("migration_required"),
        allow("legacy_v1_path"),
    ]
}

fn verdicts_json(v1: &[String; 3], v2: &[String; 3]) -> Value {
    json!({
        "refresh": {"v1": v1[0], "v2": v2[0]},
        "switchWorkbuddy": {"v1": v1[1], "v2": v2[1]},
        "switchIde": {"v1": v1[2], "v2": v2[2]},
    })
}

#[allow(clippy::too_many_arguments)]
fn shadow_line(
    ts: i64,
    account_id: Option<&str>,
    file_state: &str,
    old_owner: Option<&str>,
    slots: Option<&ShadowSlots>,
    legacy_from_v1: bool,
    v1: &[String; 3],
    v2: &[String; 3],
) -> Value {
    json!({
        "ts": ts,
        "accountId": account_id,
        "fileState": file_state,
        "oldOwner": old_owner,
        "slots": slots.map(ShadowSlots::as_json),
        "legacyFromV1": legacy_from_v1,
        "verdicts": verdicts_json(v1, v2),
    })
}

/// 纯内存模拟（不读写磁盘）：输入 owner 文件原始字节（`None` = 文件不存在）。
pub(super) fn simulate_owner_v2_shadow(bytes: Option<&[u8]>, ts: i64) -> Vec<Value> {
    let v1 = parse_v1(bytes);
    let v2 = parse_v2(bytes);

    match v2 {
        V2File::Missing => vec![shadow_line(
            ts,
            None,
            "missing",
            None,
            None,
            false,
            &v1_missing_verdicts(),
            &v2_missing_verdicts(),
        )],
        V2File::Unavailable => {
            // v1 当前忽略 schemaVersion：未知版本且记录可解析时，v1 仍会按旧状态判定；
            // v2 校验版本后整文件 fail closed，这里逐账号展示差异。
            let v2_verdicts = v2_unavailable_verdicts();
            if let V1File::Loaded(map) = &v1 {
                if !map.is_empty() {
                    return map
                        .iter()
                        .map(|(identity, owner)| {
                            shadow_line(
                                ts,
                                Some(identity),
                                "unavailable",
                                Some(owner.as_str()),
                                None,
                                false,
                                &v1_verdicts_for(*owner),
                                &v2_verdicts,
                            )
                        })
                        .collect();
                }
            }
            vec![shadow_line(
                ts,
                None,
                "unavailable",
                None,
                None,
                false,
                &v1_unavailable_verdicts(),
                &v2_verdicts,
            )]
        }
        V2File::Loaded { records, mixed } => {
            let file_state = if mixed { "mixed" } else { "loaded" };
            let v1_loaded = match &v1 {
                V1File::Loaded(map) => Some(map),
                _ => None,
            };
            let mut lines = Vec::new();
            for (identity, record) in &records {
                match record {
                    V2Record::Valid {
                        slots,
                        legacy_from_v1,
                        old_owner,
                    } => {
                        let v1_verdicts = v1_loaded
                            .and_then(|map| map.get(identity))
                            .map(|owner| v1_verdicts_for(*owner))
                            .unwrap_or_else(v1_unavailable_verdicts);
                        let v2_verdicts = v2_verdicts_for(slots, *legacy_from_v1);
                        lines.push(shadow_line(
                            ts,
                            Some(identity),
                            file_state,
                            old_owner.as_deref(),
                            Some(slots),
                            *legacy_from_v1,
                            &v1_verdicts,
                            &v2_verdicts,
                        ));
                    }
                    V2Record::Invalid { old_owner } => {
                        let v1_verdicts = v1_unavailable_verdicts();
                        let v2_verdicts = [
                            block("owner_state_invalid"),
                            block("owner_state_invalid"),
                            allow("legacy_v1_path"),
                        ];
                        lines.push(shadow_line(
                            ts,
                            Some(identity),
                            file_state,
                            old_owner.as_deref(),
                            None,
                            false,
                            &v1_verdicts,
                            &v2_verdicts,
                        ));
                    }
                }
            }
            if lines.is_empty() {
                lines.push(shadow_line(
                    ts,
                    None,
                    file_state,
                    None,
                    None,
                    false,
                    &[
                        block("owner_unknown"),
                        block("owner_unknown"),
                        allow("v1_ide_no_owner_gate"),
                    ],
                    &[
                        block("owner_unknown"),
                        block("owner_unknown"),
                        allow("legacy_v1_path"),
                    ],
                ));
            }
            lines
        }
    }
}
