//! 凭据所有权三件文件的持久化层：设备角色、每账号 owner/代次、单次消费 inflight、闸门事件环。
//!
//! 四个文件都在工具存储根（`<store_dir>` = `~/.workbuddy-shift`，`WB_SHIFT_HOME` 可重定向）：
//!
//! - `renewal-role.json`：本机设备角色（primary / readonly）。缺失按 primary 读，
//!   安全性由 owner 默认 unknown 兜住；**不进设置包导出**。
//! - `credential-owner.json`：每账号所有权 + 代次 + refresh token 指纹。本机私有，
//!   永不进导出 / 备份 / 设置包。
//! - `refresh-inflight.json`：发 HTTP 前的单次消费日志，崩溃窗口取证与重启后 fail-closed 的依据。
//! - `refresh-gate-events.jsonl`：500 行环形闸门事件，每入口 allowed/blocked 的验收证据。
//!
//! # 写路径口径
//!
//! 所有 owner / inflight 的读改写都在同一把跨进程文件锁
//! （`locks/credential-owner.lock`）里完成，且先读后写整文件原子替换
//! （[`crate::modules::config::atomic_write`]）。这与 `accounts.json` 凭据写入的
//! `credentials.lock` 是**两把不同的锁**：本文件只保护「所有权元数据」，绝不进入
//! `credentials.lock` 的持锁区间（锁序：credentials.lock 内不得再取其它锁，见
//! `auth_file/sync.rs` 文件头），反之本文件也不在持锁期间调用刷新 / 切号。
//!
//! # 读取口径（fail closed）
//!
//! 三个 JSON 文件的读取结果都保留「缺失 / 不可用 / 已加载」三态：文件**缺失**是迁移
//! 信号（owner 全部 unknown），**解析失败或 IO 失败**是 fail closed 信号
//! （`owner_state_unavailable`），两者绝不能被压成同一个空表。

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::modules::config::{atomic_write, now_ms, store_dir};

/// 本机设备角色文件（**不进设置包导出**）。
pub const RENEWAL_ROLE_FILE_NAME: &str = "renewal-role.json";
/// 每账号所有权 + 代次文件（本机私有，永不进导出 / 备份 / 设置包）。
pub const CREDENTIAL_OWNER_FILE_NAME: &str = "credential-owner.json";
/// 单次消费 inflight 日志（发 HTTP 前原子写入）。
pub const REFRESH_INFLIGHT_FILE_NAME: &str = "refresh-inflight.json";
/// 闸门事件环形 JSONL（每入口 allowed/blocked 证据）。
pub const REFRESH_GATE_EVENTS_FILE_NAME: &str = "refresh-gate-events.jsonl";
/// 闸门事件环容量。
pub const REFRESH_GATE_EVENTS_MAX_LINES: usize = 500;

const STORE_LOCK_FILE_NAME: &str = "credential-owner.lock";
const GATE_EVENTS_LOCK_FILE_NAME: &str = "refresh-gate-events.lock";
const SCHEMA_VERSION: u64 = 1;
/// `credential-owner.json` 的 v2 schema：每账号按持有者分槽（shift / workbuddy / codebuddy_ide）。
const OWNER_SCHEMA_VERSION: u64 = 2;

static STORE_WRITE_LOCK: Mutex<()> = Mutex::new(());
static GATE_EVENTS_WRITE_LOCK: Mutex<()> = Mutex::new(());

// ---------------------------------------------------------------------------
// 设备角色
// ---------------------------------------------------------------------------

/// 本机设备角色。`readonly` = 所有 trigger 的 RT 请求零，且禁止 switch / handoff 等
/// 凭据写向客户端的动作；普通资源请求（AT 可用时）不受本闸门限制。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenewalRole {
    Primary,
    ReadOnly,
}

impl RenewalRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::ReadOnly => "readonly",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "primary" => Some(Self::Primary),
            "readonly" => Some(Self::ReadOnly),
            _ => None,
        }
    }
}

/// 一次角色读取的结果。`role_source` 取值：`file`（合法文件）/ `missing-defaulted`
/// （文件缺失，按 primary）/ `invalid-defaulted`（非法或损坏，按 primary 但界面要提示）。
#[derive(Debug, Clone, Copy)]
pub struct RoleSnapshot {
    pub role: RenewalRole,
    pub role_source: &'static str,
    pub updated_at: i64,
}

pub fn read_renewal_role() -> RoleSnapshot {
    read_renewal_role_at(&store_dir())
}

pub(crate) fn read_renewal_role_at(root: &Path) -> RoleSnapshot {
    let path = root.join(RENEWAL_ROLE_FILE_NAME);
    match fs::read_to_string(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => RoleSnapshot {
            role: RenewalRole::Primary,
            role_source: "missing-defaulted",
            updated_at: 0,
        },
        Err(_) => RoleSnapshot {
            role: RenewalRole::Primary,
            role_source: "invalid-defaulted",
            updated_at: 0,
        },
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(value) => {
                let role = value
                    .get("role")
                    .and_then(Value::as_str)
                    .and_then(RenewalRole::parse);
                match role {
                    Some(role) => RoleSnapshot {
                        role,
                        role_source: "file",
                        updated_at: value.get("updatedAt").and_then(Value::as_i64).unwrap_or(0),
                    },
                    None => RoleSnapshot {
                        role: RenewalRole::Primary,
                        role_source: "invalid-defaulted",
                        updated_at: value.get("updatedAt").and_then(Value::as_i64).unwrap_or(0),
                    },
                }
            }
            Err(_) => RoleSnapshot {
                role: RenewalRole::Primary,
                role_source: "invalid-defaulted",
                updated_at: 0,
            },
        },
    }
}

