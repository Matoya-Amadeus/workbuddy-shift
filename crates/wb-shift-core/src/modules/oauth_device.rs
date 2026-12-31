//! WorkBuddy 5.14.x 设备会话上报：`/auth/state` 携带官方设备头 + 登录后异步上报设备会话。
//!
//! 设计约束（#159 排查配套，对存量用户零影响）：
//! - **只读**客户端已写入的 `device-id`（与官方客户端共用同一设备身份），绝不生成 / 落盘；
//!   读不到合法 id（或非法 / 过短）→ 整组头与上报全部跳过，请求与改动前逐字一致。
//! - `/auth/state` 是官方唯一要求设备头的登录请求；`/auth/token` 官方自身不带设备头，不加。
//!   `X-Device-Token` / `X-Device-Id-List` 依赖官方原生 SDK / 风控字段，不伪造。
//! - 登录成功后异步 `POST /auth/sessions/report`（3s 超时、任何错误静默忽略），不 await、
//!   不改登录成功结果与账号库；`WB_SHIFT_DISABLE_DEVICE_REPORT=1` 可整体关闭（kill-switch）。

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use crate::modules::config::{home_dir, http_request};
use crate::modules::variant::WbVariant;

const DEVICE_ID_FILE: &str = "device-id";
const MACHINE_ID_FILE: &str = "machine-id";
const DISABLE_ENV: &str = "WB_SHIFT_DISABLE_DEVICE_REPORT";
const SESSION_REPORT_PATH: &str = "/auth/sessions/report";
const REPORT_TIMEOUT: Duration = Duration::from_secs(3);

