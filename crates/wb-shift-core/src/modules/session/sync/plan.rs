//! 同步写入计划：逐项重新校验凭据与内容版本，输出可执行计划或跳过 / 拒绝原因。
use super::*;
use crate::modules::rewrite::{rewrite_ids_in_line, rewrite_ids_in_text};
use crate::modules::session_link::{is_strict_ordered_extension, to_hex, StreamAccumulator};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, BufWriter, Write};
// 侧别与原因的措辞只有一份实现（`session_link::sync_decision`），VS Code 入口共用。
use crate::modules::session_link::unverifiable_sides;

/// 待写入目标的正文：小文件留在内存，大文件落在 spool 临时文件上（逐行改写 + 摘要）。
///
/// Q1 的核心：`SyncWritePlan` 不再持有一份 GB 级 `String`。spool 的生命周期跟随计划，
/// 计划被丢弃（跳过 / 拒绝 / 执行完成）时一并清理。
pub(in crate::modules::session) enum IncomingBody {
    Inline(String),
    Spool(PathBuf),
}

impl IncomingBody {
    pub(in crate::modules::session) fn len_bytes(&self) -> u64 {
        match self {
            Self::Inline(text) => text.len() as u64,
            Self::Spool(path) => std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0),
        }
    }
}

impl Drop for IncomingBody {
    fn drop(&mut self) {
        if let Self::Spool(path) = self {
            // spool 是本进程在 `<store_root>/tmp` 下创建的中间文件，不是用户数据；
            // 删除失败不影响任何业务结果（下次维护扫描会按前缀清理）。
            let _ = std::fs::remove_file(path);
        }
    }
}

/// FastForward 追加写的计划：覆盖前长度 + spool 里的尾段范围 + 写入后的期望长度。
///
/// 只有「目标行数是来源的严格有序前缀、目标以换行结尾、目标当前长度与计划一致」三条
/// 同时成立时才会产生；任一不满足就退回整写（P0），不硬 append。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::modules::session) struct AppendPlan {
    pub(in crate::modules::session) original_len: u64,
    pub(in crate::modules::session) tail_start: u64,
    pub(in crate::modules::session) tail_len: u64,
    pub(in crate::modules::session) tail_digest: String,
    pub(in crate::modules::session) expected_len: u64,
}

/// 计划里保留的「单侧正文事实」：判定与清单只需要摘要，不保留正文。
///
/// A6 的核心：`SyncWritePlan` 原来持有两份 `ContentSnapshot`（各带整份正文）再加一份
/// `incoming_text`，GB 级会话下峰值是正文的 3–5 倍；Q1 进一步把待写入正文也换成
/// spool（大文件）或内存副本（<64MB），计划里只留摘要与尾段范围。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::modules::session) struct SyncSideFacts {
    pub(in crate::modules::session) full_digest: String,
    pub(in crate::modules::session) normalized_total_digest: String,
    pub(in crate::modules::session) record_count: usize,
    pub(in crate::modules::session) latest_at: Option<i64>,
}

impl SyncSideFacts {
    fn of(snapshot: &ContentSnapshot) -> Self {
        Self {
            full_digest: snapshot.full_digest.clone(),
            normalized_total_digest: snapshot.normalized.total_digest.clone(),
            record_count: snapshot.normalized.record_count,
            latest_at: snapshot.latest_at,
        }
    }
}

/// 流式改写的一行：行号 + 行内容 + 原样保留的行尾（`\n` / `\r\n` / 空）。
struct PendingLine {
    line_no: usize,
    core: String,
    suffix: String,
}

/// spool 产物：整份改写后的正文与归一化身份，外加可选尾段（FastForward 只写这一段）。
struct SpoolOutcome {
    path: PathBuf,
    bytes: u64,
    source_raw_digest: String,
    normalized: NormalizedContent,
    latest_at: Option<i64>,
    prefix_bytes: Option<u64>,
    tail_digest: String,
}

/// 逐行写入、逐行算摘要的 spool 写入器（内存只与批大小相关，绝不整份驻留）。
struct SpoolWriter {
    writer: BufWriter<std::fs::File>,
    raw_hasher: Sha256,
    tail_hasher: Option<Sha256>,
    bytes_written: u64,
    records: usize,
    prefix_records: Option<usize>,
    prefix_bytes: Option<u64>,
    accumulator: StreamAccumulator,
    old_id: String,
    new_id: String,
}

/// `SpoolWriter::finish` 的返回值：字节数、归一化身份、最新时间、前缀字节、尾段摘要。
type SpoolFinish = (u64, NormalizedContent, Option<i64>, Option<u64>, String);

impl SpoolWriter {
    fn emit(&mut self, lines: &mut Vec<PendingLine>, last_is_final: bool) -> Result<(), String> {
        if lines.is_empty() {
            return Ok(());
        }
        // 逐行改写：未命中的行一个字节都不动（`rewrite_ids_in_line` 的既有判据）。
        for line in lines.iter_mut() {
            if line.core.contains(self.old_id.as_str()) {
                line.core = rewrite_ids_in_line(&line.core, &self.old_id, &self.new_id);
            }
        }
        let refs: Vec<(usize, &str, bool)> = lines
            .iter()
            .enumerate()
            .map(|(index, line)| {
                (
                    line.line_no,
                    line.core.as_str(),
                    last_is_final && index + 1 == lines.len(),
                )
            })
            .collect();
        let facts = crate::modules::session_link::stream_line_facts(&refs, &self.new_id, &[])?;
        let mut facts = facts.into_iter();
        for line in lines.iter() {
            let facts = facts
                .next()
                .ok_or_else(|| "流式改写结果数量不一致".to_string())?;
            let is_tail = self
                .prefix_records
                .is_some_and(|prefix| self.records >= prefix);
            if is_tail {
                let hasher = self.tail_hasher.get_or_insert_with(Sha256::new);
                hasher.update(line.core.as_bytes());
                hasher.update(line.suffix.as_bytes());
            }
            self.writer
                .write_all(line.core.as_bytes())
                .map_err(|error| format!("待写入内容保存失败：{error}"))?;
            self.writer
                .write_all(line.suffix.as_bytes())
                .map_err(|error| format!("待写入内容保存失败：{error}"))?;
            self.raw_hasher.update(line.core.as_bytes());
            self.raw_hasher.update(line.suffix.as_bytes());
            self.bytes_written += (line.core.len() + line.suffix.len()) as u64;
            self.records += 1;
            if self.prefix_records == Some(self.records) {
                self.prefix_bytes = Some(self.bytes_written);
            }
            self.accumulator.push(facts);
        }
        lines.clear();
        Ok(())
    }

    fn finish(mut self) -> Result<SpoolFinish, String> {
        self.writer
            .flush()
            .map_err(|error| format!("待写入内容保存失败：{error}"))?;
        self.writer
            .get_ref()
            .sync_all()
            .map_err(|error| format!("待写入内容保存失败：{error}"))?;
        let (normalized, latest_at) = self.accumulator.finish()?;
        let tail_digest = match self.tail_hasher {
            Some(hasher) => to_hex(&hasher.finalize()),
            None => full_digest_of(&[]),
        };
        Ok((
            self.bytes_written,
            normalized,
            latest_at,
            self.prefix_bytes,
            tail_digest,
        ))
    }
}

