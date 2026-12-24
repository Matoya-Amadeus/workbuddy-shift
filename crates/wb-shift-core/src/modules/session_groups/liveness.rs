//! 插件 / IDE 侧的**关联组存活判定**：管理页列表与批量清理共用同一份结论与同一份原因。
//!
//! 「会话还在不在」只有一个判定点（`vscode_session_sync::liveness`：索引命中**或**会话目录
//! 存在即存活），外加一条**新库证据**：库里有这一行也算存活（升级后的会话根本不在索引里，
//! 见 [`DbMemberLiveness`]）。这里负责三件事：
//!
//! 1. 把会话级结论汇总成组级结论（[`GroupLiveness`]）；
//! 2. 按账号缓存工作区扫描（[`LivenessJudge`]）——管理页一次可能判几十上百个组，同一账号
//!    不该扫第二遍盘；
//! 3. 产出「清理会被拒绝」的**原因文案**（[`GroupScan::blocked`]），让管理页能把
//!    「可点但必失败」的入口变成「禁用 + 说明」。
//!
//! 读路径与写路径的差异只有对 `Unknown` 的取舍，判定与原因本身是同一份：
//!
//! - 管理页（[`super::view::visible_groups_at`]）fail-open：`Unknown` 一律展示，
//!   同时把阻塞原因交给前端；
//! - 批量清理（[`super::maintenance::dead_groups`]）fail-closed：`Unknown` 拒绝整次清理。
//!
//! 只有「所有成员都确为 [`GroupLiveness::Gone`]」才允许隐藏 / 删除，因此**管理页隐藏的组
//! 与清理能删的组严格同一集合**（隐藏的 = 可清理的）。

use super::*;
use crate::modules::codebuddy_ide_session::DbMemberLiveness;
use crate::modules::session::{group_any_alive, LiveSessionRows};
use crate::modules::vscode_session_sync::{ConversationIndexState, LivenessJudge, SessionLiveness};

/// 判定不可用时中止清理的统一文案（索引读不到就不猜）。
pub(super) const PRUNE_UNKNOWN_REASON: &str =
    "当前无法判定会话是否仍然存在，已取消清理。请确认客户端数据目录可正常读取后重试。";

/// 数据根 / 存储不可解析时的统一文案。
///
/// 只在**拿不到判定依据的入口**使用（插件 / IDE 的数据目录解析不到、客户端没有索引规格）。
/// 与索引四态无关的常规场景（索引可读但会话已删除）不再返回「暂不支持」类文案。
pub(super) fn prune_unsupported_reason(client: SessionClient) -> String {
    match client {
        SessionClient::Workbuddy => PRUNE_UNKNOWN_REASON.to_string(),
        SessionClient::VscodeExt => {
            "未找到 VS Code CodeBuddy 插件的会话数据目录，无法判定会话是否仍然存在，已取消清理。\
             请先打开 VS Code 并登录该插件后重试。"
                .to_string()
        }
        SessionClient::CodebuddyIde => {
            "未找到 CodeBuddy IDE 的会话数据目录，无法判定会话是否仍然存在，已取消清理。\
             请先打开 CodeBuddy IDE 并登录一次后重试。"
                .to_string()
        }
        SessionClient::Jetbrains => {
            "未找到 JetBrains CodeBuddy 插件的会话数据目录，无法判定会话是否仍然存在，已取消清理。\
             请先打开 IDEA / PyCharm 并登录该插件后重试。"
                .to_string()
        }
    }
}

/// 用到的客户端名（错误 / 阻塞文案里要能看出是哪一个客户端）。
fn client_label(client: SessionClient) -> &'static str {
    match client {
        SessionClient::Workbuddy => "WorkBuddy",
        SessionClient::VscodeExt => "VS Code 插件",
        SessionClient::CodebuddyIde => "CodeBuddy IDE",
        SessionClient::Jetbrains => "JetBrains 插件",
    }
}

/// 某账号判不了时的可读原因：说清「哪个账号、为什么判不了」。
fn unknown_member_reason(client: SessionClient, uid: &str, cause: &UnknownCause) -> String {
    let why = match cause {
        UnknownCause::Index(state) => match state {
            ConversationIndexState::Absent => "找不到该账号的会话历史目录",
            ConversationIndexState::Partial(_) => {
                "该账号的会话索引只有部分工作区可读，损坏的分片里可能还有该会话"
            }
            // `Available` 不会走到这里；当成「读不到」处理，保持文案与行为一致。
            ConversationIndexState::Unavailable | ConversationIndexState::Available(_) => {
                "该账号的会话索引无法解析（index.json 缺失或已损坏）"
            }
        },
        // 新版会话库里有这一行、正文却读不出来：客户端正在写该 JSONL，只能等它写完。
        UnknownCause::DbContentUnconfirmed => {
            "该会话的正文正在被客户端写入（内容暂时无法确认），此时无法判断它是否仍然存在"
        }
    };
    format!(
        "无法判定「{}」账号 {uid} 的会话：{why}，已取消清理。请先打开该客户端确认账号数据正常后重试。",
        client_label(client)
    )
}

