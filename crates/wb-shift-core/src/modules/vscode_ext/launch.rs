//! 打开 / 聚焦 VS Code（登录页准备等场景：不依赖它必须曾被我们关闭过）。

#[cfg(not(target_os = "macos"))]
use std::path::PathBuf;

#[cfg(not(target_os = "macos"))]
use super::status::{launch_vscode, running_instance};
#[cfg(target_os = "macos")]
use crate::modules::process;

#[cfg(target_os = "macos")]
use super::status::{
    is_vscode_running, liveness_error, open_error_reason, wait_for_liveness,
    DEFAULT_LIVENESS_POLICY,
};

/// 定位未运行时安装的 VS Code 可执行文件（Windows / Linux）：先看运行实例有没有可执行路径，
/// 再看标准安装位置 / PATH。macOS 由 `open -b com.microsoft.VSCode` 兜底，不需要路径。
#[cfg(not(target_os = "macos"))]
fn discover_vscode_exe() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            candidates.push(
                PathBuf::from(&local)
                    .join("Programs")
                    .join("Microsoft VS Code")
                    .join("Code.exe"),
            );
        }
        for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(root) = std::env::var_os(env_key) {
                candidates.push(
                    PathBuf::from(root)
                        .join("Microsoft VS Code")
                        .join("Code.exe"),
                );
            }
        }
        for candidate in &candidates {
            if candidate.is_file() {
                return Some(candidate.clone());
            }
        }
        if let Ok(output) = std::process::Command::new("where").arg("Code.exe").output() {
            if output.status.success() {
                if let Some(line) = String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                {
                    let path = PathBuf::from(line);
                    if path.is_file() {
                        return Some(path);
                    }
                }
            }
        }
        None
    }
    #[cfg(target_os = "linux")]
    {
        for candidate in ["/usr/share/code/code", "/usr/bin/code", "/snap/bin/code"] {
            let path = PathBuf::from(candidate);
            if path.is_file() {
                return Some(path);
            }
        }
        if let Ok(output) = std::process::Command::new("which").arg("code").output() {
            if output.status.success() {
                let line = String::from_utf8_lossy(&output.stdout);
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    return Some(PathBuf::from(trimmed));
                }
            }
        }
        None
    }
}

/// 打开 / 聚焦 VS Code：运行中优先激活已有窗口，未运行则启动并做有界存活探测。
///
/// 与 [`launch_vscode`] 的区别：后者只用于「刚被我们关闭」的实例（必须有启动路径）；
/// 这里用于登录页准备等需要「无论原先是否在运行都拉起编辑器」的场景。
pub(crate) fn open_vscode() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        // `open -b` 在运行中会激活已有窗口，未运行则按 bundle id 启动；
        // 两种都走存活探测，避免把秒退误报成已打开。
        let out = process::run_cmd_timeout("open", &["-b", "com.microsoft.VSCode"], 10)
            .ok_or_else(|| "打开 VS Code 失败：open 超时".to_string())?;
        if !out.status.success() {
            return Err(format!("打开 VS Code 失败：{}", open_error_reason(&out)));
        }
        if wait_for_liveness(DEFAULT_LIVENESS_POLICY, is_vscode_running) {
            Ok(())
        } else {
            Err(liveness_error(DEFAULT_LIVENESS_POLICY))
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut inst = running_instance();
        if inst.launch_target().is_none() {
            inst.main_exe = discover_vscode_exe();
        }
        if inst.launch_target().is_none() {
            return Err("未找到 VS Code 可执行文件，请手动打开 VS Code 后重试".to_string());
        }
        launch_vscode(&inst)
    }
}
