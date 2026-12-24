//! 统一更新服务：检查 / 下载 / 安装重启的单一状态机。
//!
//! 托盘与前端弹窗共用同一份快照：状态变更统一经 [`set_phase`] 写快照 → emit
//! `update-state` → 刷新托盘菜单；前端只订阅事件，不再自己调用 JS 版 updater。
//! 主窗口关闭（轻量模式、隐藏到托盘）时托盘仍可独立走完 检查 → 下载 → 重启。
//!
//! 检查复用 `wb_shift_core::modules::update::update_check`（release 资产端点 + 302 兜底，
//! 不占 GitHub API 配额）；下载走 tauri-plugin-updater 的 Rust API（签名校验在
//! `Update::download` 内部完成），代理取自 `update::load_github_config()` 的 `proxy`。
//!
//! **安装时机**：下载完成的包暂存在内存（`PACKAGE`），由用户点「重启以完成升级」时才
//! 安装。Windows NSIS 安装器要求应用退出后才能完成安装，下载即安装等于强制自动重启；
//! macOS 安装可能触发 `/Applications` 写授权，放在用户主动动作时语义才自然。

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Runtime};
use tauri_plugin_updater::UpdaterExt;

use wb_shift_core::modules::config::now_secs;
use wb_shift_core::modules::error_log;
use wb_shift_core::modules::update;

mod download;
mod install;
mod smoke;
mod state;
mod tray_bridge;

pub use download::*;
pub use install::*;
pub use smoke::*;
pub use state::*;
pub(crate) use tray_bridge::*;

// ---------------------------------------------------------------------------
// 互斥
// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// 快照读写（无宿主依赖：单测直接驱动这一层）
// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// 对外能力
// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// 下载 / 安装内部实现
// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// 宿主出口：广播 / 托盘刷新 / tooltip / 通知
// ---------------------------------------------------------------------------
/// 后台首次检查延迟：启动 15 秒后（替代前端 30 分钟轮询的首屏延迟）。
pub const FIRST_CHECK_DELAY: Duration = Duration::from_secs(15);

/// 后台检查间隔（30 分钟）。
pub const CHECK_INTERVAL: Duration = Duration::from_secs(30 * 60);

const BUSY_MESSAGE: &str = "更新任务正在进行中，请稍候";

/// 检查总预算：core 内部最坏 20s（三条清单并行 12s + 302 兜底 8s），再留 4s 余量。
const CHECK_BUDGET: Duration = Duration::from_secs(24);

/// 并发检查的去重窗口：后到的调用直接复用同一结果，不再发第二次网络请求。
const CHECK_DEDUPE_SECS: i64 = 5;

const CHECK_TIMEOUT_MESSAGE: &str = "检查更新超时（24 秒），请检查网络或更新代理后重试";

const NO_PACKAGE_MESSAGE: &str = "没有可安装的更新包，请先下载更新包";

const DEMO_DOWNLOAD_MESSAGE: &str = "演示模式已跳过更新下载";

const DEMO_RESTART_MESSAGE: &str = "演示模式已跳过更新安装";

/// 检查的 single-flight 闸门：同一时刻只允许一个检查在跑，后到者排队后复用结果。
///
/// 检查是幂等的，不能因为「后台 15 秒检查」正在跑就拒绝用户的手动检查（第 2 条）。
static CHECK_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 最近一次检查结果 `(完成时刻, 返回值)`，用于并发去重。
static LAST_CHECK: Mutex<Option<(i64, Value)>> = Mutex::new(None);

