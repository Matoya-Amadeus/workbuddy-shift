//! 切号前令牌探活与陈旧先刷新（**只在 Plaintext 路径生效**）。
//!
//! 为什么需要：账号库里的 access token 可能已被服务端吊销（例如 credits 返回 401 +
//! 官方用量 `code=401 登录已失效`），旧实现仍原样把它写进 IDE secret，
//! IDE 启动后第一次交互即 401 → 自动登出。`Snapshot`（IDE 自己那一代原样写回）与
//! `Noop`（当前 live 空操作）不探活、不刷新，逐字保持原语义。
//!
//! 判据（已拍板）：只有「HTTP 200 且响应体是 JSON」放行；401/403 拒绝并提示重新登录；
//! HTML / 非 JSON / 5xx 拒绝并提示稍后重试；超时 / 连接失败放行但记录日志。
//! 陈旧先刷新只在 `restart=true` 且 `refreshedAt` 超过 [`STALE_REFRESH_THRESHOLD_MS`]
//! （或缺失）时触发，走唯一刷新闸门（`refresh_account_token_with_trigger`），不绕
//! `gate_rt_request`。

use super::switch::IdeWritePath;
use super::*;
use crate::modules::refresh_audit::RefreshTrigger;

/// 陈旧刷新阈值：距上次续期超过 4 小时即先刷新再注入。
pub(crate) const STALE_REFRESH_THRESHOLD_MS: i64 = 4 * 60 * 60 * 1000;

/// 探活结论（纯数据，便于单测）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeVerdict {
    /// HTTP 200 + JSON 对象 + 业务成功：放行。
    Alive,
    /// HTTP 401/403 或 JSON 业务码 401/403：令牌失效，拒绝并提示重登。
    Unauthorized,
    /// HTML / 非 JSON / 5xx / 非 200 的 2xx / 其它业务错误：拒绝并提示稍后重试。
    Abnormal,
    /// 超时 / 连接失败（拿不到 HTTP 状态码）：放行但记录日志。
    Network,
}

impl ProbeVerdict {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Alive => "alive",
            Self::Unauthorized => "unauthorized",
            Self::Abnormal => "abnormal",
            Self::Network => "network",
        }
    }
}

fn body_code(body: &Value) -> Option<i64> {
    let parse = |v: &Value| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|text| text.trim().parse::<i64>().ok()))
    };
    body.get("code")
        .and_then(parse)
        .or_else(|| body.pointer("/data/code").and_then(parse))
}

/// 把一次探活响应归到四档（纯函数，可单测）。
///
/// 输入与 `config::http_request_with_status` 的返回同口径：
/// - 网络错误 / 发送失败：`status = None`，`body = {"code": -1, "message": ...}`；
/// - 非 JSON 响应：http 层已归一成 `{"code": ..., "failureKind": "...", "httpStatus": ...}`。
pub(crate) fn classify_probe_response(status: Option<u16>, body: &Value) -> ProbeVerdict {
    let Some(status) = status else {
        return ProbeVerdict::Network;
    };
    if status == 401 || status == 403 {
        return ProbeVerdict::Unauthorized;
    }
    let code = body_code(body);
    if matches!(code, Some(401) | Some(403)) {
        return ProbeVerdict::Unauthorized;
    }
    if status != 200 || !body.is_object() {
        return ProbeVerdict::Abnormal;
    }
    // 200 但 http 层已标成失败档（网页 / 格式异常），或业务码是错误值。
    if body
        .get("failureKind")
        .and_then(Value::as_str)
        .is_some_and(|kind| !kind.is_empty())
        || code == Some(-1)
    {
        return ProbeVerdict::Abnormal;
    }
    if let Some(code) = code {
        return if code == 0 || code == 200 {
            ProbeVerdict::Alive
        } else {
            ProbeVerdict::Abnormal
        };
    }
    // 没有业务码的 JSON 对象：有明确失败标志则拒绝，否则放行。
    if body.get("ok").and_then(Value::as_bool) == Some(false)
        || body.get("success").and_then(Value::as_bool) == Some(false)
    {
        return ProbeVerdict::Abnormal;
    }
    ProbeVerdict::Alive
}

/// 探活结论 → 是否放行。拒绝文案直接给用户看。
pub(crate) fn evaluate_probe_gate(verdict: ProbeVerdict) -> Result<(), String> {
    match verdict {
        ProbeVerdict::Alive | ProbeVerdict::Network => Ok(()),
        ProbeVerdict::Unauthorized => Err(
            "目标账号的登录令牌已失效（上游返回 401/403），请在 WorkBuddy 中重新登录该账号后再切换"
                .to_string(),
        ),
        ProbeVerdict::Abnormal => Err(
            "目标账号令牌探活异常（上游返回网页、非 JSON 或 5xx），已阻止切换，请稍后重试"
                .to_string(),
        ),
    }
}

/// 只有 Plaintext 路径需要探活 / 陈旧刷新。
pub(crate) fn probe_needed_for_write_path(write_path: IdeWritePath) -> bool {
    matches!(write_path, IdeWritePath::Plaintext)
}

