use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::OnceLock;

use super::failure::{failure_response_with_auth, sanitize_error_payload};

/// 官网套餐页桌面 Chrome UA（plans-usage 捕获）。
pub const DEFAULT_HTTP_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/152.0.0.0 Safari/537.36";

// ---------------------------------------------------------------------------
// HTTP 客户端（对照 Python http_request）
// ---------------------------------------------------------------------------

/// 响应是否为「该路径不存在」（HTTP 404）。
///
/// billing 路径候选回落**只允许由 404 触发**：401/403 是鉴权问题、10085 是网关
/// 客户端指纹拦截、`code=-1` 是传输错误，把它们误当成路径问题会掩盖真实原因，
/// 也会白白重试一遍并把错误码盖成 404（见 design D4）。
pub fn is_route_missing(response: &Value) -> bool {
    fn parse_code(value: &Value) -> Option<i64> {
        value
            .as_i64()
            .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
    }
    response
        .get("code")
        .and_then(parse_code)
        .or_else(|| response.get("data")?.get("code").and_then(parse_code))
        == Some(404)
}

static HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

/// 把 `reqwest::Error` 的 `source()` 链拼成一行可诊断文案。
///
/// 裸 `error sending request` 无法区分 DNS、连接重置、TLS、代理拒绝；用户按提示
/// 换代理只能靠猜（第三轮第 1/2 条）。这里把每一层原因都带出来，形如
/// `error sending request for url (...) <- connection closed before message completed`。
pub fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut cursor = error.source();
    let mut depth = 0;
    while let Some(cause) = cursor {
        if depth >= 6 {
            break;
        }
        text.push_str(" <- ");
        text.push_str(&cause.to_string());
        cursor = cause.source();
        depth += 1;
    }
    text
}

pub(super) fn http_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .user_agent(DEFAULT_HTTP_USER_AGENT)
}

fn http_client() -> &'static reqwest::Client {
    HTTP_CLIENT.get_or_init(|| {
        http_client_builder()
            .build()
            .expect("failed to build reqwest client")
    })
}

/// 传输层结果分类（刷新链路用：区分「确认没发出去」与「发出去了但结果未知」）。
///
/// - [`HttpTransportState::Completed`]：拿到了 HTTP 响应（含 4xx/5xx；是否业务失败由 body 判）；
/// - [`HttpTransportState::NotSent`]：请求**确认未发出**（连接失败 / 客户端构造失败），可以安全重试；
/// - [`HttpTransportState::Unknown`]：请求可能已到达服务端，但响应体/连接在拿到结果前丢失
///   （超时、body 读取失败）。refresh token 一次性轮换下这一类**绝不能重试**。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HttpTransportState {
    Completed,
    NotSent,
    Unknown,
}

/// 带传输分类的 HTTP 结果。
#[derive(Debug, Clone)]
pub(crate) struct ClassifiedHttpResponse {
    pub body: Value,
    pub status: Option<u16>,
    pub transport: HttpTransportState,
}

/// 通用 HTTP 请求，返回解析后的 JSON。
///
/// 行为对齐 Python 版：
/// - 2xx 且 body 是 JSON：原样返回解析结果；
/// - HTTP 错误且 body 是 JSON：原样返回其 JSON（业务码一个都不动），只清掉「夹带网页
///   正文的文案」（[`sanitize_error_payload`]），并在 401 + Bearer 鉴权错误时把档位
///   提升为 `login_expired`（与下面非 JSON 分支同一套判据，issue #56）；
/// - body 不是 JSON（整页 HTML 登录页 / 网关错误页 / 空响应 / 纯文本）：交给
///   [`super::failure::failure_response`] 口径（结合 `WWW-Authenticate` 头）统一分类，
///   **绝不把正文塞进 `message`**（issue #189）；
/// - 网络错误：`{"code": -1, "message": <原因>}`。
///
/// 这里是全仓上游请求的唯一收口点：积分、签到、旅行、企业配额、刷新令牌、OAuth、
/// 更新清单都经过它，所以「响应不是预期 JSON」这件事只需要在这一个地方判一次。
/// （限额 chip 读的是 IDE 日志、不是这个入口，因此它天然不会遇到网页响应。）
pub async fn http_request(
    url: &str,
    method: &str,
    body: Option<Value>,
    headers: Option<&HashMap<String, String>>,
) -> Value {
    http_request_with_proxy(url, method, body, headers, None).await
}

