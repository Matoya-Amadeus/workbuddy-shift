fn at_local_date(days_ago: i64, hour: u32) -> i64 {
    let today = Local::now().date_naive() - ChronoDuration::days(days_ago);
    Local
        .with_ymd_and_hms(today.year(), today.month(), today.day(), hour, 0, 0)
        .single()
        .expect("valid local test date")
        .timestamp_millis()
}

/// 固定日期的本地时间戳：**日期相关的预期不能用「今天」**。
///
/// 「只有今天快照 → 本月未覆盖」这条预期依赖「今天晚于本月 1 日」：本地日期正好是
/// 某月 1 日时，本月起点就是今天，`coverage_windows` 会正确地判成「覆盖本月」，
/// 断言随之必红（2026-12-01 实测：全量测试因此单挂一条，与并发无关）。
/// 凡是断言依赖「今天在本月的相对位置」的用例，都用固定日期把前提钉死；
/// 兄弟用例 `coverage_windows_boundary` 同样是固定日期写法。
fn at_fixed_local_date(year: i32, month: u32, day: u32, hour: u32) -> i64 {
    Local
        .with_ymd_and_hms(year, month, day, hour, 0, 0)
        .single()
        .expect("valid local test date")
        .timestamp_millis()
}

fn snap(ts: i64, remaining: f64) -> Value {
    snapshot_value(
        ts,
        "account-1",
        "one@example.com",
        100.0,
        remaining,
        WbVariant::Cn,
        "resources",
    )
}

fn snap_variant(ts: i64, remaining: f64, variant: WbVariant) -> Value {
    snapshot_value(
        ts,
        "account-1",
        "one@example.com",
        100.0,
        remaining,
        variant,
        "resources",
    )
}

/// 旧快照没有 `variant` 字段：按国内版解释，且统计行显式带档位。
#[test]
fn legacy_snapshots_without_variant_are_read_as_cn() {
    let legacy = json!({
        "ts": at_local_date(0, 12),
        "accountId": "account-1",
        "accountName": "one@example.com",
        "total": 100.0,
        "remaining": 90.0,
    });
    assert!(legacy.get("variant").is_none());
    let parsed = snapshot_from_value(&legacy).expect("旧快照仍可解析");
    assert_eq!(parsed.variant, WbVariant::Cn);

    let now = at_local_date(0, 12);
    let stats = build_statistics(
        &[
            json!({
                "ts": now - 60_000,
                "accountId": "account-1",
                "accountName": "one@example.com",
                "total": 100.0,
                "remaining": 100.0,
            }),
            legacy,
        ],
        &[],
        &[],
        now,
    );
    assert_eq!(stats["summary"]["usageToday"], 10.0);
    assert_eq!(stats["accounts"][0]["variant"], "cn");
    assert_eq!(stats["events"][0]["variant"], "cn");
}