/// 原子写角色文件；只写受控键（schemaVersion / role / updatedAt / note）。
pub fn write_renewal_role(role: RenewalRole) -> io::Result<RoleSnapshot> {
    let root = store_dir();
    fs::create_dir_all(&root)?;
    let updated_at = now_ms();
    let payload = json!({
        "schemaVersion": SCHEMA_VERSION,
        "role": role.as_str(),
        "updatedAt": updated_at,
        "note": "",
    });
    let text = serde_json::to_string_pretty(&payload)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    atomic_write(&root.join(RENEWAL_ROLE_FILE_NAME), &text)?;
    Ok(RoleSnapshot {
        role,
        role_source: "file",
        updated_at,
    })
}

// ---------------------------------------------------------------------------
// 每账号所有权
// ---------------------------------------------------------------------------

/// 账号凭据所有权状态（持久化字面量，也是双宿主 / 快照的取值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerState {
    /// 由本机 Shift 持有并可续期（唯一允许发 RT 的状态）。
    Shift,
    /// 已写进官方客户端，由客户端持有：Shift 不再替它续期。
    OfficialClient,
    /// 交接进行中 / 交接结果无法验证：阻止 RT，等待安全交接或 OAuth。
    HandoffPending,
    /// 迁移 / 导入 / 新账号：不知道谁持有，零 RT。
    Unknown,
    /// 上一次刷新结果未知（请求可能已被服务端消费）：阻止 RT，等 OAuth 或可验证 adopt。
    ResponseUnknown,
    /// 已确认吊销（12153 / invalid_grant）：粘性，只有 OAuth 重登能清除。
    Revoked,
}

impl OwnerState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shift => "shift",
            Self::OfficialClient => "official_client",
            Self::HandoffPending => "handoff_pending",
            Self::Unknown => "unknown",
            Self::ResponseUnknown => "response_unknown",
            Self::Revoked => "revoked",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "shift" => Some(Self::Shift),
            "official_client" => Some(Self::OfficialClient),
            "handoff_pending" => Some(Self::HandoffPending),
            "unknown" => Some(Self::Unknown),
            "response_unknown" => Some(Self::ResponseUnknown),
            "revoked" => Some(Self::Revoked),
            _ => None,
        }
    }
}

/// 持有凭据的官方客户端类别（仅 `owner == OfficialClient` 时有语义）。
///
/// `official_client` 挡刷新的语义对「WorkBuddy 桌面端」与「CodeBuddy IDE」都成立，但两者的
/// 展示文案与恢复路径完全不同（安全交接只认 WorkBuddy 桌面认证文件）。本字段把「谁持有」
/// 显式记下来：缺省（旧数据/旧记录）按 WorkBuddy 桌面端处理，不参与 RT 闸门判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerHolder {
    /// WorkBuddy 桌面端（`workbuddy-desktop*.info` 认证文件）。
    WorkBuddy,
    /// CodeBuddy CN / 国际版 IDE（`state.vscdb` secret + 登录态快照）。
    CodeBuddyIde,
}

impl OwnerHolder {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WorkBuddy => "workbuddy",
            Self::CodeBuddyIde => "codebuddy_ide",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "workbuddy" => Some(Self::WorkBuddy),
            "codebuddy_ide" => Some(Self::CodeBuddyIde),
            _ => None,
        }
    }
}

/// 单个持有者槽的状态。与旧账号级 `OwnerState` 的区别：多了 `Absent`（该槽没有授权），
/// 不再用一个状态代表整个账号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotState {
    /// 该槽没有持有任何授权（未登录 / 已释放 / family 已转移给别的槽）。
    Absent,
    /// 仅 `shift` 槽：本机持有该 family，可刷新（fingerprint 必须匹配账号库 token）。
    Shift,
    /// 客户端槽：客户端自己持有该账号的授权（live 或可用快照）。
    OfficialClient,
    /// 客户端槽：交接未验证（写回失败 / 信封 live 拿不到明文）。
    HandoffPending,
    /// 该槽的凭据已被上游吊销（12153）；只有该槽 OAuth 重登能清。
    Revoked,
    /// 该槽上次刷新结果未知（防重放，阻断）。
    ResponseUnknown,
    /// 未知 / 导入未确认（fail closed）。
    Unknown,
}

