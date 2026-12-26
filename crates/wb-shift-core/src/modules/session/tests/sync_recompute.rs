// ---------------------------------------------------------------------------
// 执行前「仅来源变动」自动重算（R10-01c，issue #49 的下半句）
// ---------------------------------------------------------------------------
//
// 背景：用户点「以此为准」强制同步，仍然被跳过。第二条路径是**来源就是正在聊的那个
// 会话**——预览到确认之间它又追加了几条，`verify_preview` 失配 → 直接 `Skipped`，
// toast「有关联会话没有同步（已跳过）」。目标与基线都没变时这种失配不是冲突，重算一次
// 就能继续（`plan_sync_selection` 的 `source_only_content_drift` 分支）。
//
// 四条用例对应任务书的四种场景：
//   1. 只来源追加 3 条 → 成功，目标内容等于最新来源；
//   2. 两侧都追加 → 仍然跳过，文案写明两侧都变了；
//   3. 来源变了、重算后判定不再允许该 mode → 仍然跳过；
//   4. 重算之后仍然失配 → 走原跳过，且**只重读一次**（真实读取计数 +2 侧 ×2 次）。

/// 与 `plan_outcome` 同一路输入，但允许在两次读取之间改动文件。
///
/// 生产路径没有这个夹缝（`plan_sync_selection` 传空闭包）；用例靠它复现「重算那一刻
/// 目标也变了」这种原本只能靠真实竞态撞上的时序。
fn plan_outcome_between_reads(
    env: &Env,
    group_id: &str,
    token: &str,
    mode: SyncMode,
    between_reads: impl FnOnce(),
) -> SyncItemOutcome {
    let paths = env.paths();
    let store = env.store();
    let pending: Vec<Operation> = Vec::new();
    let context = SyncContext {
        paths: &paths,
        variant: WbVariant::Cn,
        source_paths: &paths,
        source_variant: WbVariant::Cn,
        source_uid: "uid-a",
        source_account_id: None,
        target_uid: "uid-b",
        target_account_id: None,
        pending: &pending,
    };
    plan_sync_selection_with_hook(
        &context,
        Some(&store),
        &SyncSelection {
            group_id: group_id.to_string(),
            preview_token: token.to_string(),
            mode,
        },
        false,
        between_reads,
    )
}

/// 造一个「已预览为 fastForward」的现场：A→B 复制后来源追加 3 条，然后预览。
///
/// 返回 (groupId, 预览凭据, 目标会话 id)；预览之后调用方可以再改文件，模拟竞态。
fn previewed_fast_forward(env: &Env) -> (String, String, String) {
    let report = copy(env, "uid-b", &["sess-1"]);
    let target_id = env.first_copy_id(&report);
    append_records(&env.body_path("sess-1"), "sess-1", 0, 3);

    let item = preview(env, "uid-b")["groups"][0].clone();
    assert_eq!(item["verdict"], "fastForward", "{item}");
    assert_eq!(item["recordCount"]["source"], 5, "前提：预览时来源 5 条");
    (
        item["groupId"].as_str().unwrap().to_string(),
        item["previewToken"].as_str().unwrap().to_string(),
        target_id,
    )
}

/// 读回两侧归一化内容（判定口径），供用例断言记录数与逐行摘要。
fn ready_content_pair(env: &Env, source_id: &str, target_id: &str) -> (NormalizedContent, NormalizedContent) {
    let sides = [
        member_content_state(&env.paths(), source_id),
        member_content_state(&env.paths(), target_id),
    ];
    let [ContentState::Ready(source), ContentState::Ready(target)] = sides else {
        panic!("两侧正文都应可验证：{sides:?}");
    };
    (source.normalized, target.normalized)
}

/// 场景 1：预览后、执行前向来源追加 3 条 → 不再跳过，目标内容等于最新来源。
#[test]
fn recompute_succeeds_when_only_source_appended_after_preview() {
    let env = ready_env("recompute-source-only");
    let (group_id, token, target_id) = previewed_fast_forward(&env);
    // 预览之后来源又追加 3 条（用户还在那个会话里聊）。
    append_records(&env.body_path("sess-1"), "sess-1", 3, 3);

    let report = sync(
        &env,
        "uid-b",
        &[selection(&group_id, &token, SyncMode::FastForward)],
    );
    assert!(report["errors"].as_array().unwrap().is_empty(), "{report}");
    assert!(
        report["skipped"].as_array().unwrap().is_empty(),
        "仅来源变动不得再被跳过：{report}"
    );
    assert_eq!(report["synced"].as_array().unwrap().len(), 1, "{report}");

    // 标注：报告里能直接看出这次用了最新内容。
    let item = &report["synced"][0];
    let message = item["message"].as_str().unwrap();
    assert!(
        message.starts_with("已按最新内容重算（来源新增 3 条）"),
        "报告必须标注已重算、并给出新增条数：{message}"
    );
    assert_eq!(item["recordCount"]["source"], 8, "{report}");
    assert_eq!(item["recordCount"]["target"], 8, "{report}");

    // 目标内容等于**最新**来源（逐字节），记录数与逐行摘要都对得上。
    assert_eq!(
        std::fs::read_to_string(env.body_path(&target_id)).unwrap(),
        incoming_text(&env, "sess-1", &target_id)
    );
    let (source, target) = ready_content_pair(&env, "sess-1", &target_id);
    assert_eq!(source.record_count, 8, "来源应为 2 + 3 + 3 条");
    assert_eq!(target.record_count, source.record_count);
    assert_eq!(target.line_digests, source.line_digests, "逐行摘要必须一致");
    // 配对基线已推进到最新内容：再预览一次应是「一致」。
    let after = preview(&env, "uid-b");
    assert_eq!(after["groups"][0]["verdict"], "identical", "{after}");
}