/// 刷新审计用：与普通请求保持相同响应体，同时返回实际传输层状态码。
pub(crate) async fn http_request_with_status(
    url: &str,
    method: &str,
    body: Option<Value>,
    headers: Option<&HashMap<String, String>>,
) -> (Value, Option<u16>) {
    http_request_with_proxy_status(url, method, body, headers, None).await
}

/// 通用 HTTP 请求，可为单次请求显式指定 HTTP/HTTPS 代理。
pub async fn http_request_with_proxy(
    url: &str,
    method: &str,
    body: Option<Value>,
    headers: Option<&HashMap<String, String>>,
    proxy: Option<&str>,
) -> Value {
    http_request_with_proxy_status(url, method, body, headers, proxy)
        .await
        .0
}

async fn http_request_with_proxy_status(
    url: &str,
    method: &str,
    body: Option<Value>,
    headers: Option<&HashMap<String, String>>,
    proxy: Option<&str>,
) -> (Value, Option<u16>) {
    let classified = http_request_with_proxy_classified(url, method, body, headers, proxy).await;
    (classified.body, classified.status)
}

/// 刷新链路专用：与 [`http_request_with_proxy_status`] 相同响应体，同时给出传输分类。
///
/// 旧 API 保持逐字兼容（[`http_request_with_status`] 仍返回 (Value, Option<u16>)）；
/// 刷新请求走本函数，才能区分「连接失败（可安全重试）」与「超时 / 响应丢失（可能已消费
/// refresh token，禁止重试）」——两者在旧返回值里都是 code = -1 + None。
pub(crate) async fn http_request_with_status_classified(
    url: &str,
    method: &str,
    body: Option<Value>,
    headers: Option<&HashMap<String, String>>,
) -> ClassifiedHttpResponse {
    http_request_with_proxy_classified(url, method, body, headers, None).await
}

fn transport_state_for_send_error(error: &reqwest::Error) -> HttpTransportState {
    // 只有「连接阶段失败 / 请求构造失败」能确认请求没有发出去。超时、body 读取失败、
    // 其它发送期错误一律按 Unknown 处理：refresh token 一次性，宁可少重试。
    if error.is_connect() || error.is_builder() {
        HttpTransportState::NotSent
    } else {
        HttpTransportState::Unknown
    }
}

async fn http_request_with_proxy_classified(
    url: &str,
    method: &str,
    body: Option<Value>,
    headers: Option<&HashMap<String, String>>,
    proxy: Option<&str>,
) -> ClassifiedHttpResponse {
    let client = match proxy.map(str::trim).filter(|value| !value.is_empty()) {
        Some(proxy) => match http_client_builder()
            .proxy(match reqwest::Proxy::all(proxy) {
                Ok(proxy) => proxy,
                Err(e) => {
                    return ClassifiedHttpResponse {
                        body: json!({"code": -1, "message": format!("代理地址无效: {e}")}),
                        status: None,
                        transport: HttpTransportState::NotSent,
                    }
                }
            })
            .build()
        {
            Ok(client) => client,
            Err(e) => {
                return ClassifiedHttpResponse {
                    body: json!({"code": -1, "message": format!("代理客户端创建失败: {e}")}),
                    status: None,
                    transport: HttpTransportState::NotSent,
                }
            }
        },
        None => http_client().clone(),
    };
    http_request_with_client(url, method, body, headers, client).await
}

/// 不走系统 / 环境代理的直连客户端。
///
/// 供「显式更新代理为空」时作为系统代理路径的并行兜底：macOS `reqwest` 开启
/// `system-proxy` 后会走系统 HTTP 代理（如 Clash 127.0.0.1:7897）；若系统代理
/// 恰好失效/卡顿，直连（TUN/直连网络）仍能在预算内拿到清单。
fn http_direct_client() -> &'static reqwest::Client {
    static DIRECT_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    DIRECT_CLIENT.get_or_init(|| {
        http_client_builder()
            .no_proxy()
            .build()
            .expect("failed to build direct reqwest client")
    })
}

