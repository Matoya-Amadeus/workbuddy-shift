#[test]
fn aggregate_selects_a_safe_dominant_source_and_marks_only_fast_forward_targets_behind() {
    let mut views = vec![
        member_view(
            "source",
            "account-a",
            MemberState::Active,
            ready_content("a"),
        ),
        member_view(
            "behind",
            "account-b",
            MemberState::Active,
            ready_content("b"),
        ),
    ];
    let mut matrix = HashMap::new();
    pair(&mut matrix, 0, 1, SyncVerdict::FastForward);
    pair(&mut matrix, 1, 0, SyncVerdict::Ahead);

    let active = active_indexes(&views);
    let (safe_source, summary) = aggregate_group_state(&mut views, &active, &matrix);

    assert_eq!(safe_source, Some(0));
    assert_eq!(summary, "behind");
    assert_eq!(views[0].version_status, "latest");
    assert_eq!(views[1].version_status, "behind");
}

#[test]
fn aggregate_keeps_equal_latest_copies_and_uses_stable_account_order_for_operations() {
    // Input order differs from the stable account ordering on purpose.
    let mut views = vec![
        member_view(
            "latest-z",
            "account-z",
            MemberState::Active,
            ready_content("z"),
        ),
        member_view(
            "latest-a",
            "account-a",
            MemberState::Active,
            ready_content("a"),
        ),
        member_view(
            "behind",
            "account-m",
            MemberState::Active,
            ready_content("m"),
        ),
    ];
    let mut matrix = HashMap::new();
    for (source, target, verdict) in [
        (0, 1, SyncVerdict::Identical),
        (1, 0, SyncVerdict::Identical),
        (0, 2, SyncVerdict::FastForward),
        (1, 2, SyncVerdict::FastForward),
        (2, 0, SyncVerdict::Ahead),
        (2, 1, SyncVerdict::Ahead),
    ] {
        pair(&mut matrix, source, target, verdict);
    }

    let active = active_indexes(&views);
    let (safe_source, summary) = aggregate_group_state(&mut views, &active, &matrix);

    assert_eq!(safe_source, Some(1));
    assert_eq!(views[0].version_status, "latest");
    assert_eq!(views[1].version_status, "latest");
    assert_eq!(views[2].version_status, "behind");
    assert_eq!(summary, "behind");
}

#[test]
fn aggregate_reports_divergence_without_inventing_a_safe_source() {
    let mut views = vec![
        member_view("a", "account-a", MemberState::Active, ready_content("a")),
        member_view("b", "account-b", MemberState::Active, ready_content("b")),
    ];
    let mut matrix = HashMap::new();
    pair(&mut matrix, 0, 1, SyncVerdict::Diverge);
    pair(&mut matrix, 1, 0, SyncVerdict::Diverge);

    let active = active_indexes(&views);
    let (safe_source, summary) = aggregate_group_state(&mut views, &active, &matrix);

    assert_eq!(safe_source, None);
    assert_eq!(summary, "diverge");
    assert_eq!(views[0].version_status, "diverge");
    assert_eq!(views[1].version_status, "diverge");
}

#[test]
fn recognizes_three_equal_old_copies_and_two_independent_extensions() {
    let views = vec![
        member_view("old-a", "a", MemberState::Active, ready_lines(&["base"])),
        member_view(
            "tip-a",
            "b",
            MemberState::Active,
            ready_lines(&["base", "alice"]),
        ),
        member_view("old-b", "c", MemberState::Active, ready_lines(&["base"])),
        member_view(
            "tip-b",
            "d",
            MemberState::Active,
            ready_lines(&["base", "bob"]),
        ),
        member_view("old-c", "e", MemberState::Active, ready_lines(&["base"])),
    ];
    assert_eq!(
        common_base_branches(&views, &active_indexes(&views)),
        Some(CommonBaseBranches {
            common: vec![0, 2, 4],
            branches: vec![vec![1], vec![3]]
        })
    );
}

#[test]
fn does_not_call_a_linear_history_independent_branches() {
    let views = vec![
        member_view("old", "a", MemberState::Active, ready_lines(&["base"])),
        member_view(
            "mid",
            "b",
            MemberState::Active,
            ready_lines(&["base", "alice"]),
        ),
        member_view(
            "new",
            "c",
            MemberState::Active,
            ready_lines(&["base", "alice", "bob"]),
        ),
    ];
    assert_eq!(common_base_branches(&views, &active_indexes(&views)), None);
}

