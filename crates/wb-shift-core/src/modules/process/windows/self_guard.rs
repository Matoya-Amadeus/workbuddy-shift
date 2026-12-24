//! 关进程前的**自我保护**：证明「关掉这些目标不会把本进程自己也关掉」。
//!
//! # 为什么需要这一层（2026-11-29 复盘）
//!
//! `taskkill /T` 会连子树一起收，所以历史上加过一道降级：目标是我们的祖先时不带 `/T`。
//! 两次实测（2026-11-23、2026-11-29）都出现「WorkBuddy 与 WorkBuddy Shift 一起消失」，而
//! `error.log` 的最后一条正是那句降级记录 —— 说明**降级本身不足以保命**：
//!
//! 1. 真正致命的不是「我们怎么杀」，而是**目标自己怎么退**。`SC_CLOSE`（等价用户点 ✕）
//!    让客户端走正常退出流程，而客户端退出会关掉它持有的 **Job 对象**
//!    （Chromium 系家族的 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）与它所在的控制台/ConPTY
//!    会话；从它那里启动的本工具若在里面，会被系统一起收掉，`/T` 用不用都一样。
//! 2. 祖先链探测原来是 **fail-open** 的：探测超时/不可用 → 返回空集 → 「没有祖先」
//!    → 判定全 false → 照旧 `/T`，而且不写任何日志（静默）。
//! 3. 顺序也不对：`SC_CLOSE` 投递在祖先链判定**之前**，判定再准也来不及。
//!
//! 所以本模块把「安全证明」前移到**任何破坏性动作之前**，并改成 fail-closed：
//! 证明不了安全就拒绝，把「两个应用凭空一起消失」换成「明确告诉用户怎么修」。
//!
//! # 为什么祖先链用进程内快照，而不是 PowerShell
//!
//! fail-closed 之后「探测失败」= 拒绝切号，所以探测**不能**依赖外部进程：
//! `Get-CimInstance Win32_Process` 单次 1220–1478 ms（本机 2026-11-29 实测）且有超时，
//! 慢机器、组策略/杀软禁用 PowerShell 时会从「偶发双杀」变成「所有用户永久切不了号」。
//! 改用 `CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS)` + `Process32FirstW/NextW` 后，
//! 一次快照读完整张进程表，本机 debug 构建实测 9.2 ms（同一份祖先链改用 CIM 查询是
//! 1220–1478 ms），且不依赖任何外部程序与用户策略。
//!
//! # 为什么「拒绝」而不是「先脱离再关」
//!
//! 三条备选都评估过，目前在 Windows 上都不成立，故本轮只做「可解释的失败」：
//!
//! - **运行时脱离 Job**：Windows 没有「退出 Job」的 API；只能在**创建时**用
//!   `CREATE_BREAKAWAY_FROM_JOB`，而那要求目标 Job 带 `JOB_OBJECT_LIMIT_BREAKAWAY_OK`。
//!   客户端（Chromium 系）的 Job 是为 `KILL_ON_JOB_CLOSE` 建的，不保证带 breakaway；
//!   拿不到就直接 `CreateProcess` 失败（`ERROR_ACCESS_DENIED`）。
//! - **托管给一次性子进程**：子进程**默认继承父进程的 Job**，宿主 Job 关闭时它和父进程一起
//!   死；它死了以后没人写回认证、没人拉起客户端 —— 切换会**更**彻底地停在中途。
//! - **清掉 Job 的 `KILL_ON_JOB_CLOSE`**：需要 Job 句柄，而客户端建的是**匿名** Job；
//!   `IsProcessInJob` 只回答布尔值，拿不到句柄。
//!
//! 结论：本进程处在客户端进程树/Job 内时，唯一能保证「不把两个应用一起干掉」的行为就是
//! **什么都不做**，并把原因与修法说清楚。拒绝发生在关进程与写回认证之前，客户端仍在运行、
//! 认证未被改动，用户从开始菜单/快捷方式重开本工具即可正常切号。

use crate::modules::variant::WbVariant;

/// 祖先链最多上溯层数：既防止异常数据导致死循环，也覆盖到 `explorer.exe → …` 的常见深度。
///
/// `pub(crate)` 只为单测能断言「超深链被截断」；生产侧没有第二处消费方。
pub(crate) const MAX_ANCESTOR_DEPTH: usize = 32;