/// 把来源正文逐行改写、写入 spool，同时算出整份归一化身份与（可选）尾段范围。
///
/// - `prefix_records = Some(n)`：FastForward 候选，记录「前 n 条记录」在 spool 里的字节
///   偏移与尾段摘要；`None` 表示不需要尾段信息。
/// - `normalize_tail`：最后一条 assistant 消息仍是 `incomplete` 时按既有口径归一；
///   只处理**最后一个非空行**（Q1 明确不再整篇 parse）。
/// - 内存 O(一行 + 一批事实)，不随正文体量增长。
fn spool_rewritten_body(
    store_root: &Path,
    source: &Path,
    old_id: &str,
    new_id: &str,
    normalize_tail: Option<(&str, &str)>,
    prefix_records: Option<usize>,
) -> Result<SpoolOutcome, String> {
    let temp_dir = store_root.join("tmp");
    std::fs::create_dir_all(&temp_dir).map_err(|error| format!("同步临时目录创建失败：{error}"))?;
    let path = temp_dir.join(format!("sync-spool-{}.jsonl", uuid::Uuid::new_v4()));
    let input = std::fs::File::open(source).map_err(|error| format!("内容读取失败：{error}"))?;
    let mut reader = BufReader::with_capacity(1024 * 1024, input);
    let output =
        std::fs::File::create(&path).map_err(|error| format!("待写入内容创建失败：{error}"))?;
    let mut writer = SpoolWriter {
        writer: BufWriter::with_capacity(1024 * 1024, output),
        raw_hasher: Sha256::new(),
        tail_hasher: None,
        bytes_written: 0,
        records: 0,
        prefix_records,
        prefix_bytes: prefix_records
            .is_some_and(|prefix| prefix == 0)
            .then_some(0),
        accumulator: StreamAccumulator::new(),
        old_id: old_id.to_string(),
        new_id: new_id.to_string(),
    };
    let mut source_hasher = Sha256::new();
    let mut pending: Option<PendingLine> = None;
    let mut pending_empty_line: Option<usize> = None;
    let mut ready: Vec<PendingLine> = Vec::with_capacity(512);
    let mut line_no = 0usize;
    let mut buf: Vec<u8> = Vec::with_capacity(8192);
    loop {
        buf.clear();
        let read = reader
            .read_until(b'\n', &mut buf)
            .map_err(|error| format!("内容读取失败：{error}"))?;
        if read == 0 {
            break;
        }
        source_hasher.update(&buf);
        line_no += 1;
        let mut bytes = &buf[..];
        if bytes.last() == Some(&b'\n') {
            bytes = &bytes[..bytes.len() - 1];
        }
        if bytes.is_empty() {
            pending_empty_line.get_or_insert(line_no);
            continue;
        }
        let raw = std::str::from_utf8(bytes)
            .map_err(|_| format!("第 {line_no} 行不是合法 UTF-8，内容可能不完整"))?;
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.trim().is_empty() {
            return Err(format!("第 {line_no} 行为空，内容可能不完整"));
        }
        if let Some(empty) = pending_empty_line.take() {
            return Err(format!("第 {empty} 行为空，内容可能不完整"));
        }
        let suffix = if raw.ends_with('\r') { "\r\n" } else { "\n" };
        // 只保留最后一个非空行：它可能是需要归一的末条 assistant 消息，也可能只是普通行。
        let current = PendingLine {
            line_no,
            core: line.to_string(),
            suffix: if bytes.len() < buf.len() {
                suffix.to_string()
            } else {
                String::new()
            },
        };
        if let Some(previous) = pending.replace(current) {
            ready.push(previous);
            if ready.len() >= 512 {
                writer.emit(&mut ready, false)?;
            }
        }
    }
    if let Some(mut last) = pending.take() {
        if let Some((at, reason)) = normalize_tail {
            if let Some(normalized) =
                session_link::normalize_last_incomplete(&last.core, at, reason)
            {
                last.core = normalized;
            }
        }
        ready.push(last);
        writer.emit(&mut ready, true)?;
    } else {
        writer.emit(&mut ready, false)?;
    }
    let (bytes, normalized, latest_at, prefix_bytes, tail_digest) = writer.finish()?;
    Ok(SpoolOutcome {
        path,
        bytes,
        source_raw_digest: to_hex(&source_hasher.finalize()),
        normalized,
        latest_at,
        prefix_bytes,
        tail_digest,
    })
}

/// FastForward 尾段 spool 的产物：只含 `prefix_records` 之后的记录。
struct TailSpoolOutcome {
    path: PathBuf,
    bytes: u64,
    normalized: NormalizedContent,
    latest_at: Option<i64>,
    tail_digest: String,
}

/// 只把来源第 `prefix_records` 条之后的记录改写、写入 spool，并算出尾段身份。
///
/// FastForward 的前缀身份可以直接沿用目标现有摘要：`is_strict_ordered_extension` 已经
/// 逐行证明「目标 == 来源前 N 条」。于是这里只扫前缀定位、不解析前缀，也不把前缀复制
/// 进 spool——这是 P1 把 2.98 GB 写读压到约 27 MB 写、总耗时进入 10 秒内的关键。
/// 前缀扫描仍然逐字节读一遍来源（约 2 秒），用于确认记录边界与文件没有在半途变短。
fn spool_tail_after_records(
    store_root: &Path,
    source: &Path,
    prefix_records: usize,
    old_id: &str,
    new_id: &str,
    normalize_tail: Option<(&str, &str)>,
) -> Result<TailSpoolOutcome, String> {
    let temp_dir = store_root.join("tmp");
    std::fs::create_dir_all(&temp_dir).map_err(|error| format!("同步临时目录创建失败：{error}"))?;
    let path = temp_dir.join(format!("sync-tail-{}.jsonl", uuid::Uuid::new_v4()));
    let input = std::fs::File::open(source).map_err(|error| format!("内容读取失败：{error}"))?;
    let mut reader = BufReader::with_capacity(1024 * 1024, input);
    let output =
        std::fs::File::create(&path).map_err(|error| format!("待写入内容创建失败：{error}"))?;
    let mut writer = SpoolWriter {
        writer: BufWriter::with_capacity(1024 * 1024, output),
        raw_hasher: Sha256::new(),
        tail_hasher: None,
        bytes_written: 0,
        records: 0,
        // 尾段 spool 的「前缀」就是 0：从第一行起全部算尾段，tail_hasher 才会启动。
        prefix_records: Some(0),
        prefix_bytes: Some(0),
        accumulator: StreamAccumulator::new(),
        old_id: old_id.to_string(),
        new_id: new_id.to_string(),
    };
    let mut skipped = 0usize;
    let mut pending: Option<PendingLine> = None;
    let mut pending_empty_line: Option<usize> = None;
    let mut ready: Vec<PendingLine> = Vec::with_capacity(512);
    let mut line_no = 0usize;
    let mut buf: Vec<u8> = Vec::with_capacity(8192);
    loop {
        buf.clear();
        let read = reader
            .read_until(b'\n', &mut buf)
            .map_err(|error| format!("内容读取失败：{error}"))?;
        if read == 0 {
            break;
        }
        line_no += 1;
        let mut bytes = &buf[..];
        if bytes.last() == Some(&b'\n') {
            bytes = &bytes[..bytes.len() - 1];
        }
        let line = std::str::from_utf8(bytes)
            .map_err(|_| format!("第 {line_no} 行不是合法 UTF-8，内容可能不完整"))?;
        let core = line.strip_suffix('\r').unwrap_or(line);
        if core.trim().is_empty() {
            // 前缀跳过阶段不把空行算记录；进入尾段后才按原口径报「空行 = 不完整」。
            if skipped < prefix_records {
                continue;
            }
            pending_empty_line.get_or_insert(line_no);
            continue;
        }
        if skipped < prefix_records {
            skipped += 1;
            continue;
        }
        if let Some(empty) = pending_empty_line.take() {
            return Err(format!("第 {empty} 行为空，内容可能不完整"));
        }
        let suffix = if line.ends_with('\r') { "\r\n" } else { "\n" };
        let current = PendingLine {
            line_no,
            core: core.to_string(),
            suffix: if bytes.len() < buf.len() {
                suffix.to_string()
            } else {
                String::new()
            },
        };
        if let Some(previous) = pending.replace(current) {
            ready.push(previous);
            if ready.len() >= 512 {
                writer.emit(&mut ready, false)?;
            }
        }
    }
    if skipped < prefix_records {
        return Err(format!(
            "来源只读到 {skipped} 条记录，少于目标前缀的 {prefix_records} 条，无法追加"
        ));
    }
    if let Some(mut last) = pending.take() {
        if let Some((at, reason)) = normalize_tail {
            if let Some(normalized) =
                session_link::normalize_last_incomplete(&last.core, at, reason)
            {
                last.core = normalized;
            }
        }
        ready.push(last);
        writer.emit(&mut ready, true)?;
    } else {
        writer.emit(&mut ready, false)?;
    }
    let (bytes, normalized, latest_at, _, tail_digest) = writer.finish()?;
    Ok(TailSpoolOutcome {
        path,
        bytes,
        normalized,
        latest_at,
        tail_digest,
    })
}