impl SlotState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Shift => "shift",
            Self::OfficialClient => "official_client",
            Self::HandoffPending => "handoff_pending",
            Self::Revoked => "revoked",
            Self::ResponseUnknown => "response_unknown",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "absent" => Some(Self::Absent),
            "shift" => Some(Self::Shift),
            "official_client" => Some(Self::OfficialClient),
            "handoff_pending" => Some(Self::HandoffPending),
            "revoked" => Some(Self::Revoked),
            "response_unknown" => Some(Self::ResponseUnknown),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }

    /// 映射到旧版账号级 owner（只用于兼容镜像 / 旧读者）。
    pub fn legacy_owner(self) -> OwnerState {
        match self {
            Self::Shift => OwnerState::Shift,
            Self::OfficialClient => OwnerState::OfficialClient,
            Self::HandoffPending => OwnerState::HandoffPending,
            Self::Revoked => OwnerState::Revoked,
            Self::ResponseUnknown => OwnerState::ResponseUnknown,
            Self::Unknown | Self::Absent => OwnerState::Unknown,
        }
    }
}

/// 单个持有者槽的记录：自己的状态 / 代次 / 指纹，互不覆盖。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotRecord {
    pub state: SlotState,
    pub generation: u64,
    pub fingerprint: String,
    pub rt_jti_prefix: String,
    pub updated_at: i64,
    pub updated_by: String,
    pub reason: String,
}

impl SlotRecord {
    pub fn absent() -> Self {
        Self {
            state: SlotState::Absent,
            generation: 0,
            fingerprint: String::new(),
            rt_jti_prefix: String::new(),
            updated_at: 0,
            updated_by: String::new(),
            reason: String::new(),
        }
    }

    pub fn is_absent(&self) -> bool {
        self.state == SlotState::Absent
    }
}

/// 账号的三槽：Shift 自有（可刷新）与两个官方客户端各自持有的独立授权。
///
/// 不变量：一个 token family 只属于一个槽。客户端槽的授权只保存在该客户端自己的
/// live/快照里；`shift` 槽的授权保存在账号库 token 里（Shift 刷新它）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSlots {
    pub shift: SlotRecord,
    pub workbuddy: SlotRecord,
    pub codebuddy_ide: SlotRecord,
}

/// 由槽派生的 v1 账号级兼容镜像（旧读者 / 旧前端字段，不参与新判定）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyMirror {
    pub owner: OwnerState,
    pub holder: Option<OwnerHolder>,
    pub generation: u64,
    pub fingerprint: String,
    pub updated_at: i64,
    pub updated_by: String,
    pub reason: String,
    pub rt_jti_prefix: String,
}

impl AccountSlots {
    pub fn empty() -> Self {
        Self {
            shift: SlotRecord::absent(),
            workbuddy: SlotRecord::absent(),
            codebuddy_ide: SlotRecord::absent(),
        }
    }

    pub fn get(&self, holder: OwnerHolder) -> &SlotRecord {
        match holder {
            OwnerHolder::WorkBuddy => &self.workbuddy,
            OwnerHolder::CodeBuddyIde => &self.codebuddy_ide,
        }
    }

    pub fn get_mut(&mut self, holder: OwnerHolder) -> &mut SlotRecord {
        match holder {
            OwnerHolder::WorkBuddy => &mut self.workbuddy,
            OwnerHolder::CodeBuddyIde => &mut self.codebuddy_ide,
        }
    }

    /// v1 旧记录 → 分槽：`shift` / `revoked` / `response_unknown` / `unknown` 落 shift 槽；
    /// `official_client` / `handoff_pending` 落 `holder` 客户端槽（缺省按 WorkBuddy）。
    #[allow(clippy::too_many_arguments)]
    pub fn from_legacy(
        owner: OwnerState,
        holder: Option<OwnerHolder>,
        generation: u64,
        fingerprint: &str,
        rt_jti_prefix: &str,
        updated_at: i64,
        updated_by: &str,
        reason: &str,
    ) -> Self {
        let mut slots = Self::empty();
        let state = match owner {
            OwnerState::Shift => SlotState::Shift,
            OwnerState::OfficialClient => SlotState::OfficialClient,
            OwnerState::HandoffPending => SlotState::HandoffPending,
            OwnerState::Revoked => SlotState::Revoked,
            OwnerState::ResponseUnknown => SlotState::ResponseUnknown,
            OwnerState::Unknown => SlotState::Unknown,
        };
        let slot = SlotRecord {
            state,
            generation,
            fingerprint: fingerprint.to_string(),
            rt_jti_prefix: rt_jti_prefix.to_string(),
            updated_at,
            updated_by: updated_by.to_string(),
            reason: reason.to_string(),
        };
        match owner {
            OwnerState::Shift
            | OwnerState::Revoked
            | OwnerState::ResponseUnknown
            | OwnerState::Unknown => slots.shift = slot,
            OwnerState::OfficialClient | OwnerState::HandoffPending => {
                *slots.get_mut(holder.unwrap_or(OwnerHolder::WorkBuddy)) = slot;
            }
        }
        slots
    }

