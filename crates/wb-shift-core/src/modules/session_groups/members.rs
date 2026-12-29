//! 成员与分组增删：复制登记、移除成员、删除分组与兼容账号筛选。

use super::*;

/// 本次复制 / 同步专属的备份根：`<工具存储根>/backups/<backup_kind>/<唯一目录>/`。
///
/// **每次操作一个唯一目录**（同 [`crate::modules::backup::new_backup_dir`]）：组内连续给多个
/// 目标成员复制、或同一秒内连点两次「新增关联会话」时，秒级时间戳会撞名；共用目录会让后一次
/// 把前一次的「操作前索引备份」覆盖成中间态，回滚点直接消失。
fn copy_backup_root(paths: &SessionPaths, backup_kind: &str) -> Result<PathBuf, String> {
    crate::modules::backup::new_backup_dir(&paths.backup_root().join(backup_kind))
}

/// 复制报告里**只含旧目录树条目**的副本（保留账号与另外两类清单）。
///
/// 旧登记按工作区目录定位正文，新库条目的 `workspaceHash` 为空，混着传会得到一堆
/// 「复制报告条目缺少会话信息」的假错误——那会让界面显示「已复制但未建立关联」。
fn legacy_only_report(report: &Value) -> Value {
    let mut filtered = report.clone();
    if let Some(items) = report.get("copied").and_then(Value::as_array) {
        let legacy: Vec<Value> = items
            .iter()
            .filter(|item| {
                item.get("workspaceHash")
                    .and_then(Value::as_str)
                    .is_some_and(|hash| !hash.trim().is_empty())
            })
            .cloned()
            .collect();
        filtered["copied"] = Value::Array(legacy);
    }
    filtered
}

/// 解析一条**来源会话**的复制项（新版会话库优先，回退旧目录树）。
///
/// 新版 CodeBuddy IDE 的会话在 `~/.codebuddy/codebuddy.db`（按 `user_id` 归属，正文是与 CLI
/// 共用的 `projects/*.jsonl`），旧 `<数据根>/<uid>/.../history/` 只剩升级前的历史。两处都要认：
/// 只查旧树时，升级后新建的会话在「新增关联会话」里根本选不到（弹窗列表为空）。
///
/// 顺序有意义：新库行带 `store = "db"`，复制时据此走「真复制（生成新 id）」；旧树行为
/// `store = None`，仍走搬目录。
pub(super) fn source_location(
    client: SessionClient,
    spec: SessionStoreSpec,
    root: &Path,
    source_uid: &str,
    session_id: &str,
) -> Result<CopyItem, String> {
    if client == SessionClient::CodebuddyIde {
        match codebuddy_ide_session::read_content(session_id) {
            ContentState::Ready(_) => {
                // 归属必须一致：新库按 `user_id` 分区，勾到别的账号的会话说明列表已过期。
                let owners = codebuddy_ide_session::conversation_account_uids(
                    std::slice::from_ref(&session_id.to_string()),
                );
                return match owners.get(session_id) {
                    Some(uid) if uid == source_uid => Ok(CopyItem {
                        workspace_hash: String::new(),
                        conversation_id: session_id.to_string(),
                        project_key: None,
                        store: Some("db".to_string()),
                    }),
                    Some(_) => Err("来源会话不属于该账号".to_string()),
                    // 归属读不到时不猜：宁可让用户重试，也不能把别人的会话搬过来。
                    None => Err("来源会话归属无法确认".to_string()),
                };
            }
            ContentState::Unavailable(reason) => return Err(reason),
            // 新库里没有：继续试旧目录树（升级前的会话仍在那里）。
            ContentState::Missing => {}
        }
    }
    match vscode_session_sync::session_location_and_content(spec, root, source_uid, session_id) {
        Some(location) if matches!(location.content, ContentState::Ready(_)) => Ok(CopyItem {
            workspace_hash: location.workspace_hash,
            conversation_id: session_id.to_string(),
            project_key: Some(location.project_key),
            store: location.store.map(str::to_string),
        }),
        Some(_) => Err("来源会话内容缺失或无法确认".to_string()),
        None => Err("来源会话索引已不存在".to_string()),
    }
}

