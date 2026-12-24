//! CodeBuddy CN IDE（桌面客户端）账号切换。
//!
//! 复用 WorkBuddy 账号库中的 CN token（www.codebuddy.cn），写入
//! `~/Library/Application Support/CodeBuddy CN/.../state.vscdb` 的 Safe Storage
//! secret，并可选重启 CodeBuddy CN。与 CodeBuddy CLI（`~/.codebuddy`）完全独立。

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::modules::account::{self, get_str};
#[cfg(not(target_os = "windows"))]
use crate::modules::config::home_dir;
use crate::modules::config::{
    atomic_write, clear_codebuddy_cn_app_cache, load_codebuddy_cn_app_cache, now_ms,
    save_codebuddy_cn_app_cache, store_dir,
};
// 复用 process 模块带并发管道读取的正确实现；本地轮询版会在子进程输出
// 超过 64KB（如 `ps -axo pid=,args=`）时因管道写满而死锁到超时。
use crate::modules::process;
// 关闭路径统一走别名：Windows 侧的自我保护现在由 `process::inspect_self`（fail-closed）负责，
// 命中后直接返回错误、不执行 `taskkill`。
use crate::modules::process::run_cmd_timeout as run_cmd;
use crate::modules::variant::codebuddy_domain_for;
use crate::modules::vscode_cn_inject::{
    codebuddy_cn_data_dir, codebuddy_cn_state_db_path, has_secret_row_for,
    inject_codebuddy_cn_secret, read_codebuddy_cn_secret, CODEBUDDY_CN_TARGET,
};

const STATE_FILE: &str = "codebuddy_cn_ide.json";
#[cfg(target_os = "macos")]
const MACOS_BUNDLE_ID: &str = "com.tencent.codebuddycn";
#[cfg(any(test, target_os = "macos"))]
const MACOS_APP_NAMES: [&str; 2] = ["WorkBuddy Code CN.app", "CodeBuddy CN.app"];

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

fn windows_image_stem(name: &str) -> &str {
    let file = name.rsplit(['\\', '/']).next().unwrap_or(name).trim();
    // 按字节判断 ASCII 后缀，再用 get 切片：多字节字符（中文 / emoji）的字节长度
    // 可能让 `len - 4` 落在字符边界外，直接切片会 panic。
    let bytes = file.as_bytes();
    if bytes.len() < 4 || !bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".exe") {
        return file;
    }
    match file.get(..file.len() - 4) {
        Some(stem) => stem.trim(),
        None => file,
    }
}

/// 精确映像名：`CodeBuddy CN` 或 5.1 更名后的 `WorkBuddy Code CN`（忽略 .exe / 路径 / 大小写）。
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
fn is_codebuddy_cn_image_name(name: &str) -> bool {
    let stem = windows_image_stem(name);
    stem.eq_ignore_ascii_case("CodeBuddy CN") || stem.eq_ignore_ascii_case("WorkBuddy Code CN")
}

/// 路径是否含独立国内目录分量 `CodeBuddy CN` 或 `WorkBuddy Code CN`。
fn path_contains_codebuddy_cn_dir(path: &str) -> bool {
    path.split(['\\', '/']).any(|part| {
        part.eq_ignore_ascii_case("CodeBuddy CN") || part.eq_ignore_ascii_case("WorkBuddy Code CN")
    })
}

/// Windows CN 可执行文件：`CodeBuddy CN.exe` / `WorkBuddy Code CN.exe`，或位于国内目录下的
/// `CodeBuddy.exe` / `WorkBuddy Code.exe`。国际目录与国际裸名一律不算（与国际版互斥）。
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
fn is_codebuddy_cn_windows_exe(path: &str) -> bool {
    if is_codebuddy_cn_image_name(path) {
        return true;
    }
    let stem = windows_image_stem(path);
    (stem.eq_ignore_ascii_case("CodeBuddy") || stem.eq_ignore_ascii_case("WorkBuddy Code"))
        && path_contains_codebuddy_cn_dir(path)
}

fn persist_cn_app_cache(path: &Path) {
    if load_codebuddy_cn_app_cache().as_deref() == Some(path) {
        return;
    }
    let _ = save_codebuddy_cn_app_cache(path);
}

