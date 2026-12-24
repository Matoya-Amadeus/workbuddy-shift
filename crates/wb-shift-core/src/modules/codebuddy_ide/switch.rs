//! 账号切换：关闭/启动应用、校验目标、注入会话并收尾。

#[allow(unused_imports)]
use super::detect::*;
#[allow(unused_imports)]
use super::status::*;
use super::*;
use crate::modules::codebuddy_cn_ide::{
    client_switch_path_to_ide_write_path, current_uid_is_target, precheck_ide_switch,
    reconcile_ide_newer_generation, IdeWritePath,
};
use crate::modules::credential_owner;
use crate::modules::vscode_cn_inject::{self, CodeBuddyIdeFlavor};

#[cfg(target_os = "macos")]
pub(super) fn close_codebuddy_ide_macos(timeout_secs: i64) -> Result<(), String> {
    let started = Instant::now();
    let timeout = Duration::from_secs(timeout_secs.max(1) as u64);
    let resolved = macos_ide_app_path_resolved();
    let main_patterns = macos_ide_main_patterns(resolved.as_deref());
    let bundle_patterns = macos_ide_bundle_patterns(resolved.as_deref());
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
                "[codebuddy-ide] osascript quit failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        None => eprintln!("[codebuddy-ide] osascript quit timed out"),
        _ => {}
    }

    let graceful = Duration::from_secs(8).min(remaining());
    let _ = process::wait_macos_main_gone(&main_patterns, graceful);

    let bundle_pids = process::macos_pids_by_patterns(&bundle_patterns);
    if !bundle_pids.is_empty() {
        eprintln!(
            "[codebuddy-ide] killing {} bundle process(es)…",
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
        "CodeBuddy 进程无法完全关闭（残留进程: {}）。请手动执行: kill -9 {}",
        pids.join(", "),
        pids.join(" ")
    ))
}

/// 优雅关闭 CodeBuddy IDE → 超时只强杀无窗口残留 → 报错点名残留 PID（+ 窗口标题）。
///
/// 关闭手段分两类（理由见 `process::win_close` 的模块注释）：
/// - 有可见窗口的 PID → `SC_CLOSE`（等价用户点 ✕，保存提示由 IDE 自己弹），**不发** `taskkill`；
/// - 没有可见窗口的 PID → 保持旧行为，`taskkill /PID /T`（不带 `/F`）。
///
/// 超时后的 `/F` 只打给「此刻仍没有可见窗口」的残留 PID：对走保存流程的 IDE 强杀会丢
/// 用户未保存的编辑，宁可超时报错。
#[cfg(target_os = "windows")]
pub(super) fn close_codebuddy_ide_windows(timeout_secs: i64) -> Result<(), String> {
    let rows = windows_ide_process_rows();
    if rows.is_empty() {
        return Ok(());
    }
    let pids: Vec<u32> = rows.iter().map(|r| r.pid).collect();

    // **必须在任何破坏性动作之前**：真正致命的是「目标自己怎么退」（退出时关掉它的 Job /
    // 控制台会话，会把从它启动的本工具一起收走），用不用 `/T` 都一样。
    let guard = process::inspect_self(&pids);
    match &guard.risk {
        process::SelfTreeRisk::InTargetTree { target_pid } => {
            return Err(process::in_target_tree_message("CodeBuddy", *target_pid));
        }
        process::SelfTreeRisk::InHostTree {
            host_pid,
            host_name,
        } => {
            return Err(process::in_host_tree_message(
                "CodeBuddy",
                host_name,
                *host_pid,
            ));
        }
        process::SelfTreeRisk::Unknown { reason } => {
            return Err(process::unknown_ancestors_message("CodeBuddy", reason));
        }
        process::SelfTreeRisk::Clear => {}
    }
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
        "CodeBuddy",
        &leftover,
        &titles,
    ))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(super) fn close_codebuddy_ide_linux(timeout_secs: i64) -> Result<(), String> {
    let pids = linux_codebuddy_ide_pids();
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
        "CodeBuddy 进程无法关闭（残留进程: {}）。请手动执行: kill -9 {}",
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

pub fn close_codebuddy_ide(timeout_secs: i64) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        close_codebuddy_ide_macos(timeout_secs)
    }
    #[cfg(target_os = "windows")]
    {
        close_codebuddy_ide_windows(timeout_secs)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        close_codebuddy_ide_linux(timeout_secs)
    }
}

#[cfg(target_os = "macos")]
pub(super) fn validate_macos_ide_startup(app: &Path) -> Result<(), String> {
    let main_patterns = macos_ide_main_patterns(Some(app));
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
                "CodeBuddy 启动后立即退出（疑似残留单例锁）。请先手动打开一次 CodeBuddy（路径: {}）",
                app.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(format!(
        "启动 CodeBuddy 超时，未能确认运行（路径: {}）。请先手动打开一次 CodeBuddy。",
        app.display()
    ))
}