/// 直连（忽略系统代理与 HTTP(S)_PROXY 环境变量）请求，返回解析后的 JSON。
pub async fn http_request_direct(
    url: &str,
    method: &str,
    body: Option<Value>,
    headers: Option<&HashMap<String, String>>,
) -> Value {
    http_request_with_client(url, method, body, headers, http_direct_client().clone())
        .await
        .body
}

async fn http_request_with_client(
    url: &str,
    method: &str,
    body: Option<Value>,
    headers: Option<&HashMap<String, String>>,
    client: reqwest::Client,
) -> ClassifiedHttpResponse {
    let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET);
    let mut req = client.request(method, url);
    req = req.header("Content-Type", "application/json");
    if let Some(h) = headers {
        for (k, v) in h {
            req = req.header(k, v);
        }
    }
    if let Some(b) = body {
        req = req.json(&b);
    }
    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            // `resp.text().await` 会消费 `resp`，需在此之前提取 `WWW-Authenticate`。
            //
            // 必须取**全部**取值再拼成一个列表：RFC 9110 §11.6.1 允许把多段
            // `WWW-Authenticate` 视作「逗号分隔的列表」，网关常见形态是
            // `Basic realm="x"` 与 `Bearer error="invalid_token"` 各占一行。只取第一条
            // （旧实现）就会漏掉 Bearer 那一段，401 随之退化成本文无关的「网关错误页」，
            // 用户看不到「去重新登录」这一步。拼接口径与解析器一致：`", "`，
            // 引号内的逗号由 `failure::split_outside_quotes` 保护，不会被拆错。
            let www_authenticate = {
                let values: Vec<&str> = resp
                    .headers()
                    .get_all(reqwest::header::WWW_AUTHENTICATE)
                    .iter()
                    .filter_map(|value| value.to_str().ok())
                    .collect();
                if values.is_empty() {
                    None
                } else {
                    Some(values.join(", "))
                }
            };
            let text = match resp.text().await {
                Ok(text) => text,
                Err(e) => {
                    return ClassifiedHttpResponse {
                        body: json!({"code": -1, "message": error_chain(&e)}),
                        status: Some(status),
                        transport: HttpTransportState::Unknown,
                    };
                }
            };
            match serde_json::from_str::<Value>(&text) {
                // 合法 JSON：成功时逐字返回；错误时只做「夹带网页正文」这一项净化，
                // 业务字段（`code` / `data`）一律不动 —— 404 回落、401 刷新重试的判定
                // 依赖它们，改一个字节都会让既有分级失效。
                Ok(payload) => {
                    if (200..300).contains(&status) {
                        ClassifiedHttpResponse {
                            body: payload,
                            status: Some(status),
                            transport: HttpTransportState::Completed,
                        }
                    } else {
                        // 必须把 `WWW-Authenticate` 一起传下去（issue #56）：网关的
                        // 「401 + Bearer error="invalid_token"」是判定「登录已失效」的
                        // 唯一信号，而网页有时被塞在 JSON 的 `message` / `data.message`
                        // 里而不是直接当正文返回。漏传这一项，这条响应就只能落到
                        // 「网关拦截」档，用户看不到「去重新登录」。
                        ClassifiedHttpResponse {
                            body: sanitize_error_payload(
                                status,
                                payload,
                                www_authenticate.as_deref(),
                            ),
                            status: Some(status),
                            transport: HttpTransportState::Completed,
                        }
                    }
                }
                // 不是 JSON：整页 HTML（登录页 / 网关错误页）、空响应、纯文本。
                // 统一分类成结构化错误，用户看到的是分类文案，正文只进日志。
                Err(_) => ClassifiedHttpResponse {
                    body: failure_response_with_auth(status, &text, www_authenticate.as_deref()),
                    status: Some(status),
                    transport: HttpTransportState::Completed,
                },
            }
        }
        Err(e) => ClassifiedHttpResponse {
            body: json!({"code": -1, "message": error_chain(&e)}),
            status: None,
            transport: transport_state_for_send_error(&e),
        },
    }
}

