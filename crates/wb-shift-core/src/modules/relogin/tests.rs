//! 原位重登的写回单测：UID / 档位拒写、保号、清标记、本地字段保留。
//!
//! 全部走 `apply_relogin_at`（注入临时账号库路径、不取锁）：要断言的是「写盘结果」，
//! 不是「谁持着锁」。锁本身由 `auth_file/sync.rs` 的既有用例覆盖。

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use super::*;

/// 临时账号库：目录随用例结束删除，路径直接给 `apply_relogin_at`。
struct SandboxStore {
    root: PathBuf,
}

impl SandboxStore {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "workbuddy-shift-relogin-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).expect("创建沙箱目录");
        Self { root }
    }

    /// 账号库路径（文件名与生产一致：`accounts.json`）。
    fn accounts_path(&self) -> PathBuf {
        self.root.join("accounts.json")
    }

    /// 写入初始账号库。
    fn seed(&self, accounts: &Value) {
        std::fs::write(
            self.accounts_path(),
            serde_json::to_string_pretty(accounts).expect("序列化初始账号库"),
        )
        .expect("写入初始账号库");
    }

    /// 读回账号库（解析后的 JSON）。
    fn read(&self) -> Value {
        let text = std::fs::read_to_string(self.accounts_path()).expect("读回账号库");
        serde_json::from_str(&text).expect("账号库必须是合法 JSON")
    }

    /// 账号库的**原始字节**：拒写断言必须比字节，不能只比解析后的结构。
    fn raw(&self) -> Vec<u8> {
        std::fs::read(self.accounts_path()).expect("读回账号库原始字节")
    }

    fn len(&self) -> usize {
        self.read().as_array().map(Vec::len).unwrap_or_default()
    }

    fn account(&self, id: &str) -> Value {
        self.read()
            .as_array()
            .and_then(|accounts| {
                accounts
                    .iter()
                    .find(|account| account.get("id").and_then(Value::as_str) == Some(id))
                    .cloned()
            })
            .expect("账号必须存在")
    }
}

impl Drop for SandboxStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// 一条「国内版、带标记、带本地字段」的历史记录。
fn existing_account() -> Value {
    json!({
        "id": "id-a",
        "uid": "uid-a",
        "nickname": "老昵称",
        "email": "a***@example.com",
        "enterpriseName": "示例企业",
        "access_token": "old-access",
        "refresh_token": "old-refresh",
        "token_type": "Bearer",
        "domain": "www.codebuddy.cn",
        "variant": "cn",
        "expiresAt": 1_700_000_000_000i64,
        "refreshExpiresAt": 1_800_000_000_000i64,
        "createdAt": 1_690_000_000_000i64,
        "notes": "历史遗留键也要原样保留",
        "note": "我的备注",
        "mark": {"text": "主力", "color": "info", "createdAt": 1_690_000_100_000i64, "expiresAt": null},
        "lastUsedAt": 1_690_000_200_000i64,
        "lastUsedClient": "workbuddy",
        "credentialSource": "local",
        "needs_relogin": true,
        "needs_relogin_reason": "续期被拒（code=12153）",
        "needs_relogin_since": 1_690_000_300_000i64,
        "needs_relogin_fail_count": 3,
        "needs_relogin_last_result": "revoked",
        "needs_relogin_checked_at": 1_690_000_400_000i64,
        "refresh_failed_at": 1_690_000_500_000i64,
        "refresh_failed_reason": "续期暂时失败（code=-1）",
        "auth_raw": {"old": true},
        "profile_raw": {"old": true},
    })
}