/// 由**原始 JSONL 行**构造内容快照。
///
/// 与 `ready_lines` 的区别：后者把入参当成 id 再包一层 `{"id":...}`，造不出
/// 「assistant 消息 + 归一留痕」这类真实记录形态，而这正是本用例要验的摘要口径。
fn ready_jsonl(lines: &[&str]) -> ContentState {
    let text = lines.join("\n");
    ContentState::Ready(ContentSnapshot {
        full_digest: full_digest_of(text.as_bytes()),
        normalized: normalize_jsonl(&text, "unrelated-session-id").unwrap(),
        latest_at: session_link::latest_record_timestamp(&text),
        list_facts: None,
        repairs: Default::default(),
        text,
    })
}

/// 末条 `incomplete` 归一后的副本与来源是**同一个版本**，不是独立分支。
///
/// 三成员组：老副本（base）、来源（base + `incomplete` 尾）、新副本（base + 归一后的尾）。
/// 两两判定分别是 identical / fastForward（老副本可安全快进），组徽标必须是 `behind`。
/// 改造前 `common_base_branches` 比原始摘要，会把来源与归一后的新副本当成两条独立分支
/// 返回 `Some(...)`，`view.rs` 随后把 `summaryStatus` 强行改成 `diverge`，与同一组两两
/// `decide_sync` 的结论自相矛盾（issue #3 最后一条：「存在分歧」消不掉）。
#[test]
fn normalized_copy_is_not_an_independent_branch() {
    let base = [
        r#"{"type":"user","text":"你好"}"#,
        r#"{"type":"message","role":"assistant","status":"completed","text":"hi"}"#,
    ];
    // 来源末条停在 incomplete（用户中断 / 限流 / 报错）。
    let source_lines = [
        base[0],
        base[1],
        r#"{"type":"message","role":"assistant","status":"incomplete","text":"被打断"}"#,
    ];
    // 复制 / 同步写目标时的归一形态：`status` 改 completed + `_meta.incompleteNormalized` 留痕。
    let normalized_lines = [
        base[0],
        base[1],
        r#"{"type":"message","role":"assistant","status":"completed","text":"被打断","_meta":{"incompleteNormalized":{"at":"20260101-000000","reason":"copy normalize"}}}"#,
    ];

    let mut views = vec![
        member_view("old", "a", MemberState::Active, ready_jsonl(&base)),
        member_view(
            "source",
            "b",
            MemberState::Active,
            ready_jsonl(&source_lines),
        ),
        member_view(
            "copy",
            "c",
            MemberState::Active,
            ready_jsonl(&normalized_lines),
        ),
    ];
    let baseline = session_link::BaselineState::Missing;
    let decide = |source: usize, target: usize| {
        session_link::decide_sync(&views[source].content, &views[target].content, &baseline)
    };
    // 前提：两两判定本来就认为「来源与归一副本一致、老副本可快进」。
    assert_eq!(decide(1, 2).verdict, SyncVerdict::Identical);
    assert_eq!(decide(2, 1).verdict, SyncVerdict::Identical);
    assert_eq!(decide(1, 0).verdict, SyncVerdict::FastForward);
    assert_eq!(decide(0, 1).verdict, SyncVerdict::Ahead);

    let active = active_indexes(&views);
    assert_eq!(
        common_base_branches(&views, &active),
        None,
        "归一后的副本不是独立分支：否则组徽标被强行改成 diverge"
    );

    let mut matrix = HashMap::new();
    for (source, target) in [(0, 1), (1, 0), (0, 2), (2, 0), (1, 2), (2, 1)] {
        let decision =
            session_link::decide_sync(&views[source].content, &views[target].content, &baseline);
        matrix.insert((source, target), (decision.verdict, decision.reason));
    }
    let (safe_source, summary) = aggregate_group_state(&mut views, &active, &matrix);
    assert_eq!(
        safe_source,
        Some(1),
        "来源是唯一安全的操作来源：老副本可快进、归一副本内容一致"
    );
    assert_eq!(summary, "behind");
    assert_eq!(views[0].version_status, "behind");
    assert_eq!(views[1].version_status, "latest");
    assert_eq!(views[2].version_status, "latest");
}