/// 检查更新：走状态机（Checking → Available / UpToDate / Error），返回与旧
/// `check_update` 完全同形的结果（前端展示与 webui 侧契约不变）。
///
/// - **single-flight**：并发调用排队，5 秒内复用同一结果，只发一次网络请求；
/// - **总预算 24s**：超时返回明确文案，不再无限转圈；
/// - 不占用下载/安装互斥：后台检查进行中仍可点「下载」或「重启」。
pub async fn check<R: Runtime>(app: &AppHandle<R>, proxy: Option<&str>, force: bool) -> Value {
    let _gate = CHECK_GATE.lock().await;

    if let Some((at, value)) = last_check_within(CHECK_DEDUPE_SECS) {
        eprintln!("[更新] 复用 {}s 内的检查结果", now_secs() - at);
        return value;
    }

    eprintln!("[更新] 检查更新（force={force}）");
    set_phase(app, begin_check());
    let result = match tokio::time::timeout(CHECK_BUDGET, update::update_check(proxy, force)).await
    {
        Ok(value) => value,
        Err(_) => {
            error_log::record(
                "backend",
                "检查更新超时",
                &format!("budget={}s", CHECK_BUDGET.as_secs()),
            );
            json!({
                "ok": false,
                "error": CHECK_TIMEOUT_MESSAGE,
                "message": CHECK_TIMEOUT_MESSAGE,
                "releaseUrl": release_url(),
            })
        }
    };
    remember_check_result(&result);
    let snapshot = set_phase(app, apply_check_result(&result));
    eprintln!(
        "[更新] 检查结果：{:?} latest={:?}",
        snapshot.phase, snapshot.latest
    );

    // R5-03：主窗口不在前台（最小化 / 隐藏到托盘 / 轻量模式下窗口已销毁）时补一条
    // 系统通知。窗口在前台时不发——卡片已经在右下角。同版本只发一次，见
    // `notify_decision` 的去重规则。
    let _ = notify_available(app, &snapshot);

    // 有新版时后台预热 updater 句柄：下载阶段直接复用，避免「检查通过、下载再 check 失败」。
    // 异步进行且失败只记日志——预热失败不应让检查结果变成错误。
    if result.get("ok").and_then(Value::as_bool) == Some(true)
        && result.get("hasUpdate").and_then(Value::as_bool) == Some(true)
    {
        let app = app.clone();
        let proxy = proxy.map(str::to_string);
        tauri::async_runtime::spawn(async move {
            if let Err(error) = prefetch_update_handle(&app, proxy.as_deref()).await {
                error_log::record("backend", "更新句柄预热失败", &error);
            }
        });
    }
    result
}

fn last_check_within(seconds: i64) -> Option<(i64, Value)> {
    let guard = LAST_CHECK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (at, value) = guard.as_ref()?;
    (now_secs() - at < seconds).then(|| (*at, value.clone()))
}

fn remember_check_result(value: &Value) {
    let mut guard = LAST_CHECK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some((now_secs(), value.clone()));
}

/// BUSY 的可读文案：带上占用类型与已持续时间，避免「更新任务正在进行中」这种无信息提示。
pub(crate) fn busy_message() -> String {
    match busy_info() {
        (Some(kind), Some(since)) => {
            let label = if kind == "install" {
                "安装"
            } else {
                "下载"
            };
            format!(
                "已有更新{label}任务正在进行（已 {}s），请稍候",
                (now_secs() - since).max(0)
            )
        }
        _ => BUSY_MESSAGE.to_string(),
    }
}

