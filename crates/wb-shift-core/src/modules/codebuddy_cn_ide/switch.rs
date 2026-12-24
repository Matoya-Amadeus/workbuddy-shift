//! 账号切换：关闭/启动应用、校验目标、注入会话并收尾。

#[allow(unused_imports)]
use super::session_link::*;
#[allow(unused_imports)]
use super::status::*;
use super::*;
use crate::modules::credential_owner;
use crate::modules::vscode_cn_inject::{self, CodeBuddyIdeFlavor};

/// 前置闸判定后的写回策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdeWritePath {
    /// 按登录态快照原样写回（客户端自己那一代，免 OAuth）。
    Snapshot,
    /// 用账号库 token 重建 secret（修复后的 build_session_json）。
    Plaintext,
    /// 目标就是当前 live 账号：空操作，不覆盖 secret。
    Noop,
}

/// 当前 live uid 是否等于目标账号 uid（空操作切换，不覆盖 secret）。
pub(crate) fn current_uid_is_target(current_uid: Option<&str>, account: &Value) -> bool {
    let Some(current) = current_uid.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(target) = account
        .get("uid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    current == target
}

/// 切号前的零请求收敛：若 IDE 已把**目标账号**轮换到新一代（账号库还是旧代），先回填
/// 账号库并记 `holder=codebuddy_ide`，再让前置闸按最新 owner 状态判定。
///
/// 为什么必须有：owner=shift 的账号被 IDE 客户端自行轮换后，保活对账（E）要等下一轮才能
/// 发现；这个窗口里切号会按「shift + 指纹匹配」放行，把账号库的旧代明文写回 IDE，覆盖掉
/// 客户端刚拿到的新一代 → 下次 IDE 刷新 12153（正是「切一下就 401」的根）。回填后 owner
/// 变 `official_client`，前置闸自然落到「空操作 / 快照」分支，绝不写旧代。方向由
/// `ide_adopt_decision` 守卫（只认能证明 IDE 更新的情况），0 HTTP、不写 IDE。
pub(crate) fn reconcile_ide_newer_generation(
    flavor: CodeBuddyIdeFlavor,
    account_id: &str,
    acc: &Value,
    user_data_dir: Option<&Path>,
) -> bool {
    let Ok(Some(secret)) = vscode_cn_inject::read_codebuddy_ide_secret(flavor, user_data_dir)
    else {
        return false;
    };
    let stored = account::find_account(account_id).unwrap_or_else(|| acc.clone());
    let Some(next) = vscode_cn_inject::handoff::ide_adopt_decision(&stored, &secret) else {
        return false;
    };
    let shift_active = credential_owner::shift_slot_active(&stored);
    let Ok(lock) = crate::modules::auth_file::try_acquire_credential_write_lock() else {
        return false;
    };
    let persisted = account::upsert_account(&next).is_ok();
    drop(lock);
    if !persisted {
        return false;
    }
    if shift_active {
        // 账号库 token 原是 Shift 自己的 family：IDE 已切到新一代 → 转给 ide 槽。
        let _ = credential_owner::note_shift_family_transferred(
            &next,
            credential_owner::OwnerHolder::CodeBuddyIde,
        );
    } else {
        let _ =
            credential_owner::note_live_rotated(&next, credential_owner::OwnerHolder::CodeBuddyIde);
    }
    crate::modules::error_log::record(
        "ide_switch_reconcile",
        "precheck",
        &format!("flavor={} accountId={account_id}", flavor.product_label()),
    );
    true
}

/// 关闭/复制**之前**的 owner 前置闸（与桌面端 `switch_precondition_with_handoff` 同序）：
/// revoked / 无快照的 official_client / handoff_pending 在关 IDE 前就拦下，避免
/// 「关了客户端才报错」或「会话已复制才中止」。`current_uid` 由调用方注入（各档位
/// 探测函数不同），便于纯逻辑复用。
/// 计算本次切换的写回路径（与 `inject_session_and_finish` 写入侧评估同源；0 HTTP）。
///
/// 先做零请求的「IDE 已轮换到新一代」收敛，再按最新 owner 状态过闸。
pub(crate) fn evaluate_write_path(
    flavor: CodeBuddyIdeFlavor,
    account_id: &str,
    acc: &Value,
    current_uid: Option<&str>,
    user_data_dir: Option<&Path>,
) -> Result<IdeWritePath, String> {
    // 先把「IDE 已轮换到新一代」的窗口收敛掉（0 HTTP），再按槽判定写回路径。
    reconcile_ide_newer_generation(flavor, account_id, acc, user_data_dir);
    let is_current_live = current_uid_is_target(current_uid, acc);
    credential_owner::ide_switch_plan(acc, is_current_live)
        .map(client_switch_path_to_ide_write_path)
}

/// `credential_owner::ClientSwitchPath` → IDE 写回路径（切号执行与预检共用）。
pub(crate) fn client_switch_path_to_ide_write_path(
    path: credential_owner::ClientSwitchPath,
) -> IdeWritePath {
    match path {
        credential_owner::ClientSwitchPath::Noop => IdeWritePath::Noop,
        credential_owner::ClientSwitchPath::Snapshot => IdeWritePath::Snapshot,
        credential_owner::ClientSwitchPath::PlaintextTransfer
        | credential_owner::ClientSwitchPath::PlaintextReclaim => IdeWritePath::Plaintext,
    }
}

pub(crate) fn precheck_ide_switch(
    flavor: CodeBuddyIdeFlavor,
    account_id: &str,
    acc: &Value,
    current_uid: Option<&str>,
    user_data_dir: Option<&Path>,
) -> Result<(), String> {
    evaluate_write_path(flavor, account_id, acc, current_uid, user_data_dir)
        .map(|_| ())
        .map_err(|error| {
            crate::modules::error_log::record(
                "ide_switch_gate_blocked",
                "precheck",
                &format!(
                    "flavor={} accountId={account_id} reason={error}",
                    flavor.product_label()
                ),
            );
            format!("已阻止切换以保护客户端登录态：{error}")
        })
}

/// 关闭 IDE 之前的探活 + 陈旧先刷新（**只在 Plaintext 路径生效**，0 副作用可回滚）。
///
/// - `Snapshot` / `Noop`：原样返回账号，不探活、不刷新（不碰 IDE 持有的一代）；
/// - `Plaintext`：先探活（401/403 → 拒绝提示重登；HTML/非 JSON/5xx → 拒绝提示稍后重试；
///   超时/连接失败 → 放行并记录）；探活通过但 `refreshedAt` 超过 4 小时且 `restart=true`
///   时先走唯一刷新闸门拿新一代；被拒时不关 IDE、不写 secret、不改 owner。
///
/// 拒绝信息里不含任何令牌内容；成功日志只记结论与 `accountId`。
pub(crate) fn prepare_switch_target_before_close(
    account_id: &str,
    acc: Value,
    restart: bool,
    data_dir: &Path,
) -> Result<Value, String> {
    let flavor = CodeBuddyIdeFlavor::Cn;
    let write_path = evaluate_write_path(
        flavor,
        account_id,
        &acc,
        super::active_cn_ide_uid().as_deref(),
        Some(data_dir),
    )?;
    let now = now_ms();
    let prepared = super::switch_probe::prepare_plaintext_target_with(
        &acc,
        write_path,
        restart,
        now,
        super::switch_probe::probe_target_sync,
        super::switch_probe::refresh_target_sync,
    )
    .map_err(|error| {
        crate::modules::error_log::record(
            "backend",
            "切号前检查未通过",
            &format!("accountId={account_id} writePath={write_path:?} error={error}"),
        );
        error
    })?;
    let refreshed_age_ms = prepared
        .account
        .get("refreshedAt")
        .and_then(Value::as_i64)
        .map(|ts| now.saturating_sub(ts));
    let probed = super::switch_probe::probe_needed_for_write_path(write_path);
    crate::modules::error_log::record(
        "backend",
        if probed {
            "切号前探活"
        } else {
            "切号前跳过探活"
        },
        &format!(
            "accountId={account_id} verdict={} refreshed={} refreshSkip={} refreshedAtAgeMs={refreshed_age_ms:?} writePath={write_path:?}",
            if probed {
                prepared.verdict.as_str()
            } else {
                "skipped"
            },
            prepared.refreshed,
            prepared.refresh_skip.unwrap_or("-"),
        ),
    );
    Ok(prepared.account)
}

/// 纯函数：从当前 IDE secret 明文解析「切走账号」（outgoing，账号库匹配）并从入参账号库取出。
///
/// secret 缺失 / 非法 / 与目标同 uid（空操作切换）/ 账号库无匹配 → None。
/// 复用 `handoff::snapshot_from_secret` 同一份 uid 解析，避免两处口径分叉。
pub(crate) fn outgoing_account_from_secret(
    secret: Option<&str>,
    flavor: CodeBuddyIdeFlavor,
    target_uid: &str,
    accounts: &[Value],
) -> Option<Value> {
    let secret = secret?;
    let snap = vscode_cn_inject::handoff::snapshot_from_secret(secret, flavor, now_ms())?;
    if snap.uid == target_uid.trim() {
        return None;
    }
    accounts
        .iter()
        .find(|acc| {
            acc.get("uid")
                .and_then(Value::as_str)
                .map(str::trim)
                .map(|uid| uid == snap.uid.as_str())
                .unwrap_or(false)
        })
        .cloned()
}

/// 明文注入前的并发保护（对齐桌面端 `write_back_credentials` 的锁内重读 + 新鲜度校验）：
/// 调用方已持有 credentials 写锁；重读账号库，若本次快照 `acc` 已被刷新超越则放弃写回
/// （fail-closed，不用旧令牌覆盖刚续期的新令牌）。
pub(crate) fn verify_plaintext_snapshot_current(
    acc: &Value,
    account_id: &str,
) -> Result<(), String> {
    let fresh = account::find_account(account_id);
    crate::modules::auth_file::ensure_snapshot_is_current(acc, fresh.as_ref(), None)
        .map_err(|error| format!("已放弃写回登录态：{error}"))
}

/// 读取 IDE 当前 secret 并解析切走账号（供两条注入路径的 `note_switch_outcome` previous_live）。
pub(crate) fn previous_live_account(
    flavor: CodeBuddyIdeFlavor,
    target_uid: &str,
    user_data_dir: Option<&Path>,
) -> Option<Value> {
    let secret = vscode_cn_inject::read_codebuddy_ide_secret(flavor, user_data_dir)
        .ok()
        .flatten();
    let accounts = account::load_accounts();
    outgoing_account_from_secret(secret.as_deref(), flavor, target_uid, &accounts)
}

#[cfg(target_os = "macos")]
pub(super) fn close_codebuddy_cn_macos(timeout_secs: i64) -> Result<(), String> {
    let started = Instant::now();
    let timeout = Duration::from_secs(timeout_secs.max(1) as u64);
    let resolved = macos_cn_app_path_resolved();
    let main_patterns = macos_cn_main_patterns(resolved.as_deref());
    let bundle_patterns = macos_cn_bundle_patterns(resolved.as_deref());
    let remaining = || {
        timeout
            .saturating_sub(started.elapsed())
            .max(Duration::from_millis(100))
    };

    let quit_script = format!("quit app id \"{MACOS_BUNDLE_ID}\"");
    let quit = run_cmd("osascript", &["-e", quit_script.as_str()], 10);
    match quit {
        Some(out) if !out.status.success() => {
            eprintln!(
                "[codebuddy-cn-ide] osascript quit failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        None => eprintln!("[codebuddy-cn-ide] osascript quit timed out"),
        _ => {}
    }

    let graceful = Duration::from_secs(8).min(remaining());
    let _ = process::wait_macos_main_gone(&main_patterns, graceful);

    let bundle_pids = process::macos_pids_by_patterns(&bundle_patterns);
    if !bundle_pids.is_empty() {
        eprintln!(
            "[codebuddy-cn-ide] killing {} bundle process(es)…",
            bundle_pids.len()
        );
        process::kill_macos_pids(&bundle_pids);
    }

    let leftover = process::wait_macos_patterns_empty(&bundle_patterns, remaining());
    if leftover.is_empty() {
        return Ok(());
    }
    let pids: Vec<String> = leftover.iter().map(|pid| pid.to_string()).collect();
    Err(format!(
        "CodeBuddy CN 进程无法完全关闭（残留进程: {}）。请手动执行: kill -9 {}",
        pids.join(", "),
        pids.join(" ")
    ))
}

/// 优雅关闭 CodeBuddy CN IDE → 超时只强杀无窗口残留 → 报错点名残留 PID（+ 窗口标题）。
///
/// 关闭手段分两类（理由见 `process::win_close` 的模块注释）：
/// - 有可见窗口的 PID → `SC_CLOSE`（等价用户点 ✕，保存提示由 IDE 自己弹），**不发** `taskkill`；
/// - 没有可见窗口的 PID → 保持旧行为，`taskkill /PID /T`（不带 `/F`）。
///
/// 超时后的 `/F` 只打给「此刻仍没有可见窗口」的残留 PID：对走保存流程的 IDE 强杀会丢
/// 用户未保存的编辑，宁可超时报错。
#[cfg(target_os = "windows")]
pub(super) fn close_codebuddy_cn_windows(timeout_secs: i64) -> Result<(), String> {
    let rows = windows_cn_process_rows();
    if rows.is_empty() {
        return Ok(());
    }
    let pids: Vec<u32> = rows.iter().map(|r| r.pid).collect();

    // **必须在任何破坏性动作之前**：真正致命的不是「我们怎么杀」，而是「目标自己怎么退」——
    // 目标正常退出会关掉它持有的 Job / 控制台会话，从它那里启动的本工具会被系统一起收掉，
    // 用不用 `/T` 都一样（复盘见 `process::windows::self_guard`）。
    let guard = process::inspect_self(&pids);
    match &guard.risk {
        process::SelfTreeRisk::InTargetTree { target_pid } => {
            return Err(process::in_target_tree_message("CodeBuddy CN", *target_pid));
        }
        process::SelfTreeRisk::InHostTree {
            host_pid,
            host_name,
        } => {
            return Err(process::in_host_tree_message(
                "CodeBuddy CN",
                host_name,
                *host_pid,
            ));
        }
        process::SelfTreeRisk::Unknown { reason } => {
            return Err(process::unknown_ancestors_message("CodeBuddy CN", reason));
        }
        process::SelfTreeRisk::Clear => {}
    }
    // 已证明安全：在 Job 内时降级为「只结束目标进程本身」，不收子树。
    let tree_kill = guard.allow_tree_kill();

    let window_pids = process::visible_window_pids(&pids);
    for pid in &window_pids {
        // 返回值只表示「有没有命中窗口」：集合已经算过，这里忽略即可。
        let _ = process::post_close_to_visible_windows(*pid);
    }
    // 无窗口的 PID 走旧行为（不带 `/F` 的 `/T`），集合与「允许强杀」同源；
    // `tree_kill` 为 false 时（在 Job 内）去掉 `/T`。
    for pid in process::force_kill_targets(&pids, &window_pids) {
        let pid_s = pid.to_string();
        let args: &[&str] = if tree_kill {
            &["/PID", &pid_s, "/T"]
        } else {
            &["/PID", &pid_s]
        };
        let _ = run_cmd("taskkill", args, 10);
    }

    let started = Instant::now();
    let timeout = Duration::from_secs(timeout_secs.max(1) as u64);
    let graceful_budget = Duration::from_secs(8).min(timeout);
    let wait_targets = process::close_wait_targets(&pids, &window_pids);
    let remaining = process::wait_windows_pids_gone(&wait_targets, graceful_budget);
    if remaining.is_empty() {
        return Ok(());
    }

    // 重新探测：窗口可能是在上一轮探测之后才建出来的。
    let still_windowed = process::visible_window_pids(&remaining);
    for pid in process::force_kill_targets(&remaining, &still_windowed) {
        let pid_s = pid.to_string();
        let args: &[&str] = if tree_kill {
            &["/PID", &pid_s, "/T", "/F"]
        } else {
            &["/PID", &pid_s, "/F"]
        };
        let _ = run_cmd("taskkill", args, 10);
    }
    let rest = timeout
        .saturating_sub(started.elapsed())
        .max(Duration::from_secs(1));
    let leftover = process::wait_windows_pids_gone(&remaining, rest);
    if leftover.is_empty() {
        return Ok(());
    }
    let titles = process::window_titles(&leftover);
    Err(process::close_timeout_error_message(
        "CodeBuddy CN",
        &leftover,
        &titles,
    ))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(super) fn close_codebuddy_cn_linux(timeout_secs: i64) -> Result<(), String> {
    let pids = linux_codebuddy_cn_pids();
    if pids.is_empty() {
        return Ok(());
    }
    kill_linux_pids(&pids, "-15");
    let timeout = Duration::from_secs(timeout_secs.max(1) as u64);
    let graceful = Duration::from_secs(8).min(timeout);
    let remaining = wait_linux_pids_gone(&pids, graceful);
    if remaining.is_empty() {
        return Ok(());
    }
    kill_linux_pids(&remaining, "-9");
    let rest = timeout.saturating_sub(graceful).max(Duration::from_secs(1));
    let leftover = wait_linux_pids_gone(&remaining, rest);
    if leftover.is_empty() {
        return Ok(());
    }
    Err(format!(
        "CodeBuddy CN 进程无法关闭（残留进程: {}）。请手动执行: kill -9 {}",
        leftover
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(", "),
        leftover
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(" ")
    ))
}

pub fn close_codebuddy_cn(timeout_secs: i64) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        close_codebuddy_cn_macos(timeout_secs)
    }
    #[cfg(target_os = "windows")]
    {
        close_codebuddy_cn_windows(timeout_secs)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        close_codebuddy_cn_linux(timeout_secs)
    }
}

#[cfg(target_os = "macos")]
pub(super) fn validate_macos_cn_startup(app: &Path) -> Result<(), String> {
    let main_patterns = macos_cn_main_patterns(Some(app));
    let deadline = Instant::now() + Duration::from_secs(30);
    // 只要求进程活满 3s 即确认启动成功（原 10s 让每次切号多等 7s）。
    // 判据仍是"活满窗口才成功、窗口内消失才是立即退出"，缩短的只是观察窗，
    // 不影响"启动后立即退出"的检测语义；deadline 30s 不变，慢启动机器仍有足够时间。
    let sustain = Duration::from_secs(3);
    let mut seen_at: Option<Instant> = None;
    while Instant::now() < deadline {
        let now = Instant::now();
        let alive = !process::macos_pids_by_patterns(&main_patterns).is_empty();
        if alive {
            match seen_at {
                None => seen_at = Some(now),
                Some(start) => {
                    if now.duration_since(start) >= sustain {
                        return Ok(());
                    }
                }
            }
        } else if seen_at.is_some() {
            return Err(format!(
                "CodeBuddy CN 启动后立即退出（疑似残留单例锁）。请先手动打开一次 CodeBuddy CN（路径: {}）",
                app.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(format!(
        "启动 CodeBuddy CN 超时，未能确认运行（路径: {}）。请先手动打开一次 CodeBuddy CN。",
        app.display()
    ))
}

#[cfg(target_os = "macos")]
pub(super) fn launch_codebuddy_cn_macos() -> Result<(), String> {
    let app = macos_cn_app_path_resolved().ok_or_else(|| {
        "未找到 CodeBuddy CN 应用（尝试路径: /Applications/CodeBuddy CN.app）。请先手动打开一次 CodeBuddy CN 后重试。".to_string()
    })?;
    if !process::is_app_bundle(&app) {
        return Err(format!(
            "未找到 CodeBuddy CN 应用（尝试路径: {}）。请先手动打开一次 CodeBuddy CN 后重试。",
            app.display()
        ));
    }

    let bundle_patterns = macos_cn_bundle_patterns(Some(&app));
    let bundle_pids = process::macos_pids_by_patterns(&bundle_patterns);
    if !bundle_pids.is_empty() {
        process::kill_macos_pids(&bundle_pids);
        let _ = process::wait_macos_patterns_empty(&bundle_patterns, Duration::from_secs(5));
    }

    let app_lossy = app.to_string_lossy();
    let open = run_cmd(
        "open",
        &["-n", "-a", app_lossy.as_ref(), "--args", "--new-window"],
        10,
    );
    match open {
        Some(out) if out.status.success() => {}
        Some(out) => {
            let reason = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let reason = if reason.is_empty() {
                format!("open 退出码 {}", out.status.code().unwrap_or(-1))
            } else {
                reason
            };
            return Err(format!(
                "启动 CodeBuddy CN 失败: {reason}（路径: {}）",
                app.display()
            ));
        }
        None => {
            return Err(format!(
                "启动 CodeBuddy CN 失败: open 超时（路径: {}）",
                app.display()
            ));
        }
    }

    validate_macos_cn_startup(&app)
}

pub fn launch_codebuddy_cn() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        launch_codebuddy_cn_macos()
    }
    #[cfg(target_os = "windows")]
    {
        let exe = windows_cn_exe_path_resolved().ok_or_else(|| {
            "未找到 CodeBuddy CN 程序（尝试路径: %LOCALAPPDATA%\\Programs\\CodeBuddy CN\\CodeBuddy CN.exe）。请在 Windows 上打开 CodeBuddy CN 后重试。".to_string()
        })?;
        if !is_existing_cn_exe(&exe) {
            return Err(format!(
                "未找到 CodeBuddy CN 程序（尝试路径: {}）。请在 Windows 上打开 CodeBuddy CN 后重试。",
                exe.display()
            ));
        }
        persist_cn_app_cache(&exe);
        process::cmd_builder(&exe)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("启动 CodeBuddy CN 失败: {e}（路径: {}）", exe.display()))?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let exe = codebuddy_cn_app_path().ok_or_else(|| {
            "未找到 CodeBuddy CN 可执行文件。已查过桌面条目（.desktop 的 Exec）与常见路径：/usr/bin/buddycn、/usr/share/buddycn/bin/buddycn、/usr/bin/codebuddy-cn。请先手动打开一次 CodeBuddy CN。".to_string()
        })?;
        process::cmd_builder(&exe)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("启动 CodeBuddy CN 失败: {e}（路径: {}）", exe.display()))?;
        Ok(())
    }
}

/// 切换 CodeBuddy CN IDE 账号：关进程 → 注入 secret → 启动。
pub fn switch_account(account_id: &str, restart: bool) -> Result<Value, String> {
    let (acc, data_dir) = validate_switch_target(account_id)?;
    // owner 前置闸放在关闭 IDE 之前（与桌面端 execute.rs 同序）：被拦时不关客户端。
    precheck_ide_switch(
        CodeBuddyIdeFlavor::Cn,
        account_id,
        &acc,
        super::active_cn_ide_uid().as_deref(),
        Some(&data_dir),
    )?;
    // 探活 + 陈旧先刷新（只在 Plaintext 路径）：被拒时在关闭 IDE 之前返回，不关客户端。
    let acc = prepare_switch_target_before_close(account_id, acc, restart, &data_dir)?;

    if restart {
        eprintln!("[codebuddy-cn-ide] closing CodeBuddy CN…");
        close_codebuddy_cn(20)?;
    }

    inject_session_and_finish(account_id, &acc, &data_dir, restart)
}

/// 切换前置校验：账号存在 + `access_token` 非空 + 用户数据目录存在。返回账号条目与数据目录。
///
/// 必须在关闭 IDE **之前**执行：账号不存在、token 为空、数据目录缺失这类「无论怎么关都
/// 注定失败」的目标，不该让用户的 IDE 被关掉。幂等且廉价，注入前会再次使用返回的数据目录。
pub(crate) fn validate_switch_target(account_id: &str) -> Result<(Value, PathBuf), String> {
    let acc =
        account::find_account(account_id).ok_or_else(|| format!("账号不存在: {account_id}"))?;
    let token = get_str(&acc, "access_token")
        .ok_or_else(|| "账号缺少 access_token，无法注入 CodeBuddy CN".to_string())?;
    if token.is_empty() {
        return Err("账号 access_token 为空".to_string());
    }

    let data_dir =
        codebuddy_cn_data_dir().ok_or_else(|| "无法定位 CodeBuddy CN 数据目录".to_string())?;
    if !data_dir.exists() {
        return Err(format!(
            "未找到 CodeBuddy CN 用户数据目录（{}）。请先手动打开 CodeBuddy CN 并登录一次。",
            data_dir.display()
        ));
    }
    Ok((acc, data_dir))
}

/// 「已可切换」后执行：注入 secret → 记录当前账号 → 按需重启（关闭动作由调用方负责）。
///
/// 会话复制等前置写入完成后调用的就是这一步，因此它不碰进程关闭逻辑。
pub(crate) fn inject_session_and_finish(
    account_id: &str,
    acc: &Value,
    data_dir: &Path,
    restart: bool,
) -> Result<Value, String> {
    // 切走前先存当前 live 账号的登录态快照（IDE 已关闭但 secret 仍是它写下的那一代）。
    // 采集失败只降级、不阻断切号；之后切回将因无快照走 OAuth（与改造前一致）。
    // 注意：采集必须在计算 handoff_ready / 前置闸之前，因为采集后目标可能刚好有快照。
    let captured = match vscode_cn_inject::handoff::capture_previous(
        vscode_cn_inject::CodeBuddyIdeFlavor::Cn,
        acc,
        Some(data_dir),
    ) {
        Ok(captured) => captured,
        Err(error) => {
            eprintln!("[codebuddy-cn-ide] 保存登录态快照失败（降级为交接中）：{error}");
            false
        }
    };

    // 写入侧兜底收敛：关闭 IDE 后 secret 不变，但保活对账可能还没跑到——先按最新代次收敛
    // owner，再评估闸门（否则窗口内会把账号库旧代写回 IDE，覆盖客户端新代）。
    reconcile_ide_newer_generation(CodeBuddyIdeFlavor::Cn, account_id, acc, Some(data_dir));

    // 分槽前置闸（与桌面端同源判定）：只按 codebuddy_ide 槽 / shift 槽给出写回路径，
    // 另一客户端槽（workbuddy）与它互不影响。
    let is_current_live = current_uid_is_target(super::active_cn_ide_uid().as_deref(), acc);
    let write_path = match credential_owner::ide_switch_plan(acc, is_current_live) {
        Ok(path) => client_switch_path_to_ide_write_path(path),
        Err(error) => {
            crate::modules::error_log::record(
                "ide_switch_gate_blocked",
                "switch",
                &format!("flavor=cn accountId={account_id} reason={error}"),
            );
            // 写入侧兜底拦截：此路径只可能来自「precheck 通过后、写入前状态变化」的窗口，
            // 若本次重启已关闭客户端，按桌面端 `relaunch_on_block` 语义重新拉起，避免用户无客户端可用。
            if restart {
                eprintln!("[codebuddy-cn-ide] 被前置闸拦截，重新拉起 CodeBuddy CN…");
                let _ = launch_codebuddy_cn();
            }
            return Err(format!("已阻止切换以保护客户端登录态：{error}"));
        }
    };

    // 切走的账号（当前 IDE 登录、非目标）：与桌面端 previous_live 同义，用于 owner 迁移标注。
    let target_uid = get_str(acc, "uid").unwrap_or_default();
    let previous_live = previous_live_account(
        vscode_cn_inject::CodeBuddyIdeFlavor::Cn,
        &target_uid,
        Some(data_dir),
    );
    // 先落所有权意图再写回（与桌面端 execute.rs 同序）：target 记 official_client（Shift 不再续期），
    // 切走账号按「快照是否已采集验证」记 official_client / handoff_pending；revoked 粘性不洗白。
    // 快照已保存 → 把切走账号从 handoff_pending 改判 official_client（切回可按快照过闸）。
    if let Err(error) = credential_owner::note_switch_outcome(
        acc,
        previous_live.as_ref(),
        captured,
        credential_owner::OwnerHolder::CodeBuddyIde,
    ) {
        eprintln!("[codebuddy-cn-ide] 记录续期所有权失败（下一轮续期闸门可能拦截）：{error}");
    }
    if captured {
        if let Some(previous) = previous_live.as_ref() {
            if let Err(error) = credential_owner::note_handoff_snapshot(
                previous,
                credential_owner::OwnerHolder::CodeBuddyIde,
            ) {
                eprintln!("[codebuddy-cn-ide] 记录快照所有权失败（下次切回可能走 OAuth）：{error}");
            }
        }
    }

    // 按前置闸结论分流写回：快照原样恢复 / 明文重建 / 空操作（不覆盖）。
    let (restored, db_path) = match write_path {
        IdeWritePath::Noop => {
            eprintln!("[codebuddy-cn-ide] 目标已是当前登录账号，跳过 secret 写入");
            let path = vscode_cn_inject::codebuddy_cn_state_db_path()
                .ok_or_else(|| "无法定位 CodeBuddy CN state 数据库".to_string())?;
            (false, path)
        }
        IdeWritePath::Snapshot => {
            let restored_path = vscode_cn_inject::handoff::restore_for_switch(
                vscode_cn_inject::CodeBuddyIdeFlavor::Cn,
                acc,
                Some(data_dir),
            )?;
            let Some(path) = restored_path else {
                // 前置闸判定有快照，但恢复时失效（并发 / 过期）→ fail closed，不回退明文。
                return Err(
                    "登录态快照在处理过程中失效，已中止切换；请重新登录该账号后重试".to_string(),
                );
            };
            eprintln!("[codebuddy-cn-ide] 已按登录态快照恢复（切回免 OAuth）");
            (true, path)
        }
        IdeWritePath::Plaintext => {
            // 与刷新侧共用 credentials 写锁，并在锁内重读账号库校验本次快照未被刷新超越
            // （对齐桌面端 write_back_credentials，issue #202）。
            let _write_lock = crate::modules::auth_file::try_acquire_credential_write_lock()?;
            verify_plaintext_snapshot_current(acc, account_id)?;
            let session = build_session_json(acc);
            eprintln!("[codebuddy-cn-ide] injecting secret…");
            let path = inject_codebuddy_cn_secret(&session, Some(data_dir)).map_err(|err| {
                if err.contains("Safe Storage") || err.contains("Keychain") {
                    format!(
                        "注入登录状态失败：{err}\n\n请先手动打开 CodeBuddy CN 并登录一次，确保 Keychain 中存在「CodeBuddy CN Safe Storage」条目后再试。"
                    )
                } else {
                    err
                }
            })?;
            // 观测基线：只记长度与摘要前缀，不写任何令牌明文（供排查注入的是哪一代）。
            super::switch_watch::record_plaintext_injected(account_id, acc);
            // 明文写回已成功：释放凭据锁后再落所有权（锁序：不得持 credentials.lock
            // 期间取 credential-owner.lock）。账号库这份 family 从 shift 槽转给 ide 槽。
            drop(_write_lock);
            let _ = credential_owner::note_shift_family_transferred(
                acc,
                credential_owner::OwnerHolder::CodeBuddyIde,
            );
            (false, path)
        }
    };

    set_active_account_id(account_id)?;

    if restart {
        eprintln!("[codebuddy-cn-ide] launching CodeBuddy CN…");
        launch_codebuddy_cn()?;
    }

    // 切号后观测 + 自愈（仅 Plaintext + restart）：180 秒内发现登出信号时按 RT 刷新并重注，
    // 续期被拒才标 needs_relogin 提醒重登；不阻塞切号返回、不自动关闭/重启 IDE。
    if restart && matches!(write_path, IdeWritePath::Plaintext) {
        super::switch_watch::spawn_post_switch_watch(
            account_id,
            get_str(acc, "uid").unwrap_or_default().as_str(),
            data_dir,
            now_ms(),
        );
    }

    // 「最近切换」时间戳（issue #184）：secret 已注入、当前账号已记录、（按需）已重启，
    // 切换确实生效后才写。位置与 `switch::execute` 一致——启动失败会让本函数返回 Err，
    // 那种情况下不记录，避免「提示失败但卡片显示刚切过」。
    // 失败只影响卡片徽标与排序，不得回滚已写入的 secret、不得把成功改成报错。
    let _ = account::touch_last_used(account_id, "codebuddy-cn-ide");

    Ok(json!({
        "ok": true,
        "account": account::account_display_name(acc),
        "accountId": account_id,
        "dbPath": db_path.to_string_lossy(),
        "restarted": restart,
        "renewalRestoredFromSnapshot": restored,
        "message": if restart {
            format!("已切换 CodeBuddy IDE 到 {} 并重启", account::account_display_name(acc))
        } else {
            format!("已写入 CodeBuddy IDE 凭证（{}）；请手动重启 CodeBuddy CN 生效", account::account_display_name(acc))
        },
    }))
}
