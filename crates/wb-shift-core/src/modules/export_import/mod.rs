//! 账号导出/导入：解析导入文件、按 uid 去重合并、计数。
//!
//! 纯逻辑（`parse_accounts_json` / `merge_import_records` / `select_export_records`）
//! 不依赖文件系统，便于无 UI 环境单测；`export_accounts` / `import_accounts`
//! 负责读写账号库（`~/.workbuddy-shift/accounts.json`）。
//!
//! `crypto` 是换机迁移用的加密信封（口令 + AES-256-GCM）：只做字节进/字节出，
//! 明文仍是上面这套导出 payload，解密后照样走 `merge_import_records` 的合并语义。
//! `encrypted` 把信封接到文件上（`export_accounts_encrypted_at` /
//! `import_accounts_encrypted_at`），并持有两个宿主共用的口令策略（至少 8 位）。

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::modules::account;

/// 导入结果计数。
///
/// `probes` 是 Q25 新增的**逐账号探活结论**（见 `import::import_accounts_probed`）。
/// 刻意做成同一结构体的字段而不是另一个返回值：两个宿主的响应整形都只读这一个对象，
/// 拆成两个返回值等于让 Tauri command 与 HTTP handler 各拼一次形状。
///
/// 因为多了 `Vec`，这个结构体**不再是 `Copy`**（原有 `Clone` 保留）；字段名与语义
/// 一律不变，`probes` 为空数组即"未探活"（跳过探活 / 旧调用方 / 加密导入的旧入口
/// `import_accounts_encrypted_at`）。T23 起加密导入也走探活（`encrypted::probe_backup`
/// 与明文共用 `import::probe_records`），所以两条导入路径的 `probes` 同形同口径。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImportResult {
    /// 成功合入账号库的数量（含覆盖与新增）。
    pub imported: usize,
    /// 未导入的数量（缺凭据 / 索引越界）。
    pub skipped: usize,
    /// 其中覆盖了同 uid 本地账号的数量。
    pub overwritten: usize,
    /// 逐账号探活结论（脱敏，不含 token）；未探活时为空。
    pub probes: Vec<Value>,
}

mod crypto;
mod encrypted;
mod export;
mod import;

pub use crypto::{decrypt_export, encrypt_export};
pub use encrypted::{
    decrypt_backup_at, export_accounts_encrypted_at, import_accounts_encrypted_at, merge_backup,
    probe_backup, validate_password, DecryptedBackup, MIN_PASSWORD_LEN,
};
pub use export::{
    export_accounts, export_accounts_to_path, select_export_records, write_records_to_file,
};
pub use import::{
    import_accounts, import_accounts_probed, merge_import_records, parse_accounts_json,
    preview_accounts, PROBE_STATUS_INVALID, PROBE_STATUS_UNKNOWN, PROBE_STATUS_VALID,
};

#[cfg(test)]
mod tests {
    use super::*;

    use super::encrypted::merge_encrypted_bytes;
    use super::export::*;
    // issue #232：第三方 `enc:v1:` 密文判定（预览与合并共用同一份）。
    use super::import::is_foreign_ciphertext;
    // Q25：探活 URL 覆盖（把探活打向本地桩，不联网）。
    use super::import::set_probe_url_override;
    include!("tests/import.rs");
    // ISS-09（issue #109）：第三方 `expires_at` → `expiresAt` 归一化用例独立成文件。
    include!("tests/expires_at.rs");
    include!("tests/crypto.rs");
    include!("tests/encrypted.rs");
    // T23：加密导入的探活（解密 → 探活 → 合并写回）。单独成文件是为了不把
    // `tests/encrypted.rs` 撑过 500 行阈值（阈值是用来触发职责审查的，不是拆文件指标）。
    include!("tests/encrypted_probe.rs");
}