/// 关进程前的自检结论。
///
/// 只有 [`SelfTreeRisk::Clear`] 允许继续关进程；其余两种都必须**在动手之前**中止，
/// 否则「切换停在中途 + 两个应用一起消失」会重演。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SelfTreeRisk {
    /// 祖先链可用且不含任何待关目标 → 关进程不会连带本进程。
    Clear,
    /// 某个待关目标就是本进程的祖先（可证明）→ 关它会把本进程一起收掉。
    InTargetTree { target_pid: u32 },
    /// 本进程挂在**宿主家族**（WorkBuddy / CodeBuddy / companion 系）的进程树下，
    /// 或与该家族成员同处一个 Job（可证明）→ 关客户端会连带把本进程收掉。
    ///
    /// 与 [`SelfTreeRisk::InTargetTree`] 分开：这里命中的宿主**不是**本次要关的目标
    /// （例如从宿主的终端 / agent 进程里把本工具拉起来），文案必须点名宿主而不是目标。
    InHostTree { host_pid: u32, host_name: String },
    /// 拿不到祖先链 → **无法证明安全**，按 fail-closed 处理。
    Unknown { reason: String },
}

/// 自检判定（**纯函数**，进程快照探测在调用方）。
///
/// 语义边界：
/// - `pids` 为空 = 根本没有要关的目标 → [`SelfTreeRisk::Clear`]（无破坏性动作）；
/// - `ancestors` 为 `None`（探测失败：快照句柄无效 / 首条读不到 / 遍历出错）→
///   [`SelfTreeRisk::Unknown`]；
/// - `ancestors` 为空集 → 同样 [`SelfTreeRisk::Unknown`]：快照可用却一条父进程都没拿到，
///   只可能是本进程已脱离（父进程记录被回收）或权限异常，不能当成「我没有祖先」；
/// - 命中时返回**第一个**命中的目标（保持 `pids` 顺序），便于复现到底是谁的子树。
pub(crate) fn self_tree_risk(pids: &[u32], ancestors: Option<&[u32]>) -> SelfTreeRisk {
    if pids.is_empty() {
        return SelfTreeRisk::Clear;
    }
    let Some(chain) = ancestors else {
        return SelfTreeRisk::Unknown {
            reason: "进程快照不可用（Toolhelp32 快照创建或遍历失败）".to_string(),
        };
    };
    if chain.is_empty() {
        return SelfTreeRisk::Unknown {
            reason: "进程快照里没有本进程的父进程记录".to_string(),
        };
    }
    match pids.iter().find(|pid| chain.contains(pid)) {
        Some(pid) => SelfTreeRisk::InTargetTree { target_pid: *pid },
        None => SelfTreeRisk::Clear,
    }
}

/// 宿主家族的映像名主干（小写、去掉 `.exe` 与目录后比较）。
///
/// 只列**会持有 Job / 控制台、并有可能把本工具拉起来的宿主**：WorkBuddy 两个档位的
/// 安装名与运行名、CodeBuddy IDE 与 CLI，以及 2026-12 更名后的 `WorkBuddy Code` /
/// `WorkBuddy Code CN`（5.1 新名，含国内版目录下的运行名）。**刻意不含**两类名字：
///
/// - `workbuddy-shift*`：本工具自身。算进来会让「自己重启自己」永远切不了号；
/// - `companion-runtime`：本工具自己的悬浮窗伴生进程，它是**子进程**而不是宿主；
///   只在「从悬浮窗里反过来拉起主程序」这种极端路径下才会成为祖先，那时宿主家族
///   （WorkBuddy / CodeBuddy）仍会同时出现在链上或 Job 成员里。
pub(crate) const HOST_IMAGE_STEMS: &[&str] = &[
    "workbuddy",
    "workbuddy-app",
    "workbuddyai",
    "workbuddyai-app",
    "codebuddy",
    "codebuddy cn",
    "codebuddy-cli",
    "workbuddy code",
    "workbuddy code cn",
];

/// 映像名归一化：去目录、去 `.exe`、转小写（只用于宿主家族比较，不参与路径解析）。
///
/// 用 `strip_suffix` 而不是字节切片：映像名来自外部进程列表，末 4 字节落在多字节字符
/// 中间时切片会 panic（与 `process::image_stem` 同一条教训）。
pub(crate) fn host_name_stem(name: &str) -> String {
    let file = name.rsplit(['\\', '/']).next().unwrap_or(name).trim();
    let lower = file.to_ascii_lowercase();
    lower
        .strip_suffix(".exe")
        .unwrap_or(&lower)
        .trim()
        .to_string()
}