    /// 派生 v1 兼容镜像：取最近更新的非空槽（并列按 `shift → workbuddy → codebuddy_ide`）；
    /// 若存在已确认状态的槽（非 `unknown`），优先在它们之间取，避免新记录的默认 unknown
    /// 盖住刚写入的客户端状态；全空 → `unknown`。
    pub fn legacy_mirror(&self) -> LegacyMirror {
        let from_slot = |holder: Option<OwnerHolder>, slot: &SlotRecord| LegacyMirror {
            owner: slot.state.legacy_owner(),
            holder,
            generation: slot.generation,
            fingerprint: slot.fingerprint.clone(),
            updated_at: slot.updated_at,
            updated_by: slot.updated_by.clone(),
            reason: slot.reason.clone(),
            rt_jti_prefix: slot.rt_jti_prefix.clone(),
        };
        let candidates = [
            (None, &self.shift),
            (Some(OwnerHolder::WorkBuddy), &self.workbuddy),
            (Some(OwnerHolder::CodeBuddyIde), &self.codebuddy_ide),
        ];
        let pick =
            |filter: &dyn Fn(SlotState) -> bool| -> Option<(Option<OwnerHolder>, &SlotRecord)> {
                let mut chosen: Option<(Option<OwnerHolder>, &SlotRecord)> = None;
                for (holder, slot) in candidates {
                    if slot.state == SlotState::Absent || !filter(slot.state) {
                        continue;
                    }
                    let replace = match chosen {
                        None => true,
                        Some((_, current)) => slot.updated_at > current.updated_at,
                    };
                    if replace {
                        chosen = Some((holder, slot));
                    }
                }
                chosen
            };
        let chosen = pick(&|state| state != SlotState::Unknown).or_else(|| pick(&|_| true));
        match chosen {
            Some((holder, slot)) => from_slot(holder, slot),
            None => LegacyMirror {
                owner: OwnerState::Unknown,
                holder: None,
                generation: 0,
                fingerprint: String::new(),
                updated_at: 0,
                updated_by: String::new(),
                reason: String::new(),
                rt_jti_prefix: String::new(),
            },
        }
    }
}

/// 单账号 owner 记录（v2 起以 `slots` 为唯一真相；顶层字段是 v1 兼容镜像）。
///
/// fingerprint 是 sha256(refresh_token 明文) 的前 16 位小写 hex；无明文 RT（加密信封 /
/// 缺失）时为空串。只允许这 16 位前缀出现在诊断 / 日志。
#[derive(Debug, Clone)]
pub struct OwnerRecord {
    /// v1 兼容镜像（由 `slots` 派生；新代码只读写 `slots`）。
    pub owner: OwnerState,
    pub generation: u64,
    pub fingerprint: String,
    pub updated_at: i64,
    pub updated_by: String,
    pub reason: String,
    /// RT jti 前 8 位（仅诊断，不进任何远端请求）。
    pub rt_jti_prefix: String,
    /// 持有凭据的官方客户端类别；`None` = 未记录（旧数据按 WorkBuddy 桌面端处理）。
    pub holder: Option<OwnerHolder>,
    /// 唯一真相：每持有者一槽。
    pub slots: AccountSlots,
}

impl OwnerRecord {
    /// 从槽构造记录并把 v1 兼容镜像同步派生出来。
    pub fn from_slots(slots: AccountSlots) -> Self {
        let mirror = slots.legacy_mirror();
        Self {
            owner: mirror.owner,
            generation: mirror.generation,
            fingerprint: mirror.fingerprint,
            updated_at: mirror.updated_at,
            updated_by: mirror.updated_by,
            reason: mirror.reason,
            rt_jti_prefix: mirror.rt_jti_prefix,
            holder: mirror.holder,
            slots,
        }
    }

    /// 旧 v1 字段 → 分槽记录（惰性迁移 / 测试夹具用）。
    #[allow(clippy::too_many_arguments)]
    pub fn from_legacy_fields(
        owner: OwnerState,
        holder: Option<OwnerHolder>,
        generation: u64,
        fingerprint: &str,
        rt_jti_prefix: &str,
        updated_at: i64,
        updated_by: &str,
        reason: &str,
    ) -> Self {
        Self::from_slots(AccountSlots::from_legacy(
            owner,
            holder,
            generation,
            fingerprint,
            rt_jti_prefix,
            updated_at,
            updated_by,
            reason,
        ))
    }
}

/// owner 文件的三态读取结果。
#[derive(Debug, Clone)]
pub enum OwnerFileState {
    /// 文件不存在 = 首次升级 / 迁移期：所有账号 unknown，闸门 fail closed。
    Missing,
    /// 文件存在但不可读 / 不是合法 JSON / schema 不可识别：fail closed 并给
    /// owner_state_unavailable。
    Unavailable,
    /// 已加载的账号表（键 = 账号稳定 id）。
    Loaded(BTreeMap<String, OwnerRecord>),
}

pub fn read_owner_file() -> OwnerFileState {
    read_owner_file_at(&store_dir())
}

pub(crate) fn read_owner_file_at(root: &Path) -> OwnerFileState {
    load_json_file(root, CREDENTIAL_OWNER_FILE_NAME, parse_owner_file)
}