/// 插件侧「复制 + 登记」共享段：复制给定会话到目标账号，并登记关联（无现成组则新建关联组）。
///
/// 供 `add_member`（往已有组加成员）与 `copy_linked_sessions`（从零复制并建组）共用；
/// 只做复制与登记，不做运行门禁与收尾——生命周期窗口由调用方负责。
///
/// `spec` 决定复制与登记落在哪棵同构会话树上（VS Code 插件 / JetBrains 插件），
/// 两处都必须用它，否则会「复制到 JetBrains 目录、登记到 VS Code 表」。
///
/// 复制策略沿用 [`vscode_session::VSCODE_COPY`]（一律新 id + 同步写工作区索引备份）：
/// 用户决策「复制一律新 id」对两个插件型客户端一致——复制体必须与源会话区分。
pub(super) fn plugin_copy_and_register(
    spec: SessionStoreSpec,
    root: &Path,
    paths: &SessionPaths,
    variant: WbVariant,
    source_uid: &str,
    target_uid: &str,
    items: &[CopyItem],
) -> Result<(Value, Vec<Value>), String> {
    let backup_root = copy_backup_root(paths, spec.backup_kind)?;
    let report = vscode_session::copy_sessions_in_with(
        spec,
        vscode_session::VSCODE_COPY,
        root,
        &backup_root,
        source_uid,
        target_uid,
        items,
    )?;
    let link_errors =
        vscode_session_sync::register_copied_sessions_in(spec, root, paths, variant, &report);
    Ok((report, link_errors))
}