/// 一次成功扫码得到的「同一个账号」的凭据（与 `oauth::oauth_poll` 的镜头一致）。
fn collected_same_account() -> Value {
    json!({
        "id": "id-from-oauth",
        "uid": "uid-a",
        "nickname": "新昵称",
        "email": "a@example.com",
        "enterpriseName": null,
        "enterpriseId": null,
        "access_token": "new-access",
        "refresh_token": "new-refresh",
        "token_type": "Bearer",
        "domain": "www.codebuddy.cn",
        "variant": "cn",
        "credentialSource": "oauth",
        "expiresAt": 1_900_000_000_000i64,
        "refreshExpiresAt": 2_000_000_000_000i64,
        "auth_raw": {"new": true},
        "profile_raw": {"new": true},
        "createdAt": 1_699_999_999_000i64,
    })
}

fn store_with_single_account() -> (SandboxStore, PathBuf) {
    let store = SandboxStore::new();
    store.seed(&json!([existing_account(), {"id": "id-b", "uid": "uid-b", "variant": "cn"}]));
    let path = store.accounts_path();
    (store, path)
}

// ---------------------------------------------------------------------------
// 拒写：UID 不一致 / 档位不一致 / 缺 UID
// ---------------------------------------------------------------------------

/// 验收 1（本项最重要的安全边界）：登录的是**另一个**账号 → 报错，账号库一字节不变、
/// 不新增记录。
#[test]
fn uid_mismatch_is_refused_without_touching_the_account_file() {
    let (store, path) = store_with_single_account();
    let before = store.raw();
    let before_len = store.len();

    let mut collected = collected_same_account();
    collected["uid"] = json!("uid-other");

    let error = apply_relogin_at(&path, "id-a", &collected).expect_err("UID 不一致必须拒写");

    assert!(
        error.contains("与原账号不同") && error.contains("未覆盖"),
        "错误必须说清「不是同一个账号、没有覆盖」，实际：{error}"
    );
    assert_eq!(store.raw(), before, "拒写时账号库必须逐字节不变");
    assert_eq!(store.len(), before_len, "拒写时不得新增或删除记录");
    assert_eq!(store.account("id-a")["access_token"], "old-access");
    assert!(
        store.account("id-a").get("needs_relogin").is_some(),
        "拒写不得顺手清掉标记"
    );
}

/// 验收 2：档位不一致（国内版记录 + 国际版登录结果）→ 拒写。
#[test]
fn variant_mismatch_is_refused_without_touching_the_account_file() {
    let (store, path) = store_with_single_account();
    let before = store.raw();

    let mut collected = collected_same_account();
    collected["variant"] = json!("ai");
    collected["domain"] = json!("www.workbuddy.ai");

    let error = apply_relogin_at(&path, "id-a", &collected).expect_err("档位不一致必须拒写");

    assert!(
        error.contains("档位") && error.contains("未覆盖"),
        "错误必须指出档位不一致，实际：{error}"
    );
    assert_eq!(store.raw(), before, "拒写时账号库必须逐字节不变");
    assert_eq!(store.account("id-a")["access_token"], "old-access");
}

/// 登录结果里没有 UID：无法证明是同一账号 → 拒写（不允许「猜」）。
#[test]
fn collected_without_uid_is_refused() {
    let (store, path) = store_with_single_account();
    let before = store.raw();
    let mut collected = collected_same_account();
    collected.as_object_mut().expect("对象").remove("uid");

    let error = apply_relogin_at(&path, "id-a", &collected).expect_err("缺 UID 必须拒写");

    assert!(error.contains("没有账号 UID"), "实际：{error}");
    assert_eq!(store.raw(), before);
}

/// 原记录没有 UID：同样无法校验 → 拒写（并给出可操作的恢复路径）。
#[test]
fn target_without_uid_is_refused() {
    let store = SandboxStore::new();
    store.seed(&json!([{"id": "id-a", "access_token": "old-access", "variant": "cn"}]));
    let path = store.accounts_path();
    let before = store.raw();

    let error =
        apply_relogin_at(&path, "id-a", &collected_same_account()).expect_err("缺 uid 必须拒写");

    assert!(error.contains("没有 UID"), "实际：{error}");
    assert_eq!(store.raw(), before);
}

