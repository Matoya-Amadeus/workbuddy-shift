//! 旧目录树工作区名反查：`history/<md5(工作区)>` 只有不可逆哈希，但客户端自己的
//! `User/workspaceStorage/<目录>/workspace.json` 保存了打开过的文件夹/工作区路径。
//!
//! 反查口径与扩展写盘时一致：把 `workspace.json` 里的 `folder` / `workspace` URI
//! 还原成本机路径，取 `md5(路径)` 与原哈希比对，命中就返回目录名（其余信息不读）。
//! 没命中（工作区已删除 / workspaceStorage 被清过）时不返回名字，前端继续回退
//! 「工作区 #N」——绝不拿哈希冒充名称。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::*;
use crate::modules::vscode_cn_inject::{codebuddy_ide_data_dir, CodeBuddyIdeFlavor};

/// 某数据仓可读到的「工作区哈希 → 真实目录名」映射。
///
/// 只看 VS Code 系（`ScopeSegment::Uid`）；JetBrains 的项目名已经由 `projectKey` 解码，
/// 不走这里。
pub(super) fn workspace_names_for(spec: SessionStoreSpec) -> HashMap<String, String> {
    // 单测用临时数据根，不读本机真实客户端目录；反查内核由 workspace_names.rs 用例覆盖。
    if cfg!(test) {
        return HashMap::new();
    }
    let mut map = HashMap::new();
    for data_dir in user_data_dirs(spec) {
        collect_workspace_storage(&data_dir.join("User").join("workspaceStorage"), &mut map);
    }
    map
}

/// 可测入口：从给定的 `workspaceStorage` 根目录收集映射。
///
/// 生产路径只走 [`workspace_names_for`]，这里只给用例注入临时目录用。
#[cfg(test)]
pub(super) fn workspace_names_from_storage(storage: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    collect_workspace_storage(storage, &mut map);
    map
}

/// 各客户端保存 `workspaceStorage` 的用户数据目录。
fn user_data_dirs(spec: SessionStoreSpec) -> Vec<PathBuf> {
    if spec == CODEBUDDY_IDE_STORE {
        [CodeBuddyIdeFlavor::Cn, CodeBuddyIdeFlavor::Intl]
            .into_iter()
            .filter_map(codebuddy_ide_data_dir)
            .collect()
    } else if spec == VSCODE_STORE {
        vscode_data_dir().into_iter().collect()
    } else {
        Vec::new()
    }
}

/// VS Code 官方版用户数据目录（与 `vscode_ext` 的解析保持同一口径）。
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

fn collect_workspace_storage(storage: &Path, out: &mut HashMap<String, String>) {
    let Ok(entries) = std::fs::read_dir(storage) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(doc) = read_json(&path.join("workspace.json")) else {
            continue;
        };
        let Some(uri) = doc
            .get("folder")
            .or_else(|| doc.get("workspace"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let Some(local_path) = uri_to_local_path(uri) else {
            continue;
        };
        let Some(name) = workspace_label(&local_path) else {
            continue;
        };
        for input in hash_inputs(&local_path) {
            let digest = md5::compute(input.as_bytes());
            out.insert(format!("{digest:x}"), name.clone());
        }
    }
}

/// 客户端计算工作区哈希时可能用到的路径口径：原样本机路径（Windows 反斜杠），
/// 兼收大小写差异与正斜杠写法，避免跨平台/不同客户端版本的转义差异漏掉匹配。
fn hash_inputs(local_path: &str) -> Vec<String> {
    let mut inputs = vec![local_path.to_string()];
    let lower = local_path.to_lowercase();
    if lower != local_path {
        inputs.push(lower);
    }
    let forward = local_path.replace('\\', "/");
    if forward != local_path {
        inputs.push(forward);
    }
    inputs
}

/// `file:///F%3A/...` / `file:///Users/...` → 本机路径；非 `file://` URI 不解。
pub(super) fn uri_to_local_path(uri: &str) -> Option<String> {
    let rest = uri.trim().strip_prefix("file://")?;
    let decoded = percent_decode(rest);
    let trimmed = decoded.strip_prefix('/').unwrap_or(&decoded);
    if is_windows_drive_path(trimmed) {
        return Some(trimmed.replace('/', "\\"));
    }
    if decoded.is_empty() {
        None
    } else {
        Some(decoded)
    }
}

/// 工作区的显示名：路径最后一段（`.code-workspace` 文件去掉扩展名）。
///
/// 盘符根目录（`C:` / `C:\`）没有可展示的名字：末段会退化成一个盘符，把它当工作区名
/// 只会显示成「C:」。这类条目直接返回 `None`，前端仍回退「工作区 #N」。
pub(super) fn workspace_label(path: &str) -> Option<String> {
    let normalized = path.trim().trim_end_matches(['/', '\\']);
    if normalized.is_empty() {
        return None;
    }
    let last = normalized.split(['/', '\\']).next_back()?.trim();
    if last.is_empty() {
        return None;
    }
    let stem = last.strip_suffix(".code-workspace").unwrap_or(last).trim();
    if stem.is_empty() || is_drive_root(stem) {
        None
    } else {
        Some(stem.to_string())
    }
}

/// `C:` 这种只有盘符的末段（大小写无关）。
fn is_drive_root(segment: &str) -> bool {
    let mut chars = segment.chars();
    matches!(
        (chars.next(), chars.next(), chars.next()),
        (Some(drive), Some(':'), None) if drive.is_ascii_alphabetic()
    )
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 3 <= bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(value) = hex.and_then(|text| u8::from_str_radix(text, 16).ok()) {
                out.push(value);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_windows_drive_path(path: &str) -> bool {
    let mut chars = path.chars();
    matches!(
        (chars.next(), chars.next(), chars.next()),
        (Some(drive), Some(':'), Some('/')) if drive.is_ascii_alphabetic()
    )
}
