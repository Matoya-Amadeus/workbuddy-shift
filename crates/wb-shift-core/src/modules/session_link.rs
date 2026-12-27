//! 会话复制关联组、配对基线与操作日志（design §2 / §3.1 / §4 的存储与内容层）。
//!
//! 落点（全部位于工具存储根 `~/.workbuddy-shift` 下，路径由
//! [`crate::modules::session::SessionPaths`] 注入）：
//!   - `session_links.json`                  关联组主表（version + revision + groups）
//!   - `session-links/baselines/{ref}.json`  配对基线（有序行摘要 + 总摘要 + 记录数）
//!   - `session-links/operations/{id}.json`  复制操作日志（阶段 + 预分配目标 UUID）
//!   - `session-links/previews/{id}.json`    预览凭据（服务端保存的版本绑定，一次性的）
//!   - `locks/session-ops-{variant}.lock`    档位操作锁（跨进程，覆盖整个会话操作）
//!   - `locks/session-links.lock`            关联存储短时全局锁（读改写在锁内进行）
//!
//! 锁顺序固定为「档位操作锁 → 关联存储锁」，任何调用方不得反向获取，避免死锁。
//! `atomic_write` 只防半写，不能代替互斥；关联的读改写必须在存储锁内完成。
//!
//! 读取语义区分 Missing / Ready / Unavailable：只有「首次使用且没有任何未完成痕迹」
//! 才按 Missing 初始化；损坏、权限失败、未知版本、主文件缺失但残留未完成操作或基线
//! 一律 Unavailable——保留现场并禁止写入，不得降级成空表后保存。预览凭据不算痕迹
//! （一次性、可随时重发），主文件缺失时不得据此拒绝初始化。
//!
//! 判定（design §3.2）由 [`decide_sync`] 承担：给定双方内容状态与配对共同基线即可确定
//! 结果，不做任何 IO；差集多重集只用于解释记录数，不参与自动勾选。
//! 目标内容被来源内容完整包含时（目标为来源的严格有序前缀）直接判快进，不依赖配对
//! 基线——对齐 git fast-forward 的 ancestor 语义，追加同步零覆盖。

mod content;
mod content_repair;
pub mod legacy_import;
mod link_store;
mod operation_log;
mod preview;
mod sync_decision;

// 旧版关联导入（issue #58）：只服务于「一次性迁移」，不进任何热路径。
pub use legacy_import::{
    apply as legacy_import_apply, detect as legacy_import_detect,
    dismiss_notice as legacy_import_dismiss_notice,
    notice_dismissed as legacy_import_notice_dismissed, pending_import as legacy_import_pending,
    preview as legacy_import_preview, LegacyDetect, LegacyGroupClass, LegacyGroupPreview,
    LegacyImportContext, LegacyImportOptions, LegacyImportPreview, LegacyImportReport,
    LegacyImportSummary, LegacyNamespacePeek, PendingImport,
};

