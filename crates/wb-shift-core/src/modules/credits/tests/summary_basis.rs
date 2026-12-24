    // -----------------------------------------------------------------------
    // 余额口径同源：summary 权威 + 明细动态过滤 + 有效 basis
    //
    // 背景：官方 `get-user-resource-summary` 是「积分余额」口径（IDE 同源），其计入的
    // 包码集合随套餐动态变化（付费号不计体验版 008 的 500）。旧实现把 detail 明细全量
    // 求和（含 008）→ Shift 余额比官方大 500（实测 2026-12-21）。

    /// 真实账号形态（付费号）：summary 计入 4 个码（不含 008），明细另含 008=500 →
    /// 过滤掉 008、余额/容量取 summary 合计、有效口径记 summary。
    #[test]
    fn summary_basis_filters_out_packs_not_counted_by_summary() {
        let now = 1_800_000_000_000_i64;
        let summary = json!({
            "code": 0,
            "data": {
                "TotalCredits": "10015.61000000",
                "Packages": [
                    {"PackageCode": "TCACA_code_007", "CycleTotalCapacity": "11730", "CycleRemainCapacity": "9000.00", "CycleUsedCapacity": "2730"},
                    {"PackageCode": "TCACA_code_028", "CycleTotalCapacity": "5000", "CycleRemainCapacity": "1015.61", "CycleUsedCapacity": "3984.39"},
                    {"PackageCode": "TCACA_code_026", "CycleTotalCapacity": "4000", "CycleRemainCapacity": "0", "CycleUsedCapacity": "4000"},
                    {"PackageCode": "TCACA_code_029", "CycleTotalCapacity": "53", "CycleRemainCapacity": "0", "CycleUsedCapacity": "53"}
                ]
            }
        });
        let paid = json!({"code": 0, "data": {"Accounts": []}});
        let free = json!({"code": 0, "data": {"Accounts": [
            {"PackageCode": "TCACA_code_007", "CycleCapacitySizePrecise": "11730", "CycleCapacityRemainPrecise": "9000.00", "CycleEndTime": "2026-12-31 23:59:59"},
            {"PackageCode": "TCACA_code_028", "CycleCapacitySizePrecise": "5000", "CycleCapacityRemainPrecise": "1015.61", "CycleEndTime": "2026-12-31 23:59:59"},
            {"PackageCode": "TCACA_code_008", "CycleCapacitySizePrecise": "500", "CycleCapacityRemainPrecise": "500", "CycleEndTime": "2026-12-31 23:59:59"}
        ]}});
        let normalized = normalized_new_resources(&summary, &paid, &free, now).expect("应成功");
        assert!(
            normalized
                .resources
                .iter()
                .all(|r| r["packageCode"] != json!("TCACA_code_008")),
            "008 不在 summary 计入集合 → 明细列表应过滤掉它: {:?}",
            normalized.resources
        );
        let listed_sum: f64 = normalized
            .resources
            .iter()
            .filter_map(|r| r["remaining"].as_f64())
            .sum();
        assert!(
            (listed_sum - 10015.61).abs() < 1e-4,
            "保留明细的剩余合计应与 summary 一致（不含 008 的 500）：{listed_sum}"
        );
        let balance = normalized.balance.as_ref().expect("summary 有效必须有 balance");
        assert!((balance.total_remaining - 10015.61).abs() < 1e-4);
        assert!(
            (balance.total_capacity - (11730.0 + 5000.0 + 4000.0 + 53.0)).abs() < 1e-4,
            "容量取 Σ summary CycleTotalCapacity"
        );
        assert_eq!(balance.basis, "summary", "数值与旧明细求和相差 500 → 口径变了");
    }

    /// 免费号形态：summary 计入 008，数值与旧明细求和一致 → 包全保留、
    /// 有效口径保持 `resources`（统计连续，不丢升级日的真实消耗）。
    #[test]
    fn summary_basis_keeps_counted_packs_and_preserves_continuity_when_equal() {
        let now = 1_800_000_000_000_i64;
        let summary = json!({
            "code": 0,
            "data": {"Packages": [
                {"PackageCode": "TCACA_code_007", "CycleTotalCapacity": "2701", "CycleRemainCapacity": "2271.90"},
                {"PackageCode": "TCACA_code_008", "CycleTotalCapacity": "500", "CycleRemainCapacity": "500"}
            ]}
        });
        let paid = json!({"code": 0, "data": {"Accounts": []}});
        let free = json!({"code": 0, "data": {"Accounts": [
            {"PackageCode": "TCACA_code_007", "CycleCapacitySizePrecise": "2701", "CycleCapacityRemainPrecise": "2271.90"},
            {"PackageCode": "TCACA_code_008", "CycleCapacitySizePrecise": "500", "CycleCapacityRemainPrecise": "500"}
        ]}});
        let normalized = normalized_new_resources(&summary, &paid, &free, now).expect("应成功");
        assert_eq!(normalized.resources.len(), 2, "summary 计入的包必须全部保留");
        let balance = normalized.balance.as_ref().expect("balance");
        assert!((balance.total_remaining - 2771.90).abs() < 1e-4);
        assert_eq!(
            balance.basis, "resources",
            "数值与旧明细求和一致 → 保持 resources 口径（统计连续）"
        );
    }

    /// summary 请求失败：回退旧口径（明细全量求和、不过滤），不因单接口失败把余额清零。
    #[test]
    fn summary_failure_falls_back_to_detail_sum_without_filtering() {
        let now = 1_800_000_000_000_i64;
        let summary = json!({"code": 500, "message": "summary failed"});
        let paid = json!({"code": 0, "data": {"Accounts": []}});
        let free = json!({"code": 0, "data": {"Accounts": [
            {"PackageCode": "TCACA_code_007", "CycleCapacitySizePrecise": "100", "CycleCapacityRemainPrecise": "75"},
            {"PackageCode": "TCACA_code_008", "CycleCapacitySizePrecise": "500", "CycleCapacityRemainPrecise": "500"}
        ]}});
        let normalized = normalized_new_resources(&summary, &paid, &free, now).expect("部分成功");
        assert!(normalized.balance.is_none());
        assert_eq!(normalized.resources.len(), 2, "summary 不可用 → 明细不过滤");
        let account = json!({"uid": "uid-fallback", "variant": "cn", "email": "a@b.c"});
        let result = credit_result_from_normalized(&account, normalized, now);
        assert_eq!(result["totalRemaining"], json!(575.0));
    }

    /// 空 `Packages` 陷阱：`has_resource_packages` 对空数组返回真，必须视为「未提供」，
    /// 否则明细会被全部过滤、余额被打成 0。
    #[test]
    fn empty_summary_packages_falls_back_without_zeroing_detail() {
        let now = 1_800_000_000_000_i64;
        let summary = json!({"code": 0, "data": {"Packages": []}});
        let paid = json!({"code": 0, "data": {"Accounts": []}});
        let free = json!({"code": 0, "data": {"Accounts": [
            {"PackageCode": "TCACA_code_007", "CycleCapacitySizePrecise": "100", "CycleCapacityRemainPrecise": "75"}
        ]}});
        let normalized = normalized_new_resources(&summary, &paid, &free, now).expect("部分成功");
        assert!(normalized.balance.is_none(), "空 Packages 视为 summary 未提供");
        assert_eq!(normalized.resources.len(), 1, "不得把明细过滤空");
        let account = json!({"uid": "uid-empty", "variant": "cn", "email": "a@b.c"});
        let result = credit_result_from_normalized(&account, normalized, now);
        assert_eq!(result["totalRemaining"], json!(75.0));
    }

    /// 有效口径的容差：与旧公式差 ≤0.005（一分钱内）视为同口径；超过即换口径。
    #[test]
    fn basis_tolerance_treats_cent_level_difference_as_same_basis() {
        let now = 1_800_000_000_000_i64;
        let summary = json!({"code": 0, "data": {"Packages": [
            {"PackageCode": "A", "CycleTotalCapacity": "1000", "CycleRemainCapacity": "600.00"}
        ]}});
        let paid = json!({"code": 0, "data": {"Accounts": []}});
        let detail = |remain: &str| {
            json!({"code": 0, "data": {"Accounts": [
                {"PackageCode": "A", "CycleCapacitySizePrecise": "1000", "CycleCapacityRemainPrecise": remain}
            ]}})
        };
        let tiny = normalized_new_resources(&summary, &paid, &detail("600.001"), now).expect("ok");
        assert_eq!(
            tiny.balance.as_ref().expect("balance").basis,
            "resources",
            "差 0.001 在容差内 → 同口径"
        );
        let real = normalized_new_resources(&summary, &paid, &detail("600.02"), now).expect("ok");
        assert_eq!(
            real.balance.as_ref().expect("balance").basis,
            "summary",
            "差 0.02 超出容差 → 换口径"
        );
    }

    /// 结果投影：余额/容量取 summary、API 输出键集不变（basis 只进快照），
    /// 沙箱快照落盘带 `basis=summary`。
    #[tokio::test]
    async fn credit_result_from_normalized_uses_summary_totals_and_records_basis() {
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let _sandbox = CreditsSandboxHome::new();
        let now = crate::modules::config::now_ms();
        let summary = json!({"code": 0, "data": {"Packages": [
            {"PackageCode": "TCACA_code_007", "CycleTotalCapacity": "1000", "CycleRemainCapacity": "600"}
        ]}});
        let paid = json!({"code": 0, "data": {"Accounts": []}});
        let free = json!({"code": 0, "data": {"Accounts": [
            {"PackageCode": "TCACA_code_007", "CycleCapacitySizePrecise": "1000", "CycleCapacityRemainPrecise": "600"},
            {"PackageCode": "TCACA_code_008", "CycleCapacitySizePrecise": "500", "CycleCapacityRemainPrecise": "500"}
        ]}});
        let normalized = normalized_new_resources(&summary, &paid, &free, now).expect("应成功");
        let account = json!({
            "id": "acc-basis", "uid": "uid-basis", "variant": "cn", "email": "basis@example.com"
        });
        let result = credit_result_from_normalized(&account, normalized, now);
        assert_eq!(result["ok"], json!(true));
        assert_eq!(result["totalRemaining"], json!(600.0));
        assert_eq!(result["totalCapacity"], json!(1000.0));
        assert!(
            result.get("basis").is_none() && result.get("balanceBasis").is_none(),
            "口径签名只进快照，不进 API 输出（DTO 形状不变）: {result}"
        );
        let snapshots = crate::modules::credit_usage::load_snapshots();
        let last = snapshots
            .iter()
            .filter(|s| s["accountId"] == json!("acc-basis"))
            .max_by_key(|s| s["ts"].as_i64().unwrap_or(0))
            .expect("快照应已落盘");
        assert_eq!(last["basis"], json!("summary"));
        assert_eq!(last["remaining"], json!(600.0));
    }

    /// legacy 路径（`credit_result` 原签名）口径不变：快照仍记 `resources`（历史连续）。
    #[tokio::test]
    async fn legacy_credit_result_still_records_resources_basis() {
        let _env = crate::modules::TEST_ENV_LOCK.lock().await;
        let _sandbox = CreditsSandboxHome::new();
        let now = crate::modules::config::now_ms();
        let resource = resource_summary(
            &json!({
                "PackageCode": "legacy",
                "CycleCapacitySizePrecise": "100",
                "CycleCapacityRemainPrecise": "70",
            }),
            now,
        );
        let account = json!({
            "id": "acc-legacy-basis", "uid": "uid-legacy-basis", "variant": "cn", "email": "legacy@example.com"
        });
        let result = credit_result(&account, vec![resource], now);
        assert_eq!(result["totalRemaining"], json!(70.0));
        let snapshots = crate::modules::credit_usage::load_snapshots();
        let last = snapshots
            .iter()
            .filter(|s| s["accountId"] == json!("acc-legacy-basis"))
            .max_by_key(|s| s["ts"].as_i64().unwrap_or(0))
            .expect("快照应已落盘");
        assert_eq!(last["basis"], json!("resources"));
    }
