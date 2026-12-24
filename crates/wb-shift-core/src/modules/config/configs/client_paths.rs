//! 客户端安装位置的手动指定（issue #74 / T12）。
//!
//! ```json
//! {
//!   "workbuddyCn": "D:\\Tools\\WorkBuddy\\WorkBuddy.exe",
//!   "codebuddyIde": "C:\\Program Files\\CodeBuddy\\CodeBuddy.exe"
//! }
//! ```
//!
//! 解决的问题：自动探测只能靠「进程路径 → 缓存 → 注册表 → 快捷方式 → 常见目录」猜，
//! 装在非常规目录（`D:\绿色软件\…`、盘符根、改名后的目录）且注册表没有条目的机器上
//! 五档全落空。这里让用户直接指认，探测链把它放在**最高优先级**（见
//! `process::windows::client_paths` 的解析顺序）。
//!
//! 三条硬约束：
//! 1. **仅本机**：这份文件不在 `bundle.rs` 的导出白名单里，绝不随设置包换机；
//! 2. **失效即回退**：手动值指向丢失文件时**静默**回到自动探测，只在设置页标黄提示
//!    （`manualStale`），不阻断任何账号 / 切号 / 打开客户端流程；
//! 3. **文件名不像要二次确认**：校验只拦「绝对路径 + 存在 + 可执行/`.app`」这三条硬错，
//!    文件名不匹配只作为提示返回，由前端确认后带 `force` 再写（用户可能是自己改过名）。
//!
//! 校验是纯函数（[`classify_client_path`]），I/O 只在 [`validate_client_path`] 里发生：
//! 这样「相对路径 / 目录 / 名字不对」这些分支能在三平台单测里逐条覆盖。

use crate::modules::config::client_paths_file;
use crate::modules::variant::WbVariant;

use super::*;

/// 四类可指定安装位置的客户端。`key()` 是落盘键名，同时是接口与前端里的 slot 取值
/// （**稳定契约**：改名等于旧配置失效）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientSlot {
    /// WorkBuddy 国内版。
    WorkbuddyCn,
    /// WorkBuddy 国际版。
    WorkbuddyAi,
    /// CodeBuddy IDE（国际版）。
    CodebuddyIde,
    /// CodeBuddy IDE（国内版）。
    CodebuddyIdeCn,
}

impl ClientSlot {
    /// 全部 slot（设置页四行、接口返回顺序）。
    pub const ALL: [ClientSlot; 4] = [
        ClientSlot::WorkbuddyCn,
        ClientSlot::WorkbuddyAi,
        ClientSlot::CodebuddyIde,
        ClientSlot::CodebuddyIdeCn,
    ];

    /// 落盘键名 / 接口 slot 取值。
    pub fn key(self) -> &'static str {
        match self {
            Self::WorkbuddyCn => "workbuddyCn",
            Self::WorkbuddyAi => "workbuddyAi",
            Self::CodebuddyIde => "codebuddyIde",
            Self::CodebuddyIdeCn => "codebuddyIdeCn",
        }
    }

    /// 面向用户的名称（设置页行标题与错误文案的唯一来源）。
    pub fn label(self) -> &'static str {
        match self {
            Self::WorkbuddyCn => "WorkBuddy 国内版",
            Self::WorkbuddyAi => "WorkBuddy 国际版",
            Self::CodebuddyIde => "CodeBuddy IDE",
            Self::CodebuddyIdeCn => "CodeBuddy IDE 国内版",
        }
    }

    /// 严格解析 slot；未知值返回 `None`（宿主把用户提交的非法值变成 400）。
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        Self::ALL.into_iter().find(|slot| slot.key() == raw)
    }

    /// WorkBuddy 两档位对应的档位枚举；IDE 两档位返回 `None`（它们不是 WbVariant）。
    pub fn workbuddy_variant(self) -> Option<WbVariant> {
        match self {
            Self::WorkbuddyCn => Some(WbVariant::Cn),
            Self::WorkbuddyAi => Some(WbVariant::Ai),
            _ => None,
        }
    }

    /// 该 slot 认可的 exe 文件名（忽略大小写）。
    ///
    /// 取值与本档位客户端自己的映像名口径一致（见 `variant.rs` 与 IDE 模块映像名谓词）：
    /// 5.1 更名后新旧全收（国内版 `CodeBuddy CN.exe` 仍在首位，提示文案示例不变）。
    pub fn accepted_exe_names(self) -> &'static [&'static str] {
        match self {
            Self::WorkbuddyCn => &["WorkBuddy.exe"],
            Self::WorkbuddyAi => &["WorkBuddyAI.exe"],
            Self::CodebuddyIde => &["CodeBuddy.exe", "WorkBuddy Code.exe"],
            Self::CodebuddyIdeCn => &["CodeBuddy CN.exe", "CodeBuddy.exe", "WorkBuddy Code CN.exe"],
        }
    }
}