/// 判不了的具体原因（决定拒绝文案，也决定「这一态该怎么处置」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum UnknownCause {
    /// 会话索引读不完整 / 不可用（附哪一态，供拒绝文案说明）。
    Index(ConversationIndexState),
    /// 新版会话库里**有这一行**，但正文此刻无法确认（客户端正在追加写该 JSONL）。
    DbContentUnconfirmed,
}

/// 组内存活状态汇总（插件 / IDE 侧）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum GroupLiveness {
    /// 至少一个成员的代表会话确实存在 → 展示、不清理。
    Alive,
    /// 所有成员的代表会话都已确认消失 → 隐藏、可清理。
    Gone,
    /// 无法判定（附「哪个账号、哪一态」供拒绝文案使用）→ 展示、拒绝清理。
    Unknown { uid: String, cause: UnknownCause },
}

/// 插件 / IDE 的判定器封装：数据根或索引规格解析不到时就是 `None`。
pub(super) struct IndexLiveness {
    judge: LivenessJudge,
    /// 新版会话库的存活判定（生产固定为 `codebuddy_ide_session::member_liveness`；
    /// 单测可注入，避免用例去读真实 `~/.codebuddy` —— AGENTS.md 第 8 节）。
    /// 入参：会话 id、成员账号 uid（归属校验用）。
    db_member: fn(&str, &str) -> DbMemberLiveness,
}

/// 按客户端与其数据根构造判定器；缺任一项（数据根 / 索引规格）返回 `None`。
///
/// 生产路径由 `view::list_at` 传入 `client.data_root()`；测试用临时目录注入
/// ——**不得**在测试里走真实数据根（AGENTS.md 第 8 节）。
pub(super) fn index_liveness(client: SessionClient, root: Option<&Path>) -> Option<IndexLiveness> {
    let spec = client.store_spec()?;
    let root = root?;
    Some(IndexLiveness {
        judge: LivenessJudge::new(spec, root),
        db_member: codebuddy_ide_session::member_liveness,
    })
}

impl IndexLiveness {
    /// 注入新库存活判定（仅单测使用）。
    #[cfg(test)]
    pub(super) fn with_db_member(
        mut self,
        db_member: fn(&str, &str) -> DbMemberLiveness,
    ) -> IndexLiveness {
        self.db_member = db_member;
        self
    }

    /// 组内存活汇总：按 uid 排序逐个判定，任一个存活即整组存活（无需再判其余账号）。
    ///
    /// 判定顺序与存储顺序无关（[`group_uids`] 排序去重），因此同样的现场总是得到同样的
    /// 结论——包括「拒绝文案里报哪个账号」。
    ///
    /// 每个账号的代表成员先查新版会话库（[`Self::member_db_liveness`]）：
    ///
    /// - 新库证明「行还在且归属该账号」→ `Alive`，不再看索引（升级后的会话根本不在索引里）；
    /// - 新库证明「该成员名下已无此会话」（删除 / 归档 / 归属变化 / 库已接管却查无此行）
    ///   → 直接判该成员失效，**不再回退旧索引**：旧目录树没有删除/归档状态，新版 IDE 也不再
    ///   维护，回退会把已删除/归档的幽灵会话判活，关联组永远无法隐藏或清理；
    /// - 新库说「正文此刻读不出来」→ **判不了**：仍然问一次索引（索引可能另有证据），
    ///   但索引给 `Gone` 时**不得**降级成 `Gone`，必须落 `Unknown`；
    /// - 新库没有结论（缺库/缺表/该账号在新版库零行）→ 交回索引（旧格式会话就是这样）。
    pub(super) fn group(&mut self, group: &LinkGroup) -> GroupLiveness {
        let mut unknown: Option<(String, UnknownCause)> = None;
        for uid in group_uids(group) {
            let db_state = self.member_db_liveness(group, uid);
            match db_state {
                DbMemberLiveness::Alive => return GroupLiveness::Alive,
                DbMemberLiveness::Gone => continue,
                DbMemberLiveness::Uncertain => {
                    unknown.get_or_insert_with(|| {
                        (uid.to_string(), UnknownCause::DbContentUnconfirmed)
                    });
                }
                DbMemberLiveness::Absent => {}
            }
            match self.judge.member_liveness(group, uid) {
                SessionLiveness::Alive => return GroupLiveness::Alive,
                // 新库说「判不了」时，索引的 `Gone` 不是结论：纯新库会话在旧索引里必然缺席。
                SessionLiveness::Gone => {}
                SessionLiveness::Unknown(state) => {
                    // 新库的「正文读不出来」更具体，优先于索引的「读不到索引」。
                    if db_state != DbMemberLiveness::Uncertain && unknown.is_none() {
                        unknown = Some((uid.to_string(), UnknownCause::Index(state)));
                    }
                }
            }
        }
        match unknown {
            Some((uid, cause)) => GroupLiveness::Unknown { uid, cause },
            None => GroupLiveness::Gone,
        }
    }

