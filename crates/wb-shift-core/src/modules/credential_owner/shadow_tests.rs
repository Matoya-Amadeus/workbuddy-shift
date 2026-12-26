use super::super::shadow_eval::simulate_owner_v2_shadow;
use super::*;
use crate::modules::credential_owner::store::CREDENTIAL_OWNER_FILE_NAME;
use serde_json::json;

fn record(owner: &str) -> Value {
    json!({
        "owner": owner,
        "generation": 3,
        "fingerprint": "fp-secret-0123456789",
        "updatedAt": 1_798_000_000_000i64,
        "updatedBy": "test",
        "reason": "test",
        "rtJtiPrefix": "jti-secret-1234",
    })
}

fn owner_file(schema_version: u32, accounts: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schemaVersion": schema_version,
        "accounts": accounts,
    }))
    .expect("serialize fixture")
}

fn line_for<'a>(lines: &'a [Value], account_id: &str) -> &'a Value {
    lines
        .iter()
        .find(|line| line["accountId"] == json!(account_id))
        .unwrap_or_else(|| panic!("missing shadow line for {account_id}: {lines:?}"))
}

fn assert_no_secrets(lines: &[Value]) {
    let joined = serde_json::to_string(lines).expect("serialize lines");
    for secret in ["fp-secret", "jti-secret", "fingerprint", "rtJtiPrefix"] {
        assert!(
            !joined.contains(secret),
            "影子输出不得包含敏感字段/值 {secret}: {joined}"
        );
    }
    assert!(
        !joined.to_ascii_lowercase().contains("token"),
        "影子输出不得包含 token 字样: {joined}"
    );
}

fn assert_verdicts(line: &Value, path: &str, expected: (Option<&str>, Option<&str>)) {
    let node = &line["verdicts"][path];
    if let Some(v1) = expected.0 {
        assert_eq!(node["v1"], json!(v1), "v1 {path}: {line}");
    }
    if let Some(v2) = expected.1 {
        assert_eq!(node["v2"], json!(v2), "v2 {path}: {line}");
    }
}

