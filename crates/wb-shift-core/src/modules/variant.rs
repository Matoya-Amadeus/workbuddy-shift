//! WorkBuddy 档位（国内版 / 国际版）的单一事实来源。
//!
//! 档位差异（域名、登录态文件、应用身份、数据根、能力声明）只允许从这里取，
//! 其它模块不得再出现档位相关字面量。缺省档位为 `Cn`，历史数据零迁移。

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

use crate::modules::config::{
    home_dir, CHECKIN_API_PREFIX, WORKBUDDY_API_ENDPOINT, WORKBUDDY_API_PREFIX, WORKBUDDY_PLATFORM,
};

/// 国际版 API 基址。
const AI_API_ENDPOINT: &str = "https://www.workbuddy.ai";
/// 国际版 OAuth `platform` 参数。
const AI_OAUTH_PLATFORM: &str = "workbuddy-ai";
/// 账号 / 响应 `domain` 判据：这些域的 apex 与其子域都视为国际版。
///
/// 两个产品域都要认：WorkBuddy 国际版写 `www.workbuddy.ai`，CodeBuddy 系（IDE / 插件 /
/// CLI）写 `www.codebuddy.ai`，而导入的第三方号池里 `domain` 常常就是**唯一**档位线索。
/// 只认 `.workbuddy.ai` 时，`www.codebuddy.ai` 会被判成国内版并写进国内桶，切号就会打到
/// 错误的客户端。
const AI_DOMAIN_APEXES: [&str; 2] = ["workbuddy.ai", "codebuddy.ai"];
/// 国际版 billing 接口前缀（实测形态；国内版为 config 里的 `/v2/billing/meter`）。
const AI_BILLING_PREFIX: &str = "/billing/meter";

/// CodeBuddy 系产品域：国内版（客户端 `product.json` 的 internalDomain 成员）。
const CN_CODEBUDDY_DOMAIN: &str = "www.codebuddy.cn";
/// CodeBuddy 系产品域：国际版（客户端 `product.json` 的 externalDomain 成员）。
const AI_CODEBUDDY_DOMAIN: &str = "www.codebuddy.ai";

const CN_AUTH_FILE_NAME: &str = "workbuddy-desktop.info";
const AI_AUTH_FILE_NAME: &str = "workbuddy-desktop-ai.info";
const CN_DATA_ROOT: &str = ".workbuddy";
const AI_DATA_ROOT: &str = ".workbuddy-ai";

/// Windows **安装/启动名**：启动器与注册表 probe、兜底候选、默认路径都用它。
const CN_WINDOWS_IMAGES: [&str; 1] = ["WorkBuddy"];
const AI_WINDOWS_IMAGES: [&str; 1] = ["WorkBuddyAI"];

/// Windows **运行中进程映像名**（与安装名分开，见 [`WbVariant::windows_process_image_names`]）。
///
/// 国内版客户端由启动器 `WorkBuddy.exe` 拉起，真正持续运行的是
/// `<root>\versions\<ver>\WorkBuddy-app.exe`（2026-11-29 本机实测：8 个进程全部是 `-app`，
/// `tasklist /FI "IMAGENAME eq WorkBuddy.exe"` 为空集）。只认安装名会让
/// 「运行中」判定全线失灵（页头、切号关进程、会话复制门禁、存储清理锁、诊断、托盘）。
///
/// 只做**精确等价**匹配，不得改成前缀/子串：本机同时存在 `workbuddy-cu`、
/// `workbuddy-cua`（computer-use 插件）与 `workbuddy-shift-desktop`（本工具），
/// 模糊匹配会把它们当成客户端。
///
/// 国际版同样由启动器 `WorkBuddyAI.exe` 拉起 `versions\<ver>\WorkBuddyAI-app.exe`
/// （2026-12-23 Windows 测试机安装 WorkBuddy AI 5.12.5 实测：运行中进程全部是 `WorkBuddyAI-app.exe`，
/// `WorkBuddyAI.exe` 进程为空集）。
const CN_WINDOWS_PROCESS_IMAGES: [&str; 2] = ["WorkBuddy", "WorkBuddy-app"];
const AI_WINDOWS_PROCESS_IMAGES: [&str; 2] = ["WorkBuddyAI", "WorkBuddyAI-app"];

const CN_MACOS_APPS: [&str; 1] = ["WorkBuddy.app"];
const AI_MACOS_APPS: [&str; 1] = ["WorkBuddy AI.app"];
const CN_MACOS_BUNDLE_ID: &str = "com.tencent.workbuddy.mac";
const AI_MACOS_BUNDLE_ID: &str = "com.workbuddy.workbuddy-ai";

const CN_LINUX_APP: &str = "/usr/bin/workbuddy";
const AI_LINUX_APP: &str = "/usr/bin/workbuddy-ai";

/// 目标平台。登录态文件目录按平台分支；显式取值便于单测覆盖三平台。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // 非当前平台的变体只在本模块单测中构造
pub(crate) enum HostOs {
    Macos,
    Windows,
    Linux,
}

impl HostOs {
    pub(crate) fn current() -> Self {
        #[cfg(target_os = "macos")]
        return Self::Macos;
        #[cfg(target_os = "windows")]
        return Self::Windows;
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        return Self::Linux;
    }
}

/// CodeBuddy 扩展数据根（`…/CodeBuddyExtension/Data`，按平台不同）。
///
/// 两个消费者必须同源：登录态文件（[`WbVariant::auth_file_path_at`]）与 Token 统计里的
/// IDE 用量。家目录由调用方注入，因此 `WB_SHIFT_HOME` 的沙箱重定向对两者同时生效——
/// 早期统计侧用 `dirs::data_local_dir()` 自己拼路径，沙箱里 IDE 一栏读的是真实用户数据。
pub(crate) fn extension_data_dir_at(home: &Path, os: HostOs) -> PathBuf {
    let dir = match os {
        HostOs::Macos => "Library/Application Support/CodeBuddyExtension/Data",
        HostOs::Windows => "AppData/Local/CodeBuddyExtension/Data",
        HostOs::Linux => ".local/share/CodeBuddyExtension/Data",
    };
    home.join(dir)
}