/// Copy one member into a compatible saved account and register it in the same namespace.
pub fn add_member(
    client: SessionClient,
    scope: Option<WbVariant>,
    group_id: &str,
    source_member_id: &str,
    target_account_id: &str,
    restart: bool,
) -> Result<Value, String> {
    client.validate_scope(scope)?;
    let paths = client.store_paths();
    let accounts = account::load_accounts_at(&account::accounts_file_in(&paths.store_root));
    let target = accounts
        .iter()
        .find(|account| account.get("id").and_then(Value::as_str) == Some(target_account_id))
        .cloned()
        .ok_or_else(|| "目标账号不存在".to_string())?;
    let target_uid = account::get_str(&target, "uid")
        .map(|uid| uid.trim().to_string())
        .filter(|uid| !uid.is_empty())
        .ok_or_else(|| "目标账号缺少 uid".to_string())?;
    validate_target_compatibility(client, scope, &target)?;

    let store = match session_link::load_store(&paths) {
        StoreState::Ready(store) => store,
        StoreState::Missing => return Err("会话关联组不存在".to_string()),
        // 与列表载荷的 `pruneBlocked`、批量清理的 `Err` 共用同一句（单一来源）。
        StoreState::Unavailable(reason) => {
            return Err(super::maintenance::store_unavailable_reason(&reason));
        }
    };
    let group = store
        .groups
        .iter()
        .find(|group| group.id == group_id && group_is_in_scope(client, scope, group))
        .cloned()
        .ok_or_else(|| "会话关联组不存在或不属于当前客户端".to_string())?;
    let source = group
        .members
        .iter()
        .find(|member| member.member_id == source_member_id && member.state == MemberState::Active)
        .cloned()
        .ok_or_else(|| "来源成员已失效，请刷新会话组后重试".to_string())?;
    if source.uid == target_uid {
        return Err("目标账号已是该会话组成员".to_string());
    }
    if group
        .members
        .iter()
        .any(|member| member.uid == target_uid && member.state == MemberState::Active)
    {
        return Ok(
            json!({ "status": "alreadyLinked", "client": client.as_str(), "groupId": group_id, "targetAccountId": target_account_id }),
        );
    }

    match client {
        SessionClient::Workbuddy => {
            let source_acc = account_by_uid(&accounts, &source.uid)
                .ok_or_else(|| "来源账号已不在本机账号库中".to_string())?;
            let report = session::copy_sessions_cross(
                &source_acc,
                &target,
                std::slice::from_ref(&source.session_id),
                false,
            )?;
            let copied = report
                .get("copied")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let linked = report
                .get("alreadyLinked")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            Ok(json!({
                "status": if copied > 0 { "linked" } else if linked > 0 { "alreadyLinked" } else { "failed" },
                "client": client.as_str(),
                "groupId": group_id,
                "report": report,
            }))
        }
        SessionClient::CodebuddyIde | SessionClient::VscodeExt | SessionClient::Jetbrains => {
            let variant = scope.unwrap_or_else(|| account::variant_of(&target));
            let _operation_lock = session_link::try_acquire_client_ops_lock(&paths)?;
            // Recheck under the operation lock: the underlying IDE/plugin copy kernels are not idempotent.
            let current = match session_link::load_store(&paths) {
                StoreState::Ready(store) => store,
                StoreState::Missing => return Err("会话关联组不存在".to_string()),
                StoreState::Unavailable(reason) => {
                    return Err(super::maintenance::store_unavailable_reason(&reason))
                }
            };
            let current_group = current
                .groups
                .iter()
                .find(|candidate| {
                    candidate.id == group_id && group_is_in_scope(client, scope, candidate)
                })
                .ok_or_else(|| "会话关联组已变化，请刷新后重试".to_string())?;
            if current_group
                .members
                .iter()
                .any(|member| member.uid == target_uid && member.state == MemberState::Active)
            {
                return Ok(
                    json!({ "status": "alreadyLinked", "client": client.as_str(), "groupId": group_id, "targetAccountId": target_account_id }),
                );
            }
            if client == SessionClient::CodebuddyIde {
                let flavor = ide_flavor(variant);
                if flavor.is_running() {
                    return Err(
                        "检测到 CodeBuddy IDE 正在运行，请先完全退出后再添加关联账号。".to_string(),
                    );
                }
            }
            let root = client
                .data_root()
                .ok_or_else(|| "未找到客户端会话数据目录".to_string())?;
            let spec = client
                .store_spec()
                .ok_or_else(|| "客户端数据仓不可用".to_string())?;
            let item = source_location(client, spec, &root, &source.uid, &source.session_id)?;
            // 校验（含来源内容）全部完成后，插件侧才打开编辑器生命周期窗口：为注定失败的请求关编辑器是无谓的。
            let guard = prepare_editor_window(client, restart, true, &[target_uid.as_str()])?;
            let result = (|| -> Result<Value, String> {
                let (report, link_errors) = match client {
                    SessionClient::CodebuddyIde => {
                        let backup_root = copy_backup_root(&paths, spec.backup_kind)?;
                        // 先记下存储类型：`item` 随后被移进复制调用。
                        let is_db = item.store.as_deref() == Some("db");
                        let report = codebuddy_ide_session::copy_codebuddy_ide_sessions_in(
                            &root,
                            &backup_root,
                            &source.uid,
                            &target_uid,
                            &[item],
                        )?;
                        let link_errors = if is_db {
                            // 新库条目：正文在会话库里，旧登记按工作区目录找不到它。
                            codebuddy_ide_session_sync::register_copied_in_db(
                                &paths, variant, &report,
                            )
                        } else {
                            codebuddy_ide_session_sync::register_copied_sessions(
                                &root, &paths, variant, &report,
                            )
                        };
                        (report, link_errors)
                    }
                    SessionClient::VscodeExt | SessionClient::Jetbrains => {
                        plugin_copy_and_register(
                            spec,
                            &root,
                            &paths,
                            variant,
                            &source.uid,
                            &target_uid,
                            &[item],
                        )?
                    }
                    SessionClient::Workbuddy => unreachable!(),
                };
                let copied = report
                    .get("copied")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                if copied == 0 {
                    return Ok(
                        json!({ "status": "failed", "client": client.as_str(), "groupId": group_id, "report": report }),
                    );
                }
                if !link_errors.is_empty() {
                    return Ok(json!({
                        "status": "copiedUnlinked",
                        "client": client.as_str(),
                        "groupId": group_id,
                        "report": report,
                        "linkErrors": link_errors,
                    }));
                }
                Ok(
                    json!({ "status": "linked", "client": client.as_str(), "groupId": group_id, "report": report, "linkErrors": [] }),
                )
            })();
            settle_editor_window(guard, result)
        }
    }
}

