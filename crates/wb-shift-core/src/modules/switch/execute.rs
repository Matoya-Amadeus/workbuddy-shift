//! 执行切换：switch_account 生命周期编排。
//!
//! # 凭据写入的互斥（issue #202）
//!
//! 切换在开头读一份账号快照，直到最后才把它写进官方认证文件——中间隔着关进程与
//! 恢复/复制/同步会话（最坏数分钟）。这段窗口里如果有一次令牌刷新落盘，快照就变成了
//! 旧令牌，写回去等于**静默写坏凭据**（WorkBuddy 一启动就掉线，切换还返回成功）。
//!
//! 因此写回只走 `auth_file::write_back_credentials`：它与令牌刷新共用同一把跨进程锁
//! （`locks/credentials.lock`），并在锁内重读账号库与官方文件、校验快照没有被磁盘超越。
//! 锁顺序见 `auth_file/sync.rs` 的文件头：本锁最外层，持锁期间不再获取任何其它锁。

use super::plan::*;
use super::*;
use crate::modules::automation_sync;
use crate::modules::runtime_marker;
use crate::modules::update::APP_VERSION;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

/// 阻断分支的统一提示：引导到「设置 → 未完成的写入」，并区分可直接结束与需人工处理。
const PENDING_WRITES_HINT: &str =
    "请在「设置 → 未完成的写入」处理；未写入任何内容的记录可直接结束，正文已写入或归属异常的需人工处理";

/// ISS-06 运行标记作用域守卫：离开作用域（正常返回 / 阻断错误返回 / 展开 unwind）时删除标记。
///
/// 与会话侧的守卫同口径：绑定在栈上，不依赖 future 存活；标记写入 / 清理失败都只记日志，
/// 不中断切换、不改变既有错误文案。切号内部走的复制 / 同步入口各自维护自己的标记，
/// 守卫不在此做跨模块共享（与 `locks` helper 各组件一份的既有约定一致）。
///
/// 标记家目录取操作存储根的父目录（生产即 `home_dir()`，单测即临时根），不读进程级
/// `WB_SHIFT_HOME`：并行单测之间互不串扰。
pub(in crate::modules::switch) struct OperationMarker {
    home: Option<PathBuf>,
    active: bool,
}

impl OperationMarker {
    pub(in crate::modules::switch) fn begin(
        operation: &str,
        account_ref: Option<&str>,
        session_ids: &[String],
        home: Option<&Path>,
    ) -> Self {
        match runtime_marker::begin(operation, account_ref, session_ids, Some(APP_VERSION), home) {
            Ok(()) => Self {
                home: home.map(PathBuf::from),
                active: true,
            },
            Err(error) => {
                eprintln!("[runtime-marker] 写入运行标记失败（不影响本次操作）：{error}");
                Self {
                    home: home.map(PathBuf::from),
                    active: false,
                }
            }
        }
    }
}

impl Drop for OperationMarker {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        if let Err(error) = runtime_marker::finish(self.home.as_deref()) {
            eprintln!("[runtime-marker] 清理运行标记失败（不影响本次操作）：{error}");
        }
    }
}

/// 测试专用：阻断回滚触发的启动次数。
#[cfg(test)]
static ROLLBACK_LAUNCH_CALLS: AtomicUsize = AtomicUsize::new(0);
#[cfg(test)]
pub(crate) fn reset_rollback_launch_calls() {
    ROLLBACK_LAUNCH_CALLS.store(0, Ordering::SeqCst);
}
#[cfg(test)]
pub(crate) fn rollback_launch_calls() -> usize {
    ROLLBACK_LAUNCH_CALLS.load(Ordering::SeqCst)
}

/// 阻断前回滚：认证文件尚未写回（本次还没动凭据），按来源账号重新拉起客户端，避免把
/// 用户留在无客户端的状态。测试构建下只计数、不真正拉起进程。
fn relaunch_on_block(variant: WbVariant) {
    #[cfg(test)]
    {
        let _ = variant;
        ROLLBACK_LAUNCH_CALLS.fetch_add(1, Ordering::SeqCst);
    }
    #[cfg(not(test))]
    {
        let _ = crate::modules::process::launch_workbuddy(variant, None);
    }
}