/// 前缀身份 + 尾段身份拼成完整来源身份：行摘要、判定口径、记录数与总摘要一起重算。
fn merge_normalized(mut prefix: NormalizedContent, tail: &NormalizedContent) -> NormalizedContent {
    prefix
        .line_digests
        .extend(tail.line_digests.iter().cloned());
    let comparable_line_digests = match (
        &prefix.comparable_line_digests,
        &tail.comparable_line_digests,
    ) {
        (None, None) => None,
        _ => {
            let mut comparable = Vec::with_capacity(prefix.line_digests.len());
            comparable.extend(prefix.comparable().iter().cloned());
            comparable.extend(tail.comparable().iter().cloned());
            Some(comparable)
        }
    };
    prefix.record_count += tail.record_count;
    prefix.total_digest = session_link::total_digest_of(&prefix.line_digests);
    prefix.comparable_line_digests = comparable_line_digests;
    prefix
}

/// 小文件正文里「前 n 条记录」的字节偏移（用于 FastForward 尾段）。
fn inline_prefix_offset(text: &str, records: usize) -> Option<u64> {
    if records == 0 {
        return Some(0);
    }
    let mut offset = 0u64;
    let mut seen = 0usize;
    for segment in text.split_inclusive('\n') {
        let body = segment.strip_suffix('\n').unwrap_or(segment);
        let line = body.strip_suffix('\r').unwrap_or(body);
        if line.is_empty() {
            continue;
        }
        seen += 1;
        offset += segment.len() as u64;
        if seen == records {
            return Some(offset);
        }
    }
    None
}

/// 目标文件是否以换行结尾：append 的硬前提之一（否则 `seek(originalLen)` 会写进半行）。
fn file_ends_with_newline(path: &Path) -> Result<bool, String> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = std::fs::File::open(path).map_err(|error| format!("内容读取失败：{error}"))?;
    let len = file
        .metadata()
        .map_err(|error| format!("内容信息读取失败：{error}"))?
        .len();
    if len == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(len - 1))
        .map_err(|error| format!("内容读取失败：{error}"))?;
    let mut byte = [0u8; 1];
    file.read_exact(&mut byte)
        .map_err(|error| format!("内容读取失败：{error}"))?;
    Ok(byte[0] == b'\n')
}

/// 现场可用物理内存与目标盘可用空间，注入给预检纯函数判定物理约束。
///
/// 任一项取不到时返回 `None`；调用方走宽容兜底（沿用旧口径：探测不到容量时不做物理
/// 容量门禁，只保留分级确认判定）。本模块不读环境变量决定用户行为，确认与否只由请求
/// 参数 `confirm_large_sessions` 决定。
pub(in crate::modules::session) fn preflight_system_for(dir: &Path) -> Option<PreflightSystem> {
    let available_mem = available_memory_bytes()?;
    let free_disk = free_disk_bytes(dir)?;
    Some(PreflightSystem {
        available_mem_bytes: available_mem,
        free_disk_bytes: free_disk,
    })
}

/// 可用物理内存；非 Windows 或取不到时返回 `None`（no-op，不能让非 Windows 编译失败）。
#[cfg(windows)]
fn available_memory_bytes() -> Option<u64> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `status` 是栈上、按 API 要求填好 `dwLength` 的有效结构体。
    match unsafe { GlobalMemoryStatusEx(&mut status) } {
        Ok(()) => Some(status.ullAvailPhys),
        Err(_) => None,
    }
}

#[cfg(not(windows))]
fn available_memory_bytes() -> Option<u64> {
    None
}

/// 目标盘可用磁盘空间；非 Windows 或取不到时返回 `None`。
#[cfg(windows)]
fn free_disk_bytes(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;

    let wide: Vec<u16> = dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_available: u64 = 0;
    // SAFETY: `free_available` 是栈上 u64；宽字符串以 NUL 结尾，指针在调用期间有效。
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        None
    } else {
        Some(free_available)
    }
}

#[cfg(not(windows))]
fn free_disk_bytes(_dir: &Path) -> Option<u64> {
    None
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetDiskFreeSpaceExW(
        lp_directory_name: *const u16,
        lp_free_bytes_available: *mut u64,
        lp_total_number_of_bytes: *mut u64,
        lp_total_number_of_free_bytes: *mut u64,
    ) -> i32;
}

/// 校验通过后的执行计划：写入阶段与报告所需的全部已核对信息。
///
/// 正文快照来自同一次读取（在档位锁内、App 已停止写入之后），执行时不再回读来源，
/// 避免执行与校验之间的 TOCTOU。
pub(in crate::modules::session) struct SyncWritePlan {
    pub(in crate::modules::session) group_id: String,
    pub(in crate::modules::session) mode: SyncMode,
    pub(in crate::modules::session) verdict: SyncVerdict,
    pub(in crate::modules::session) source_member: LinkMember,
    pub(in crate::modules::session) target_member: LinkMember,
    /// 来源侧正文事实（不含正文）。
    pub(in crate::modules::session) source: SyncSideFacts,
    /// 目标侧正文事实（不含正文）。
    pub(in crate::modules::session) target: SyncSideFacts,
    /// 待写入目标的新正文：来源正文按本副本 sessionId 替换为目标 sessionId。
    ///
    /// `StatusOnly` 下为空字符串：状态模式正文零写入，不再复制目标正文（A6）。
    pub(in crate::modules::session) incoming_body: IncomingBody,
    /// FastForward 追加写计划；`None` = 走整写（P0）路径。
    ///
    /// 只有 append 模式会记录覆盖前长度与尾段范围；旧清单没有这些字段时恢复仍走整写。
    pub(in crate::modules::session) append: Option<AppendPlan>,
    /// 待写入正文的归一化内容（执行后据此复算摘要核验）。
    pub(in crate::modules::session) incoming: NormalizedContent,
    /// 待写入正文里最新一条记录的时间戳；`StatusOnly` 时取目标正文的时间戳。
    pub(in crate::modules::session) incoming_latest_at: Option<i64>,
    /// 提交前该成员对的基线引用（清单里记录，便于人工比对）。
    pub(in crate::modules::session) old_baseline_ref: Option<String>,
    /// 本次是否把目标对齐为 `archived`：状态模式下是唯一动作，正文模式下是副作用。
    pub(in crate::modules::session) archive_target: bool,
    /// 目标行在写入前的 `status`：事务内条件 UPDATE 的前置值；缺列时为 None。
    pub(in crate::modules::session) target_status_before: Option<String>,
    pub(in crate::modules::session) reason: String,
}

impl SyncWritePlan {
    pub(in crate::modules::session) fn source_records(&self) -> usize {
        self.source.record_count
    }
}