/// 手动路径的校验结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientPathVerdict {
    /// 绝对路径 + 存在 + 文件名匹配：可直接使用。
    Ok,
    /// 不是绝对路径。相对路径会随启动方式落到不同工作目录上，必须拒绝。
    NotAbsolute,
    /// 路径不存在（含「上次指定的路径已不存在」）。
    NotFound,
    /// 存在但不是文件，也不是 macOS 的 `.app` 目录。
    NotAFile,
    /// 存在、可执行，但文件名不像该客户端的程序：只提示，允许用户确认后强用。
    NameMismatch,
}

impl ClientPathVerdict {
    /// 稳定的状态码（接口 / 前端判定用；中文文案另走 [`Self::message`]）。
    pub fn code(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NotAbsolute => "notAbsolute",
            Self::NotFound => "notFound",
            Self::NotAFile => "notAFile",
            Self::NameMismatch => "nameMismatch",
        }
    }

    /// 这条结论是否允许写盘（`Ok` 与需要确认的 `NameMismatch`）。
    pub fn writable(self) -> bool {
        matches!(self, Self::Ok | Self::NameMismatch)
    }

    /// 面向用户的中文说明。
    pub fn message(self, slot: ClientSlot, path: &Path) -> String {
        let expected = slot.accepted_exe_names().join(" 或 ");
        match self {
            Self::Ok => String::new(),
            Self::NotAbsolute => format!(
                "请填写绝对路径（例如 D:\\Program Files\\{0}\\{1}）：{2}",
                slot.label(),
                slot.accepted_exe_names()[0],
                path.display()
            ),
            Self::NotFound => format!(
                "{} 的位置不存在：{}。请重新选择安装位置。",
                slot.label(),
                path.display()
            ),
            Self::NotAFile => format!(
                "这是个文件夹而不是程序：{}。请选择 {}（或用「选择文件夹」挑选安装目录）。",
                path.display(),
                expected
            ),
            Self::NameMismatch => {
                format!("文件名不像 {expected}（{}），仍要使用吗？", path.display())
            }
        }
    }
}

/// 校验的纯函数部分：绝对性 / 存在性 / 是否文件 / 文件名匹配都由调用方给，
/// 便于逐条单测（I/O 在 [`validate_client_path`]）。
pub(crate) fn classify_client_path(
    slot: ClientSlot,
    raw: &str,
    absolute: bool,
    exists: bool,
    is_file: bool,
    is_app_bundle: bool,
) -> ClientPathVerdict {
    if raw.trim().is_empty() || !absolute {
        return ClientPathVerdict::NotAbsolute;
    }
    if !exists {
        return ClientPathVerdict::NotFound;
    }
    if !is_file && !is_app_bundle {
        return ClientPathVerdict::NotAFile;
    }
    let file_name = raw
        .trim()
        .trim_matches('"')
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .trim();
    // 按**主干名**比较：macOS 的 `WorkBuddy.app` 与 Windows 的 `WorkBuddy.exe` 是同一个
    // 产品的两种形态，只认 `.exe` 会把 macOS 上唯一正确的答案判成「名字不像」。
    let stem = strip_program_suffix(file_name);
    let matches = slot
        .accepted_exe_names()
        .iter()
        .any(|name| strip_program_suffix(name).eq_ignore_ascii_case(stem));
    if matches {
        ClientPathVerdict::Ok
    } else {
        ClientPathVerdict::NameMismatch
    }
}

/// 去掉 `.exe` / `.app` 后缀（忽略大小写）；其它后缀原样返回。
fn strip_program_suffix(file_name: &str) -> &str {
    for suffix in [".exe", ".app"] {
        if let Some(cut) = file_name.len().checked_sub(suffix.len()) {
            if file_name
                .get(cut..)
                .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
            {
                return file_name.get(..cut).unwrap_or(file_name).trim();
            }
        }
    }
    file_name
}