#[cfg(any(test, target_os = "macos"))]
fn macos_cn_app_candidates(home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(MACOS_APP_NAMES.len() * 2);
    for name in MACOS_APP_NAMES {
        out.push(PathBuf::from("/Applications").join(name));
        out.push(home.join("Applications").join(name));
    }
    out
}

/// 缓存指向旧 `.app` 名且已不存在时，映射到同目录下的更名候选（绝不返回自身）。
#[cfg(any(test, target_os = "macos"))]
fn remap_renamed_macos_app(path: &Path) -> Option<PathBuf> {
    let file_name = path.file_name()?.to_str()?;
    if !MACOS_APP_NAMES.contains(&file_name) {
        return None;
    }
    let next = MACOS_APP_NAMES.iter().find(|name| *name != &file_name)?;
    Some(path.parent()?.join(next))
}

#[cfg(any(test, target_os = "macos"))]
fn macos_cn_main_patterns(resolved_app: Option<&Path>) -> Vec<String> {
    match resolved_app {
        Some(app) => vec![format!("{}/Contents/MacOS", app.display())],
        None => MACOS_APP_NAMES
            .iter()
            .map(|name| format!("{name}/Contents/MacOS"))
            .collect(),
    }
}

#[cfg(any(test, target_os = "macos"))]
fn macos_cn_bundle_patterns(resolved_app: Option<&Path>) -> Vec<String> {
    match resolved_app {
        Some(app) => vec![app.display().to_string()],
        None => MACOS_APP_NAMES.iter().map(|s| (*s).to_string()).collect(),
    }
}

