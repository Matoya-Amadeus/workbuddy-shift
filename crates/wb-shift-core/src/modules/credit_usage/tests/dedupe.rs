// 快照去重与归一化的边界用例。
//
// 单独成文件（`project.rs` 已接近 500 行上限）：去重条件与归一化顺序正是并发写快照
// 产生重复记录的防线，用例与 `project.rs` 的统计投影分开维护。

/// 另一个写者先落盘、时间戳比本次 `at_ms` 略新（锁外取时或跨进程时钟差）：同值同口径
/// 仍须抑制，否则会在已有记录旁再插一条一模一样的快照。
#[test]
fn newer_timestamp_within_dedupe_window_is_still_suppressed_for_same_value() {
    let now = at_local_date(0, 12);

    let newer = vec![snap(now + 1_500, 100.0)];
    assert!(
        should_suppress_duplicate(&newer, "account-1", 100.0, 100.0, now, "resources"),
        "窗口内较新的同值记录必须抑制"
    );

    let far_future = vec![snap(now + CREDIT_SNAPSHOT_DEDUPE_WINDOW_MS + 1, 100.0)];
    assert!(
        !should_suppress_duplicate(&far_future, "account-1", 100.0, 100.0, now, "resources"),
        "超出窗口的较新记录不是重复"
    );

    let changed = vec![snap(now + 1_500, 90.0)];
    assert!(
        !should_suppress_duplicate(&changed, "account-1", 100.0, 100.0, now, "resources"),
        "值不同不是重复"
    );
}

/// 归一化不得把时间戳略新于 `at_ms` 的记录删掉：那等于本次写入顺带丢掉另一位写者的
/// 快照，下一次调用又会把它当成新观察重新写一遍。
#[test]
fn normalization_keeps_newer_than_now_records_inside_the_dedupe_window() {
    let now = at_local_date(0, 12);
    let kept = normalize_snapshots(&[snap(now + 1_500, 100.0)], now);
    assert_eq!(kept.len(), 1, "较新的并发/时钟差记录不得被本次写入删掉");
    assert_eq!(
        snapshot_from_value(&kept[0]).expect("snapshot").ts,
        now + 1_500
    );
}

/// 保留上限按时间截断：输入乱序时不能按文件顺序丢掉最新记录。
#[test]
fn normalization_sorts_kept_records_before_capping() {
    let now = at_local_date(0, 12);
    let mut values: Vec<Value> = (0..(CREDIT_SNAPSHOT_MAX_RECORDS + 1))
        .map(|index| {
            snap(
                now - (CREDIT_SNAPSHOT_MAX_RECORDS as i64 - index as i64) * 1_000,
                100.0,
            )
        })
        .collect();
    let last = values.len() - 1;
    values.swap(0, last);

    let kept = normalize_snapshots(&values, now);

    assert_eq!(kept.len(), CREDIT_SNAPSHOT_MAX_RECORDS);
    let timestamps: Vec<i64> = kept
        .iter()
        .filter_map(|value| snapshot_from_value(value).map(|snapshot| snapshot.ts))
        .collect();
    assert!(
        timestamps.windows(2).all(|pair| pair[0] <= pair[1]),
        "保留结果必须按时间升序"
    );
    assert_eq!(
        timestamps[0],
        now - (CREDIT_SNAPSHOT_MAX_RECORDS as i64 - 1) * 1_000,
        "超出上限时丢弃的是最旧一条"
    );
}