/// 单条同步选择的校验结果。
pub(in crate::modules::session) enum SyncItemOutcome {
    /// 全部前置条件通过，可进入写入阶段（计划体较大，装箱避免枚举体积失衡）。
    Validated {
        mode: SyncMode,
        verdict: SyncVerdict,
        plan: Box<SyncWritePlan>,
    },
    /// 版本变化/前置条件不满足：跳过该项，不沿用用户旧选择。
    Skipped {
        reason: &'static str,
        message: String,
        verdict: Option<SyncVerdict>,
    },
    /// ≥1GB 未显式确认：需要用户在确认框勾选继续；大小 / 预计耗时 / 内存峰值 / 需要磁盘 /
    /// 中断后果五要素随结果回传，宿主据此弹确认框（确认后随请求再次进入计划阶段）。
    NeedsConfirm { confirm: PreflightConfirm },
    /// 入参或凭据非法、模式越权：拒绝，不静默执行。
    Rejected { message: String },
}

/// 重新校验单条选择：凭据、身份、成员、基线、正文逐项核对（design §5.2）。
///
/// `confirm_large_sessions` 来自请求参数（缺省 `false` 保持旧行为）：≥1GB 未确认时
/// 预检返回 `NeedsConfirm`，确认后随请求再次进入计划阶段。
pub(in crate::modules::session) fn plan_sync_selection(
    context: &SyncContext,
    store: Option<&LinkStore>,
    selection: &SyncSelection,
    confirm_large_sessions: bool,
) -> SyncItemOutcome {
    plan_sync_selection_with_hook(context, store, selection, confirm_large_sessions, || {})
}