/// 注入 CodeBuddy 系目标（VS Code 扩展 / CN IDE / 国际版 IDE）前的产品域规范化。
///
/// WorkBuddy 客户端首次登录写下的 `www.workbuddy.{cn,ai}` 不在 CodeBuddy 客户端
/// `product.json` 的 internalDomain / externalDomain 列表里，扩展会把它归类为
/// `selfhosted`——该分支会读取「企业版端点」设置（`enterpriseEndpoint`），用户一旦配置
/// 就会把请求打到那个端点。这里只映射两个已知产品域；其它域（企业自建 / iOA /
/// cloudHosted / 已是 codebuddy 域）原样透传；空域按档位补产品默认域（避免国际版账号
/// 空域回落到国内默认端点）。WorkBuddy 桌面目标不经过这里，保持原域。
pub fn codebuddy_domain_for(domain: &str, variant: WbVariant) -> String {
    let trimmed = domain.trim();
    if trimmed.is_empty() {
        return variant.codebuddy_domain().to_string();
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "www.workbuddy.cn" | "workbuddy.cn" => CN_CODEBUDDY_DOMAIN.to_string(),
        "www.workbuddy.ai" | "workbuddy.ai" => AI_CODEBUDDY_DOMAIN.to_string(),
        _ => trimmed.to_string(),
    }
}

