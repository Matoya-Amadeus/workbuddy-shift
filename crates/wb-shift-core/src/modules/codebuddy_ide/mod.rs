//! CodeBuddy 国际版 IDE（桌面客户端）账号切换。
//!
//! 复用 WorkBuddy AI 账号库中的 token，写入
//! `~/Library/Application Support/CodeBuddy/.../state.vscdb` 的 Safe Storage
//! secret，并可选重启 CodeBuddy。与 CodeBuddy CN、CodeBuddy CLI 完全独立。

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::modules::account::{self, get_str};
#[cfg(target_os = "macos")]
use crate::modules::config::home_dir;
use crate::modules::config::{
    atomic_write, clear_codebuddy_ide_app_cache, load_codebuddy_ide_app_cache, now_ms,
    save_codebuddy_ide_app_cache, store_dir,
};
use crate::modules::variant::{codebuddy_domain_for, WbVariant};
// 复用 process 模块带并发管道读取的正确实现；本地轮询版会在子进程输出
// 超过 64KB（如 `ps -axo pid=,args=`）时因管道写满而死锁到超时。
use crate::modules::process;
// 关闭路径统一走别名：Windows 侧的自我保护现在由 `process::inspect_self`（fail-closed）负责，
// 命中后直接返回错误、不执行 `taskkill`。
use crate::modules::process::run_cmd_timeout as run_cmd;
use crate::modules::vscode_cn_inject::{
    codebuddy_ide_data_dir, has_secret_row_for, inject_codebuddy_ide_secret,
    read_codebuddy_ide_secret, CodeBuddyIdeFlavor, CODEBUDDY_INTL_TARGET,
};
use crate::modules::vscode_session::is_safe_uid;

fn intl_data_dir() -> Option<PathBuf> {
    codebuddy_ide_data_dir(CodeBuddyIdeFlavor::Intl)
}

fn intl_state_db_path() -> Option<PathBuf> {
    intl_data_dir().map(|d| d.join("User").join("globalStorage").join("state.vscdb"))
}

fn inject_intl_secret(plaintext: &str, user_data_dir: Option<&Path>) -> Result<PathBuf, String> {
    inject_codebuddy_ide_secret(CodeBuddyIdeFlavor::Intl, plaintext, user_data_dir)
}

fn read_intl_secret(user_data_dir: Option<&Path>) -> Result<Option<String>, String> {
    read_codebuddy_ide_secret(CodeBuddyIdeFlavor::Intl, user_data_dir)
}

const STATE_FILE: &str = "codebuddy_ide.json";
#[cfg(target_os = "macos")]
const MACOS_BUNDLE_ID: &str = "com.tencent.codebuddy";
#[cfg(any(test, target_os = "macos"))]
const MACOS_APP_NAMES: [&str; 2] = ["WorkBuddy Code.app", "CodeBuddy.app"];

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

/// 精确映像名：`CodeBuddy` 或 5.1 更名后的 `WorkBuddy Code`（忽略 .exe / 路径 / 大小写）。
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
fn is_codebuddy_ide_image_name(name: &str) -> bool {
    let stem = windows_image_stem(name);
    stem.eq_ignore_ascii_case("CodeBuddy") || stem.eq_ignore_ascii_case("WorkBuddy Code")
}

/// 路径是否含独立国内版目录分量 `CodeBuddy CN` 或 `WorkBuddy Code CN`（不是国际版）。
fn path_contains_codebuddy_cn_dir(path: &str) -> bool {
    path.split(['\\', '/']).any(|part| {
        part.eq_ignore_ascii_case("CodeBuddy CN") || part.eq_ignore_ascii_case("WorkBuddy Code CN")
    })
}

/// Windows 国际 IDE：`CodeBuddy.exe` / `WorkBuddy Code.exe`，且路径不含国内版目录。
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
fn is_codebuddy_ide_windows_exe(path: &str) -> bool {
    if path_contains_codebuddy_cn_dir(path) {
        return false;
    }
    is_codebuddy_ide_image_name(path)
}

fn persist_ide_app_cache(path: &Path) {
    if load_codebuddy_ide_app_cache().as_deref() == Some(path) {
        return;
    }
    let _ = save_codebuddy_ide_app_cache(path);
}

