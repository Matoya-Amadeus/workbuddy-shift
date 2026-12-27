// Learn more about Tauri commands at https://tauri.app/develop/calling-rust/
mod commands;
mod companion;
#[cfg(target_os = "macos")]
mod instance_lock;
mod pending_switch;
#[cfg(desktop)]
mod tray;
mod update_service;
mod watchdog;
mod webview_env;
#[cfg(target_os = "windows")]
mod windows_autostart;

use std::time::Duration;
use tauri::Emitter;
use wb_shift_core::modules;
use webview_env::apply_disable_gpu_flag;

const SCREENSHOT_DEMO_ENV: &str = "WB_SHIFT_SCREENSHOT_DEMO";

/// 命令行强制退出的精确整参（与 `--hidden` 同口径：整参相等，禁止子串匹配）。
const QUIT_ARG: &str = "--quit";

/// `WB_DEV_REAL_HOME=1`：明知故犯让开发构建跑真实数据（`scripts/dev-start.ps1` 的
/// 逃生开关）。设了它就不做沙箱兜底。
const REAL_HOME_ENV: &str = "WB_DEV_REAL_HOME";

pub(crate) fn is_screenshot_demo() -> bool {
    std::env::var(SCREENSHOT_DEMO_ENV).as_deref() == Ok("1")
}

/// 轮换推迟提示：桌面端先向前端推 `rotate-deferred`（应用内提示，窗口开着就能看到），
/// 再尽力投递系统通知（应用在托盘/后台时可见）。
///
/// 应用内提示不依赖系统通知权限：插件在开发态会把通知登记到「终端」名下，且投递失败
/// 无法观测（`show()` 恒返回 Ok），所以两者都发、以前者为准。
/// 其它形态由 core 的日志与 `notify` 返回字段承载，宿主不投递。
pub(crate) fn deliver_rotate_notify(app: &tauri::AppHandle, result: &serde_json::Value) {
    #[cfg(desktop)]
    {
        if let Some(notify) = result.get("notify") {
            let _ = app.emit("rotate-deferred", notify.clone());
            tray::notify_rotate_deferred(app, notify);
        }
    }
    #[cfg(not(desktop))]
    {
        let _ = (app, result);
    }
}

/// 广播「CodeBuddy CLI 认证状态可能已变」，让前端立即重读。
///
/// 保活刷新会先批量改写账号库里的 token、再异步同步回 `settings.json`；这个窗口里
/// 状态接口会短暂读到「账号库已换新、settings 未跟上」。刷新前后各广播一次，
/// 前端就能把旧判断及时收敛，而不是等下一次页面重挂载。
pub(crate) fn notify_codebuddy_cli_updated(app: &tauri::AppHandle) {
    #[cfg(desktop)]
    {
        let _ = app.emit("codebuddy-cli-updated", ());
    }
    #[cfg(not(desktop))]
    {
        let _ = app;
    }
}