/// 计划校验主体；`between_reads` 只在「仅来源变动、准备重算一次」时被调用一次。
///
/// 生产路径传入空闭包（[`plan_sync_selection`]）；单测借它**在两次读取之间**改动文件，
/// 才能复现「重算后仍然失配」这种原本只能靠真实竞态撞上的时序（R10-01c）。
pub(in crate::modules::session) fn plan_sync_selection_with_hook(
    context: &SyncContext,
    store: Option<&LinkStore>,
    selection: &SyncSelection,
    confirm_large_sessions: bool,
    between_reads: impl FnOnce(),
) -> SyncItemOutcome {
    let paths = context.paths;
    let source_paths = context.source_paths;
    let (source_uid, target_uid) = (context.source_uid, context.target_uid);
    // 凭据必须是我们服务端保存过的：伪造的 id 读不到，直接拒绝。
    let Some(token) = session_link::load_preview_token(paths, &selection.preview_token) else {
        return SyncItemOutcome::Rejected {
            message: "检查结果不存在或已失效，请重新检查后再操作".to_string(),
        };
    };
    let binding = &token.binding;
    // 组级 variant 是创建档位，不作为过滤（跨档组两方向都可同步）；
    // 身份由凭据的组成员绑定与指纹校验（verify_preview）逐项兜底。
    if binding.group_id != selection.group_id {
        return SyncItemOutcome::Rejected {
            message: "检查结果与所选会话不匹配，已拒绝".to_string(),
        };
    }
    let skip = |message: String| SyncItemOutcome::Skipped {
        reason: REASON_PREVIEW_STALE,
        message,
        verdict: Some(binding.verdict),
    };
    // 来源身份取登录态、目标身份取入参：与预览不一致说明账号已经变了。
    if binding.source.uid != source_uid || binding.target.uid != target_uid {
        return skip("账号已变化，检查结果已失效".to_string());
    }
    let Some(store) = store else {
        return skip("同步记录不存在或不可用，检查结果已失效".to_string());
    };
    // 组查找只按 id：跨档组的组级 variant 是创建档位，不作为身份过滤；
    // 两侧成员身份由 active_member_for 与凭据中的成员绑定逐项校验。
    let Some(group) = store
        .groups
        .iter()
        .find(|group| group.id == selection.group_id)
    else {
        return skip("会话的关联关系已不存在，检查结果已失效".to_string());
    };
    let (Some(source_member), Some(target_member)) = (
        session_link::active_member_for(group, source_uid),
        session_link::active_member_for(group, target_uid),
    ) else {
        return skip("对应的会话已失效，检查结果已失效".to_string());
    };
    // 会话行缺失/归属异常：成员实际已失效（与预览的判定口径一致），提前拦下不写。
    // 源行在源档读、目标行在目标档读（跨档时不同数据库）。
    if !member_row_owned_by(source_paths, source_member)
        || !member_row_owned_by(paths, target_member)
    {
        return skip("会话记录缺失或归属异常，检查结果已失效".to_string());
    }
    // 重新加载正文、基线与判定，再与凭据逐项核对；任一变化都跳过（含显式覆盖）。
    // 比较口径必须与预览一致（同组 id 集合遮蔽，issue #46 / #49）：只用单侧口径时，
    // 副本 `_meta` 里的源 id 会让复核重新判成 diverge，于是「预览可同步 → 执行被跳过」。
    let mut state = observe_live(source_paths, paths, group, source_member, target_member);
    // 正文同步（非 `StatusOnly` 且凭据未授权归档）不看会话行 status 的瞬时翻转：
    // 正在聊的来源会话在 working ↔ completed 间切换，不该把正文同步判成「归档状态已变化」。
    let live_for_check = binding_for_comparison(&token.binding, &state.live, selection.mode);
    let mismatches = session_link::verify_preview(&token, &live_for_check);
    // 本次是否因为「只有来源变了」重算过一次；`Some(n)` 里的 n 是来源新增的记录数，
    // 既用于跳过文案，也用于成功报告的标注。**只赋一次**：这里没有循环、没有递归。
    let mut recomputed: Option<usize> = None;
    if !mismatches.is_empty() {
        // issue #49 的第二条路径：来源就是用户正在聊的那个会话，预览到确认之间又追加了
        // 内容，凭据因此失配。只要目标、基线、组结构与归档状态都没变，来源侧的长大就
        // 不该让用户白点一次「以此为准」——但**只放宽来源这一侧**：目标侧变化是真冲突，
        // 基线失效则无从验证，两者必须继续拦（见 `source_only_content_drift`）。
        //
        // `StatusOnly` 不参与重算：它正文零写入，来源追加与它无关，而按新判定重走归档
        // 门禁会把原本「跳过 + 请重新检查」变成「拒绝」，反而是行为回退。
        if selection.mode == SyncMode::StatusOnly
            || !source_only_content_drift(&token.binding, &state, selection.mode)
        {
            return skip(stale_preview_message(&token.binding, &mismatches, &state));
        }
        // 唯一的一次重算：重读两侧与基线，用新快照重新判定。
        between_reads();
        let fresh = observe_live(source_paths, paths, group, source_member, target_member);
        if !source_only_content_drift(&token.binding, &fresh, selection.mode) {
            // 重算后仍失配（目标也变了 / 内容变得不可验证 / 基线或组变了）：回到原跳过路径，
            // 不重试、不追赶活跃会话。
            let fresh_for_check =
                binding_for_comparison(&token.binding, &fresh.live, selection.mode);
            let fresh_mismatches = session_link::verify_preview(&token, &fresh_for_check);
            return skip(stale_preview_message(
                &token.binding,
                &fresh_mismatches,
                &fresh,
            ));
        }
        let appended = fresh
            .live
            .source
            .record_count
            .saturating_sub(token.binding.source.record_count);
        // 用户请求的 mode 是**按预览那一刻的判定**授权的：重算后仍必须允许，unknown 永远不行
        // （`allows` 对 unknown 恒为 false，覆盖不能绕过未知）。
        if !fresh.decision.verdict.allows(selection.mode) {
            return skip(format!(
                "{}，重算后该组判定为 {}，不再允许以 {} 模式同步，请重新检查",
                source_change_phrase(appended),
                fresh.decision.verdict.as_str(),
                selection.mode.as_str()
            ));
        }
        state = fresh;
        recomputed = Some(appended);
    }
    let source_content = &state.source_content;
    let target_content = &state.target_content;
    let decision = &state.decision;
    // 本次是否随写入把目标对齐为归档：凭据里授权过才允许，且必须在本次重新核验。
    let archive_authorized = binding.archive_action.as_deref() == Some(ARCHIVE_ACTION_STATUS_ONLY);
    // 判定已按当前内容重算：mode 必须仍然成立，unknown 不得被覆盖绕过。
    // `StatusOnly` 不属于任何正文判定（`allows` 恒为 false），走独立的归档资格门禁。
    if selection.mode == SyncMode::StatusOnly {
        if !archive_authorized {
            return SyncItemOutcome::Rejected {
                message: "该组本次不提供仅同步归档的操作，已拒绝".to_string(),
            };
        }
        if !matches!(
            decision.verdict,
            SyncVerdict::Identical | SyncVerdict::Ahead
        ) {
            return SyncItemOutcome::Rejected {
                message: format!("该组判定为 {}，不允许仅同步归档", decision.verdict.as_str()),
            };
        }
    } else if !decision.verdict.allows(selection.mode) {
        // 前缀逐字保留（前端提示与既有测试按 `该组判定为 X，不允许以 Y 模式同步` 匹配），
        // 只在后面补上判定自己的原因：`decide_sync` 已经算出了「两边各改了什么」「哪一侧
        // 内容无法确认、坏在第几行」这些可读事实，丢掉它们用户只剩一句没有信息量的话，
        // 只能反复回报同一个 issue（issue #3 三轮仍未定位）。
        return SyncItemOutcome::Rejected {
            message: format!(
                "该组判定为 {}，不允许以 {} 模式同步：{}",
                decision.verdict.as_str(),
                selection.mode.as_str(),
                decision.reason
            ),
        };
    }
    // 判定非 unknown 必然双方正文可验证（decide_sync 的前置条件），这里仍然显式兜底。
    // 兜底文案同样要带上「哪一侧、为什么」：正文末行半截、成员行缺失、预览过期是不同的
    // 故障，用户与排障者必须能从这句话里分辨出来。
    let (ContentState::Ready(_), ContentState::Ready(_)) = (source_content, target_content) else {
        // 两侧都不可验证时才走到这里；真出现「两侧都可验证」的误用，也不能编造原因。
        return skip(match unverifiable_sides(source_content, target_content) {
            Some(sides) => format!("双方内容不可验证，检查结果已失效（{sides}）"),
            None => "双方内容不可验证，检查结果已失效".to_string(),
        });
    };
    // 归档资格在写入前重新核验（来源仍已归档、目标仍在终态白名单）；任一项不满足
    // 整体判为预览失效，不静默执行另一组副作用。
    let target_status_before = if archive_authorized {
        let source_status = match read_member_status(source_paths, &source_member.session_id) {
            Ok(status) => status,
            Err(error) => return SyncItemOutcome::Rejected { message: error },
        };
        let target_status = match read_member_status(paths, &target_member.session_id) {
            Ok(status) => status,
            Err(error) => return SyncItemOutcome::Rejected { message: error },
        };
        if !archive_qualifies(&source_status, &target_status) {
            return skip("会话的归档状态已变化，检查结果已失效".to_string());
        }
        match target_status {
            SessionStatus::Present(status) => status,
            _ => return skip("会话的归档状态已变化，检查结果已失效".to_string()),
        }
    } else {
        None
    };
    // 归档核验完成后，判定与凭据绑定都不再被使用：先把两个小字段取出来，再解构观测结果
    // 拿正文所有权。这样来源正文可以直接交给 `incoming_text`，不再 clone 一份（A6）。
    let old_baseline_ref = state.live.baseline_ref.clone();
    let verdict = state.decision.verdict;
    // 报告里的标注（纯增量）：重算过的项在既有 `reason` 前加一句前缀，前端读不到
    // `message` 也不影响任何既有字段的语义与取值。
    let reason = match recomputed {
        Some(appended) => format!(
            "已按最新内容重算（来源新增 {appended} 条）：{}",
            state.decision.reason
        ),
        None => state.decision.reason.clone(),
    };
    let LiveSyncState {
        source_content: source_state,
        target_content: target_state,
        ..
    } = state;
    let (ContentState::Ready(mut source_snapshot), ContentState::Ready(mut target_snapshot)) =
        (source_state, target_state)
    else {
        // 上面的 Ready 匹配已经拦过；这里只做所有权转移后的防御性兜底。
        return skip("双方内容不可验证，检查结果已失效".to_string());
    };
    let source = SyncSideFacts::of(&source_snapshot);
    let target = SyncSideFacts::of(&target_snapshot);
    // 正文模式：目标正文 = 来源正文，只把本副本 sessionId 换成目标 sessionId。
    // 状态模式：正文零写入，待写入内容就是目标自己的摘要（恢复据此核验「正文没被改」）。
    let (incoming_body, incoming, incoming_latest_at, append) = if selection.mode
        == SyncMode::StatusOnly
    {
        // 目标正文在观测阶段已经释放；这里只留摘要，不再复制一份正文。
        (
            IncomingBody::Inline(String::new()),
            target_snapshot.normalized.clone(),
            target_snapshot.latest_at,
            None,
        )
    } else {
        let (Some(source_path), Some(target_path)) = (
            find_project_jsonl(source_paths, &source_member.session_id),
            find_project_jsonl(paths, &target_member.session_id),
        ) else {
            return SyncItemOutcome::Rejected {
                message: "会话正文缺失，无法同步".to_string(),
            };
        };
        let source_len = std::fs::metadata(&source_path)
            .map(|meta| meta.len())
            .unwrap_or(0);
        let target_len = std::fs::metadata(&target_path)
            .map(|meta| meta.len())
            .unwrap_or(0);
        // 大文件预检（读取/分配大缓冲之前完成）：64MB–1GB 查物理内存/磁盘并给差额；
        // ≥1GB 未确认 → 回传五要素；>2GB 额外警示。探测不到现场容量时走宽容兜底，
        // 沿用旧口径（旧代码取不到内存就跳过物理门禁）。
        let preflight_mode = if selection.mode == SyncMode::FastForward {
            TransferMode::SyncAppend
        } else {
            TransferMode::SyncFull
        };
        let preflight_system = preflight_system_for(&paths.data_root).unwrap_or(PreflightSystem {
            available_mem_bytes: u64::MAX,
            free_disk_bytes: u64::MAX,
        });
        match preflight_large_transfer(
            source_len,
            target_len,
            preflight_mode,
            confirm_large_sessions,
            &preflight_system,
        ) {
            PreflightOutcome::Allowed => {}
            PreflightOutcome::NeedsConfirm(confirm) => {
                return SyncItemOutcome::NeedsConfirm { confirm };
            }
            PreflightOutcome::Rejected(message) => return SyncItemOutcome::Rejected { message },
        }
        // FastForward 的硬前提：目标行数是来源的严格有序前缀、目标以换行结尾。
        // 任一不满足就退回整写（P0）——绝不对未知内容做 append。
        let can_append = selection.mode == SyncMode::FastForward
            && verdict == SyncVerdict::FastForward
            && target_snapshot.normalized.record_count < source_snapshot.normalized.record_count
            && file_ends_with_newline(&target_path).unwrap_or(false)
            && is_strict_ordered_extension(
                &target_snapshot.normalized.line_digests,
                &source_snapshot.normalized.line_digests,
            );
        let prefix_records = can_append.then_some(target_snapshot.normalized.record_count);
        let settled = source_settled_for_normalize(source_paths, &source_member.session_id);
        if source_len >= session_link::STREAM_VERIFY_THRESHOLD_BYTES {
            // 大文件：逐行改写 + spool + 逐行摘要，内存 O(一行)。来源原始摘要用于
            // 证明「spool 读到的字节就是刚才做判定时的那份内容」。
            let stamp = normalize_stamp();
            let normalize_tail = settled.then_some((stamp.as_str(), NORMALIZE_REASON_SYNC));
            if let Some(prefix_records) = prefix_records {
                // FastForward：前缀身份直接沿用目标摘要（严格前缀已证明），只 spool 尾段。
                // 这样既不复制前缀、也不再解析前缀，P1 的写读量就是真正的增量。
                let tail = match spool_tail_after_records(
                    &paths.store_root,
                    &source_path,
                    prefix_records,
                    &source_member.session_id,
                    &target_member.session_id,
                    normalize_tail,
                ) {
                    Ok(tail) => tail,
                    Err(message) => return SyncItemOutcome::Rejected { message },
                };
                let after_len = std::fs::metadata(&source_path)
                    .map(|meta| meta.len())
                    .unwrap_or(0);
                if after_len != source_len {
                    return skip("来源内容在校验后发生变化，检查结果已失效".to_string());
                }
                let merged = merge_normalized(
                    std::mem::take(&mut target_snapshot.normalized),
                    &tail.normalized,
                );
                // 尾段路径不再需要来源的整份行摘要：先释放，避免与目标/合并后的
                // 252k 行摘要同时驻留（这是 P1 内存峰值的最大单块）。
                source_snapshot.normalized.line_digests = Vec::new();
                source_snapshot.normalized.comparable_line_digests = None;
                let append = Some(AppendPlan {
                    original_len: target_len,
                    tail_start: 0,
                    tail_len: tail.bytes,
                    tail_digest: tail.tail_digest,
                    expected_len: target_len + tail.bytes,
                });
                let latest = std::cmp::max(target_snapshot.latest_at, tail.latest_at);
                (IncomingBody::Spool(tail.path), merged, latest, append)
            } else {
                let spool = match spool_rewritten_body(
                    &paths.store_root,
                    &source_path,
                    &source_member.session_id,
                    &target_member.session_id,
                    normalize_tail,
                    prefix_records,
                ) {
                    Ok(spool) => spool,
                    Err(message) => return SyncItemOutcome::Rejected { message },
                };
                if spool.source_raw_digest != source.full_digest
                    || spool.normalized.record_count != source.record_count
                {
                    return skip("来源内容在校验后发生变化，检查结果已失效".to_string());
                }
                let append = match (prefix_records, spool.prefix_bytes) {
                    (Some(_), Some(prefix)) => Some(AppendPlan {
                        original_len: target_len,
                        tail_start: prefix,
                        tail_len: spool.bytes - prefix,
                        tail_digest: spool.tail_digest.clone(),
                        expected_len: target_len + (spool.bytes - prefix),
                    }),
                    _ => None,
                };
                (
                    IncomingBody::Spool(spool.path),
                    spool.normalized,
                    spool.latest_at,
                    append,
                )
            }
        } else {
            // 小文件保持既有整份路径：一次改写 + 一次归一，行为与 0.9.0 逐字一致。
            let source_text = std::mem::take(&mut source_snapshot.text);
            // 逐行精确等值替换，不是整串 `.replace()`：用户消息里「包含但不等于」来源 id 的
            // 文字（「见会话 `<id>`-backup」这类贴过的日志）属于用户内容，整串替换会把它静默
            // 改写成目标 id；而 `session_link` 的摘要把 id 归一成占位符，写后自检抓不到这类
            // 破坏。与 IDE 通道、本通道的复制路径共用 `modules::rewrite` 同一份实现。
            let mut incoming_text = match rewrite_ids_in_text(
                &source_text,
                &source_member.session_id,
                &target_member.session_id,
            ) {
                std::borrow::Cow::Borrowed(_) => source_text,
                std::borrow::Cow::Owned(rewritten) => {
                    drop(source_text);
                    rewritten
                }
            };
            // 来源会话已经结束，却把最后一条 assistant 消息留在 `incomplete`——这正是
            // 「副本永久思考中」的那个残缺，同步（覆盖与追加都走这条路）不能原样搬过去。
            // 来源仍在运行时按原字节搬运（见 [`source_settled_for_normalize`]）。
            if settled {
                incoming_text = normalize_body_tail_owned(incoming_text, NORMALIZE_REASON_SYNC);
            }
            // 一次逐行解析同时得到内容身份与最新时间戳：备份清单的活跃时间不必再扫一遍
            // 整份正文（`create_sync_backup` 原来会为 `latest_activity_at` 再遍历 500MB）。
            let (incoming, latest) = match session_link::normalize_jsonl_with_latest(
                &incoming_text,
                &target_member.session_id,
            ) {
                Ok(parsed) => parsed,
                Err(reason) => {
                    return SyncItemOutcome::Rejected {
                        message: format!("目标内容无法按来源内容生成（{reason}），已拒绝"),
                    };
                }
            };
            let append = prefix_records.and_then(|records| {
                inline_prefix_offset(&incoming_text, records).map(|prefix| {
                    let tail_len = incoming_text.len() as u64 - prefix;
                    AppendPlan {
                        original_len: target_len,
                        tail_start: prefix,
                        tail_len,
                        tail_digest: full_digest_of(&incoming_text.as_bytes()[prefix as usize..]),
                        expected_len: target_len + tail_len,
                    }
                })
            });
            (
                IncomingBody::Inline(incoming_text),
                incoming,
                latest,
                append,
            )
        }
    };

    // 目标正文只剩摘要，释放它自己的缓冲（状态模式里可能还留着一份空 String，无成本）。
    target_snapshot.text = String::new();
    SyncItemOutcome::Validated {
        mode: selection.mode,
        verdict,
        plan: Box::new(SyncWritePlan {
            group_id: selection.group_id.clone(),
            mode: selection.mode,
            verdict,
            source_member: source_member.clone(),
            target_member: target_member.clone(),
            source,
            target,
            incoming_body,
            append,
            incoming,
            incoming_latest_at,
            old_baseline_ref,
            archive_target: archive_authorized,
            target_status_before,
            reason,
        }),
    }
}