// ---------------------------------------------------------------------------
// inflight（单次消费日志：每账号一个 marker 文件）
// ---------------------------------------------------------------------------
//
// 为什么不是单文件 JSON 表：刷新侧跨进程并发（桌面端 + WebUI server）时单文件
// 「读改写 + 单条记录/账号」会互相覆盖：B 会覆盖 A 的 attempt，B 结束又会删掉 A 的记录，
// A 崩溃时就没了证据。改成 <store>/inflight/<sha256(账号身份)[..16]>.json：
//
// - begin：create_new 原子创建（已存在 = 另一个刷新在进行中 => 不覆盖、不刷新）；
// - finish：只删 attemptId 与该文件内容一致的 marker（绝不盲删别人的）；
// - gate：读到 marker 时按 startedAt 区分「进行中（≤5 分钟）」与「崩溃残留（更老）」。
//
// 旧的 `refresh-inflight.json` 单文件格式保留一次迁移：gate 首次看到时把每条记录落成
// marker，然后把旧文件改名为 `refresh-inflight.json.migrated`（不删除用户数据）。

/// 单次消费 marker 的内容（不含 token / uid / email，只有不可逆指纹与短 jti 前缀）。
#[derive(Debug, Clone)]
pub struct InflightMarker {
    pub attempt_id: String,
    pub generation: u64,
    pub fingerprint: String,
    pub trigger: String,
    pub started_at: i64,
    pub rt_jti_prefix: String,
}

#[derive(Debug, Clone)]
pub enum InflightMarkerState {
    Missing,
    Unavailable,
    Present(InflightMarker),
}

/// 「另一个刷新正在进行」与「IO 失败」必须分开：前者是正常并发（不写 owner 状态），
/// 后者是 fail closed（inflight_write_failed）。
#[derive(Debug)]
pub enum BeginInflightError {
    AlreadyExists,
    Io(io::Error),
}

pub(crate) fn inflight_dir(root: &Path) -> PathBuf {
    root.join("inflight")
}

fn marker_file_name(identity: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(identity.as_bytes());
    let mut out = String::with_capacity(20);
    for byte in digest.iter().take(8) {
        out.push_str(&format!("{byte:02x}"));
    }
    out.push_str(".json");
    out
}

pub(crate) fn marker_path_at(root: &Path, identity: &str) -> PathBuf {
    inflight_dir(root).join(marker_file_name(identity))
}

pub fn read_inflight_marker(identity: &str) -> InflightMarkerState {
    read_inflight_marker_at(&store_dir(), identity)
}

pub(crate) fn read_inflight_marker_at(root: &Path, identity: &str) -> InflightMarkerState {
    let path = marker_path_at(root, identity);
    match fs::read_to_string(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => InflightMarkerState::Missing,
        Err(_) => InflightMarkerState::Unavailable,
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(value) => parse_marker(&value)
                .map(InflightMarkerState::Present)
                .unwrap_or(InflightMarkerState::Unavailable),
            Err(_) => InflightMarkerState::Unavailable,
        },
    }
}

/// 原子创建 marker（create_new：已存在 => 另一个刷新正在进行，不覆盖）。
pub fn begin_inflight_marker(
    account: &Value,
    trigger: &str,
    generation: u64,
) -> Result<String, BeginInflightError> {
    let identity = account_key(account).ok_or_else(|| {
        BeginInflightError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "账号缺少 id/uid",
        ))
    })?;
    let root = store_dir();
    let dir = inflight_dir(&root);
    fs::create_dir_all(&dir).map_err(BeginInflightError::Io)?;
    let attempt_id = uuid::Uuid::new_v4().to_string();
    let payload = json!({
        "attemptId": attempt_id,
        "generation": generation,
        "fingerprint": fingerprint_of(account),
        "trigger": trigger,
        "startedAt": now_ms(),
        "rtJtiPrefix": rt_jti_prefix(account),
    });
    let text = serde_json::to_string(&payload).map_err(|error| {
        BeginInflightError::Io(io::Error::new(io::ErrorKind::InvalidData, error))
    })?;
    let path = marker_path_at(&root, &identity);
    match OpenOptions::new().create_new(true).write(true).open(&path) {
        Ok(mut file) => {
            file.write_all(text.as_bytes())
                .map_err(BeginInflightError::Io)?;
            Ok(attempt_id)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            Err(BeginInflightError::AlreadyExists)
        }
        Err(error) => Err(BeginInflightError::Io(error)),
    }
}

/// 只删除 attemptId 匹配的 marker（防误删另一个进程正在用的记录）。
/// 返回是否真的删除；失败只记日志（重启后闸门会按残留语义 fail closed）。
pub fn finish_inflight_marker(account: &Value, attempt_id: &str) {
    let Some(identity) = account_key(account) else {
        return;
    };
    let root = store_dir();
    let state = read_inflight_marker_at(&root, &identity);
    let InflightMarkerState::Present(marker) = state else {
        return;
    };
    if marker.attempt_id != attempt_id {
        return;
    }
    if let Err(error) = fs::remove_file(marker_path_at(&root, &identity)) {
        eprintln!("[credential-owner] 清除单次消费 marker 失败（下次闸门会对账）：{error}");
    }
}

/// 无条件清除该账号的 marker：只用于「结果已确定且旧代已被接管」的恢复路径
/// （落盘重试成功 / adopt / 交接 / OAuth）。正常请求收尾必须用
/// [`finish_inflight_marker`] 按 attemptId 删，避免删掉别人的记录。
pub fn remove_inflight_marker(account: &Value) {
    if let Some(identity) = account_key(account) {
        remove_inflight_marker_for_identity(&identity);
    }
}

