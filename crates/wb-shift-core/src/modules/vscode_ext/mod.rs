//! VS Code 内 CodeBuddy 扩展（`tencent-cloud.coding-copilot`）账号切换。
//!
//! 复用 WorkBuddy 账号库中的 CN token（www.codebuddy.cn），写入 VS Code 用户数据目录
//! （`%APPDATA%\Code` / `~/Library/Application Support/Code` / `$XDG_CONFIG_HOME/Code`）
//! 下 `User/globalStorage/state.vscdb` 的 Safe Storage secret：
//! `secret://{"extensionId":"tencent-cloud.coding-copilot","key":"Tencent-Cloud.coding-copilot.new.accessToken"}`。
//!
//! 与 CodeBuddy CN IDE（`codebuddy_cn_ide`）共用同一套 Safe Storage 加解密流程，
//! 仅目标描述符不同。写入前 VS Code 必须完全退出（主进程把 ItemTable 全量缓存在内存，
//! 运行中写入读不到也留不住）：`restart = true` 时由本模块负责
//! 「优雅退出 → 等待进程退出 → 注入 → 重新打开」，超时只报错、**绝不强杀**。
//! 扩展从未登录（`state.vscdb` 无会话 secret 行）时按新会话载荷写入，不再要求先登录一次。

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "macos"))]
use std::process::Stdio;
use std::time::Duration;
#[cfg(not(target_os = "windows"))]
use std::time::Instant;

use crate::modules::account::{self, get_str};
use crate::modules::auth_file::build_account_obj;
use crate::modules::codebuddy_cn_ide::{match_account_for_token, parse_token_from_secret};
use crate::modules::config::{atomic_write, atomic_write_bytes, now_ms, store_dir};
use crate::modules::process;
use crate::modules::variant::codebuddy_domain_for;
use crate::modules::vscode_cn_inject::{
    existing_state_db_path_for, has_secret_row_for, inject_secret_for, read_secret_for,
    remove_auth_secret_rows_for, state_db_path_for, VscodeSafeStorageTarget,
};

const STATE_FILE: &str = "vscode_ext.json";
/// VS Code 扩展的 marketplace id（= secret key 中的 `extensionId`）。
///
/// 也是插件宿主 `exthost/` 下本扩展日志目录名的判定依据（`limits::scan` 用它把
/// `ms-python.python`、`github.copilot-chat` 等无关扩展的日志排除在候选集之外）。
pub(crate) const EXTENSION_ID: &str = "tencent-cloud.coding-copilot";
/// 扩展写入 globalState 的 id 前缀（= 载荷顶层 `id`）。
const PAYLOAD_ID: &str = "Tencent-Cloud.coding-copilot";

/// VS Code CodeBuddy 扩展目标描述符。
///
/// 目录解析是**唯一扩展点**：目前仅支持官方 `Code`，暂不处理 Insiders / Cursor /
/// 便携版 `--user-data-dir`，如需扩展只需替换 `data_dir_resolver`。
pub(crate) const VSCODE_TARGET: VscodeSafeStorageTarget = VscodeSafeStorageTarget {
    data_dir_resolver: vscode_data_dir,
    display_name: "VS Code",
    secret_item_prefix_extension_id: EXTENSION_ID,
    secret_key: "Tencent-Cloud.coding-copilot.new.accessToken",
    macos_keychain_service: "Code Safe Storage",
    linux_secret_tool_app_names: &["Code", "code"],
};