/// 后台循环：自动签到启动即核验，之后按 core 计算的下一轮延迟睡眠（未设置
/// 签到时间段时固定 30 分钟）；自动轮换每 30 秒检查；保活启动即跑并每小时执行；
/// 限额 hook 信号每秒轮询一次（入账即通知前端）；限额 hook 启动时后台默认接入。
fn spawn_background_loops(app: tauri::AppHandle) {
    let rotate_app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = modules::config::compact_checkin_logs() {
            eprintln!("[签到] 历史日志整理失败: {error}");
        }
        let _ =
            modules::checkin::run_checkin_cycle(modules::checkin::CheckinCycleMode::StartupVerify)
                .await;
        loop {
            tokio::time::sleep(modules::checkin::next_cycle_delay()).await;
            let _ = modules::checkin::run_checkin_cycle(
                modules::checkin::CheckinCycleMode::PeriodicRecovery,
            )
            .await;
        }
    });

    // 派猫猫旅行：启动即派发，之后周期性补派（并重试 no-buddy / 瞬时错误）。
    // 档位过滤在 core（`travel_capable_accounts`）：不支持成长中心的档位不会发请求。
    tauri::async_runtime::spawn(async move {
        let _ = modules::travel::run_travel_cycle().await;
        loop {
            tokio::time::sleep(modules::travel::TRAVEL_RETRY_INTERVAL).await;
            let _ = modules::travel::run_travel_cycle().await;
        }
    });

    // 旅行领取：启动立刻查一轮（避免重启后空等 15 分钟漏领），之后按周期检查。
    tauri::async_runtime::spawn(async move {
        let _ = modules::travel::run_travel_claim_cycle().await;
        loop {
            tokio::time::sleep(modules::travel::TRAVEL_CLAIM_INTERVAL).await;
            let _ = modules::travel::run_travel_claim_cycle().await;
        }
    });

    tauri::async_runtime::spawn(async move {
        let mut last_rotate_at: i64 = 0;
        loop {
            // 自动轮换（CodeBuddy CLI）：按配置间隔执行
            let rotate_cfg = modules::config::load_auto_rotate_config();
            if rotate_cfg.get("enabled").and_then(|v| v.as_bool()) == Some(true) {
                let interval_minutes = rotate_cfg
                    .get("check_interval_minutes")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(5)
                    .max(1);
                let now = modules::config::now_ms();
                if now - last_rotate_at >= interval_minutes * 60_000 {
                    last_rotate_at = now;
                    let result = modules::rotate::run_rotate_cycle().await;
                    deliver_rotate_notify(&rotate_app, &result);
                }
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });

    let keepalive_app = app.clone();
    tauri::async_runtime::spawn(async move {
        // 扫描间隔只在 `config::KEEPALIVE_SCAN_INTERVAL` 定义一次：core 的重复轮次窗口
        // 与这里、以及 server 的循环必须同源，否则「刚跑过」的窗口与真实节奏对不上。
        let mut interval = tokio::time::interval(modules::config::KEEPALIVE_SCAN_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
            // 保活会批量改写账号凭据并同步回 settings.json，刷新前后广播维持既有语义。
            notify_codebuddy_cli_updated(&keepalive_app);
            let result = modules::refresh::run_keepalive_cycle().await;
            #[cfg(desktop)]
            tray::notify_keepalive_overdue(&keepalive_app, &result);
            #[cfg(not(desktop))]
            let _ = result;
            notify_codebuddy_cli_updated(&keepalive_app);
            interval.tick().await;
        }
    });

    // 兜底复核（R14 T25）：每 6 小时扫一轮「已标记但未确认」的账号。
    // 与 server 同一条 core 实现；启动后先等 60 秒，避开启动瞬间的保活/签到/旅行并发。
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let mut interval = tokio::time::interval(modules::refresh::RELOGIN_VERIFY_SWEEP_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // 第一拍立即返回；先消费掉，否则启动时会连扫两轮。
        interval.tick().await;
        loop {
            let _ = modules::refresh::run_relogin_verify_sweep().await;
            interval.tick().await;
        }
    });

    // 统一更新服务：首次 15 秒后检查一次，之后每 30 分钟（未带 force，走 core 的
    // 6 小时缓存）。检查由 Rust 常驻，替代前端 30 分钟轮询：轻量模式 / 主窗口关闭时
    // 同样在跑，托盘菜单随时反映最新阶段。
    update_service::spawn_periodic_check(app.clone());

    // 限额 hook 信号：轮询 `~/.workbuddy-shift/hook-events.jsonl`（CLI / WorkBuddy 的 429 当轮
    // 由客户端 hook 追加），入账后通知前端立即拉取。轻量模式下窗口销毁但进程仍在，
    // 状态由后端持有（见 `rate_limit_events.rs`）。
    modules::rate_limit_events::spawn_watcher(move || {
        let _ = app.emit("rate-limits-updated", serde_json::json!({}));
    });

    // 默认接入：后台线程自动安装 hook（幂等、非阻塞、失败静默）。
    // 前置条件（开关开启 / 用户没卸载过 / 存在客户端 / 未装全）由 core 判定；
    // 装上了就作废扫描缓存——扫描范围从全量收窄到「未注册的来源」。
    std::thread::spawn(|| {
        if modules::rate_limit_hook::auto_install_on_startup() {
            modules::limits::invalidate_scan_cache();
        }
    });
}