fn reports_disabled() -> bool {
    std::env::var(DISABLE_ENV)
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// 设备 id 合法形态：官方 `getStableDeviceId` 产出的 UUID / 机器码（trim + 小写后 8–64 位 `[a-z0-9-]`）。
fn valid_device_id(id: &str) -> bool {
    (8..=64).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// 读取某档位数据根下的 `device-id`（缺失/非法时试 `machine-id`）；不写、不生成。
pub(crate) fn device_id_at(home: &Path, variant: WbVariant) -> Option<String> {
    let root = variant.data_root_at(home);
    for name in [DEVICE_ID_FILE, MACHINE_ID_FILE] {
        let Ok(raw) = std::fs::read_to_string(root.join(name)) else {
            continue;
        };
        let id = raw.trim().to_lowercase();
        if valid_device_id(&id) {
            return Some(id);
        }
    }
    None
}

fn current_device_id(variant: WbVariant) -> Option<String> {
    device_id_at(&home_dir(), variant)
}

/// 与官方 `stripLocalSuffix`（`/\.local$/i`）一致：只剥一次尾部 `.local`，大小写不敏感。
fn strip_local_suffix(name: &str) -> &str {
    let bytes = name.as_bytes();
    if bytes.len() >= 6 && bytes[bytes.len() - 6..].eq_ignore_ascii_case(b".local") {
        &name[..bytes.len() - 6]
    } else {
        name
    }
}

/// 与 JS `encodeURIComponent` 等价（仅保留 `A-Za-z0-9-_.!~*'()`）；超长先按字符截 64 个码点。
pub(crate) fn encode_device_name(name: &str) -> Option<String> {
    let stripped = strip_local_suffix(name.trim());
    let clipped: String = stripped.chars().take(64).collect();
    if clipped.is_empty() {
        return None;
    }
    let mut encoded = String::with_capacity(clipped.len());
    for byte in clipped.as_bytes() {
        let ch = *byte as char;
        if ch.is_ascii_alphanumeric()
            || matches!(ch, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')')
        {
            encoded.push(ch);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    Some(encoded)
}

fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let name = String::from_utf8(output.stdout).ok()?;
    let trimmed = name.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn raw_device_name_fallback() -> Option<String> {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    command_output("hostname", &[])
}

/// 与官方 `getFriendlyDeviceName()` 对齐：macOS 优先读 `scutil --get ComputerName`
/// （与 `hostname` 常常不同），失败时回退环境变量 / `hostname`；不写任何文件。
#[cfg(target_os = "macos")]
fn raw_device_name() -> Option<String> {
    command_output("scutil", &["--get", "ComputerName"]).or_else(raw_device_name_fallback)
}

#[cfg(not(target_os = "macos"))]
fn raw_device_name() -> Option<String> {
    raw_device_name_fallback()
}

fn device_name() -> Option<String> {
    encode_device_name(&raw_device_name()?)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn valid_platform_part(part: &str) -> bool {
    !part.is_empty()
        && part.len() <= 63
        && part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// `X-Client-Platform-Version`（官方格式 `<os>/<version>`，不合法时省略该头，不猜）。
fn platform_version() -> Option<String> {
    static CACHE: OnceLock<Option<String>> = OnceLock::new();
    CACHE.get_or_init(compute_platform_version).clone()
}

#[cfg(target_os = "windows")]
fn compute_platform_version() -> Option<String> {
    use windows::Win32::System::SystemInformation::{GetVersionExW, OSVERSIONINFOW};
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` 已按结构大小初始化，API 只写入该结构。
    unsafe { GetVersionExW(&mut info) }.ok()?;
    if info.dwMajorVersion == 0 {
        return None;
    }
    Some(format!("windows/{}", info.dwMajorVersion))
}

#[cfg(target_os = "macos")]
fn compute_platform_version() -> Option<String> {
    let output = std::process::Command::new("sw_vers")
        .arg("-productVersion")
        .output()
        .ok()?;
    let version = String::from_utf8(output.stdout).ok()?;
    let version = version.trim();
    valid_platform_part(version).then(|| format!("macos/{version}"))
}

#[cfg(target_os = "linux")]
fn compute_platform_version() -> Option<String> {
    let text = std::fs::read_to_string("/etc/os-release").ok()?;
    let mut id = None;
    let mut version = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"').trim_matches('\'');
        match key {
            "ID" => id = Some(value.to_string()),
            "VERSION_ID" => version = Some(value.to_string()),
            _ => {}
        }
    }
    let id = id?;
    let version = version?;
    (valid_platform_part(&id) && valid_platform_part(&version)).then(|| format!("{id}/{version}"))
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn compute_platform_version() -> Option<String> {
    None
}

fn device_headers_with(
    device_id: &str,
    name: Option<String>,
    platform: Option<String>,
) -> HashMap<String, String> {
    let mut headers = HashMap::new();
    headers.insert("X-Device-Id".to_string(), device_id.to_string());
    headers.insert("X-Channel-Device-Id".to_string(), device_id.to_string());
    if let Some(name) = name {
        headers.insert("X-Device-Name".to_string(), name);
    }
    if let Some(platform) = platform {
        headers.insert("X-Client-Platform-Version".to_string(), platform);
    }
    headers
}

/// `/auth/state` 请求头：只有本机已有合法 `device-id` 时返回 `Some`（否则调用方传 `None`，与旧行为一致）。
pub(crate) fn state_headers(variant: WbVariant) -> Option<HashMap<String, String>> {
    if reports_disabled() {
        return None;
    }
    let device_id = current_device_id(variant)?;
    Some(device_headers_with(
        &device_id,
        device_name(),
        platform_version(),
    ))
}

fn session_report_url(variant: WbVariant) -> String {
    format!(
        "{}{}{}",
        variant.api_endpoint(),
        variant.api_prefix(),
        SESSION_REPORT_PATH
    )
}

/// 登录写回成功后调用：异步上报一次设备会话，不阻塞、不报错、不改变登录结果。
pub(crate) fn spawn_session_report(
    variant: WbVariant,
    access_token: String,
    domain: String,
    uid: String,
    enterprise_id: Option<String>,
) {
    if reports_disabled() || access_token.trim().is_empty() || uid.trim().is_empty() {
        return;
    }
    let Some(device_id) = current_device_id(variant) else {
        return;
    };
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        // 非 tokio 上下文（例如同步单测）无法后台发送：直接跳过，不影响任何主流程。
        return;
    };
    let mut headers = device_headers_with(&device_id, device_name(), platform_version());
    headers.insert(
        "Authorization".to_string(),
        format!("Bearer {}", access_token.trim()),
    );
    headers.insert("Accept".to_string(), "application/json".to_string());
    if !domain.trim().is_empty() {
        headers.insert("X-Domain".to_string(), domain);
    }
    headers.insert("X-User-Id".to_string(), uid);
    if let Some(enterprise) = enterprise_id.filter(|value| !value.trim().is_empty()) {
        headers.insert("X-Enterprise-Id".to_string(), enterprise.clone());
        headers.insert("X-Tenant-Id".to_string(), enterprise);
    }
    let url = session_report_url(variant);
    runtime.spawn(async move {
        let _ = tokio::time::timeout(
            REPORT_TIMEOUT,
            http_request(&url, "POST", None, Some(&headers)),
        )
        .await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn temp_home(tag: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "wbs-oauth-device-{tag}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("临时目录");
        root
    }

    #[test]
    fn device_id_is_read_per_variant_without_writing() {
        let home = temp_home("ids");
        let cn = home.join(".workbuddy");
        let ai = home.join(".workbuddy-ai");
        fs::create_dir_all(&cn).unwrap();
        fs::create_dir_all(&ai).unwrap();

        // 缺失 → None。
        assert_eq!(device_id_at(&home, WbVariant::Cn), None);

        fs::write(
            cn.join("device-id"),
            "  ABCDEF12-3456-7890-ABCD-EF1234567890 \n",
        )
        .unwrap();
        fs::write(ai.join("device-id"), "12345678-aaaa-bbbb-cccc-1234567890ab").unwrap();
        assert_eq!(
            device_id_at(&home, WbVariant::Cn).as_deref(),
            Some("abcdef12-3456-7890-abcd-ef1234567890")
        );
        assert_eq!(
            device_id_at(&home, WbVariant::Ai).as_deref(),
            Some("12345678-aaaa-bbbb-cccc-1234567890ab")
        );

        // 非法 device-id 回退 machine-id；都不合法 → None。
        fs::write(cn.join("device-id"), "bad id!\n").unwrap();
        fs::write(cn.join("machine-id"), "machine-0001").unwrap();
        assert_eq!(
            device_id_at(&home, WbVariant::Cn).as_deref(),
            Some("machine-0001")
        );
        fs::write(cn.join("machine-id"), "x").unwrap();
        assert_eq!(device_id_at(&home, WbVariant::Cn), None);
        // 只读：不会生成任何文件。
        assert!(!cn.join("device-id.migrated").exists());

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn device_name_encoding_matches_encode_uri_component() {
        assert_eq!(encode_device_name("My PC").as_deref(), Some("My%20PC"));
        assert_eq!(
            encode_device_name("中文-PC").as_deref(),
            Some("%E4%B8%AD%E6%96%87-PC")
        );
        assert_eq!(encode_device_name("  "), None);
        // `.local` 后缀去掉；超过 64 个码点截断。
        assert_eq!(encode_device_name("box.local").as_deref(), Some("box"));
        let long: String = "a".repeat(80);
        assert_eq!(encode_device_name(&long).unwrap().len(), 64);
        // JS encodeURIComponent 不转义的字符保持原样。
        assert_eq!(
            encode_device_name("a-b_c.d!~*'()").as_deref(),
            Some("a-b_c.d!~*'()")
        );
    }

    #[test]
    fn device_headers_only_include_valid_optional_fields() {
        let headers = device_headers_with("dev-12345678", None, None);
        assert_eq!(
            headers.get("X-Device-Id").map(String::as_str),
            Some("dev-12345678")
        );
        assert_eq!(
            headers.get("X-Channel-Device-Id").map(String::as_str),
            Some("dev-12345678")
        );
        assert!(!headers.contains_key("X-Device-Name"));
        assert!(!headers.contains_key("X-Client-Platform-Version"));

        let headers = device_headers_with(
            "dev-12345678",
            Some("My%20PC".into()),
            Some("windows/11".into()),
        );
        assert_eq!(
            headers.get("X-Device-Name").map(String::as_str),
            Some("My%20PC")
        );
        assert_eq!(
            headers.get("X-Client-Platform-Version").map(String::as_str),
            Some("windows/11")
        );
        assert!(!headers.contains_key("X-Device-Token"));
        assert!(!headers.contains_key("X-Device-Id-List"));
    }

    #[test]
    fn session_report_url_is_variant_specific() {
        assert_eq!(
            session_report_url(WbVariant::Cn),
            "https://www.codebuddy.cn/v2/plugin/auth/sessions/report"
        );
        assert_eq!(
            session_report_url(WbVariant::Ai),
            "https://www.workbuddy.ai/v2/plugin/auth/sessions/report"
        );
    }

    /// 官方 `getFriendlyDeviceName` / `stripLocalSuffix` 用 `/\.local$/i` 只剥一次尾部后缀；
    /// Shift 侧 `X-Device-Name` 必须与之逐字一致，才能在「登录设备管理」里认成同一台设备。
    #[test]
    fn encode_device_name_strips_local_suffix_case_insensitively_once() {
        assert_eq!(encode_device_name("Mac.local"), Some("Mac".into()));
        assert_eq!(encode_device_name("Mac.Local"), Some("Mac".into()));
        assert_eq!(encode_device_name("Mac.LOCAL"), Some("Mac".into()));
        assert_eq!(
            encode_device_name("Mac.local.local"),
            Some("Mac.local".into())
        );
        assert_eq!(
            encode_device_name("中文-PC.local"),
            Some("%E4%B8%AD%E6%96%87-PC".into())
        );
    }

    /// macOS 上官方 `getFriendlyDeviceName()` 读 `scutil --get ComputerName`（失败才回退
    /// `os.hostname()`）；本机实测两者常常完全不同，用 hostname 会让设备名在服务端对不上。
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_device_name_prefers_scutil_computer_name() {
        let output = std::process::Command::new("scutil")
            .args(["--get", "ComputerName"])
            .output()
            .expect("scutil 可用");
        let computer_name = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if output.status.success() && !computer_name.is_empty() {
            assert_eq!(raw_device_name().as_deref(), Some(computer_name.as_str()));
            assert_eq!(device_name(), encode_device_name(&computer_name));
        } else {
            // 未设置 ComputerName 的 macOS runner（无图形会话）：按回退路径断言。
            assert_eq!(raw_device_name(), raw_device_name_fallback());
        }
    }
}