    /// 该账号的代表成员在新版会话库里是否**确认存活**。
    fn member_db_liveness(&self, group: &LinkGroup, uid: &str) -> DbMemberLiveness {
        session_link::representative_member(group, uid)
            .map(|member| (self.db_member)(&member.session_id, uid))
            .unwrap_or(DbMemberLiveness::Absent)
    }
}

/// 一次组扫描的完整结果：哪些组已失效 + 清理是否会被阻塞（原因）。
///
/// 读路径（管理页）与写路径（批量清理）用**同一次**扫描，所以
/// 「`blocked` 非空」与「`prune` 会整次拒绝」是同一件事，不会出现入口可点但点了必失败。
pub(super) struct GroupScan<'a> {
    /// 已确认**全部成员失效**的组（按存储顺序）。
    pub(super) dead: Vec<&'a LinkGroup>,
    /// 清理会被拒绝的原因；`None` = 本次清理可以正常执行。
    ///
    /// 文案与 `prune_dead_groups` 的报错逐字相同：管理页禁用的理由就是后端会拒绝的理由。
    pub(super) blocked: Option<String>,
}

/// 扫一遍 scope 内的组，得到「失效组 + 阻塞原因」。
///
/// 判定按客户端分派：`Workbuddy` 读 `sessions` 行，插件 / IDE 用工作区索引 + 会话目录证据。
/// 两侧的「无法判定」都必须同时成立两件事：读路径不隐藏（fail-open）、写路径整次拒绝
/// （fail-closed）——所以 `blocked` 与 `dead` 在同一趟里一起产出。
pub(super) fn scan_groups<'a>(
    store: &'a session_link::LinkStore,
    client: SessionClient,
    scope: Option<WbVariant>,
    member_paths: &dyn Fn(&LinkGroup, &LinkMember) -> SessionPaths,
    index_root: Option<&Path>,
) -> GroupScan<'a> {
    let mut scan = GroupScan {
        dead: Vec::new(),
        blocked: None,
    };
    let in_scope = store
        .groups
        .iter()
        .filter(|group| group_is_in_scope(client, scope, group));
    match client {
        SessionClient::Workbuddy => {
            // 存活索引按数据库文件缓存：同一档位的成员只查一次库。
            let mut live = LiveSessionRows::new();
            for group in in_scope {
                match group_any_alive(&mut live, member_paths, group) {
                    Some(true) => {}
                    Some(false) => scan.dead.push(group),
                    // 判定不可用（读不到库 / 表）：读路径不隐藏，写路径必然拒绝。
                    None => {
                        scan.blocked
                            .get_or_insert_with(|| PRUNE_UNKNOWN_REASON.to_string());
                    }
                }
            }
        }
        SessionClient::VscodeExt | SessionClient::CodebuddyIde | SessionClient::Jetbrains => {
            match index_liveness(client, index_root) {
                // 数据根 / 索引规格解析不到：没有任何判定依据。读路径 fail-open 全展示，
                // 写路径拒绝并说明是哪个客户端。
                None => scan.blocked = Some(prune_unsupported_reason(client)),
                Some(mut judge) => {
                    for group in in_scope {
                        match judge.group(group) {
                            GroupLiveness::Alive => {}
                            GroupLiveness::Gone => scan.dead.push(group),
                            GroupLiveness::Unknown { uid, cause } => {
                                scan.blocked.get_or_insert_with(|| {
                                    unknown_member_reason(client, &uid, &cause)
                                });
                            }
                        }
                    }
                }
            }
        }
    }
    scan
}

/// 组内参与的账号（去重后按 uid 排序，保证判定顺序与存储顺序无关）。
///
/// 同一账号可能有 active + superseded 多条成员记录，由代表成员代表其存活状态
/// （否则「旧副本还在、当前副本已删」会被误判成组还活着）。
pub(super) fn group_uids(group: &LinkGroup) -> Vec<&str> {
    let mut uids: Vec<&str> = group
        .members
        .iter()
        .map(|member| member.uid.as_str())
        .collect();
    uids.sort_unstable();
    uids.dedup();
    uids
}