/// 按账号身份无条件清除 marker（删除账号 / 恢复路径用；没有账号 Value 时也能清）。
pub fn remove_inflight_marker_for_identity(identity: &str) {
    let path = marker_path_at(&store_dir(), identity);
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => eprintln!("[credential-owner] 清除单次消费 marker 失败：{error}"),
    }
}

/// 当前 inflight marker 数（宿主快照 inflightCount）。
pub fn inflight_marker_count() -> usize {
    count_markers_in(&store_dir())
}

pub(crate) fn count_markers_in(root: &Path) -> usize {
    match fs::read_dir(inflight_dir(root)) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".json"))
            .count(),
        Err(_) => 0,
    }
}

/// 旧单文件格式的一次性迁移：把每条 attempt 落成 marker，再把旧文件改名归档。
pub(crate) fn migrate_legacy_inflight(root: &Path) {
    let legacy = root.join(REFRESH_INFLIGHT_FILE_NAME);
    let Ok(text) = fs::read_to_string(&legacy) else {
        return;
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return;
    };
    let Some(attempts) = value.get("attempts").and_then(Value::as_object) else {
        return;
    };
    let dir = inflight_dir(root);
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    for (identity, raw) in attempts {
        let path = marker_path_at(root, identity);
        let payload = json!({
            "attemptId": uuid::Uuid::new_v4().to_string(),
            "generation": raw.get("generation").and_then(Value::as_u64).unwrap_or(0),
            "fingerprint": raw.get("fingerprint").and_then(Value::as_str).unwrap_or_default(),
            "trigger": raw.get("trigger").and_then(Value::as_str).unwrap_or_default(),
            "startedAt": raw.get("startedAt").and_then(Value::as_i64).unwrap_or(0),
            "rtJtiPrefix": raw.get("rtJtiPrefix").and_then(Value::as_str).unwrap_or_default(),
        });
        let _ = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .and_then(|mut file| file.write_all(payload.to_string().as_bytes()));
    }
    let _ = fs::rename(
        &legacy,
        root.join(format!("{REFRESH_INFLIGHT_FILE_NAME}.migrated")),
    );
}

// ---------------------------------------------------------------------------
// 原子读改写（跨进程文件锁 + 进程内串行）
// ---------------------------------------------------------------------------

/// 首次把 v1 owner 文件改写成 v2 前留一份原文件备份（`credential-owner.json.bak-v1`）。
/// 备份目录不可写/不存在时静默跳过（诊断便利不阻断正常写入）。
fn backup_owner_v1_once(root: &Path) {
    let path = root.join(CREDENTIAL_OWNER_FILE_NAME);
    let backup = root.join(format!("{CREDENTIAL_OWNER_FILE_NAME}.bak-v1"));
    if backup.exists() {
        return;
    }
    let Ok(text) = fs::read_to_string(&path) else {
        return;
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return;
    };
    let has_slots = value
        .get("accounts")
        .and_then(Value::as_object)
        .is_some_and(|accounts| accounts.values().any(|entry| entry.get("slots").is_some()));
    if value.get("schemaVersion").and_then(Value::as_u64) == Some(1) && !has_slots {
        let _ = fs::write(&backup, text);
    }
}

/// 打开（必要时创建）跨进程锁文件并加锁；File 的 Drop 释放锁。
fn acquire_store_lock(root: &Path) -> io::Result<File> {
    let dir = root.join("locks");
    fs::create_dir_all(&dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(STORE_LOCK_FILE_NAME))?;
    lock.lock()?;
    Ok(lock)
}

/// owner 文件的读改写。文件缺失按空表处理（迁移期首次写入）；不可用则返回错误，
/// **不**用空表覆盖一份读不懂的现场（那是丢证据）。显式恢复入口（OAuth 重登 / 导入）
/// 走 recover_owner_file_on_write。
pub fn update_owner_file<F>(mutator: F) -> io::Result<()>
where
    F: FnOnce(&mut BTreeMap<String, OwnerRecord>),
{
    let _guard = crate::modules::locks::recover(&STORE_WRITE_LOCK);
    let root = store_dir();
    let lock = acquire_store_lock(&root)?;
    let mut accounts = match read_owner_file_at(&root) {
        OwnerFileState::Missing => BTreeMap::new(),
        OwnerFileState::Loaded(map) => map,
        OwnerFileState::Unavailable => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "凭据所有者状态文件无法解析，拒绝覆盖",
            ));
        }
    };
    mutator(&mut accounts);
    let text = serialize_owner_file(&accounts)?;
    backup_owner_v1_once(&root);
    let result = atomic_write(&root.join(CREDENTIAL_OWNER_FILE_NAME), &text);
    drop(lock);
    result
}