#[cfg(any(test, target_os = "macos"))]
fn macos_ide_app_candidates(home: &Path) -> Vec<PathBuf> {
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
fn macos_ide_main_patterns(resolved_app: Option<&Path>) -> Vec<String> {
    match resolved_app {
        Some(app) => vec![format!("{}/Contents/MacOS", app.display())],
        None => MACOS_APP_NAMES
            .iter()
            .map(|name| format!("{name}/Contents/MacOS"))
            .collect(),
    }
}

#[cfg(any(test, target_os = "macos"))]
fn macos_ide_bundle_patterns(resolved_app: Option<&Path>) -> Vec<String> {
    match resolved_app {
        Some(app) => vec![app.display().to_string()],
        None => MACOS_APP_NAMES.iter().map(|s| (*s).to_string()).collect(),
    }
}

#[cfg(target_os = "macos")]
fn macos_ide_running_app_path() -> Option<PathBuf> {
    let patterns = macos_ide_main_patterns(None);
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
fn macos_ide_mdfind_app_path() -> Option<PathBuf> {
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
fn macos_ide_app_path_resolved() -> Option<PathBuf> {
    if let Some(p) = macos_ide_running_app_path() {
        persist_ide_app_cache(&p);
        return Some(p);
    }
    if let Some(cached) = load_codebuddy_ide_app_cache() {
        if process::is_app_bundle(&cached) {
            return Some(cached);
        }
        if let Some(new_p) = remap_renamed_macos_app(&cached) {
            if process::is_app_bundle(&new_p) {
                persist_ide_app_cache(&new_p);
                return Some(new_p);
            }
        }
        clear_codebuddy_ide_app_cache();
    }
    for p in macos_ide_app_candidates(&home_dir()) {
        if process::is_app_bundle(&p) {
            persist_ide_app_cache(&p);
            return Some(p);
        }
    }
    if let Some(p) = macos_ide_mdfind_app_path() {
        if process::is_app_bundle(&p) {
            persist_ide_app_cache(&p);
            return Some(p);
        }
    }
    None
}

#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
fn windows_ide_fallback_exe_candidates(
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
    // 显式 (目录, exe) 配对：避免把 WorkBuddy Code 目录与 CodeBuddy.exe 混配。
    let installs = [
        ("WorkBuddy Code", "WorkBuddy Code.exe"),
        ("CodeBuddy", "CodeBuddy.exe"),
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
fn keep_windows_ide_row(row: &process::WindowsProcessRow) -> bool {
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
    if path_contains_codebuddy_cn_dir(&path_s) {
        return false;
    }
    is_codebuddy_ide_windows_exe(&row.name)
        || is_codebuddy_ide_windows_exe(file_name)
        || (!path_s.is_empty() && is_codebuddy_ide_windows_exe(&path_s))
}

#[cfg(target_os = "windows")]
fn is_existing_ide_exe(path: &Path) -> bool {
    path.is_file() && is_codebuddy_ide_windows_exe(&path.to_string_lossy())
}

#[cfg(target_os = "windows")]
fn windows_ide_process_rows() -> Vec<process::WindowsProcessRow> {
    let self_pid = std::process::id();
    // 无 WMI 首选：Toolhelp32 快照 + 映像名精确匹配（旧的 `Get-CimInstance Win32_Process`
    // 在 WMI 不可用 / 权限受限时整段返回空，容易误判「未运行」）。
    let images = ["CodeBuddy.exe", "WorkBuddy Code.exe"]
        .iter()
        .map(|name| (*name).to_string())
        .collect::<Vec<_>>();
    let snapshot = process::snapshot_rows_for_images(&images);
    let kept: Vec<_> = snapshot
        .into_iter()
        .filter(|row| row.pid != self_pid && keep_windows_ide_row(row))
        .collect();
    if !kept.is_empty() {
        return kept;
    }
    // 兜底：tasklist 逐个映像名（快照不可用 / 句柄耗尽的环境）。
    let mut fallback = Vec::new();
    for image in ["CodeBuddy.exe", "WorkBuddy Code.exe"] {
        fallback.extend(process::windows_tasklist_image_rows(image));
    }
    fallback
        .into_iter()
        .filter(|row| row.pid != self_pid && keep_windows_ide_row(row))
        .collect()
}

#[cfg(target_os = "windows")]
fn windows_ide_running_exe() -> Option<PathBuf> {
    windows_ide_process_rows()
        .into_iter()
        .find_map(|row| row.exe_path.filter(|p| is_existing_ide_exe(p)))
}

#[cfg(target_os = "windows")]
fn windows_ide_registry_exe_candidates() -> Vec<PathBuf> {
    let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
$out = @()
$names = @('CodeBuddy.exe', 'WorkBuddy Code.exe')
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
    if ($dnl -match 'CodeBuddy CN|WorkBuddy Code CN') { return }
    if ($dnl -notmatch 'CodeBuddy|WorkBuddy Code') { return }
    $icon = $_.GetValue('DisplayIcon')
    if ($icon) { $out += [string]$icon }
    $loc = $_.GetValue('InstallLocation')
    if ($loc) {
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
        if !is_codebuddy_ide_windows_exe(&parsed) {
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
fn windows_ide_exe_path_resolved() -> Option<PathBuf> {
    if let Some(p) = windows_ide_running_exe() {
        persist_ide_app_cache(&p);
        return Some(p);
    }
    if let Some(cached) = load_codebuddy_ide_app_cache() {
        if is_existing_ide_exe(&cached) {
            return Some(cached);
        }
        clear_codebuddy_ide_app_cache();
    }
    for p in windows_ide_registry_exe_candidates() {
        if is_existing_ide_exe(&p) {
            persist_ide_app_cache(&p);
            return Some(p);
        }
    }
    let local = std::env::var("LOCALAPPDATA").ok();
    let pf = std::env::var("PROGRAMFILES").ok();
    let pf86 = std::env::var("PROGRAMFILES(X86)").ok();
    let user = std::env::var("USERNAME").ok();
    let drives = process::existing_windows_drives();
    for p in windows_ide_fallback_exe_candidates(
        local.as_deref(),
        pf.as_deref(),
        pf86.as_deref(),
        user.as_deref(),
        &drives,
    ) {
        if is_existing_ide_exe(&p) {
            persist_ide_app_cache(&p);
            return Some(p);
        }
    }
    None
}

mod detect;
mod status;
mod switch;

pub use detect::{active_intl_ide_uid, build_session_json, detect_current_account};
pub use status::{codebuddy_ide_app_path, is_codebuddy_ide_running, status};
pub use switch::{close_codebuddy_ide, launch_codebuddy_ide, switch_account};
#[allow(unused_imports)]
pub(crate) use switch::{inject_session_and_finish, validate_switch_target};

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
}