/// 编辑器 / IDE 客户端：把来源账号的勾选会话复制到目标账号并登记关联（无现成组则新建关联组）。
///
/// 三个客户端（VS Code 插件、JetBrains 插件、CodeBuddy IDE）共用「复制 + 登记」内核，差别只有
/// 数据仓规格与关联命名空间；WorkBuddy 走 `session::copy_sessions_cross`（会话管理页的来源 /
/// 目标账号视图），本入口对它一律拒绝。
///
/// `scope` 只有 CodeBuddy IDE 需要：档位决定运行态判定（关哪个 IDE）与关联组的 `variant`
/// （两个 IDE 共用同一棵会话树，但关联组按档位隔离）。插件侧的存储与地区无关，`scope` 必须为空
/// （见 [`SessionClient::validate_scope`]），`variant` 只作关联组标记，取目标账号自身。
///
/// 运行门禁与「确认后关闭重开」沿用插件侧统一生命周期：全部校验通过后才关闭宿主，失败路径尽力开回。
pub fn copy_linked_sessions(
    client: SessionClient,
    scope: Option<WbVariant>,
    source_account_id: &str,
    target_account_id: &str,
    session_ids: &[String],
    restart: bool,
) -> Result<Value, String> {
    if client == SessionClient::Workbuddy {
        return Err("当前客户端暂不支持新增关联会话".to_string());
    }
    // CodeBuddy IDE 缺档位在此拒绝（`cn` / `ai` 决定复制进哪个关联命名空间）。
    client.validate_scope(scope)?;
    if session_ids.is_empty() {
        return Err("缺少要复制的会话".to_string());
    }
    let paths = client.store_paths();
    let accounts = account::load_accounts_at(&account::accounts_file_in(&paths.store_root));
    let source = accounts
        .iter()
        .find(|item| account::get_str(item, "id").as_deref() == Some(source_account_id))
        .cloned()
        .ok_or_else(|| "来源账号不存在".to_string())?;
    let target = accounts
        .iter()
        .find(|item| account::get_str(item, "id").as_deref() == Some(target_account_id))
        .cloned()
        .ok_or_else(|| "目标账号不存在".to_string())?;
    let source_uid = account::get_str(&source, "uid")
        .map(|uid| uid.trim().to_string())
        .filter(|uid| !uid.is_empty())
        .ok_or_else(|| "来源账号缺少 uid".to_string())?;
    let target_uid = account::get_str(&target, "uid")
        .map(|uid| uid.trim().to_string())
        .filter(|uid| !uid.is_empty())
        .ok_or_else(|| "目标账号缺少 uid".to_string())?;
    if !vscode_session::is_safe_uid(&target_uid) {
        return Err("目标账号 uid 非法，拒绝写入".to_string());
    }
    if source_uid == target_uid {
        return Err("来源账号与目标账号相同，无需复制会话".to_string());
    }
    // CodeBuddy IDE 的档位由调用方显式给出（`validate_scope` 已保证非空）；插件侧取目标账号自身。
    let variant = scope.unwrap_or_else(|| account::variant_of(&target));
    if client == SessionClient::CodebuddyIde {
        // 目标账号必须与当前 IDE 档位一致：登记到别的档位会让新组只在另一个档位的列表里出现。
        // 位置在数据根解析之前：档位不匹配是纯参数错误，不该先被「未找到数据目录」盖住。
        validate_target_compatibility(client, scope, &target)?;
    }
    let root = client
        .data_root()
        .ok_or_else(|| missing_data_root_reason(client))?;
    let spec = client
        .store_spec()
        .ok_or_else(|| "客户端数据仓不可用".to_string())?;
    // 逐条校验来源内容：无内容 / 索引缺失的跳过并如实报告；全部无效才拒绝
    // （不为注定失败的请求关编辑器）。
    let mut items = Vec::with_capacity(session_ids.len());
    let mut skipped: Vec<Value> = Vec::new();
    for session_id in session_ids {
        match source_location(client, spec, &root, &source_uid, session_id) {
            Ok(item) => items.push(item),
            Err(reason) => skipped.push(json!({ "id": session_id, "error": reason })),
        }
    }
    if items.is_empty() {
        return Err("勾选的会话都没有可复制的内容".to_string());
    }
    let _operation_lock = session_link::try_acquire_client_ops_lock(&paths)?;
    // CodeBuddy IDE 没有「关闭并重开」生命周期（`prepare_editor_window` 对它返回 `None`）：
    // 运行中的 IDE 会把内存态写回磁盘，覆盖刚复制的会话，因此直接拒绝并说明原因，
    // 不做「假装写入」（与 `add_member` / `run_pair_sync` 同一口径）。
    if client == SessionClient::CodebuddyIde && ide_flavor(variant).is_running() {
        return Err(CODEBUDDY_IDE_ADD_LINKED_RUNNING_HINT.to_string());
    }
    let guard = prepare_editor_window(client, restart, true, &[target_uid.as_str()])?;
    let result = (|| -> Result<Value, String> {
        let (report, link_errors) = match client {
            SessionClient::CodebuddyIde => {
                // 与 `add_member` 同一条链路：复制内核 + 关联命名空间固定 `for_codebuddy_ide`。
                let backup_root = copy_backup_root(&paths, spec.backup_kind)?;
                let report = codebuddy_ide_session::copy_codebuddy_ide_sessions_in(
                    &root,
                    &backup_root,
                    &source_uid,
                    &target_uid,
                    &items,
                )?;
                // 一次复制可能同时含旧格式与新库条目：两套登记各认自己那部分，失败原因合并上报。
                // 旧内核的登记按「工作区目录树」定位正文（要求 32 位 `workspaceHash` 与目录存在），
                // 因此只把带 `workspaceHash` 的条目交给它——否则新库条目会被它当成「缺少会话信息」。
                let legacy_report = legacy_only_report(&report);
                let mut link_errors = codebuddy_ide_session_sync::register_copied_sessions(
                    &root,
                    &paths,
                    variant,
                    &legacy_report,
                );
                link_errors.extend(codebuddy_ide_session_sync::register_copied_in_db(
                    &paths, variant, &report,
                ));
                (report, link_errors)
            }
            SessionClient::VscodeExt | SessionClient::Jetbrains => plugin_copy_and_register(
                spec,
                &root,
                &paths,
                variant,
                &source_uid,
                &target_uid,
                &items,
            )?,
            SessionClient::Workbuddy => unreachable!("WorkBuddy 已在入口处拒绝"),
        };
        let copied = report
            .get("copied")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if copied == 0 {
            return Ok(json!({
                "status": "failed",
                "client": client.as_str(),
                "report": report,
                "skipped": skipped,
            }));
        }
        if !link_errors.is_empty() {
            return Ok(json!({
                "status": "copiedUnlinked",
                "client": client.as_str(),
                "report": report,
                "linkErrors": link_errors,
                "skipped": skipped,
            }));
        }
        Ok(json!({
            "status": "linked",
            "client": client.as_str(),
            "report": report,
            "linkErrors": [],
            "skipped": skipped,
        }))
    })();
    settle_editor_window(guard, result)
}