/// 新快照带档位：账号行与事件都能区分国内版/国际版。
#[test]
fn snapshots_and_events_carry_variant() {
    let now = at_local_date(0, 12);
    let stats = build_statistics(
        &[
            snap_variant(now - 60_000, 100.0, WbVariant::Ai),
            snap_variant(now, 80.0, WbVariant::Ai),
        ],
        &[],
        &[json!({"id": "account-1", "variant": "ai", "email": "one@example.com"})],
        now,
    );

    assert_eq!(stats["summary"]["usageToday"], 20.0);
    let account = stats["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["accountId"] == "account-1")
        .expect("account row");
    assert_eq!(account["variant"], "ai");
    assert_eq!(stats["events"][0]["kind"], "usage");
    assert_eq!(stats["events"][0]["variant"], "ai");
}

/// 账号库里的档位优先于旧快照的默认国内版解释。
#[test]
fn account_variant_wins_over_legacy_snapshot_default() {
    let now = at_local_date(0, 12);
    let stats = build_statistics(
        &[json!({
            "ts": now,
            "accountId": "ai-1",
            "accountName": "ai@example.com",
            "total": 10.0,
            "remaining": 10.0,
        })],
        &[json!({
            "ts": now,
            "accountId": "ai-1",
            "email": "ai@example.com",
            "result": "success",
        })],
        &[json!({"id": "ai-1", "variant": "ai"})],
        now,
    );
    let account = stats["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["accountId"] == "ai-1")
        .expect("account row");
    assert_eq!(account["variant"], "ai");
    assert_eq!(stats["events"][0]["variant"], "ai");
}

#[test]
fn first_observation_does_not_create_usage() {
    let now = at_local_date(0, 12);
    let stats = build_statistics(&[snap(now, 100.0)], &[], &[], now);

    assert_eq!(stats["summary"]["usageToday"], 0.0);
    assert_eq!(stats["daily"][0]["usage"], 0.0);
}

#[test]
fn positive_decreases_are_assigned_to_the_newer_local_day() {
    let now = at_local_date(0, 12);
    let yesterday = at_local_date(1, 12);
    let stats = build_statistics(&[snap(yesterday, 100.0), snap(now, 70.0)], &[], &[], now);

    assert_eq!(stats["summary"]["usageToday"], 30.0);
    assert_eq!(stats["summary"]["usage7Days"], 30.0);
    assert_eq!(
        stats["daily"].as_array().unwrap().last().unwrap()["usage"],
        30.0
    );
    assert_eq!(stats["events"][0]["kind"], "usage");
    assert_eq!(stats["events"][0]["amount"], 30.0);
}

#[test]
fn increases_reset_the_baseline_without_negative_usage() {
    let now = at_local_date(0, 12);
    let earlier = at_local_date(2, 12);
    let yesterday = at_local_date(1, 12);
    let stats = build_statistics(
        &[
            snap(earlier, 100.0),
            snap(yesterday, 125.0),
            snap(now, 115.0),
        ],
        &[],
        &[],
        now,
    );

    assert_eq!(stats["summary"]["usageToday"], 10.0);
    assert_eq!(stats["summary"]["usage7Days"], 10.0);
    assert_eq!(stats["events"].as_array().unwrap().len(), 1);
}

#[test]
fn retention_and_month_windows_use_local_calendar_dates() {
    let now = at_local_date(0, 12);
    let old = at_local_date(CREDIT_SNAPSHOT_RETENTION_DAYS + 1, 12);
    let stats = build_statistics(&[snap(old, 100.0), snap(now, 80.0)], &[], &[], now);

    assert_eq!(stats["summary"]["usage7Days"], 0.0);
    assert_eq!(stats["summary"]["usageThisMonth"], 0.0);
    assert_eq!(stats["coverageStartAt"], now);
}

#[test]
fn checkin_events_are_separate_from_credit_usage() {
    let now = at_local_date(0, 12);
    let logs = vec![json!({
        "ts": now,
        "accountId": "account-1",
        "email": "one@example.com",
        "result": "success",
    })];
    let stats = build_statistics(
        &[snap(now - 60_000, 100.0), snap(now, 90.0)],
        &logs,
        &[],
        now,
    );

    assert_eq!(stats["summary"]["usageToday"], 10.0);
    assert_eq!(stats["summary"]["todayCheckedInAccounts"], 1);
    assert_eq!(stats["events"].as_array().unwrap().len(), 2);
    let event_kinds: Vec<&str> = stats["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|event| event["kind"].as_str())
        .collect();
    assert!(event_kinds.contains(&"checkin"));
    assert!(event_kinds.contains(&"usage"));
}

#[test]
fn checkins_without_identity_are_kept_as_events_but_not_counted_as_accounts() {
    let now = at_local_date(0, 12);
    let logs = vec![json!({
        "ts": now,
        "result": "success",
    })];
    let stats = build_statistics(&[], &logs, &[], now);

    assert_eq!(stats["summary"]["todayCheckedInAccounts"], 0);
    assert_eq!(stats["events"][0]["kind"], "checkin");
}

#[test]
fn historical_only_accounts_do_not_look_current() {
    let now = at_local_date(0, 12);
    let stats = build_statistics(
        &[snap(now - 60_000, 100.0), snap(now, 80.0)],
        &[],
        &[json!({"id": "current-account"})],
        now,
    );

    assert_eq!(stats["summary"]["currentRemaining"], 0.0);
    let historical = stats["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|account| account["accountId"] == "account-1")
        .expect("historical account summary");
    assert_eq!(historical["isCurrent"], false);
    assert!(historical["currentRemaining"].is_null());
    assert_eq!(historical["lastSnapshotAt"], now);
}

#[test]
fn snapshot_normalization_filters_old_values_and_caps_records() {
    let now = at_local_date(0, 12);
    let old = snap(
        now - (CREDIT_SNAPSHOT_RETENTION_DAYS + 1) * 24 * 3600 * 1000,
        100.0,
    );
    let mut values = vec![old];
    values.extend((0..(CREDIT_SNAPSHOT_MAX_RECORDS + 1)).map(|index| {
        snap(
            now - (CREDIT_SNAPSHOT_MAX_RECORDS as i64 - index as i64) * 1_000,
            100.0,
        )
    }));

    let normalized = normalize_snapshots(&values, now);

    assert_eq!(normalized.len(), CREDIT_SNAPSHOT_MAX_RECORDS);
    assert!(normalized.iter().all(|value| {
        snapshot_from_value(value)
            .map(|snapshot| snapshot.ts >= now - CREDIT_SNAPSHOT_RETENTION_DAYS * 24 * 3600 * 1000)
            .unwrap_or(false)
    }));
}

#[test]
fn same_value_is_suppressed_only_inside_the_short_window() {
    let now = at_local_date(0, 12);
    let previous = snap(now - CREDIT_SNAPSHOT_DEDUPE_WINDOW_MS - 1, 100.0);
    assert!(!should_suppress_duplicate(
        std::slice::from_ref(&previous),
        "account-1",
        100.0,
        100.0,
        now,
        "resources",
    ));
    assert!(should_suppress_duplicate(
        &[snap(now - CREDIT_SNAPSHOT_DEDUPE_WINDOW_MS + 1, 100.0)],
        "account-1",
        100.0,
        100.0,
        now,
        "resources",
    ));
}

/// 只有今天快照时：本地窗口必须自报「未覆盖」，页面据此显示「—」，不得用今日值冒充。
#[test]
fn single_day_snapshot_reports_uncovered_windows() {
    // 固定到月中：用「今天」会在每月 1 日把「本月未覆盖」翻转成「已覆盖」。
    let now = at_fixed_local_date(2026, 3, 20, 12);
    let stats = build_statistics(&[snap(now, 90.0)], &[], &[], now);

    let coverage = &stats["coverage"];
    assert_eq!(coverage["days"], 1);
    assert_eq!(coverage["covers7Days"], false);
    assert_eq!(coverage["coversThisMonth"], false);
    // 数值口径不变：金额仍然是「观察到的事件之和」，只是被标为覆盖不足。
    assert_eq!(stats["summary"]["usage7Days"], 0.0);
    assert_eq!(stats["summary"]["usageThisMonth"], 0.0);
    assert_eq!(stats["coverageStartAt"], stats["coverage"]["startAt"]);
    assert_eq!(stats["coverageEndAt"], stats["coverage"]["endAt"]);
}

/// 跨 11 天快照：近 7 天窗口被完整覆盖，覆盖区间与天数一起下发。
#[test]
fn multi_day_snapshots_report_covered_week() {
    let now = at_local_date(0, 12);
    let stats = build_statistics(
        &[snap(at_local_date(10, 12), 100.0), snap(now, 70.0)],
        &[],
        &[],
        now,
    );

    assert_eq!(stats["coverage"]["days"], 11);
    assert_eq!(stats["coverage"]["covers7Days"], true);
    assert_eq!(stats["coverage"]["startAt"], at_local_date(10, 12));
    assert_eq!(stats["coverage"]["endAt"], now);
    assert_eq!(stats["summary"]["usage7Days"], 30.0);
}

/// 窗口覆盖的边界：起点就是窗口第一天算覆盖，晚一天就不算。
#[test]
fn coverage_windows_boundary() {
    let today = NaiveDate::from_ymd_opt(2026, 3, 20).expect("valid date");
    let week_start = NaiveDate::from_ymd_opt(2026, 3, 14).expect("valid date");
    let month_start = NaiveDate::from_ymd_opt(2026, 3, 1).expect("valid date");

    assert_eq!(coverage_windows(None, today), (0, false, false));
    assert_eq!(coverage_windows(Some(today), today), (1, false, false));
    assert!(coverage_windows(Some(week_start), today).1);
    assert!(!coverage_windows(Some(week_start + ChronoDuration::days(1)), today).1);
    assert!(coverage_windows(Some(month_start), today).2);
    assert!(!coverage_windows(Some(month_start + ChronoDuration::days(1)), today).2);
    assert_eq!(coverage_windows(Some(month_start), today).0, 20);
}

// ---------------------------------------------------------------------------
// 余额口径签名（basis）：跨口径只换基线、不计消耗
// ---------------------------------------------------------------------------

fn snap_basis(ts: i64, remaining: f64, basis: &str) -> Value {
    snapshot_value(
        ts,
        "account-1",
        "one@example.com",
        100.0,
        remaining,
        WbVariant::Cn,
        basis,
    )
}

/// 旧快照缺 `basis` 字段：按 `resources`（旧明细求和口径）解释（零迁移）。
#[test]
fn legacy_snapshots_without_basis_default_to_resources() {
    let legacy = json!({
        "ts": at_local_date(0, 12),
        "accountId": "account-1",
        "accountName": "one@example.com",
        "total": 100.0,
        "remaining": 90.0,
    });
    assert!(legacy.get("basis").is_none());
    assert_eq!(
        snapshot_from_value(&legacy).expect("旧快照仍可解析").basis,
        "resources"
    );
    // 两条旧口径快照照常计消耗
    let now = at_local_date(0, 12);
    let stats = build_statistics(
        &[
            json!({
                "ts": now - 60_000,
                "accountId": "account-1",
                "accountName": "one@example.com",
                "total": 100.0,
                "remaining": 100.0,
            }),
            legacy,
        ],
        &[],
        &[],
        now,
    );
    assert_eq!(stats["summary"]["usageToday"], 10.0);
}

/// 跨口径（旧 resources → 新 summary）只换基线：口径差（如少计 500 体验包）不得记成消耗；
/// 同口径内的下降照常计；currentRemaining 取最新快照（summary 口径）。
#[test]
fn basis_change_resets_baseline_without_fake_usage() {
    let now = at_local_date(0, 12);
    let legacy = json!({
        "ts": now - 120_000,
        "accountId": "account-1",
        "accountName": "one@example.com",
        "total": 21283.0,
        "remaining": 11215.61,
    });
    let summary_first = snap_basis(now - 60_000, 10817.76, "summary");
    let accounts = [json!({
        "id": "account-1", "variant": "cn", "email": "one@example.com"
    })];
    let stats = build_statistics(
        &[legacy.clone(), summary_first.clone()],
        &[],
        &accounts,
        now,
    );
    assert_eq!(
        stats["summary"]["usageToday"], 0.0,
        "跨口径的 500 差不计为消耗"
    );
    assert_eq!(stats["summary"]["usage7Days"], 0.0);
    assert_eq!(stats["summary"]["usageThisMonth"], 0.0);
    assert_eq!(stats["events"].as_array().expect("events").len(), 0);
    assert!(
        (stats["accounts"][0]["currentRemaining"]
            .as_f64()
            .expect("currentRemaining")
            - 10817.76)
            .abs()
            < 1e-6,
        "currentRemaining 取最新快照（summary 口径）: {}",
        stats["accounts"][0]
    );

    let next = snap_basis(now, 10800.0, "summary");
    let stats = build_statistics(&[legacy, summary_first, next], &[], &accounts, now);
    let today = stats["summary"]["usageToday"].as_f64().expect("usageToday");
    assert!((today - 17.76).abs() < 1e-6, "同口径下降按实际计：{today}");
    let events = stats["events"].as_array().expect("events");
    assert_eq!(events.len(), 1);
    let amount = events[0]["amount"].as_f64().expect("amount");
    assert!((amount - 17.76).abs() < 1e-6);
}

/// 口径来回切（summary → resources → summary）：两个边界对都不计消耗，只在同口径对里计。
#[test]
fn basis_flip_back_and_forth_never_counts_boundary_delta() {
    let now = at_local_date(0, 12);
    let a = snap_basis(now - 180_000, 10817.76, "summary");
    let b = snap_basis(now - 120_000, 11317.76, "resources");
    let c = snap_basis(now - 60_000, 10817.76, "summary");
    let d = snap_basis(now, 10800.0, "summary");
    let stats = build_statistics(&[a, b, c, d], &[], &[], now);
    let today = stats["summary"]["usageToday"].as_f64().expect("usageToday");
    assert!((today - 17.76).abs() < 1e-6, "只有同口径对计消耗：{today}");
    assert_eq!(stats["events"].as_array().expect("events").len(), 1);
}

/// 去重把 basis 纳入比较：同值但口径不同不能吞掉新基线快照。
#[test]
fn dedupe_does_not_suppress_same_value_across_basis_change() {
    let now = at_local_date(0, 12);
    let existing = vec![snap_basis(now - 60_000, 100.0, "summary")];
    assert!(
        should_suppress_duplicate(&existing, "account-1", 100.0, 100.0, now, "summary"),
        "同值同口径在窗口内抑制"
    );
    assert!(
        !should_suppress_duplicate(&existing, "account-1", 100.0, 100.0, now, "resources"),
        "同值不同口径不得抑制（必须写入新基线）"
    );
}
