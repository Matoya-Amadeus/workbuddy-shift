// 切号弹窗「关联会话」预览的存活过滤：
// 旧目录树里残留的索引/目录会让已删除、已归档、归属变化或查无记录的幽灵组继续出现在
// 「关联会话 N」里。这里直接喂预览条目给过滤函数，验证 `Gone` 剔除、`Absent`/`Uncertain`
// 保留的口径，不读真实 `~/.codebuddy`。

use crate::modules::codebuddy_ide_session::DbMemberLiveness;
use crate::modules::codebuddy_ide_session_sync::preview::filter_live_preview_groups;
use serde_json::{json, Value};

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
        // 旧树幽灵：新版库已接管该账号却查无此行 / 已删除。
        ("s-ghost", SRC) => DbMemberLiveness::Gone,
        // 归属已换到别的账号：对组内原目标成员是失效成员。
        ("t-other-owner", DST) => DbMemberLiveness::Gone,
        // 旧 IDE 机器：新版库没有结论，保留交给旧目录树口径。
        ("s-legacy", SRC) | ("t-legacy", DST) => DbMemberLiveness::Absent,
        // 客户端正在写正文：瞬时态 fail-open 保留。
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
        ],
        "已确认失效（Gone）的成员所在组必须从关联会话预览中剔除"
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