/// 一次「两侧与基线重新读取」的观测结果。
///
/// 判定、凭据绑定与写入计划都从**同一份快照**推出：三次读取（来源、目标、基线）之间
/// 若来源又长了，重算就再取一份完整快照，绝不把两次读取的结果拼在一起用。
struct LiveSyncState {
    source_content: ContentState,
    target_content: ContentState,
    decision: SyncDecision,
    live: PreviewBinding,
}

/// 重新读取两侧正文、基线与判定（跨档时两侧各读自己的档位）。
///
/// 比较口径必须与预览一致（组内 id 全遮蔽）：只用单侧口径时，副本 `_meta` 里的源 id
/// 会让复核重新判成 diverge，于是「预览可同步 → 执行被跳过」（issue #46 / #49）。
fn observe_live(
    source_paths: &SessionPaths,
    paths: &SessionPaths,
    group: &LinkGroup,
    source_member: &LinkMember,
    target_member: &LinkMember,
) -> LiveSyncState {
    let mask = session_link::GroupMask::of(group);
    // 先读目标、读完立刻释放正文，再读来源：两侧各 500MB 时，同时驻留会让观测阶段就
    // 吃掉 2× 内存。判定与凭据绑定只用摘要，目标正文在这里没有第二个消费者（A6）。
    let mut target_content =
        member_content_state_masking(paths, &target_member.session_id, mask.ids());
    if let ContentState::Ready(snapshot) = &mut target_content {
        snapshot.text = String::new();
    }
    let source_content =
        member_content_state_masking(source_paths, &source_member.session_id, mask.ids());
    let baseline = session_link::load_pair_baseline(
        paths,
        group,
        &source_member.member_id,
        &target_member.member_id,
    );
    let decision = session_link::decide_sync(&source_content, &target_content, &baseline);
    let live = live_preview_binding(PreviewInput {
        group,
        source: Side {
            member: source_member,
            content: &source_content,
        },
        target: Side {
            member: target_member,
            content: &target_content,
        },
        baseline: &baseline,
        verdict: decision.verdict,
        archive: &preview_archive_state(
            source_paths,
            &source_member.session_id,
            paths,
            &target_member.session_id,
        ),
    });
    LiveSyncState {
        source_content,
        target_content,
        decision,
        live,
    }
}