/// 某个映像名是不是宿主家族成员（本工具自身永远不算）。
pub(crate) fn is_host_process_name(name: &str) -> bool {
    if crate::modules::process::is_self_image_name(name) {
        return false;
    }
    let stem = host_name_stem(name);
    HOST_IMAGE_STEMS.iter().any(|host| stem == *host)
}

/// 在给定 PID 集合里找**第一个**宿主家族成员（顺序与传入顺序一致，可复现）。
///
/// `names` 只需包含待判 PID 的「pid → 映像名」，由调用方从同一次 Toolhelp32 快照里取。
/// 找不到名字的 PID 直接跳过：没有名字就证明不了它是宿主，不能因此判成风险。
pub(crate) fn host_hit(pids: &[u32], names: &[(u32, String)]) -> Option<(u32, String)> {
    pids.iter().find_map(|pid| {
        let name = names
            .iter()
            .find(|(named_pid, _)| named_pid == pid)
            .map(|(_, name)| name)?;
        is_host_process_name(name).then(|| (*pid, name.clone()))
    })
}

/// 本次关闭是否允许用 `taskkill /T`（连子树一起收）。
///
/// 只有「已证明安全」且「不在任何 Job 内」才允许：
///
/// - 已证明安全 = 目标都不在我们的祖先链上，`/T` 收不到我们；
/// - 不在 Job 内 = 没有「宿主退出就把成员一起收掉」这条旁路。
///
/// 为什么 Job 成员资格只用于**禁用 `/T`**、不作为独立拒绝条件：Job 是通用机制，
/// Windows Terminal / IDE / 任务计划都可能把本工具放进一个与客户端无关的 Job；
/// 仅凭「在 Job 内」就拒绝切号会把正常场景判死。真正的拒绝条件是「目标就是我们的祖先」
/// 或「证明不了」，两者都由 [`self_tree_risk`] 给出。
pub(crate) fn allow_tree_kill(risk: &SelfTreeRisk, in_job: bool) -> bool {
    matches!(risk, SelfTreeRisk::Clear) && !in_job
}

/// `IsProcessInJob` 的调用结果 → 「是否必须按 Job 内处理」。
///
/// 调用**失败**一律保守当成「在 Job 内」：拿不到答案不等于安全 —— 这正是本缺陷里
/// fail-open 的直接教训。
pub(crate) fn in_job_from_probe(call_ok: bool, value: bool) -> bool {
    !call_ok || value
}

/// 本进程当前是否属于某个 Job 对象。
#[cfg(target_os = "windows")]
pub(crate) fn self_in_job_object() -> bool {
    /// `GetCurrentProcess` 的伪句柄（-1），直接用常量避免再声明一次 FFI。
    const CURRENT_PROCESS: isize = -1;
    let mut value = 0i32;
    // SAFETY: 两个参数都是伪句柄（当前进程 / 「任意 Job」用 0），第三个是栈上有效指针；
    // 调用失败只是返回 0，由 `in_job_from_probe` 保守处理。
    let call_ok = unsafe { IsProcessInJob(CURRENT_PROCESS, 0, &mut value) } != 0;
    in_job_from_probe(call_ok, value != 0)
}