/// 非 JSON 错误响应体归一化：网关（openresty / APISIX 等）的 401/5xx 常返回
/// 整页 HTML，原样截断会把 `<html>…` 整段塞进通知与界面卡片（issue #94）。
/// HTML 提取 `<title>` 作为可读信息；其余保持原有的 500 字符截断。
///
/// 现在是 [`super::failure::diagnostic_summary`] 的输入：它的结果**只写日志**，
/// 用户可见文案一律来自 [`super::failure::FailureKind::message`]（issue #189）。
pub(super) fn normalize_error_body(text: &str) -> String {
    if text.trim_start().starts_with('<') {
        let title = text
            .split_once("<title>")
            .and_then(|(_, rest)| rest.split_once("</title>"))
            .map(|(title, _)| title.trim())
            .unwrap_or_default();
        return if title.is_empty() {
            "服务端返回 HTML 错误页（无标题）".to_string()
        } else {
            format!("服务端返回 HTML 错误页：{title}")
        };
    }
    text.chars().take(500).collect::<String>()
}

/// 通用 HTTP 请求，返回原始响应（状态码 + 响应头 + 响应体），可选是否跟随重定向。
///
/// 供需要读取响应头（如 302 的 `Location`）或自行处理非 JSON 响应的场景使用；
/// 其余场景优先用 [`http_request_with_proxy`]。失败（网络错误 / 代理配置错误）
/// 返回 `(0, HashMap::new(), 错误信息)`，由调用方根据 status 判断。
pub async fn http_request_raw(
    url: &str,
    method: &str,
    body: Option<Value>,
    headers: Option<&HashMap<String, String>>,
    proxy: Option<&str>,
    follow_redirects: bool,
) -> (u16, HashMap<String, String>, String) {
    let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET);
    let client = match proxy.map(str::trim).filter(|value| !value.is_empty()) {
        Some(proxy) => {
            let mut builder = http_client_builder().proxy(match reqwest::Proxy::all(proxy) {
                Ok(proxy) => proxy,
                Err(e) => return (0, HashMap::new(), format!("代理地址无效: {e}")),
            });
            if !follow_redirects {
                builder = builder.redirect(reqwest::redirect::Policy::none());
            }
            match builder.build() {
                Ok(client) => client,
                Err(e) => return (0, HashMap::new(), format!("代理客户端创建失败: {e}")),
            }
        }
        None => {
            if follow_redirects {
                http_client().clone()
            } else {
                match http_client_builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                {
                    Ok(client) => client,
                    Err(e) => return (0, HashMap::new(), format!("客户端创建失败: {e}")),
                }
            }
        }
    };
    let mut req = client.request(method, url);
    req = req.header("Content-Type", "application/json");
    if let Some(h) = headers {
        for (k, v) in h {
            req = req.header(k, v);
        }
    }
    if let Some(b) = body {
        req = req.json(&b);
    }
    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let mut resp_headers = HashMap::new();
            for (k, v) in resp.headers() {
                if let Ok(vs) = v.to_str() {
                    resp_headers.insert(k.as_str().to_string(), vs.to_string());
                }
            }
            let text = resp.text().await.unwrap_or_default();
            (status, resp_headers, text)
        }
        Err(e) => (0, HashMap::new(), error_chain(&e)),
    }
}

/// 判断响应是否因 token 失效被拒（用于触发刷新重试）。
///
/// 与 checkin / travel 原实现逐字一致：401/403 或消息弱关键字命中即视为未授权。
/// 注意这是宽版本（弱关键字含「过期」）；credits 的窄版本语义不同，不合并。
pub(crate) fn is_unauthorized(resp: &Value) -> bool {
    let code = resp.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
    if code == 10085 || resp.get("failureKind").and_then(Value::as_str) == Some("gateway_html") {
        return false;
    }
    if code == 401 || code == 403 {
        return true;
    }
    let msg = resp
        .get("message")
        .or_else(|| resp.get("msg"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_lowercase();
    ["unauthorized", "401", "登录", "失效", "过期", "token"]
        .iter()
        .any(|k| msg.contains(k))
}

/// 从 JSON 数字或字符串解析数字（与 credits / official_usage 原实现逐字一致）。
pub(crate) fn parse_number(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
}