/// 显式恢复入口（OAuth 重登 / 本地 live 导入）：文件损坏时允许以新现场重建。
///
/// 为什么允许覆盖：owner 文件损坏后所有账号 fail closed，用户唯一的恢复路径就是
/// 「重新 OAuth 一次」；如果这条路径也因为文件损坏而失败，账号永远无法恢复。
/// 因此只有**用户显式动作**可以重建；刷新 / 闸门内部的自动迁移一律走
/// update_owner_file（损坏即拒绝）。
pub fn recover_owner_file_on_write<F>(mutator: F) -> io::Result<()>
where
    F: FnOnce(&mut BTreeMap<String, OwnerRecord>),
{
    let _guard = crate::modules::locks::recover(&STORE_WRITE_LOCK);
    let root = store_dir();
    let lock = acquire_store_lock(&root)?;
    let mut accounts = match read_owner_file_at(&root) {
        OwnerFileState::Loaded(map) => map,
        _ => BTreeMap::new(),
    };
    mutator(&mut accounts);
    let text = serialize_owner_file(&accounts)?;
    backup_owner_v1_once(&root);
    let result = atomic_write(&root.join(CREDENTIAL_OWNER_FILE_NAME), &text);
    drop(lock);
    result
}

// ---------------------------------------------------------------------------
// 闸门事件环
// ---------------------------------------------------------------------------

/// 一条闸门事件（固定 8 个字段，禁止 token/uid/email/路径）。
#[derive(Debug, Clone)]
pub struct GateEvent {
    pub ts: i64,
    pub account: Option<u32>,
    pub trigger: &'static str,
    pub decision: &'static str,
    pub reason: &'static str,
    pub owner: &'static str,
    pub role: &'static str,
    pub generation: u64,
}

/// 追加一条闸门事件（500 行环形，跨进程锁 + 原子替换）。写失败只记一行日志：
/// 证据缺失不能反过来改变闸门结论。
pub fn record_gate_event(event: GateEvent) {
    if let Err(error) = record_gate_event_at(&store_dir(), &event) {
        eprintln!("[credential-owner] 闸门事件写入失败（不影响本次判定）：{error}");
    }
}

pub(crate) fn record_gate_event_at(root: &Path, event: &GateEvent) -> io::Result<()> {
    // 守卫只做写入串行化，环形日志每次重新读盘，可以从中毒恢复。
    let _guard = crate::modules::locks::recover(&GATE_EVENTS_WRITE_LOCK);
    let dir = root.join("locks");
    fs::create_dir_all(&dir)?;
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(GATE_EVENTS_LOCK_FILE_NAME))?;
    lock_file.lock()?;

    let path = root.join(REFRESH_GATE_EVENTS_FILE_NAME);
    let line = serde_json::to_string(&json!({
        "ts": event.ts,
        "account": event.account,
        "trigger": event.trigger,
        "decision": event.decision,
        "reason": event.reason,
        "owner": event.owner,
        "role": event.role,
        "generation": event.generation,
    }))
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut lines = read_lines(&path)?;
    lines.push(line);
    if lines.len() > REFRESH_GATE_EVENTS_MAX_LINES {
        lines.drain(..lines.len() - REFRESH_GATE_EVENTS_MAX_LINES);
        return atomic_write(&path, &format!("{}\n", lines.join("\n")));
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(
        file,
        "{}",
        lines.last().map(String::as_str).unwrap_or_default()
    )
}

fn read_lines(path: &Path) -> io::Result<Vec<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(str::to_string)
            .collect()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

// ---------------------------------------------------------------------------
// 账号身份 / 指纹 / 行号
// ---------------------------------------------------------------------------

