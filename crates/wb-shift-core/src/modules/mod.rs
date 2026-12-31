pub mod account;
pub mod at_rest;
pub mod auth_file;
pub mod automation_sync;
pub mod backup;
pub mod checkin;
pub mod codebuddy_cli;
pub mod codebuddy_cn_ide;
pub mod codebuddy_ide;
pub mod codebuddy_ide_session;
pub mod codebuddy_ide_session_sync;
pub mod config;
pub mod credential_events;
/// 凭据所有权（设备角色 / 每账号 owner+代次 / 单次消费 inflight / 刷新闸门）。
pub mod credential_owner;
pub mod credit_ledger;
pub mod credit_usage;
pub mod credits;
pub mod daily_activity;
pub mod diagnostics;
pub mod error_log;
pub mod export_file;
pub mod export_import;
pub mod failure;
pub mod jetbrains;
pub mod launcher;
pub mod limits;
#[cfg(target_os = "linux")]
pub mod linux_keyring;
pub mod locks;
pub mod notifications;
pub mod oauth;
pub mod oauth_device;
pub mod official_usage;
pub mod process;
pub mod rate_limit_events;
pub mod rate_limit_hook;
pub mod refresh;
pub mod refresh_activity;
pub mod refresh_audit;
/// 账号原位重登（R13 T1.4）：OAuth 扫码结果写回**既有**账号记录（UID / 档位校验后整代替换凭据）。
pub mod relogin;
/// 正文 id 改写（逐行精确等值替换）：两条通道（IDE / WorkBuddy 会话）共用的唯一实现。
pub(crate) mod rewrite;
pub mod rotate;
pub mod runtime_marker;
pub mod session;
pub mod session_backup;
pub mod session_groups;
pub mod session_link;
pub mod settings_sync;
pub mod storage;
pub mod switch;
pub mod token_stats;
pub mod travel;
pub mod update;
pub mod usage_origin;
pub mod variant;
pub mod vscode_cn_inject;
pub mod vscode_ext;
pub mod vscode_session;
pub mod vscode_session_link;
pub mod vscode_session_sync;
pub mod workbuddy_projects;

/// 单测用环境变量（`WB_SHIFT_HOME`）串行守卫：所有在单测里改写进程级 `WB_SHIFT_HOME`
/// 的模块共享同一把 `tokio::sync::Mutex`，保证 `cargo test -p wb-shift-core` 并行执行时
/// 沙箱互不串扰（跨 `.await` 持有异步锁，不触发 `clippy::await_holding_lock`）。
#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