/// `JobObjectExtendedLimitInformation`（`JOBOBJECTINFOCLASS` 枚举值 9）。
const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
/// `JOBOBJECT_BASIC_LIMIT_INFORMATION.LimitFlags` 的字节偏移（x86 / x64 均为 16）。
const LIMIT_FLAGS_OFFSET: usize = 16;
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`：最后一个 Job 句柄关闭时连带结束成员进程。
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

/// 本进程所在 Job 是否带 `KILL_ON_JOB_CLOSE`；不在 Job 内 / 读不到限制标志返回 `None`。
///
/// 不带该标志的 Job（Windows Terminal / IDE / 任务计划等通用隔离 Job）关闭不会连带收走
/// 成员进程，只降级禁用 `/T`，不能据此拒绝切号（见 [`inspect_self`] 的第 3 条判定）。
#[cfg(target_os = "windows")]
pub(crate) fn self_job_kill_on_close() -> Option<bool> {
    let mut buf = [0u8; 64];
    let mut returned: u32 = 0;
    // SAFETY: `buf` 是栈上 64 字节连续内存；句柄传 0 = 查本进程所属 Job；`returned` 有效。
    let ok = unsafe {
        QueryInformationJobObject(
            0,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
            buf.as_mut_ptr().cast(),
            u32::try_from(buf.len()).ok()?,
            &mut returned,
        )
    };
    if ok == 0 {
        return None;
    }
    let limit_flags = u32::from_ne_bytes(
        buf.get(LIMIT_FLAGS_OFFSET..LIMIT_FLAGS_OFFSET + 4)?
            .try_into()
            .ok()?,
    );
    Some(limit_flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE != 0)
}

/// 按创建时间截断 PID 复用造成的假祖先链（纯函数，便于单测注入合成时间戳）。
///
/// `self_created` 为本进程创建时间（FILETIME `u64`）；`times` 与 `chain` 等长，
/// `None` 表示该 PID 取不到创建时间——保守保留该项，不据此截断（真失败由快照口径兜住）。
/// 规则：祖先的创建时间不得晚于其后代；一旦某项比后代还新（PID 被复用），丢弃该项及其上方链。
pub(crate) fn truncate_reused_ancestors(
    chain: &[u32],
    times: &[Option<u64>],
    self_created: Option<u64>,
) -> Vec<u32> {
    let mut out = Vec::with_capacity(chain.len());
    let mut descendant_created = self_created;
    for (index, pid) in chain.iter().enumerate() {
        let Some(created) = times.get(index).copied().flatten() else {
            out.push(*pid);
            continue;
        };
        if let Some(descendant) = descendant_created {
            if created > descendant {
                // 该项比后代还新：PID 复用，链在此截断（含该项及上方）。
                break;
            }
        }
        out.push(*pid);
        descendant_created = Some(created);
    }
    out
}

// `PROCESSENTRY32W` 与 Toolhelp32 的 Win32 声明**不在这里重复**：祖先链只消费
// `super::toolhelp::snapshot_process_rows` 给出的 `(pid, ppid)`，结构体布局、句柄关闭、
// 表尾判定都由那一处实现（同名符号重复声明会让 `-D warnings` 门禁失败，也容易出现两份
// 布局漂移）。本模块只保留自己独有的 `IsProcessInJob`。

/// 祖先链的**纯**推演：在「pid → ppid」快照上从 `start` 向上走。
///
/// 返回父 → 祖父 → …（**不含** `start`）。三种终止都算正常收尾、返回已收集的链：
///
/// 1. 走到链尾：起点不在快照里（已退出），或当前进程的父 PID 为 0；
/// 2. 遇到环：自指 `P → P`、回边 `A → B → A`、长环 `A → B → C → A`；
/// 3. 走满 [`MAX_ANCESTOR_DEPTH`] 层。
///
/// 抽成纯函数是为了让「链尾 / 环 / 深度」这些边界能脱离 Win32 单测 ——
/// 真快照里造不出自指环与长环。
pub(crate) fn ancestor_chain(start: u32, snapshot: &[(u32, u32)]) -> Vec<u32> {
    let mut chain: Vec<u32> = Vec::new();
    let mut cursor = start;
    while chain.len() < MAX_ANCESTOR_DEPTH {
        let Some(parent) = snapshot
            .iter()
            .find(|(pid, _)| *pid == cursor)
            .map(|(_, ppid)| *ppid)
        else {
            break;
        };
        // 0 = 没有父进程；`== cursor` 是自指；`== start` 是回到起点的环；
        // 已在链上说明是更长的环。三者都必须停，否则循环会跟着环一直转。
        if parent == 0 || parent == cursor || parent == start || chain.contains(&parent) {
            break;
        }
        chain.push(parent);
        cursor = parent;
    }
    chain
}

/// 本进程的祖先链（父 → 祖父 → …，不含自身），每一项带该祖先的映像名。
///
/// `None` = **探测失败**（快照句柄无效 / 首条读不到 / 遍历出错），调用方必须按
/// fail-closed 处理；「走到没有父进程了」是正常链尾，返回**已收集的链**，不是 `None`。
///
/// 用进程内快照而不是逐级查 `Win32_Process`：一次读完整张进程表（本机 debug 实测 9.2 ms，
/// 同一个问题改用 CIM 查询是 1220–1478 ms），
/// 不依赖 PowerShell 是否可用、也不会被组策略/杀软拦掉。
/// 注意 `th32ParentProcessID` 在父进程退出后**不会**被清空，PID 复用会让这条链在边界情形下
/// 失真 —— 因此命中时把整条链写进日志，事后可据日志分辨「真的在子树里」还是「PID 复用」。
///
/// 名字与 PID 一起返回（而不是只回 PID 再查一遍快照）：宿主家族判定要用名字，多抓一次
/// 快照不仅多 9 ms，两份快照之间进程还可能变化，导致「链上命中的 PID 在新快照里没有名字」。
///
/// 祖先链上每个候选 PID 都用 `OpenProcess` + `GetProcessTimes` 复核创建时间：父进程必须
/// 早于本进程，相邻项创建时间单调（见 [`truncate_reused_ancestors`]），过滤 PID 复用造成的
/// 假祖先。取不到创建时间的项保守保留，不据此截断。
#[cfg(target_os = "windows")]
pub(crate) fn own_ancestor_rows() -> Option<Vec<(u32, String)>> {
    let rows = super::toolhelp::snapshot_process_rows().ok()?;
    let pairs: Vec<(u32, u32)> = rows.iter().map(|row| (row.pid, row.ppid)).collect();
    let chain = ancestor_chain(std::process::id(), &pairs);
    let self_created = super::toolhelp::process_creation_time(std::process::id());
    let times: Vec<Option<u64>> = chain
        .iter()
        .map(|pid| super::toolhelp::process_creation_time(*pid))
        .collect();
    let verified = truncate_reused_ancestors(&chain, &times, self_created);
    Some(
        verified
            .into_iter()
            .map(|pid| {
                let name = rows
                    .iter()
                    .find(|row| row.pid == pid)
                    .map(|row| row.name.clone())
                    .unwrap_or_default();
                (pid, name)
            })
            .collect(),
    )
}

/// 祖先链的日志/文案表示（空集合也要能读懂，不能只留一个空白）。
pub(crate) fn chain_text(chain: &[u32]) -> String {
    if chain.is_empty() {
        return "（空）".to_string();
    }
    chain
        .iter()
        .map(u32::to_string)
        .collect::<Vec<String>>()
        .join(",")
}

/// 「本进程在客户端子树内」的拒绝文案：说清为什么、以及用户该怎么做。
///
/// 必须点明三件事：**已取消**、**没有关闭/没有写入**、**从快捷方式重开再切**。
/// 只说「失败」会让用户反复重试同一个注定失败的路径。
pub(crate) fn in_target_tree_message(product: &str, target_pid: u32) -> String {
    format!(
        "已取消切换：WorkBuddy Shift 正运行在 {product} 的进程树内（父链命中 PID {target_pid}），\
关闭 {product} 会把 WorkBuddy Shift 自己一起结束，切换必然停在中途。\
本次未关闭 {product}、未改动认证文件。请从开始菜单或桌面快捷方式重新启动 WorkBuddy Shift 后再切号。"
    )
}

/// 「本进程挂在宿主家族进程树下 / 同一 Job 内」的拒绝文案。
///
/// 与 [`in_target_tree_message`] 的区别只有一个：**被点名的不是本次要关的目标**，而是
/// 把本工具拉起来的宿主（终端、agent 宿主、客户端本体）。所以文案要说明「是它启动的」，
/// 而不是「目标是我们的祖先」——否则用户会以为自己点的账号就是祖先，无从判断。
pub(crate) fn in_host_tree_message(product: &str, host_name: &str, host_pid: u32) -> String {
    format!(
        "已取消切换：WorkBuddy Shift 是由 {host_name}（PID {host_pid}）启动的，处在它（或它所属客户端）\
的进程 / Job 内。关闭 {product} 时该 Job 会一起关闭，WorkBuddy Shift 会被系统连带结束，\
切换必然停在中途。本次未关闭 {product}、未改动认证文件。\
请从开始菜单或桌面快捷方式重新启动 WorkBuddy Shift 后再切号。"
    )
}

/// 「拿不到祖先链」的拒绝文案（fail-closed）。
pub(crate) fn unknown_ancestors_message(product: &str, reason: &str) -> String {
    format!(
        "已取消切换：无法确认 WorkBuddy Shift 是否运行在 {product} 的进程树内（{reason}）。\
为免把 WorkBuddy Shift 与 {product} 一起结束，本次未关闭 {product}、未改动认证文件。\
请重试；若反复出现，请从开始菜单重新启动 WorkBuddy Shift 后再切号。"
    )
}

/// 记录「检测到自身在待关目标的子树内 → 已在动手前取消」。
///
/// 与 [`record_refusal_unknown`] 的文案必须能一眼区分：前者是**已证明**，
/// 后者是**证明不了**（fail-closed）。
#[cfg(target_os = "windows")]
pub(crate) fn record_refusal_in_target_tree(target_pid: u32, ancestors: &[u32], in_job: bool) {
    crate::modules::error_log::record(
        "backend",
        "取消切号：WorkBuddy Shift 处在待关闭客户端的进程树内",
        &format!(
            "target_pid={target_pid}；祖先链={}；in_job={in_job}；\
未执行任何关闭动作（含 SC_CLOSE），客户端仍在运行",
            chain_text(ancestors)
        ),
    );
}

/// 记录「本进程挂在宿主家族（或与其同 Job）→ 已在动手前取消」。
#[cfg(target_os = "windows")]
pub(crate) fn record_refusal_in_host_tree(
    host_pid: u32,
    host_name: &str,
    ancestors: &[u32],
    in_job: bool,
) {
    crate::modules::error_log::record(
        "backend",
        "取消切号：WorkBuddy Shift 挂在宿主家族的进程树 / Job 内",
        &format!(
            "host_pid={host_pid}；host_name={host_name}；祖先链={}；in_job={in_job}；\
未执行任何关闭动作（含 SC_CLOSE），客户端仍在运行",
            chain_text(ancestors)
        ),
    );
}

/// 记录「拿不到祖先链 → 保守放弃」。
#[cfg(target_os = "windows")]
pub(crate) fn record_refusal_unknown(reason: &str, in_job: bool) {
    crate::modules::error_log::record(
        "backend",
        "取消切号：拿不到自身祖先链，保守放弃（fail-closed）",
        &format!("reason={reason}；in_job={in_job}；未执行任何关闭动作（含 SC_CLOSE）"),
    );
}

/// 记录「在 Job 内 → 本次关闭禁用 `taskkill /T`」。
///
/// 这是**降级不是拒绝**：目标都不在祖先链上时可以关，但连子树一起收的风险不再承担。
#[cfg(target_os = "windows")]
pub(crate) fn record_in_job_degrade(ancestors: &[u32]) {
    // 把 Job 成员（前 12 个，带映像名）一起写进日志：这条降级意味着「在 Job 内但没认出宿主」，
    // 真出事后唯一的线索就是「Job 里当时有谁」。名单里出现 WorkBuddy / CodeBuddy 说明识别
    // 漏了（宿主名字不在祖先链、也不在成员表之外的地方）；全是终端 / 编辑器说明这个 Job
    // 与客户端无关，降级不连子树是对的。
    let members = self_job_process_ids().map(|pids| {
        let names: Vec<(u32, String)> = super::toolhelp::snapshot_image_rows()
            .map(|images| {
                images
                    .into_iter()
                    .filter(|(pid, _)| pids.contains(pid))
                    .collect()
            })
            .unwrap_or_default();
        let listed = pids
            .iter()
            .take(12)
            .map(|pid| {
                let name = names
                    .iter()
                    .find(|(named, _)| named == pid)
                    .map(|(_, name)| name.as_str())
                    .unwrap_or("?");
                format!("{name}×{pid}")
            })
            .collect::<Vec<String>>()
            .join(",");
        format!("job成员={listed}（共 {}）", pids.len())
    });
    crate::modules::error_log::record(
        "backend",
        "自身在 Job 对象内：本次关闭不使用 taskkill /T",
        &format!(
            "祖先链={}；{}；只逐个结束目标进程本身（无法证明该 Job 与客户端无关，故不连子树）",
            chain_text(ancestors),
            members.unwrap_or_else(|| "job成员=（读不到）".to_string())
        ),
    );
}

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
extern "system" {
    /// 查询本进程是否属于某个 Job 对象（本模块独有；Toolhelp32 的符号全在 `toolhelp`）。
    fn IsProcessInJob(process: isize, job: isize, result: *mut i32) -> i32;
    /// 查询 Job 信息；`job` 传 0（NULL）= 查询**调用进程所属**的匿名 Job（本模块独有）。
    fn QueryInformationJobObject(
        job: isize,
        class: i32,
        info: *mut std::ffi::c_void,
        len: u32,
        returned: *mut u32,
    ) -> i32;
    /// 取线程最后错误码（缓冲区不足时是 `ERROR_MORE_DATA`）。
    fn GetLastError() -> u32;
}

/// 供调用方判定「该不该继续关进程」的最小上下文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelfGuard {
    /// 自检结论。
    pub(crate) risk: SelfTreeRisk,
    /// 祖先链（`None` = 没探到；拒绝分支里用空集合代替，仅用于日志）。
    pub(crate) ancestors: Option<Vec<u32>>,
    /// 本进程是否在 Job 对象内。
    pub(crate) in_job: bool,
    /// 本进程所在 Job 是否带 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`；
    /// 不在 Job 内 / 读不到限制标志时为 `false`（保守只降级 `/T`，不据此拒绝）。
    pub(crate) job_kill_on_close: bool,
}