/// Remove one member from a group, keeping the account's session content untouched.
///
/// Group-management data only: no client kernel runs and no session file is written. Pair
/// baselines that reference the member are dropped together with it (`validate_store` requires
/// pair references to stay inside the group); a group left without members is deleted.
pub fn remove_member(
    client: SessionClient,
    scope: Option<WbVariant>,
    group_id: &str,
    member_id: &str,
) -> Result<Value, String> {
    client.validate_scope(scope)?;
    let paths = client.store_paths();
    // 单次存储锁内完成读改写：失败不写盘、不推进 revision（`with_link_store_write` 契约）。
    let (group_removed, remaining) = session_link::with_link_store_write(&paths, |store| {
        remove_member_in(store, client, scope, group_id, member_id)
    })?;
    Ok(json!({
        "status": if group_removed { "groupRemoved" } else { "removed" },
        "client": client.as_str(),
        "groupId": group_id,
        "memberId": member_id,
        "remaining": remaining,
    }))
}

/// [`remove_member`] 的纯变更部分：与存储 IO 分离，便于用固定夹具覆盖不变量。
pub(super) fn remove_member_in(
    store: &mut crate::modules::session_link::LinkStore,
    client: SessionClient,
    scope: Option<WbVariant>,
    group_id: &str,
    member_id: &str,
) -> Result<(bool, usize), String> {
    let group = store
        .groups
        .iter_mut()
        .find(|group| group.id == group_id && group_is_in_scope(client, scope, group))
        .ok_or_else(|| "会话关联组不存在或不属于当前客户端".to_string())?;
    if !group
        .members
        .iter()
        .any(|member| member.member_id == member_id)
    {
        return Err("成员不存在，请刷新后重试".to_string());
    }
    group.members.retain(|member| member.member_id != member_id);
    group
        .pair_bases
        .retain(|pair| !pair.member_ids.iter().any(|id| id == member_id));
    let remaining = group.members.len();
    let group_removed = remaining == 0;
    if group_removed {
        store.groups.retain(|group| group.id != group_id);
    }
    Ok((group_removed, remaining))
}

