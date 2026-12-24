//! 账号原位重登（R13 T1.4）：把一次成功的 OAuth 扫码结果写回**已存在**的账号记录。
//!
//! # 与「添加账号」的唯一区别
//!
//! 扫码流程、轮询、档位记忆全部复用 `oauth` 模块（`oauth_start_relogin` / `oauth_poll`）；
//! 本模块只负责**写回目标**：拿到 uid 后把新凭据替换到同一条记录上，不追加新记录、
//! 不改 `id` / `uid` / `createdAt`，也不清空本地展示字段（备注 / 标记 / 最近切换）。
//!
//! # 安全边界（本模块存在的主要理由）
//!
//! 扫码登录的本质是「谁扫谁登录」：用户在浏览器里可能登了**另一个**账号。把那个账号的
//! 凭据写进这条记录，等于把 B 的令牌挂到 A 的卡片上——切号时客户端以 B 的身份启动，
//! 而界面、积分与会话关联全都还认为是 A。因此两条校验是**拒写条件**，不是提示：
//!
//! 1. `uid` 必须逐字相等。任一侧缺失也拒绝：没有 uid 就没有可比对的身份，
//!    「猜一个最像的」正是本功能明确不做的事；
//! 2. 档位（`variant`）必须相等：国内版账号不能用国际版凭据覆盖，反之亦然。
//!
//! 任一条不成立 → 返回错误，账号库**一个字节都不写**（`relogin/tests.rs` 用「写入前后
//! 文件内容逐字节比较」把这个承诺钉住，而不是只看返回的错误文案）。
//!
//! # 锁
//!
//! 走既有的凭据写入路径：`auth_file::try_acquire_credential_write_lock()`
//! （`locks/credentials.lock`）→ 重读 `accounts.json` → 校验 → 原子写回。锁顺序见
//! `auth_file/sync.rs` 文件头；本模块只碰最外层那一把，持锁期间不再获取任何其它锁。
//!
//! **为什么不在发起扫码时持锁**：扫码可能持续几分钟（`OAUTH_TIMEOUT_SECONDS`），全程持锁
//! 会把切号与令牌刷新一起挡在门外——那正是文件头里「切号侧只覆盖几毫秒」的取舍。这里只
//! 需要「手上的目标记录没有被别的写入换掉」，所以重读放进锁内、校验用锁内读到的那一份。
//!
//! # 与官方客户端的关系
//!
//! 原位重登先把新代凭据写回本工具自己的账号库（不关闭客户端、只改账号库）。写回成功后
//! 若档位对应的 CodeBuddy IDE 此刻正登录着**同一个账号**，再走 `ide_sync` 把新代同步
//! 写进 IDE 并把所有者改记 `official_client`（`holder=codebuddy_ide`）：IDE 运行中会先
//! 关停、写完再拉起；不是同一账号则完全不动 IDE（owner 保持 `shift`）。

use serde_json::{json, Value};
use std::path::Path;

use crate::modules::account::{
    account_meta, get_str, load_accounts_at, save_accounts_at, variant_of,
};
use crate::modules::auth_file;
use crate::modules::config::{accounts_file, now_ms};
use crate::modules::refresh;

mod ide_sync;
pub(crate) use ide_sync::sync_relogin_credentials_to_ide;

/// 整代替换的凭据 / 官方资料字段：**取新登录结果里的值**（缺失则从记录里删掉）。
///
/// `credentialSource` 也在其中：扫码得到的凭据是独立会话（`CredentialSource::Oauth`），
/// 覆盖一条 `local` / `import` 来源的记录后，刷新侧必须按新来源判定，否则会出现
/// 「刚扫码重登，刷新却按本机导入对待」的分裂。
const CREDENTIAL_FIELDS: [&str; 9] = [
    "access_token",
    "refresh_token",
    "token_type",
    "domain",
    "expiresAt",
    "refreshExpiresAt",
    "auth_raw",
    "profile_raw",
    "credentialSource",
];

/// 官方展示字段：新结果给出可读标量时才覆盖（`null` / 信封对象一律保留原值）。
///
/// 为什么不整代替换：这些字段可能是官方下发的加密信封（WorkBuddy 5.6），`null` 覆盖会把
/// 卡片上的名字变成空白；而「没有新资料」本来就不该抹掉已有资料。
const OFFICIAL_DISPLAY_FIELDS: [&str; 4] = ["nickname", "email", "enterpriseName", "enterpriseId"];