#[test]
fn aggregate_keeps_unknown_and_missing_distinct() {
    let mut unknown_views = vec![
        member_view("a", "account-a", MemberState::Active, ready_content("a")),
        member_view(
            "unknown",
            "account-b",
            MemberState::Active,
            ContentState::Unavailable("正文读取失败".to_string()),
        ),
    ];
    let mut unknown_matrix = HashMap::new();
    pair(&mut unknown_matrix, 0, 1, SyncVerdict::Unknown);
    pair(&mut unknown_matrix, 1, 0, SyncVerdict::Unknown);
    let active = active_indexes(&unknown_views);
    let (safe_source, summary) =
        aggregate_group_state(&mut unknown_views, &active, &unknown_matrix);
    assert_eq!(safe_source, None);
    assert_eq!(summary, "unknown");
    assert_eq!(unknown_views[1].version_status, "unknown");

    let mut missing_views = vec![
        member_view("a", "account-a", MemberState::Active, ready_content("a")),
        member_view(
            "missing",
            "account-b",
            MemberState::Active,
            ContentState::Missing,
        ),
    ];
    let mut missing_matrix = HashMap::new();
    pair(&mut missing_matrix, 0, 1, SyncVerdict::Unknown);
    pair(&mut missing_matrix, 1, 0, SyncVerdict::Unknown);
    let active = active_indexes(&missing_views);
    let (safe_source, summary) =
        aggregate_group_state(&mut missing_views, &active, &missing_matrix);
    assert_eq!(safe_source, None);
    assert_eq!(summary, "missing");
    assert_eq!(missing_views[1].version_status, "missing");
}

#[test]
fn aggregate_preserves_stale_and_superseded_members_outside_active_source_selection() {
    let mut views = vec![
        member_view(
            "source",
            "account-a",
            MemberState::Active,
            ready_content("a"),
        ),
        member_view(
            "behind",
            "account-b",
            MemberState::Active,
            ready_content("b"),
        ),
        member_view(
            "stale",
            "account-c",
            MemberState::Stale,
            ContentState::Missing,
        ),
        member_view(
            "superseded",
            "account-d",
            MemberState::Superseded,
            ContentState::Missing,
        ),
    ];
    let mut matrix = HashMap::new();
    pair(&mut matrix, 0, 1, SyncVerdict::FastForward);
    pair(&mut matrix, 1, 0, SyncVerdict::Ahead);

    let active = active_indexes(&views);
    let (safe_source, summary) = aggregate_group_state(&mut views, &active, &matrix);

    assert_eq!(safe_source, Some(0));
    assert_eq!(summary, "behind");
    assert_eq!(views[2].version_status, "stale");
    assert_eq!(views[3].version_status, "superseded");
}

/// 汇总对象初始化形状：与 `sync_safe_batch` / `sync_unify_batch_vscode` 一致。
fn combined_report() -> Value {
    json!({
        "client": "workbuddy",
        "groupId": "g-1",
        "synced": [],
        "skipped": [],
        "errors": [],
        "needsRecovery": false,
        "temporaryFiles": [],
    })
}

/// 单个目标项的报告：只给 `key` 灌入一条记录，其余合并键为空。
fn sync_report_item(key: &str) -> Value {
    let mut item = json!({
        "synced": [],
        "skipped": [],
        "errors": [],
        "temporaryFiles": [],
    });
    item[key] = json!([{"targetMemberId": "m-1"}]);
    item
}