#[cfg(target_os = "macos")]
pub(super) fn launch_codebuddy_ide_macos() -> Result<(), String> {
    let app = macos_ide_app_path_resolved().ok_or_else(|| {
        "未找到 CodeBuddy 应用（尝试路径: /Applications/CodeBuddy.app）。请先手动打开一次 CodeBuddy 后重试。".to_string()
    })?;
    if !process::is_app_bundle(&app) {
        return Err(format!(
            "未找到 CodeBuddy 应用（尝试路径: {}）。请先手动打开一次 CodeBuddy 后重试。",
            app.display()
        ));
    }

    let bundle_patterns = macos_ide_bundle_patterns(Some(&app));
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
                "启动 CodeBuddy 失败: {reason}（路径: {}）",
                app.display()
            ));
        }
        None => {
            return Err(format!(
                "启动 CodeBuddy 失败: open 超时（路径: {}）",
                app.display()
            ));
        }
    }

    validate_macos_ide_startup(&app)
}

pub fn launch_codebuddy_ide() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        launch_codebuddy_ide_macos()
    }
    #[cfg(target_os = "windows")]
    {
        let exe = windows_ide_exe_path_resolved().ok_or_else(|| {
            "未找到 CodeBuddy 程序（尝试路径: %LOCALAPPDATA%\\Programs\\CodeBuddy\\CodeBuddy.exe 或 %LOCALAPPDATA%\\Programs\\WorkBuddy Code\\WorkBuddy Code.exe）。请在 Windows 上打开 CodeBuddy 后重试。".to_string()
        })?;
        if !is_existing_ide_exe(&exe) {
            return Err(format!(
                "未找到 CodeBuddy 程序（尝试路径: {}）。请在 Windows 上打开 CodeBuddy 后重试。",
                exe.display()
            ));
        }
        persist_ide_app_cache(&exe);
        process::cmd_builder(&exe)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("启动 CodeBuddy 失败: {e}（路径: {}）", exe.display()))?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let exe = codebuddy_ide_app_path().ok_or_else(|| {
            "未找到 CodeBuddy 可执行文件（尝试路径: /usr/bin/codebuddy）。请先手动打开一次。"
                .to_string()
        })?;
        process::cmd_builder(&exe)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("启动 CodeBuddy 失败: {e}（路径: {}）", exe.display()))?;
        Ok(())
    }
}

/// 切换 CodeBuddy IDE 账号：关进程 → 注入 secret → 启动。
pub fn switch_account(account_id: &str, restart: bool) -> Result<Value, String> {
    let (acc, data_dir) = validate_switch_target(account_id)?;
    // owner 前置闸放在关闭 IDE 之前（与桌面端 execute.rs 同序）：被拦时不关客户端。
    precheck_ide_switch(
        CodeBuddyIdeFlavor::Intl,
        account_id,
        &acc,
        super::active_intl_ide_uid().as_deref(),
        Some(&data_dir),
    )?;

    if restart {
        eprintln!("[codebuddy-ide] closing CodeBuddy…");
        close_codebuddy_ide(20)?;
    }

    inject_session_and_finish(account_id, &acc, &data_dir, restart)
}