/// 目标账号已被删除：报错且不追加任何记录（绝不「找不到就新建」）。
#[test]
fn unknown_target_is_refused_and_appends_nothing() {
    let (store, path) = store_with_single_account();
    let before = store.raw();
    let before_len = store.len();

    let error = apply_relogin_at(&path, "id-missing", &collected_same_account())
        .expect_err("目标不存在必须报错");

    assert!(error.contains("不存在"), "实际：{error}");
    assert_eq!(store.len(), before_len, "不得因为找不到就追加记录");
    assert_eq!(store.raw(), before);
}

// ---------------------------------------------------------------------------
// 成功路径
// ---------------------------------------------------------------------------

/// 验收 3：同 uid + 同档位 → 凭据被替换、标记清空、本地字段保留、账号条数不变。
#[test]
fn same_account_relogin_replaces_credentials_and_clears_markers() {
    let (store, path) = store_with_single_account();
    let before_len = store.len();

    let record =
        apply_relogin_at(&path, "id-a", &collected_same_account()).expect("同账号必须写回");

    // ① 一条记录被就地更新，没有新增。
    assert_eq!(store.len(), before_len, "原位重登不得新增账号记录");
    let saved = store.account("id-a");

    // ② 凭据整代替换。
    assert_eq!(saved["access_token"], "new-access");
    assert_eq!(saved["refresh_token"], "new-refresh");
    assert_eq!(saved["expiresAt"], 1_900_000_000_000i64);
    assert_eq!(saved["refreshExpiresAt"], 2_000_000_000_000i64);
    assert_eq!(saved["domain"], "www.codebuddy.cn");
    assert_eq!(saved["variant"], "cn", "档位不得被改写");
    // 扫码所得是独立会话：来源必须回到 oauth，刷新侧据此判定可刷新。
    assert_eq!(saved["credentialSource"], "oauth");

    // ③ 认证状态字段全部消失（三组一起清）。
    for key in CLEARED_FIELDS {
        assert!(
            saved.get(key).is_none(),
            "写回成功后必须删键清除 {key}，实际仍存在：{:?}",
            saved.get(key)
        );
    }

    // ④ 身份与本地字段一个都不许动。
    assert_eq!(
        saved["id"], "id-a",
        "本地稳定 id 不得换成 OAuth 结果里的 id"
    );
    assert_eq!(saved["uid"], "uid-a");
    assert_eq!(saved["createdAt"], 1_690_000_000_000i64);
    assert_eq!(saved["note"], "我的备注");
    assert_eq!(saved["mark"]["text"], "主力");
    assert_eq!(saved["lastUsedAt"], 1_690_000_200_000i64);
    assert_eq!(saved["lastUsedClient"], "workbuddy");
    assert_eq!(saved["notes"], "历史遗留键也要原样保留");

    // ⑤ 官方展示字段按新资料更新；`null` 不覆盖已有值（企业名保留）。
    assert_eq!(saved["nickname"], "新昵称");
    assert_eq!(saved["email"], "a@example.com");
    assert_eq!(
        saved["enterpriseName"], "示例企业",
        "null 不得抹掉已有企业名"
    );

    // ⑥ 写回后的记录经 `account_meta` 投影：不再显示需重新登录，也不再带失败原因。
    let meta = account_meta(&record);
    assert_eq!(meta["id"], "id-a");
    assert_eq!(meta["needsRelogin"], false);
    assert!(
        meta.get("refreshFailureReason").is_none(),
        "写回成功后 meta 不得再带失败原因"
    );
}