impl SelfGuard {
    /// 本次关闭是否允许 `taskkill /T`。
    pub(crate) fn allow_tree_kill(&self) -> bool {
        allow_tree_kill(&self.risk, self.in_job)
    }

    /// 祖先链（拿不到时给空集合，供 `/T` 二次闸门使用）。
    pub(crate) fn ancestors_or_empty(&self) -> &[u32] {
        self.ancestors.as_deref().unwrap_or(&[])
    }
}

/// Job 成员里是否命中宿主家族；不带 `KILL_ON_JOB_CLOSE` 的 Job 一律不判命中（纯函数，便于单测）。
///
/// 不带该标志的 Job 关闭不会连带收走成员进程，只降级禁用 `/T`，不能据此拒绝切号。
pub(crate) fn job_member_host_risk(
    members: &[u32],
    names: &[(u32, String)],
    kill_on_close: bool,
) -> Option<(u32, String)> {
    if kill_on_close {
        host_hit(members, names)
    } else {
        None
    }
}

/// 采集一次自检（唯一会抓进程快照 / 问 Job 的入口）。
///
/// 判定顺序（**先能点名目标的，再点名宿主的，最后才认「安全」**）：
///
/// 1. 目标本身在祖先链上 → [`SelfTreeRisk::InTargetTree`]（既有语义，不变）；
/// 2. 祖先链上有宿主家族进程 → [`SelfTreeRisk::InHostTree`]。典型现场：从 WorkBuddy 的
///    终端 / agent 进程里把本工具拉起来；关客户端时宿主的 Job 一关，本工具跟着消失。
/// 3. 本进程所在 Job 的**成员**里有宿主家族进程，**且该 Job 带
///    `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`** → [`SelfTreeRisk::InHostTree`]。这一条
///    补的是「祖先链断了但 Job 没断」：2026-12-06 的现场里祖先链只剩 1 个已经退出的
///    shell，宿主名字已不在链上，但 Job 里仍有客户端进程——只靠名字查祖先链会漏掉。
///    不带 KillOnJobClose 的 Job（Windows Terminal / IDE / 任务计划等通用 Job）关闭不会
///    连带收走成员，只降级禁用 `/T`，**不**据此拒绝切号。
/// 4. 都不命中 → 维持原判定（`Clear` / `Unknown`）。
#[cfg(target_os = "windows")]
pub(crate) fn inspect_self(pids: &[u32]) -> SelfGuard {
    let ancestor_rows = own_ancestor_rows();
    let ancestors = ancestor_rows
        .as_ref()
        .map(|rows| rows.iter().map(|(pid, _)| *pid).collect::<Vec<u32>>());
    let mut risk = self_tree_risk(pids, ancestors.as_deref());
    let in_job = self_in_job_object();
    let job_kill_on_close = self_job_kill_on_close().unwrap_or(false);
    if matches!(risk, SelfTreeRisk::Clear) {
        if let Some(rows) = ancestor_rows.as_ref() {
            let chain: Vec<u32> = rows.iter().map(|(pid, _)| *pid).collect();
            if let Some((host_pid, host_name)) = host_hit(&chain, rows) {
                risk = SelfTreeRisk::InHostTree {
                    host_pid,
                    host_name,
                };
            }
        }
    }
    if matches!(risk, SelfTreeRisk::Clear) && in_job && job_kill_on_close {
        if let Some(members) = self_job_process_ids() {
            // 名字要第二次快照才拿得到（`own_ancestor_rows` 只带祖先那几个）。这条分支只在
            // 「已在 KillOnClose Job 内且祖先链干净」时走，切换账号一次，9 ms 的代价可以接受。
            let names: Vec<(u32, String)> = super::toolhelp::snapshot_image_rows()
                .map(|images| {
                    images
                        .into_iter()
                        .filter(|(pid, _)| members.contains(pid))
                        .collect()
                })
                .unwrap_or_default();
            if let Some((host_pid, host_name)) =
                job_member_host_risk(&members, &names, job_kill_on_close)
            {
                risk = SelfTreeRisk::InHostTree {
                    host_pid,
                    host_name,
                };
            }
        }
    }
    SelfGuard {
        risk,
        ancestors,
        in_job,
        job_kill_on_close,
    }
}

