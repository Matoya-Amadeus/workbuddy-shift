//! automation_sync 域的 HTTP handler：定时任务摘要与同步开关（ISS-05，issue #115）。
//!
//! 对齐 Tauri 命令 `automation_tasks_summary` / `automation_sync_enabled` /
//! `automation_sync_set_enabled`，让 WebUI 也能读取任务列表与切换同步开关
//! （此前只有桌面端可用）。业务逻辑全部在 `wb_shift_core::modules::automation_sync`。

use axum::extract::rejection::JsonRejection;
use axum::extract::Query;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde_json::json;
use std::collections::HashMap;

use crate::api::*;
use wb_shift_core::modules::automation_sync;
use wb_shift_core::modules::session::SessionPaths;
use wb_shift_core::modules::variant::WbVariant;

/// GET /api/automation/tasks-summary?uid=... —— 当前登录账号未删除的定时任务清单（只读）。
pub(crate) async fn api_automation_tasks_summary(
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let Some(uid) = query.get("uid").cloned() else {
        return json_err("缺少 uid".to_string(), StatusCode::BAD_REQUEST);
    };
    if uid.trim().is_empty() {
        return json_err("缺少 uid".to_string(), StatusCode::BAD_REQUEST);
    }
    // 读两个档位的客户端库（阻塞 IO）：进 spawn_blocking，不占工作线程（与桌面命令同口径）。
    let result = tokio::task::spawn_blocking(move || automation_sync::summary_any(&uid)).await;
    match result {
        Ok(value) => json_ok(value),
        Err(error) => json_err(error.to_string(), StatusCode::INTERNAL_SERVER_ERROR),
    }
}

/// GET /api/automation/sync-enabled —— 同步开关状态（默认关闭）。
pub(crate) async fn api_automation_sync_enabled() -> Response {
    let result = tokio::task::spawn_blocking(|| {
        let paths = SessionPaths::for_variant(WbVariant::Cn);
        json!({ "enabled": automation_sync::is_enabled(&paths) })
    })
    .await;
    match result {
        Ok(value) => json_ok(value),
        Err(error) => json_err(error.to_string(), StatusCode::INTERNAL_SERVER_ERROR),
    }
}

/// POST /api/automation/sync-enabled —— body `{"enabled": bool}`，写同步开关。
pub(crate) async fn api_automation_sync_set_enabled(
    payload: Result<Json<AutomationSyncSetEnabledRequest>, JsonRejection>,
) -> Response {
    let request = match parse_body(payload) {
        Ok(request) => request,
        Err(rejection) => return invalid_body(rejection),
    };
    let result = tokio::task::spawn_blocking(move || {
        let paths = SessionPaths::for_variant(WbVariant::Cn);
        automation_sync::set_enabled(&paths, request.enabled)?;
        Ok::<_, String>(json!({ "enabled": request.enabled }))
    })
    .await;
    match result {
        Ok(Ok(value)) => json_ok(value),
        Ok(Err(error)) => json_err(error, StatusCode::BAD_REQUEST),
        Err(error) => json_err(error.to_string(), StatusCode::INTERNAL_SERVER_ERROR),
    }
}