/// Q27：重登成功必须把 `refreshedAt` 推到**本次登录时刻**，与续期成功路径同一语义。
///
/// 只清 `needs_relogin*` 而不动 `refreshedAt` 的后果，就是用户实测的那句「已 66 小时未续期」：
/// 卡片按上一代凭据的旧时间戳算徽标，刚登录完也显示成很久没续期，用户只能再点一次全量刷新
/// （那条路径会真的续期一次、顺带把时间戳推上去）。
///
/// 注入的 `now` 让断言可钉：写盘记录与返回给前端的 meta 必须是**同一个**时刻，
/// 旧的 `refreshedAt` 一个字节都不能残留。
#[test]
fn relogin_stamps_refreshed_at_with_the_injected_now() {
    let store = SandboxStore::new();
    let mut stale = existing_account();
    // 上一代凭据的续期时刻（66 小时前的量级），必须被覆盖。
    stale["refreshedAt"] = json!(1_600_000_000_000i64);
    store.seed(&json!([stale]));
    let path = store.accounts_path();
    let now = 1_799_999_000_000i64;

    let record = apply_relogin_at_with_now(&path, "id-a", &collected_same_account(), now)
        .expect("同账号必须写回");

    // ① 写盘记录的时间戳是本次登录时刻，不是旧值。
    let saved = store.account("id-a");
    assert_eq!(
        saved["refreshedAt"],
        json!(now),
        "重登成功后 refreshedAt 必须是本次登录时刻（否则卡片继续显示「已 N 小时未续期」）"
    );
    assert_ne!(saved["refreshedAt"], json!(1_600_000_000_000i64));

    // ② 返回给前端的 meta 与写盘记录同一时刻（前端据它重算徽标）。
    assert_eq!(record["refreshedAt"], json!(now));
    let meta = account_meta(&record);
    assert_eq!(meta["refreshedAt"], json!(now));
    assert_eq!(meta["needsRelogin"], false);

    // ③ 认证状态字段仍然全部清空（本次改动不得把它们写回来）。
    for key in CLEARED_FIELDS {
        assert!(
            saved.get(key).is_none(),
            "写回成功后必须删键清除 {key}，实际仍存在：{:?}",
            saved.get(key)
        );
        assert!(
            meta.get(key).is_none(),
            "meta 不得再带 {key}：{:?}",
            meta.get(key)
        );
    }
    assert!(
        meta.get("refreshFailureReason").is_none(),
        "清掉 refresh_failed_* 后 meta 不得再带失败原因"
    );

    // ④ 凭据仍是这一代的（时间戳更新不得影响凭据替换）。
    assert_eq!(saved["access_token"], "new-access");
    assert_eq!(saved["credentialSource"], "oauth");
}

/// 重登路径也适用：没有旧 `refreshedAt` 的记录（老账号库）同样补上这一字段。
#[test]
fn relogin_adds_refreshed_at_when_the_record_never_had_one() {
    let (store, path) = store_with_single_account();
    let now = 1_799_999_500_000i64;
    assert!(
        store.account("id-a").get("refreshedAt").is_none(),
        "用例前提：初始记录没有 refreshedAt"
    );

    apply_relogin_at_with_now(&path, "id-a", &collected_same_account(), now)
        .expect("同账号必须写回");

    assert_eq!(store.account("id-a")["refreshedAt"], json!(now));
}

/// 按 uid 定位（与 `account::find_account` 同口径）：脚本 / 诊断入口传 uid 也能命中同一条。
#[test]
fn target_may_be_located_by_uid() {
    let (store, path) = store_with_single_account();

    apply_relogin_at(&path, "uid-a", &collected_same_account()).expect("按 uid 必须能定位");

    assert_eq!(store.len(), 2, "不得新增记录");
    assert_eq!(store.account("id-a")["access_token"], "new-access");
}

/// 新凭据里缺失的凭据键必须**删掉**，不能留着上一代的旧值冒充新凭据。
#[test]
fn credentials_absent_from_result_are_removed() {
    let (store, path) = store_with_single_account();
    let mut collected = collected_same_account();
    let object = collected.as_object_mut().expect("对象");
    object.remove("refresh_token");
    object.remove("refreshExpiresAt");

    apply_relogin_at(&path, "id-a", &collected).expect("缺可选凭据也要写回");

    let saved = store.account("id-a");
    assert!(
        saved.get("refresh_token").is_none(),
        "新结果没有 refresh_token 时不得保留旧值"
    );
    assert!(saved.get("refreshExpiresAt").is_none());
    assert_eq!(saved["access_token"], "new-access");
}

