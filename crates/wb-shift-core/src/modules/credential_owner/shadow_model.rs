//! owner v2 影子模拟的纯内存解析模型（#143 影子观察期）：输入 owner 文件字节，不触碰文件系统。

use serde_json::{json, Value};
use std::collections::BTreeMap;

use super::store::OwnerState;

/// 模拟槽状态（比 v1 owner 多 `Absent`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShadowSlotState {
    Absent,
    Shift,
    OfficialClient,
    HandoffPending,
    Unknown,
    Revoked,
    ResponseUnknown,
}

impl ShadowSlotState {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Shift => "shift",
            Self::OfficialClient => "official_client",
            Self::HandoffPending => "handoff_pending",
            Self::Unknown => "unknown",
            Self::Revoked => "revoked",
            Self::ResponseUnknown => "response_unknown",
        }
    }

    pub(super) fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "absent" => Some(Self::Absent),
            "shift" => Some(Self::Shift),
            "official_client" => Some(Self::OfficialClient),
            "handoff_pending" => Some(Self::HandoffPending),
            "unknown" => Some(Self::Unknown),
            "revoked" => Some(Self::Revoked),
            "response_unknown" => Some(Self::ResponseUnknown),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ShadowSlots {
    pub(super) shift: ShadowSlotState,
    pub(super) workbuddy: ShadowSlotState,
    pub(super) codebuddy_ide: ShadowSlotState,
}

impl ShadowSlots {
    pub(super) fn empty() -> Self {
        Self {
            shift: ShadowSlotState::Absent,
            workbuddy: ShadowSlotState::Absent,
            codebuddy_ide: ShadowSlotState::Absent,
        }
    }

    pub(super) fn as_json(&self) -> Value {
        json!({
            "shift": self.shift.as_str(),
            "workbuddy": self.workbuddy.as_str(),
            "codebuddy_ide": self.codebuddy_ide.as_str(),
        })
    }
}

pub(super) enum V1File {
    Missing,
    Unavailable,
    Loaded(BTreeMap<String, OwnerState>),
}

pub(super) enum V2Record {
    Valid {
        slots: ShadowSlots,
        legacy_from_v1: bool,
        old_owner: Option<String>,
    },
    Invalid {
        old_owner: Option<String>,
    },
}

pub(super) enum V2File {
    Missing,
    Unavailable,
    Loaded {
        records: BTreeMap<String, V2Record>,
        mixed: bool,
    },
}

/// 复刻 v1 现行 owner 文件解析：忽略 `schemaVersion`，任意一条记录坏掉即整文件不可用。
pub(super) fn parse_v1(bytes: Option<&[u8]>) -> V1File {
    let Some(bytes) = bytes else {
        return V1File::Missing;
    };
    let Ok(text) = std::str::from_utf8(bytes) else {
        return V1File::Unavailable;
    };
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return V1File::Unavailable;
    };
    let Some(accounts) = value.get("accounts").and_then(Value::as_object) else {
        return V1File::Unavailable;
    };
    let mut map = BTreeMap::new();
    for (identity, raw) in accounts {
        let Some(owner_raw) = raw.get("owner").and_then(Value::as_str) else {
            return V1File::Unavailable;
        };
        let Some(owner) = OwnerState::parse(owner_raw) else {
            return V1File::Unavailable;
        };
        map.insert(identity.clone(), owner);
    }
    V1File::Loaded(map)
}

/// v0.10.8 真实七字段记录形状检查：缺字段/错类型按「单条坏记录」隔离。
fn legacy_record_shape_ok(raw: &Value) -> bool {
    raw.is_object()
        && raw.get("owner").is_some_and(Value::is_string)
        && raw.get("generation").is_some_and(Value::is_u64)
        && raw.get("fingerprint").is_some_and(Value::is_string)
        && raw
            .get("updatedAt")
            .is_some_and(|value| value.is_i64() || value.is_u64())
        && raw.get("updatedBy").is_some_and(Value::is_string)
        && raw.get("reason").is_some_and(Value::is_string)
        && raw.get("rtJtiPrefix").is_some_and(Value::is_string)
}