/// 供预览凭据比对的实时绑定：本次只同步正文（非 `StatusOnly`）且预览未授权归档动作时，
/// 会话行的 `status` 与 `archive_action` 不参与「预览是否过期」判定。
///
/// 正在聊天的来源会话其 `sessions.status` 会在 `working ↔ completed` 之间来回切换
/// （每轮对话结束写 `completed`、下一轮提问写 `working`），而正文同步根本不写状态/归档。
/// 把这种瞬时状态当作「归档状态已变化」会让用户点同步必被跳过（#111）：正文一个字节都
/// 没写，却报「检查结果已失效：会话的归档状态已变化」。
///
/// 真正要写状态/归档（`StatusOnly`，或凭据已授权 `archive_action`）时仍逐项严格比对；
/// 写盘前的归档资格门禁照旧读取实时状态，不沿用这里的对齐值。
fn binding_for_comparison(
    expected: &PreviewBinding,
    live: &PreviewBinding,
    mode: SyncMode,
) -> PreviewBinding {
    if mode == SyncMode::StatusOnly || expected.archive_action.is_some() {
        return live.clone();
    }
    PreviewBinding {
        source_status: expected.source_status.clone(),
        target_status: expected.target_status.clone(),
        archive_action: expected.archive_action.clone(),
        ..live.clone()
    }
}

/// 凭据与实时绑定除「来源侧内容摘要」外是否逐项相同。
///
/// 特意**排除** `verdict`：来源追加内容后判定会被重算（fastForward 仍可能是 fastForward，
/// 也可能变成别的），凭据里的旧判定值本身不作为放行依据——放行依据永远是重算后的判定
/// 是否仍然允许用户请求的 mode。
fn binding_matches_except_source_content(expected: &PreviewBinding, live: &PreviewBinding) -> bool {
    expected.variant == live.variant
        && expected.group_id == live.group_id
        && expected.group_fingerprint == live.group_fingerprint
        // 来源的身份字段（成员 id / 账号 / 会话 id）一个都不许变：变的是「换个副本」，
        // 不是「同一个会话又长了」，不能靠重算放行。
        && expected.source.member_id == live.source.member_id
        && expected.source.uid == live.source.uid
        && expected.source.account_id == live.source.account_id
        && expected.source.session_id == live.source.session_id
        // 目标侧整份绑定逐字段比对（含原始/归一化摘要与记录数）：目标变了就必须拦。
        && expected.target == live.target
        && expected.baseline_ref == live.baseline_ref
        && expected.baseline_total_digest == live.baseline_total_digest
        && expected.baseline_record_count == live.baseline_record_count
        && expected.source_status == live.source_status
        && expected.target_status == live.target_status
        && expected.archive_action == live.archive_action
}

/// 来源侧内容摘要是否变了（三个量任一不同，与 `member_binding` 的装配口径一致）。
fn source_content_drifted(expected: &PreviewMemberBinding, live: &PreviewMemberBinding) -> bool {
    expected.raw_digest != live.raw_digest
        || expected.normalized_digest != live.normalized_digest
        || expected.record_count != live.record_count
}

/// 失配是否**只**来自「来源侧内容变化」（唯一允许重算一次的形态）。
///
/// 三条同时成立才算：①两侧正文都可验证（否则没有可执行的计划）；②除来源内容摘要外，
/// 组结构、目标绑定、基线、冻结的归档状态全部与凭据一致；③来源内容确实变了。
/// 目标侧变化、基线失效、成员替换都不在此列——那是真冲突与不可验证，必须继续拦。
fn source_only_content_drift(
    expected: &PreviewBinding,
    state: &LiveSyncState,
    mode: SyncMode,
) -> bool {
    let live = binding_for_comparison(expected, &state.live, mode);
    matches!(state.source_content, ContentState::Ready(_))
        && matches!(state.target_content, ContentState::Ready(_))
        && binding_matches_except_source_content(expected, &live)
        && source_content_drifted(&expected.source, &live.source)
}

/// 来源侧变化该怎么向用户说：追加了 N 条时给条数，否则只说「有变化」。
///
/// 不写死「追加」：来源也可能被改写（条数不变、摘要变了），把改写说成「追加 0 条」
/// 会让用户以为工具算错了。
fn source_change_phrase(appended: usize) -> String {
    if appended > 0 {
        format!("来源刚追加了 {appended} 条")
    } else {
        "来源内容刚有变化".to_string()
    }
}

/// 预览失配时的跳过文案（前缀逐字保留，只在后面补充信息）。
///
/// 这里是 issue #3 的真实路径：预览时正文完好、之后正文损坏，凭据核对会先命中（它排在
/// 模式门禁之前），于是用户只看得到「内容已变化」，看不到「坏在第几行」。至少一侧不可
/// 验证时把当前内容状态补在后面；两侧都 Ready 只是内容变多变少时不补「哪一侧坏了」，
/// 那种情况没有「哪一侧坏了」可讲，改为补上「来源刚追加了 N 条」（issue #49）。
fn stale_preview_message(
    expected: &PreviewBinding,
    mismatches: &[String],
    state: &LiveSyncState,
) -> String {
    let head = format!("检查结果已失效：{}", mismatches.join("；"));
    if let Some(sides) = unverifiable_sides(&state.source_content, &state.target_content) {
        return format!("{head}（当前内容状态：{sides}）");
    }
    let appended = state
        .live
        .source
        .record_count
        .saturating_sub(expected.source.record_count);
    if appended > 0 && source_content_drifted(&expected.source, &state.live.source) {
        return format!("{head}（{}，请重新检查）", source_change_phrase(appended));
    }
    head
}

/// 同步上下文中不变的输入（避免逐项重复解析身份）。
///
/// 源 / 目标解耦：`paths` 恒为目标档（写侧），`source_paths` 恒为源档（读侧）；
/// 同档同步时两者相同，跨档同步时指向不同数据根。
pub(in crate::modules::session) struct SyncContext<'a> {
    pub(in crate::modules::session) paths: &'a SessionPaths,
    pub(in crate::modules::session) variant: WbVariant,
    pub(in crate::modules::session) source_paths: &'a SessionPaths,
    pub(in crate::modules::session) source_variant: WbVariant,
    pub(in crate::modules::session) source_uid: &'a str,
    pub(in crate::modules::session) source_account_id: Option<String>,
    pub(in crate::modules::session) target_uid: &'a str,
    pub(in crate::modules::session) target_account_id: Option<String>,
    /// 本次进入写入前仍未完成的操作（同一目标上不得再写一次）。
    pub(in crate::modules::session) pending: &'a [Operation],
}

