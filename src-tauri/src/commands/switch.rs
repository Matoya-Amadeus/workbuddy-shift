//! WorkBuddy 主账号切换（带实时进度事件）。
//!
//! 唯一 Tauri IPC 边界的一部分；只做参数解析、边界校验与错误字符串化，业务逻辑在 wb-shift-core。

use serde_json::json;
use serde_json::Value;
use tauri::Emitter;
use wb_shift_core::modules::{session, switch};

/// POST /api/switch —— 切换账号（备份 → 关进程 → 恢复/复制/同步会话 → 写认证 → 重启）。
///
/// `syncSelections` 与 HTTP 端同形（`[{groupId, previewToken, mode}]`）。
///
/// `archiveClaimed` 是**可选**的（issue #61 方案 2）：缺省 / `null` / `false` 都保持原语义
/// ——只认领、不补齐归档。前端只有在确认页勾选了那一个选项时才传 `true`。
///
/// `confirmLargeSessions` 是大文件预检确认（ISS-04）：缺省 `false`，确认后随重试请求传 `true`。
///
/// `automationTaskIds`（ISS-05）：切号弹窗勾选的定时任务 id 列表；缺省 `null` 保持旧行为
/// （同步全部启用任务），空数组表示本次不同步任何定时任务。
///
/// `automationOverwriteEnabled`（#115）：可选，缺省 `false`（保持旧行为：目标已有同名启用
/// 任务时跳过）。仅当用户显式勾选「同时更新同名启用任务」时传 `true`。
///
/// async + spawn_blocking：切换中关闭/启动 WorkBuddy 会阻塞数十秒，
/// 若在同步 command（主线程）执行会卡死整个 UI（loading 遮罩无法渲染）。
///
/// **为什么这里允许 `too_many_arguments`**（第 9 节四项）：
/// 1. **理由**：10 个参数就是 Tauri IPC 的请求面，逐字对应 `SwitchRequest` 的字段；收成 struct 会改变
///    IPC 形状（`check-command-routes.mjs` 逐条比对命令名/路径/DTO），前端与 WebUI 两条通道要一起改，
///    而本轮只做增量参数，不动既有契约。
/// 2. **影响**：最坏的错法是把 `archive_claimed`（认领后是否补齐归档）与 `confirm_large_sessions`
///    （大文件确认）两个相邻 `Option<bool>` 写反——前者会多写目标账号的归档，后者只是多问一次。
///    两者都有 `Option<bool>` 缺省 false，写反不会 panic，只会静默改变行为。
/// 3. **后续计划**：下一轮把 `archiveClaimed` / `confirmLargeSessions` 合成一个显式的
///    `SwitchExtras { archive_claimed, confirm_large_sessions }`（缺省值在 core 侧展开），
///    届时参数降到 8 个以内并删除本条豁免。
/// 4. **登记位置**：本注释 + AGENTS.md 第 9 节豁免索引表。
#[allow(clippy::too_many_arguments)]
#[tauri::command(rename_all = "camelCase")]
pub async fn switch_account(
    app: tauri::AppHandle,
    account_id: String,
    restart: Option<bool>,
    share_sessions: Option<bool>,
    copy_session_ids: Option<Vec<String>>,
    sync_selections: Option<Value>,
    archive_claimed: Option<bool>,
    confirm_large_sessions: Option<bool>,
    automation_task_ids: Option<Vec<String>>,
    automation_overwrite_enabled: Option<bool>,
) -> Result<Value, String> {
    if account_id.trim().is_empty() {
        return Err("缺少 accountId".to_string());
    }
    let restart = restart.unwrap_or(true);
    let share_sessions = share_sessions.unwrap_or(false);
    let copy_ids = copy_session_ids.unwrap_or_default();
    let raw_sync = sync_selections.clone();
    // 入参形状由 core 校验（缺 groupId / previewToken / mode 一律拒绝）；这里只做透传，
    // 不在命令层做业务判定。
    let sync_selections = session::parse_sync_selections(sync_selections.as_ref())?;
    // 缺省即关闭：本次只有一个布尔，宿主不替用户做决定（偏好只影响前端预勾选）。
    let archive_claimed = archive_claimed.unwrap_or(false);
    let confirm_large_sessions = confirm_large_sessions.unwrap_or(false);
    let automation_task_ids_closure = automation_task_ids.clone();
    let automation_overwrite_enabled = automation_overwrite_enabled.unwrap_or(false);
    // 切换流程会 move 走 app（进度回调），复位要用的句柄先留一份。
    #[cfg(desktop)]
    let rearm_app = app.clone();
    let progress: switch::ProgressFn = Box::new(move |message| {
        let _ = app.emit("switch-progress", json!({ "message": message }));
    });
    let account_id_closure = account_id.clone();
    let copy_ids_closure = copy_ids.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        switch::switch_account_with_tasks(
            Some(&progress),
            &account_id_closure,
            restart,
            share_sessions,
            &copy_ids_closure,
            &sync_selections,
            Some(archive_claimed),
            confirm_large_sessions,
            automation_task_ids_closure.as_deref(),
            automation_overwrite_enabled,
        )
    })
    .await
    .map_err(|e| e.to_string());

    match result {
        Ok(Ok(value)) => {
            // 切换会关掉再重启 WorkBuddy，悬浮栏依赖的采集连接随之中断。成功之后复位一次：
            // 用户开着悬浮窗就让它重新接上，关着就什么都不做（见 `companion::rearm`）。
            #[cfg(desktop)]
            {
                let _ = tauri::async_runtime::spawn_blocking(move || {
                    crate::companion::rearm(&rearm_app)
                })
                .await;
            }
            Ok(value)
        }
        Ok(Err(error)) => {
            // ISS-03：self_guard / CLI 身份核实拒绝 → 写待执行请求并交棒新实例续跑；
            // 交棒失败会回滚请求文件，这里把**原拒绝文案**退回前端（不改文案语义）。
            #[cfg(desktop)]
            {
                if is_self_guard_refusal(&error) {
                    let _ = crate::pending_switch::persist_and_restart(
                        &rearm_app,
                        &account_id,
                        restart,
                        &copy_ids,
                        &raw_sync.unwrap_or(Value::Null),
                        archive_claimed,
                    );
                }
            }
            Err(error)
        }
        Err(error) => Err(error),
    }
}

/// 是否为需要自动脱离重启的拒绝：self_guard 三类文案，或 CLI 身份核实无法读取的拒绝。
///
/// 判据是稳定文案前缀 / code 前缀；core 拒绝点不动，宿主只在这一层接住。
fn is_self_guard_refusal(error: &str) -> bool {
    error.starts_with("已取消切换：") || error.contains("[SHIFT-CLI-PROCESS-UNKNOWN]")
}
