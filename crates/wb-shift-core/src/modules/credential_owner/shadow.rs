//! owner v2 只读影子模式（#143 影子观察期）。
//!
//! 仅读取真实 `credential-owner.json` 的**字节**，在内存中按 #143 已确认的迁移对照表模拟
//! v2 槽位迁移与闸门判定，并与 v1 现行语义对比；本模块**不写 credential-owner.json**、
//! 不读写 auth / 账号库 / 快照，不参与切号/刷新决策，也不取任何写锁。
//!
//! 输出只含判定所需的最小字段：账号 id、旧 owner、模拟槽位、判定与原因、`legacyFromV1`
//! 兼容标记；不含 token / RT / 指纹 / 昵称 / 邮箱 / 路径。`ts` 为导出时刻。
//!
//! 影子判定的基线场景（只用于对比迁移映射，不替代真实闸门）：
//! - 切号视为「目标非 live 且无可用快照」，不读取实时账号库/客户端；
//! - `shift` 槽的指纹校验视为匹配；`role=readonly` / inflight 残留等运行期输入不在本模块；
//! - `verdicts.*.v1` 复刻 v0.10.8 现行语义（文件损坏整文件不可用、IDE 切号不走 owner 闸门）；
//! - `verdicts.*.v2` 按内存中迁移后的槽位与 `legacyFromV1` 兼容标记模拟。
//!
//! 影子输出位置：`<store>/diagnostics/owner-v2-shadow.jsonl`，JSONL 追加写，只保留最近
//! [`OWNER_V2_SHADOW_MAX_LINES`] 行；仅由诊断导出显式触发（见宿主 diagnostics handler）。

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

use crate::modules::config::{atomic_write, now_ms, store_dir};

use super::shadow_eval::simulate_owner_v2_shadow;
use super::store::CREDENTIAL_OWNER_FILE_NAME;

/// 影子输出目录名（位于工具存储根下）。
pub const OWNER_V2_SHADOW_DIR: &str = "diagnostics";
/// 影子输出文件名。
pub const OWNER_V2_SHADOW_FILE_NAME: &str = "owner-v2-shadow.jsonl";
/// 影子输出最大保留行数（追加写，超出后从最旧一批丢弃）。
pub const OWNER_V2_SHADOW_MAX_LINES: usize = 500;

fn shadow_lines_at(root: &Path, ts: i64) -> Vec<Value> {
    let path = root.join(CREDENTIAL_OWNER_FILE_NAME);
    let bytes = match fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        // 读错误按损坏 fail closed（不覆盖原文件）。
        Err(_) => Some(Vec::new()),
    };
    simulate_owner_v2_shadow(bytes.as_deref(), ts)
}

fn write_owner_v2_shadow_report_at(root: &Path, ts: i64) -> Result<PathBuf, String> {
    let new_lines = shadow_lines_at(root, ts);
    let dir = root.join(OWNER_V2_SHADOW_DIR);
    fs::create_dir_all(&dir).map_err(|error| format!("创建影子输出目录失败：{error}"))?;
    let path = dir.join(OWNER_V2_SHADOW_FILE_NAME);
    let mut existing: Vec<String> = fs::read_to_string(&path)
        .map(|text| {
            text.lines()
                .filter(|line| !line.trim().is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    for line in new_lines {
        let text =
            serde_json::to_string(&line).map_err(|error| format!("序列化影子输出失败：{error}"))?;
        existing.push(text);
    }
    if existing.len() > OWNER_V2_SHADOW_MAX_LINES {
        let drain = existing.len() - OWNER_V2_SHADOW_MAX_LINES;
        existing.drain(..drain);
    }
    let content = format!("{}\n", existing.join("\n"));
    atomic_write(&path, &content).map_err(|error| format!("写入影子输出失败：{error}"))?;
    Ok(path)
}

/// 显式自检/诊断导出入口：只读 `credential-owner.json`，把影子对比结果追加到
/// `<store>/diagnostics/owner-v2-shadow.jsonl`。不修改 owner 文件或任何凭据文件。
pub fn write_owner_v2_shadow_report() -> Result<PathBuf, String> {
    write_owner_v2_shadow_report_at(&store_dir(), now_ms())
}

#[cfg(test)]
#[path = "shadow_tests.rs"]
mod tests;