/// 切换前置校验：账号存在 + 是国际版（WorkBuddy AI）账号 + `access_token` 非空 + 用户数据目录存在。
///
/// 必须在关闭 IDE **之前**执行：账号不存在、档位不符、token 为空、数据目录缺失这类「无论
/// 怎么关都注定失败」的目标，不该让用户的 IDE 被关掉。幂等且廉价，注入前会再次使用返回的数据目录。
pub(crate) fn validate_switch_target(account_id: &str) -> Result<(Value, PathBuf), String> {
    let acc =
        account::find_account(account_id).ok_or_else(|| format!("账号不存在: {account_id}"))?;
    if WbVariant::from_account(&acc) != WbVariant::Ai {
        return Err("国际版 CodeBuddy IDE 只能切换国际版（WorkBuddy AI）账号".to_string());
    }
    let token = get_str(&acc, "access_token")
        .ok_or_else(|| "账号缺少 access_token，无法注入 CodeBuddy".to_string())?;
    if token.is_empty() {
        return Err("账号 access_token 为空".to_string());
    }

    let data_dir = intl_data_dir().ok_or_else(|| "无法定位 CodeBuddy 数据目录".to_string())?;
    if !data_dir.exists() {
        return Err(format!(
            "未找到 CodeBuddy 用户数据目录（{}）。请先手动打开 CodeBuddy 并登录一次。",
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
    let captured = match vscode_cn_inject::handoff::capture_previous(
        vscode_cn_inject::CodeBuddyIdeFlavor::Intl,
        acc,
        Some(data_dir),
    ) {
        Ok(captured) => captured,
        Err(error) => {
            eprintln!("[codebuddy-ide] 保存登录态快照失败（降级为交接中）：{error}");
            false
        }
    };

    // 写入侧兜底收敛：先按 IDE 最新代次收敛 owner，再评估闸门（对齐国内版）。
    reconcile_ide_newer_generation(CodeBuddyIdeFlavor::Intl, account_id, acc, Some(data_dir));

    // 分槽前置闸（与桌面端同源判定）：只按 codebuddy_ide 槽 / shift 槽给出写回路径，
    // 另一客户端槽（workbuddy）与它互不影响。
    let is_current_live = current_uid_is_target(super::active_intl_ide_uid().as_deref(), acc);
    let write_path = match credential_owner::ide_switch_plan(acc, is_current_live) {
        Ok(path) => client_switch_path_to_ide_write_path(path),
        Err(error) => {
            crate::modules::error_log::record(
                "ide_switch_gate_blocked",
                "switch",
                &format!("flavor=intl accountId={account_id} reason={error}"),
            );
            if restart {
                eprintln!("[codebuddy-ide] 被前置闸拦截，重新拉起 CodeBuddy…");
                let _ = launch_codebuddy_ide();
            }
            return Err(format!("已阻止切换以保护客户端登录态：{error}"));
        }
    };

    // 切走的账号（当前 IDE 登录、非目标）：与桌面端 previous_live 同义，用于 owner 迁移标注。
    let target_uid = get_str(acc, "uid").unwrap_or_default();
    let previous_live = crate::modules::codebuddy_cn_ide::previous_live_account(
        CodeBuddyIdeFlavor::Intl,
        &target_uid,
        Some(data_dir),
    );
    // 先落所有权意图再写回（与桌面端 execute.rs 同序）。
    if let Err(error) = credential_owner::note_switch_outcome(
        acc,
        previous_live.as_ref(),
        captured,
        credential_owner::OwnerHolder::CodeBuddyIde,
    ) {
        eprintln!("[codebuddy-ide] 记录续期所有权失败（下一轮续期闸门可能拦截）：{error}");
    }
    if captured {
        if let Some(previous) = previous_live.as_ref() {
            if let Err(error) = credential_owner::note_handoff_snapshot(
                previous,
                credential_owner::OwnerHolder::CodeBuddyIde,
            ) {
                eprintln!("[codebuddy-ide] 记录快照所有权失败（下次切回可能走 OAuth）：{error}");
            }
        }
    }

    let (restored, db_path) = match write_path {
        IdeWritePath::Noop => {
            eprintln!("[codebuddy-ide] 目标已是当前登录账号，跳过 secret 写入");
            let path = data_dir
                .join("User")
                .join("globalStorage")
                .join("state.vscdb");
            (false, path)
        }
        IdeWritePath::Snapshot => {
            let restored_path = vscode_cn_inject::handoff::restore_for_switch(
                vscode_cn_inject::CodeBuddyIdeFlavor::Intl,
                acc,
                Some(data_dir),
            )?;
            let Some(path) = restored_path else {
                return Err(
                    "登录态快照在处理过程中失效，已中止切换；请重新登录该账号后重试".to_string(),
                );
            };
            eprintln!("[codebuddy-ide] 已按登录态快照恢复（切回免 OAuth）");
            (true, path)
        }
        IdeWritePath::Plaintext => {
            // 与刷新侧共用 credentials 写锁，锁内重读账号库校验快照未被刷新超越。
            let _write_lock = crate::modules::auth_file::try_acquire_credential_write_lock()?;
            crate::modules::codebuddy_cn_ide::verify_plaintext_snapshot_current(acc, account_id)?;
            let session = build_session_json(acc);
            eprintln!("[codebuddy-ide] injecting secret…");
            let path = inject_intl_secret(&session, Some(data_dir)).map_err(|err| {
                if err.contains("Safe Storage") || err.contains("Keychain") {
                    format!(
                        "注入登录状态失败：{err}\n\n请先手动打开 CodeBuddy 并登录一次，确保 Keychain 中存在「CodeBuddy Safe Storage」条目后再试。"
                    )
                } else {
                    err
                }
            })?;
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
        eprintln!("[codebuddy-ide] launching CodeBuddy…");
        launch_codebuddy_ide()?;
    }

    // 「最近切换」时间戳（issue #184）：secret 已注入、当前账号已记录、（按需）已重启，
    // 切换确实生效后才写。位置与 `switch::execute` 一致——启动失败会让本函数返回 Err，
    // 那种情况下不记录，避免「提示失败但卡片显示刚切过」。
    // 失败只影响卡片徽标与排序，不得回滚已写入的 secret、不得把成功改成报错。
    let _ = account::touch_last_used(account_id, "codebuddy-ide");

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
            format!("已写入 CodeBuddy IDE 凭证（{}）；请手动重启 CodeBuddy 生效", account::account_display_name(acc))
        },
    }))
}