/// 域名是否为国际版域：命中 apex 本身或其子域，其余一律不算。
///
/// 判据是**标签边界**的后缀匹配（`workbuddy.ai` / `codebuddy.ai`），因此
/// `www.workbuddy.ai.evil.com`、`notworkbuddy.ai` 都不会被误判成国际版；
/// 大小写与前后空白先归一。
fn has_ai_domain_suffix(domain: &str) -> bool {
    let domain = domain.trim().to_ascii_lowercase();
    if domain.is_empty() {
        return false;
    }
    AI_DOMAIN_APEXES.iter().any(|apex| {
        domain == *apex
            || domain
                .strip_suffix(apex)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

/// WorkBuddy 档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WbVariant {
    /// 国内版。
    Cn,
    /// 国际版。
    Ai,
}

impl WbVariant {
    /// 全部档位（遍历入口，如按档位轮询/展示）。
    pub const ALL: [WbVariant; 2] = [WbVariant::Cn, WbVariant::Ai];

    /// 档位名。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cn => "cn",
            Self::Ai => "ai",
        }
    }

    /// 面向用户的档位中文标签（错误文案 / 提示语**唯一**来源）。
    ///
    /// 与 [`Self::as_str`] 的分工：`as_str` 是持久化与接口取值（`cn` / `ai`，稳定契约），
    /// 这个是给人看的话。两个宿主与 core 的错误文案都必须用它——各处各写一份 match
    /// 迟早会出现同一句话在 Tauri 与 WebUI 里叫法不同（历史上 `oauth` 与 `relogin`
    /// 就各有一份，走查时才收敛到这里）。
    pub fn label(self) -> &'static str {
        match self {
            Self::Cn => "国内版",
            Self::Ai => "国际版",
        }
    }

    /// 解析档位字符串；未知/空/缺省一律回落国内版（向后兼容）。
    pub fn parse(raw: Option<&str>) -> Self {
        match raw
            .map(str::trim)
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "ai" | "intl" | "global" => Self::Ai,
            _ => Self::Cn,
        }
    }

    /// **严格**解析档位：只接受 `cn` / `ai`（大小写不敏感，允许首尾空白），其它返回 `None`。
    ///
    /// 与 [`Self::parse`] 的分工：`parse` 面向历史数据与缺省值（非法值回落国内版，保证
    /// 向后兼容）；这个面向**用户提交的参数**（接口里的 `variant`），非法值必须由宿主
    /// 变成 400 / 错误提示，而不是悄悄当成国内版去探测另一个客户端。
    pub fn parse_strict(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "cn" => Some(Self::Cn),
            "ai" => Some(Self::Ai),
            _ => None,
        }
    }

    /// 解析**用户提交**的档位参数（两个宿主共用）。
    ///
    /// 分工：未提交（`None`）或空串 → 国内版，保持改造前「不带 variant 就是国内版」的
    /// 行为；明确提交的值必须合法，非法值返回面向用户的中文错误。
    ///
    /// 错误文案只写这一份：Tauri 把它变成 `Err(String)`（前端行内展示），HTTP 把它变成
    /// 400 + `{ ok: false, error }`。两侧各写一套文案会让同一个非法输入报不同的话。
    pub fn parse_submitted(raw: Option<&str>) -> Result<Self, String> {
        match raw.map(str::trim) {
            None | Some("") => Ok(Self::Cn),
            Some(value) => Self::parse_strict(value)
                .ok_or_else(|| format!("未知的档位：{value}（只接受 cn / ai）")),
        }
    }

    /// 从账号记录判定档位：显式 `variant` 字段优先，其次 `domain` 后缀兜底。
    pub fn from_account(acc: &Value) -> Self {
        if let Some(raw) = acc.get("variant").and_then(Value::as_str).map(str::trim) {
            if !raw.is_empty() {
                return Self::parse(Some(raw));
            }
        }
        if has_ai_domain_suffix(acc.get("domain").and_then(Value::as_str).unwrap_or("")) {
            Self::Ai
        } else {
            Self::Cn
        }
    }

    /// 域名是否与本档位相符。
    ///
    /// 国际版期望 `workbuddy.ai` / `codebuddy.ai` 的 apex 或子域，国内版期望不是这两个
    /// （包括 `www.codebuddy.cn` 与企业自建域）；空域名无法判定，视为相符（由调用方按
    /// 各自的兼容策略决定是否放行）。
    pub fn matches_domain(self, domain: &str) -> bool {
        let domain = domain.trim();
        if domain.is_empty() {
            return true;
        }
        match self {
            Self::Ai => has_ai_domain_suffix(domain),
            Self::Cn => !has_ai_domain_suffix(domain),
        }
    }

    // -----------------------------------------------------------------------
    // 网络
    // -----------------------------------------------------------------------

    /// API 基址。
    pub fn api_endpoint(self) -> &'static str {
        match self {
            Self::Cn => WORKBUDDY_API_ENDPOINT,
            Self::Ai => AI_API_ENDPOINT,
        }
    }

    /// 设备码流程接口前缀（两档位相同）。
    pub fn api_prefix(self) -> &'static str {
        WORKBUDDY_API_PREFIX
    }

    /// CodeBuddy 系目标的规范产品域（注入会话时使用）。
    pub fn codebuddy_domain(self) -> &'static str {
        match self {
            Self::Cn => CN_CODEBUDDY_DOMAIN,
            Self::Ai => AI_CODEBUDDY_DOMAIN,
        }
    }

    /// OAuth `platform` 参数。
    pub fn oauth_platform(self) -> &'static str {
        match self {
            Self::Cn => WORKBUDDY_PLATFORM,
            Self::Ai => AI_OAUTH_PLATFORM,
        }
    }

    /// billing 接口路径候选（顺序即回落顺序）。
    ///
    /// 国内版只返回给定路径本身，与改造前逐字一致；国际版实测走
    /// `/billing/meter/...`，故先试去掉 `/v2` 的形态，再回落 `/v2/...`。
    /// **只有 HTTP 404 才允许换下一个候选**（401/10085/传输错误都不是路径问题）。
    pub fn billing_paths(self, path: &str) -> Vec<String> {
        match self {
            Self::Cn => vec![path.to_string()],
            Self::Ai => {
                let primary = path
                    .strip_prefix(CHECKIN_API_PREFIX)
                    .map(|rest| format!("{AI_BILLING_PREFIX}{rest}"))
                    .unwrap_or_else(|| path.to_string());
                let fallback = format!("/v2{primary}");
                if fallback == primary {
                    vec![primary]
                } else {
                    vec![primary, fallback]
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // 本地
    // -----------------------------------------------------------------------
    /// 官方登录态文件路径（读侧：当前生效的那一份）。
    ///
    /// 国内版客户端 5.13.0（2026-12-09）与国际版客户端 5.13.4（2026-12-25 实测，Windows
    /// 与 macOS 均如此）都把登录态从扩展数据根迁到客户端数据根下的 `auth/`（迁移标记
    /// `<name>.migrated`），此后**不再读旧位置**：写旧位置切号无效，读旧位置得到的
    /// 「当前账号」也与客户端不一致（CN 5.13 于 2026-12-10、AI 5.13.4 于 2026-12-25
    /// 实测）。因此两档位都按客户端留下的迁移痕迹选择新位置；尚未迁移的老客户端保持
    /// 旧位置。
    pub fn auth_file_path(self) -> PathBuf {
        self.auth_file_path_at(&home_dir(), HostOs::current())
    }

    fn auth_file_path_at(self, home: &Path, os: HostOs) -> PathBuf {
        let legacy = self.legacy_auth_file_path_at(home, os);
        if self.is_migrated_auth_layout_at(home, os) {
            self.migrated_auth_file_path_at(home)
        } else {
            legacy
        }
    }

    /// 当前档位是否已经处在「登录态迁到 `<data_root>/auth/`」布局（CN 5.13 / AI 5.13.4）。
    ///
    /// 两条判据任一成立即可，**都只依赖客户端留下的痕迹**：
    /// - 新位置文件存在：客户端已在新位置落过凭据（最直接）；
    /// - 任一侧的 `<name>.migrated` 标记存在：迁移时由客户端写下。退出登录会清掉
    ///   认证文件，但标记不会，所以它比「文件存在」更耐久。
    ///
    /// 为什么**不**把「新目录存在」也算进来：`<data_root>`（`~/.workbuddy`）同时被
    /// 其它组件使用，一个同名 `auth/` 目录不足以证明客户端已迁移；而误判的代价是
    /// 老版本客户端从此被写到它不读的位置，切号静默失效。宁可漏判时不写新位置，
    /// 也不要错判时写坏老用户的切号。
    fn is_migrated_auth_layout_at(self, home: &Path, os: HostOs) -> bool {
        let migrated = self.migrated_auth_file_path_at(home);
        if migrated.exists() {
            return true;
        }
        for base in [&migrated, &self.legacy_auth_file_path_at(home, os)] {
            // 迁移标记是「完整文件名 + .migrated」，不能替换 `.info` 扩展名。
            let mut marker = base.as_os_str().to_os_string();
            marker.push(".migrated");
            if Path::new(&marker).exists() {
                return true;
            }
        }
        false
    }

    /// 旧位置：扩展数据根下的 `Public/auth/<name>`（5.13 之前；尚未迁移的客户端仍用）。
    fn legacy_auth_file_path_at(self, home: &Path, os: HostOs) -> PathBuf {
        // 平台目录口径与 IDE 用量统计共用 `extension_data_dir_at`：两处必须同源，
        // 否则沙箱里会变成「登录态读沙箱、统计读真实家目录」的一半隔离。
        extension_data_dir_at(home, os)
            .join("Public")
            .join("auth")
            .join(self.auth_file_name())
    }

    /// 旧登录态目录（`<…>/CodeBuddyExtension/Data/Public/auth`）。
    ///
    /// 桌面端迁移前的认证文件与 IDE 扩展宿主的本地登录态文件
    /// （`Tencent-Cloud.genie-ide*.info`）共用这个目录。
    pub fn legacy_public_auth_dir() -> PathBuf {
        extension_data_dir_at(&home_dir(), HostOs::current())
            .join("Public")
            .join("auth")
    }

    /// 5.13 迁移后的新位置：客户端数据根下的 `auth/<name>`。
    fn migrated_auth_file_path_at(self, home: &Path) -> PathBuf {
        self.data_root_at(home)
            .join("auth")
            .join(self.auth_file_name())
    }

    /// 切号写回的目标集合。
    ///
    /// - 已迁移 → 只写新位置（客户端只读它；旧位置保持逐字节不变，仍是用户的现场）；
    /// - 未迁移 → 只写旧位置，**绝不创建 `<data_root>/auth/`**。
    ///
    /// 最后一条是「老版本必须照常可用」的硬约束：旧版客户端只读旧位置，如果在它机器上
    /// 顺手建出新目录，下一次切号就会被误判成「已迁移」而只写新位置，于是从第二次切号
    /// 起静默失效。因此不存在「两份都写」的分支。
    pub fn auth_file_write_targets(self) -> Vec<PathBuf> {
        self.auth_file_write_targets_at(&home_dir(), HostOs::current())
    }

    fn auth_file_write_targets_at(self, home: &Path, os: HostOs) -> Vec<PathBuf> {
        let legacy = self.legacy_auth_file_path_at(home, os);
        if !self.is_migrated_auth_layout_at(home, os) {
            return vec![legacy];
        }
        vec![self.migrated_auth_file_path_at(home)]
    }

    /// 登录态文件名。
    fn auth_file_name(self) -> &'static str {
        match self {
            Self::Cn => CN_AUTH_FILE_NAME,
            Self::Ai => AI_AUTH_FILE_NAME,
        }
    }

    /// 切换前备份文件名（两档位可区分，避免同名互相覆盖）。
    pub fn backup_file_name(self, ts: &str) -> String {
        let stem = self.auth_file_name().trim_end_matches(".info");
        format!("{stem}.{ts}.info")
    }

    /// 客户端数据根。
    pub fn data_root(self) -> PathBuf {
        self.data_root_at(&home_dir())
    }

    /// 客户端数据根（家目录由调用方注入）。
    ///
    /// 与 [`Self::data_root`] 分开是为了让「数据根怎么算」能脱离环境变量单测：统计等
    /// 模块注入一个临时家目录后，可以断言结果全部落在注入的目录下，而不是真的去读
    /// 用户家目录（见 `token_stats::stats_roots_at` 的沙箱断言）。
    pub fn data_root_at(self, home: &Path) -> PathBuf {
        home.join(match self {
            Self::Cn => CN_DATA_ROOT,
            Self::Ai => AI_DATA_ROOT,
        })
    }

    /// exe 路径缓存的分键（与档位名同形，独立方法便于将来单独演进盘上格式）。
    pub fn exe_cache_key(self) -> &'static str {
        self.as_str()
    }

    // -----------------------------------------------------------------------
    // 应用身份
    // -----------------------------------------------------------------------

    /// Windows **安装/启动名**（精确等价匹配，忽略 `.exe` 与大小写）。
    ///
    /// 只用于「启动哪个程序、去哪找安装」：`launch_workbuddy` 的默认 exe、
    /// 注册表 probe、兜底候选目录、默认安装路径。**不要**用它判断进程是否在运行，
    /// 运行中的映像名见 [`Self::windows_process_image_names`]。
    pub fn windows_image_names(self) -> &'static [&'static str] {
        match self {
            Self::Cn => &CN_WINDOWS_IMAGES,
            Self::Ai => &AI_WINDOWS_IMAGES,
        }
    }

    /// Windows **运行中进程**的映像名（精确等价匹配，忽略 `.exe` 与大小写）。
    ///
    /// 与 [`Self::windows_image_names`] 分开是有意的：国内版真正运行的是
    /// `versions\<ver>\WorkBuddy-app.exe`，但缓存、注册表与候选路径必须仍指向启动器
    /// `WorkBuddy.exe`——把 `-app` 写进缓存会绕过启动器的版本管理。
    pub fn windows_process_image_names(self) -> &'static [&'static str] {
        match self {
            Self::Cn => &CN_WINDOWS_PROCESS_IMAGES,
            Self::Ai => &AI_WINDOWS_PROCESS_IMAGES,
        }
    }

    /// macOS app 名（候选目录与进程模式的主名）。
    pub fn macos_app_names(self) -> &'static [&'static str] {
        match self {
            Self::Cn => &CN_MACOS_APPS,
            Self::Ai => &AI_MACOS_APPS,
        }
    }

    /// macOS 优雅退出用的 bundle id。
    pub fn macos_bundle_id(self) -> &'static str {
        match self {
            Self::Cn => CN_MACOS_BUNDLE_ID,
            Self::Ai => AI_MACOS_BUNDLE_ID,
        }
    }

    /// macOS app 路径探测全失败时的回落路径。
    pub fn macos_default_app_path(self) -> PathBuf {
        Path::new("/Applications").join(self.macos_app_names()[0])
    }

    /// Linux 默认可执行文件路径。
    pub fn linux_app_path(self) -> PathBuf {
        PathBuf::from(match self {
            Self::Cn => CN_LINUX_APP,
            Self::Ai => AI_LINUX_APP,
        })
    }

    /// Linux 进程查询模式。
    ///
    /// 仅保留给历史调用方；新的进程识别一律不用整条命令行子串匹配（issue #82），
    /// 精确身份判定见 [`Self::linux_process_exe_name`] 与 `process::linux_proc`。
    pub fn linux_process_pattern(self) -> &'static str {
        match self {
            Self::Cn => "workbuddy",
            Self::Ai => "workbuddy-ai",
        }
    }

    /// Linux 目标进程的**可执行文件名**（精确等值匹配，不做命令行子串匹配）。
    ///
    /// 判定基准是 `/proc/<pid>/exe` 的真实路径文件名；`workbuddy` 不得命中
    /// `workbuddy-ai`，反之亦然（精确等值天然隔离两个档位）。
    pub fn linux_process_exe_name(self) -> &'static str {
        match self {
            Self::Cn => "workbuddy",
            Self::Ai => "workbuddy-ai",
        }
    }

    // -----------------------------------------------------------------------
    // 能力声明
    // -----------------------------------------------------------------------

    /// 成长中心（派猫猫旅行）仅国内版开放。
    pub fn supports_travel(self) -> bool {
        matches!(self, Self::Cn)
    }

    /// 该档位是否支持签到（两档都支持：国际版与国内版是同一族 billing 接口）。
    ///
    /// 国际版的**自动签到**另由配置里的 `ai_enabled` 独立开关控制（默认关闭，见
    /// `checkin::allows_auto_checkin`）：这里的 `true` 只表示「该档位有签到能力」，
    /// 手动签到、状态查询与打开展示都不受该开关限制。
    pub fn supports_checkin(self) -> bool {
        matches!(self, Self::Cn | Self::Ai)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_is_backward_compatible() {
        assert_eq!(WbVariant::parse(None), WbVariant::Cn);
        assert_eq!(WbVariant::parse(Some("")), WbVariant::Cn);
        assert_eq!(WbVariant::parse(Some("   ")), WbVariant::Cn);
        assert_eq!(WbVariant::parse(Some("cn")), WbVariant::Cn);
        assert_eq!(WbVariant::parse(Some(" CN ")), WbVariant::Cn);
        assert_eq!(WbVariant::parse(Some("unknown")), WbVariant::Cn);
        assert_eq!(WbVariant::parse(Some("ai")), WbVariant::Ai);
        assert_eq!(WbVariant::parse(Some("AI")), WbVariant::Ai);
        assert_eq!(WbVariant::parse(Some("intl")), WbVariant::Ai);
        assert_eq!(WbVariant::parse(Some("global")), WbVariant::Ai);
    }

    #[test]
    fn parse_strict_rejects_unknown_values() {
        assert_eq!(WbVariant::parse_strict("cn"), Some(WbVariant::Cn));
        assert_eq!(WbVariant::parse_strict(" CN "), Some(WbVariant::Cn));
        assert_eq!(WbVariant::parse_strict("ai"), Some(WbVariant::Ai));
        assert_eq!(WbVariant::parse_strict("AI"), Some(WbVariant::Ai));
        // 宽松解析接受的历史别名与空值，严格解析一律拒绝：用户提交的档位不能猜。
        assert_eq!(WbVariant::parse_strict(""), None);
        assert_eq!(WbVariant::parse_strict("   "), None);
        assert_eq!(WbVariant::parse_strict("intl"), None);
        assert_eq!(WbVariant::parse_strict("global"), None);
        assert_eq!(WbVariant::parse_strict("unknown"), None);
    }

    #[test]
    fn parse_submitted_defaults_but_rejects_typos() {
        // 未提交 / 空串：保持改造前行为（国内版）。
        assert_eq!(WbVariant::parse_submitted(None), Ok(WbVariant::Cn));
        assert_eq!(WbVariant::parse_submitted(Some("")), Ok(WbVariant::Cn));
        assert_eq!(WbVariant::parse_submitted(Some("  ")), Ok(WbVariant::Cn));
        assert_eq!(WbVariant::parse_submitted(Some(" cn ")), Ok(WbVariant::Cn));
        assert_eq!(WbVariant::parse_submitted(Some("AI")), Ok(WbVariant::Ai));
        // 明确提交的非法值必须报错，而不是悄悄当成国内版去探测另一个客户端。
        let error = WbVariant::parse_submitted(Some("intl")).expect_err("非法档位必须报错");
        assert!(error.contains("intl"), "错误文案要带原值：{error}");
        assert!(error.contains("cn"), "错误文案要说明可接受值：{error}");
    }

    #[test]
    fn from_account_prefers_explicit_field_then_domain() {
        assert_eq!(WbVariant::from_account(&json!({})), WbVariant::Cn);
        assert_eq!(
            WbVariant::from_account(&json!({"domain": "www.codebuddy.cn"})),
            WbVariant::Cn
        );
        assert_eq!(
            WbVariant::from_account(&json!({"variant": "ai"})),
            WbVariant::Ai
        );
        assert_eq!(
            WbVariant::from_account(&json!({"variant": "cn", "domain": "www.workbuddy.ai"})),
            WbVariant::Cn,
            "显式字段优先于域名兜底"
        );
        assert_eq!(
            WbVariant::from_account(&json!({"variant": "  ", "domain": "www.workbuddy.ai"})),
            WbVariant::Ai,
            "字段为空时回落域名判定"
        );
        assert_eq!(
            WbVariant::from_account(&json!({"domain": "www.workbuddy.ai"})),
            WbVariant::Ai
        );
        assert_eq!(
            WbVariant::from_account(&json!({"domain": "www.workbuddy.ai.evil.com"})),
            WbVariant::Cn,
            "只认后缀，不允许相似域名误判"
        );
    }

    /// issue #232 导出号池兼容：`domain` 是导入时唯一的档位线索，CodeBuddy 国际版域
    /// （含 apex）也必须判成国际版，否则账号会被写进国内桶、切号打到错误的客户端。
    #[test]
    fn from_account_recognizes_both_ai_product_domains() {
        for domain in [
            "www.codebuddy.ai",
            "codebuddy.ai",
            "workbuddy.ai",
            " www.codebuddy.ai ",
            "WWW.CODEBUDDY.AI",
        ] {
            assert_eq!(
                WbVariant::from_account(&json!({ "domain": domain })),
                WbVariant::Ai,
                "`{domain}` 应为国际版"
            );
        }

        // 相似域名仍不得误判（后缀必须落在标签边界上）。
        for domain in [
            "www.codebuddy.ai.evil.com",
            "www.workbuddy.ai.evil.com",
            "notcodebuddy.ai",
        ] {
            assert_eq!(
                WbVariant::from_account(&json!({ "domain": domain })),
                WbVariant::Cn,
                "`{domain}` 不应被判成国际版"
            );
        }

        // 回归：显式 `variant` 仍优先于域名兜底。
        assert_eq!(
            WbVariant::from_account(&json!({"variant": "cn", "domain": "www.codebuddy.ai"})),
            WbVariant::Cn,
            "显式字段优先于域名判定"
        );
    }

    #[test]
    fn serde_round_trip_uses_lowercase_names() {
        assert_eq!(serde_json::to_string(&WbVariant::Cn).unwrap(), "\"cn\"");
        assert_eq!(serde_json::to_string(&WbVariant::Ai).unwrap(), "\"ai\"");
        assert_eq!(
            serde_json::from_str::<WbVariant>("\"ai\"").unwrap(),
            WbVariant::Ai
        );
        assert_eq!(WbVariant::ALL.map(|v| v.as_str()), ["cn", "ai"]);
    }

    #[test]
    fn auth_file_path_covers_three_platforms() {
        let home = Path::new("/home/tester");
        // 比较 Path 而非 to_string_lossy：Windows 的 Path::join 产出 `\` 分隔符，
        // 写死正斜杠的字符串断言会在 Windows 上失败——分隔符不是被测行为的一部分。
        let cn = WbVariant::Cn.legacy_auth_file_path_at(home, HostOs::Macos);
        assert_eq!(
            cn,
            home.join("Library/Application Support/CodeBuddyExtension/Data/Public/auth")
                .join("workbuddy-desktop.info")
        );
        let cn_win = WbVariant::Cn.legacy_auth_file_path_at(home, HostOs::Windows);
        assert_eq!(
            cn_win,
            home.join("AppData/Local/CodeBuddyExtension/Data/Public/auth")
                .join("workbuddy-desktop.info")
        );
        let cn_linux = WbVariant::Cn.legacy_auth_file_path_at(home, HostOs::Linux);
        assert_eq!(
            cn_linux,
            home.join(".local/share/CodeBuddyExtension/Data/Public/auth")
                .join("workbuddy-desktop.info")
        );

        for os in [HostOs::Macos, HostOs::Windows, HostOs::Linux] {
            let ai = WbVariant::Ai.legacy_auth_file_path_at(home, os);
            assert!(
                ai.to_string_lossy().ends_with("workbuddy-desktop-ai.info"),
                "国际版文件名: {ai:?}"
            );
            assert_eq!(
                ai.parent(),
                WbVariant::Cn.legacy_auth_file_path_at(home, os).parent(),
                "两档位同目录不同文件"
            );
        }
    }

    /// 扩展数据根的三平台口径。
    ///
    /// `extension_data_dir_at` 是从 `auth_file_path_at` 里搬出来的共用口径：这里逐条
    /// 断言它等于登录态用例里写死的同一批期望值，再反向确认登录态文件仍落在它下面
    /// （搬动零行为变化 + 统计侧从此与登录态同源）。
    #[test]
    fn extension_data_dir_matches_platform_conventions() {
        let home = Path::new("/home/tester");
        for (os, expected) in [
            (
                HostOs::Macos,
                "Library/Application Support/CodeBuddyExtension/Data",
            ),
            (HostOs::Windows, "AppData/Local/CodeBuddyExtension/Data"),
            (HostOs::Linux, ".local/share/CodeBuddyExtension/Data"),
        ] {
            let dir = extension_data_dir_at(home, os);
            assert_eq!(dir, home.join(expected), "扩展数据根口径不符: {os:?}");

            for (variant, file_name) in [
                (WbVariant::Cn, CN_AUTH_FILE_NAME),
                (WbVariant::Ai, AI_AUTH_FILE_NAME),
            ] {
                let auth = variant.legacy_auth_file_path_at(home, os);
                assert!(
                    auth.starts_with(&dir),
                    "登录态不在数据根下: {}",
                    auth.display()
                );
                assert_eq!(auth, dir.join("Public").join("auth").join(file_name));
            }
        }
    }

    /// 回归：旧位置路径与本模块改造前逐字一致（不依赖磁盘状态）。
    #[test]
    fn legacy_auth_path_keeps_cn_default() {
        #[cfg(target_os = "macos")]
        let legacy = home_dir()
            .join("Library/Application Support/CodeBuddyExtension/Data/Public/auth/workbuddy-desktop.info");
        #[cfg(target_os = "windows")]
        let legacy = home_dir()
            .join("AppData/Local/CodeBuddyExtension/Data/Public/auth/workbuddy-desktop.info");
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let legacy = home_dir()
            .join(".local/share/CodeBuddyExtension/Data/Public/auth/workbuddy-desktop.info");

        let cn = WbVariant::Cn.legacy_auth_file_path_at(&home_dir(), HostOs::current());
        let ai = WbVariant::Ai.legacy_auth_file_path_at(&home_dir(), HostOs::current());
        assert_eq!(cn, legacy);
        assert_ne!(cn, ai);
    }

    /// 临时家目录夹具：判据要用到 `exists()`，必须落盘；绝不触碰真实家目录。
    struct TempHome(PathBuf);

    impl TempHome {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "workbuddy-shift-variant-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&path).expect("创建临时目录");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn touch(&self, relative: &str) -> PathBuf {
            let target = self.0.join(relative);
            let parent = target.parent().expect("有父目录");
            std::fs::create_dir_all(parent).expect("创建父目录");
            std::fs::write(&target, "{}").expect("写入占位文件");
            target
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 国内版优先新位置：5.13 迁移后客户端只读 `<data_root>/auth/<name>`，
    /// 写旧位置切号无效、读旧位置与客户端不一致（2026-12-10 本机实证）。
    #[test]
    fn cn_auth_path_prefers_migrated_location_when_present() {
        let home = TempHome::new();
        let migrated = home.touch(".workbuddy/auth/workbuddy-desktop.info");

        let read = WbVariant::Cn.auth_file_path_at(home.path(), HostOs::Windows);
        assert_eq!(read, migrated, "读侧必须走新位置");
        let targets = WbVariant::Cn.auth_file_write_targets_at(home.path(), HostOs::Windows);
        assert_eq!(targets, vec![migrated], "写侧只写新位置");
    }

    /// 只有旧位置存在（老客户端）：读写都保持改造前行为。
    #[test]
    fn cn_auth_path_falls_back_to_legacy_when_only_legacy_exists() {
        let home = TempHome::new();
        let legacy =
            home.touch("AppData/Local/CodeBuddyExtension/Data/Public/auth/workbuddy-desktop.info");

        let read = WbVariant::Cn.auth_file_path_at(home.path(), HostOs::Windows);
        assert_eq!(read, legacy);
        let targets = WbVariant::Cn.auth_file_write_targets_at(home.path(), HostOs::Windows);
        assert_eq!(targets, vec![legacy]);
    }

    /// 两份都不存在（从未登录过）：只写旧位置，**不得**顺手建出新目录。
    ///
    /// 这是老版本可用性的关键：若在这里创建 `<data_root>/auth/`，下一次切号会被
    /// 目录判据误判成「已迁移」而只写新位置，旧版客户端从第二次切号起就再也切不动。
    #[test]
    fn cn_write_targets_fall_back_to_legacy_and_never_create_new_dir() {
        let home = TempHome::new();
        let migrated = WbVariant::Cn.migrated_auth_file_path_at(home.path());
        let legacy = WbVariant::Cn.legacy_auth_file_path_at(home.path(), HostOs::Windows);

        let targets = WbVariant::Cn.auth_file_write_targets_at(home.path(), HostOs::Windows);
        assert_eq!(targets, vec![legacy.clone()], "只能写旧位置");
        let read = WbVariant::Cn.auth_file_path_at(home.path(), HostOs::Windows);
        assert_eq!(read, legacy, "读写必须同源");
        assert!(
            !migrated.parent().expect("有父目录").exists(),
            "不得创建客户端的新目录（否则下次会被误判为已迁移）"
        );
    }

    /// 迁移标记单独存在就足以判定「已迁移」：客户端退出登录会清掉认证文件，
    /// 但标记留在盘上；这时写旧位置等于没写。
    #[test]
    fn cn_migration_marker_alone_counts_as_migrated() {
        let home = TempHome::new();
        let legacy =
            home.touch("AppData/Local/CodeBuddyExtension/Data/Public/auth/workbuddy-desktop.info");
        // 标记是「完整文件名 + .migrated」，与 .logged-out 同一命名规则。
        let mut marker = legacy.as_os_str().to_os_string();
        marker.push(".migrated");
        std::fs::write(PathBuf::from(&marker), "1").expect("写入迁移标记");

        let migrated = WbVariant::Cn.migrated_auth_file_path_at(home.path());
        let targets = WbVariant::Cn.auth_file_write_targets_at(home.path(), HostOs::Windows);
        assert_eq!(targets, vec![migrated.clone()], "有标记就只写新位置");
        assert_eq!(
            WbVariant::Cn.auth_file_path_at(home.path(), HostOs::Windows),
            migrated
        );
    }

    /// 仅有一个同名的 `auth/` 目录**不算**迁移。
    ///
    /// `<data_root>`（`~/.workbuddy`）同时被其它组件使用，一个同名目录不足以证明
    /// 客户端已经迁移；误判会让老版本客户端从此被写到它不读的位置。
    #[test]
    fn cn_auth_dir_alone_does_not_count_as_migrated() {
        let home = TempHome::new();
        std::fs::create_dir_all(home.path().join(".workbuddy/auth")).expect("创建新目录");
        let legacy = WbVariant::Cn.legacy_auth_file_path_at(home.path(), HostOs::Windows);

        assert_eq!(
            WbVariant::Cn.auth_file_path_at(home.path(), HostOs::Windows),
            legacy,
            "只有目录时必须回落旧位置"
        );
        assert_eq!(
            WbVariant::Cn.auth_file_write_targets_at(home.path(), HostOs::Windows),
            vec![legacy.clone()]
        );
        assert!(
            !home
                .path()
                .join(".workbuddy/auth/workbuddy-desktop.info")
                .exists(),
            "不得往新目录里写东西"
        );
    }

    /// 国际版 5.13.4 迁移后同样优先新位置（Windows / macOS 实测都在 `<data_root>/auth/` 下）。
    #[test]
    fn ai_auth_path_prefers_migrated_location_when_present() {
        let home = TempHome::new();
        let migrated = home.touch(".workbuddy-ai/auth/workbuddy-desktop-ai.info");
        for os in [HostOs::Macos, HostOs::Windows, HostOs::Linux] {
            assert_eq!(
                WbVariant::Ai.auth_file_path_at(home.path(), os),
                migrated,
                "读侧必须走新位置: {os:?}"
            );
            assert_eq!(
                WbVariant::Ai.auth_file_write_targets_at(home.path(), os),
                vec![migrated.clone()],
                "写侧只写新位置: {os:?}"
            );
        }
    }

    /// 国际版迁移标记单独存在也算已迁移（退出登录清掉 auth 文件后仍成立）。
    #[test]
    fn ai_migration_marker_alone_counts_as_migrated() {
        let home = TempHome::new();
        home.touch(".workbuddy-ai/auth/workbuddy-desktop-ai.info.migrated");
        let migrated = WbVariant::Ai.migrated_auth_file_path_at(home.path());
        assert_eq!(
            WbVariant::Ai.auth_file_path_at(home.path(), HostOs::Windows),
            migrated
        );
        assert_eq!(
            WbVariant::Ai.auth_file_write_targets_at(home.path(), HostOs::Windows),
            vec![migrated]
        );
    }

    /// 未迁移的国际版客户端（旧位置文件存在或只有 auth 目录）：保持旧位置，不建新目录。
    #[test]
    fn ai_auth_path_falls_back_to_legacy_without_migration_traces() {
        let home = TempHome::new();
        let legacy = WbVariant::Ai.legacy_auth_file_path_at(home.path(), HostOs::Windows);
        let migrated = WbVariant::Ai.migrated_auth_file_path_at(home.path());
        // 仅有 auth 目录不算迁移
        std::fs::create_dir_all(migrated.parent().expect("有父目录")).expect("创建新目录");
        assert_eq!(
            WbVariant::Ai.auth_file_path_at(home.path(), HostOs::Windows),
            legacy
        );
        assert_eq!(
            WbVariant::Ai.auth_file_write_targets_at(home.path(), HostOs::Windows),
            vec![legacy.clone()]
        );
        assert!(!migrated.exists(), "不得往新目录里写东西");
        // 只有旧位置文件时同样回落旧位置
        let legacy_touched = home
            .touch("AppData/Local/CodeBuddyExtension/Data/Public/auth/workbuddy-desktop-ai.info");
        assert_eq!(
            WbVariant::Ai.auth_file_path_at(home.path(), HostOs::Windows),
            legacy_touched
        );
        assert_eq!(
            WbVariant::Ai.auth_file_write_targets_at(home.path(), HostOs::Windows),
            vec![legacy]
        );
    }

    #[test]
    fn backup_file_names_are_distinguishable() {
        let cn = WbVariant::Cn.backup_file_name("2026-09-15T00-00-00Z");
        let ai = WbVariant::Ai.backup_file_name("2026-09-15T00-00-00Z");
        assert_eq!(cn, "workbuddy-desktop.2026-09-15T00-00-00Z.info");
        assert_eq!(ai, "workbuddy-desktop-ai.2026-09-15T00-00-00Z.info");
        assert_ne!(cn, ai);
    }

    #[test]
    fn data_root_and_cache_keys_are_distinguishable() {
        assert!(WbVariant::Cn.data_root().ends_with(CN_DATA_ROOT));
        assert!(WbVariant::Ai.data_root().ends_with(AI_DATA_ROOT));
        assert_ne!(WbVariant::Cn.data_root(), WbVariant::Ai.data_root());
        assert_eq!(WbVariant::Cn.exe_cache_key(), "cn");
        assert_eq!(WbVariant::Ai.exe_cache_key(), "ai");
    }

    /// 运行名与安装名必须分开：`-app` 只进「进程识别」，不进「启动/安装」。
    ///
    /// 否则缓存与注册表候选会写成 `versions\<ver>\WorkBuddy-app.exe`，绕过启动器
    /// 的版本管理；反过来只留安装名，则「运行中」判定永远为假（本机实测）。
    #[test]
    fn windows_process_images_include_versioned_app_without_touching_install_names() {
        assert_eq!(
            WbVariant::Cn.windows_process_image_names(),
            ["WorkBuddy", "WorkBuddy-app"].as_slice()
        );
        assert_eq!(
            WbVariant::Ai.windows_process_image_names(),
            ["WorkBuddyAI", "WorkBuddyAI-app"].as_slice(),
            "国际版 5.12.5 实测运行进程为 WorkBuddyAI-app.exe"
        );
        // 安装名保持启动器：`launch_workbuddy` 的 [0]、注册表 probe、默认路径都靠它。
        assert_eq!(
            WbVariant::Cn.windows_image_names(),
            ["WorkBuddy"].as_slice()
        );
        assert_eq!(
            WbVariant::Ai.windows_image_names(),
            ["WorkBuddyAI"].as_slice()
        );
    }

    #[test]
    fn network_and_identity_differ_by_variant() {
        assert_eq!(WbVariant::Cn.api_endpoint(), "https://www.codebuddy.cn");
        assert_eq!(WbVariant::Ai.api_endpoint(), "https://www.workbuddy.ai");
        assert_eq!(WbVariant::Cn.api_prefix(), "/v2/plugin");
        assert_eq!(WbVariant::Ai.api_prefix(), "/v2/plugin");
        assert_eq!(WbVariant::Cn.oauth_platform(), "workbuddy");
        assert_eq!(WbVariant::Ai.oauth_platform(), "workbuddy-ai");

        assert_eq!(
            WbVariant::Cn.windows_image_names(),
            ["WorkBuddy"].as_slice()
        );
        assert_eq!(
            WbVariant::Ai.windows_image_names(),
            ["WorkBuddyAI"].as_slice()
        );
        assert_eq!(
            WbVariant::Cn.macos_app_names(),
            ["WorkBuddy.app"].as_slice()
        );
        assert_eq!(
            WbVariant::Ai.macos_app_names(),
            ["WorkBuddy AI.app"].as_slice()
        );
        assert_eq!(WbVariant::Cn.macos_bundle_id(), "com.tencent.workbuddy.mac");
        assert_eq!(
            WbVariant::Ai.macos_bundle_id(),
            "com.workbuddy.workbuddy-ai"
        );
        // 断言父目录与文件名，而不是整串字符串：Windows 上 join 产出 `\`。
        let cn_app = WbVariant::Cn.macos_default_app_path();
        assert_eq!(cn_app.parent(), Some(Path::new("/Applications")));
        assert_eq!(cn_app.file_name().unwrap(), "WorkBuddy.app");
        let ai_app = WbVariant::Ai.macos_default_app_path();
        assert_eq!(ai_app.parent(), Some(Path::new("/Applications")));
        assert_eq!(ai_app.file_name().unwrap(), "WorkBuddy AI.app");
    }

    #[test]
    fn capability_declarations() {
        assert!(WbVariant::Cn.supports_travel());
        assert!(!WbVariant::Ai.supports_travel());
        // 两档都支持签到（国际版自动签到另由 `ai_enabled` 开关控制，默认关）。
        assert!(WbVariant::Cn.supports_checkin());
        assert!(WbVariant::Ai.supports_checkin());
    }

    #[test]
    fn billing_paths_keep_cn_single_and_order_ai_fallback() {
        // 国内版：与改造前逐字一致，只有一个候选。
        assert_eq!(
            WbVariant::Cn.billing_paths("/v2/billing/meter/daily-checkin"),
            vec!["/v2/billing/meter/daily-checkin"]
        );
        assert_eq!(
            WbVariant::Cn.billing_paths("/billing/meter/get-user-resource-summary"),
            vec!["/billing/meter/get-user-resource-summary"]
        );

        // 国际版：先 /billing/meter/...，404 才回落 /v2/billing/meter/...
        assert_eq!(
            WbVariant::Ai.billing_paths("/v2/billing/meter/daily-checkin"),
            vec![
                "/billing/meter/daily-checkin",
                "/v2/billing/meter/daily-checkin"
            ]
        );
        assert_eq!(
            WbVariant::Ai.billing_paths("/billing/meter/get-user-resource-summary"),
            vec![
                "/billing/meter/get-user-resource-summary",
                "/v2/billing/meter/get-user-resource-summary"
            ]
        );
    }

    #[test]
    fn matches_domain_rejects_cross_variant_responses() {
        assert!(WbVariant::Ai.matches_domain("www.workbuddy.ai"));
        assert!(WbVariant::Ai.matches_domain(" WWW.WORKBUDDY.AI "));
        // CodeBuddy 系国际版域（issue #232）：apex 与子域都算国际版。
        assert!(WbVariant::Ai.matches_domain("www.codebuddy.ai"));
        assert!(WbVariant::Ai.matches_domain("codebuddy.ai"));
        assert!(WbVariant::Ai.matches_domain("workbuddy.ai"));
        assert!(!WbVariant::Ai.matches_domain("www.workbuddy.ai.evil.com"));
        assert!(!WbVariant::Ai.matches_domain("www.codebuddy.ai.evil.com"));
        assert!(!WbVariant::Ai.matches_domain("www.codebuddy.cn"));

        assert!(WbVariant::Cn.matches_domain("www.codebuddy.cn"));
        assert!(WbVariant::Cn.matches_domain("www.workbuddy.cn"));
        assert!(!WbVariant::Cn.matches_domain("www.workbuddy.ai"));
        // 行为修正（旧口径把它当国内版，导致国际版账号被拒/分错桶）。
        assert!(!WbVariant::Cn.matches_domain("www.codebuddy.ai"));

        // 空域名无法判定：不阻断（由调用方决定兼容策略）。
        assert!(WbVariant::Cn.matches_domain(""));
        assert!(WbVariant::Ai.matches_domain("   "));
    }

    #[test]
    fn codebuddy_domain_normalizes_workbuddy_product_domains() {
        // WorkBuddy 产品域 → 对应 CodeBuddy 产品域（带不带 www 都映射）。
        assert_eq!(
            codebuddy_domain_for("www.workbuddy.cn", WbVariant::Cn),
            "www.codebuddy.cn"
        );
        assert_eq!(
            codebuddy_domain_for("workbuddy.cn", WbVariant::Cn),
            "www.codebuddy.cn"
        );
        assert_eq!(
            codebuddy_domain_for("WWW.WORKBUDDY.AI", WbVariant::Ai),
            "www.codebuddy.ai"
        );

        // 已是 CodeBuddy 域 / 企业自建域 / iOA 域 → 原样透传（不改客户私有部署）。
        assert_eq!(
            codebuddy_domain_for("www.codebuddy.cn", WbVariant::Cn),
            "www.codebuddy.cn"
        );
        assert_eq!(
            codebuddy_domain_for("corp.example.com", WbVariant::Cn),
            "corp.example.com"
        );
        assert_eq!(
            codebuddy_domain_for("tencent.sso.codebuddy.cn", WbVariant::Cn),
            "tencent.sso.codebuddy.cn"
        );

        // 空域 / 纯空白 → 按档位补产品默认域。
        assert_eq!(codebuddy_domain_for("", WbVariant::Cn), "www.codebuddy.cn");
        assert_eq!(
            codebuddy_domain_for("   ", WbVariant::Ai),
            "www.codebuddy.ai"
        );
    }
}