/// 解析 VS Code 官方版用户数据目录（单点，可扩展）。
///
/// - Windows: `%APPDATA%\Code`（`dirs::data_dir()` 即 Roaming）。
/// - macOS: `~/Library/Application Support/Code`。
/// - Linux: `$XDG_CONFIG_HOME/Code`（缺省 `~/.config/Code`）。
fn vscode_data_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        Some(crate::modules::config::home_dir().join("Library/Application Support/Code"))
    }
    #[cfg(target_os = "windows")]
    {
        dirs::data_dir().map(|d| d.join("Code"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        dirs::config_dir().map(|d| d.join("Code"))
    }
}

/// VS Code state.vscdb 路径。
pub fn vscode_ext_state_db_path() -> Option<PathBuf> {
    state_db_path_for(&VSCODE_TARGET)
}

/// 只读定位现有 VS Code `state.vscdb`（不创建目录/文件）；不存在返回 `None`。
pub(crate) fn existing_state_db_path() -> Option<PathBuf> {
    existing_state_db_path_for(&VSCODE_TARGET, None)
}

/// 只删除 CodeBuddy 插件登录 secret 行（本地登出、不吊销服务端会话）。
pub(crate) fn remove_ext_auth_secret_rows() -> Result<Vec<String>, String> {
    remove_auth_secret_rows_for(&VSCODE_TARGET, None)
}

/// 清除 `vscode_ext.json` 里的 `activeAccountId` 回退来源；返回修改前的原始字节，
/// 供失败回滚恢复（文件原本不存在时返回 `None`）。
pub(crate) fn clear_active_account_state() -> Result<Option<Vec<u8>>, String> {
    let path = state_path();
    let previous = match std::fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(format!(
                "读取 VS Code 插件本地状态失败（{}）：{error}",
                path.display()
            ))
        }
    };
    if previous.is_none() {
        return Ok(None);
    }
    let mut state = load_state();
    let Some(obj) = state.as_object_mut() else {
        return Ok(previous);
    };
    if obj.remove("activeAccountId").is_none() {
        return Ok(previous);
    }
    obj.insert("updatedAt".to_string(), json!(now_ms()));
    save_state(&state)?;
    Ok(previous)
}