/// 开发构建（`tauri dev`）默认进沙箱：开发者绕过启动器直接 `npm run tauri dev`
/// 也不会碰到真实用户数据。
///
/// 判据用 `tauri::is_dev()`（= 未启用 `tauri/custom-protocol`）而不是
/// `cfg!(debug_assertions)`：`tauri build --debug` 同样带 `debug_assertions`，但那是
/// 打包产物，绝不能改它的数据目录。
///
/// 两种「显式指定」优先，兜底一律让路：
/// - `WB_SHIFT_HOME` 非空 → 原样生效（启动器设的 D 盘沙箱必须优先）；
/// - `WB_DEV_REAL_HOME=1` → 明知故犯跑真实数据（启动器 `dev-start.ps1` 的逃生开关，
///   那条路径下启动器不设 `WB_SHIFT_HOME`，这里若不认就会把它悄悄改成沙箱）。
///
/// 打印一行到 stderr，方便排查「数据去哪了」。
///
/// 必须在 `tauri::Builder` 构建、任何路径解析、单实例插件初始化之前调用：之后所有
/// `config::home_dir()` 派生出来的路径（账号库 / 会话 / hook 事件 / 备份）都要看到它。
fn sandbox_dev_home() {
    if !tauri::is_dev() {
        return;
    }
    if std::env::var(REAL_HOME_ENV).as_deref() == Ok("1") {
        eprintln!("[dev] WB_DEV_REAL_HOME=1: using the real home directory");
        return;
    }
    let home_env_var = modules::config::HOME_ENV_VAR;
    let already_overridden = std::env::var_os(home_env_var).is_some_and(|value| !value.is_empty());
    if already_overridden {
        return;
    }
    let dev_home = modules::config::dev_home_dir();
    std::env::set_var(home_env_var, &dev_home);
    eprintln!("[dev] sandbox home: {}", dev_home.display());
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(windows)]
    {
        // 抑制关键错误对话框与 WER 崩溃框（SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX）：
        // 崩溃不再弹系统错误框、不留 0 线程 0 句柄的僵尸条目。非 Windows 整段不编译。
        unsafe {
            use windows_sys::Win32::System::Diagnostics::Debug::{
                SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX,
            };
            windows_sys::Win32::System::Diagnostics::Debug::SetErrorMode(
                SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX,
            );
        }
    }
    apply_disable_gpu_flag();
    sandbox_dev_home();

    let mut builder = tauri::Builder::default();

    // 单实例互斥必须最先注册：`Builder::build()` 按注册顺序 initialize_plugins，
    // 插件 setup 命中已有实例会直接 `std::process::exit(0)`，因此第二个进程在
    // 建主窗口 / 建托盘图标 / 起后台循环之前就已退出，不会产生账号侧副作用。
    #[cfg(desktop)]
    {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            // 精确整参 `--quit`：已有实例收到后直接退出，不看忙态、不做子串匹配。
            if args.iter().any(|arg| arg == QUIT_ARG) {
                modules::error_log::record("tray", "用户强制退出（--quit）", "命令行 --quit 触发");
                app.exit(0);
                return;
            }
            tray::on_second_instance(app, args);
        }));
    }

    builder = builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init());

    #[cfg(desktop)]
    if !is_screenshot_demo() {
        builder = builder.plugin(companion_desktop::init(companion::config()));
    }

    #[cfg(desktop)]
    {
        let autostart = tauri_plugin_autostart::Builder::new()
            .app_name(commands::STARTUP_APP_NAME)
            .arg(tray::SILENT_STARTUP_ARG);
        #[cfg(target_os = "macos")]
        let autostart =
            autostart.macos_launcher(tauri_plugin_autostart::MacosLauncher::LaunchAgent);
        builder = builder.plugin(autostart.build());
        builder = builder.on_window_event(tray::on_window_event);
    }

    let app = builder
        // 桌面端本机偏好（closeToTray）：启动时从磁盘读一次，事件路径只读内存原子值。
        .manage(commands::CloseToTrayState::from_disk())
        .setup(|app| {
            #[cfg(desktop)]
            {
                // 插件已在 initialize_plugins 阶段决定 notify-or-exit；此处只兜底
                // 插件漏掉的 macOS 竞态。必须在 tray::setup 之前：拿不到锁的第二
                // 实例不能先建出托盘图标。不得放到 run() 开头，否则会抢在插件
                // notify 之前拦下正常第二实例，丢掉「再点开 → 既有窗口弹出」。
                #[cfg(target_os = "macos")]
                instance_lock::acquire_or_exit(app.handle());
                tray::setup(app)?;
                // 主窗口由配置创建为不可见；在事件循环呈现前决定本次启动是否静默。
                // 仅系统自启（精确 `--hidden` 参数）进入静默托盘，普通启动立即显示主窗口。
                tray::setup_startup_visibility(
                    app.handle(),
                    tray::is_silent_startup(std::env::args()),
                );
                // 主线程停顿心跳（A2）：每秒投一拍，>5 秒无消费写 `[watchdog]` 日志。
                watchdog::spawn(app.handle().clone());
                // 发版后验收专用：`--smoke-self-update` + `WB_SHIFT_SMOKE_SELF_UPDATE=1`
                // 双闸门满足时后台跑一遍真实的应用内升级（仅 CI 使用，不进任何用户文档）。
                // 闸门不满足时 `maybe_spawn` 的第一条语句即返回，默认启动零行为变化。
                update_service::maybe_spawn(app.handle());
            }
            // ISS-06：启动时消费上次异常退出标记。有记录才向前端发横幅事件；无记录静默；
            // 读取 / 解析失败只记日志，不阻断启动（一次文件读，不影响启动性能）。
            match modules::runtime_marker::take_unclean(None) {
                Ok(Some(unclean)) => {
                    let suggestion = match unclean.suggestion {
                        modules::runtime_marker::MarkerNextStep::ViewLogs => "viewLogs",
                        modules::runtime_marker::MarkerNextStep::RetryOperation => "retryOperation",
                    };
                    let _ = app.handle().emit(
                        "unclean-exit",
                        serde_json::json!({
                            "operation": unclean.operation,
                            "startedAt": unclean.started_at,
                            "suggestion": suggestion,
                        }),
                    );
                }
                Ok(None) => {}
                Err(error) => {
                    eprintln!("[runtime-marker] 读取异常退出标记失败（不影响启动）：{error}");
                }
            }
            // README 截图模式只渲染前端虚构数据，禁止读取账号后执行签到、轮换或保活。
            if !is_screenshot_demo() {
                spawn_background_loops(app.handle().clone());
                // ISS-03：接上一轮被 self_guard 拒绝、落盘待续跑的切号请求（窗口内、幂等）。
                let resume_app = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    pending_switch::resume_if_pending(&resume_app);
                });
                // ISS-09：启动环境自检（探测路径 / 数据目录可写 / WebView2 子进程 / WMI），
                // 失败项进错误日志与诊断包；只记录结论，不据此改业务行为。
                tauri::async_runtime::spawn(async {
                    let facts = wb_shift_core::modules::process::env_self_check();
                    let failed: Vec<String> = facts
                        .as_array()
                        .map(|items| {
                            items
                                .iter()
                                .filter(|item| {
                                    item.get("ok").and_then(|v| v.as_bool()) != Some(true)
                                })
                                .map(|item| {
                                    let probe =
                                        item.get("probe").and_then(|v| v.as_str()).unwrap_or("?");
                                    let detail =
                                        item.get("detail").and_then(|v| v.as_str()).unwrap_or("");
                                    format!("{probe}: {detail}")
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let summary = if failed.is_empty() {
                        "环境自检全部通过".to_string()
                    } else {
                        format!("环境自检未通过：{}", failed.join("；"))
                    };
                    modules::error_log::record("startup", "环境自检", &summary);
                    eprintln!("[startup] {summary}");
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_status,
            commands::dev_environment,
            commands::get_accounts,
            // issue #74 / T12：客户端安装位置（手动指定 + 解析链）。
            commands::get_client_paths,
            commands::save_client_path,
            commands::reset_client_path,
            commands::get_codebuddy_cli_status,
            commands::open_client,
            commands::prepare_workbuddy_login,
            commands::prepare_codebuddy_ide_login,
            commands::prepare_vscode_ext_login,
            commands::install_codebuddy_cli_helper,
            commands::switch_codebuddy_cli_account,
            commands::get_codebuddy_cn_ide_status,
            commands::switch_codebuddy_cn_ide_account,
            commands::detect_codebuddy_cn_ide_account,
            commands::list_codebuddy_ide_sessions,
            commands::codebuddy_ide_session_links_preview,
            commands::get_vscode_ext_status,
            commands::switch_vscode_ext_account,
            commands::detect_vscode_ext_account,
            commands::list_vscode_sessions,
            commands::vscode_session_links_preview,
            commands::get_codebuddy_ide_status,
            commands::switch_codebuddy_ide_account,
            commands::list_codebuddy_intl_ide_sessions,
            commands::codebuddy_intl_ide_session_links_preview,
            commands::detect_codebuddy_ide_account,
            commands::get_jetbrains_status,
            commands::switch_jetbrains_account,
            commands::detect_jetbrains_account,
            commands::delete_account,
            commands::update_account_display,
            commands::oauth_start,
            commands::oauth_status,
            commands::import_local,
            commands::export_accounts,
            commands::export_accounts_to_path,
            commands::preview_import_accounts,
            commands::import_accounts,
            commands::export_accounts_encrypted,
            commands::import_accounts_encrypted,
            commands::switch_account,
            commands::list_sessions,
            commands::list_account_sessions,
            commands::list_workbuddy_projects,
            commands::list_switch_workbuddy_projects,
            commands::preview_workbuddy_project,
            commands::apply_workbuddy_project,
            commands::report_unsupported_webview,
            commands::automation_sync_enabled,
            commands::automation_sync_set_enabled,
            commands::automation_tasks_summary,
            commands::copy_sessions,
            commands::copy_sessions_cross,
            commands::preview_session_copy,
            commands::session_links_preview,
            commands::session_pending_writes,
            commands::session_discard_write,
            commands::session_links_preview_cross,
            commands::session_sync_cross,
            commands::list_session_groups,
            commands::get_session_group,
            commands::get_group_divergence_diff,
            commands::preview_session_group_pair,
            commands::sync_session_group_pair,
            commands::sync_session_group_unify,
            commands::sync_session_group_safe_batch,
            commands::sync_all_session_groups_safe,
            commands::add_session_group_member,
            commands::copy_linked_sessions,
            commands::vscode_restart_precheck,
            commands::jetbrains_restart_precheck,
            commands::unlink_session_group_member,
            commands::delete_session_group,
            commands::delete_session_groups,
            commands::prune_session_groups,
            commands::repair_session_links,
            commands::clear_session_group_cache,
            commands::legacy_link_import_status,
            commands::legacy_link_import_preview,
            commands::legacy_link_import_apply,
            commands::legacy_link_import_dismiss,
            commands::open_permission_settings,
            commands::check_auth_permission,
            commands::reveal_app_in_finder,
            commands::get_checkin_status,
            commands::get_credit_expiry,
            commands::get_credit_statistics,
            commands::get_token_statistics,
            commands::get_token_history_config,
            commands::save_token_history_config,
            commands::clear_deleted_token_history,
            commands::get_rate_limits,
            commands::get_rate_limit_hook_status,
            commands::install_rate_limit_hook,
            commands::uninstall_rate_limit_hook,
            commands::get_rate_limit_config,
            commands::save_rate_limit_config,
            commands::checkin,
            commands::checkin_all,
            commands::run_daily_activity,
            commands::get_auto_checkin_config,
            commands::save_auto_checkin_config,
            commands::get_checkin_logs,
            commands::get_travel_status,
            commands::get_auto_travel_config,
            commands::save_auto_travel_config,
            commands::refresh_account_token,
            commands::run_keepalive_now,
            // Q15：后台保活状态（只读）。与 `GET /api/keepalive/state` 同源同形。
            commands::get_keepalive_state,
            // R14 T01：总览页手动/后台续期记录（只读）。与 `GET /api/refresh-activity` 同源。
            commands::get_refresh_activity,
            commands::storage_scan,
            commands::storage_sessions,
            commands::storage_clean,
            commands::storage_trash,
            commands::storage_trash_restore,
            commands::storage_trash_purge,
            commands::storage_reveal,
            commands::storage_revalidate,
            commands::refresh_official_usage,
            commands::save_text_file,
            commands::save_bytes_file,
            commands::get_settings_sync_status,
            commands::save_settings_sync_config,
            commands::preview_settings_sync,
            commands::sync_settings,
            commands::list_settings_sync_backups,
            commands::restore_settings_sync_backup,
            commands::get_auto_rotate_config,
            commands::save_auto_rotate_config,
            commands::rotate_status,
            commands::run_rotate,
            commands::get_rotate_logs,
            commands::get_data_dir,
            commands::export_settings_bundle,
            commands::import_settings_bundle,
            commands::get_github_config,
            commands::save_github_config,
            commands::check_update,
            commands::update_state,
            commands::update_download,
            commands::update_restart,
            commands::relaunch_app,
            commands::get_launch_at_login_enabled,
            commands::set_launch_at_login_enabled,
            commands::record_notification,
            commands::list_notifications,
            commands::clear_notifications,
            commands::log_error,
            commands::get_error_log_path,
            commands::reveal_error_log,
            commands::get_diagnostics_report,
            commands::export_diagnostics,
            commands::get_credential_config,
            commands::save_credential_config,
            // T08/T09/T10：续期主机 / 只读副机与每账号凭据所有权（CONTRACT-V2-FROZEN 第 4 节）。
            // 命令名 = ROUTES key = HTTP 路径三处逐字一致；全部 async + spawn_blocking。
            commands::get_renewal_policy,
            commands::save_renewal_policy,
            commands::get_renewal_ownership,
            commands::claim_renewal_handoff,
            companion::get_companion_enabled,
            companion::set_companion_enabled,
            companion::open_companion_settings,
            commands::get_close_to_tray_enabled,
            commands::set_close_to_tray_enabled,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|_app_handle, event| {
        #[cfg(desktop)]
        {
            // 点击 Dock / Finder 再次激活已运行实例：窗口已隐藏到托盘时显示主窗口。
            // `Reopen` 在主线程派发，可直接调用窗口路径。
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen {
                has_visible_windows: false,
                ..
            } = &event
            {
                tray::show_main_window_on_reopen(_app_handle);
            }
            tray::on_run_event(event);
        }
    });
}