#[test]
fn merge_sync_report_merges_every_key_and_propagates_needs_recovery() {
    let mut combined = combined_report();
    combined["synced"] = json!([{"targetMemberId": "m-0"}]);
    combined["temporaryFiles"] = json!([{"targetMemberId": "m-0", "path": "/tmp/first"}]);

    merge_sync_report(
        &mut combined,
        json!({
            "synced": [{"targetMemberId": "m-1"}],
            "skipped": [{"targetMemberId": "m-1", "reasonCode": "previewStale"}],
            "errors": [{"error": "m-1：写入失败"}],
            "needsRecovery": true,
            "temporaryFiles": [{"targetMemberId": "m-1", "path": "/tmp/second"}],
        }),
    );

    assert_eq!(combined["synced"].as_array().map(Vec::len), Some(2));
    assert_eq!(combined["skipped"].as_array().map(Vec::len), Some(1));
    assert_eq!(combined["errors"].as_array().map(Vec::len), Some(1));
    assert_eq!(combined["temporaryFiles"].as_array().map(Vec::len), Some(2));
    assert_eq!(combined["temporaryFiles"][0]["path"], json!("/tmp/first"));
    assert_eq!(combined["temporaryFiles"][1]["path"], json!("/tmp/second"));
    assert_eq!(combined["needsRecovery"], json!(true));
}

#[test]
fn merge_sync_report_initializes_missing_key_instead_of_panicking() {
    for key in ["synced", "skipped", "errors", "needsConfirm", "temporaryFiles"] {
        let mut combined = combined_report();
        combined.as_object_mut().unwrap().remove(key);
        assert!(combined.get(key).is_none());

        merge_sync_report(&mut combined, sync_report_item(key));

        assert_eq!(
            combined[key],
            json!([{"targetMemberId": "m-1"}]),
            "{key} 缺失时应补成数组并保留合并内容"
        );
    }
}

#[test]
fn merge_sync_report_replaces_null_key_with_merged_array() {
    for key in ["synced", "skipped", "errors", "needsConfirm", "temporaryFiles"] {
        let mut combined = combined_report();
        combined[key] = Value::Null;
        assert!(combined[key].is_null());

        merge_sync_report(&mut combined, sync_report_item(key));

        assert_eq!(
            combined[key],
            json!([{"targetMemberId": "m-1"}]),
            "{key} 为 Null 时应补成数组并保留合并内容"
        );
    }
}

// -----------------------------------------------------------------------
// issue #231：跨组安全批量同步（`sync_all`）
// -----------------------------------------------------------------------

/// 空候选（前端在 N=0 时不会放按钮，但接口必须自己兜住）直接拒绝，不去读任何存储。
///
/// 只断言「空入参」这一条：非空入参会去解析真实客户端存储，用例不得读写用户数据。
#[test]
fn sync_all_safe_rejects_empty_group_list() {
    let err = sync_all_safe(SessionClient::Workbuddy, None, &[], false, false).unwrap_err();
    assert_eq!(err, "没有需要同步的会话组");
}

/// 跨组汇总必须给子报告条目补 `groupId`；内核已带 `groupId` 的条目不能被覆盖。
#[test]
fn stamp_group_id_backfills_missing_ids_only() {
    let mut item = json!({
        "synced": [{ "targetMemberId": "m-1" }, { "groupId": "g-inner", "targetMemberId": "m-2" }],
        "skipped": [{ "targetMemberId": "m-3", "reasonCode": "previewStale" }],
        "errors": [{ "error": "写入失败" }],
        "temporaryFiles": [{ "reason": "待恢复" }],
    });

    // 助手是 `sync_all` 的私有项（`pub(super)`）：用例按模块路径调用，不为测试放宽可见性。
    sync_all::stamp_group_id(&mut item, "g-1");
    assert_eq!(
        item["synced"][0]["groupId"], "g-1",
        "缺失 groupId 的条目要补上"
    );
    assert_eq!(
        item["synced"][1]["groupId"], "g-inner",
        "内核已给的 groupId 不得被覆盖"
    );
    assert_eq!(item["skipped"][0]["groupId"], "g-1");
    assert_eq!(item["errors"][0]["groupId"], "g-1");
    assert!(
        item["temporaryFiles"][0].get("groupId").is_none(),
        "临时文件条目不是会话条目，不补 groupId"
    );
}

// -----------------------------------------------------------------------
// 用例：摘要的注入块清理（T03 真实数据问题）
// -----------------------------------------------------------------------
//
// 真实正文里用户消息常把上下文注入拼在前面（`<system-reminder …>` 包着
// `<craft_mode>…</craft_mode>`），不剥掉的话卡片摘要就是一段标签。
// 这里断言的是**边界**：只剥开头、只剥已知注入标签、剥完为空才算没内容。