// 本模块的 re-export 只服务本 crate（`session` / `session_backup` 等模块），没有跨 crate 使用者，
// 因此内部项一律 `pub(crate)`；只有其它模块的单测仍按旧路径 `session_link::X` 取的少数项保留 pub
// （见下方单独分组，生产路径不直接使用），本模块单测则直接 import 对应子模块。
// 预览摘要缓存（R5-16）：只读判定可命中，执行路径不提供正文因此无法复用。
pub(crate) use content::{
    fingerprint_cache, stamp_content, BoundedCache, ContentStamp, FingerprintedContent,
};
// 单测专用的真实读取计数：证明预览缓存命中时不再触发正文读取（R5-16 验收口径）。
#[cfg(test)]
pub(crate) use content::real_read_count;
pub(crate) use content::{
    full_digest_of, is_ordered_prefix, line_digest_of, normalize_jsonl,
    normalize_jsonl_masking_with_latest, normalize_jsonl_with_latest, normalize_last_incomplete,
    read_content_digests, read_content_snapshot, read_content_snapshot_masking,
    read_content_snapshot_masking_diag, to_hex, total_digest_of, ContentDiagnostic,
    ContentSnapshot, ContentState, DroppedLine, ListFacts, NormalizedContent, ReadPolicy,
    RepairSummary, NORMALIZATION_VERSION, SESSION_ID_MARKER,
};
// Q1：大文件流式归一与「只要摘要」的读取入口（同步计划 / spool 逐行改写共用）。
pub(crate) use content::stream_verify_enabled;
pub(crate) use content::{
    hash_file_prefix, hash_file_stream, is_streamed_large, is_strict_ordered_extension,
    read_content_summary_masking, stream_line_facts, StreamAccumulator,
    STREAM_VERIFY_THRESHOLD_BYTES,
};
pub(crate) use content::{inspect_stream_source, normalize_line_incomplete};
// 单测专用：按策略读取的诊断入口（生产只用 `read_content_snapshot_masking_diag`）。
#[cfg(test)]
pub(crate) use content::read_content_snapshot_diag;
// 正文记录的毫秒时间戳：只服务 `sessions.last_activity_at`（复制/同步写库时取正文最新值），
// 与内容判定口径无关。
pub(crate) use content::latest_record_timestamp;
// 复制路径专用的容错修复（严格校验失败的兜底，只读源内容、只产出内存副本）。
pub(crate) use content_repair::{repair_jsonl_for_copy, repair_jsonl_for_copy_with, JsonlRepair};
pub(crate) use link_store::{
    active_member_for, add_active_member, baseline_memo, find_group_for_identity, find_member,
    find_pair_base, inheritable_baseline, load_baseline, load_pair_baseline,
    load_pair_baseline_cached, load_store, load_store_with_repairs, member_variant,
    representative_member, save_baseline, set_member_state, set_pair_base, with_link_store_write,
    BaselineState, LinkGroup, LinkMember, LinkStore, MemberState, StoreState,
};
// 旧公开路径：其它模块的单测仍按 `session_link::X` 取这些项（生产路径不直接使用）。
// R12 分级自愈的公开面：`repair_session_links`（T1-c）与诊断包从这里取。
pub use link_store::{
    audit_links, pair_key, sanitize_store, validate_store, BaselineRecord, LinkAudit, PairBase,
    BASELINE_VERSION, LINK_STORE_VERSION,
};
pub(crate) use operation_log::{
    find_pending_operation, pending_operations, prune_operations, save_operation, scan_operations,
    try_acquire_client_ops_lock, try_acquire_variant_ops_lock, OpPhase, Operation, OperationMember,
    RecoveryIssue, RecoveryReport, TemporaryFileIssue, KEEP_COMPLETED_OPERATIONS,
    LOCK_BUSY_MESSAGE_PREFIX, LOCK_UNAVAILABLE_MESSAGE_PREFIX, OPERATION_VERSION,
    OP_SCAN_PROBLEM_PREFIX,
};
// 旧公开路径：其它模块的单测仍按 `session_link::X` 取这些项（生产路径不直接使用）。
// `FileLock` 一并导出：`auth_file` 的凭据写入锁（issue #202）要持有同一个 RAII 守卫类型，
// 锁语义（try_lock + Busy/Unavailable 分类 + Drop 释放）仍只有本模块一份实现。
pub use operation_log::{try_lock_file, FileLock, LockError};
pub(crate) use preview::{
    group_structure_fingerprint, load_preview_token, save_preview_token, verify_preview,
    PreviewBinding, PreviewMemberBinding,
};
// 旧公开路径：其它模块的单测仍按 `session_link::X` 取该常量（生产路径不直接使用）。
pub use preview::PREVIEW_TOKEN_VERSION;
pub(crate) use sync_decision::{
    decide_sync, unverifiable_sides, SyncDecision, SyncMode, SyncVerdict,
};

