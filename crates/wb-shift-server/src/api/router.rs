//! 路由表（唯一装配点）。

use super::handlers::*;
use super::host_guard::{local_host_only, local_origin_only, MAX_REQUEST_BODY_BYTES};
use super::state::SharedState;
use super::static_assets::static_handler;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{get, post};
use axum::Router;

/// 唯一装配点。`state` 由调用方持有：`serve()` 一份，测试每个用例一份。
pub fn router(state: SharedState) -> Router {
    Router::new()
        .route("/api/status", get(api_status))
        .route("/api/accounts", get(api_accounts))
        .route("/api/codebuddy-cli/status", get(api_codebuddy_cli_status))
        .route(
            "/api/codebuddy-cli/install-helper",
            post(api_codebuddy_cli_install_helper),
        )
        .route("/api/codebuddy-cli/switch", post(api_codebuddy_cli_switch))
        .route("/api/clients/open", post(api_open_client))
        .route(
            "/api/clients/prepare-workbuddy-login",
            post(api_prepare_workbuddy_login),
        )
        .route(
            "/api/clients/prepare-codebuddy-ide-login",
            post(api_prepare_codebuddy_ide_login),
        )
        .route(
            "/api/clients/prepare-vscode-ext-login",
            post(api_prepare_vscode_ext_login),
        )
        .route(
            "/api/codebuddy-cn-ide/status",
            get(api_codebuddy_cn_ide_status),
        )
        .route(
            "/api/codebuddy-cn-ide/switch",
            post(api_codebuddy_cn_ide_switch),
        )
        .route(
            "/api/codebuddy-cn-ide/detect",
            post(api_codebuddy_cn_ide_detect),
        )
        .route(
            "/api/codebuddy-cn-ide/sessions",
            get(api_codebuddy_cn_ide_sessions),
        )
        .route(
            "/api/codebuddy-cn-ide/session-links",
            post(api_codebuddy_cn_ide_session_links_preview),
        )
        .route("/api/codebuddy-ide/status", get(api_codebuddy_ide_status))
        .route("/api/codebuddy-ide/switch", post(api_codebuddy_ide_switch))
        .route("/api/codebuddy-ide/detect", post(api_codebuddy_ide_detect))
        .route(
            "/api/codebuddy-ide/sessions",
            get(api_codebuddy_intl_ide_sessions),
        )
        .route(
            "/api/codebuddy-ide/session-links",
            post(api_codebuddy_intl_ide_session_links_preview),
        )
        .route("/api/jetbrains/status", get(api_jetbrains_status))
        .route("/api/jetbrains/switch", post(api_jetbrains_switch))
        .route("/api/jetbrains/detect", post(api_jetbrains_detect))
        .route("/api/vscode-ext/status", get(api_vscode_ext_status))
        .route("/api/vscode-ext/sessions", get(api_vscode_ext_sessions))
        .route("/api/vscode-ext/switch", post(api_vscode_ext_switch))
        .route("/api/vscode-ext/detect", post(api_vscode_ext_detect))
        .route(
            "/api/vscode-ext/restart-precheck",
            post(api_vscode_restart_precheck),
        )
        .route(
            "/api/jetbrains/restart-precheck",
            post(api_jetbrains_restart_precheck),
        )
        .route(
            "/api/vscode-ext/session-links",
            post(api_vscode_ext_session_links_preview),
        )
        .route("/api/delete", post(api_delete))
        .route(
            "/api/update-account-display",
            post(api_update_account_display),
        )
        .route("/api/oauth/start", post(api_oauth_start))
        .route("/api/oauth/status", post(api_oauth_status))
        .route("/api/import-local", post(api_import_local))
        .route("/api/export-accounts", post(api_export_accounts))
        .route(
            "/api/export-accounts-to-path",
            post(api_export_accounts_to_path),
        )
        .route("/api/import/preview", post(api_preview_import))
        .route("/api/import", post(api_import))
        .route(
            "/api/accounts/export-encrypted",
            post(api_export_accounts_encrypted),
        )
        .route(
            "/api/accounts/import-encrypted",
            post(api_import_accounts_encrypted),
        )
        .route("/api/switch", post(api_switch))
        .route("/api/switch/progress", get(api_switch_progress))
        // ISS-05：定时任务摘要与同步开关（对齐桌面命令 automation_tasks_summary /
        // automation_sync_enabled / automation_sync_set_enabled）。
        .route(
            "/api/automation/tasks-summary",
            get(api_automation_tasks_summary),
        )
        .route(
            "/api/automation/sync-enabled",
            get(api_automation_sync_enabled).post(api_automation_sync_set_enabled),
        )
        .route("/api/sessions", get(api_sessions))
        .route("/api/sessions/account", get(api_account_sessions))
        .route("/api/sessions/copy", post(api_copy_sessions))
        .route("/api/sessions/copy-cross", post(api_copy_sessions_cross))
        .route("/api/workbuddy-projects", get(api_list_workbuddy_projects))
        .route(
            "/api/workbuddy-projects/switch",
            get(api_list_switch_workbuddy_projects),
        )
        .route(
            "/api/workbuddy-projects/preview",
            post(api_preview_workbuddy_project),
        )
        .route(
            "/api/workbuddy-projects/apply",
            post(api_apply_workbuddy_project),
        )
        .route("/api/sessions/copy-preview", post(api_session_copy_preview))
        .route(
            "/api/session-links/preview",
            post(api_session_links_preview),
        )
        .route(
            "/api/session-links/preview-cross",
            post(api_session_links_preview_cross),
        )
        .route(
            "/api/session-writes/pending",
            get(api_pending_session_writes),
        )
        .route(
            "/api/session-writes/discard",
            post(api_discard_session_write),
        )
        .route("/api/session-sync/cross", post(api_session_sync_cross))
        .route("/api/session-groups/list", post(api_list_session_groups))
        .route("/api/session-groups/detail", post(api_get_session_group))
        // issue #75：某成员相对共同旧版多出的记录（只读，按需展开）。
        .route(
            "/api/session-groups/divergence-diff",
            post(api_get_group_divergence_diff),
        )
        .route(
            "/api/session-groups/preview",
            post(api_preview_session_group_pair),
        )
        .route(
            "/api/session-groups/sync",
            post(api_sync_session_group_pair),
        )
        .route(
            "/api/session-groups/unify",
            post(api_sync_session_group_unify),
        )
        .route(
            "/api/session-groups/sync-safe",
            post(api_sync_session_group_safe_batch),
        )
        .route(
            "/api/session-groups/sync-safe-all",
            post(api_sync_all_session_groups_safe),
        )
        .route(
            "/api/session-groups/add",
            post(api_add_session_group_member),
        )
        .route(
            "/api/session-groups/unlink",
            post(api_unlink_session_group_member),
        )
        .route("/api/session-groups/delete", post(api_delete_session_group))
        .route(
            "/api/session-groups/delete-batch",
            post(api_delete_session_groups),
        )
        .route(
            "/api/session-groups/prune-dead",
            post(api_prune_session_groups),
        )
        .route("/api/session-links/repair", post(api_repair_session_links))
        // D5：清空列表磁盘缓存（无参数 POST，空 DTO）。
        .route(
            "/api/session-groups/clear-disk-cache",
            post(api_clear_session_group_cache),
        )
        // issue #58：旧版关联导入。检测是 GET（只读、启动时就会问一次），
        // 预览与落盘是 POST（落盘必须带明确的确认参数）。
        .route(
            "/api/session-links/legacy-import",
            get(api_legacy_link_import_status),
        )
        .route(
            "/api/session-links/legacy-import/preview",
            post(api_legacy_link_import_preview),
        )
        .route(
            "/api/session-links/legacy-import/apply",
            post(api_legacy_link_import_apply),
        )
        .route(
            "/api/session-links/legacy-import/dismiss",
            post(api_legacy_link_import_dismiss),
        )
        .route(
            "/api/session-groups/copy-linked",
            post(api_copy_linked_sessions),
        )
        .route("/api/checkin/status", get(api_checkin_status))
        .route("/api/credits", post(api_credits))
        .route("/api/credits/stats", get(api_credit_statistics))
        .route("/api/token-stats", get(api_token_statistics))
        // R9-01：已删除会话的统计（开关 / 清空已删除历史）。
        .route(
            "/api/token-history/config",
            get(api_token_history_config).post(api_save_token_history_config),
        )
        .route(
            "/api/token-history/clear",
            post(api_clear_deleted_token_history),
        )
        .route("/api/save-text-file", post(api_save_text_file))
        .route(
            "/api/refresh-official-usage",
            post(api_refresh_official_usage),
        )
        .route("/api/rate-limits", get(api_rate_limits))
        .route(
            "/api/rate-limits/hook-status",
            get(api_rate_limit_hook_status),
        )
        .route(
            "/api/rate-limits/install-hook",
            post(api_install_rate_limit_hook),
        )
        .route(
            "/api/rate-limits/uninstall-hook",
            post(api_uninstall_rate_limit_hook),
        )
        .route(
            "/api/rate-limits/config",
            get(api_rate_limit_config).post(api_save_rate_limit_config),
        )
        .route("/api/checkin", post(api_checkin))
        .route("/api/checkin/all", post(api_checkin_all))
        // 国际版每日活跃会话（issue #214）：只有手动触发，没有定时/启动钩子。
        .route("/api/daily-activity/run", post(api_run_daily_activity))
        .route(
            "/api/checkin/config",
            get(api_checkin_config).post(api_save_checkin_config),
        )
        .route("/api/checkin/logs", get(api_checkin_logs))
        .route("/api/notifications", get(api_notifications))
        .route("/api/notifications/record", post(api_record_notification))
        .route("/api/notifications/clear", post(api_clear_notifications))
        .route("/api/travel/status", get(api_travel_status))
        .route(
            "/api/travel/config",
            get(api_travel_config).post(api_save_travel_config),
        )
        .route(
            "/api/rotate/config",
            get(api_rotate_config).post(api_save_rotate_config),
        )
        .route("/api/rotate/status", get(api_rotate_status))
        .route("/api/rotate/run", post(api_rotate_run))
        .route("/api/rotate/logs", get(api_rotate_logs))
        .route("/api/storage/scan", get(api_storage_scan))
        .route("/api/storage/sessions", post(api_storage_sessions))
        .route("/api/storage/clean", post(api_storage_clean))
        .route("/api/storage/trash", get(api_storage_trash))
        .route(
            "/api/storage/trash/restore",
            post(api_storage_trash_restore),
        )
        .route("/api/storage/trash/purge", post(api_storage_trash_purge))
        .route("/api/storage/reveal", post(api_storage_reveal))
        .route("/api/storage/revalidate", post(api_storage_revalidate))
        .route("/api/settings-sync", get(api_settings_sync_status))
        .route(
            "/api/settings-sync/config",
            post(api_save_settings_sync_config),
        )
        .route(
            "/api/settings-sync/preview",
            post(api_preview_settings_sync),
        )
        .route("/api/settings-sync/apply", post(api_sync_settings))
        .route(
            "/api/settings-sync/backups",
            get(api_list_settings_sync_backups),
        )
        .route(
            "/api/settings-sync/restore",
            post(api_restore_settings_sync_backup),
        )
        .route("/api/refresh-token", post(api_refresh_token))
        .route("/api/keepalive/run", post(api_run_keepalive_now))
        // Q15：后台保活状态（只读）。设置页按 60 秒轮询，因此这个 handler **绝不能**
        // 触发轮次：它只读 `keepalive-state.json` 与一个进程内原子量。
        .route("/api/keepalive/state", get(api_keepalive_state))
        // R14 T01：总览页手动/后台续期记录（只读）。只读 refresh-audit.jsonl，缺失/损坏回空数组。
        .route("/api/refresh-activity", get(api_refresh_activity))
        // 设置页「关于 / 设置包」：数据目录只读回路径；导出与导入走同一份 core 白名单校验
        // （导入任一键非法即整体拒绝、零写入，见 config/configs/bundle.rs）。
        .route("/api/data-dir", get(api_data_dir))
        // issue #74 / T12：客户端安装位置（手动指定 + 解析链）。GET 只读、POST 写盘。
        // 三个路由与桌面端 `get_client_paths` / `save_client_path` / `reset_client_path` 同源。
        .route("/api/client-paths", get(api_client_paths))
        .route("/api/client-paths", post(api_save_client_path))
        .route("/api/client-paths/reset", post(api_reset_client_path))
        .route("/api/settings/export", get(api_export_settings_bundle))
        .route("/api/settings/import", post(api_import_settings_bundle))
        // 排障：脱敏诊断包全文（只读）。网页版只在响应里给文本，由前端复制，
        // 没有落盘路由——服务端不写用户机器上的任意路径。
        .route("/api/diagnostics", get(api_diagnostics_report))
        // R6-06：只读写「按需解密」的三个开关位；不触发解密、不返回 token。
        .route(
            "/api/credential-config",
            get(api_credential_config).post(api_save_credential_config),
        )
        // T08/T09/T10：续期主机 / 只读副机与每账号凭据所有权（CONTRACT-V2-FROZEN 第 4 节）。
        // 四个路径与桌面端命令名逐字对应；POST 的请求体是明确 DTO（role / accountId）。
        // 角色与所有权都来自 credential_owner 的读模型；claim 失败 409 + 可展示恢复步骤。
        .route(
            "/api/renewal-policy",
            get(api_renewal_policy).post(api_save_renewal_policy),
        )
        .route("/api/renewal-ownership", get(api_renewal_ownership))
        .route(
            "/api/renewal-ownership/claim",
            post(api_claim_renewal_handoff),
        )
        .route("/api/update/check", get(api_update_check))
        .route(
            "/api/update/config",
            get(api_update_config).post(api_save_update_config),
        )
        .fallback(static_handler)
        .with_state(state)
        // 请求体上限显式化：与 axum 默认值一致（2 MiB），避免上游默认值变化时
        // 不知不觉放宽；导入/导出走 `fileText` JSON，正常体量远低于此。
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BODY_BYTES))
        // DNS rebinding 防护：只接受本机 Host（Docker 形态可额外配置 WB_SHIFT_ALLOWED_HOSTS，
        // 见 host_guard.rs）。这层挡的是「恶意网页把域名解析到 127.0.0.1 后发起的同源请求」。
        .layer(middleware::from_fn(local_host_only))
        // CSRF：浏览器跨源请求一定带 Origin；只接受与 Host 同源的页面发起的请求。
        .layer(middleware::from_fn(local_origin_only))
}