#[cfg(test)]
pub(crate) fn test_relaunch_on_block(variant: WbVariant) {
    relaunch_on_block(variant);
}

#[cfg(test)]
pub(crate) fn pending_writes_hint() -> &'static str {
    PENDING_WRITES_HINT
}

/// 切换账号。
///
/// `copy_session_ids` 非空时按路径 B 复制勾选会话（新 id，云端可同步）；
/// `sync_selections` 非空时把来源账号的新增内容同步到目标账号的关联会话（保留目标
/// sessionId、标题与自定义标题）。两者共用同一把档位操作锁，顺序执行、不重复写入。
///
/// `archive_claimed` 是 issue #61 方案 2 的**可选**开关（DTO 字段同名 `archiveClaimed`）：
/// 勾选后，仅对「获授权 + 确为本次新认领」的会话对（复制时把目标账号里内容相同的既有
/// 会话认领进组的那一批）补齐归档状态。取 `Option<bool>` 而不是 `bool` 是为了让
/// **存量调用不带该字段时逐字保持原语义**（`None` → `false` = 不归档、不生成凭据、
/// 不写目标库），旧宿主与旧前端因此不需要同步升级。
///
/// # 为什么这里允许 `too_many_arguments`（AGENTS 第 9 节四项）
///
/// 1. **理由**：这 8 个参数是旧 `switch_account` 对外签名的逐字保留（ISS-05 起它只是转调
///    `switch_account_with_tasks(..., None)` 的薄包装，避免大量旧测试/调用点改动）。
/// 2. **影响**：仅限本 crate 内的调用点（两个宿主 + 本模块测试）。没有序列化格式、没有
///    持久化字段、没有外部 ABI；加错参数会立刻是编译错误，不会静默漂移。
/// 3. **后续计划**：旧签名调用点全部迁到 `switch_account_with_tasks` 后删除本包装。
/// 4. **登记位置**：本注释；`AGENTS.md` 第 9 节例外索引表。
#[allow(clippy::too_many_arguments)]
pub fn switch_account(
    progress_fn: Option<&ProgressFn>,
    account_id: &str,
    restart: bool,
    share_sessions: bool,
    copy_session_ids: &[String],
    sync_selections: &[SyncSelection],
    archive_claimed: Option<bool>,
    confirm_large_sessions: bool,
) -> Result<Value, String> {
    switch_account_with_tasks(
        progress_fn,
        account_id,
        restart,
        share_sessions,
        copy_session_ids,
        sync_selections,
        archive_claimed,
        confirm_large_sessions,
        None,
    )
}