/// Q1 尾段 spool 的一致性用例：尾段字节/摘要必须与「从 prefix 之后重新读一遍」完全相等，
/// 且合并出的完整身份行数、总摘要与整份读取一致。2026-12-08 的 P1 实测就栽在
/// `tail_hasher` 未启动（摘要成了空串），这条用例把它钉在单测里。
#[cfg(test)]
mod q1_tail_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn tail_spool_bytes_and_digest_match_re_read_tail() {
        let root = std::env::temp_dir().join(format!("wb-q1-tail-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("source.jsonl");
        let mut file = std::fs::File::create(&source).unwrap();
        let mut lines = Vec::new();
        for index in 0..40 {
            let line = format!(
                "{{\"sessionId\":\"old-id\",\"timestamp\":{},\"role\":\"user\",\"content\":\"line-{index}\"}}",
                1_700_000_000_000_i64 + index * 1000
            );
            writeln!(file, "{line}").unwrap();
            lines.push(line);
        }
        file.sync_all().unwrap();
        let tail_text: String = lines[30..].iter().map(|line| format!("{line}\n")).collect();
        let tail = spool_tail_after_records(&root, &source, 30, "old-id", "new-id", None).unwrap();
        let spooled = std::fs::read_to_string(&tail.path).unwrap();
        let expected_tail = tail_text.replace("old-id", "new-id");
        assert_eq!(
            spooled, expected_tail,
            "尾段 spool 字节必须与逐行改写后的尾段一致"
        );
        assert_eq!(tail.bytes, expected_tail.len() as u64);
        assert_eq!(tail.tail_digest, full_digest_of(expected_tail.as_bytes()));
        assert_eq!(tail.normalized.record_count, 10);
        assert_eq!(tail.latest_at, Some(1_700_000_000_000 + 39_000));

        let prefix_file = root.join("prefix.jsonl");
        std::fs::write(
            &prefix_file,
            lines[..30]
                .iter()
                .map(|line| format!("{line}\n"))
                .collect::<String>()
                .replace("old-id", "new-id"),
        )
        .unwrap();
        let full_file = root.join("full.jsonl");
        std::fs::write(
            &full_file,
            lines
                .iter()
                .map(|line| format!("{line}\n"))
                .collect::<String>()
                .replace("old-id", "new-id"),
        )
        .unwrap();
        let prefix = session_link::read_content_summary_masking(&prefix_file, "new-id", &[]);
        let ContentState::Ready(prefix_snapshot) = prefix else {
            panic!("前缀摘要读取失败");
        };
        let full = session_link::read_content_summary_masking(&full_file, "new-id", &[]);
        let ContentState::Ready(full_snapshot) = full else {
            panic!("整份摘要读取失败");
        };
        // 尾段摘要本身只覆盖 10 行；合并后行数必须是 40，总摘要与整份重算一致。
        let merged = merge_normalized(prefix_snapshot.normalized.clone(), &tail.normalized);
        assert_eq!(merged.record_count, 40);
        assert_eq!(merged.line_digests.len(), 40);
        assert_eq!(merged.total_digest, full_snapshot.normalized.total_digest);
        std::fs::remove_dir_all(&root).ok();
    }
}

/// 同步计划预检接线用例：三档放行 / 需确认 / 警示，物理不足给差额，追加与整写磁盘口径。
#[cfg(test)]
mod preflight_wiring_tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;

    fn ample_system() -> PreflightSystem {
        PreflightSystem {
            available_mem_bytes: 16 * GIB,
            free_disk_bytes: 64 * GIB,
        }
    }

    /// <64 MiB 直接放行：不看确认参数，与旧行为逐字一致。
    #[test]
    fn small_sync_under_threshold_is_allowed_without_confirm() {
        let outcome =
            preflight_large_transfer(32 * MIB, 0, TransferMode::SyncFull, false, &ample_system());
        assert_eq!(outcome, PreflightOutcome::Allowed);
    }

    /// 1.2 GiB：未确认 → 五要素回传；确认后放行。
    #[test]
    fn sync_1_2_gib_needs_confirm_then_allowed() {
        let size = (1.2 * GIB as f64) as u64;
        let outcome =
            preflight_large_transfer(size, 0, TransferMode::SyncFull, false, &ample_system());
        let PreflightOutcome::NeedsConfirm(confirm) = outcome else {
            panic!("1.2 GiB 未确认应需确认，实际 {outcome:?}");
        };
        assert_eq!(confirm.size_bytes, size);
        assert!(confirm.est_mem_peak_bytes > 0);
        assert!(confirm.disk_needed_bytes > 0);
        assert!(!confirm.interrupt_risk.is_empty());
        assert!(
            confirm.warnings.is_empty(),
            "1.2 GiB 不到 2 GiB，不应有分钟级警示"
        );

        let confirmed =
            preflight_large_transfer(size, 0, TransferMode::SyncFull, true, &ample_system());
        assert_eq!(confirmed, PreflightOutcome::Allowed);
    }

    /// 2.2 GiB：不硬拒；未确认带分钟级 / 临时文件警示，确认后放行。
    #[test]
    fn sync_2_2_gib_unconfirmed_carries_warning_then_allows() {
        let size = (2.2 * GIB as f64) as u64;
        let outcome =
            preflight_large_transfer(size, 0, TransferMode::SyncFull, false, &ample_system());
        let PreflightOutcome::NeedsConfirm(confirm) = outcome else {
            panic!("2.2 GiB 未确认应需确认，实际 {outcome:?}");
        };
        assert!(confirm.warnings.iter().any(|w| w.contains("分钟级")));
        assert!(confirm.warnings.iter().any(|w| w.contains("临时文件")));

        let confirmed =
            preflight_large_transfer(size, 0, TransferMode::SyncFull, true, &ample_system());
        assert_eq!(confirmed, PreflightOutcome::Allowed);
    }

    /// 整写磁盘口径 = 目标 + 临时 + 备份（源 + 目标 + 源）。
    #[test]
    fn sync_full_disk_basis_uses_target_and_two_source() {
        let source = 1_200 * MIB;
        let target = 300 * MIB;
        let outcome = preflight_large_transfer(
            source,
            target,
            TransferMode::SyncFull,
            false,
            &ample_system(),
        );
        let PreflightOutcome::NeedsConfirm(confirm) = outcome else {
            panic!("应需确认，实际 {outcome:?}");
        };
        assert_eq!(confirm.disk_needed_bytes, source + target + source);
    }

    /// 追加磁盘口径 = 目标 + 尾段 + 备份（目标 + 源 + 源）。
    #[test]
    fn sync_append_disk_basis_uses_target_and_two_source() {
        let source = 1_200 * MIB;
        let target = 300 * MIB;
        let outcome = preflight_large_transfer(
            source,
            target,
            TransferMode::SyncAppend,
            false,
            &ample_system(),
        );
        let PreflightOutcome::NeedsConfirm(confirm) = outcome else {
            panic!("应需确认，实际 {outcome:?}");
        };
        assert_eq!(confirm.disk_needed_bytes, target + source + source);
    }

    /// 内存不足：拒绝文案带「还差」具体差额。
    #[test]
    fn sync_memory_shortfall_rejects_with_delta() {
        let tight_mem = PreflightSystem {
            available_mem_bytes: 32 * MIB,
            free_disk_bytes: 64 * GIB,
        };
        let rejected =
            preflight_large_transfer(1_200 * MIB, 0, TransferMode::SyncAppend, false, &tight_mem);
        let PreflightOutcome::Rejected(reason) = rejected else {
            panic!("内存不足应拒绝，实际 {rejected:?}");
        };
        assert!(reason.contains("可用物理内存不足"), "{reason}");
        assert!(reason.contains("还差"), "{reason}");
    }

    /// 磁盘不足：拒绝文案带「还差」具体差额。
    #[test]
    fn sync_disk_shortfall_rejects_with_delta() {
        let tight_disk = PreflightSystem {
            available_mem_bytes: 16 * GIB,
            free_disk_bytes: GIB,
        };
        let rejected =
            preflight_large_transfer(1_200 * MIB, 0, TransferMode::SyncFull, false, &tight_disk);
        let PreflightOutcome::Rejected(reason) = rejected else {
            panic!("磁盘不足应拒绝，实际 {rejected:?}");
        };
        assert!(reason.contains("磁盘空间不足"), "{reason}");
        assert!(reason.contains("还差"), "{reason}");
    }
}