#[test]
fn strip_injected_blocks_removes_leading_context_and_keeps_the_question() {
    // 真实形态：system-reminder 包住 craft_mode，用户真正的问题在最后。
    let nested = "<system-reminder data-role=\"user-context\">\n<craft_mode>\nYou are now in Agent mode.\n</craft_mode>\n</system-reminder>\n真正的问题";
    assert_eq!(graph::strip_injected_blocks(nested).trim(), "真正的问题");

    // 两块并列（craft_mode 在 system-reminder 之外）同样要连着剥。
    let sequential = "<system-reminder data-role=\"user-context\">注入</system-reminder>\n<craft_mode>agent</craft_mode>\n真正的问题";
    assert_eq!(
        graph::strip_injected_blocks(sequential).trim(),
        "真正的问题"
    );

    // 前导空白 / 多个空行不影响判定。
    let padded = "\n\n  <system-reminder>注入</system-reminder>\n\n真正的问题";
    assert_eq!(graph::strip_injected_blocks(padded).trim(), "真正的问题");
}

#[test]
fn strip_injected_blocks_never_eats_ordinary_text() {
    // 正文中间的注入标签原样保留：只剥**开头**，不吃正文。
    let middle = "先看这段配置\n<system-reminder>注入</system-reminder>\n然后呢";
    assert_eq!(graph::strip_injected_blocks(middle), middle);

    // 非注入标签（代码块、手打尖括号）不剥。
    assert_eq!(
        graph::strip_injected_blocks("<div>正文</div>"),
        "<div>正文</div>"
    );
    assert_eq!(
        graph::strip_injected_blocks("a < b 且 c > d"),
        "a < b 且 c > d"
    );

    // `*_mode` 标签找不到配对闭合标签时不剥（宁可留着，也不吃掉用户手打的内容）。
    assert_eq!(
        graph::strip_injected_blocks("<craft_mode>用户真的写了这句"),
        "<craft_mode>用户真的写了这句"
    );

    // 空字符串不 panic。
    assert_eq!(graph::strip_injected_blocks(""), "");
}

#[test]
fn strip_injected_blocks_drops_unclosed_system_reminder_as_pure_injection() {
    // 未闭合到文本末尾 = 整条记录都是注入，没有正文可留（摘要路径据此继续往前找）。
    assert_eq!(
        graph::strip_injected_blocks("<system-reminder data-role=\"user-context\">只有注入"),
        ""
    );
    // 闭合标签带空白也认得。
    assert_eq!(
        graph::strip_injected_blocks("<system-reminder>注入</system-reminder >\n正文").trim(),
        "正文"
    );
}

// ---------------------------------------------------------------------------
// 比较口径：列表快照缓存的键必须带组遮蔽指纹（issue #46 / #49，R10-01b）
// ---------------------------------------------------------------------------

/// 一份「0.7.1 风格脏副本」：正文用自己的 id，`_meta.baggage` 残留源 id。
fn dirty_copy_body(own: &str, residue: &str, extra_mention: Option<&str>) -> String {
    let mention = extra_mention
        .map(|id| format!("，见 {id}"))
        .unwrap_or_default();
    let first = format!(
        r#"{{"type":"message","role":"user","sessionId":"{own}","timestamp":1700000000000,"content":[{{"type":"text","text":"第一句{mention}"}}],"_meta":{{"baggage":"buddyId=,codebuddy.session_id={residue},codebuddy.conversation_request_id=0123456789abcdef0123456789abcdef"}}}}"#
    );
    let second = format!(
        r#"{{"type":"message","role":"assistant","sessionId":"{own}","timestamp":1700000001000,"text":"好的"}}"#
    );
    format!("{first}\n{second}\n")
}

fn group_of(id: &str, members: Vec<(&str, &str, MemberState)>) -> LinkGroup {
    LinkGroup {
        id: id.to_string(),
        variant: WbVariant::Cn,
        created_at: 1,
        members: members
            .into_iter()
            .map(|(uid, session_id, state)| LinkMember {
                member_id: format!("m-{uid}"),
                account_id: Some(format!("acc-{uid}")),
                uid: uid.to_string(),
                session_id: session_id.to_string(),
                variant: Some(WbVariant::Cn),
                state,
                linked_at: 1,
                last_synced_at: None,
            })
            .collect(),
        pair_bases: Vec::new(),
    }
}