#[cfg(target_os = "macos")]
fn macos_cn_running_app_path() -> Option<PathBuf> {
    let patterns = macos_cn_main_patterns(None);
    for (_pid, args) in process::macos_rows_by_patterns(&patterns) {
        if let Some(p) = process::extract_app_bundle_from_args(&args) {
            if process::is_app_bundle(&p) {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn macos_cn_mdfind_app_path() -> Option<PathBuf> {
    let query = format!("kMDItemCFBundleIdentifier == '{MACOS_BUNDLE_ID}'c");
    let out = run_cmd("mdfind", &[query.as_str()], 5)?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(PathBuf::from)
}

#[cfg(target_os = "macos")]
fn macos_cn_app_path_resolved() -> Option<PathBuf> {
    if let Some(p) = macos_cn_running_app_path() {
        persist_cn_app_cache(&p);
        return Some(p);
    }
    if let Some(cached) = load_codebuddy_cn_app_cache() {
        if process::is_app_bundle(&cached) {
            return Some(cached);
        }
        if let Some(new_p) = remap_renamed_macos_app(&cached) {
            if process::is_app_bundle(&new_p) {
                persist_cn_app_cache(&new_p);
                return Some(new_p);
            }
        }
        clear_codebuddy_cn_app_cache();
    }
    for p in macos_cn_app_candidates(&home_dir()) {
        if process::is_app_bundle(&p) {
            persist_cn_app_cache(&p);
            return Some(p);
        }
    }
    if let Some(p) = macos_cn_mdfind_app_path() {
        if process::is_app_bundle(&p) {
            persist_cn_app_cache(&p);
            return Some(p);
        }
    }
    None
}

#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
fn windows_cn_fallback_exe_candidates(
    local_appdata: Option<&str>,
    program_files: Option<&str>,
    program_files_x86: Option<&str>,
    username: Option<&str>,
    drives: &[char],
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push = |p: PathBuf| {
        if !out.iter().any(|e| e == &p) {
            out.push(p);
        }
    };
    // 显式 (目录, exe) 配对，全部满足 `is_codebuddy_cn_windows_exe`。
    let installs = [
        ("WorkBuddy Code CN", "WorkBuddy Code CN.exe"),
        ("CodeBuddy CN", "CodeBuddy CN.exe"),
        ("CodeBuddy CN", "CodeBuddy.exe"),
        ("WorkBuddy Code CN", "CodeBuddy.exe"),
        ("WorkBuddy Code CN", "WorkBuddy Code.exe"),
    ];
    let mut push_install = |base: PathBuf| {
        for (folder, exe) in installs {
            push(base.join(folder).join(exe));
        }
    };
    if let Some(local) = local_appdata.map(str::trim).filter(|s| !s.is_empty()) {
        push_install(PathBuf::from(local).join("Programs"));
    }
    if let Some(pf) = program_files.map(str::trim).filter(|s| !s.is_empty()) {
        push_install(PathBuf::from(pf));
    }
    if let Some(pf86) = program_files_x86.map(str::trim).filter(|s| !s.is_empty()) {
        push_install(PathBuf::from(pf86));
    }
    let user = username.map(str::trim).filter(|s| !s.is_empty());
    for drive in drives {
        let letter = drive.to_ascii_uppercase();
        if !letter.is_ascii_alphabetic() {
            continue;
        }
        // 明确带根：`PathBuf::from("C:")` 是盘符相对路径（join 出 `C:Users\…`），
        // 必须以 `C:/` 表示盘符根（Windows 上 join 归一为 `C:\Users\…`）。
        let root = format!("{letter}:/");
        if let Some(user) = user {
            push_install(
                PathBuf::from(&root)
                    .join("Users")
                    .join(user)
                    .join("AppData")
                    .join("Local")
                    .join("Programs"),
            );
        }
        push_install(PathBuf::from(&root).join("Program Files"));
    }
    out
}

#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
fn keep_windows_cn_row(row: &process::WindowsProcessRow) -> bool {
    let path_s = row
        .exe_path
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let file_name = path_s.rsplit(['\\', '/']).next().unwrap_or("").trim();
    if process::is_self_image_name(&row.name) || process::is_self_image_name(file_name) {
        return false;
    }
    if process::is_crashpad_helper_name(&row.name) || process::is_crashpad_helper_name(file_name) {
        return false;
    }
    is_codebuddy_cn_windows_exe(&row.name)
        || is_codebuddy_cn_windows_exe(file_name)
        || (!path_s.is_empty() && is_codebuddy_cn_windows_exe(&path_s))
}

#[cfg(target_os = "windows")]
fn is_existing_cn_exe(path: &Path) -> bool {
    path.is_file() && is_codebuddy_cn_windows_exe(&path.to_string_lossy())
}

#[cfg(target_os = "windows")]
fn windows_cn_process_rows() -> Vec<process::WindowsProcessRow> {
    let self_pid = std::process::id();
    // `WorkBuddy Code.exe` 也要枚举：它在 CN 安装目录下由 `keep_windows_cn_row` 放行
    // （`is_codebuddy_cn_windows_exe` 认 CN 目录），与下方兜底配对里已有的
    // `("WorkBuddy Code CN", "WorkBuddy Code.exe")` 对齐；裸名与国际目录仍被同一条过滤拒掉，
    // 漏掉这一项会让「CN 目录下的 `WorkBuddy Code.exe`」在运行时被误判为未运行。
    let images = [
        "CodeBuddy CN.exe",
        "WorkBuddy Code CN.exe",
        "CodeBuddy.exe",
        "WorkBuddy Code.exe",
    ]
    .iter()
    .map(|name| (*name).to_string())
    .collect::<Vec<_>>();
    // 无 WMI 首选：Toolhelp32 快照 + 映像名精确匹配（旧的 `Get-CimInstance Win32_Process`
    // 在 WMI 不可用 / 权限受限时整段返回空，容易误判「未运行」）。
    let snapshot = process::snapshot_rows_for_images(&images);
    let kept: Vec<_> = snapshot
        .into_iter()
        .filter(|row| row.pid != self_pid && keep_windows_cn_row(row))
        .collect();
    if !kept.is_empty() {
        return kept;
    }
    // 兜底：tasklist 逐个映像名（快照不可用 / 句柄耗尽的环境）。
    let mut fallback = Vec::new();
    for image in [
        "CodeBuddy CN.exe",
        "WorkBuddy Code CN.exe",
        "CodeBuddy.exe",
        "WorkBuddy Code.exe",
    ] {
        fallback.extend(process::windows_tasklist_image_rows(image));
    }
    fallback
        .into_iter()
        .filter(|row| row.pid != self_pid && keep_windows_cn_row(row))
        .collect()
}

#[cfg(target_os = "windows")]
fn windows_cn_running_exe() -> Option<PathBuf> {
    windows_cn_process_rows()
        .into_iter()
        .find_map(|row| row.exe_path.filter(|p| is_existing_cn_exe(p)))
}

#[cfg(target_os = "windows")]
fn windows_cn_registry_exe_candidates() -> Vec<PathBuf> {
    let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
$out = @()
$names = @('CodeBuddy CN.exe', 'WorkBuddy Code CN.exe', 'CodeBuddy.exe', 'WorkBuddy Code.exe')
$appHives = @(
  'HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths',
  'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths',
  'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\App Paths'
)
foreach ($hive in $appHives) {
  foreach ($n in $names) {
    $key = Join-Path $hive $n
    $props = Get-ItemProperty -LiteralPath $key
    if ($props) {
      $def = $props.'(default)'
      if ($def) { $out += [string]$def }
      if ($props.Path) { $out += [string](Join-Path $props.Path $n) }
    }
  }
}
$unHives = @(
  'HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall',
  'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall',
  'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall'
)
foreach ($hive in $unHives) {
  Get-ChildItem -LiteralPath $hive | ForEach-Object {
    $dn = $_.GetValue('DisplayName')
    if (-not $dn) { return }
    $dnl = [string]$dn
    if ($dnl -match 'workbuddy-shift') { return }
    if ($dnl -match 'WorkBuddy AI') { return }
    if ($dnl -notmatch 'CodeBuddy CN|WorkBuddy Code CN') { return }
    $icon = $_.GetValue('DisplayIcon')
    if ($icon) { $out += [string]$icon }
    $loc = $_.GetValue('InstallLocation')
    if ($loc) {
      $out += [string](Join-Path $loc 'CodeBuddy CN.exe')
      $out += [string](Join-Path $loc 'WorkBuddy Code CN.exe')
      $out += [string](Join-Path $loc 'CodeBuddy.exe')
      $out += [string](Join-Path $loc 'WorkBuddy Code.exe')
    }
  }
}
$out | ForEach-Object { $_ }
"#;
    let Some(stdout) = process::ps_output(script, 8) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in stdout.lines() {
        let Some(parsed) = process::parse_windows_display_icon(line) else {
            continue;
        };
        if process::is_self_image_name(&parsed) {
            continue;
        }
        if !is_codebuddy_cn_windows_exe(&parsed) {
            continue;
        }
        let pb = PathBuf::from(parsed);
        if !out.iter().any(|e| e == &pb) {
            out.push(pb);
        }
    }
    out
}

#[cfg(target_os = "windows")]
fn windows_cn_exe_path_resolved() -> Option<PathBuf> {
    if let Some(p) = windows_cn_running_exe() {
        persist_cn_app_cache(&p);
        return Some(p);
    }
    if let Some(cached) = load_codebuddy_cn_app_cache() {
        if is_existing_cn_exe(&cached) {
            return Some(cached);
        }
        clear_codebuddy_cn_app_cache();
    }
    for p in windows_cn_registry_exe_candidates() {
        if is_existing_cn_exe(&p) {
            persist_cn_app_cache(&p);
            return Some(p);
        }
    }
    let local = std::env::var("LOCALAPPDATA").ok();
    let pf = std::env::var("PROGRAMFILES").ok();
    let pf86 = std::env::var("PROGRAMFILES(X86)").ok();
    let user = std::env::var("USERNAME").ok();
    let drives = process::existing_windows_drives();
    for p in windows_cn_fallback_exe_candidates(
        local.as_deref(),
        pf.as_deref(),
        pf86.as_deref(),
        user.as_deref(),
        &drives,
    ) {
        if is_existing_cn_exe(&p) {
            persist_cn_app_cache(&p);
            return Some(p);
        }
    }
    None
}

mod session_link;
mod status;
mod switch;

pub use session_link::build_session_json;
#[allow(unused_imports)]
pub(crate) use session_link::{match_account_for_token, parse_token_from_secret};
pub use status::{
    active_cn_ide_uid, codebuddy_cn_app_path, detect_current_account, is_codebuddy_cn_running,
    status,
};
pub use switch::{close_codebuddy_cn, launch_codebuddy_cn, switch_account};
#[allow(unused_imports)]
pub(crate) use switch::{inject_session_and_finish, validate_switch_target};

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(unused_imports)]
    use super::session_link::*;
    #[allow(unused_imports)]
    use super::status::*;
    #[allow(unused_imports)]
    use super::switch::*;
    include!("tests/switch.rs");
    include!("tests/session_link_shape.rs");
}