// ---------------------------------------------------------------------------
// 同组遮蔽（issue #46 / #49）：所有判定通道共用同一份取值口径
// ---------------------------------------------------------------------------
//
// 三条规则只写在这里一次，四个通道（组矩阵、切换预览 / 执行前复核、IDE 新库预览、插件预览）
// 都必须走它：任一通道自己拼 id 集合，就会出现「列表说可同步、预览说分歧」这类按客户端不同
// 而不同的判定。详见 `content::ComparableMask`。

/// 组内全部成员的 `(session_id, 成员状态)`，**不过滤 `state`**。
///
/// `stale` / `superseded` 的历史成员必须留在集合里：成员被替换/失效后，它的 id 仍然留在
/// 副本的 `$._meta.baggage` 里，过滤掉就遮不到，「换过一次账号」的组会重新报分歧。
pub(crate) fn group_mask_members(group: &LinkGroup) -> Vec<(String, String)> {
    group
        .members
        .iter()
        .filter(|member| !member.session_id.trim().is_empty())
        .map(|member| {
            (
                member.session_id.trim().to_string(),
                member.state.as_str().to_string(),
            )
        })
        .collect()
}

/// 组内全部成员的会话 id（比较口径的遮蔽集合）。
pub(crate) fn group_mask_ids(group: &LinkGroup) -> Vec<String> {
    group_mask_members(group)
        .into_iter()
        .map(|(session_id, _)| session_id)
        .collect()
}

/// 组内成员 id 集合 + 状态的指纹：列表快照缓存与预览判定缓存的键要素。
///
/// 成员状态也参与指纹：遮蔽集合本身与状态无关，但组矩阵与组摘要与状态有关——成员从
/// `active` 变 `superseded` 之后必须重算（验收 6）。
pub(crate) fn group_mask_fingerprint(group: &LinkGroup) -> u64 {
    let members = group_mask_members(group);
    let rows: Vec<(&str, &str)> = members
        .iter()
        .map(|(session_id, state)| (session_id.as_str(), state.as_str()))
        .collect();
    content::sibling_fingerprint(&rows)
}

/// 一个组的遮蔽上下文：成员 id 集合 + 指纹，**一个组只算一次**。
///
/// 组内成员数可达上千（#49 是 1170）：逐成员重算 id 集合是平方级开销，`Arc` 让每个成员的
/// 探测/读取都只付一次引用计数的代价。
#[derive(Debug, Clone)]
pub(crate) struct GroupMask {
    ids: std::sync::Arc<Vec<String>>,
    fingerprint: u64,
}

impl GroupMask {
    /// 由组算出遮蔽集合与指纹。
    pub(crate) fn of(group: &LinkGroup) -> Self {
        Self {
            ids: std::sync::Arc::new(group_mask_ids(group)),
            fingerprint: group_mask_fingerprint(group),
        }
    }

    /// 由显式 id 集合构造（用例，以及只有 id 没有成员的调用方）。
    ///
    /// 指纹口径与 [`Self::of`] 一致（同样的 id 集合得到同样的结果），但没有成员状态可言，
    /// 因此状态位一律按空串参与哈希——生产路径不要用它，避免两条口径悄悄分叉。
    #[cfg(test)]
    pub(crate) fn from_ids(ids: Vec<String>) -> Self {
        let fingerprint = {
            let rows: Vec<(&str, &str)> = ids.iter().map(|id| (id.as_str(), "")).collect();
            content::sibling_fingerprint(&rows)
        };
        Self {
            ids: std::sync::Arc::new(ids),
            fingerprint,
        }
    }

    /// 遮蔽用的 id 集合（含全部成员，不过滤状态）。
    pub(crate) fn ids(&self) -> &[String] {
        self.ids.as_slice()
    }

    /// 可共享的 id 集合（缓存条目、`ContentProbe` 之类要跨调用持有它）。
    pub(crate) fn ids_shared(&self) -> std::sync::Arc<Vec<String>> {
        self.ids.clone()
    }

    /// 集合 + 成员状态的指纹（缓存键要素）。
    pub(crate) fn fingerprint(&self) -> u64 {
        self.fingerprint
    }
}

#[cfg(test)]
mod tests;