/// 后台定时检查：首次延迟 [`FIRST_CHECK_DELAY`]，之后每 [`CHECK_INTERVAL`] 一次。
///
/// 常驻循环随进程存活，轻量模式（WebView 销毁）与主窗口关闭时同样在跑；
/// 未带 force 走 core 的 6 小时缓存，因此多数轮次不发网络请求。
///
/// 每轮先读 `github_config.json` 的 `autoCheck`：设置页关掉「启动时检查更新」后，
/// 下一轮起不再联网（sleep 保留，改回来即可恢复，不需要重启进程）。
pub fn spawn_periodic_check(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK_DELAY).await;
        loop {
            if update::auto_check_enabled() {
                let _ = check(&app, None, false).await;
            }
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::MutexGuard;

    /// 快照 / BUSY / PACKAGE 都是进程级单例，用例之间必须串行。
    ///
    /// **凡是会写全局状态的用例都必须先 `let _guard = lock();`**：`reset()` 之外，
    /// `mark_ready_to_restart` / `apply_check_result` / `begin_check` / `begin_download` /
    /// `fail_signature` / `fail` / `advance_progress` / `remember_notified_version` /
    /// `should_rebuild_menu`（写 `MENU_PROGRESS_BUCKET`）/ `BusyGuard` 都会改这些单例；
    /// `PACKAGE` 的三个写入口 `store_package` / `take_package` / `take_package_for_install`
    /// （以及直接拿 `package_cell()` 守卫的写法）同样算写全局，别漏。
    /// 漏锁不会稳定报错，而是和并发的另一个用例互相踩——2026-11 CI 上
    /// `signature_failure_requires_manual_install` 偶发 `left: Some("1.2.3")`、本机复现
    /// `check_result_carries_notes_…` 偶发 `left: Some(notes)` 都是同一个原因：唯一漏锁的
    /// `snapshot_serializes_camel_case_contract` 中途调了 `mark_ready_to_restart("1.2.3")`，
    /// 触发 `apply_check_result` 的 Downloading / ReadyToRestart 早退，把别人的快照顶掉。
    /// 纯函数用例（`percent_of` / `download_tooltip` / `notify_decision`）不读写全局，不需要锁。
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn lock() -> MutexGuard<'static, ()> {
        TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn reset() {
        *snapshot_cell()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = UpdateSnapshot::idle();
        BUSY.store(false, Ordering::Release);
        BUSY_SINCE.store(0, Ordering::Release);
        BUSY_KIND.store(0, Ordering::Release);
        *LAST_CHECK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *NOTIFIED_VERSION
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    #[test]
    fn phases_flow_idle_available_downloading_ready_to_restart() {
        let _guard = lock();
        reset();
        assert_eq!(snapshot().phase, UpdatePhase::Idle);

        assert_eq!(begin_check().phase, UpdatePhase::Checking);

        let available = apply_check_result(&json!({
            "ok": true,
            "latest": "9.9.9",
            "hasUpdate": true,
            "checkedAt": 1_700_000_000,
        }));
        assert_eq!(available.phase, UpdatePhase::Available);
        assert_eq!(available.latest.as_deref(), Some("9.9.9"));
        assert_eq!(available.checked_at, Some(1_700_000_000));

        let downloading = begin_download("9.9.9");
        assert_eq!(downloading.phase, UpdatePhase::Downloading);
        assert_eq!(downloading.latest.as_deref(), Some("9.9.9"));
        assert_eq!(downloading.percent, None);

        assert_eq!(advance_progress(30, Some(100)), Some(30));
        assert_eq!(snapshot().percent, Some(30));

        let ready = mark_ready_to_restart("9.9.9");
        assert_eq!(ready.phase, UpdatePhase::ReadyToRestart);
        assert_eq!(ready.percent, Some(100));
        assert_eq!(ready.latest.as_deref(), Some("9.9.9"));
    }

    #[test]
    fn check_without_update_lands_on_up_to_date() {
        let _guard = lock();
        reset();
        let snapshot =
            apply_check_result(&json!({"ok": true, "latest": "0.1.0", "hasUpdate": false}));
        assert_eq!(snapshot.phase, UpdatePhase::UpToDate);
        assert_eq!(snapshot.latest, None);
        assert!(snapshot.checked_at.is_some());
    }

    #[test]
    fn failed_check_lands_on_error_with_message() {
        let _guard = lock();
        reset();
        let snapshot = apply_check_result(&json!({
            "ok": false,
            "error": "网络请求失败",
            "message": "网络请求失败（code=-1）",
        }));
        assert_eq!(snapshot.phase, UpdatePhase::Error);
        assert_eq!(snapshot.message.as_deref(), Some("网络请求失败（code=-1）"));
        assert_eq!(snapshot.latest, None);
    }

    /// 已有目标版本时，复查失败必须回到 Available，不能清掉「升级到 vX」入口。
    #[test]
    fn failed_recheck_keeps_available_target() {
        let _guard = lock();
        reset();
        apply_check_result(&json!({
            "ok": true,
            "latest": "9.9.9",
            "hasUpdate": true,
        }));
        assert_eq!(begin_check().phase, UpdatePhase::Checking);
        assert_eq!(snapshot().latest.as_deref(), Some("9.9.9"));
        let snapshot = apply_check_result(&json!({
            "ok": false,
            "error": "网络请求失败",
            "message": "网络请求失败（code=-1）",
        }));
        assert_eq!(snapshot.phase, UpdatePhase::Available);
        assert_eq!(snapshot.latest.as_deref(), Some("9.9.9"));
        assert_eq!(snapshot.message, None);
    }

    #[test]
    fn failed_check_from_idle_still_errors() {
        let _guard = lock();
        reset();
        begin_check();
        let snapshot = apply_check_result(&json!({
            "ok": false,
            "error": "网络请求失败",
            "message": "网络请求失败（code=-1）",
        }));
        assert_eq!(snapshot.phase, UpdatePhase::Error);
        assert_eq!(snapshot.latest, None);
        assert_eq!(snapshot.message.as_deref(), Some("网络请求失败（code=-1）"));
    }

    /// 下载中 / 待重启不被后台检查改写：托盘升级入口不能闪掉。
    #[test]
    fn check_does_not_downgrade_downloading_or_ready_to_restart() {
        let _guard = lock();
        reset();
        begin_download("9.9.9");
        assert_eq!(begin_check().phase, UpdatePhase::Downloading);
        assert_eq!(
            apply_check_result(&json!({"ok": true, "latest": "9.9.10", "hasUpdate": true})).phase,
            UpdatePhase::Downloading
        );

        mark_ready_to_restart("9.9.9");
        assert_eq!(begin_check().phase, UpdatePhase::ReadyToRestart);
        assert_eq!(
            apply_check_result(&json!({"ok": true, "latest": "9.9.10", "hasUpdate": true})).phase,
            UpdatePhase::ReadyToRestart
        );
        assert_eq!(snapshot().phase, UpdatePhase::ReadyToRestart);
    }

    #[test]
    fn failed_download_keeps_target_version_for_retry() {
        let _guard = lock();
        reset();
        apply_check_result(&json!({"ok": true, "latest": "9.9.9", "hasUpdate": true}));
        begin_download("9.9.9");
        let snapshot = fail("下载更新包失败：连接超时".to_string());
        assert_eq!(snapshot.phase, UpdatePhase::Error);
        assert_eq!(snapshot.latest.as_deref(), Some("9.9.9"));
        assert_eq!(snapshot.percent, None);
    }

    #[test]
    fn busy_guard_rejects_second_entry_until_released() {
        let _guard = lock();
        reset();
        let first = BusyGuard::acquire(BusyKind::Download);
        assert!(first.is_some(), "首次进入应拿到互斥");
        assert!(
            BusyGuard::acquire(BusyKind::Install).is_none(),
            "并发进入必须被拒"
        );
        drop(first);
        let second = BusyGuard::acquire(BusyKind::Install);
        assert!(second.is_some(), "释放后应重新可进入");
        drop(second);
    }

    /// 看门狗：持锁超过阈值后，下一次抢占强制释放并记录，不让进程永久 BUSY。
    #[test]
    fn stale_busy_guard_is_force_released() {
        let _guard = lock();
        reset();
        let first = BusyGuard::acquire(BusyKind::Download).expect("首次应拿到互斥");
        // 模拟挂死：把起始时刻推到阈值之前。
        BUSY_SINCE.store(now_secs() - BUSY_STALE_SECS - 1, Ordering::Release);
        let second = BusyGuard::acquire(BusyKind::Install);
        assert!(second.is_some(), "陈旧互斥必须被强制释放");
        drop(second);
        drop(first);
    }

    /// 清单不可达但 tag 判出新版本：仍要保留下载入口，同时带出提示。
    #[test]
    fn check_result_without_manifest_keeps_download_target() {
        let _guard = lock();
        reset();
        let snapshot = apply_check_result(&json!({
            "ok": true,
            "latest": "0.2.1",
            "hasUpdate": true,
            "manifestAvailable": false,
            "message": "已发现新版本，但更新清单不可达，请配置并保存更新代理后重试",
        }));
        assert_eq!(snapshot.phase, UpdatePhase::Available);
        assert_eq!(snapshot.latest.as_deref(), Some("0.2.1"));
    }

    /// 签名失败必须引导手动安装；下一次普通检查要清掉该标记。
    #[test]
    fn signature_failure_requires_manual_install() {
        let _guard = lock();
        reset();
        begin_download("0.2.1");
        let failed = fail_signature("更新包签名校验失败".to_string());
        assert_eq!(failed.phase, UpdatePhase::Error);
        assert!(failed.manual_install_required);
        assert_eq!(failed.latest.as_deref(), Some("0.2.1"));

        let recovered = apply_check_result(&json!({
            "ok": true,
            "latest": "0.2.1",
            "hasUpdate": true,
        }));
        assert!(!recovered.manual_install_required);
        assert_eq!(recovered.phase, UpdatePhase::Available);
    }

    #[test]
    fn busy_message_names_task_and_elapsed() {
        let _guard = lock();
        reset();
        let held = BusyGuard::acquire(BusyKind::Download).expect("应拿到互斥");
        BUSY_SINCE.store(now_secs() - 7, Ordering::Release);
        let message = busy_message();
        assert!(message.contains("下载"), "{message}");
        assert!(message.contains("7s"), "{message}");
        let held_snapshot = snapshot();
        assert_eq!(held_snapshot.busy_kind.as_deref(), Some("download"));
        drop(held);
        assert!(snapshot().busy_kind.is_none());
    }

    #[test]
    fn restart_without_package_returns_error_instead_of_panicking() {
        let _guard = lock();
        *package_cell()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        let error = match take_package_for_install() {
            Ok(_) => panic!("无包时不应返回可安装的更新包"),
            Err(error) => error,
        };
        assert!(error.contains("没有可安装的更新包"), "{error}");
    }

    #[test]
    fn percent_conversion_clamps_and_handles_unknown_total() {
        assert_eq!(percent_of(0, Some(100)), Some(0));
        assert_eq!(percent_of(1, Some(3)), Some(33));
        assert_eq!(percent_of(99, Some(100)), Some(99));
        assert_eq!(percent_of(100, Some(100)), Some(100));
        assert_eq!(percent_of(150, Some(100)), Some(100), "超出总量按 100 截断");
        assert_eq!(percent_of(10, None), None, "无 Content-Length 时不报百分比");
        assert_eq!(percent_of(10, Some(0)), None, "总量为 0 不除零");
    }

    #[test]
    fn progress_snapshot_written_only_on_integer_change() {
        let _guard = lock();
        reset();
        begin_download("9.9.9");
        assert_eq!(advance_progress(1, Some(1000)), Some(0));
        assert_eq!(
            advance_progress(2, Some(1000)),
            None,
            "同一整数百分比不重复写"
        );
        assert_eq!(advance_progress(10, Some(1000)), Some(1));
        assert_eq!(snapshot().percent, Some(1));
        assert_eq!(advance_progress(10, None), None, "总量未知不写百分比");
    }

    #[test]
    fn menu_rebuilds_once_per_ten_percent_bucket() {
        let _guard = lock();
        MENU_PROGRESS_BUCKET.store(0, Ordering::Release);
        assert!(!should_rebuild_menu(0));
        assert!(!should_rebuild_menu(3));
        assert!(!should_rebuild_menu(9));
        assert!(should_rebuild_menu(10));
        assert!(!should_rebuild_menu(11));
        assert!(should_rebuild_menu(100), "跨档必须重建");
        assert!(!should_rebuild_menu(100), "同档不重复重建");
    }

    /// 检查结果里的说明与日期随 `available` 阶段写入，`upToDate` / `idle` 清空。
    #[test]
    fn check_result_carries_notes_and_published_at_only_when_available() {
        let _guard = lock();
        reset();
        let available = apply_check_result(&json!({
            "ok": true,
            "latest": "9.9.9",
            "hasUpdate": true,
            "publishedAt": "2026-01-02T03:04:05Z",
            "notes": "  新增启动发现新版本卡片  \n修复若干问题  ",
        }));
        assert_eq!(available.phase, UpdatePhase::Available);
        assert_eq!(
            available.notes.as_deref(),
            Some("新增启动发现新版本卡片  \n修复若干问题")
        );
        assert_eq!(
            available.published_at.as_deref(),
            Some("2026-01-02T03:04:05Z")
        );

        // 老 Release 没有说明：字段为 None，卡片只显示版本 + 日期。
        let bare = apply_check_result(&json!({
            "ok": true,
            "latest": "9.9.9",
            "hasUpdate": true,
        }));
        assert_eq!(bare.notes, None);
        assert_eq!(bare.published_at, None);

        // 已是最新：上一轮的说明必须清掉。
        apply_check_result(&json!({
            "ok": true,
            "latest": "9.9.9",
            "hasUpdate": true,
            "notes": "旧说明",
            "publishedAt": "2026-01-02T03:04:05Z",
        }));
        let up_to_date =
            apply_check_result(&json!({"ok": true, "latest": "0.0.1", "hasUpdate": false}));
        assert_eq!(up_to_date.phase, UpdatePhase::UpToDate);
        assert_eq!(up_to_date.notes, None);
        assert_eq!(up_to_date.published_at, None);

        reset();
        assert_eq!(snapshot().notes, None);
        assert_eq!(snapshot().published_at, None);
    }

    /// 事件 / 命令负载的字段契约（前端 `UpdateSnapshot` 按此解析）。
    #[test]
    fn snapshot_serializes_camel_case_contract() {
        // 末段 `mark_ready_to_restart("1.2.3")` 会写全局快照（并顺手改
        // `MENU_PROGRESS_BUCKET`），不持锁就会和并发用例互踩：CI 上
        // `signature_failure_requires_manual_install` 因此偶发拿到 `left: Some("1.2.3")`。
        // 本条断言只依赖局部构造的 `UpdateSnapshot::idle()` 与
        // `mark_ready_to_restart` 的返回值（它无条件覆盖 phase / latest / percent），
        // 不读进入时的全局状态，所以不需要先 `reset()`。
        let _guard = lock();
        let value = serde_json::to_value(UpdateSnapshot::idle()).unwrap();
        assert_eq!(value["phase"], json!("idle"));
        assert_eq!(value["latest"], json!(null));
        assert_eq!(value["percent"], json!(null));
        assert_eq!(value["message"], json!(null));
        assert_eq!(value["notes"], json!(null));
        assert_eq!(value["publishedAt"], json!(null));
        assert_eq!(value["checkedAt"], json!(null));
        assert_eq!(value["busyKind"], json!(null));
        assert_eq!(value["busySince"], json!(null));

        let value = serde_json::to_value(mark_ready_to_restart("1.2.3")).unwrap();
        assert_eq!(value["phase"], json!("readyToRestart"));
        assert_eq!(value["latest"], json!("1.2.3"));
        assert_eq!(value["percent"], json!(100));
    }

    #[test]
    fn download_tooltip_reports_percent_or_unknown() {
        assert_eq!(download_tooltip(Some(42)), "正在下载更新 42%");
        assert_eq!(download_tooltip(None), "正在下载更新…");
    }

    // -----------------------------------------------------------------
    // R5-03 系统通知：前台判定 + 版本去重（纯函数）
    // -----------------------------------------------------------------

    #[test]
    fn notify_only_when_window_not_in_foreground() {
        assert_eq!(
            notify_decision(UpdatePhase::Available, Some("0.2.3"), true, false, None),
            None,
            "主窗口在前台时不发通知（卡片已经可见）"
        );
        assert_eq!(
            notify_decision(UpdatePhase::Available, Some("0.2.3"), false, false, None),
            Some("0.2.3".to_string()),
            "隐藏 / 最小化 / 轻量模式（无主窗口）都要发"
        );
    }

    #[test]
    fn notify_skips_demo_mode_and_non_available_phases() {
        assert_eq!(
            notify_decision(UpdatePhase::Available, Some("0.2.3"), false, true, None),
            None,
            "演示 / 截图模式不发"
        );
        for phase in [
            UpdatePhase::Idle,
            UpdatePhase::Checking,
            UpdatePhase::UpToDate,
            UpdatePhase::Downloading,
            UpdatePhase::ReadyToRestart,
            UpdatePhase::Error,
        ] {
            assert_eq!(
                notify_decision(phase, Some("0.2.3"), false, false, None),
                None,
                "{phase:?} 阶段不该发「发现新版本」"
            );
        }
    }

    #[test]
    fn notify_dedupes_same_version_and_rearms_on_newer() {
        // 同版本只发一次：v 前缀与空白归一化后仍算同一版本。
        assert_eq!(
            notify_decision(
                UpdatePhase::Available,
                Some("0.2.3"),
                false,
                false,
                Some("v0.2.3")
            ),
            None
        );
        assert_eq!(
            notify_decision(
                UpdatePhase::Available,
                Some(" 0.2.3 "),
                false,
                false,
                Some("0.2.3")
            ),
            None
        );
        // 发现更高版本：再发一次。
        assert_eq!(
            notify_decision(
                UpdatePhase::Available,
                Some("0.2.4"),
                false,
                false,
                Some("0.2.3")
            ),
            Some("0.2.4".to_string())
        );
    }

    #[test]
    fn notify_requires_a_target_version() {
        assert_eq!(
            notify_decision(UpdatePhase::Available, None, false, false, None),
            None
        );
        assert_eq!(
            notify_decision(UpdatePhase::Available, Some("   "), false, false, None),
            None
        );
        assert_eq!(
            notify_decision(UpdatePhase::Available, Some("v"), false, false, None),
            None
        );
    }

    /// 进程内去重状态：写一次后读回同一版本（归一化），需要新版本时才覆盖。
    #[test]
    fn notified_version_state_roundtrip() {
        let _guard = lock();
        reset();
        assert_eq!(notified_version(), None);
        remember_notified_version("v0.2.3");
        assert_eq!(notified_version().as_deref(), Some("0.2.3"));
        // 同一版本不再触发；新版本覆盖后再触发。
        assert_eq!(
            notify_decision(
                UpdatePhase::Available,
                Some("0.2.3"),
                false,
                false,
                notified_version().as_deref(),
            ),
            None
        );
        remember_notified_version("0.2.4");
        assert_eq!(notified_version().as_deref(), Some("0.2.4"));
        assert_eq!(
            notify_decision(
                UpdatePhase::Available,
                Some("0.2.4"),
                false,
                false,
                notified_version().as_deref(),
            ),
            None
        );
        reset();
        assert_eq!(notified_version(), None);
    }
}