#[test]
fn six_legacy_owner_states_map_slots_and_compare_v1_v2() {
    let bytes = owner_file(
        1,
        json!({
            "acc-shift": record("shift"),
            "acc-official": record("official_client"),
            "acc-handoff": record("handoff_pending"),
            "acc-unknown": record("unknown"),
            "acc-revoked": record("revoked"),
            "acc-response": record("response_unknown"),
        }),
    );
    let lines = simulate_owner_v2_shadow(Some(&bytes), 1_798_000_000_000);
    assert_eq!(lines.len(), 6);
    assert_no_secrets(&lines);

    let shift = line_for(&lines, "acc-shift");
    assert_eq!(shift["oldOwner"], json!("shift"));
    assert_eq!(shift["fileState"], json!("loaded"));
    assert_eq!(shift["legacyFromV1"], json!(true));
    assert_eq!(
        shift["slots"],
        json!({"shift": "shift", "workbuddy": "absent", "codebuddy_ide": "absent"})
    );
    assert_verdicts(
        shift,
        "refresh",
        (Some("allow:allowed"), Some("allow:allowed")),
    );
    assert_verdicts(
        shift,
        "switchWorkbuddy",
        (Some("allow:allowed"), Some("allow:plaintext_transfer")),
    );
    assert_verdicts(
        shift,
        "switchIde",
        (
            Some("allow:v1_ide_no_owner_gate"),
            Some("allow:plaintext_transfer"),
        ),
    );

    let official = line_for(&lines, "acc-official");
    assert_eq!(
        official["slots"],
        json!({"shift": "absent", "workbuddy": "official_client", "codebuddy_ide": "absent"})
    );
    assert_eq!(official["legacyFromV1"], json!(true));
    assert_verdicts(
        official,
        "refresh",
        (
            Some("block:official_client_owned"),
            Some("block:official_client_owned"),
        ),
    );
    assert_verdicts(
        official,
        "switchWorkbuddy",
        (
            Some("block:official_client_owned"),
            Some("block:official_client_owned"),
        ),
    );
    assert_verdicts(
        official,
        "switchIde",
        (
            Some("allow:v1_ide_no_owner_gate"),
            Some("allow:legacy_v1_path"),
        ),
    );

    let handoff = line_for(&lines, "acc-handoff");
    assert_eq!(
        handoff["slots"],
        json!({"shift": "absent", "workbuddy": "handoff_pending", "codebuddy_ide": "absent"})
    );
    assert_verdicts(
        handoff,
        "refresh",
        (Some("block:handoff_pending"), Some("block:handoff_pending")),
    );
    assert_verdicts(
        handoff,
        "switchIde",
        (
            Some("allow:v1_ide_no_owner_gate"),
            Some("allow:legacy_v1_path"),
        ),
    );

    let unknown = line_for(&lines, "acc-unknown");
    assert_eq!(
        unknown["slots"],
        json!({"shift": "unknown", "workbuddy": "absent", "codebuddy_ide": "absent"})
    );
    assert_verdicts(
        unknown,
        "refresh",
        (Some("block:owner_unknown"), Some("block:owner_unknown")),
    );
    assert_verdicts(
        unknown,
        "switchWorkbuddy",
        (Some("block:owner_unknown"), Some("block:owner_unknown")),
    );
    assert_verdicts(
        unknown,
        "switchIde",
        (
            Some("allow:v1_ide_no_owner_gate"),
            Some("allow:legacy_v1_path"),
        ),
    );

    let revoked = line_for(&lines, "acc-revoked");
    assert_eq!(
        revoked["slots"],
        json!({"shift": "revoked", "workbuddy": "absent", "codebuddy_ide": "absent"})
    );
    assert_verdicts(
        revoked,
        "refresh",
        (Some("block:revoked"), Some("block:revoked")),
    );
    assert_verdicts(
        revoked,
        "switchIde",
        (
            Some("allow:v1_ide_no_owner_gate"),
            Some("allow:legacy_v1_path"),
        ),
    );

    let response = line_for(&lines, "acc-response");
    assert_eq!(
        response["slots"],
        json!({"shift": "response_unknown", "workbuddy": "absent", "codebuddy_ide": "absent"})
    );
    assert_verdicts(
        response,
        "refresh",
        (
            Some("block:response_unknown"),
            Some("block:response_unknown"),
        ),
    );
    assert_verdicts(
        response,
        "switchIde",
        (
            Some("allow:v1_ide_no_owner_gate"),
            Some("allow:legacy_v1_path"),
        ),
    );
}

#[test]
fn mixed_bad_record_is_isolated_in_v2_but_poisons_v1_file() {
    let mut bad = record("shift");
    bad.as_object_mut().expect("object").remove("owner");
    let bytes = owner_file(
        1,
        json!({
            "acc-good": record("shift"),
            "acc-bad": bad,
        }),
    );
    let lines = simulate_owner_v2_shadow(Some(&bytes), 42);
    assert_eq!(lines.len(), 2);
    assert_no_secrets(&lines);

    let good = line_for(&lines, "acc-good");
    assert_eq!(good["fileState"], json!("mixed"));
    assert_verdicts(
        good,
        "refresh",
        (Some("block:owner_state_unavailable"), Some("allow:allowed")),
    );
    assert_verdicts(
        good,
        "switchWorkbuddy",
        (
            Some("block:owner_state_unavailable"),
            Some("allow:plaintext_transfer"),
        ),
    );
    assert_verdicts(
        good,
        "switchIde",
        (
            Some("allow:v1_ide_no_owner_gate"),
            Some("allow:plaintext_transfer"),
        ),
    );

    let bad = line_for(&lines, "acc-bad");
    assert_eq!(bad["oldOwner"], Value::Null);
    assert_eq!(bad["slots"], Value::Null);
    assert_eq!(bad["legacyFromV1"], json!(false));
    assert_verdicts(
        bad,
        "refresh",
        (
            Some("block:owner_state_unavailable"),
            Some("block:owner_state_invalid"),
        ),
    );
    assert_verdicts(
        bad,
        "switchWorkbuddy",
        (
            Some("block:owner_state_unavailable"),
            Some("block:owner_state_invalid"),
        ),
    );
    assert_verdicts(
        bad,
        "switchIde",
        (
            Some("allow:v1_ide_no_owner_gate"),
            Some("allow:legacy_v1_path"),
        ),
    );
}