/// v1 旧记录 → v2 槽位映射（已确认的迁移对照表；缺 holder 默认落 WorkBuddy 槽）。
fn legacy_slots_for(owner: OwnerState) -> ShadowSlots {
    let mut slots = ShadowSlots::empty();
    match owner {
        OwnerState::Shift => slots.shift = ShadowSlotState::Shift,
        OwnerState::OfficialClient => slots.workbuddy = ShadowSlotState::OfficialClient,
        OwnerState::HandoffPending => slots.workbuddy = ShadowSlotState::HandoffPending,
        OwnerState::Unknown => slots.shift = ShadowSlotState::Unknown,
        OwnerState::Revoked => slots.shift = ShadowSlotState::Revoked,
        OwnerState::ResponseUnknown => slots.shift = ShadowSlotState::ResponseUnknown,
    }
    slots
}

fn parse_v1_record(raw: &Value) -> V2Record {
    let old_owner = raw.get("owner").and_then(Value::as_str).map(str::to_string);
    if !legacy_record_shape_ok(raw) {
        return V2Record::Invalid { old_owner };
    }
    let Some(owner) = raw
        .get("owner")
        .and_then(Value::as_str)
        .and_then(OwnerState::parse)
    else {
        return V2Record::Invalid { old_owner };
    };
    V2Record::Valid {
        slots: legacy_slots_for(owner),
        legacy_from_v1: true,
        old_owner,
    }
}

fn parse_v2_slots(value: &Value) -> Option<ShadowSlots> {
    let map = value.as_object()?;
    let slot = |key: &str| -> Option<ShadowSlotState> {
        match map.get(key) {
            None | Some(Value::Null) => Some(ShadowSlotState::Absent),
            Some(raw) => raw
                .get("state")
                .and_then(Value::as_str)
                .and_then(ShadowSlotState::parse),
        }
    };
    Some(ShadowSlots {
        shift: slot("shift")?,
        workbuddy: slot("workbuddy")?,
        codebuddy_ide: slot("codebuddy_ide")?,
    })
}

pub(super) fn parse_v2(bytes: Option<&[u8]>) -> V2File {
    let Some(bytes) = bytes else {
        return V2File::Missing;
    };
    let Ok(text) = std::str::from_utf8(bytes) else {
        return V2File::Unavailable;
    };
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return V2File::Unavailable;
    };
    let schema = value.get("schemaVersion").and_then(Value::as_u64);
    if !matches!(schema, Some(1) | Some(2)) {
        return V2File::Unavailable;
    }
    let Some(accounts) = value.get("accounts").and_then(Value::as_object) else {
        return V2File::Unavailable;
    };
    if schema == Some(2)
        && !accounts.is_empty()
        && !accounts
            .values()
            .any(|raw| raw.get("slots").is_some_and(Value::is_object))
    {
        // schemaVersion=2 却没有任何可解析的 slots：按顶层损坏 fail closed。
        return V2File::Unavailable;
    }
    let mut records = BTreeMap::new();
    let mut mixed = false;
    for (identity, raw) in accounts {
        let old_owner = raw.get("owner").and_then(Value::as_str).map(str::to_string);
        let record = if schema == Some(1) {
            parse_v1_record(raw)
        } else {
            match raw.get("slots").and_then(parse_v2_slots) {
                Some(slots) => V2Record::Valid {
                    slots,
                    legacy_from_v1: raw
                        .get("legacyFromV1")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    old_owner,
                },
                None => V2Record::Invalid { old_owner },
            }
        };
        if matches!(record, V2Record::Invalid { .. }) {
            mixed = true;
        }
        records.insert(identity.clone(), record);
    }
    V2File::Loaded { records, mixed }
}
