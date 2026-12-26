// ---------------------------------------------------------------------------
// 同步报告的恢复口径细分（recoveryKind）在聚合层的透传
//
// 判定只在 `session::run::recovery_report_fields` 定义一次，聚合层只做**原样搬运**与
// 「blocking 优先」的单调合并。这里钉住两件事：
// 1. 内核给了细分，聚合结果必须带着它（否则前端只能退回 error，降语气失效）；
// 2. 内核没给（插件内核 / 旧版本）就**不补**——前端按 blocking 保守回退，不能凭空造一个
//    「会自动重试」的结论。
// ---------------------------------------------------------------------------

/// 一份「内核报告」的最小形状：聚合层只读这五个键。
fn kernel_report(needs_recovery: bool, kind: Option<&str>) -> Value {
    let mut report = json!({
        "synced": [],
        "skipped": [],
        "errors": [],
        "needsRecovery": needs_recovery,
        "temporaryFiles": [],
    });
    if let Some(kind) = kind {
        report["recoveryKind"] = json!(kind);
    }
    report
}

/// 单对同步报告：内核给什么细分，聚合结果就带什么（不重算、不改写）。
#[test]
fn pair_sync_report_carries_recovery_kind() {
    let retryable = pair_sync_report(
        SessionClient::Workbuddy,
        "g-1",
        "m-source",
        "m-target",
        &kernel_report(true, Some("retryable")),
    );
    assert_eq!(retryable["recoveryKind"], json!("retryable"), "{retryable}");
    // 既有字段照旧投影：细分只是多一个键，不动其它形状。
    assert_eq!(retryable["needsRecovery"], json!(true), "{retryable}");
    assert_eq!(retryable["groupId"], json!("g-1"), "{retryable}");
    assert_eq!(retryable["sourceMemberId"], json!("m-source"), "{retryable}");
    assert_eq!(retryable["targetMemberId"], json!("m-target"), "{retryable}");

    let blocking = pair_sync_report(
        SessionClient::Workbuddy,
        "g-1",
        "m-source",
        "m-target",
        &kernel_report(true, Some("blocking")),
    );
    assert_eq!(blocking["recoveryKind"], json!("blocking"), "{blocking}");
}

/// 内核没有该字段（插件内核 / 旧后端）时不得补：缺省由前端按 blocking 保守回退。
#[test]
fn pair_sync_report_omits_kind_when_kernel_has_none() {
    let report = pair_sync_report(
        SessionClient::VscodeExt,
        "g-2",
        "m-source",
        "m-target",
        &kernel_report(true, None),
    );

    assert_eq!(report["needsRecovery"], json!(true), "{report}");
    assert!(
        report.get("recoveryKind").is_none(),
        "内核没给细分时聚合层不得自己判一个：{report}"
    );
}

/// 聚合（逐目标合并）：`blocking` 一律优先，否则取 `retryable`，都没有则不出现该键。
#[test]
fn merge_sync_report_keeps_blocking_over_retryable() {
    // ① 先 retryable 后 blocking：必须升级成 blocking（人工现场不能被盖掉）。
    let mut combined = kernel_report(false, None);
    merge_sync_report(&mut combined, kernel_report(true, Some("retryable")));
    merge_sync_report(&mut combined, kernel_report(true, Some("blocking")));
    assert_eq!(combined["needsRecovery"], json!(true), "{combined}");
    assert_eq!(combined["recoveryKind"], json!("blocking"), "{combined}");

    // ② 顺序反过来：blocking 粘住，后面的 retryable 不得把它降级。
    let mut combined = kernel_report(false, None);
    merge_sync_report(&mut combined, kernel_report(true, Some("blocking")));
    merge_sync_report(&mut combined, kernel_report(true, Some("retryable")));
    assert_eq!(combined["recoveryKind"], json!("blocking"), "{combined}");

    // ③ 只有可重试项：保持 retryable（前端据此出 info）。
    let mut combined = kernel_report(false, None);
    merge_sync_report(&mut combined, kernel_report(false, None));
    merge_sync_report(&mut combined, kernel_report(true, Some("retryable")));
    assert_eq!(combined["needsRecovery"], json!(true), "{combined}");
    assert_eq!(combined["recoveryKind"], json!("retryable"), "{combined}");

    // ④ 子报告都没给（旧后端 / 插件内核）：结果里也不该冒出一个凭空的细分。
    let mut combined = kernel_report(false, None);
    merge_sync_report(&mut combined, kernel_report(true, None));
    assert_eq!(combined["needsRecovery"], json!(true), "{combined}");
    assert!(
        combined.get("recoveryKind").is_none(),
        "没有子报告给出细分时不得凭空补一个：{combined}"
    );
}

/// 大文件待确认桶（`needsConfirm`）必须原样透传：聚合层丢掉它，前端会把「待确认」
/// 误报成「当前没有需要同步的副本」（#111）。内核没给该键时补空数组。
#[test]
fn pair_sync_report_projects_needs_confirm() {
    let mut kernel = kernel_report(false, None);
    kernel["needsConfirm"] = json!([{
        "groupId": "g-1",
        "sizeBytes": 1_103_235_589_i64,
        "estTime": "约 11 秒",
        "estMemPeakBytes": 68_951_850_i64,
        "diskNeededBytes": 3_074_912_799_i64,
        "interruptRisk": "中断后不会留下半截目标：下次会重新检查",
        "warnings": [],
    }]);
    let report = pair_sync_report(
        SessionClient::Workbuddy,
        "g-1",
        "m-source",
        "m-target",
        &kernel,
    );
    assert_eq!(
        report["needsConfirm"].as_array().map(Vec::len),
        Some(1),
        "待确认项不得被单对报告投影丢掉：{report}"
    );
    assert_eq!(
        report["needsConfirm"][0]["sizeBytes"],
        json!(1_103_235_589_i64),
        "{report}"
    );

    // 内核没给（插件内核 / 旧后端）时补空数组，不凭空造待确认项。
    let empty = pair_sync_report(
        SessionClient::VscodeExt,
        "g-2",
        "m-source",
        "m-target",
        &kernel_report(false, None),
    );
    assert_eq!(empty["needsConfirm"], json!([]), "{empty}");
}

/// 聚合（逐目标合并）：多个目标的待确认项都要保留，缺键/空值槽位也能补成数组。
#[test]
fn merge_sync_report_keeps_needs_confirm_items() {
    let mut combined = kernel_report(false, None);
    combined.as_object_mut().unwrap().remove("needsConfirm");
    assert!(combined.get("needsConfirm").is_none());

    let mut first = kernel_report(false, None);
    first["needsConfirm"] = json!([{"groupId": "g-1", "targetMemberId": "m-1"}]);
    let mut second = kernel_report(false, None);
    second["needsConfirm"] = json!([{"groupId": "g-1", "targetMemberId": "m-2"}]);
    merge_sync_report(&mut combined, first);
    merge_sync_report(&mut combined, second);

    let items = combined["needsConfirm"].as_array().expect("needsConfirm 必须是数组");
    assert_eq!(items.len(), 2, "两个目标的待确认项都应保留：{combined}");
    assert_eq!(items[0]["targetMemberId"], json!("m-1"), "{combined}");
    assert_eq!(items[1]["targetMemberId"], json!("m-2"), "{combined}");
}