#[test]
fn unknown_schema_version_is_loadable_for_v1_but_fails_closed_in_v2() {
    let bytes = owner_file(99, json!({ "acc-shift": record("shift") }));
    let lines = simulate_owner_v2_shadow(Some(&bytes), 7);
    assert_eq!(lines.len(), 1);
    let line = line_for(&lines, "acc-shift");
    assert_eq!(line["fileState"], json!("unavailable"));
    assert_eq!(line["oldOwner"], json!("shift"));
    assert_eq!(line["slots"], Value::Null);
    assert_eq!(line["legacyFromV1"], json!(false));
    assert_verdicts(
        line,
        "refresh",
        (Some("allow:allowed"), Some("block:owner_state_unavailable")),
    );
    assert_verdicts(
        line,
        "switchWorkbuddy",
        (Some("allow:allowed"), Some("block:owner_state_unavailable")),
    );
    assert_verdicts(
        line,
        "switchIde",
        (
            Some("allow:v1_ide_no_owner_gate"),
            Some("block:owner_state_unavailable"),
        ),
    );
}

#[test]
fn corrupted_and_missing_owner_file_fail_closed() {
    let corrupted = simulate_owner_v2_shadow(Some(b"{not valid json"), 8);
    assert_eq!(corrupted.len(), 1);
    let line = &corrupted[0];
    assert_eq!(line["accountId"], Value::Null);
    assert_eq!(line["fileState"], json!("unavailable"));
    assert_eq!(line["slots"], Value::Null);
    assert_verdicts(
        line,
        "refresh",
        (
            Some("block:owner_state_unavailable"),
            Some("block:owner_state_unavailable"),
        ),
    );
    assert_verdicts(
        line,
        "switchIde",
        (
            Some("allow:v1_ide_no_owner_gate"),
            Some("block:owner_state_unavailable"),
        ),
    );

    let missing = simulate_owner_v2_shadow(None, 9);
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0]["fileState"], json!("missing"));
    assert_verdicts(
        &missing[0],
        "refresh",
        (
            Some("block:migration_required"),
            Some("block:migration_required"),
        ),
    );
}

#[test]
fn write_shadow_report_keeps_owner_file_bytes_and_output_is_bounded_and_clean() {
    let root = std::env::temp_dir().join(format!(
        "wb-owner-v2-shadow-{}",
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir_all(&root).expect("mkdir");
    let owner_path = root.join(CREDENTIAL_OWNER_FILE_NAME);
    let bytes = owner_file(
        1,
        json!({
            "acc-shift": record("shift"),
            "acc-official": record("official_client"),
        }),
    );
    fs::write(&owner_path, &bytes).expect("write owner file");
    let before = fs::read(&owner_path).expect("read before");

    // 预先塞满上限行数，验证追加后仍保留在 MAX_LINES 内且只丢弃最旧行。
    let shadow_path = root
        .join(OWNER_V2_SHADOW_DIR)
        .join(OWNER_V2_SHADOW_FILE_NAME);
    fs::create_dir_all(shadow_path.parent().unwrap()).expect("mkdir diagnostics");
    let filler: Vec<String> = (0..OWNER_V2_SHADOW_MAX_LINES)
        .map(|index| format!("{{\"filler\":{index}}}"))
        .collect();
    fs::write(&shadow_path, format!("{}\n", filler.join("\n"))).expect("write filler");

    let path = write_owner_v2_shadow_report_at(&root, 123).expect("write shadow report");
    assert_eq!(path, shadow_path);
    let after = fs::read(&owner_path).expect("read after");
    assert_eq!(
        before, after,
        "生成影子报告前后 credential-owner.json 字节必须不变"
    );

    let text = fs::read_to_string(&shadow_path).expect("read shadow");
    let lines: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid jsonl"))
        .collect();
    assert_eq!(
        lines.len(),
        OWNER_V2_SHADOW_MAX_LINES,
        "影子输出必须受最大行数约束"
    );
    assert_eq!(lines[0]["filler"], json!(2), "最旧的两行应被丢弃");
    assert_no_secrets(&lines[lines.len() - 2..]);
    assert_eq!(lines[lines.len() - 2]["accountId"], json!("acc-official"));
    assert_eq!(lines[lines.len() - 1]["accountId"], json!("acc-shift"));

    let _ = fs::remove_dir_all(&root);
}