/// 写回成功后必须**删键**清除的认证状态字段。
///
/// 三组一起清：
/// - `needs_relogin*`：本次登录就是它要求的动作，标记必须消失，否则卡片继续显示「需重新登录」；
/// - `refresh_failed_at` / `refresh_failed_reason`：暂时失败 / 落盘失败的诊断字段
///   （后者会被 [`account_meta`] 以 `refreshFailureReason` 透出，见 R13 T1.4）；
/// - `needs_relogin_checked_at`：复核冷却起点。`refresh::clear_relogin_marker` 不清它
///   （标记没了就没人读冷却），但这里一并清掉：重登是比「续期成功」更强的事件，
///   留一个孤立的复核时间戳只会在下次失败时让退避阶梯莫名其妙地跳一档。
const CLEARED_FIELDS: [&str; 8] = [
    "needs_relogin",
    "needs_relogin_reason",
    "needs_relogin_since",
    "needs_relogin_fail_count",
    "needs_relogin_last_result",
    "needs_relogin_checked_at",
    "refresh_failed_at",
    "refresh_failed_reason",
];

/// 重登成功后写回的「最近一次成功续期时刻」字段名。
///
/// 与 `refresh::refresh_account_token` 的成功路径（`refresh.rs` 里 `account["refreshedAt"]
/// = json!(now_ms())`）**同一语义**：本工具最后一次拿到可用凭据的时刻。
///
/// # 为什么必须在这里也写一次（Q27）
///
/// 以前只清 `needs_relogin*`、不动 `refreshedAt`，于是刚重登完的账号在卡片上被算成
/// 「已 66 小时未续期」（甚至更久）——徽标按旧时间戳走，用户看到的是「我明明刚登录过」。
/// 他唯一的出路是再点一次「刷新全部账号积分并签到」：那条路径真的续期一次、顺带把
/// 时间戳推到当下，于是看起来「点一下才好」。重登本身就是比续期更强的事件（换了一整代
/// 凭据），时间戳必须跟着走。
const REFRESHED_AT_FIELD: &str = "refreshedAt";

/// 原位重登的写回：校验 UID / 档位后，用 `collected` 的凭据替换 `target_account_id`
/// 这条记录，返回更新后的账号元信息。
///
/// `target_account_id` 接受账号库里的 `id`（前端用的是它）；也接受 `uid`，与
/// `account::find_account` 的查找口径一致，便于脚本与诊断入口复用。
///
/// 错误一律面向用户可读，且**都不写盘**：
/// - 抢不到凭据写入锁（`credentials.lock`）→ 直接失败，不等待、不降级（与刷新侧同一决策）；
/// - 目标账号不存在（已被删除）；
/// - 登录的账号与原账号不同 / 档位不同 / 任一侧缺 uid。
pub fn apply_relogin(target_account_id: &str, collected: &Value) -> Result<Value, String> {
    // 覆盖前记录账号库旧 token 指纹：重登后只清「与该指纹同一 family」的旧客户端快照，
    // 不误删另一客户端自己的独立授权快照（Phase 1 分槽）。
    let previous_fingerprint = crate::modules::account::find_account(target_account_id)
        .map(|account| crate::modules::credential_owner::credential_fingerprint_of(&account))
        .unwrap_or_default();
    // 凭据写入互斥：覆盖「重读 → 校验 → 写回」这三步。抢不到立即失败（不等待、不重试），
    // 且此时一个字节都没写——与 `auth_file/sync.rs` 文件头的产品决策一致。
    let lock = auth_file::try_acquire_credential_write_lock()?;
    let saved = apply_relogin_at(&accounts_file(), target_account_id, collected)?;
    // 盘上已经是全新一代：上一次刷新「拿到但没落盘」的缓存彻底过时，清掉它。
    refresh::discard_pending_credentials(&saved);
    // 锁序硬约束（AGENTS.md 第 4 节）：credentials.lock 持锁期间不得再取任何其它锁。
    // 所有权状态写入会取 credential-owner.lock，因此必须先释放凭据锁再写 owner；
    // 写 owner 失败时凭据已落盘，按 fail-closed 返回错误（下一次闸门会阻断）。
    drop(lock);
    // 扫码重登 = **新的授权 family**：这是唯一允许清除「已确认吊销」粘性状态的路径。
    // 所有权状态写不进去时绝不能假装成功：下一次 gate 会按 owner_state_unavailable /
    // unknown fail closed，但错误必须让用户看见（凭据已经写回，可重试本操作或先修目录权限）。
    if let Err(error) = crate::modules::credential_owner::note_oauth_relogin_replacing(
        &saved,
        Some(previous_fingerprint.as_str()),
    ) {
        return Err(format!(
            "重新登录已写入最新凭据，但续期所有权状态写入失败（后续续期会被闸门暂停）：{error}"
        ));
    }
    // 该账号正是 CodeBuddy IDE 当前登录账号时，把新代同步写回 IDE 并记 owner=official_client。
    // 失败只在内部记日志，不把已经成功落库的重登判失败。
    let _ = ide_sync::sync_relogin_credentials_to_ide(&saved);
    Ok(account_meta(&saved))
}

/// [`apply_relogin`] 的可测实现：账号库路径由调用方注入，**不取锁**。
///
/// 调用方必须已经持有 `credentials.lock`（生产入口就是 [`apply_relogin`]）。把 IO 与锁
/// 拆开是为了让单测能对着临时文件断言「拒写时文件逐字节不变」，而不必去动进程级
/// `WB_SHIFT_HOME`（那会让整个测试套件串行）。
fn apply_relogin_at(
    accounts_path: &Path,
    target_account_id: &str,
    collected: &Value,
) -> Result<Value, String> {
    apply_relogin_at_with_now(accounts_path, target_account_id, collected, now_ms())
}

