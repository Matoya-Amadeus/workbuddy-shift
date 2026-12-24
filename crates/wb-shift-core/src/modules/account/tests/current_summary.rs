// 当前登录账号摘要（`/api/status` 的 `current`）：信封昵称回退账号库可读昵称。

/// 认证文件里的 nickname / email 可能是 WorkBuddy 5.6 的 `$wbEncrypted` 信封：
/// `display_value` 会折成 Null，页头随后退回展示裸 UID。必须按 uid 从账号库取回可读值。
#[test]
fn current_account_summary_falls_back_to_readable_nickname_from_accounts() {
    let auth = json!({
        "account": {
            "uid": "u-1",
            "nickname": { "$wbEncrypted": "cipher-nick" },
            "email": { "$wbEncrypted": "cipher-mail" },
        }
    });
    let accounts = vec![json!({
        "id": "acc-1",
        "uid": "u-1",
        "nickname": "测试昵称",
        "email": "one@example.com",
    })];

    let current = current_account_summary(&auth, &accounts);

    assert_eq!(current["uid"], "u-1");
    assert_eq!(current["nickname"], "测试昵称");
    assert_eq!(current["email"], "one@example.com");
}

/// 只按 uid 精确匹配：uid 对不上时不得借用别人的昵称，宁可保持 Null。
#[test]
fn current_account_summary_never_borrows_another_accounts_name() {
    let auth = json!({
        "account": { "uid": "u-2", "nickname": { "$wbEncrypted": "cipher-nick" } }
    });
    let accounts = vec![json!({ "id": "acc-1", "uid": "u-1", "nickname": "别人" })];

    let current = current_account_summary(&auth, &accounts);

    assert_eq!(current["uid"], "u-2");
    assert!(current["nickname"].is_null(), "uid 不匹配不得回退别人的昵称");
}

/// 认证文件本身是明文标量时原样保留，不被账号库覆盖。
#[test]
fn current_account_summary_keeps_plain_auth_scalars() {
    let auth = json!({
        "account": { "uid": "u-1", "nickname": "明文昵称", "email": "e@example.com" }
    });
    let accounts = vec![json!({ "id": "acc-1", "uid": "u-1", "nickname": "账号库昵称" })];

    let current = current_account_summary(&auth, &accounts);

    assert_eq!(current["nickname"], "明文昵称");
    assert_eq!(current["email"], "e@example.com");
}