/// 场景 2：预览后**两侧都**追加 → 仍然跳过，文案写明两侧都变了。
#[test]
fn recompute_skips_when_target_also_changed() {
    let env = ready_env("recompute-both-sides");
    let (group_id, token, target_id) = previewed_fast_forward(&env);
    append_records(&env.body_path("sess-1"), "sess-1", 3, 3);
    append_records(&env.body_path(&target_id), &target_id, 0, 1);
    let target_body_before = std::fs::read_to_string(env.body_path(&target_id)).unwrap();

    let report = sync(
        &env,
        "uid-b",
        &[selection(&group_id, &token, SyncMode::FastForward)],
    );
    assert!(report["synced"].as_array().unwrap().is_empty(), "{report}");
    assert!(report["errors"].as_array().unwrap().is_empty(), "{report}");
    let skipped = &report["skipped"][0];
    assert_eq!(skipped["reasonCode"], REASON_PREVIEW_STALE, "{report}");
    let message = skipped["message"].as_str().unwrap();
    assert!(
        message.contains("来源账号的内容已变化") && message.contains("目标账号的内容已变化"),
        "文案必须写明两侧都变了：{message}"
    );
    assert!(
        message.contains("来源刚追加了 3 条，请重新检查"),
        "文案必须给出来源新增条数：{message}"
    );
    // 跳过不写入。
    assert_eq!(
        std::fs::read_to_string(env.body_path(&target_id)).unwrap(),
        target_body_before
    );
}

/// 场景 3：来源变了、但重算后的判定不再允许用户请求的 mode → 仍然跳过。
///
/// 构造：预览后把来源**改写**（条数不变、内容变了），目标与基线都没动 —— 失配仍只来自
/// 来源侧，但目标已不再是来源的有序前缀，重算后判定从 fastForward 掉到 diverge，
/// 按 fastForward 授权的那次点击必须失效。
#[test]
fn recompute_skips_when_fresh_verdict_no_longer_allows_mode() {
    let env = ready_env("recompute-verdict-changed");
    let (group_id, token, target_id) = previewed_fast_forward(&env);
    let source_path = env.body_path("sess-1");
    let rewritten = std::fs::read_to_string(&source_path)
        .unwrap()
        .replace("\"text\":\"你好\"", "\"text\":\"你好（改写）\"");
    std::fs::write(&source_path, rewritten).unwrap();
    let target_body_before = std::fs::read_to_string(env.body_path(&target_id)).unwrap();

    // 前提：重算后的判定确实不再允许 fastForward。
    let after = preview(&env, "uid-b");
    assert_eq!(after["groups"][0]["verdict"], "diverge", "{after}");

    let report = sync(
        &env,
        "uid-b",
        &[selection(&group_id, &token, SyncMode::FastForward)],
    );
    assert!(report["synced"].as_array().unwrap().is_empty(), "{report}");
    let skipped = &report["skipped"][0];
    assert_eq!(skipped["reasonCode"], REASON_PREVIEW_STALE, "{report}");
    let message = skipped["message"].as_str().unwrap();
    assert!(
        message.contains("重算后该组判定为 diverge"),
        "跳过文案必须说明重算后的判定：{message}"
    );
    assert!(
        message.contains("不再允许以 fastForward 模式同步") && message.contains("请重新检查"),
        "{message}"
    );
    assert_eq!(
        std::fs::read_to_string(env.body_path(&target_id)).unwrap(),
        target_body_before
    );
}

/// 场景 4：重算之后仍然失配（重算那一刻目标也变了）→ 走原跳过路径，且只重读一次。
///
/// 「只重读一次」用真实读取计数钉死：一次完整核对读两侧（+2），重算再读两侧（+2），
/// 合计 +4；再来一轮就会是 +6，用例即失败。
#[test]
fn recompute_reads_twice_at_most_then_falls_back_to_skip() {
    let env = ready_env("recompute-still-stale");
    let (group_id, token, target_id) = previewed_fast_forward(&env);
    append_records(&env.body_path("sess-1"), "sess-1", 3, 3);
    let target_body_before = std::fs::read_to_string(env.body_path(&target_id)).unwrap();

    let reads_before = session_link::real_read_count();
    let outcome = plan_outcome_between_reads(&env, &group_id, &token, SyncMode::FastForward, || {
        // 重算将要发生的那一刻，目标也被改了（真实竞态：另一个账号在那头继续聊）。
        append_records(&env.body_path(&target_id), &target_id, 0, 1);
    });
    let reads = session_link::real_read_count() - reads_before;
    assert_eq!(reads, 4, "核对一次 + 重算一次 = 两侧各读两次，不得再重试");

    let (reason, message) = skipped_parts(outcome);
    assert_eq!(reason, REASON_PREVIEW_STALE);
    assert!(
        message.contains("来源账号的内容已变化") && message.contains("目标账号的内容已变化"),
        "重算后仍失配必须写明两侧：{message}"
    );
    // 跳过不写入；目标保留用例自己追加的那 1 条，而不是来源内容。
    let after = std::fs::read_to_string(env.body_path(&target_id)).unwrap();
    assert_ne!(after, target_body_before);
    assert_ne!(after, incoming_text(&env, "sess-1", &target_id));
}

