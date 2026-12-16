// ISS-09（issue #109）：第三方 `expires_at` 归一为 `expiresAt`（毫秒）。
// 只影响展示 / 寿命判断，不改所有权或闸门。挂在 `export_import::tests` 下，
// 与其它导入用例共用 `parse_accounts_json` 入口（预览与合并共用同一份归一化）。

#[test]
fn expires_at_seconds_and_milliseconds_map_to_expires_at_ms() {
    let seconds = parse_accounts_json(r#"[{ "uid": "u-sec", "expires_at": 1798761600 }]"#).unwrap();
    assert_eq!(seconds[0]["expiresAt"], json!(1_798_761_600_000_i64));
    let millis =
        parse_accounts_json(r#"[{ "uid": "u-ms", "expires_at": 1798761600000 }]"#).unwrap();
    assert_eq!(millis[0]["expiresAt"], json!(1_798_761_600_000_i64));
}

#[test]
fn expires_at_numeric_string_uses_same_rule() {
    let seconds =
        parse_accounts_json(r#"[{ "uid": "u-ssec", "expires_at": "1798761600" }]"#).unwrap();
    assert_eq!(seconds[0]["expiresAt"], json!(1_798_761_600_000_i64));
    let millis =
        parse_accounts_json(r#"[{ "uid": "u-sms", "expires_at": "1798761600000" }]"#).unwrap();
    assert_eq!(millis[0]["expiresAt"], json!(1_798_761_600_000_i64));
}

#[test]
fn expires_at_rfc3339_and_datetime_strings_map_to_ms() {
    let rfc = parse_accounts_json(
        r#"[{ "uid": "u-rfc", "expires_at": "2026-10-20T20:55:00.000Z" }]"#,
    )
    .unwrap();
    assert_eq!(rfc[0]["expiresAt"], json!(1_792_529_700_000_i64));
    let naive =
        parse_accounts_json(r#"[{ "uid": "u-naive", "expires_at": "2026-10-20 20:55:00" }]"#)
            .unwrap();
    assert_eq!(naive[0]["expiresAt"], json!(1_792_529_700_000_i64));
}

#[test]
fn expires_at_invalid_or_non_scalar_is_ignored() {
    let parsed = parse_accounts_json(
        r#"[
            { "uid": "u-bad-str", "expires_at": "not-a-date" },
            { "uid": "u-empty", "expires_at": "" },
            { "uid": "u-null", "expires_at": null },
            { "uid": "u-object", "expires_at": { "value": 1798761600 } },
            { "uid": "u-bool", "expires_at": true }
        ]"#,
    )
    .unwrap();
    for item in &parsed {
        assert!(
            item.get("expiresAt").is_none(),
            "非法 expires_at 不得写入 expiresAt：{item}"
        );
    }
}

#[test]
fn valid_existing_expires_at_is_not_overwritten_but_invalid_is_filled() {
    let parsed = parse_accounts_json(
        r#"[
            { "uid": "u-keep", "expiresAt": 1893456000000, "expires_at": 1798761600 },
            { "uid": "u-null", "expiresAt": null, "expires_at": 1798761600 },
            { "uid": "u-text", "expiresAt": "unknown", "expires_at": 1798761600 }
        ]"#,
    )
    .unwrap();
    assert_eq!(parsed[0]["expiresAt"], json!(1_893_456_000_000_i64));
    assert_eq!(parsed[1]["expiresAt"], json!(1_798_761_600_000_i64));
    assert_eq!(parsed[2]["expiresAt"], json!(1_798_761_600_000_i64));
}