/// 删除整个会话组：组内所有成员一起解除关联，只解除管理关系，不删除账号内的会话内容。
pub fn delete_group(
    client: SessionClient,
    scope: Option<WbVariant>,
    group_id: &str,
) -> Result<Value, String> {
    client.validate_scope(scope)?;
    let paths = client.store_paths();
    // 单次存储锁内完成读改写：失败不写盘、不推进 revision（`with_link_store_write` 契约）。
    let removed = session_link::with_link_store_write(&paths, |store| {
        delete_group_in(store, client, scope, group_id)
    })?;
    Ok(json!({
        "status": "groupRemoved",
        "client": client.as_str(),
        "groupId": group_id,
        "removed": removed,
    }))
}

/// [`delete_group`] 的纯变更部分：与存储 IO 分离，便于用固定夹具覆盖不变量。
pub(super) fn delete_group_in(
    store: &mut crate::modules::session_link::LinkStore,
    client: SessionClient,
    scope: Option<WbVariant>,
    group_id: &str,
) -> Result<usize, String> {
    let removed = store
        .groups
        .iter()
        .find(|group| group.id == group_id && group_is_in_scope(client, scope, group))
        .map(|group| group.members.len())
        .ok_or_else(|| "会话关联组不存在或不属于当前客户端".to_string())?;
    store.groups.retain(|group| group.id != group_id);
    Ok(removed)
}

/// 批量删除关联组的回报（只含 id 与计数，不在这里拼装 JSON 之外的业务语义）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeleteGroupsOutcome {
    /// 真正被移除的组 id（按请求顺序，重复 id 只算一次）。
    pub deleted: Vec<String>,
    /// 未知 / 已不属于当前客户端的 id：不报错，如实回报。
    pub not_found: Vec<String>,
    /// 被删除组内的成员总数（只用于回报「共解除多少账号的关联」）。
    pub removed_members: usize,
}

impl DeleteGroupsOutcome {
    /// 两个宿主共用的响应形状：桌面端 `invoke` 与 WebUI 的 `fetch` 必须逐字相同。
    pub fn report(self, client: SessionClient) -> Value {
        json!({
            "status": "groupsRemoved",
            "client": client.as_str(),
            "deleted": self.deleted,
            "notFound": self.not_found,
            "removed": self.removed_members,
        })
    }
}

/// 批量删除关联组：整批**一次**存储锁、**一次**写盘。
///
/// 为什么要批量（issue #54）：50 多个组逐个删 = 50 次「读表 + 校验 + 写盘」，每次都要重写
/// 整份关联主表，前端还要重拉一次列表。这里照 `prune_dead_groups` 的写法把循环放进
/// **同一个** [`session_link::with_link_store_write`]：组 id 之间没有依赖，失败面只剩
/// 「这个 id 不存在」，所以中途既不需要重新读表，也不能再取一次锁 / 再写一次盘。
///
/// 语义与单个 [`delete_group`] 完全一致：**只**从关联表里移除整组，不删除任何会话文件、
/// 不写回收站；`pair_bases` 随组一起消失（`validate_store` 要求成员对引用不越组）。
///
/// 未知 id 不算错误（并发删除、切了客户端都会造成）：进 `not_found` 并继续删剩下的——
/// 否则用户一次选了 50 个组，其中任何一个在别处被删掉就整批失败。
pub fn delete_groups(
    client: SessionClient,
    scope: Option<WbVariant>,
    group_ids: &[String],
) -> Result<DeleteGroupsOutcome, String> {
    client.validate_scope(scope)?;
    delete_groups_at(&client.store_paths(), client, scope, group_ids)
}