/// 路径是否「绝对」。
///
/// Windows 语义（盘符或 UNC）与 Unix 语义（`/` 开头）都认：这条校验既要服务于
/// Windows 上的真实调用，也要能在非 Windows 宿主上单测 Windows 形态的输入。
/// 合法的 Windows 路径一定命中盘符 / UNC 分支，因此放宽不会误收别的形态。
pub(crate) fn is_absolute_client_path(raw: &str) -> bool {
    let value = raw.trim().trim_matches('"').trim();
    if value.is_empty() {
        return false;
    }
    if value.starts_with('/') || value.starts_with("\\\\") {
        return true;
    }
    let bytes = value.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

/// macOS 的 `.app` 是**目录**：在它上面用「必须是文件」会把唯一正确的答案判错。
pub(crate) fn is_app_bundle_path(raw: &str) -> bool {
    raw.trim()
        .trim_matches('"')
        .to_ascii_lowercase()
        .ends_with(".app")
}

/// 校验一个手动路径（含文件系统 I/O）。
pub fn validate_client_path(slot: ClientSlot, path: &Path) -> ClientPathVerdict {
    let raw = path.to_string_lossy();
    let absolute = is_absolute_client_path(&raw);
    let exists = absolute && path.exists();
    let is_file = exists && path.is_file();
    let is_app_bundle = exists && is_app_bundle_path(&raw);
    classify_client_path(slot, &raw, absolute, exists, is_file, is_app_bundle)
}

/// 读取四类客户端的手动路径（只含已设置的键）。
pub fn load_client_paths() -> Value {
    let path = client_paths_file();
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    resolve_client_paths_json(&text)
}

/// 解析落盘内容：只认四个已知键，值必须是非空字符串；其余一律丢弃。
///
/// 丢未知键而不是原样保留，是为了让「手改坏了」的文件在下一次保存时被自动治好，
/// 而不是把垃圾永久带下去（与 `token_history` 的处理一致）。
pub(crate) fn resolve_client_paths_json(text: &str) -> Value {
    let input = serde_json::from_str::<Value>(text)
        .ok()
        .filter(Value::is_object);
    let mut out = serde_json::Map::new();
    if let Some(map) = input.as_ref().and_then(Value::as_object) {
        for slot in ClientSlot::ALL {
            let value = map
                .get(slot.key())
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty());
            if let Some(value) = value {
                out.insert(slot.key().to_string(), json!(value));
            }
        }
    }
    Value::Object(out)
}

/// 某 slot 的手动路径（未设置 / 空值 → `None`）。
pub fn client_path_at(slot: ClientSlot) -> Option<PathBuf> {
    let stored = load_client_paths();
    mutable_client_path(&stored, slot)
}

/// 从已读出的快照里取某 slot 的值（避免一次批量操作反复读盘）。
pub(crate) fn mutable_client_path(stored: &Value, slot: ClientSlot) -> Option<PathBuf> {
    stored
        .get(slot.key())
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(PathBuf::from)
}

/// 写入（`Some`）或清除（`None`）某 slot 的手动路径；其它 slot 保持不变。
pub fn save_client_path(slot: ClientSlot, path: Option<&Path>) -> std::io::Result<Value> {
    save_client_path_at(&client_paths_file(), slot, path)
}

/// 可注入路径的写入实现（单测用临时文件）。
pub(crate) fn save_client_path_at(
    file: &Path,
    slot: ClientSlot,
    path: Option<&Path>,
) -> std::io::Result<Value> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let mut current = resolve_client_paths_json(&text);
    let mut map = match current.as_object().cloned() {
        Some(map) => map,
        None => serde_json::Map::new(),
    };
    match path {
        Some(value) => {
            let text = value.to_string_lossy().trim().to_string();
            if text.is_empty() {
                map.remove(slot.key());
            } else {
                map.insert(slot.key().to_string(), json!(text));
            }
        }
        None => {
            map.remove(slot.key());
        }
    };
    current = Value::Object(map);
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let content = serde_json::to_string_pretty(&current).unwrap_or_default();
    atomic_write(file, &content)?;
    Ok(current)
}

/// 某个 WorkBuddy 档位当前**有效**的手动路径（失效的当作没有：调用方据此静默回退）。
pub fn manual_workbuddy_path(variant: WbVariant) -> Option<PathBuf> {
    let slot = match variant {
        WbVariant::Cn => ClientSlot::WorkbuddyCn,
        WbVariant::Ai => ClientSlot::WorkbuddyAi,
    };
    valid_manual_client_path(slot)
}