fn normalize_ts_ms(ts: i64) -> i64 {
    if ts > 0 && ts < 100_000_000_000 {
        ts.saturating_mul(1000)
    } else {
        ts
    }
}

/// 是否需要在注入前先刷新：仅 `restart=true` + Plaintext + 距 `refreshedAt` 超过阈值
/// （或缺失 / 非法 / 非正值）。未来时间（时钟偏差）视为新鲜。
pub(crate) fn stale_refresh_due(
    write_path: IdeWritePath,
    restart: bool,
    refreshed_at: Option<i64>,
    now: i64,
) -> bool {
    if write_path != IdeWritePath::Plaintext || !restart {
        return false;
    }
    match refreshed_at.map(normalize_ts_ms) {
        None => true,
        Some(ts) if ts <= 0 => true,
        Some(ts) if ts > now => false,
        Some(ts) => now.saturating_sub(ts) > STALE_REFRESH_THRESHOLD_MS,
    }
}

/// 一次陈旧刷新的结果（依赖注入边界，便于纯逻辑单测）。
#[derive(Debug, Clone)]
pub(crate) enum RefreshAttempt {
    /// 刷新成功并已落盘：携带新一代账号对象。
    Refreshed(Value),
    /// 刷新判定吊销（invalid_grant / 12153 / needs_relogin）。
    Revoked,
    /// 其它失败（网络 / 5xx / 闸门阻断 / 落盘失败）。
    Failed(String),
}

/// 探活 + 陈旧刷新之后的准备结果。
#[derive(Debug, Clone)]
pub(crate) struct PreparedTarget {
    /// 实际要注入的账号（陈旧且刷新成功时是新一代；否则是原账号）。
    pub(crate) account: Value,
    pub(crate) verdict: ProbeVerdict,
    pub(crate) refreshed: bool,
    /// 未刷新原因（`not_plaintext` / `manual_no_restart` / `fresh`）；刷新过为 `None`。
    pub(crate) refresh_skip: Option<&'static str>,
}

/// 纯逻辑编排：按写回路径决定是否探活、是否陈旧先刷新。依赖探测与刷新以闭包注入。
pub(crate) fn prepare_plaintext_target_with<P, R>(
    acc: &Value,
    write_path: IdeWritePath,
    restart: bool,
    now: i64,
    mut probe: P,
    mut refresh: R,
) -> Result<PreparedTarget, String>
where
    P: FnMut(&Value) -> ProbeVerdict,
    R: FnMut(&Value) -> RefreshAttempt,
{
    if !probe_needed_for_write_path(write_path) {
        return Ok(PreparedTarget {
            account: acc.clone(),
            verdict: ProbeVerdict::Alive,
            refreshed: false,
            refresh_skip: Some("not_plaintext"),
        });
    }
    let verdict = probe(acc);
    evaluate_probe_gate(verdict)?;
    let refreshed_at = acc.get("refreshedAt").and_then(Value::as_i64);
    if !stale_refresh_due(write_path, restart, refreshed_at, now) {
        let skip = if !restart {
            "manual_no_restart"
        } else {
            "fresh"
        };
        return Ok(PreparedTarget {
            account: acc.clone(),
            verdict,
            refreshed: false,
            refresh_skip: Some(skip),
        });
    }
    match refresh(acc) {
        RefreshAttempt::Refreshed(next) => {
            validate_refreshed_account(acc, &next)?;
            Ok(PreparedTarget {
                account: next,
                verdict,
                refreshed: true,
                refresh_skip: None,
            })
        }
        RefreshAttempt::Revoked => Err(
            "目标账号的登录凭据已失效（续期返回 invalid_grant），请在 WorkBuddy 中重新登录该账号后再切换"
                .to_string(),
        ),
        RefreshAttempt::Failed(reason) => Err(format!(
            "目标账号令牌已过期且续期失败，已阻止切换，请稍后重试（{reason}）"
        )),
    }
}

/// 校验刷新结果确实是同一账号的新一代：uid 一致、AT/RT 非空且 AT 已更新。
fn validate_refreshed_account(old: &Value, next: &Value) -> Result<(), String> {
    let reject = |msg: &str| {
        Err(format!(
            "目标账号续期结果不一致，已阻止切换，请稍后重试（{msg}）"
        ))
    };
    let old_uid = get_str(old, "uid").unwrap_or_default();
    let new_uid = get_str(next, "uid").unwrap_or_default();
    if !old_uid.is_empty() && !new_uid.is_empty() && old_uid != new_uid {
        return reject("uid 不一致");
    }
    let at = get_str(next, "access_token").unwrap_or_default();
    if at.trim().is_empty() {
        return reject("缺少 access_token");
    }
    let rt = get_str(next, "refresh_token").unwrap_or_default();
    if rt.trim().is_empty() {
        return reject("缺少 refresh_token");
    }
    let old_at = get_str(old, "access_token").unwrap_or_default();
    if at == old_at {
        return reject("access_token 未更新");
    }
    Ok(())
}