/// 账号稳定键：id 优先、回退 uid（与 refresh::account_identity / find_account 同口径）。
pub fn account_key(account: &Value) -> Option<String> {
    for key in ["id", "uid"] {
        if let Some(value) = account.get(key).and_then(Value::as_str) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// refresh token 的**明文**文本：信封 / 缺失 / 非字符串一律空串。
pub fn refresh_token_text(account: &Value) -> String {
    account
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or_default()
        .to_string()
}

/// sha256(refresh_token 明文) 的前 16 位小写 hex；无明文 RT 时为空串。
pub fn fingerprint_of(account: &Value) -> String {
    let token = refresh_token_text(account);
    if token.is_empty() {
        return String::new();
    }
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(token.as_bytes());
    let mut out = String::with_capacity(16);
    for byte in digest.iter().take(8) {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// refresh token 的 jti 前 8 位（仅诊断；无法解码则空串）。
pub fn rt_jti_prefix(account: &Value) -> String {
    let token = refresh_token_text(account);
    if token.is_empty() {
        return String::new();
    }
    crate::modules::refresh_audit::jti_prefix(&token).unwrap_or_default()
}

/// 账号在**当前账号库快照**里的 1 基行号（与刷新审计同一口径）。
pub fn account_row(identity: &str) -> Option<u32> {
    let accounts = crate::modules::account::load_accounts();
    let index = accounts
        .iter()
        .position(|account| account_key(account).as_deref() == Some(identity))?;
    u32::try_from(index + 1).ok()
}

/// 按账号身份 id 优先、uid 回退，在账号库中找到完整记录。
pub fn resolve_account(account: &Value) -> Option<Value> {
    let key = account_key(account)?;
    crate::modules::account::find_account(&key)
}

// ---------------------------------------------------------------------------
// 序列化
// ---------------------------------------------------------------------------

fn load_json_file<T, F>(root: &Path, file_name: &str, parse: F) -> T
where
    T: MissingOrUnavailable,
    F: FnOnce(&Value) -> Option<T>,
{
    let path = root.join(file_name);
    match fs::read_to_string(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => T::missing(),
        Err(_) => T::unavailable(),
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(value) => parse(&value).unwrap_or_else(T::unavailable),
            Err(_) => T::unavailable(),
        },
    }
}

trait MissingOrUnavailable: Sized {
    fn missing() -> Self;
    fn unavailable() -> Self;
}

impl MissingOrUnavailable for OwnerFileState {
    fn missing() -> Self {
        Self::Missing
    }
    fn unavailable() -> Self {
        Self::Unavailable
    }
}

fn parse_owner_file(value: &Value) -> Option<OwnerFileState> {
    let accounts = value.get("accounts")?.as_object()?;
    let mut map = BTreeMap::new();
    for (identity, raw) in accounts {
        let slots = match raw.get("slots") {
            Some(slots_value) => parse_account_slots(slots_value)?,
            None => {
                // v1 旧记录：按 legacy 字段映射到槽（读时惰性迁移，零写盘）。
                let owner_raw = raw.get("owner")?.as_str()?;
                let owner = OwnerState::parse(owner_raw)?;
                let holder = raw
                    .get("holder")
                    .and_then(Value::as_str)
                    .and_then(OwnerHolder::parse);
                AccountSlots::from_legacy(
                    owner,
                    holder,
                    raw.get("generation").and_then(Value::as_u64).unwrap_or(0),
                    raw.get("fingerprint")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    raw.get("rtJtiPrefix")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    raw.get("updatedAt").and_then(Value::as_i64).unwrap_or(0),
                    raw.get("updatedBy")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    raw.get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                )
            }
        };
        // 顶层字段一律以槽派生（ignore 文件里可能不一致的旧镜像，防手改/旧版本污染）。
        map.insert(identity.clone(), OwnerRecord::from_slots(slots));
    }
    Some(OwnerFileState::Loaded(map))
}

fn parse_account_slots(value: &Value) -> Option<AccountSlots> {
    let map = value.as_object()?;
    Some(AccountSlots {
        shift: parse_slot_record(map.get("shift"))?,
        workbuddy: parse_slot_record(map.get("workbuddy"))?,
        codebuddy_ide: parse_slot_record(map.get("codebuddy_ide"))?,
    })
}

fn parse_slot_record(value: Option<&Value>) -> Option<SlotRecord> {
    let Some(raw) = value else {
        // 缺键按 absent（同槽空）；slot 存在但结构非法 → 整个文件 Unavailable（fail closed）。
        return Some(SlotRecord::absent());
    };
    if raw.is_null() {
        return Some(SlotRecord::absent());
    }
    let state = SlotState::parse(raw.get("state")?.as_str()?)?;
    Some(SlotRecord {
        state,
        generation: raw.get("generation").and_then(Value::as_u64).unwrap_or(0),
        fingerprint: raw
            .get("fingerprint")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        rt_jti_prefix: raw
            .get("rtJtiPrefix")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        updated_at: raw.get("updatedAt").and_then(Value::as_i64).unwrap_or(0),
        updated_by: raw
            .get("updatedBy")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        reason: raw
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}

fn serialize_slot(slot: &SlotRecord) -> Value {
    json!({
        "state": slot.state.as_str(),
        "generation": slot.generation,
        "fingerprint": slot.fingerprint,
        "rtJtiPrefix": slot.rt_jti_prefix,
        "updatedAt": slot.updated_at,
        "updatedBy": slot.updated_by,
        "reason": slot.reason,
    })
}

fn serialize_owner_file(accounts: &BTreeMap<String, OwnerRecord>) -> io::Result<String> {
    let mut map = serde_json::Map::new();
    for (identity, record) in accounts {
        let mirror = record.slots.legacy_mirror();
        let mut entry = json!({
            // v2 唯一真相：按持有者分槽。
            "slots": {
                "shift": serialize_slot(&record.slots.shift),
                "workbuddy": serialize_slot(&record.slots.workbuddy),
                "codebuddy_ide": serialize_slot(&record.slots.codebuddy_ide),
            },
            // v1 兼容镜像（旧读者/旧前端只认这些键；v2 读取器只读 `slots`）。
            "owner": mirror.owner.as_str(),
            "generation": mirror.generation,
            "fingerprint": mirror.fingerprint,
            "updatedAt": mirror.updated_at,
            "updatedBy": mirror.updated_by,
            "reason": mirror.reason,
            "rtJtiPrefix": mirror.rt_jti_prefix,
        });
        if let Some(holder) = mirror.holder {
            entry["holder"] = json!(holder.as_str());
        }
        map.insert(identity.clone(), entry);
    }
    let payload = json!({"schemaVersion": OWNER_SCHEMA_VERSION, "accounts": Value::Object(map)});
    serde_json::to_string_pretty(&payload)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn parse_marker(value: &Value) -> Option<InflightMarker> {
    Some(InflightMarker {
        attempt_id: value.get("attemptId")?.as_str()?.to_string(),
        generation: value.get("generation").and_then(Value::as_u64).unwrap_or(0),
        fingerprint: value
            .get("fingerprint")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        trigger: value
            .get("trigger")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        started_at: value.get("startedAt").and_then(Value::as_i64).unwrap_or(0),
        rt_jti_prefix: value
            .get("rtJtiPrefix")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}
