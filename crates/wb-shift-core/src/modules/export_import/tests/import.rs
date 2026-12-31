    fn record(
        id: &str,
        uid: Option<&str>,
        nickname: &str,
        email: Option<&str>,
        token: bool,
    ) -> Value {
        json!({
            "id": id,
            "uid": uid,
            "nickname": nickname,
            "email": email,
            "access_token": if token { format!("token-{id}") } else { String::new() },
            "createdAt": 1,
        })
    }

    #[test]
    fn parse_rejects_empty_invalid_and_non_array() {
        assert!(parse_accounts_json("").is_err());
        assert!(parse_accounts_json("not json").is_err());
        assert!(parse_accounts_json(r#"{ "a": 1 }"#).is_err());
    }

    #[test]
    fn parse_rejects_non_object_element() {
        let err = parse_accounts_json(r#"[{ "uid": "u1" }, 42]"#).unwrap_err();
        assert!(err.contains("第 2 项"), "错误应带位置：{err}");
    }

    #[test]
    fn parse_accepts_object_array() {
        let parsed = parse_accounts_json(r#"[{ "uid": "u1" }, {}]"#).unwrap();
        assert_eq!(parsed.len(), 2);
    }

    #[test]
    fn merge_overwrites_same_uid_preserving_imported_record() {
        let mut accounts = vec![record("local", Some("u1"), "旧名称", None, true)];
        let text = r#"[{ "id": "imported", "uid": "u1", "nickname": "新名称", "access_token": "tok-new" }]"#;
        let result = merge_import_records(&mut accounts, text, &[0]).unwrap();
        assert_eq!(result.imported, 1);
        assert_eq!(result.overwritten, 1);
        assert_eq!(result.skipped, 0);
        assert_eq!(accounts.len(), 1, "同 uid 应覆盖而不是新增");
        assert_eq!(accounts[0]["id"], "imported", "覆盖保留导入记录原样");
        assert_eq!(accounts[0]["nickname"], "新名称");
        assert_eq!(accounts[0]["access_token"], "tok-new");
    }

    #[test]
    fn merge_preserves_local_id_when_imported_record_has_none() {
        let mut accounts = vec![record("local-id", Some("u1"), "旧名称", None, true)];
        let text = r#"[{ "uid": "u1", "nickname": "新名称", "access_token": "tok" }]"#;
        let result = merge_import_records(&mut accounts, text, &[0]).unwrap();
        assert_eq!(result.imported, 1);
        assert_eq!(result.overwritten, 1);
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0]["id"], "local-id", "导入记录缺 id 时保留本地 id");
        assert_eq!(accounts[0]["nickname"], "新名称");
        assert_eq!(accounts[0]["access_token"], "tok");
    }

    /// R5-04：导入**旧备份**（不含 `mark`）不得冲掉本地标记。
    ///
    /// 覆盖分支会用导入记录整条替换本地记录，所以 `mark` 必须加进保留列表，
    /// 与 `note` / `displayField` 同一处理。
    #[test]
    fn merge_keeps_local_mark_when_backup_has_none() {
        let mut local = record("local", Some("u1"), "旧名称", None, true);
        local["note"] = json!("设计组-主号");
        local["mark"] = json!({
            "text": "即将限额",
            "color": "warning",
            "createdAt": 1_763_654_321_000_i64,
            "expiresAt": null,
        });
        let mut accounts = vec![local];

        let text = r#"[{ "id": "local", "uid": "u1", "nickname": "新名称", "access_token": "tok-new" }]"#;
        let result = merge_import_records(&mut accounts, text, &[0]).unwrap();

        assert_eq!(result.overwritten, 1);
        assert_eq!(accounts[0]["mark"]["text"], "即将限额", "旧备份缺 mark 时保留本地标记");
        assert_eq!(accounts[0]["mark"]["color"], "warning");
        assert_eq!(accounts[0]["note"], "设计组-主号", "note 同样保留");
        assert_eq!(accounts[0]["nickname"], "新名称", "官方字段仍以导入记录为准");
    }

    /// R5-04：备份自带 `mark` 时以备份为准（导入即恢复用户当时的展示配置）。
    #[test]
    fn merge_restores_mark_from_backup() {
        let mut local = record("local", Some("u1"), "旧名称", None, true);
        local["mark"] = json!({"text": "暂不使用", "color": "neutral", "createdAt": 1, "expiresAt": null});
        let mut accounts = vec![local];

        let text = r#"[{ "id": "local", "uid": "u1", "nickname": "新名称", "access_token": "tok-new",
            "mark": { "text": "积分将过期", "color": "danger", "createdAt": 2, "expiresAt": 1800000000000 } }]"#;
        merge_import_records(&mut accounts, text, &[0]).unwrap();

        assert_eq!(accounts[0]["mark"]["text"], "积分将过期");
        assert_eq!(accounts[0]["mark"]["color"], "danger");
        assert_eq!(accounts[0]["mark"]["expiresAt"], json!(1_800_000_000_000_i64));
    }

    /// issue #184「最近切换」：导入**旧备份**（不含 `lastUsedAt` / `lastUsedClient`）不得抹掉
    /// 本机记录。
    ///
    /// 覆盖分支用导入记录整条替换本地记录，所以这两个键必须在 `LOCAL_ACCOUNT_FIELDS` 里；
    /// 二者要**成对**保留——前端按「时间戳缺失 = 从未记录」判断，只留下来源端文案会让卡片
    /// 显示不出徽标，用户以为这次切换没生效。
    #[test]
    fn merge_keeps_local_last_used_pair_from_old_backup() {
        let mut local = record("local", Some("u1"), "旧名称", None, true);
        local["lastUsedAt"] = json!(1_763_654_321_000_i64);
        local["lastUsedClient"] = json!("vscode");
        let mut accounts = vec![local];

        let text =
            r#"[{ "id": "local", "uid": "u1", "nickname": "新名称", "access_token": "tok-new" }]"#;
        let result = merge_import_records(&mut accounts, text, &[0]).unwrap();

        assert_eq!(result.overwritten, 1);
        assert_eq!(
            accounts[0]["lastUsedAt"],
            json!(1_763_654_321_000_i64),
            "旧备份缺 lastUsedAt 时保留本机时间戳"
        );
        assert_eq!(
            accounts[0]["lastUsedClient"], "vscode",
            "旧备份缺 lastUsedClient 时保留本机来源端"
        );
        assert_eq!(accounts[0]["nickname"], "新名称", "官方字段仍以备份为准");
    }

    /// 备份自带「最近切换」记录时以备份为准（导入即恢复用户当时的记录，与 `mark` 同口径）。
    #[test]
    fn merge_restores_last_used_from_backup() {
        let mut local = record("local", Some("u1"), "旧名称", None, true);
        local["lastUsedAt"] = json!(1_763_654_321_000_i64);
        local["lastUsedClient"] = json!("vscode");
        let mut accounts = vec![local];

        let text = r#"[{ "id": "local", "uid": "u1", "nickname": "新名称", "access_token": "tok-new",
            "lastUsedAt": 1763700000000, "lastUsedClient": "jetbrains" }]"#;
        merge_import_records(&mut accounts, text, &[0]).unwrap();

        assert_eq!(accounts[0]["lastUsedAt"], json!(1_763_700_000_000_i64));
        assert_eq!(accounts[0]["lastUsedClient"], "jetbrains");
    }

    // -----------------------------------------------------------------------
    // 本地字段白名单不变量（`account::LOCAL_ACCOUNT_FIELDS`）
    //
    // 导入路径是第三处会覆盖整条记录的写回，必须与「刷新 Token」「扫码重登」保持同一份白名单。
    // 这里按白名单逐个字段跑：新增字段却没给样例值时会直接失败并报出字段名。
    // -----------------------------------------------------------------------

    fn local_field_sample(key: &str) -> Value {
        match key {
            "note" => json!("工作号"),
            "displayField" => json!("phone"),
            "mark" => json!({
                "text": "即将限额",
                "color": "warning",
                "createdAt": 1_763_654_321_000_i64,
                "expiresAt": null,
            }),
            // issue #184「最近切换」：官方资料与旧备份里都没有这两个键，必须整对保留，
            // 否则每导入一次旧备份，卡片上的「最近切换」徽标就会集体消失。
            "lastUsedAt" => json!(1_763_654_321_000_i64),
            "lastUsedClient" => json!("codebuddy-ide"),
            // R6-01：导入路径**不**继承本机来源（备份没有等价信息），见
            // `merge_marks_missing_credential_source_as_import`；这里保留样例值只为
            // 让「白名单新增字段必须补样例」这条不变量继续成立。
            "credentialSource" => json!("local"),
            // Q24：吊销状态在导入路径上是**故意**不继承的（导入 = 换了一份凭据），
            // 见 `merge_drops_relogin_state_for_new_backup`。样例值同样要给，否则
            // 「白名单新增字段必须补样例」这条不变量会漏掉这六个键。
            "needs_relogin" => json!(true),
            "needs_relogin_reason" => json!("续期被拒（code=12153）：invalid_grant"),
            "needs_relogin_since" => json!(1_763_654_321_000_i64),
            "needs_relogin_fail_count" => json!(7),
            "needs_relogin_last_result" => json!("revoked"),
            "needs_relogin_checked_at" => json!(1_763_700_000_000_i64),
            "needs_relogin_kind" => json!("session_revoked"),
            other => panic!(
                "LOCAL_ACCOUNT_FIELDS 新增了 `{other}`，请在导入侧不变量测试里补样例值，\
                 并确认旧备份导入不会覆盖它"
            ),
        }
    }

    #[test]
    fn merge_keeps_every_local_account_field_from_old_backup() {
        for key in account::LOCAL_ACCOUNT_FIELDS {
            // `credentialSource` 是**有意**的例外：备份里没有等价信息（另一台机器的来源
            // 不可知），按 R6-01 的口径统一补 `import`，不做本机值继承。
            // 该字段的导入语义由下面两条专门用例钉住。
            if key == account::CREDENTIAL_SOURCE_FIELD {
                continue;
            }
            // Q24：`needs_relogin*` 是**第二个**有意的例外，理由与上一条相反——备份代表
            // 「换了一份凭据」，旧凭据的吊销结论必须作废，否则导入一份好凭据后卡片仍显示
            // 「需重新登录（已确认吊销）」。语义由 `merge_drops_relogin_state_for_new_backup`
            // 钉住。
            if account::RELOGIN_STATE_FIELDS.contains(&key) {
                continue;
            }
            let mut local = record("local", Some("u1"), "旧名称", None, true);
            local[key] = local_field_sample(key);
            let mut accounts = vec![local];

            // 旧备份只有官方字段 + token。
            let text =
                r#"[{ "id": "local", "uid": "u1", "nickname": "新名称", "access_token": "tok-new" }]"#;
            merge_import_records(&mut accounts, text, &[0]).unwrap();

            assert_eq!(
                accounts[0][key],
                local_field_sample(key),
                "导入旧备份不得覆盖本地字段 `{key}`"
            );
            assert_eq!(accounts[0]["nickname"], "新名称", "官方字段仍以备份为准");
        }
    }

    /// Q24：导入备份把上一代的吊销状态整条作废。
    ///
    /// 导入的语义是「这台机器上换了一份凭据」：备份里的 token 已经替换了本地 token，
    /// 上一代凭据被服务端吊销的结论不该跟着新凭据走。反过来（继承标记）会让用户陷入死局：
    /// 明明刚导入了一份能用的凭据，卡片一直显示「需重新登录（已确认吊销）」，而
    /// `has_confirmed_revocation` 为真会让自动续期永久停摆 —— 只能靠再重新扫码才能解开。
    ///
    /// 六个键一起断言：漏清 `needs_relogin_fail_count` 会让下一轮复核的退避阶梯从 7 起步；
    /// 漏清 `needs_relogin_checked_at` 则带着上一次的冷却起点。
    #[test]
    fn merge_drops_relogin_state_for_new_backup() {
        let mut local = record("local", Some("u1"), "旧名称", None, true);
        for key in account::RELOGIN_STATE_FIELDS {
            local[key] = local_field_sample(key);
        }
        let mut accounts = vec![local];

        let text = r#"[{ "id": "local", "uid": "u1", "nickname": "新名称", "access_token": "tok-new" }]"#;
        merge_import_records(&mut accounts, text, &[0]).unwrap();

        for key in account::RELOGIN_STATE_FIELDS {
            assert!(
                accounts[0].get(key).is_none_or(Value::is_null),
                "导入新凭据后 `{key}` 必须消失（既不能继承、也不能留 null 哨兵）：{}",
                accounts[0]
            );
        }
        assert_eq!(
            accounts[0]["access_token"], "tok-new",
            "凭据本身以备份为准"
        );
        // 本地展示字段仍然按导入口径保留（对照项，证明不是「整条记录被重建」）。
        accounts[0]["note"] = json!("工作号");
        let mut again = accounts;
        let text = r#"[{ "id": "local", "uid": "u1", "access_token": "tok-2" }]"#;
        merge_import_records(&mut again, text, &[0]).unwrap();
        assert_eq!(again[0]["note"], json!("工作号"), "备注不属于吊销状态");
    }

    /// R6-01：备份没有 `credentialSource`（旧备份 / 第三方号池）时，导入落 `import`。
    ///
    /// 保守档的理由写在 `account::CredentialSource`：判成 `oauth` 会让本工具用导入的旧
    /// refresh token 去刷，把另一台机器上的客户端顶掉；判成 `import` 最坏只是「明文过期后
    /// 不再自动刷新、提示重扫」，可恢复。
    #[test]
    fn merge_marks_missing_credential_source_as_import() {
        // 追加分支（跨机导入的新账号）。
        let mut accounts: Vec<Value> = vec![];
        let text = r#"[{ "id": "n1", "uid": "u9", "access_token": "tok" }]"#;
        merge_import_records(&mut accounts, text, &[0]).unwrap();
        assert_eq!(accounts[0]["credentialSource"], "import");

        // 覆盖分支（同 uid 覆盖本地记录）：同样落 `import`，不继承本机来源。
        let mut accounts = vec![record("local", Some("u1"), "旧名称", None, true)];
        accounts[0]["credentialSource"] = json!("oauth");
        let text = r#"[{ "id": "local", "uid": "u1", "access_token": "tok-new" }]"#;
        merge_import_records(&mut accounts, text, &[0]).unwrap();
        assert_eq!(
            accounts[0]["credentialSource"], "import",
            "备份没带来源时一律按 import（不猜）"
        );
    }

    /// R6-01：备份自带 `credentialSource` 时原样保留（导出/导入往返不改口径）。
    #[test]
    fn merge_keeps_credential_source_from_backup() {
        let mut accounts = vec![record("local", Some("u1"), "旧名称", None, true)];
        accounts[0]["credentialSource"] = json!("local");
        let text = r#"[{ "id": "local", "uid": "u1", "access_token": "tok-new",
            "credentialSource": "oauth" }]"#;
        merge_import_records(&mut accounts, text, &[0]).unwrap();
        assert_eq!(accounts[0]["credentialSource"], "oauth");
    }

    #[test]
    fn merge_appends_when_uid_missing_or_unmatched() {
        let mut accounts = vec![record("local", Some("u1"), "甲", None, true)];
        let text = r#"[
            { "id": "n1", "nickname": "无uid", "access_token": "t1" },
            { "id": "n2", "uid": "u-other", "nickname": "uid不匹配", "access_token": "t2" }
        ]"#;
        let result = merge_import_records(&mut accounts, text, &[0, 1]).unwrap();
        assert_eq!(result.imported, 2);
        assert_eq!(result.overwritten, 0);
        assert_eq!(accounts.len(), 3);
    }

    #[test]
    fn merge_skips_missing_token() {
        let mut accounts: Vec<Value> = vec![];
        let text = r#"[{ "id": "no-token", "uid": "u9", "nickname": "缺token" }]"#;
        let result = merge_import_records(&mut accounts, text, &[0]).unwrap();
        assert_eq!(result.imported, 0);
        assert_eq!(result.skipped, 1);
        assert!(accounts.is_empty(), "缺 token 的记录不得进入账号库");
    }

    /// 回归 issue #100：加密信封凭据按采集口径放行，且导入后原样保留（不落空串）。
    #[test]
    fn merge_imports_envelope_token_as_is() {
        let mut accounts: Vec<Value> = vec![];
        let text = r#"[{
            "id": "env-1",
            "uid": "u-env",
            "nickname": {"$wbEncrypted": 1, "envelope": "nick"},
            "access_token": {"$wbEncrypted": 1, "envelope": "a"},
            "refresh_token": {"$wbEncrypted": 1, "envelope": "r"}
        }]"#;
        let result = merge_import_records(&mut accounts, text, &[0]).unwrap();

        assert_eq!(result.imported, 1, "信封凭据应计入 imported");
        assert_eq!(result.skipped, 0);
        assert_eq!(accounts.len(), 1);
        assert_eq!(
            accounts[0]["access_token"],
            json!({"$wbEncrypted": 1, "envelope": "a"}),
            "信封凭据必须原样保留"
        );
        assert_eq!(accounts[0]["refresh_token"]["envelope"], "r");
    }

    /// 空串与普通对象（非信封）仍按无凭据处理：预览「缺少 token」、导入计 skipped。
    #[test]
    fn merge_still_skips_blank_and_plain_object_token() {
        let mut accounts: Vec<Value> = vec![];
        let text = r#"[
            { "id": "blank", "uid": "u-blank", "access_token": "   " },
            { "id": "object", "uid": "u-object", "access_token": { "token": "t" } }
        ]"#;
        let result = merge_import_records(&mut accounts, text, &[0, 1]).unwrap();

        assert_eq!(result.imported, 0);
        assert_eq!(result.skipped, 2);
        assert!(accounts.is_empty(), "空串 / 普通对象不得进入账号库");
    }

    #[test]
    fn merge_counts_out_of_range_index_as_skipped() {
        let mut accounts: Vec<Value> = vec![];
        let result =
            merge_import_records(&mut accounts, r#"[{ "access_token": "t" }]"#, &[5]).unwrap();
        assert_eq!(result.imported, 0);
        assert_eq!(result.skipped, 1);
    }

    #[test]
    fn merge_deduplicates_within_file() {
        let mut accounts: Vec<Value> = vec![];
        let text = r#"[
            { "id": "f1", "uid": "u9", "access_token": "t1" },
            { "id": "f2", "uid": "u9", "access_token": "t2" }
        ]"#;
        let result = merge_import_records(&mut accounts, text, &[0, 1]).unwrap();
        assert_eq!(result.imported, 2);
        assert_eq!(result.overwritten, 1);
        assert_eq!(accounts.len(), 1, "文件内重复 uid 也不得产生重复账号");
        assert_eq!(accounts[0]["id"], "f2");
    }

    /// 回归 issue #111：导入记录缺 id 时必须补一个，否则刷新回写会反复追加副本。
    #[test]
    fn merge_generates_id_for_imported_record_without_id() {
        let mut accounts: Vec<Value> = vec![];
        let text = r#"[{ "uid": "u-new", "nickname": "无id", "access_token": "t1" }]"#;
        let result = merge_import_records(&mut accounts, text, &[0]).unwrap();

        assert_eq!(result.imported, 1);
        assert_eq!(accounts.len(), 1);
        assert!(
            accounts[0]["id"]
                .as_str()
                .is_some_and(|id| !id.trim().is_empty()),
            "追加入库的记录必须带 id"
        );
    }

    /// 本地同 uid 记录也是无 id 的历史脏数据时，覆盖后同样要补 id。
    #[test]
    fn merge_generates_id_when_neither_imported_nor_local_record_has_one() {
        let mut accounts = vec![json!({
            "uid": "u1",
            "nickname": "旧名称",
            "access_token": "t-old",
        })];
        let text = r#"[{ "uid": "u1", "nickname": "新名称", "access_token": "t-new" }]"#;
        let result = merge_import_records(&mut accounts, text, &[0]).unwrap();

        assert_eq!(result.overwritten, 1);
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0]["nickname"], "新名称");
        assert!(
            accounts[0]["id"]
                .as_str()
                .is_some_and(|id| !id.trim().is_empty()),
            "本地也无 id 时覆盖后必须补 id"
        );
    }

    #[test]
    fn merge_repairs_empty_local_id_when_imported_record_has_no_id() {
        let mut accounts = vec![json!({
            "id": "  ",
            "uid": "u1",
            "access_token": "t-old",
        })];
        let text = r#"[{ "uid": "u1", "access_token": "t-new" }]"#;

        let result = merge_import_records(&mut accounts, text, &[0]).unwrap();

        assert_eq!(result.overwritten, 1);
        assert_eq!(accounts.len(), 1);
        assert!(account::get_str(&accounts[0], "id").is_some());
        assert_eq!(accounts[0]["access_token"], "t-new");
    }

    #[test]
    fn export_requires_selection() {
        let accounts = vec![record("a1", Some("u1"), "甲", None, true)];
        assert!(select_export_records(&accounts, &[]).is_err());
        assert!(select_export_records(&accounts, &["missing".to_string()]).is_err());
    }

    #[test]
    fn export_returns_full_records_with_tokens() {
        let accounts = vec![
            record("a1", Some("u1"), "甲", Some("a@b.c"), true),
            record("a2", Some("u2"), "乙", None, true),
        ];
        let exported =
            select_export_records(&accounts, &["a1".to_string(), "missing".to_string()]).unwrap();
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0]["id"], "a1");
        assert_eq!(exported[0]["access_token"], "token-a1");
    }

    #[test]
    fn exported_records_roundtrip_import() {
        let accounts = vec![json!({
            "id": "a1",
            "uid": "u1",
            "nickname": "甲",
            "email": "a@b.c",
            "access_token": "tok-1",
            "refresh_token": "ref-1",
            "auth_raw": { "k": "v" },
            "createdAt": 1,
        })];
        let exported = select_export_records(&accounts, &["a1".to_string()]).unwrap();
        let text = serde_json::to_string(&exported).unwrap();
        let mut target: Vec<Value> = vec![];
        let result = merge_import_records(&mut target, &text, &[0]).unwrap();
        assert_eq!(result.imported, 1);
        assert_eq!(target.len(), 1);
        assert_eq!(
            target[0]["access_token"], "tok-1",
            "round-trip 保留 access_token"
        );
        assert_eq!(target[0]["refresh_token"], "ref-1");
        assert_eq!(target[0]["auth_raw"]["k"], "v");
    }

    #[test]
    fn preview_exposes_only_desensitized_fields() {
        let text = r#"[{
            "id": "a1",
            "uid": "u1",
            "nickname": "小明",
            "email": "x@y.z",
            "access_token": "SECRET"
        }]"#;
        let preview = preview_accounts(text).unwrap();
        assert_eq!(preview["total"], 1);
        assert_eq!(preview["accounts"][0]["index"], 0);
        assert_eq!(preview["accounts"][0]["uid"], "u1");
        assert_eq!(preview["accounts"][0]["nickname"], "小明");
        assert_eq!(preview["accounts"][0]["email"], "x@y.z");
        assert_eq!(preview["accounts"][0]["hasToken"], true);
        assert!(
            preview["accounts"][0].get("access_token").is_none(),
            "预览不得泄露 token"
        );
    }

    /// 回归 issue #100：预览的对象字段必须折叠为 null（防 React error #31 白屏），
    /// 信封凭据标记 encrypted，明文凭据不标记。
    #[test]
    fn preview_folds_object_fields_and_marks_envelope_token() {
        let text = r#"[
            {
                "id": "env-1",
                "uid": "u-env",
                "nickname": {"$wbEncrypted": 1, "envelope": "nick"},
                "email": {"$wbEncrypted": 1, "envelope": "mail"},
                "access_token": {"$wbEncrypted": 1, "envelope": "a"}
            },
            {
                "id": "plain-1",
                "uid": "u-plain",
                "nickname": "明文昵称",
                "email": "x@y.z",
                "access_token": "SECRET"
            }
        ]"#;
        let preview = preview_accounts(text).unwrap();

        assert_eq!(preview["total"], 2);
        let env = &preview["accounts"][0];
        assert_eq!(env["uid"], "u-env");
        assert!(
            env["nickname"].is_null(),
            "信封 nickname 必须折叠为 null，不得透传对象"
        );
        assert!(
            env["email"].is_null(),
            "信封 email 必须折叠为 null，不得透传对象"
        );
        assert_eq!(env["hasToken"], true, "信封凭据应视为有凭据");
        assert_eq!(env["encrypted"], true, "信封凭据应标记 encrypted");
        assert!(env.get("access_token").is_none(), "预览不得泄露 token");

        let plain = &preview["accounts"][1];
        assert_eq!(plain["nickname"], "明文昵称");
        assert_eq!(plain["email"], "x@y.z");
        assert_eq!(plain["hasToken"], true);
        assert_eq!(plain["encrypted"], false, "明文凭据不得误标 encrypted");
    }

    // -----------------------------------------------------------------------
    // issue #232：第三方号池（BuddyRelay 等）导出格式兼容
    //
    // 根因：对方用 camelCase `accessToken` / `refreshToken`，本工具只认 snake_case，
    // 于是整份号池在预览里全部显示「缺少 token」。归一化只**补键**，不裁剪、不改名，
    // 既有 `$wbEncrypted` 信封语义原样保留。
    // -----------------------------------------------------------------------

    /// camelCase 凭据归一化后可以入库，其它字段（含 `auth_raw`）原样保留。
    #[test]
    fn parse_normalizes_camel_case_credentials() {
        let text = r#"[{
            "id": "relay-1",
            "uid": "u-relay",
            "nickname": "号池账号",
            "accessToken": "tok-relay",
            "refreshToken": "ref-relay",
            "auth_raw": { "k": "v" }
        }]"#;
        let mut accounts: Vec<Value> = vec![];
        let result = merge_import_records(&mut accounts, text, &[0]).unwrap();

        assert_eq!(result.imported, 1, "camelCase 凭据必须能入库");
        assert_eq!(result.skipped, 0);
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0]["access_token"], "tok-relay");
        assert_eq!(accounts[0]["refresh_token"], "ref-relay");
        assert_eq!(
            accounts[0]["auth_raw"]["k"], "v",
            "归一化只补键：其它字段不得被裁剪"
        );
        assert_eq!(accounts[0]["nickname"], "号池账号");
    }

    /// `token` 是第二优先级的别名：没有 `accessToken` 时也认。
    #[test]
    fn parse_falls_back_to_token_alias() {
        let parsed = parse_accounts_json(r#"[{ "uid": "u1", "token": "tok-short" }]"#)
            .expect("应能解析");
        assert_eq!(parsed[0]["access_token"], "tok-short");
    }

    /// 规范键优先：同时存在时以 `access_token` 为准；规范键为空串时才回退别名。
    #[test]
    fn parse_prefers_canonical_token_over_alias() {
        let parsed = parse_accounts_json(
            r#"[
                { "uid": "u1", "access_token": "tok-canonical", "accessToken": "tok-alias" },
                { "uid": "u2", "access_token": "   ", "accessToken": "tok-fallback" }
            ]"#,
        )
        .expect("应能解析");

        assert_eq!(
            parsed[0]["access_token"], "tok-canonical",
            "已有合法规范键时不得被别名覆盖"
        );
        assert_eq!(
            parsed[1]["access_token"], "tok-fallback",
            "规范键为空串时应回退别名"
        );
    }

    /// 别名指向 `$wbEncrypted` 信封时按信封原样搬过来（不拆、不改写）。
    #[test]
    fn parse_keeps_envelope_when_carried_by_alias() {
        let text = r#"[{
            "uid": "u-env-alias",
            "accessToken": { "$wbEncrypted": 1, "envelope": "a" },
            "refreshToken": { "$wbEncrypted": 1, "envelope": "r" }
        }]"#;
        let parsed = parse_accounts_json(text).expect("应能解析");
        assert_eq!(
            parsed[0]["access_token"],
            json!({"$wbEncrypted": 1, "envelope": "a"}),
            "信封语义必须原样保留"
        );
        assert_eq!(parsed[0]["refresh_token"]["envelope"], "r");
    }

    /// `{ "accounts": [...] }` 包装可解析，且预览索引与数组下标一致。
    #[test]
    fn parse_accepts_accounts_wrapper_and_keeps_preview_indexes() {
        let text = r#"{
            "version": 1,
            "accounts": [
                { "uid": "u1", "nickname": "甲", "accessToken": "t1" },
                { "uid": "u2", "nickname": "乙" }
            ]
        }"#;
        let parsed = parse_accounts_json(text).expect("包装对象应能解析");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0]["access_token"], "t1");

        let preview = preview_accounts(text).unwrap();
        assert_eq!(preview["total"], 2);
        assert_eq!(preview["accounts"][0]["index"], 0);
        assert_eq!(preview["accounts"][0]["nickname"], "甲");
        assert_eq!(preview["accounts"][1]["index"], 1);
        assert_eq!(preview["accounts"][1]["hasToken"], false);
    }

    /// 包装对象的 `accounts` 不是数组时仍按「非数组」拒绝（文案不变）。
    #[test]
    fn parse_rejects_wrapper_without_account_array() {
        let err = parse_accounts_json(r#"{ "accounts": 1 }"#).unwrap_err();
        assert!(
            err.contains("JSON 数组"),
            "包装格式错误应仍报数组文案：{err}"
        );
        assert!(
            parse_accounts_json(r#"{ "other": [] }"#).is_err(),
            "不认识的顶层对象不得被当成账号列表"
        );
    }

    /// `enc:v1:` 密文：预览标记 `foreignEncrypted`、`hasToken=false`，导入计 skipped 且不落库。
    #[test]
    fn foreign_ciphertext_is_marked_in_preview_and_skipped_on_merge() {
        let text = r#"[
            {
                "uid": "u-pool",
                "nickname": "加密池账号",
                "access_token": "enc:v1:AAAA",
                "encrypted_access_token": "enc:v1:AAAA"
            },
            {
                "uid": "u-plain",
                "nickname": "明文账号",
                "access_token": "SECRET"
            }
        ]"#;
        let preview = preview_accounts(text).unwrap();
        let pool = &preview["accounts"][0];
        assert_eq!(pool["hasToken"], false, "密文不得算作有凭据");
        assert_eq!(pool["foreignEncrypted"], true, "应标记第三方密文");
        assert_eq!(pool["encrypted"], false, "`enc:v1:` 不是 WorkBuddy 信封");
        assert_eq!(
            preview["accounts"][1]["foreignEncrypted"], false,
            "明文凭据不得误标第三方密文"
        );

        let mut accounts: Vec<Value> = vec![];
        let result = merge_import_records(&mut accounts, text, &[0, 1]).unwrap();
        assert_eq!(result.imported, 1, "只有明文账号可入库");
        assert_eq!(result.skipped, 1, "密文账号计 skipped");
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0]["uid"], "u-plain", "密文账号不得进入账号库");
    }

    /// 密文判定允许前导空白（对方导出时可能带换行/空格），且只认字符串。
    #[test]
    fn foreign_ciphertext_detection_tolerates_leading_whitespace() {
        assert!(is_foreign_ciphertext(&json!("enc:v1:abc")));
        assert!(is_foreign_ciphertext(&json!("  \n enc:v1:abc")));
        assert!(!is_foreign_ciphertext(&json!("enc:v2:abc")));
        assert!(!is_foreign_ciphertext(&json!("SECRET")));
        assert!(!is_foreign_ciphertext(&json!({ "$wbEncrypted": 1 })));
        assert!(!is_foreign_ciphertext(&Value::Null));
    }

    // -----------------------------------------------------------------------
    // issue #232：QA 独立复核（真实导出形态 + 边界）
    //
    // 与上面「最小样例」互补：这里用一份**贴近 BuddyRelay 真实导出**的多账号文件
    // （`{accounts:[...]}` 包装 + camelCase 凭据 + `domain` / `expiresAt` / `authRaw`），
    // 确认预览口径、导入计数与字段保真度三者一致 —— 归一化只允许「补键」。
    // -----------------------------------------------------------------------

    /// 真实形态导出：预览全部有凭据 → 全部可入库 → 来源端字段一个都不少。
    #[test]
    fn relay_shaped_export_previews_and_imports_without_field_loss() {
        let text = r#"{
            "version": 2,
            "exportedAt": 1893456000000,
            "accounts": [
                {
                    "id": "relay-cn-1", "uid": "uid-cn-1", "nickname": "国内号",
                    "email": "cn1@example.com", "domain": "workbuddy.cn",
                    "accessToken": "at-cn-1", "refreshToken": "rt-cn-1",
                    "expiresAt": 1893456000000,
                    "authRaw": { "accessToken": "at-cn-1", "domain": "workbuddy.cn" }
                },
                {
                    "id": "relay-ai-1", "uid": "uid-ai-1", "nickname": "国际号",
                    "email": "ai1@example.com", "domain": "www.workbuddy.ai",
                    "accessToken": "at-ai-1", "refreshToken": "rt-ai-1",
                    "expiresAt": 1893456000000,
                    "authRaw": { "accessToken": "at-ai-1", "domain": "www.workbuddy.ai" }
                },
                {
                    "id": "relay-cn-2", "uid": "uid-cn-2", "nickname": "国内号 2",
                    "domain": "workbuddy.cn", "accessToken": "at-cn-2", "expiresAt": 1
                }
            ]
        }"#;

        let preview = preview_accounts(text).expect("真实形态导出必须能预览");
        assert_eq!(preview["total"], 3);
        for index in 0..3 {
            assert_eq!(
                preview["accounts"][index]["hasToken"], true,
                "第 {index} 项应识别出凭据（否则又会退化成整份号池「缺少 token」）"
            );
            assert_eq!(preview["accounts"][index]["foreignEncrypted"], false);
            assert_eq!(preview["accounts"][index]["encrypted"], false);
        }

        let mut accounts: Vec<Value> = vec![];
        let result = merge_import_records(&mut accounts, text, &[0, 1, 2]).expect("应能导入");
        assert_eq!(result.imported, 3, "预览说有凭据的数必须与真正入库的数一致");
        assert_eq!(result.skipped, 0);
        assert_eq!(result.overwritten, 0, "空账号库里没有可覆盖的记录");

        let ai = &accounts[1];
        assert_eq!(ai["access_token"], "at-ai-1");
        assert_eq!(ai["refresh_token"], "rt-ai-1");
        // 「只补键、不改名、不裁剪」：`domain` 决定档位、`authRaw` 是切号写回的原始凭据、
        // `expiresAt` 决定明文 Token 是否仍算有效，少一个就切不过去或判成过期。
        assert_eq!(ai["domain"], "www.workbuddy.ai");
        assert_eq!(ai["expiresAt"], json!(1893456000000i64));
        assert_eq!(ai["authRaw"]["accessToken"], "at-ai-1");
        assert_eq!(ai["authRaw"]["domain"], "www.workbuddy.ai");
        assert_eq!(ai["email"], "ai1@example.com");
        assert_eq!(ai["id"], "relay-ai-1", "来源自带的 id 必须保留");
        assert_eq!(
            account::variant_of(ai).as_str(),
            "ai",
            "`domain` 必须能继续决定档位（归一化不能改写它）"
        );
    }

    /// 第三方号池的 `domain` 是导入时**唯一**的档位线索：CodeBuddy 系国际版域
    /// （`www.codebuddy.ai` / apex `codebuddy.ai`）必须判成国际版，相似域不得误判。
    ///
    /// 这是从导入入口（`parse_accounts_json` → 合并 → `variant_of`）走的端到端口径，
    /// 而不是只测 `variant.rs` 的私有判定：导入路径不会给记录补 `variant` 字段，
    /// 因此档位 100% 由 `domain` 兜底决定 —— 判错就写进国内桶、切号打到错误的客户端。
    #[test]
    fn imported_pool_accounts_take_their_variant_from_the_domain() {
        let text = r#"[
            { "uid": "u-cb-ai", "domain": "www.codebuddy.ai", "accessToken": "t1" },
            { "uid": "u-cb-ai-apex", "domain": "codebuddy.ai", "accessToken": "t2" },
            { "uid": "u-wb-ai", "domain": "workbuddy.ai", "accessToken": "t3" },
            { "uid": "u-cb-cn", "domain": "www.codebuddy.cn", "accessToken": "t4" },
            { "uid": "u-cb-lookalike", "domain": "codebuddy.ai.cn", "accessToken": "t5" },
            { "uid": "u-cb-prefix", "domain": "xcodebuddy.ai", "accessToken": "t6" },
            { "uid": "u-cb-evil", "domain": "www.codebuddy.ai.evil.com", "accessToken": "t7" }
        ]"#;
        let mut accounts: Vec<Value> = vec![];
        merge_import_records(&mut accounts, text, &[0, 1, 2, 3, 4, 5, 6]).unwrap();

        for (index, expected) in [
            (0, "ai"),         // www.codebuddy.ai
            (1, "ai"),         // apex
            (2, "ai"),         // apex（WorkBuddy 国际版）
            (3, "cn"),         // 国内版产品域
            (4, "cn"),         // 标签边界外的相似域
            (5, "cn"),         // 前缀粘连，不是子域
            (6, "cn"),         // 后缀注入
        ] {
            assert_eq!(
                account::variant_of(&accounts[index]).as_str(),
                expected,
                "`{}` 的档位判定不对（uid={}）",
                accounts[index]["domain"],
                accounts[index]["uid"]
            );
        }
    }

    /// 规范键存在但「不是凭据」（null / 数字 / 普通对象）时仍要回退别名。
    ///
    /// 真实号池里 `access_token` 常被写成 `null` 占位；只判「存在」而不判「是不是凭据」
    /// 会把这类记录判成「有规范键」从而放弃别名，等于又回到 #232 的原始症状。
    #[test]
    fn alias_fallback_covers_null_number_and_plain_object() {
        let parsed = parse_accounts_json(
            r#"[
                { "uid": "u-null", "access_token": null, "accessToken": "at-null" },
                { "uid": "u-num", "access_token": 42, "accessToken": "at-num" },
                { "uid": "u-obj", "access_token": { "k": "v" }, "token": "at-obj" },
                { "uid": "u-arr", "access_token": [], "refreshToken": "only-refresh" }
            ]"#,
        )
        .expect("应能解析");

        assert_eq!(parsed[0]["access_token"], "at-null");
        assert_eq!(parsed[1]["access_token"], "at-num");
        assert_eq!(parsed[2]["access_token"], "at-obj", "`token` 是第二优先级别名");
        assert_eq!(
            parsed[3]["access_token"],
            json!([]),
            "数组不是凭据：归一化只补键，既有值原样保留（合并时会因无凭据被跳过）"
        );
        assert_eq!(parsed[3]["refresh_token"], "only-refresh");
        assert!(
            account::secret_value(&parsed[3], "access_token").is_none(),
            "`[]` 不得被当成有效凭据"
        );
        assert_eq!(
            account::secret_value(&parsed[3], "refresh_token"),
            Some(json!("only-refresh")),
            "只有 refreshToken 时保留它，但不能凭空造出 access_token"
        );
    }

    /// 别名搬来的密文同样要命中 `enc:v1:` 判定（贵号池导出就是 camelCase）。
    ///
    /// 这条钉住「先归一化、后判定」的顺序：先判密文再归一化会漏掉 `accessToken` 形态。
    #[test]
    fn foreign_ciphertext_carried_by_camel_alias_is_still_detected() {
        let text = r#"[
            { "uid": "u-alias-cipher", "accessToken": "  enc:v1:ZZZ" },
            { "uid": "u-alias-plain", "accessToken": "PLAIN" }
        ]"#;

        let preview = preview_accounts(text).unwrap();
        assert_eq!(preview["accounts"][0]["hasToken"], false);
        assert_eq!(preview["accounts"][0]["foreignEncrypted"], true);
        assert_eq!(preview["accounts"][1]["hasToken"], true);
        assert_eq!(preview["accounts"][1]["foreignEncrypted"], false);

        let mut accounts: Vec<Value> = vec![];
        let result = merge_import_records(&mut accounts, text, &[0, 1]).unwrap();
        assert_eq!(result.skipped, 1);
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0]["uid"], "u-alias-plain");
    }

    /// `enc:v2:` 是对方后来的新格式：本机同样解不开，但**不是**本次登记的 `enc:v1:` 口径，
    /// 现在按普通明文处理（至少不会让用户以为文件坏了）。这条钉住「前缀精确匹配」。
    #[test]
    fn enc_v2_prefix_is_not_treated_as_foreign_ciphertext() {
        let text = r#"[{ "uid": "u-v2", "accessToken": "enc:v2:AAA" }]"#;
        let parsed = parse_accounts_json(text).unwrap();
        assert_eq!(parsed[0]["access_token"], "enc:v2:AAA", "原样保留，不改写");

        let preview = preview_accounts(text).unwrap();
        assert_eq!(
            preview["accounts"][0]["foreignEncrypted"], false,
            "只认登记过的 `enc:v1:` 前缀"
        );
        assert_eq!(preview["accounts"][0]["hasToken"], true);
    }

    /// 顶层不是数组也不是包装对象（字符串 / 数字 / 布尔 / null）→ 明确拒绝，且文案说清要求。
    #[test]
    fn parse_rejects_top_level_scalars() {
        for text in [r#""accounts""#, "42", "3.5", "true", "null"] {
            let err = parse_accounts_json(text).unwrap_err();
            assert!(
                err.contains("JSON 数组"),
                "顶层标量 {text} 应报数组文案，实际：{err}"
            );
        }
    }

    /// 包装对象里 `accounts` 为字符串 / 对象 / null 时同样拒绝（只认数组这一层）；
    /// `accounts: []` 是合法输入（空列表 ≠ 格式错误，前端据此报「共 0 个账号」）。
    #[test]
    fn parse_rejects_wrapper_with_non_array_accounts() {
        for text in [
            r#"{ "accounts": "x" }"#,
            r#"{ "accounts": { "0": {} } }"#,
            r#"{ "accounts": null }"#,
        ] {
            assert!(
                parse_accounts_json(text).is_err(),
                "非数组 accounts 必须拒绝：{text}"
            );
        }
        assert_eq!(
            parse_accounts_json(r#"{ "accounts": [] }"#)
                .expect("`accounts: []` 是合法输入")
                .len(),
            0
        );
    }

    /// 既有备份（snake_case + `$wbEncrypted` 信封）不得被归一化改动：
    /// 信封原样保留、已有规范键不被别名覆盖、`refresh_token` 不丢。
    #[test]
    fn normalize_leaves_native_backup_records_untouched() {
        let text = r#"[{
            "id": "native-1",
            "uid": "u-native",
            "access_token": { "$wbEncrypted": [1, 2, 3], "envelope": "abc" },
            "refresh_token": "rt-native",
            "mark": "red",
            "note": "本地备注",
            "accessToken": "should-not-override"
        }]"#;
        let parsed = parse_accounts_json(text).unwrap();
        assert_eq!(
            parsed[0]["access_token"],
            json!({ "$wbEncrypted": [1, 2, 3], "envelope": "abc" }),
            "信封依赖本机 keyblob，改写即失效"
        );
        assert_eq!(parsed[0]["refresh_token"], "rt-native");
        assert_eq!(parsed[0]["mark"], "red");
        assert_eq!(parsed[0]["note"], "本地备注");
        assert_eq!(
            parsed[0]["accessToken"], "should-not-override",
            "别名键本身也要原样保留（只加键，不改名/不删键）"
        );

        let preview = preview_accounts(text).unwrap();
        assert_eq!(preview["accounts"][0]["encrypted"], true, "信封仍标 encrypted");
        assert_eq!(preview["accounts"][0]["hasToken"], true);
        assert_eq!(preview["accounts"][0]["foreignEncrypted"], false);

        let mut accounts = vec![json!({
            "id": "native-1", "uid": "u-native", "access_token": { "$wbEncrypted": 1 },
            "mark": "blue",
        })];
        let result = merge_import_records(&mut accounts, text, &[0]).unwrap();
        assert_eq!(result.overwritten, 1, "同 uid 备份应覆盖");
        assert_eq!(accounts[0]["mark"], "red", "备份自带展示字段时以备份为准");
        assert_eq!(accounts[0]["refresh_token"], "rt-native");
    }

    /// 索引越界与重复索引的口径：越界计 skipped、重复索引不去重（同一记录会被合并两次）。
    ///
    /// 重复索引不会产生重复账号（同 uid 第二次走覆盖），计数口径必须与之一致。
    #[test]
    fn merge_counts_out_of_range_and_duplicate_indexes() {
        let text = r#"[{ "id": "a", "uid": "u1", "access_token": "t1" }]"#;
        let mut accounts: Vec<Value> = vec![];

        let result = merge_import_records(&mut accounts, text, &[0, 0, 5]).unwrap();
        assert_eq!(result.imported, 2, "索引 0 被合并两次（第二次覆盖）");
        assert_eq!(result.overwritten, 1);
        assert_eq!(result.skipped, 1, "越界索引计 skipped");
        assert_eq!(accounts.len(), 1, "同 uid 不产生副本");
    }

    /// 密文记录**不得覆盖**本地同 uid 的可用账号（最坏情况：导入一份别人的加密池备份，
    /// 把本机还能用的账号冲成一条不可用凭据）。凭据判定必须在 uid 匹配之前。
    #[test]
    fn foreign_ciphertext_never_overwrites_a_local_account_with_the_same_uid() {
        let mut accounts = vec![json!({
            "id": "local-1",
            "uid": "u-shared",
            "nickname": "本地可用",
            "access_token": "GOOD-TOKEN",
            "refresh_token": "GOOD-REFRESH",
            "mark": "blue",
        })];

        let text = r#"[{
            "uid": "u-shared",
            "nickname": "别人的加密池",
            "accessToken": "enc:v1:AAAA",
            "refreshToken": "enc:v1:BBBB"
        }]"#;
        let result = merge_import_records(&mut accounts, text, &[0]).unwrap();

        assert_eq!(result.skipped, 1, "密文记录整条跳过");
        assert_eq!(result.imported, 0);
        assert_eq!(result.overwritten, 0, "不得计为覆盖");
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0]["access_token"], "GOOD-TOKEN", "本地凭据必须原样保留");
        assert_eq!(accounts[0]["refresh_token"], "GOOD-REFRESH");
        assert_eq!(accounts[0]["nickname"], "本地可用");
        assert_eq!(accounts[0]["mark"], "blue");
    }

    #[test]
    fn export_file_name_rejects_traversal_and_non_json() {
        assert!(validate_export_file_name("../../etc/passwd.json").is_err());
        assert!(validate_export_file_name("a/b.json").is_err());
        assert!(validate_export_file_name("a\\b.json").is_err());
        assert!(validate_export_file_name("out.txt").is_err());
        assert!(validate_export_file_name("").is_err());
        assert!(validate_export_file_name("workbuddy-shift-accounts-2026-08-21.json").is_ok());
    }

    #[test]
    fn export_path_validation() {
        assert!(
            validate_export_path("relative/out.json").is_err(),
            "必须绝对路径"
        );
        // 绝对路径的形态按平台不同（Windows 需盘符或 UNC 前缀），fixture 必须取自
        // 当前平台：写死 `/tmp/...` 会在 Windows 上被判为相对路径而误报。
        let dir = std::env::temp_dir();
        let txt = dir.join("out.txt").to_string_lossy().to_string();
        let upper = dir.join("out.JSON").to_string_lossy().to_string();
        let json = dir.join("out.json").to_string_lossy().to_string();
        assert!(validate_export_path(&txt).is_err(), "必须 .json");
        assert!(validate_export_path(&upper).is_ok(), "扩展名不区分大小写");
        assert!(validate_export_path(&json).is_ok());
    }

    #[test]
    fn export_accounts_to_file_writes_json_with_tokens() {
        let dir = std::env::temp_dir();
        let file_name = format!(
            "workbuddy-shift-accounts-test-{}.json",
            uuid::Uuid::new_v4().simple()
        );
        let records = vec![record("a1", Some("u1"), "甲", None, true)];
        let path = write_records_to_file(&dir, &records, &file_name).unwrap();
        let written: Vec<Value> =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(written.len(), 1);
        assert_eq!(written[0]["access_token"], "token-a1", "导出文件保留 token");
    }

    #[test]
    fn write_records_to_file_rejects_bad_name() {
        let dir = std::env::temp_dir();
        let records = vec![record("a1", Some("u1"), "甲", None, true)];
        assert!(write_records_to_file(&dir, &records, "../escape.json").is_err());
        assert!(write_records_to_file(&dir, &records, "no-ext").is_err());
    }

    /// 导入备份：记录未携带本地展示字段（备注 / 显示选择）时保留本地值。
    #[test]
    fn merge_preserves_local_display_fields_when_absent() {
        let mut local = record("local", Some("u1"), "旧名称", None, true);
        local["note"] = json!("本地备注");
        local["displayField"] = json!("note");
        let mut accounts = vec![local];

        let text = r#"[{ "uid": "u1", "nickname": "新名称", "access_token": "tok-new" }]"#;
        merge_import_records(&mut accounts, text, &[0]).unwrap();
        assert_eq!(accounts[0]["note"], "本地备注");
        assert_eq!(accounts[0]["displayField"], "note");
        assert_eq!(accounts[0]["nickname"], "新名称");
    }

    /// 导入备份：记录自带展示字段时以导入为准（导入即恢复当时的展示配置）。
    #[test]
    fn merge_uses_imported_display_fields_when_present() {
        let mut local = record("local", Some("u1"), "旧名称", None, true);
        local["note"] = json!("本地备注");
        local["displayField"] = json!("note");
        let mut accounts = vec![local];

        let text = r#"[{ "uid": "u1", "nickname": "新名称", "access_token": "tok-new",
            "note": "备份备注", "displayField": "phone" }]"#;
        merge_import_records(&mut accounts, text, &[0]).unwrap();
        assert_eq!(accounts[0]["note"], "备份备注");
        assert_eq!(accounts[0]["displayField"], "phone");
    }

    // -----------------------------------------------------------------------
    // Q25：导入前的只读探活
    //
    // 用例一律打本地 TcpListener 桩，不联网、不读真实账号库；`WB_SHIFT_HOME` 指到
    // 临时沙箱。串行化用 crate 级共享锁 [`crate::modules::TEST_ENV_LOCK`]（不是
    // `std::sync::Mutex`，后者被 `clippy::await_holding_lock` 拦，且这里必须把守卫
    // 持有到 await 之后）。
    //
    // 必须复用 crate 级同一把锁，而不是在本模块另起一把：`WB_SHIFT_HOME` 是进程级
    // 全局变量，checkin / credits / travel / refresh / official_usage /
    // codebuddy_ide_session 等模块的用例也在改写它。若 export_import 自己持一把
    // 互斥锁、别的模块持另一把，两把锁互不排斥，并行跑测试时别的用例析构会把本用例
    // 的 `WB_SHIFT_HOME` 还原成 `None`（或它自己的沙箱），后续 `merge_backup()`
    // 走 `account::load_accounts()/save_accounts()` 就会把夹具写进真实账号库。
    // -----------------------------------------------------------------------

    /// 探活用例的环境串行守卫：别名指向 crate 级 [`crate::modules::TEST_ENV_LOCK`]，
    /// 与其它所有改写 `WB_SHIFT_HOME` 的模块共用同一把锁，跨模块串行执行。
    use crate::modules::TEST_ENV_LOCK as PROBE_TEST_LOCK;

    /// 路径同口径比较：canonicalize 成功后取小写（Windows 大小写不敏感）并剥尾
    /// 分隔符；失败则退回原样字符串小写比较。口径与 `config` 内部的沙箱路径键一致。
    fn same_sandbox_path(a: &Path, b: &Path) -> bool {
        let key = |path: &Path| -> String {
            let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            resolved
                .to_string_lossy()
                .to_lowercase()
                .trim_end_matches(&['/', '\\'][..])
                .to_string()
        };
        key(a) == key(b)
    }

    /// 沙箱家目录：构造时把 `WB_SHIFT_HOME` 指到临时目录，析构时还原并删除。
    struct ProbeSandboxHome {
        root: PathBuf,
        previous: Option<std::ffi::OsString>,
    }

    impl ProbeSandboxHome {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "workbuddy-shift-q25-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&root).expect("创建 Q25 沙箱家目录");
            let previous = std::env::var_os(crate::modules::config::HOME_ENV_VAR);

            // 前置泄漏检查：进入时若 `WB_SHIFT_HOME` 已被显式指到真实家目录，说明上一个
            // 用例 / 模块把沙箱还原错了（或漏还原）；继续往下写盘会污染真实账号库，提前
            // 在这里拦下。变量未设置（`previous` 为 `None`）时不判——区分不出「干净的未
            // 设置起点」和「被还原成 None 的泄漏」，这种情况由外层安全网目录兜住。
            let entered_home = crate::modules::config::home_dir();
            let real_home = crate::modules::config::real_home_dir();
            if previous.is_some() {
                assert!(
                    !same_sandbox_path(&entered_home, &real_home),
                    "进入沙箱前当前家目录已是真实家目录（上一个用例可能泄漏未还原）：\
                     期望非真实家目录，实际 {entered_home:?}，真实家目录 {real_home:?}"
                );
            }

            std::env::set_var(crate::modules::config::HOME_ENV_VAR, &root);

            // 用例开头钉死：`home_dir()` 此刻必须确实指向本次沙箱；否则后续
            // `merge_backup()` 的读写会落到错误的家目录（真实库或别的用例沙箱）。
            let after_home = crate::modules::config::home_dir();
            assert!(
                same_sandbox_path(&after_home, &root),
                "设置沙箱后 `home_dir()` 必须指向本次沙箱：期望 {root:?}，实际 {after_home:?}"
            );

            Self { root, previous }
        }
    }

    impl Drop for ProbeSandboxHome {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(crate::modules::config::HOME_ENV_VAR, value),
                None => std::env::remove_var(crate::modules::config::HOME_ENV_VAR),
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// 探活桩：固定状态码 + 固定响应体，记录每次请求的 `Authorization`。
    struct ProbeStub {
        url: String,
        authorizations: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        handle: tokio::task::JoinHandle<()>,
    }

    impl ProbeStub {
        async fn start(status: u16, body: &'static str) -> Self {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("绑定探活桩端口");
            let address = listener.local_addr().expect("读取探活桩地址");
            let url = format!("http://{address}/billing/meter/get-user-request-usage");
            let authorizations = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen = std::sync::Arc::clone(&authorizations);
            let handle = tokio::spawn(async move {
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        return;
                    };
                    let mut buffer = vec![0_u8; 4096];
                    let read = socket.read(&mut buffer).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                    let auth = request
                        .lines()
                        .find(|line| line.to_ascii_lowercase().starts_with("authorization:"))
                        .map(|line| line.split_once(':').map(|(_, v)| v.trim().to_string()))
                        .unwrap_or_default()
                        .unwrap_or_default();
                    crate::modules::locks::recover(&seen).push(auth);
                    let reason = if (200..300).contains(&status) {
                        "OK"
                    } else {
                        "Error"
                    };
                    let reply = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                    let _ = socket.shutdown().await;
                }
            });
            Self {
                url,
                authorizations,
                handle,
            }
        }

        fn hits(&self) -> Vec<String> {
            crate::modules::locks::recover(&self.authorizations).clone()
        }
    }

    impl Drop for ProbeStub {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    /// 导入文件的单条记录（`token` 传 `None` 表示写成加密信封）。
    fn probe_record_json(id: &str, uid: &str, token: Option<&str>) -> Value {
        match token {
            Some(token) => json!({
                "id": id, "uid": uid, "nickname": format!("昵称-{id}"),
                "access_token": token, "refresh_token": format!("RT-{id}"),
            }),
            None => json!({
                "id": id, "uid": uid, "nickname": format!("昵称-{id}"),
                "access_token": { "$wbEncrypted": "ZW52ZWxvcGU=" },
                "refresh_token": format!("RT-{id}"),
            }),
        }
    }

    /// 401 ⇒ 标记 `invalid`（需重新登录），但**仍然导入**，计数照旧。
    #[tokio::test]
    async fn probe_marks_401_invalid_and_still_imports() {
        let _serial = PROBE_TEST_LOCK.lock().await;
        let _sandbox = ProbeSandboxHome::new();
        let stub = ProbeStub::start(401, r#"{"code":401,"message":"unauthorized"}"#).await;
        set_probe_url_override(Some(stub.url.clone()));

        let records = vec![probe_record_json("acc-1", "uid-1", Some("AT-INVALID"))];
        let text = serde_json::to_string(&records).unwrap();
        let result = import_accounts_probed(&text, &[0], false)
            .await
            .expect("探活失败不得让导入失败");

        assert_eq!(result.imported, 1, "已失效的凭据仍要入库（只标记不拦截）");
        assert_eq!(result.skipped, 0);
        assert_eq!(result.probes.len(), 1);
        assert_eq!(result.probes[0]["status"], PROBE_STATUS_INVALID);
        assert_eq!(result.probes[0]["httpStatus"], 401);
        assert!(
            result.probes[0]["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("需重新登录")),
            "必须给出「需重新登录」的明确原因：{}",
            result.probes[0]
        );
        assert_eq!(stub.hits(), vec!["Bearer AT-INVALID".to_string()], "只发一次");
        set_probe_url_override(None);
    }

    /// 200 ⇒ `valid`。
    #[tokio::test]
    async fn probe_marks_200_valid() {
        let _serial = PROBE_TEST_LOCK.lock().await;
        let _sandbox = ProbeSandboxHome::new();
        let stub = ProbeStub::start(200, r#"{"code":0,"data":{"data":[]}}"#).await;
        set_probe_url_override(Some(stub.url.clone()));

        let records = vec![probe_record_json("acc-2", "uid-2", Some("AT-OK"))];
        let text = serde_json::to_string(&records).unwrap();
        let result = import_accounts_probed(&text, &[0], false).await.unwrap();

        assert_eq!(result.imported, 1);
        assert_eq!(result.probes[0]["status"], PROBE_STATUS_VALID);
        assert_eq!(result.probes[0]["httpStatus"], 200);
        assert!(result.probes[0]["reason"].is_null());
        set_probe_url_override(None);
    }

    /// 403 与网络失败都必须落 `unknown`：权限不足 ≠ 失效，网络抖动更不能把账号标废。
    #[tokio::test]
    async fn probe_maps_403_and_network_failure_to_unknown() {
        let _serial = PROBE_TEST_LOCK.lock().await;
        let _sandbox = ProbeSandboxHome::new();

        let forbidden = ProbeStub::start(403, r#"{"code":403,"message":"forbidden"}"#).await;
        set_probe_url_override(Some(forbidden.url.clone()));
        let records = vec![probe_record_json("acc-403", "uid-403", Some("AT-403"))];
        let text = serde_json::to_string(&records).unwrap();
        let result = import_accounts_probed(&text, &[0], false).await.unwrap();
        assert_eq!(result.probes[0]["status"], PROBE_STATUS_UNKNOWN);
        assert_eq!(result.probes[0]["httpStatus"], 403);
        drop(forbidden);

        // 网络失败：`.invalid` 顶级域由 RFC 6761 保证不可解析，绝不会打到真实服务。
        // 本机若有系统代理，代理会回一个 5xx（也仍是"未知"）；两条路径都不能判为失效。
        set_probe_url_override(Some(
            "http://probe.invalid/billing/meter/get-user-request-usage".to_string(),
        ));
        let result = import_accounts_probed(&text, &[0], false).await.unwrap();
        assert_eq!(
            result.probes[0]["status"], PROBE_STATUS_UNKNOWN,
            "网络失败不得判为失效：{}",
            result.probes[0]
        );
        assert_eq!(result.imported, 1, "未知态照样导入");
        set_probe_url_override(None);
    }

    /// 纯函数口径：拿不到传输层状态码（DNS / TLS / 超时）⇒ `unknown`，不是 `invalid`。
    #[test]
    fn classify_probe_without_status_is_unknown() {
        let outcome = super::import::classify_probe(None, &json!({}));
        assert_eq!(outcome.status, PROBE_STATUS_UNKNOWN);
        assert_eq!(outcome.http_status, None);
        assert!(
            outcome
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("网络失败")),
            "{:?}",
            outcome.reason
        );
    }

    /// 纯函数口径：2xx + body 里写 401 的网关也算失效；2xx + 正常业务码算有效。
    #[test]
    fn classify_probe_prefers_transport_status_then_business_code() {
        assert_eq!(
            super::import::classify_probe(Some(401), &json!({"code": 0})).status,
            PROBE_STATUS_INVALID,
            "传输层 401 是权威信号，body 写什么都不影响"
        );
        assert_eq!(
            super::import::classify_probe(Some(200), &json!({"code": 401})).status,
            PROBE_STATUS_INVALID,
            "网关先回 200 再在 body 写 401 时也要认出来"
        );
        assert_eq!(
            super::import::classify_probe(Some(200), &json!({"code": 0, "data": {}})).status,
            PROBE_STATUS_VALID
        );
        assert_eq!(
            super::import::classify_probe(Some(429), &json!({"code": 429})).status,
            PROBE_STATUS_UNKNOWN,
            "限频不是失效"
        );
    }

    /// 信封凭据不发请求（空 Bearer 必然 401，会把"无法探活"误判成"已失效"）。
    #[tokio::test]
    async fn probe_sends_nothing_for_envelope_credential() {
        let _serial = PROBE_TEST_LOCK.lock().await;
        let _sandbox = ProbeSandboxHome::new();
        let stub = ProbeStub::start(401, r#"{"code":401}"#).await;
        set_probe_url_override(Some(stub.url.clone()));

        let records = vec![probe_record_json("acc-env", "uid-env", None)];
        let text = serde_json::to_string(&records).unwrap();
        let result = import_accounts_probed(&text, &[0], false).await.unwrap();

        assert_eq!(result.probes[0]["status"], PROBE_STATUS_UNKNOWN);
        assert!(result.probes[0]["httpStatus"].is_null());
        assert_eq!(result.imported, 1);
        assert!(stub.hits().is_empty(), "信封凭据一个字节都不该发出去");
        set_probe_url_override(None);
    }

    /// 跳过探活：一个请求都不发，`probes` 为空，计数与改造前一致。
    #[tokio::test]
    async fn probe_skip_keeps_old_behaviour_and_sends_nothing() {
        let _serial = PROBE_TEST_LOCK.lock().await;
        let _sandbox = ProbeSandboxHome::new();
        let stub = ProbeStub::start(401, r#"{"code":401}"#).await;
        set_probe_url_override(Some(stub.url.clone()));

        let records = vec![probe_record_json("acc-skip", "uid-skip", Some("AT-SKIP"))];
        let text = serde_json::to_string(&records).unwrap();
        let result = import_accounts_probed(&text, &[0], true).await.unwrap();

        assert_eq!(result.imported, 1);
        assert!(result.probes.is_empty(), "跳过探活时不得带任何探活结论");
        assert!(stub.hits().is_empty(), "跳过探活不得发请求");
        set_probe_url_override(None);
    }

    /// 导入过程**不产生任何 refresh 请求**：401 之后凭证事件里不能出现 `refreshed`。
    ///
    /// 这是 Q25 最要紧的一条：拿刷新当探活本身就是一次轮换，会把另一台机器上的
    /// 客户端顶掉（Q23/Q24 要治的病）。探活只允许发那一次只读请求。
    #[tokio::test]
    async fn probe_never_triggers_refresh() {
        let _serial = PROBE_TEST_LOCK.lock().await;
        let _sandbox = ProbeSandboxHome::new();
        let stub = ProbeStub::start(401, r#"{"code":401,"message":"unauthorized"}"#).await;
        set_probe_url_override(Some(stub.url.clone()));

        let records = vec![probe_record_json("acc-refresh", "uid-refresh", Some("AT-401"))];
        let text = serde_json::to_string(&records).unwrap();
        import_accounts_probed(&text, &[0], false).await.unwrap();

        assert_eq!(stub.hits().len(), 1, "401 之后也不得重试/刷新");
        let events = crate::modules::credential_events::recent(50);
        let refreshed: Vec<&Value> = events
            .iter()
            .filter(|event| {
                event.get("action").and_then(Value::as_str)
                    == Some(crate::modules::credential_events::ACTION_REFRESHED)
            })
            .collect();
        assert!(
            refreshed.is_empty(),
            "导入探活不得产生刷新事件：{refreshed:?}"
        );
        set_probe_url_override(None);
    }

    /// 并发上限 3：4 个账号只允许 3 个请求同时在飞（第 4 个在下一波）。
    ///
    /// 用桩的"已连接但未应答"来卡住第一波：桩串行处理，第 4 个连接在第一波全部
    /// 结束前拿不到响应——若并发度被改大，`hits` 会在同一波里出现 4 条。
    /// 这里只断言结果条数与顺序稳定（顺序按 `indexes`），并发度本身由常量
    /// `PROBE_CONCURRENCY` 与代码结构保证，不做时序断言以免抖动导致假失败。
    #[tokio::test]
    async fn probe_reports_one_entry_per_selected_record_in_order() {
        let _serial = PROBE_TEST_LOCK.lock().await;
        let _sandbox = ProbeSandboxHome::new();
        let stub = ProbeStub::start(200, r#"{"code":0,"data":{}}"#).await;
        set_probe_url_override(Some(stub.url.clone()));

        let records: Vec<Value> = (0..4)
            .map(|index| probe_record_json(&format!("acc-{index}"), &format!("uid-{index}"), Some(&format!("AT-{index}"))))
            .collect();
        let text = serde_json::to_string(&records).unwrap();
        let result = import_accounts_probed(&text, &[0, 1, 2, 3], false)
            .await
            .unwrap();

        assert_eq!(result.imported, 4);
        let indexes: Vec<i64> = result
            .probes
            .iter()
            .map(|probe| probe["index"].as_i64().unwrap_or(-1))
            .collect();
        assert_eq!(indexes, vec![0, 1, 2, 3], "逐账号条目必须按选中顺序");
        assert_eq!(stub.hits().len(), 4, "每个账号恰好一次请求");
        set_probe_url_override(None);
    }