/// [`delete_groups`] 的可注入版本：显式传入关联存储路径，便于用夹具断言「只写一次盘」。
pub(super) fn delete_groups_at(
    paths: &SessionPaths,
    client: SessionClient,
    scope: Option<WbVariant>,
    group_ids: &[String],
) -> Result<DeleteGroupsOutcome, String> {
    // 没选任何组：不取锁、不写盘、不推进 revision（`with_link_store_write` 恒定写回）。
    if group_ids.is_empty() {
        return Ok(DeleteGroupsOutcome::default());
    }
    // 去重但保持请求顺序：同一个 id 提交两次只算一次命中，`deleted` 里不重复。
    let mut seen = HashSet::new();
    let unique: Vec<&str> = group_ids
        .iter()
        .map(String::as_str)
        .filter(|id| seen.insert(*id))
        .collect();
    // 单次存储锁内完成「重读 → 逐组删 → 校验 → 落盘」：失败不写盘、不推进 revision。
    session_link::with_link_store_write(paths, |store| {
        let mut outcome = DeleteGroupsOutcome {
            deleted: Vec::with_capacity(unique.len()),
            not_found: Vec::new(),
            removed_members: 0,
        };
        for id in unique {
            match delete_group_in(store, client, scope, id) {
                Ok(members) => {
                    outcome.removed_members = outcome.removed_members.saturating_add(members);
                    outcome.deleted.push(id.to_string());
                }
                // `delete_group_in` 唯一的错误就是「不存在或不属于当前客户端」。
                Err(_) => outcome.not_found.push(id.to_string()),
            }
        }
        Ok(outcome)
    })
}

/// 列出某账号在指定客户端下的可复制会话（四个宿主共用同一份实现）。
///
/// 四个客户端的数据来源完全不同（数据库 / VS Code 插件仓 / CodeBuddy IDE 仓 / JetBrains
/// 插件仓），但形状一致：`{ sourceUid, sessions: [...], skipped, dataRoot }`。三个同构客户端
/// 的会话文件都按数据根解析，`dataRoot` 为 `null` 表示未找到数据目录（据此区分
/// 「未找到数据目录」与「该账号无会话」）。
pub fn list_account_sessions(client: SessionClient, account: &Value) -> Result<Value, String> {
    let uid = account::get_str(account, "uid")
        .map(|uid| uid.trim().to_string())
        .filter(|uid| !uid.is_empty())
        .ok_or_else(|| "账号缺少 uid".to_string())?;
    match client {
        SessionClient::Workbuddy => Ok(session::list_sessions_for_account(account)),
        // 两个 IDE 共用同一棵会话树，按 uid 定位即可，不需要档位。
        SessionClient::CodebuddyIde => Ok(codebuddy_ide_session::list_codebuddy_ide_sessions(&uid)),
        SessionClient::VscodeExt => Ok(vscode_session::list_vscode_sessions(&uid)),
        SessionClient::Jetbrains => {
            let root = client
                .data_root()
                .ok_or_else(|| missing_data_root_reason(client))?;
            Ok(vscode_session::list_sessions_in_store(
                JETBRAINS_STORE,
                &root,
                &uid,
            ))
        }
    }
}

/// 会话数据根解析失败时的文案：指名「去打开 / 登录哪个客户端」，否则用户只会看到一句无解的话。
pub(super) fn missing_data_root_reason(client: SessionClient) -> String {
    match client {
        SessionClient::Workbuddy => "未找到 WorkBuddy 数据库目录".to_string(),
        SessionClient::CodebuddyIde => {
            "未找到 CodeBuddy IDE 的会话数据目录：请先打开 CodeBuddy IDE 并登录一次后重试。"
                .to_string()
        }
        SessionClient::VscodeExt => "未找到 VS Code CodeBuddy 插件数据目录".to_string(),
        SessionClient::Jetbrains => "未找到 JetBrains CodeBuddy 插件的会话数据目录".to_string(),
    }
}

pub(super) fn compatible_accounts(
    client: SessionClient,
    scope: Option<WbVariant>,
    group: &LinkGroup,
    accounts: &[Value],
) -> Vec<Value> {
    accounts
        .iter()
        .filter(|target| {
            let Some(uid) = account::get_str(target, "uid") else {
                return false;
            };
            if group
                .members
                .iter()
                .any(|member| member.uid == uid && member.state == MemberState::Active)
            {
                return false;
            }
            validate_target_compatibility(client, scope, target).is_ok()
                && (client == SessionClient::Workbuddy || vscode_session::is_safe_uid(&uid))
        })
        .map(account::account_meta)
        .collect()
}