/// [`switch_account`] 的带「勾选定时任务」版本（ISS-05）：`automation_task_ids = None`
/// 与旧行为完全一致（同步全部启用任务）；`Some(ids)` 只同步勾选任务（可含暂停任务；
/// 空数组 = 本次不同步任何定时任务，`automationSync` 不出现）。
///
/// # 为什么这里允许 `too_many_arguments`（AGENTS 第 9 节四项）
///
/// 1. **理由**：9 个参数就是一次切换请求的全部显式输入；`switch_account` 是保留旧签名的
///    薄包装（转调本函数 `None`），两个宿主（Tauri command 与 axum DTO）按字段逐项透传。
/// 2. **影响**：仅限本 crate 内的调用点（两个宿主 + 本模块测试）；没有序列化/持久化字段，
///    加错参数是编译错误，不会静默漂移。
/// 3. **后续计划**：参数继续增长时收成 `SwitchRequest` 结构体，两个宿主按字段填充。
/// 4. **登记位置**：本注释；`AGENTS.md` 第 9 节例外索引表。
#[allow(clippy::too_many_arguments)]
pub fn switch_account_with_tasks(
    progress_fn: Option<&ProgressFn>,
    account_id: &str,
    restart: bool,
    share_sessions: bool,
    copy_session_ids: &[String],
    sync_selections: &[SyncSelection],
    archive_claimed: Option<bool>,
    confirm_large_sessions: bool,
    automation_task_ids: Option<&[String]>,
) -> Result<Value, String> {
    // 切号会关/开客户端并改账号库：离开作用域时清掉会话列表短缓存（A5）。
    let _invalidate = crate::modules::session::ListCacheInvalidator::new();
    // 缺省即关闭：既有偏好只决定前端预勾选状态，绝不在这里替用户打开。
    let archive_claimed = archive_claimed.unwrap_or(false);
    let progress = |message: &str| {
        eprintln!("[switch] progress: {message}");
        if let Some(p) = progress_fn {
            p(message);
        }
    };

    progress("开始切换账号…");
    // 这份快照会一直被用到最后的写回（中间是先关闭客户端、再恢复/复制/同步会话）。
    // 期间若发生了令牌刷新，快照就成了旧令牌 —— 写回前 `write_back_credentials` 会用
    // 锁内重读到的时间戳发现它并放弃写回（issue #202），不会覆盖刚续期的新令牌。
    let acc =
        account::find_account(account_id).ok_or_else(|| format!("账号不存在: {account_id}"))?;
    // 档位以账号自身为准：签名里的参数无法表达「用 A 档位操作 B 档位账号」。
    let variant = account::variant_of(&acc);
    // ISS-06：关进程 / 写凭据前先落运行标记；守卫随切换返回（含阻断错误路径）清理。
    let marker_home = SessionPaths::for_variant(variant)
        .store_root
        .parent()
        .map(PathBuf::from);
    let _marker = OperationMarker::begin(
        "切换账号",
        Some(account_id),
        copy_session_ids,
        marker_home.as_deref(),
    );
    // 凭据所有权前置闸：只读副机一律不许把凭据写进官方客户端；已确认吊销、
    // 上次请求结果未知、交接中、迁移期未验证的账号也不能被当作“最新一代”交出去
    // （写进去等于让客户端拿旧 RT 去刷，正是 issue #88 的时间线）。这里只读状态，
    // 不发任何请求；真正的写回仍由 write_back_credentials 在 credentials.lock 内完成。
    //
    // “目标就是当前 live 账号”是唯一允许 official_client 继续的情形：那是一次空操作
    // 切换（不覆盖认证文件），客户端手里的代次不受影响。其它 official_client 目标
    // 必须走安全交接/OAuth，因为库里的副本可能已被客户端轮换过。
    let target_is_current_live = auth_file::read_auth_file(variant)
        .as_ref()
        .is_some_and(|root| auth_file::same_account(&acc, root));
    // 0.10.3：切回「交接时的那一代」时先尝试收回所有权。
    //
    // 0.10.4 起，信封账号改走「登录态快照」：切走时把客户端的 account+auth 原样存一份，
    // 切回时原样写回。有可用快照时**不收回所有权**（账号库里的明文 RT 可能是交接前的
    // 旧代，一旦 owner=shift 就会被拿去刷新 → 12153），改由下面的快照恢复放行。
    //
    // 只对交接已验证的 official_client 生效：`claim_back_for_switch` 要求账号库 RT 指纹
    // 等于 owner 记录里登记的交接待次，也就是这一代自交接后没有被轮换过；收回后下面的
    // `switch_precondition` 按 owner=Shift 放行。handoff_pending（信封 / 未验证交接）
    // 不在此列：拿不到客户端那一代，仍走安全交接或 OAuth。
    let handoff_ready = !target_is_current_live && credential_owner::handoff::is_available(&acc);
    if !target_is_current_live && !handoff_ready {
        let _ = credential_owner::claim_back_for_switch(&acc);
    }
    credential_owner::switch_precondition_with_handoff(
        &acc,
        target_is_current_live,
        handoff_ready,
    )?;
    let backup = auth_file::backup_auth_file(variant);

    let mut copy_report: Option<Value> = None;
    let mut session_report: Option<Value> = None;
    let mut sync_report: Option<Value> = None;
    let mut archive_report: Option<Value> = None;
    let mut recovery_report: Option<Value> = None;
    if restart {
        progress("正在关闭 WorkBuddy…");
        close_workbuddy(variant, 20)?;
        // 关进程后先恢复未完成的会话写入：恢复成功或复制侧可安全延后重试的失败
        // 不阻断切换；同步仍未完成、拿不到锁或中间产物异常则暂停启动（design §4 / §5）。
        let recovery = match session::recover_pending_session_operations(variant) {
            Ok(report) => report,
            Err(error) => {
                relaunch_on_block(variant);
                return Err(format!(
                    "无法恢复未完成的会话写入（{error}），已暂停切换；已按原账号重新拉起 WorkBuddy。{PENDING_WRITES_HINT}"
                ));
            }
        };
        let blocking = recovery_blocks_startup(&recovery);
        if !recovery.is_empty() {
            recovery_report = Some(recovery_report_json(&recovery));
        }
        if blocking {
            let detail = recovery_blocking_detail(&recovery);
            relaunch_on_block(variant);
            return Err(format!(
                "检测到无法安全恢复的会话写入（{detail}），已暂停切换；已按原账号重新拉起 WorkBuddy。{PENDING_WRITES_HINT}"
            ));
        }
        // 本次是否请求了会话写入；同时记下写入前已存在的未完成记录，供写入后比对。
        let ops_paths = SessionPaths::for_variant(variant);
        let attempts_session_writes = !copy_session_ids.is_empty()
            || !sync_selections.is_empty()
            // 补齐归档也是会话写入：它可能留下未完成操作，必须走同一道「不带着不一致的
            // 会话内容写认证并启动 App」的检查。
            || archive_claimed;
        let pending_before = if attempts_session_writes {
            pending_operation_ids(&ops_paths, variant)
        } else {
            BTreeSet::new()
        };
        if !copy_session_ids.is_empty() {
            progress("正在复制会话到目标账号…");
            // 复制失败本身只记进报告、不阻断切换；但若本次留下了未完成的写入，
            // 会在复制与同步都跑完后统一暂停切换与启动（见下方 pending 差集检查）。
            let copy_options = session::CopyOptions::new(false, false)
                .with_confirm_large_sessions(confirm_large_sessions);
            copy_report = Some(
                match session::copy_sessions_for_switch_opts(&acc, copy_session_ids, copy_options) {
                    Ok(report) => report,
                    // 档位锁被占用或无法建立互斥：此时可能另有会话写入正在进行，
                    // 不能当成普通复制失败后继续写认证并启动 App。锁失败文案前缀
                    // 由 session_link 提供，不在这里嗅探整句错误文案。
                    Err(error)
                        if error.starts_with(LOCK_BUSY_MESSAGE_PREFIX)
                            || error.starts_with(LOCK_UNAVAILABLE_MESSAGE_PREFIX) =>
                    {
                        relaunch_on_block(variant);
                        return Err(format!(
                            "无法独占会话操作（{error}），已暂停切换；已按原账号重新拉起 WorkBuddy。{PENDING_WRITES_HINT}"
                        ));
                    }
                    Err(error) => json!({"error": error}),
                },
            );
        }
        if !sync_selections.is_empty() {
            // 同步与复制顺序执行（同一把档位锁），不重复写入。
            progress("正在同步会话到目标账号…");
            sync_report = Some(
                match session::sync_sessions_for_switch(
                    &acc,
                    sync_selections,
                    confirm_large_sessions,
                ) {
                    Ok(report) => report,
                    Err(error)
                        if error.starts_with(LOCK_BUSY_MESSAGE_PREFIX)
                            || error.starts_with(LOCK_UNAVAILABLE_MESSAGE_PREFIX) =>
                    {
                        relaunch_on_block(variant);
                        return Err(format!(
                            "无法独占会话操作（{error}），已暂停切换；已按原账号重新拉起 WorkBuddy。{PENDING_WRITES_HINT}"
                        ));
                    }
                    // 同步失败不阻断切换：契约与成功路径同形，错误挂在 errors 里。
                    Err(error) => json!({
                        "synced": [],
                        "skipped": [],
                        "errors": [{ "error": error }],
                    }),
                },
            );
        }
        if share_sessions {
            // 旧的「全体转移」兼容路径（默认关闭），Rust 版暂未实现
            session_report = Some(json!({"error": "share_sessions 兼容路径暂未在 Rust 版实现"}));
        }
        if archive_claimed {
            // 认领后补齐归档（issue #61 方案 2）。时机是硬约束：
            //   - 复制**已经返回**（上面那次调用内部的档位锁已释放），本步自己再取一次锁；
            //   - 仍在写回认证与启动 App 之前——登录态还是来源账号，补齐归档按它的身份读源行。
            // 只处理「获授权 + 确为本次新认领」的会话对；原本已关联的组不在此列。
            progress("正在补齐新认领会话的归档状态…");
            let claims = copy_report
                .as_ref()
                .map(session::claimed_pairs_from_report)
                .unwrap_or_default();
            archive_report = Some(match session::archive_claimed_sessions(&acc, &claims) {
                Ok(report) => report,
                // 锁失败与复制/同步同口径：此时可能另有会话写入正在进行，不能当作普通失败
                // 继续写认证并启动 App。
                Err(error)
                    if error.starts_with(LOCK_BUSY_MESSAGE_PREFIX)
                        || error.starts_with(LOCK_UNAVAILABLE_MESSAGE_PREFIX) =>
                {
                    relaunch_on_block(variant);
                    return Err(format!(
                        "无法独占会话操作（{error}），已暂停切换；已按原账号重新拉起 WorkBuddy。{PENDING_WRITES_HINT}"
                    ));
                }
                // 其它失败不阻断切换（归档是补齐动作）：契约与成功路径同形，错误挂在 errors 里。
                Err(error) => json!({
                    "attempted": 0,
                    "archived": [],
                    "pending": [],
                    "skipped": [],
                    "errors": [{ "error": error }],
                    "temporaryFiles": [],
                }),
            });
        }
        // 本次复制/同步新留下的未完成操作：不带着不一致的会话内容写认证并启动 App
        // （design §5 / R5）。未完成写入也不在这里被报告成成功——错误已在各自报告里，
        // 这里只决定「暂停」。未开始写入的失败（预览过期、源会话被删等）不产生操作记录，
        // 因此仍然只是跳过该项、继续切号。
        if attempts_session_writes {
            let created = newly_unfinished_writes(
                &pending_before,
                session_link::pending_operations(&ops_paths, variant),
            );
            if !created.is_empty() {
                relaunch_on_block(variant);
                return Err(format!(
                    "本次会话写入未完成（{}），已暂停切换；已按原账号重新拉起 WorkBuddy。{PENDING_WRITES_HINT}",
                    unfinished_writes_detail(&created)
                ));
            }
        }
    } else {
        // restart=false 表示本次不做任何会话写入；携带写入意图时显式拒绝该会话操作，
        // 不能静默丢弃（design §4.1）。
        let (copy, sync, archive) = reject_session_writes_without_restart(
            !copy_session_ids.is_empty(),
            !sync_selections.is_empty(),
            archive_claimed,
        );
        copy_report = copy;
        sync_report = sync;
        archive_report = archive;
    }
    // 界面设置跨账号同步：必须在关闭客户端之后、写入认证之前完成——此时源账号仍是
    // 「当前登录」，目标账号的 preferences 还没有被客户端重写；restart=false 时只回报跳过。
    progress("正在同步界面设置…");
    let source_uid = auth_file::read_auth_file(variant)
        .and_then(|auth| {
            auth.get("account")
                .and_then(|account| account.get("uid"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    let target_uid = account::get_str(&acc, "uid").unwrap_or_default();
    let settings_report = settings_sync::sync_on_switch(
        &settings_sync::SettingsSyncContext::production(),
        variant,
        &source_uid,
        &target_uid,
        restart,
    );

    // 自动化定时任务（R5-11）：只在客户端已关闭（restart）且用户开启同步时执行。
    // 失败不阻断认证切换——与会话复制同口径，结论进报告让用户自己判断。
    // 勾选集合为空 = 本次不同步任何定时任务（不写报告字段）。
    let automation_report = if restart
        && automation_sync::is_enabled(&crate::modules::session::SessionPaths::for_variant(variant))
    {
        if matches!(automation_task_ids, Some(ids) if ids.is_empty()) {
            None
        } else {
            progress("正在同步自动化任务…");
            Some(automation_sync::sync_selected(
                &source_uid,
                &target_uid,
                variant,
                automation_task_ids,
            ))
        }
    } else {
        None
    };

    progress("正在写入认证文件…");
    // 覆盖 live 之前先取证：当前 live 账号的明文凭据若可读且更新，先 adopt 回账号库
    // （不发刷新请求、不取 credentials.lock）。这样“切走”不会在库里留下上一代 RT；
    // 拿不到明文（信封/读不出/身份不明）时下一次状态记为 handoff_pending，切回必须
    // 重新授权或走安全交接，不能把无法证明的代次交给客户端。
    let previous_live = auth_file::read_auth_file(variant).and_then(|root| {
        account::load_accounts().into_iter().find(|candidate| {
            account::variant_of(candidate) == variant && auth_file::same_account(candidate, &root)
        })
    });
    let target_id = account::get_str(&acc, "id");
    let previous_live_id = previous_live
        .as_ref()
        .and_then(|live| account::get_str(live, "id"));
    // 0.10.4：切走前把客户端当前的 `account` + `auth` 原样存一份（信封不解密）。
    // 信封 live 下 adopt 拿不到 refresh token，但快照就是客户端自己写下的那一代；
    // 切回时原样写回即可，不需要 OAuth，也不会把库里的旧代交给客户端。
    // 失败只降级为 `handoff_pending`（和 0.10.3 一样），不阻断切号。
    let handoff_captured = previous_live
        .as_ref()
        .filter(|previous| account::get_str(previous, "id") != target_id)
        .is_some_and(
            |previous| match credential_owner::handoff::capture(variant, previous) {
                Ok(()) => {
                    eprintln!("[switch] 已保存登录态快照（切回可直接恢复）");
                    true
                }
                Err(error) => {
                    eprintln!("[switch] 保存登录态快照失败（降级为交接中）：{error}");
                    false
                }
            },
        );
    let mut previous_live_verified = false;
    if let Some(previous) = previous_live
        .as_ref()
        .filter(|previous| account::get_str(previous, "id") != target_id)
    {
        // shift 槽正持有该账号（账号库 token 是 Shift 自己的 family）：不得用 WorkBuddy
        // live 的 token 覆盖账号库；切走后的恢复交给桌面端快照（capture 已完成）。
        if !credential_owner::shift_slot_active(previous) {
            if let Some(adopted) = credential_owner::adopt_live_credentials(previous) {
                if account::upsert_account(&adopted).is_ok() {
                    previous_live_verified = true;
                }
            }
        }
    }
    // 目标账号**就是**官方客户端当前登录的账号时，写回是空操作：库里的副本可能已被客户端
    // 轮换过，用它覆盖 live 等于把上一代 RT 交给客户端（issue #88 的形态）。此时不写认证
    // 文件，只把所有权记为 official_client 并继续后面的启动/会话步骤。
    let already_logged_in = target_id.is_some() && target_id == previous_live_id;
    // **先落所有权意图，再写认证文件**：写回成功后到状态记录之间若进程崩溃，盘上会
    // 出现「live 已交给客户端、owner 仍是 shift」的窗口 —— 下一次续期就会拿旧副本去刷。
    // 先把 target 记为 official_client、切走的 live 账号记为 official_client/handoff_pending，
    // 写回失败时这些账号也只是 fail closed（需要重新交接/OAuth），不会误放行 RT。
    let ownership_recorded = match credential_owner::note_switch_outcome(
        &acc,
        previous_live
            .as_ref()
            .filter(|_previous| previous_live_id.as_deref() != target_id.as_deref()),
        previous_live_verified,
        credential_owner::OwnerHolder::WorkBuddy,
    ) {
        Ok(()) => true,
        Err(error) => {
            // 状态写不进去就不写认证文件：否则会出现证明不了的交接现场。
            return Err(format!(
                "无法记录续期所有权交接（已暂停切换，WorkBuddy 认证文件未改动）：{error}"
            ));
        }
    };
    // 快照已落盘：把「交接中」改判为「官方客户端持有 + 快照可恢复」，否则前置闸仍会
    // 以 handoff_pending 拒绝下一次切回。只在确实保存成功时改判。
    if handoff_captured {
        if let Some(previous) = previous_live.as_ref() {
            if let Err(error) = credential_owner::note_handoff_snapshot(
                previous,
                credential_owner::OwnerHolder::WorkBuddy,
            ) {
                eprintln!("[switch] 记录登录态快照所有权失败（切回仍会走 OAuth）：{error}");
            }
        }
    }
    let mut restored_from_snapshot = false;
    if !already_logged_in {
        // 写回是唯一会改动官方登录态的一步：抢凭据写入锁 → 锁内重读 → 校验快照未过时 → 原子写。
        // 抢不到锁或快照已被刷新超越都返回 Err（不写入、不返回成功），见 issue #202。
        //
        // 有登录态快照时改走「原样写回客户端那一代」：信封账号的 refresh token 只在客户端
        // 手里，用库里的明文副本覆盖等于把旧代交给客户端（12153）。恢复失败必须中止，
        // **不得**回退到明文写回。
        let restored = if handoff_ready {
            match credential_owner::handoff::restore_for_switch(&acc, variant) {
                Ok(true) => true,
                Ok(false) => {
                    relaunch_on_block(variant);
                    return Err(format!(
                        "登录态快照在处理过程中失效，已暂停切换；已按原账号重新拉起 WorkBuddy。\
                         请对该账号重新登录（OAuth）后重试。{PENDING_WRITES_HINT}"
                    ));
                }
                Err(error) => {
                    relaunch_on_block(variant);
                    return Err(format!(
                        "无法按登录态快照恢复（{error}），已暂停切换；已按原账号重新拉起 WorkBuddy。\
                         请对该账号重新登录（OAuth）后重试。{PENDING_WRITES_HINT}"
                    ));
                }
            }
        } else {
            false
        };
        restored_from_snapshot = restored;
        if !restored {
            auth_file::write_back_credentials(&acc, variant)?;
            // 明文写回成功：账号库这份 family 从 shift 槽转给 workbuddy 槽（若来自 shift）。
            let _ = credential_owner::note_shift_family_transferred(
                &acc,
                credential_owner::OwnerHolder::WorkBuddy,
            );
        }
    }
    if restart {
        progress("正在启动 WorkBuddy…");
        launch_workbuddy(variant, Some(&progress))?;
    }
    progress("切换完成");

    // 「最近切换」时间戳（issue #184）：只在认证文件已写入、WorkBuddy 已启动之后记录。
    // 失败只影响卡片徽标与排序，不得回滚切换、不得让切换报错（见 `touch_last_used` 注释）。
    let _ = account::touch_last_used(account_id, "workbuddy");

    let mut result = json!({
        "ok": true,
        "account": account::account_display_name(&acc),
        "variant": variant.as_str(),
        "backup": backup.map(|p| p.to_string_lossy().to_string()),
        // 切换 = 把该 family 的续期所有权交给官方客户端；Shift 之后对它发 RT 必须是 0。
        // 需要 Shift 重新接管时，按 OPERATING-GUIDE 的“安全交接 / 重新授权”步骤操作。
        "renewalOwner": "official_client",
        "renewalOwnerRecorded": ownership_recorded,
        // 本次切回是否用了「客户端登录态快照」：true = 没有 OAuth、也没有写库里的明文副本。
        "renewalRestoredFromSnapshot": restored_from_snapshot,
    });
    if let Some(c) = copy_report {
        result["sessionCopy"] = c;
    }
    if let Some(s) = session_report {
        result["sessionShare"] = s;
    }
    if let Some(s) = sync_report {
        result["sessionSync"] = s;
    }
    // 归档补齐回执（issue #61）：只在本次勾选时才出现，形状恒定为
    // `{attempted, archived, pending, skipped, errors}`，前端据此分别计数。
    if let Some(a) = archive_report {
        result["sessionArchive"] = a;
    }
    if let Some(r) = recovery_report {
        result["sessionRecovery"] = r;
    }
    result["settingsSync"] = settings_report;
    if let Some(a) = automation_report {
        result["automationSync"] = a;
    }
    Ok(result)
}
