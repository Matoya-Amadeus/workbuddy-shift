//! 链接预览：CN/国际版链接预览入口与 flavor 过滤。
//!
//! 新版会话库（`codebuddy.db`）与旧目录树在这里统一装配：
//!
//! - 新版库通道（[`links_preview_db`]）负责纯新库会话，正文/判定都读单份 JSONL；
//! - 旧目录树通道（[`vscode_session_sync::links_preview_in_for_variant`]）只给旧格式会话兜底；
//! - 两边的结果都必须再过一遍成员存活过滤（[`filter_live_preview_groups`]）：新版库已确认
//!   失效的成员（删除 / 归档 / 归属变化 / 新版库已接管却查无此行）所在组直接不展示，
//!   与关联组管理页/批量清理共用 [`crate::modules::codebuddy_ide_session::DbMemberLiveness`]
//!   口径。否则旧目录树里残留的索引与目录会把已删除/已归档的幽灵组重新带进「关联会话」。

use std::collections::HashSet;

use super::db_common::target_uid_of;
use super::*;
use crate::modules::codebuddy_ide_session::DbMemberLiveness;
use crate::modules::session_link;

/// 预览「当前国内版 IDE 账号 → 目标账号」可同步的关联会话（只读，不写任何会话正文）。
pub fn links_preview(target_acc: &Value) -> Result<Value, String> {
    links_preview_for(IdeFlavor::Cn, target_acc)
}

/// 预览「当前国际版 IDE 账号 → 目标账号」可同步的关联会话（语义与国内版一致）。
pub fn links_preview_intl(target_acc: &Value) -> Result<Value, String> {
    links_preview_for(IdeFlavor::Intl, target_acc)
}

pub(super) fn links_preview_for(flavor: IdeFlavor, target_acc: &Value) -> Result<Value, String> {
    let source_uid = active_source_uid(flavor)?;
    let target_uid = target_uid_of(target_acc)?;
    if source_uid == target_uid {
        return Err("当前账号与目标账号相同，无需同步会话".to_string());
    }
    let paths = SessionPaths::for_codebuddy_ide();
    let variant = link_variant(flavor);
    let live =
        |session_id: &str, uid: &str| codebuddy_ide_session::member_liveness(session_id, uid);

    // 新版库通道：纯新库会话的同步预览（缺库时返回空列表，不报错）。
    let db_report = links_preview_db(&paths, &source_uid, target_acc, variant)?;

    // 旧目录树通道：只有旧数据根存在时才扫描；兼容尚未升级新版 IDE 的机器。
    let legacy_report = match codebuddy_ide_session::ide_data_root() {
        Some(root) => Some(vscode_session_sync::links_preview_in_for_variant(
            CODEBUDDY_IDE_STORE,
            &root,
            &paths,
            &source_uid,
            target_acc,
            variant,
        )?),
        None => None,
    };

    let Some(legacy_report) = legacy_report else {
        let mut report = db_report;
        report["groups"] = Value::Array(filter_live_preview_groups(
            &report,
            &source_uid,
            &target_uid,
            &live,
        ));
        return Ok(report);
    };

    // 两路结果的组按 groupId 去重（新库优先），再按关联主表顺序排列。
    let mut combined = filter_live_preview_groups(&db_report, &source_uid, &target_uid, &live);
    let mut seen: HashSet<String> = combined
        .iter()
        .filter_map(|item| item.get("groupId").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    for item in filter_live_preview_groups(&legacy_report, &source_uid, &target_uid, &live) {
        let duplicate = item
            .get("groupId")
            .and_then(Value::as_str)
            .is_some_and(|id| !seen.insert(id.to_string()));
        if !duplicate {
            combined.push(item);
        }
    }
    if let session_link::StoreState::Ready(store) = session_link::load_store(&paths) {
        let order: std::collections::HashMap<&str, usize> = store
            .groups
            .iter()
            .enumerate()
            .map(|(index, group)| (group.id.as_str(), index))
            .collect();
        combined.sort_by_key(|item| {
            item.get("groupId")
                .and_then(Value::as_str)
                .and_then(|id| order.get(id).copied())
                .unwrap_or(usize::MAX)
        });
    }

    let mut report = legacy_report;
    report["groups"] = Value::Array(combined);
    // 任一通道可用即 `ready`；两路都不可用时保留旧通道给出的状态与原因。
    if db_report.get("storeStatus").and_then(Value::as_str) == Some("ready") {
        report["storeStatus"] = json!("ready");
        if let Some(object) = report.as_object_mut() {
            object.remove("storeError");
        }
    } else if report.get("storeStatus").is_none() {
        report["storeStatus"] = db_report
            .get("storeStatus")
            .cloned()
            .unwrap_or_else(|| json!("missing"));
    }
    Ok(report)
}

/// 按成员存活口径过滤预览组：任一侧成员对新版会话库已确认失效（`Gone`）就剔除整组。
///
/// - `Gone`：删除 / 归档 / 归属变化（迁移到别的账号）/ 新版库已接管该账号却查无此行；
/// - `Alive` / `Uncertain`：保留（`Uncertain` 是客户端正在写正文的瞬时态，fail-open）；
/// - `Absent`：新版库没有结论（旧格式会话 / 未升级机器），保留，交给旧目录树口径。
///
/// `liveness` 可注入，单测直接验证过滤语义，不读真实 `~/.codebuddy`。
pub(super) fn filter_live_preview_groups(
    report: &Value,
    source_uid: &str,
    target_uid: &str,
    liveness: &dyn Fn(&str, &str) -> DbMemberLiveness,
) -> Vec<Value> {
    report
        .get("groups")
        .and_then(Value::as_array)
        .map(|groups| {
            groups
                .iter()
                .filter(|item| {
                    !side_gone(item, "source", source_uid, liveness)
                        && !side_gone(item, "target", target_uid, liveness)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// 预览条目某一侧的代表成员是否已被新版会话库确认失效。
fn side_gone(
    item: &Value,
    side: &str,
    uid: &str,
    liveness: &dyn Fn(&str, &str) -> DbMemberLiveness,
) -> bool {
    let Some(session_id) = item
        .get(side)
        .and_then(|member| member.get("sessionId"))
        .and_then(Value::as_str)
    else {
        // 缺少代表成员摘要的条目无从校验：保留（不因结构变化误藏）。
        return false;
    };
    matches!(liveness(session_id, uid), DbMemberLiveness::Gone)
}