/// 本进程所在 **Job** 的成员 PID 列表；不在 Job 内 / 查询失败返回 `None`。
///
/// `QueryInformationJobObject` 传 `NULL` 句柄 = 查「调用进程所属的那个 Job」（匿名 Job 拿不到
/// 句柄，这是唯一的读取方式）。`JobObjectBasicProcessIdList` 的回包是
/// `{ DWORD NumberOfAssignedProcesses; DWORD NumberOfProcessIdsInList; ULONG_PTR ids[]; }`，
/// 缓冲区不够时调用返回 0 且 `GetLastError() == ERROR_MORE_DATA`，按头里的总人数扩容重试。
#[cfg(target_os = "windows")]
pub(crate) fn self_job_process_ids() -> Option<Vec<u32>> {
    /// `JOBOBJECTINFOCLASS::JobObjectBasicProcessIdList`
    const JOB_OBJECT_BASIC_PROCESS_ID_LIST: i32 = 3;
    /// 结构体头两个 DWORD（人数 + 有效条数）。
    const HEADER_BYTES: usize = 8;
    /// PID 用 `ULONG_PTR` 存放：x64 是 8 字节。
    const PID_BYTES: usize = std::mem::size_of::<usize>();
    /// 上限只用于防坏数据无限扩容（4096 个进程已远超任何真实 Job）。
    const MAX_PIDS: usize = 4096;
    /// `ERROR_MORE_DATA`：缓冲区不够，头里已填好需要的人数。
    const ERROR_MORE_DATA: u32 = 234;

    let mut capacity: usize = 64;
    loop {
        let mut buf = vec![0u8; HEADER_BYTES + capacity * PID_BYTES];
        let mut returned: u32 = 0;
        // SAFETY: `buf` 是本次分配的连续内存，长度按字节数如实传入；句柄传 0 = 查询本进程
        // 所属 Job；`returned` 是栈上有效指针。返回值只当成功标志用。
        let ok = unsafe {
            QueryInformationJobObject(
                0,
                JOB_OBJECT_BASIC_PROCESS_ID_LIST,
                buf.as_mut_ptr().cast(),
                u32::try_from(buf.len()).ok()?,
                &mut returned,
            )
        };
        if ok != 0 {
            let count = u32::from_ne_bytes(buf.get(4..8)?.try_into().ok()?);
            let count = usize::try_from(count).ok()?.min(capacity);
            let mut out = Vec::with_capacity(count);
            for index in 0..count {
                let start = HEADER_BYTES + index * PID_BYTES;
                let raw = usize::from_ne_bytes(buf.get(start..start + PID_BYTES)?.try_into().ok()?);
                // 0 是 Idle 伪进程，没有可比较的映像名。
                if let Ok(pid) = u32::try_from(raw) {
                    if pid != 0 {
                        out.push(pid);
                    }
                }
            }
            return Some(out);
        }
        // SAFETY: 无参数、无副作用，只读线程最后错误码。
        let code = unsafe { GetLastError() };
        let needed = usize::try_from(u32::from_ne_bytes(buf.get(0..4)?.try_into().ok()?)).ok()?;
        if code != ERROR_MORE_DATA && needed <= capacity {
            // 不在任何 Job 内（最常见）/ 无权限：都不是「有 Job 但读不出来」，交给调用方。
            return None;
        }
        if needed <= capacity || needed > MAX_PIDS {
            capacity = if needed > MAX_PIDS {
                capacity
            } else {
                capacity * 2
            };
            if capacity > MAX_PIDS {
                return None;
            }
            continue;
        }
        capacity = needed;
    }
}

/// 变体的对外产品名（错误文案用），与既有超时文案同源。
pub(crate) fn product_name(variant: WbVariant) -> &'static str {
    variant
        .windows_image_names()
        .first()
        .copied()
        .unwrap_or("WorkBuddy")
}