// ---------------------------------------------------------------------------
// `account_meta` 的失败原因字段（R13 T1.4 A）
// ---------------------------------------------------------------------------

/// 有原因 → 序列化后出现 `refreshFailureReason`；无原因 → 该键**不出现**。
///
/// 断言走 `serde_json::to_value`（`Value` 本身没有「键是否存在」以外的语义，而
/// `meta.get(..).is_none()` 与 `null` 无法区分时最容易写错）：这里要求键真的不存在。
#[test]
fn account_meta_carries_failure_reason_only_when_present() {
    let with_reason = account_meta(&json!({
        "id": "id-a",
        "uid": "uid-a",
        "refresh_failed_at": 1_700_000_000_000i64,
        "refresh_failed_reason": "续期成功但账号库写入失败（磁盘空间不足），本次新凭据已保留在内存，稍后自动重试",
    }));
    let text = serde_json::to_string(&with_reason).expect("meta 必须可序列化");
    assert!(
        text.contains("\"refreshFailureReason\""),
        "有失败原因时序列化结果必须出现该键：{text}"
    );
    assert_eq!(
        with_reason["refreshFailureReason"],
        "续期成功但账号库写入失败（磁盘空间不足），本次新凭据已保留在内存，稍后自动重试"
    );

    let without_reason = account_meta(&json!({"id": "id-b", "uid": "uid-b"}));
    let text = serde_json::to_string(&without_reason).expect("meta 必须可序列化");
    assert!(
        !text.contains("refreshFailureReason"),
        "没有失败原因时该键不得出现（也不得下发 null）：{text}"
    );

    // 空串按「没有原因」处理，与 `get_str` 的空值语义一致。
    let blank = account_meta(&json!({"id": "id-c", "refresh_failed_reason": "   "}));
    assert!(!serde_json::to_string(&blank)
        .expect("meta 必须可序列化")
        .contains("refreshFailureReason"));
}

/// 拒写路径上的错误文案必须能让用户看懂「下一步做什么」，而不是只给一个技术短语。
#[test]
fn refusal_messages_are_actionable() {
    let (store, path) = store_with_single_account();
    let mut collected = collected_same_account();
    collected["uid"] = json!("uid-other");

    let error = apply_relogin_at(&path, "id-a", &collected).expect_err("必须拒写");
    assert!(error.contains("账号库与凭据都没有改动"), "实际：{error}");
    // 空 store 之外的分支：档位提示要指向「在本档位卡片上重登」。
    let mut cross_variant = collected_same_account();
    cross_variant["variant"] = json!("ai");
    let error = apply_relogin_at(&path, "id-a", &cross_variant).expect_err("必须拒写");
    assert!(
        error.contains("国内版") || error.contains("国际版"),
        "实际：{error}"
    );
    assert_eq!(store.len(), 2);
}

/// 生产入口的错误路径：账号库路径来自 `accounts_file()`，这里只断言「参数为空时立刻失败」
/// 不触碰任何文件（避免用例碰到真实账号库）。
#[test]
fn empty_target_id_is_rejected_before_any_io() {
    let store = SandboxStore::new();
    let path: &Path = &store.accounts_path();
    // 空 id 不会匹配任何记录：返回「不存在」，且不会创建账号库文件。
    let error = apply_relogin_at(path, "", &collected_same_account()).expect_err("必须报错");
    assert!(error.contains("不存在"), "实际：{error}");
    assert!(
        !path.exists(),
        "读不到账号库时也不得凭空创建文件（load 失败按空列表处理，写回才会落盘）"
    );
}

mod ide_sync;