/// 某 slot 的手动路径，且通过校验（`Ok`）。`NameMismatch` 也算失效：
/// 那是用户「没确认就写了」的残留，重新探测比拿一个不像的名字去启动更安全。
pub fn valid_manual_client_path(slot: ClientSlot) -> Option<PathBuf> {
    let path = client_path_at(slot)?;
    (validate_client_path(slot, &path) == ClientPathVerdict::Ok).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wb-shift-client-paths-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir.join("client_paths.json")
    }

    #[test]
    fn slots_have_stable_keys_and_labels() {
        assert_eq!(
            ClientSlot::ALL.map(|slot| slot.key()),
            [
                "workbuddyCn",
                "workbuddyAi",
                "codebuddyIde",
                "codebuddyIdeCn"
            ]
        );
        for slot in ClientSlot::ALL {
            assert_eq!(ClientSlot::parse(slot.key()), Some(slot));
            assert!(!slot.label().is_empty());
        }
        assert_eq!(
            ClientSlot::parse("  workbuddyCn  "),
            Some(ClientSlot::WorkbuddyCn)
        );
        assert_eq!(ClientSlot::parse("workbuddy"), None);
        assert_eq!(ClientSlot::parse(""), None);
        // 档位映射只对 WorkBuddy 两档位成立。
        assert_eq!(
            ClientSlot::WorkbuddyAi.workbuddy_variant(),
            Some(WbVariant::Ai)
        );
        assert_eq!(ClientSlot::CodebuddyIde.workbuddy_variant(), None);
    }

    #[test]
    fn round_trip_keeps_only_known_keys_and_clears_with_null() {
        let file = temp_file("round-trip");
        let saved = save_client_path_at(
            &file,
            ClientSlot::WorkbuddyCn,
            Some(Path::new(r"D:\Tools\WorkBuddy\WorkBuddy.exe")),
        )
        .expect("save");
        assert_eq!(
            saved["workbuddyCn"],
            json!(r"D:\Tools\WorkBuddy\WorkBuddy.exe")
        );
        assert_eq!(
            mutable_client_path(&saved, ClientSlot::WorkbuddyCn),
            Some(PathBuf::from(r"D:\Tools\WorkBuddy\WorkBuddy.exe"))
        );

        // 第二个 slot 不影响第一个。
        let saved = save_client_path_at(
            &file,
            ClientSlot::CodebuddyIde,
            Some(Path::new(r"C:\Program Files\CodeBuddy\CodeBuddy.exe")),
        )
        .expect("save");
        assert_eq!(saved.as_object().map(|map| map.len()), Some(2));

        // 清除：键消失，别的 slot 仍在。
        let cleared = save_client_path_at(&file, ClientSlot::WorkbuddyCn, None).expect("clear");
        assert!(cleared.get("workbuddyCn").is_none());
        assert!(cleared.get("codebuddyIde").is_some());
        assert_eq!(mutable_client_path(&cleared, ClientSlot::WorkbuddyCn), None);
    }

    #[test]
    fn stored_garbage_is_dropped_on_read() {
        // 未知键 / 非字符串 / 空白值全部丢弃；只留四个合法键。
        let text = r#"{
            "workbuddyCn": "  D:\\Tools\\WorkBuddy\\WorkBuddy.exe  ",
            "workbuddyAi": "   ",
            "codebuddyIde": 42,
            "codebuddyIdeCn": "C:\\x\\CodeBuddy CN.exe",
            "junk": "x"
        }"#;
        let parsed = resolve_client_paths_json(text);
        assert_eq!(
            parsed,
            json!({
                "workbuddyCn": r"D:\Tools\WorkBuddy\WorkBuddy.exe",
                "codebuddyIdeCn": r"C:\x\CodeBuddy CN.exe",
            })
        );
        // 损坏 JSON / 非对象 / 空文本 → 空对象（不是错误）。
        assert_eq!(resolve_client_paths_json("not-json"), json!({}));
        assert_eq!(resolve_client_paths_json("[]"), json!({}));
        assert_eq!(resolve_client_paths_json(""), json!({}));
    }

    #[test]
    fn classify_rejects_hard_errors_and_flags_name_mismatch() {
        // 相对路径 / 空串：直接拒绝（绝对路径是硬要求）。
        assert_eq!(
            classify_client_path(
                ClientSlot::WorkbuddyCn,
                r"Tools\WorkBuddy.exe",
                false,
                true,
                true,
                false
            ),
            ClientPathVerdict::NotAbsolute
        );
        assert_eq!(
            classify_client_path(ClientSlot::WorkbuddyCn, "   ", false, false, false, false),
            ClientPathVerdict::NotAbsolute
        );
        // 不存在。
        assert_eq!(
            classify_client_path(
                ClientSlot::WorkbuddyCn,
                r"D:\Gone\WorkBuddy.exe",
                true,
                false,
                false,
                false
            ),
            ClientPathVerdict::NotFound
        );
        // 目录（且不是 .app）。
        assert_eq!(
            classify_client_path(
                ClientSlot::WorkbuddyCn,
                r"D:\Tools\WorkBuddy",
                true,
                true,
                false,
                false
            ),
            ClientPathVerdict::NotAFile
        );
        // 名字不对 → 可写但要确认。
        let mismatch = classify_client_path(
            ClientSlot::WorkbuddyAi,
            r"D:\Tools\WorkBuddy\WorkBuddy.exe",
            true,
            true,
            true,
            false,
        );
        assert_eq!(mismatch, ClientPathVerdict::NameMismatch);
        assert!(mismatch.writable());
        assert!(mismatch
            .message(ClientSlot::WorkbuddyAi, Path::new(r"D:\x\WorkBuddy.exe"))
            .contains("仍要使用吗"));
        // 大小写 / 路径分隔符都不敏感。
        assert_eq!(
            classify_client_path(
                ClientSlot::WorkbuddyCn,
                r"c:/apps/workbuddy/WORKBUDDY.EXE",
                true,
                true,
                true,
                false
            ),
            ClientPathVerdict::Ok
        );
        // macOS `.app` 是目录，但必须认。
        assert_eq!(
            classify_client_path(
                ClientSlot::WorkbuddyCn,
                "/Applications/WorkBuddy.app",
                true,
                true,
                false,
                true
            ),
            ClientPathVerdict::Ok
        );
    }

    #[test]
    fn hard_error_messages_name_the_slot_and_path() {
        let path = Path::new(r"D:\Tools\WorkBuddy");
        let not_found = ClientPathVerdict::NotFound.message(ClientSlot::WorkbuddyCn, path);
        assert!(not_found.contains("WorkBuddy 国内版"), "{not_found}");
        assert!(not_found.contains(r"D:\Tools\WorkBuddy"), "{not_found}");
        let not_file = ClientPathVerdict::NotAFile.message(ClientSlot::CodebuddyIde, path);
        assert!(not_file.contains("CodeBuddy.exe"), "{not_file}");
        assert_eq!(
            ClientPathVerdict::Ok.message(ClientSlot::WorkbuddyCn, path),
            ""
        );
        assert_eq!(ClientPathVerdict::Ok.code(), "ok");
        assert_eq!(ClientPathVerdict::NameMismatch.code(), "nameMismatch");
    }

    #[test]
    fn manual_path_helpers_ignore_missing_and_unconfirmed_entries() {
        // 这些用例走真实文件：先确认「没有设置」时的回退语义（不读真实用户目录，
        // 用 WB_SHIFT_HOME 无法在这里注入，故只断言「不存在的手动值 → None」）。
        let slot = ClientSlot::WorkbuddyAi;
        let path = Path::new(r"D:\Absolutely\Not\Here\WorkBuddyAI.exe");
        assert_eq!(
            validate_client_path(slot, path),
            ClientPathVerdict::NotFound
        );
        assert!(is_absolute_client_path(r"D:\x\a.exe"));
        assert!(is_absolute_client_path(r"\\server\share\a.exe"));
        assert!(is_absolute_client_path("/opt/a"));
        assert!(!is_absolute_client_path("D:a.exe"));
        assert!(!is_absolute_client_path(""));
        assert!(is_app_bundle_path("/Applications/WorkBuddy.app"));
        assert!(!is_app_bundle_path("/Applications/WorkBuddy.exe"));
    }

    #[test]
    fn classify_accepts_renamed_workbuddy_code_exe_names() {
        assert_eq!(
            ClientSlot::CodebuddyIdeCn.accepted_exe_names()[0],
            "CodeBuddy CN.exe"
        );
        for (slot, raw) in [
            (
                ClientSlot::CodebuddyIde,
                r"C:\Users\A\AppData\Local\Programs\WorkBuddy Code\WorkBuddy Code.exe",
            ),
            (ClientSlot::CodebuddyIde, "/Applications/WorkBuddy Code.app"),
            (
                ClientSlot::CodebuddyIdeCn,
                r"C:\Users\A\AppData\Local\Programs\WorkBuddy Code CN\WorkBuddy Code CN.exe",
            ),
        ] {
            let is_app = raw.ends_with(".app");
            assert_eq!(
                classify_client_path(slot, raw, true, true, !is_app, is_app),
                ClientPathVerdict::Ok,
                "{raw}"
            );
        }
        // 国际版仍不认国内版裸 exe（反向保护）。
        assert_eq!(
            classify_client_path(
                ClientSlot::CodebuddyIde,
                r"C:\Tools\WorkBuddy Code CN\WorkBuddy Code CN.exe",
                true,
                true,
                true,
                false
            ),
            ClientPathVerdict::NameMismatch
        );
    }
}