/// 把刷新路径的真实返回值归成 [`RefreshAttempt`]（纯函数，可单测）。
///
/// 注意：`refresh_outcome == "refreshed"` 只表示「走完了刷新路径」，**不代表成功**
/// （临时失败同样带这个值，见 `refresh.rs` 的 outcome 文档），因此必须按「吊销标记 /
/// 失败原因 / 令牌是否真的更新」来判成功。
pub(crate) fn classify_refresh_result(old: &Value, fresh: &Value) -> RefreshAttempt {
    if crate::modules::refresh::refresh_result_is_revoked(fresh) {
        return RefreshAttempt::Revoked;
    }
    let outcome = crate::modules::refresh::refresh_outcome(fresh);
    let failure_reason = fresh
        .get("refresh_failed_reason")
        .and_then(Value::as_str)
        .map(str::to_string);
    match outcome {
        Some("refreshed") | Some("adopted") => {
            let old_at = get_str(old, "access_token").unwrap_or_default();
            let new_at = get_str(fresh, "access_token").unwrap_or_default();
            let old_rt = get_str(old, "refresh_token").unwrap_or_default();
            let new_rt = get_str(fresh, "refresh_token").unwrap_or_default();
            let tokens_updated = (!new_at.is_empty() && new_at != old_at)
                || (!new_rt.is_empty() && new_rt != old_rt);
            if failure_reason.is_none() && tokens_updated {
                RefreshAttempt::Refreshed(fresh.clone())
            } else {
                RefreshAttempt::Failed(
                    failure_reason.unwrap_or_else(|| "续期未返回新令牌".to_string()),
                )
            }
        }
        Some("blocked") => {
            let reason = crate::modules::refresh::refresh_skip_reason(fresh)
                .or_else(|| {
                    fresh
                        .pointer("/refresh_failed_reason")
                        .and_then(Value::as_str)
                })
                .unwrap_or("blocked");
            RefreshAttempt::Failed(format!("阻断（{reason}）"))
        }
        Some(other) => RefreshAttempt::Failed(other.to_string()),
        None => {
            RefreshAttempt::Failed(failure_reason.unwrap_or_else(|| "未进入刷新路径".to_string()))
        }
    }
}

/// 探活请求等待上限（覆盖 http 客户端 30s 超时 + 余量）。
const PROBE_WAIT: Duration = Duration::from_secs(36);
/// 陈旧刷新等待上限（一次刷新 HTTP + 落盘重试）。
const REFRESH_WAIT: Duration = Duration::from_secs(45);

/// 在当前 tokio 运行时上执行一个 future 并等待结果。
///
/// 不直接 `Handle::block_on`：那在 async 上下文里会 panic。这里用 `spawn` + `mpsc`
/// 通道，`switch_account` 由宿主放在 `spawn_blocking` 里调用（多线程运行时），
/// 工作线程会推进该任务；没有 tokio 运行时（独立同步调用）或等待超时则返回 `None`，
/// 调用方按「无法探活 → 放行并记录 / 刷新失败」降级。
fn wait_on_current_runtime<F, T>(future: F, wait: Duration) -> Option<T>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let handle = tokio::runtime::Handle::try_current().ok()?;
    let (tx, rx) = std::sync::mpsc::channel();
    handle.spawn(async move {
        let out = future.await;
        let _ = tx.send(out);
    });
    rx.recv_timeout(wait).ok()
}

/// 真实探活：用目标账号 AT 打一次只读 summary 查询（不刷新、不自动重试）。
pub(crate) fn probe_target_sync(account: &Value) -> ProbeVerdict {
    let token = get_str(account, "access_token").unwrap_or_default();
    if token.trim().is_empty() {
        return ProbeVerdict::Unauthorized;
    }
    let uid = get_str(account, "uid").unwrap_or_default();
    let account = account.clone();
    match wait_on_current_runtime(probe_target_token_http(account), PROBE_WAIT) {
        Some(verdict) => verdict,
        None => {
            // 拿不到运行时或等待超时：按「超时 / 连接失败」放行并记录。
            crate::modules::error_log::record(
                "backend",
                "切号前探活超时",
                &format!("uid={uid} reason=runtime_or_wait_timeout"),
            );
            ProbeVerdict::Network
        }
    }
}

async fn probe_target_token_http(account: Value) -> ProbeVerdict {
    let (url, headers) = crate::modules::credits::http::probe_request(&account);
    let (body, status) = crate::modules::config::http_request_with_status(
        &url,
        "POST",
        Some(json!({})),
        Some(&headers),
    )
    .await;
    classify_probe_response(status, &body)
}

/// 真实陈旧刷新：走唯一刷新闸门（`RefreshTrigger::Manual`），由闸门判所有权/代次。
pub(crate) fn refresh_target_sync(account: &Value) -> RefreshAttempt {
    let old = account.clone();
    let request = old.clone();
    let Some(fresh) = wait_on_current_runtime(
        async move {
            crate::modules::refresh::refresh_account_token_with_trigger(
                request,
                RefreshTrigger::Manual,
            )
            .await
        },
        REFRESH_WAIT,
    ) else {
        return RefreshAttempt::Failed("无法在当前运行时执行续期".to_string());
    };
    classify_refresh_result(&old, &fresh)
}