/// 来源会话状态翻转（正在聊的会话 `completed → working`）不该让正文同步判成
/// 「归档状态已变化」过期（#111）；正文照常写入，目标状态保持原值。
#[test]
fn active_source_status_flip_does_not_stale_content_sync() {
    let env = ready_env_with_status("recompute-status-flip");
    let (group_id, token, target_id) = previewed_fast_forward(&env);
    env.set_status("sess-1", "working");
    let target_status_before = env.status_of(&target_id);

    let report = sync(
        &env,
        "uid-b",
        &[selection(&group_id, &token, SyncMode::FastForward)],
    );
    assert!(report["errors"].as_array().unwrap().is_empty(), "{report}");
    assert!(
        report["skipped"].as_array().unwrap().is_empty(),
        "来源 status 翻转不得让正文同步过期：{report}"
    );
    assert_eq!(report["synced"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(
        std::fs::read_to_string(env.body_path(&target_id)).unwrap(),
        incoming_text(&env, "sess-1", &target_id)
    );
    assert_eq!(
        env.status_of(&target_id),
        target_status_before,
        "正文同步不得改目标会话状态"
    );
}

/// 状态翻转与来源追加同时发生时，仍走「仅来源内容变化」重算路径，不因 status 失配被拦。
#[test]
fn active_source_status_flip_with_append_still_recomputes() {
    let env = ready_env_with_status("recompute-status-flip-append");
    let (group_id, token, target_id) = previewed_fast_forward(&env);
    append_records(&env.body_path("sess-1"), "sess-1", 3, 2);
    env.set_status("sess-1", "working");

    let report = sync(
        &env,
        "uid-b",
        &[selection(&group_id, &token, SyncMode::FastForward)],
    );
    assert!(report["errors"].as_array().unwrap().is_empty(), "{report}");
    assert_eq!(report["synced"].as_array().unwrap().len(), 1, "{report}");
    let message = report["synced"][0]["message"].as_str().unwrap();
    assert!(
        message.starts_with("已按最新内容重算（来源新增 2 条）"),
        "{message}"
    );
    assert_eq!(
        std::fs::read_to_string(env.body_path(&target_id)).unwrap(),
        incoming_text(&env, "sess-1", &target_id)
    );
}

/// 已授权归档（凭据 `archive_action=Some`）或 `StatusOnly` 模式仍严格比对会话状态：
/// 预览后来源状态变化必须跳过，不得把状态同步写出去。
#[test]
fn authorized_archive_still_rejects_status_drift() {
    // ① StatusOnly 模式：预览快照是「来源 archived / 目标 completed」，之后来源变 working。
    let env = ready_env_with_status("status-drift-status-only");
    let (group_id, token, target_id) = archive_scene(&env, "completed");
    env.set_status("sess-1", "working");
    let report = sync(
        &env,
        "uid-b",
        &[selection(&group_id, &token, SyncMode::StatusOnly)],
    );
    assert!(report["synced"].as_array().unwrap().is_empty(), "{report}");
    let skipped = &report["skipped"][0];
    assert_eq!(skipped["reasonCode"], REASON_PREVIEW_STALE, "{report}");
    let message = skipped["message"].as_str().unwrap();
    assert!(
        message.contains("会话的归档状态已变化"),
        "StatusOnly 仍须严格拦状态漂移：{message}"
    );
    assert_eq!(env.status_of(&target_id).as_deref(), Some("completed"));

    // ② 正文模式但凭据已授权归档：同样不得放宽状态比对。
    let env = ready_env_with_status("status-drift-ff-archive");
    let (group_id, token, target_id) = fast_forward_archive_scene(&env, "completed");
    env.set_status("sess-1", "working");
    let report = sync(
        &env,
        "uid-b",
        &[selection(&group_id, &token, SyncMode::FastForward)],
    );
    assert!(report["synced"].as_array().unwrap().is_empty(), "{report}");
    let skipped = &report["skipped"][0];
    assert_eq!(skipped["reasonCode"], REASON_PREVIEW_STALE, "{report}");
    let message = skipped["message"].as_str().unwrap();
    assert!(
        message.contains("会话的归档状态已变化"),
        "archive_action=Some 仍须严格拦状态漂移：{message}"
    );
    assert_eq!(env.status_of(&target_id).as_deref(), Some("completed"));
}