/// [`apply_relogin_at`] + 可注入的「当前时刻」（单测钉住写回的 `refreshedAt`）。
fn apply_relogin_at_with_now(
    accounts_path: &Path,
    target_account_id: &str,
    collected: &Value,
    refreshed_at: i64,
) -> Result<Value, String> {
    let collected_uid = get_str(collected, "uid")
        .ok_or_else(|| "登录结果里没有账号 UID，无法确认是同一个账号，未覆盖".to_string())?;
    let mut accounts = load_accounts_at(accounts_path);
    let index = accounts
        .iter()
        .position(|account| {
            get_str(account, "id").as_deref() == Some(target_account_id)
                || get_str(account, "uid").as_deref() == Some(target_account_id)
        })
        .ok_or_else(|| "要重登的账号不存在（可能已被删除），新凭据已丢弃".to_string())?;

    let target = accounts[index].clone();
    verify_same_account(&target, collected, &collected_uid)?;

    let next = build_relogin_record(&target, collected, refreshed_at)?;
    accounts[index] = next.clone();
    save_accounts_at(accounts_path, &accounts)
        .map_err(|error| format!("新凭据写入账号库失败：{error}"))?;
    Ok(next)
}

/// 身份校验：UID 与档位都必须与目标记录一致，否则拒写。
///
/// 两条都**先比 UID 再比档位**：UID 不一致是最严重的情况（另一个账号的凭据），
/// 报错要明确指出没覆盖；同一账号跨档位登录则给出档位名，便于用户判断是不是点错了档位。
fn verify_same_account(
    target: &Value,
    collected: &Value,
    collected_uid: &str,
) -> Result<(), String> {
    let target_uid = get_str(target, "uid").ok_or_else(|| {
        "原账号记录里没有 UID，无法校验是否同一账号，未覆盖（请删除该记录后重新扫码添加）"
            .to_string()
    })?;
    if target_uid != collected_uid {
        return Err(format!(
            "登录的账号与原账号不同（原账号 UID {target_uid}，本次登录 UID {collected_uid}），\
             未覆盖：账号库与凭据都没有改动"
        ));
    }
    let target_variant = variant_of(target);
    let collected_variant = variant_of(collected);
    if target_variant != collected_variant {
        return Err(format!(
            "登录的档位（{}）与原账号（{}）不同，未覆盖：请在本档位的账号卡片上重新登录",
            collected_variant.label(),
            target_variant.label()
        ));
    }
    Ok(())
}

/// 用新登录结果构造写回记录：**以目标记录为基底**，只替换凭据与官方资料，清认证标记，
/// 并把 `refreshedAt` 推到本次登录时刻。
///
/// 以目标记录为基底（而不是用 `collected` 重建）是有意的：本地字段（备注 / 标记 /
/// 最近切换 / 显示偏好）不在 `collected` 里，重建等于把它们全冲掉——这正是
/// `LOCAL_ACCOUNT_FIELDS` 要防的那类事故。
///
/// `refreshed_at` 由调用方给（生产路径是 [`now_ms`]）：写盘记录与返回给前端的 meta 必须是
/// **同一个**时刻，卡片上的「已 N 小时未续期」才不会再按上一代凭据的旧时间戳计算。
fn build_relogin_record(
    target: &Value,
    collected: &Value,
    refreshed_at: i64,
) -> Result<Value, String> {
    let mut next = target.clone();
    let object = next
        .as_object_mut()
        .ok_or_else(|| "账号记录损坏（不是 JSON 对象），未覆盖".to_string())?;

    for key in CREDENTIAL_FIELDS {
        match collected.get(key) {
            Some(value) => {
                object.insert(key.to_string(), value.clone());
            }
            // 新结果没有这一项 = 本次登录没拿到它，不能留着上一代的旧值冒充新凭据。
            None => {
                object.remove(key);
            }
        }
    }

    for key in OFFICIAL_DISPLAY_FIELDS {
        // 只接受可读的标量：`null` 与加密信封都保留原值（见 `OFFICIAL_DISPLAY_FIELDS` 注释）。
        if let Some(value) = collected.get(key) {
            if !value.is_null() {
                object.insert(key.to_string(), value.clone());
            }
        }
    }

    for key in CLEARED_FIELDS {
        object.remove(key);
    }
    // 最后写：即使目标记录里有旧的 `refreshedAt`，也必须被本次登录时刻覆盖（见常量注释）。
    object.insert(REFRESHED_AT_FIELD.to_string(), json!(refreshed_at));
    Ok(next)
}

/// 账号库读写的**整体**单元测试：拒写、保号、清标记与本地字段保留。
#[cfg(test)]
mod tests;
