//! 链接预览：CN/国际版链接预览入口与 flavor 过滤。
//!
//! 新版会话库（`codebuddy.db`）与旧目录树在这里统一装配：
//! - 双通道各自返回结果，**任一通道失败不拖垮另一通道**：新库可用时保留新库组，旧通道失败
//!   写入 `legacyStoreStatus` / `legacyStoreError` 保留诊断信息，不静默丢失；
//! - 两路结果都按保守存活口径过滤：仅当新库有同 session id 的正向失效证据（已删 / 已归档 /
//!   归属变化）判 `Gone` 时剔除该组；查无此行的旧会话仍保留（保护未迁移老用户）。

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

    // 旧目录树通道：兼容尚未升级新版 IDE 的机器；失败不回滚新库结果。
    let legacy_result = codebuddy_ide_session::ide_data_root().map(|root| {
        vscode_session_sync::links_preview_in_for_variant(
            CODEBUDDY_IDE_STORE,
            &root,
            &paths,
            &source_uid,
            target_acc,
            variant,
        )
    });

    let legacy_report = match legacy_result {
        None => {
            let mut report = db_report;
            report["groups"] = Value::Array(filter_live_preview_groups(
                &report,
                &source_uid,
                &target_uid,
                &live,
            ));
            return Ok(report);
        }
        Some(Ok(report)) => report,
        Some(Err(error)) => {
            // 旧通道失败不能 `?` 掉新库可用结果；保留错误字段供诊断，不掩盖。
            let mut report = db_report;
            report["groups"] = Value::Array(filter_live_preview_groups(
                &report,
                &source_uid,
                &target_uid,
                &live,
            ));
            report["legacyStoreStatus"] = json!("unavailable");
            report["legacyStoreError"] = json!(error);
            return Ok(report);
        }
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
    // 保留旧通道原始状态/错误，不因为另一通道 ready 而抹掉；整体「任一通道 ready 即 ready」。
    if let Some(object) = report.as_object_mut() {
        let legacy_status = object
            .get("storeStatus")
            .cloned()
            .unwrap_or_else(|| json!("missing"));
        let legacy_error = object.get("storeError").cloned();
        object.insert("legacyStoreStatus".to_string(), legacy_status.clone());
        if let Some(error) = legacy_error {
            object.insert("legacyStoreError".to_string(), error);
        }
        let db_ready = db_report.get("storeStatus").and_then(Value::as_str) == Some("ready");
        let legacy_ready = legacy_status.as_str() == Some("ready");
        if db_ready || legacy_ready {
            object.insert("storeStatus".to_string(), json!("ready"));
        } else if !object.contains_key("storeStatus") {
            object.insert(
                "storeStatus".to_string(),
                db_report
                    .get("storeStatus")
                    .cloned()
                    .unwrap_or_else(|| json!("missing")),
            );
        }
    }
    Ok(report)
}

/// 按成员存活口径过滤预览组：任一侧成员对新版会话库已确认失效（`Gone`）就剔除整组。
///
/// - `Gone`：删除 / 归档 / 归属变化（迁移到别的账号）；
/// - `Alive` / `Uncertain`：保留（`Uncertain` 是客户端正在写正文的瞬时态，fail-open）；
/// - `Absent`：新版库没有结论（旧格式会话 / 未迁移），保留交给旧目录树口径。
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

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = "uid-source";
    const DST: &str = "uid-target";

    fn item(group_id: &str, source_session: &str, target_session: &str) -> Value {
        json!({
            "groupId": group_id,
            "source": { "uid": SRC, "sessionId": source_session },
            "target": { "uid": DST, "sessionId": target_session },
        })
    }

    #[test]
    fn preview_filter_drops_groups_with_a_gone_member() {
        let report = json!({
            "groups": [
                item("g-live", "s-live", "t-live"),
                item("g-legacy-ghost", "s-ghost", "t-live"),
                item("g-migrated", "s-live", "t-other-owner"),
                item("g-old-machine", "s-legacy", "t-legacy"),
                item("g-writing", "s-writing", "t-live"),
                item("g-untouched", "s-missing", "t-missing"),
                json!({ "groupId": "g-no-summary" }),
            ],
        });
        let liveness = |session_id: &str, uid: &str| match (session_id, uid) {
            ("s-live", SRC) | ("t-live", DST) => DbMemberLiveness::Alive,
            ("s-ghost", SRC) => DbMemberLiveness::Gone,
            ("t-other-owner", DST) => DbMemberLiveness::Gone,
            ("s-legacy", SRC) | ("t-legacy", DST) => DbMemberLiveness::Absent,
            ("s-writing", SRC) => DbMemberLiveness::Uncertain,
            ("s-missing", SRC) | ("t-missing", DST) => DbMemberLiveness::Absent,
            other => panic!("用例未覆盖的存活输入：{other:?}"),
        };

        let kept = filter_live_preview_groups(&report, SRC, DST, &liveness);
        let ids: Vec<&str> = kept
            .iter()
            .map(|value| value["groupId"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            vec![
                "g-live",
                "g-old-machine",
                "g-writing",
                "g-untouched",
                "g-no-summary"
            ]
        );
    }

    #[test]
    fn preview_filter_without_groups_returns_empty() {
        let report = json!({ "supported": true, "groups": [] });
        let kept = filter_live_preview_groups(&report, SRC, DST, &|_s, _u| {
            panic!("空列表不应触发存活查询")
        });
        assert!(kept.is_empty());
        let no_groups = json!({ "supported": true });
        assert!(filter_live_preview_groups(&no_groups, SRC, DST, &|_s, _u| {
            panic!("缺 groups 字段不应触发存活查询")
        })
        .is_empty());
    }
}