fn comparable_digests(snapshot: &graph::ListSnapshot) -> Vec<String> {
    match &snapshot.state {
        ContentState::Ready(snapshot) => snapshot.normalized.comparable().to_vec(),
        other => panic!("应可读：{other:?}"),
    }
}

/// 验收 6：换组成员 → 指纹变化 → 列表快照必须重算（不能命中旧口径的缓存）。
#[test]
fn list_snapshot_cache_recomputes_when_group_members_change() {
    let src = "0a1b2c3d-1111-4aaa-8bbb-0123456789ab";
    let copy = "9f8e7d6c-2222-4ccc-9ddd-abcdef012345";
    let third = "5a5a5a5a-3333-4eee-8fff-112233445566";
    let dir = std::env::temp_dir().join(format!(
        "wb_shift_r10_mask_cache_{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("建临时目录");
    let path = dir.join(format!("{copy}.jsonl"));
    // 正文里额外提到第三个成员的 id：集合变了，比较口径的结果也必须跟着变。
    std::fs::write(&path, dirty_copy_body(copy, src, Some(third))).expect("写正文");

    let two = GroupMask::of(&group_of(
        "g-2",
        vec![
            ("uid-a", src, MemberState::Active),
            ("uid-b", copy, MemberState::Active),
        ],
    ));
    let three = GroupMask::of(&group_of(
        "g-3",
        vec![
            ("uid-a", src, MemberState::Active),
            ("uid-b", copy, MemberState::Active),
            ("uid-c", third, MemberState::Active),
        ],
    ));

    let narrow = graph::read_list_snapshot(&path, copy, &two);
    // 同一指纹再读一次：命中缓存，结果一致（缓存本身工作正常）。
    let narrow_again = graph::read_list_snapshot(&path, copy, &two);
    assert_eq!(comparable_digests(&narrow), comparable_digests(&narrow_again));

    // 换组成员（多一个成员）→ 指纹变化 → 必须重算：第三行里的 id 现在也被遮蔽。
    assert_ne!(two.fingerprint(), three.fingerprint());
    let wide = graph::read_list_snapshot(&path, copy, &three);
    assert_ne!(
        comparable_digests(&narrow),
        comparable_digests(&wide),
        "换组成员后必须重算比较口径（缓存键缺指纹就会返回旧结果）"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 验收 6：**只改历史成员状态**（active → superseded）也必须使缓存键变化。
#[test]
fn list_snapshot_cache_key_changes_when_member_state_changes() {
    let src = "0a1b2c3d-1111-4aaa-8bbb-0123456789ab";
    let copy = "9f8e7d6c-2222-4ccc-9ddd-abcdef012345";
    let active = GroupMask::of(&group_of(
        "g-1",
        vec![
            ("uid-a", src, MemberState::Active),
            ("uid-b", copy, MemberState::Active),
        ],
    ));
    let superseded = GroupMask::of(&group_of(
        "g-1",
        vec![
            ("uid-a", src, MemberState::Active),
            ("uid-b", copy, MemberState::Superseded),
        ],
    ));
    // id 集合相同（历史成员仍进集合），但状态不同 → 指纹必须不同：
    // 组矩阵与组摘要与状态有关，缓存键漏掉它就会在「成员刚被替换」时命中旧结论。
    assert_eq!(active.ids(), superseded.ids());
    assert_ne!(active.fingerprint(), superseded.fingerprint());
}

/// 「有成员判不了先后」时组徽标**不可能**是 `latest`：`unknown` 与安全来源互斥。
///
/// issue #62 可见性的一半是「组徽标会不会说谎」。这里用**真实判据**（`decide_sync`，不是
/// 手写 verdict）造矩阵，证明生产路径上的不变式：
/// - 不可读正文的一对成员恒判 `unknown`（`decide_sync` 的首个分支）；
/// - 而 `aggregate_group_state` 只从「对**每一个**活跃成员都判成 Identical / FastForward」
///   的成员里选安全来源；
/// - 所以「有安全来源」⇒ 每个活跃成员都已被判成 `latest` / `behind`，组摘要只会是
///   `behind` 或 `latest`；反过来「有成员判不了」⇒ 没有安全来源 ⇒ 摘要落进
///   `diverge` / `missing` / `unknown`，**不会**被说成「内容一致」。
///
/// 这条用例是给后来者看的护栏：若有人放宽来源选择（例如允许对不可读成员仍选来源），
/// 这里会先红，提醒他同时处理「判不了」的组徽标口径。
#[test]
fn an_unreadable_member_blocks_any_safe_source_so_the_group_is_never_latest() {
    let mut views = vec![
        member_view("a", "account-a", MemberState::Active, ready_content("x")),
        member_view("b", "account-b", MemberState::Active, ready_content("x")),
        member_view(
            "unreadable",
            "account-c",
            MemberState::Active,
            ContentState::Unavailable("正文读取失败".to_string()),
        ),
    ];
    let baseline = session_link::BaselineState::Missing;
    let mut matrix = HashMap::new();
    for source in 0..views.len() {
        for target in 0..views.len() {
            if source == target {
                continue;
            }
            let decision =
                session_link::decide_sync(&views[source].content, &views[target].content, &baseline);
            matrix.insert((source, target), (decision.verdict, decision.reason));
        }
    }
    // 前提：a 与 b 内容一致（它们本可以互为来源），但都读不出 c 的正文。
    assert_eq!(matrix[&(0, 1)].0, SyncVerdict::Identical);
    assert_eq!(matrix[&(0, 2)].0, SyncVerdict::Unknown);
    assert_eq!(matrix[&(1, 2)].0, SyncVerdict::Unknown);

    let active = active_indexes(&views);
    let (safe_source, summary) = aggregate_group_state(&mut views, &active, &matrix);

    assert_eq!(
        safe_source, None,
        "有成员判不了先后时不得声称存在安全来源"
    );
    assert_eq!(
        views[2].version_status, "unknown",
        "读不出正文的副本状态就是 unknown"
    );
    assert_ne!(
        summary, "latest",
        "判不了先后的组绝不能被说成「内容一致」（issue #62 的「它说没事」）"
    );
    assert_eq!(summary, "unknown", "没有分歧也没有缺失时落到「无法确认」");
}

/// 流式事实必须与「整份读取后逆序扫描」给出同样的摘要与预览。
///
/// 这条用例钉住 ISS-01 分层的语义等价：大文件走流式只是为了省内存，展示结果不得变。
#[test]
fn streamed_list_facts_match_full_read_semantics() {
    let dir = std::env::temp_dir().join(format!(
        "wb-shift-stream-facts-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    let path = dir.join("sess.jsonl");
    let body = [
        r#"{"role":"user","content":"第一问"}"#,
        r#"{"role":"assistant","content":"第一答"}"#,
        r#"{"role":"user","content":"<tool_result>raw</tool_result>"}"#,
        r#"{"role":"user","content":"<system-reminder>x</system-reminder>最后一问"}"#,
        r#"{"role":"assistant","content":"最后一答"}"#,
        "",
    ]
    .join("\n");
    std::fs::write(&path, body).expect("写夹具");

    let full = match session_link::read_content_snapshot(&path, "sess") {
        ContentState::Ready(snapshot) => ContentState::Ready(snapshot),
        other => panic!("夹具必须可读，实际 {other:?}"),
    };
    let facts = graph::stream_list_facts(&path).expect("流式事实必须算得出来");

    assert_eq!(facts.excerpt, excerpt_of(&full));
    assert_eq!(facts.preview, content_preview(&full));
    assert_eq!(
        facts.excerpt.as_deref(),
        Some("最后一问"),
        "摘要必须取最近一条干净的用户消息（剥注入块、跳过工具载荷）"
    );
    let texts = facts
        .preview
        .iter()
        .filter_map(|item| item.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>();
    // 预览口径与整份读取逐字一致：`<tool_result>` 这类正文在既有口径里仍会展示，
    // 本用例只保证「流式与整份读取相同」，不改变既有展示规则。
    assert_eq!(
        texts,
        vec!["第一问", "第一答", "raw", "最后一问", "最后一答"]
    );

    let _ = std::fs::remove_dir_all(&dir);
}