/// 回滚 [`clear_active_account_state`] 的改动：恢复原文件字节（原本不存在则删除文件）。
pub(crate) fn restore_active_account_state(previous: Option<&[u8]>) {
    let path = state_path();
    match previous {
        Some(bytes) => {
            let _ = atomic_write_bytes(&path, bytes);
        }
        None => {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn state_path() -> PathBuf {
    store_dir().join(STATE_FILE)
}

fn load_state() -> Value {
    std::fs::read_to_string(state_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}))
}

fn save_state(state: &Value) -> Result<(), String> {
    let path = state_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let content = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    atomic_write(&path, &content).map_err(|e| e.to_string())
}

fn set_active_account_id(account_id: &str) -> Result<(), String> {
    let mut state = load_state();
    if let Some(obj) = state.as_object_mut() {
        obj.insert("activeAccountId".to_string(), json!(account_id));
        obj.insert("updatedAt".to_string(), json!(now_ms()));
    }
    save_state(&state)
}

fn active_account_id_from_state() -> Option<String> {
    load_state()
        .get("activeAccountId")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 把底层解密错误翻译成更明确的用户文案（尤其非 `v10` 前缀的场景）。
fn describe_secret_error(err: String) -> String {
    if err.contains("Unexpected ciphertext prefix")
        || err.contains("Unsupported Linux ciphertext prefix")
    {
        format!(
            "{err}\n\n检测到 VS Code 使用了当前版本不支持的 Safe Storage 加密前缀（可能是 Chromium 127+ 的 v20 app-bound 加密）。目前仅支持 v10，请反馈该问题。"
        )
    } else {
        err
    }
}

/// 账号条目的匹配键：优先 `uid`，缺失时回退 `id`（均取非空字符串）。
fn account_entry_key(entry: &Value) -> Option<&str> {
    entry
        .get("uid")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            entry
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
}

/// 从 `auth_raw` 取一个非空字符串字段（原生 secret 的 `sessionState` / `scope` / `domain`
/// 等来自 OAuth `auth` 响应；与 CN / 国际版 IDE 注入同口径）。
fn auth_raw_str(acc: &Value, key: &str) -> Option<String> {
    acc.pointer("/auth_raw")
        .and_then(|raw| raw.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn normalize_ts_ms(ts: i64) -> i64 {
    if ts > 0 && ts < 100_000_000_000 {
        ts.saturating_mul(1000)
    } else {
        ts
    }
}

/// 账号库里的 refresh token 绝对到期时间（毫秒）：顶层 → `auth_raw` → `refreshedAt` + `refreshExpiresIn`。
fn refresh_expires_at_of(acc: &Value) -> Option<i64> {
    acc.get("refreshExpiresAt")
        .and_then(Value::as_i64)
        .or_else(|| {
            acc.pointer("/auth_raw/refreshExpiresAt")
                .and_then(Value::as_i64)
        })
        .map(normalize_ts_ms)
        .or_else(|| {
            let last = normalize_ts_ms(acc.get("refreshedAt").and_then(Value::as_i64)?);
            let secs = acc
                .pointer("/auth_raw/refreshExpiresIn")
                .and_then(Value::as_i64)?;
            Some(last.saturating_add(secs.saturating_mul(1000)))
        })
}

/// 与 #136 的 CN / 国际版 IDE 注入同口径：`expiresIn` / `refreshExpiresIn` 是相对
/// `lastRefreshTime` 的有效期秒数（不是绝对时间戳），缺失时用官方默认值。
fn auth_timing(acc: &Value) -> (i64, i64) {
    let expires_in = acc
        .pointer("/auth_raw/expiresIn")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .unwrap_or(2_419_200);
    let refresh_expires_in = acc
        .pointer("/auth_raw/refreshExpiresIn")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .unwrap_or(2_591_999);
    (expires_in, refresh_expires_in)
}

/// `auth.lastRefreshTime`：用账号库的 `refreshedAt`（秒级归一为毫秒、未来时间钳到当前时间，
/// 缺省退回当前时间），不每次构建都写 `now_ms()`。
fn last_refresh_time(acc: &Value, now: i64) -> i64 {
    acc.get("refreshedAt")
        .and_then(Value::as_i64)
        .map(normalize_ts_ms)
        .filter(|ts| *ts > 0)
        .map(|ts| ts.min(now))
        .unwrap_or(now)
}

/// 构造写入 VS Code 扩展 secret 的会话 JSON（merge 策略）。
///
/// 先以既有明文为底（保留 `accounts[]` / `auth` 等扩展私有字段），仅覆盖账号身份相关的
/// 顶层键与 `auth` 内的凭据键；读不到既有 secret（未登录）时退化为新建完整载荷
/// （`accounts` 单元素）。
pub fn build_ext_session_json(acc: &Value, existing: Option<&str>) -> String {
    let uid = get_str(acc, "uid").unwrap_or_default();
    let domain = codebuddy_domain_for(
        get_str(acc, "domain").unwrap_or_default().as_str(),
        account::variant_of(acc),
    );
    let auth_domain = auth_raw_str(acc, "domain").unwrap_or_else(|| domain.clone());
    let refresh_token = get_str(acc, "refresh_token").unwrap_or_default();
    let access_token = get_str(acc, "access_token").unwrap_or_default();
    let token_type = get_str(acc, "token_type")
        .or_else(|| auth_raw_str(acc, "tokenType"))
        .unwrap_or_else(|| "Bearer".to_string());
    let expires_at = acc.get("expiresAt").and_then(|v| v.as_i64()).unwrap_or(0);
    let (expires_in, refresh_expires_in) = auth_timing(acc);
    let refresh_expires_at = refresh_expires_at_of(acc);
    let now = now_ms();

    let mut root: serde_json::Map<String, Value> = existing
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    // 目标账号条目：显式 lastLogin=true，供顶层 account 与 accounts[] upsert 复用。
    let mut account_obj = build_account_obj(acc);
    if let Some(map) = account_obj.as_object_mut() {
        map.insert("lastLogin".to_string(), json!(true));
    }

    // auth 同样走 merge：以既有 auth 为底，只覆盖身份/凭据键，扩展私有键
    //（`scope` / `sessionState` / `notBeforePolicy` 等）原样保留。
    let mut auth: serde_json::Map<String, Value> = root
        .get("auth")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    auth.insert("accessToken".to_string(), json!(access_token));
    auth.insert("refreshToken".to_string(), json!(refresh_token));
    auth.insert("tokenType".to_string(), json!(token_type));
    auth.insert("domain".to_string(), json!(auth_domain));
    auth.insert("expiresAt".to_string(), json!(expires_at));
    auth.insert("expiresIn".to_string(), json!(expires_in));
    auth.insert("refreshExpiresIn".to_string(), json!(refresh_expires_in));
    match refresh_expires_at {
        // 账号库优先
        Some(value) => {
            auth.insert("refreshExpiresAt".to_string(), json!(value));
        }
        // 账号库没有：保留既有值；连既有值也没有时维持旧的 0（不让键凭空消失）。
        None if !auth.contains_key("refreshExpiresAt") => {
            auth.insert("refreshExpiresAt".to_string(), json!(0));
        }
        None => {}
    }
    auth.insert(
        "lastRefreshTime".to_string(),
        json!(last_refresh_time(acc, now)),
    );
    // 原生 secret 的 auth 带 sessionState / scope（来自 auth_raw）；缺失时不写该键，
    // 保留既有 auth 的扩展私有值，不伪造 null / 空串。
    if let Some(session_state) = auth_raw_str(acc, "sessionState") {
        auth.insert("sessionState".to_string(), json!(session_state));
    }
    if let Some(scope) = auth_raw_str(acc, "scope") {
        auth.insert("scope".to_string(), json!(scope));
    }

    root.insert("id".to_string(), json!(PAYLOAD_ID));
    root.insert("token".to_string(), json!(access_token));
    root.insert("refreshToken".to_string(), json!(refresh_token));
    root.insert("expiresAt".to_string(), json!(expires_at));
    root.insert("domain".to_string(), json!(domain));
    root.insert(
        "accessToken".to_string(),
        json!(format!("{uid}+{access_token}")),
    );
    root.insert("converted".to_string(), json!(true));
    root.insert("account".to_string(), account_obj.clone());
    root.insert("auth".to_string(), Value::Object(auth));

    // accounts[] upsert：保留其他账号条目、数组顺序稳定，并把当前账号标记为 lastLogin。
    // 命中（按 uid，缺失回退 id）原地替换，未命中追加；数组不存在或非数组则新建单元素数组。
    let target_key = account_entry_key(&account_obj).map(str::to_string);
    let has_accounts_array = root.get("accounts").map(Value::is_array).unwrap_or(false);
    if has_accounts_array {
        if let Some(entries) = root.get_mut("accounts").and_then(Value::as_array_mut) {
            for entry in entries.iter_mut() {
                if let Some(map) = entry.as_object_mut() {
                    map.insert("lastLogin".to_string(), json!(false));
                }
            }
            let matched = target_key.as_deref().and_then(|key| {
                entries
                    .iter()
                    .position(|entry| account_entry_key(entry) == Some(key))
            });
            match matched {
                Some(index) => entries[index] = account_obj,
                None => entries.push(account_obj),
            }
        }
    } else {
        root.insert("accounts".to_string(), json!([account_obj]));
    }

    Value::Object(root).to_string()
}

mod detect;
mod launch;
mod status;
mod switch;

pub use detect::{active_ext_uid, detect_current_account};
pub(crate) use launch::open_vscode;
pub use status::{is_vscode_running, status};
#[allow(unused_imports)]
pub(crate) use switch::validate_switch_target;
pub use switch::{
    close_vscode_for_switch, relaunch_closed_editor, switch_account, switch_account_after_close,
    ClosedEditor,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(unused_imports)]
    use super::detect::*;
    #[allow(unused_imports)]
    use super::status::*;
    #[allow(unused_imports)]
    use super::switch::*;
    include!("tests/switch.rs");
    // 启动后存活探测用例（缺陷二）：测的是 `status.rs` 的 `launch_vscode_with`，
    // 与切换语义无关；单开文件也让 `tests/switch.rs` 留在长文件阈值内。
    include!("tests/status.rs");
    include!("tests/state.rs");
}
