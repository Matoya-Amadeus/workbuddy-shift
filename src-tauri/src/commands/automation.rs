//! WorkBuddy「自动化」定时任务的切号提示与同步开关。
//!
//! 唯一 Tauri IPC 边界的一部分；只做参数解析与错误字符串化，业务逻辑在 wb-shift-core。
//! 这些命令在 WebUI 同样可用（ISS-05 起 `ROUTES` 与 `wb-shift-server` 提供同路径接口，
//! 见 `scripts/check-command-routes.mjs` 与 `api/handlers/automation_sync.rs`）。

use serde_json::{json, Value};
use wb_shift_core::modules::automation_sync;
use wb_shift_core::modules::session::SessionPaths;

/// 当前登录账号的定时任务摘要（只读）：`{ count, names, enabled, tasks }`。
///
/// 入参只要 `uid`：任务属于**源账号**（当前登录），而前端手上的档位是目标账号的，
/// 由 core 按 uid 自动在两个档位库里查（见 `automation_sync::summary_any`）。
#[tauri::command(rename_all = "camelCase")]
pub async fn automation_tasks_summary(uid: String) -> Result<Value, String> {
    if uid.trim().is_empty() {
        return Err("缺少 uid".to_string());
    }
    // 读两个档位的客户端库（阻塞 IO）：进 `spawn_blocking`，不占主线程（A1）。
    tauri::async_runtime::spawn_blocking(move || Ok(automation_sync::summary_any(&uid)))
        .await
        .map_err(|e| e.to_string())?
}

/// 同步开关状态（默认关闭）。
#[tauri::command]
pub async fn automation_sync_enabled() -> Value {
    tauri::async_runtime::spawn_blocking(|| {
        let paths = SessionPaths::for_variant(wb_shift_core::modules::variant::WbVariant::Cn);
        json!({ "enabled": automation_sync::is_enabled(&paths) })
    })
    .await
    .unwrap_or(Value::Null)
}

/// 写同步开关。`enabled = false` 时只剩切号弹窗里的提示，库零写入。
#[tauri::command(rename_all = "camelCase")]
pub async fn automation_sync_set_enabled(enabled: bool) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let paths = SessionPaths::for_variant(wb_shift_core::modules::variant::WbVariant::Cn);
        automation_sync::set_enabled(&paths, enabled)?;
        Ok(json!({ "enabled": enabled }))
    })
    .await
    .map_err(|error| error.to_string())?
}
