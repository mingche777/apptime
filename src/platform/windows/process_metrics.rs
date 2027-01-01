//! 全量进程指标采集：`NtQuerySystemInformation(SystemProcessInformation)` + CPU 差分。
//!
//! - 一次系统调用拿到全部进程（PID/PPID/映像名/CPU 时间/私有工作集/线程/句柄/SessionId），
//!   不对每个进程 `OpenProcess`；
//! - 复用缓冲区（初始 2 MB，上限 8 MB；长度不足时按 `ReturnLength` 扩容后重试一次）；
//! - CPU% 口径与任务管理器一致：`Δ进程 CPU 时间 / Δ系统总 CPU 容量时间 × 100%`（100% = 全部核心满载）；
//! - 内存取 `WorkingSetPrivateSize`（与任务管理器"内存"列一致）；
//! - PID 0 无 ImageName，映射为 `System Idle Process`，其 CPU 为系统空闲占比（不参与"非空闲进程 CPU 之和"统计）；
//! - 解析逻辑 `parse_snapshot` 与差分逻辑 `CpuDiffer` 均为纯函数，可用固定字节样本做单元测试。

use std::collections::HashMap;
use std::ffi::c_void;
use std::fmt;
use std::time::{Duration, Instant};

use crate::platform::windows::ffi;

/// SystemProcessInformation 信息类。
pub const SYSTEM_PROCESS_INFORMATION_CLASS: u32 = 5;
/// STATUS_INFO_LENGTH_MISMATCH。
pub const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
/// 默认初始缓冲区：2 MB（M0 实测 356 进程约占用 727 KB）。
pub const DEFAULT_INITIAL_BUFFER_BYTES: usize = 2 * 1024 * 1024;
/// 缓冲区上限：8 MB（方案 6.2 第 9 条）。
pub const MAX_BUFFER_BYTES: usize = 8 * 1024 * 1024;

// SYSTEM_PROCESS_INFORMATION（x64）字段偏移，已与 Windows SDK / M0 实测布局核对。
const OFF_NEXT_ENTRY: usize = 0;
const OFF_NUMBER_OF_THREADS: usize = 4;
const OFF_WORKING_SET_PRIVATE_SIZE: usize = 8;
const OFF_CREATE_TIME: usize = 32;
const OFF_USER_TIME: usize = 40;
const OFF_KERNEL_TIME: usize = 48;
const OFF_IMAGE_NAME_LENGTH: usize = 56;
const OFF_IMAGE_NAME_BUFFER: usize = 64;
const OFF_UNIQUE_PROCESS_ID: usize = 80;
const OFF_INHERITED_FROM_PID: usize = 88;
const OFF_HANDLE_COUNT: usize = 96;
const OFF_SESSION_ID: usize = 100;
const OFF_WORKING_SET_SIZE: usize = 144;
/// 解析所需的最小单条结构长度（读到 WorkingSetSize 末尾）。
const ENTRY_MIN_SIZE: usize = 152;

/// 单条进程快照（解析后的原始数据，与平台无关）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawEntry {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    /// 进程创建时间（FILETIME 100ns），用于识别 PID 复用。
    pub create_time: i64,
    pub kernel_time: i64,
    pub user_time: i64,
    /// WorkingSetPrivateSize（字节）。
    pub ws_private: i64,
    /// WorkingSetSize（字节）。
    pub working_set: u64,
    pub threads: u32,
    pub handles: u32,
    pub session_id: u32,
}

impl RawEntry {
    pub fn cpu_time_100ns(&self) -> i64 {
        self.kernel_time.saturating_add(self.user_time)
    }
}

/// 快照解析错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    Truncated {
        offset: usize,
        needed: usize,
    },
    InvalidNextOffset {
        offset: usize,
        next: usize,
    },
    StringOutOfBounds {
        offset: usize,
        ptr: usize,
        len: usize,
    },
    TooManyEntries,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::Truncated { offset, needed } => {
                write!(
                    f,
                    "快照缓冲区在偏移 {offset} 处被截断（需要 {needed} 字节）"
                )
            }
            ParseError::InvalidNextOffset { offset, next } => {
                write!(f, "快照偏移 {offset} 处的 NextEntryOffset 非法：{next}")
            }
            ParseError::StringOutOfBounds { offset, ptr, len } => {
                write!(
                    f,
                    "快照偏移 {offset} 处的 ImageName 缓冲区越界（ptr={ptr:#x}, len={len}）"
                )
            }
            ParseError::TooManyEntries => write!(f, "快照条目数超过安全上限"),
        }
    }
}

impl std::error::Error for ParseError {}

fn read_u16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_u64(buf: &[u8], off: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&buf[off..off + 8]);
    u64::from_le_bytes(a)
}

fn read_i64(buf: &[u8], off: usize) -> i64 {
    read_u64(buf, off) as i64
}

fn read_usize(buf: &[u8], off: usize) -> usize {
    read_u64(buf, off) as usize
}

/// 规范化快照中的映像名：取 basename（去除设备路径/完整路径）；空名时 PID 0 映射为
/// `System Idle Process`，其余回退为 `[pid N]`。
pub fn normalize_image_name(pid: u32, raw: &str) -> String {
    let trimmed = raw.trim_matches(|c| c == '\0' || c == ' ');
    let base = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed).trim();
    if base.is_empty() {
        if pid == 0 {
            "System Idle Process".to_string()
        } else {
            format!("[pid {}]", pid)
        }
    } else {
        base.to_string()
    }
}

/// 解析 `NtQuerySystemInformation(SystemProcessInformation)` 返回的原始内存块（x64 布局）。
pub fn parse_snapshot(buf: &[u8]) -> Result<Vec<RawEntry>, ParseError> {
    if buf.is_empty() {
        return Ok(Vec::new());
    }
    let base_addr = buf.as_ptr() as usize;
    let mut entries = Vec::new();
    let mut offset = 0usize;
    const MAX_ENTRIES: usize = 100_000;

    loop {
        if entries.len() >= MAX_ENTRIES {
            return Err(ParseError::TooManyEntries);
        }
        if offset + ENTRY_MIN_SIZE > buf.len() {
            return Err(ParseError::Truncated {
                offset,
                needed: ENTRY_MIN_SIZE,
            });
        }
        let next = read_u32(buf, offset + OFF_NEXT_ENTRY) as usize;
        let threads = read_u32(buf, offset + OFF_NUMBER_OF_THREADS);
        let ws_private = read_i64(buf, offset + OFF_WORKING_SET_PRIVATE_SIZE);
        let create_time = read_i64(buf, offset + OFF_CREATE_TIME);
        let user_time = read_i64(buf, offset + OFF_USER_TIME);
        let kernel_time = read_i64(buf, offset + OFF_KERNEL_TIME);
        let name_len = read_u16(buf, offset + OFF_IMAGE_NAME_LENGTH) as usize;
        let name_ptr = read_usize(buf, offset + OFF_IMAGE_NAME_BUFFER);
        let pid_usize = read_usize(buf, offset + OFF_UNIQUE_PROCESS_ID);
        let ppid_usize = read_usize(buf, offset + OFF_INHERITED_FROM_PID);
        let handles = read_u32(buf, offset + OFF_HANDLE_COUNT);
        let session_id = read_u32(buf, offset + OFF_SESSION_ID);
        let working_set = read_u64(buf, offset + OFF_WORKING_SET_SIZE) as usize as u64;

        let raw_name = if name_len == 0 {
            String::new()
        } else {
            let end = name_ptr
                .checked_add(name_len)
                .ok_or(ParseError::StringOutOfBounds {
                    offset,
                    ptr: name_ptr,
                    len: name_len,
                })?;
            if name_ptr < base_addr || end > base_addr + buf.len() {
                return Err(ParseError::StringOutOfBounds {
                    offset,
                    ptr: name_ptr,
                    len: name_len,
                });
            }
            let start = name_ptr - base_addr;
            let raw = &buf[start..start + name_len];
            let mut units = Vec::with_capacity(name_len / 2);
            let mut i = 0usize;
            while i + 1 < raw.len() {
                units.push(u16::from_le_bytes([raw[i], raw[i + 1]]));
                i += 2;
            }
            String::from_utf16_lossy(&units)
        };

        let pid = pid_usize as u32;
        let ppid = ppid_usize as u32;
        entries.push(RawEntry {
            pid,
            ppid,
            name: normalize_image_name(pid, &raw_name),
            create_time,
            kernel_time,
            user_time,
            ws_private,
            working_set,
            threads,
            handles,
            session_id,
        });

        if next == 0 {
            break;
        }
        if next < ENTRY_MIN_SIZE {
            return Err(ParseError::InvalidNextOffset { offset, next });
        }
        offset = offset.checked_add(next).ok_or(ParseError::Truncated {
            offset,
            needed: ENTRY_MIN_SIZE,
        })?;
    }
    Ok(entries)
}

/// 系统总时间（100ns）。`kernel` 包含 `idle`，`total = kernel + user` 即全部逻辑核心的总容量时间。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SystemTimes {
    pub idle: i64,
    pub kernel: i64,
    pub user: i64,
}

impl SystemTimes {
    pub fn total(&self) -> i64 {
        self.kernel.saturating_add(self.user)
    }
}

/// 读取 `GetSystemTimes`。
pub fn read_system_times() -> Option<SystemTimes> {
    let mut idle = ffi::FILETIME::default();
    let mut kernel = ffi::FILETIME::default();
    let mut user = ffi::FILETIME::default();
    let ok = unsafe { ffi::GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    if ok == 0 {
        return None;
    }
    Some(SystemTimes {
        idle: idle.to_u64() as i64,
        kernel: kernel.to_u64() as i64,
        user: user.to_u64() as i64,
    })
}

/// 单次快照的 CPU 结果。
#[derive(Debug, Clone, PartialEq)]
pub struct CpuFrame {
    /// 与输入 entries 一一对应的 CPU%（首次无基线为 0；新出现进程首个周期为 0）。
    pub per_entry: Vec<f32>,
    /// 系统总忙碌占比（100% = 全部核心满载）。
    pub system_busy_pct: f32,
    /// 系统总空闲占比。
    pub system_idle_pct: f32,
    /// 所有非 PID 0 进程 CPU% 之和（用于与 `system_busy_pct` 做口径校验）。
    pub sum_excl_idle_pct: f32,
    /// 系统总容量时间增量（100ns）；首次为 0。
    pub total_delta_100ns: i64,
}

/// 进程 CPU 差分器：保存上一次快照的进程 CPU 时间与系统总时间。
#[derive(Debug, Clone, Default)]
pub struct CpuDiffer {
    prev_proc: HashMap<(u32, i64), i64>,
    prev_total: Option<i64>,
    prev_idle: Option<i64>,
}

impl CpuDiffer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.prev_proc.clear();
        self.prev_total = None;
        self.prev_idle = None;
    }

    /// 计算本次快照的 CPU%，并更新基线。
    pub fn compute(&mut self, entries: &[RawEntry], times: SystemTimes) -> CpuFrame {
        let total_delta = match self.prev_total {
            Some(prev) => (times.total() - prev).max(0),
            None => 0,
        };
        let idle_delta = match self.prev_idle {
            Some(prev) => (times.idle - prev).max(0),
            None => 0,
        };
        let (system_busy_pct, system_idle_pct) = if total_delta > 0 {
            let idle = (idle_delta as f64 / total_delta as f64 * 100.0).clamp(0.0, 100.0);
            let busy = ((total_delta - idle_delta).max(0) as f64 / total_delta as f64 * 100.0)
                .clamp(0.0, 100.0);
            (busy as f32, idle as f32)
        } else {
            (0.0, 0.0)
        };

        let mut per_entry = Vec::with_capacity(entries.len());
        let mut sum_excl_idle = 0.0f64;
        for e in entries {
            let cur = e.cpu_time_100ns();
            let pct = if total_delta > 0 {
                match self.prev_proc.get(&(e.pid, e.create_time)) {
                    Some(&prev) => {
                        let delta = (cur - prev).max(0);
                        (delta as f64 / total_delta as f64 * 100.0) as f32
                    }
                    // 新出现进程（含 PID 复用）无上一周期基线 → 0
                    None => 0.0,
                }
            } else {
                0.0
            };
            per_entry.push(pct);
            if e.pid != 0 {
                sum_excl_idle += pct as f64;
            }
        }

        // 更新基线：只保留当前仍存在的 (pid, create_time)，避免 map 无限增长。
        self.prev_proc.clear();
        for e in entries {
            self.prev_proc
                .insert((e.pid, e.create_time), e.cpu_time_100ns());
        }
        self.prev_total = Some(times.total());
        self.prev_idle = Some(times.idle);

        CpuFrame {
            per_entry,
            system_busy_pct,
            system_idle_pct,
            sum_excl_idle_pct: sum_excl_idle as f32,
            total_delta_100ns: total_delta,
        }
    }
}

/// 采集错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetricsError {
    NtStatus(i32),
    BufferTooSmall { required: usize, max: usize },
    Parse(ParseError),
    SystemTimesUnavailable,
}

impl fmt::Display for MetricsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MetricsError::NtStatus(status) => {
                write!(f, "NtQuerySystemInformation 失败，NTSTATUS={status:#x}")
            }
            MetricsError::BufferTooSmall { required, max } => {
                write!(f, "进程快照缓冲区需求 {required} 字节超过上限 {max} 字节")
            }
            MetricsError::Parse(e) => write!(f, "进程快照解析失败：{e}"),
            MetricsError::SystemTimesUnavailable => write!(f, "GetSystemTimes 调用失败"),
        }
    }
}

impl std::error::Error for MetricsError {}

impl From<ParseError> for MetricsError {
    fn from(e: ParseError) -> Self {
        MetricsError::Parse(e)
    }
}

/// 一次完整采样的结果。
#[derive(Debug, Clone)]
pub struct ProcessSnapshotSample {
    pub entries: Vec<RawEntry>,
    pub cpu: CpuFrame,
    /// 本次采样总耗时（毫秒，含系统调用、解析、CPU 差分）。
    pub sample_ms: f64,
    /// 纯系统调用耗时（毫秒；含因扩容重试的调用）。
    pub syscall_ms: f64,
    /// 解析 + CPU 差分耗时（毫秒）。
    pub parse_ms: f64,
    /// 缓冲区当前容量（字节）。
    pub capacity: usize,
    /// 本次返回的已用字节数（ReturnLength）。
    pub used_bytes: usize,
    /// 累计扩容次数。
    pub grow_count: u32,
    pub process_count: usize,
}

/// 全量进程指标采样器（复用缓冲区，跨采样保留 CPU 基线）。
#[derive(Debug)]
pub struct ProcessMetricsSampler {
    buffer: Vec<u8>,
    used_bytes: usize,
    grow_count: u32,
    differ: CpuDiffer,
}

impl ProcessMetricsSampler {
    /// 以指定初始缓冲容量创建（会被限制在 [64 KB, 8 MB]）。
    pub fn new(initial_bytes: usize) -> Self {
        let cap = initial_bytes.clamp(64 * 1024, MAX_BUFFER_BYTES);
        Self {
            buffer: vec![0u8; cap],
            used_bytes: 0,
            grow_count: 0,
            differ: CpuDiffer::new(),
        }
    }

    pub fn with_default_buffer() -> Self {
        Self::new(DEFAULT_INITIAL_BUFFER_BYTES)
    }

    pub fn capacity(&self) -> usize {
        self.buffer.len()
    }

    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    pub fn grow_count(&self) -> u32 {
        self.grow_count
    }

    /// 执行一次全量进程快照并计算 CPU%。首次调用建立基线（CPU% 全为 0）。
    pub fn sample(&mut self) -> Result<ProcessSnapshotSample, MetricsError> {
        let t_start = Instant::now();
        let mut syscall_time = Duration::ZERO;
        let mut attempts = 0u32;

        loop {
            let cap = self.buffer.len();
            let mut ret_len: u32 = 0;
            let call_start = Instant::now();
            let status = unsafe {
                ffi::NtQuerySystemInformation(
                    SYSTEM_PROCESS_INFORMATION_CLASS,
                    self.buffer.as_mut_ptr() as *mut c_void,
                    cap as u32,
                    &mut ret_len,
                )
            };
            syscall_time += call_start.elapsed();

            if status == 0 {
                let used = if ret_len == 0 {
                    cap
                } else {
                    (ret_len as usize).min(cap)
                };
                self.used_bytes = used;

                let parse_start = Instant::now();
                let entries = parse_snapshot(&self.buffer[..used])?;
                let times = read_system_times().ok_or(MetricsError::SystemTimesUnavailable)?;
                let cpu = self.differ.compute(&entries, times);
                let parse_dur = parse_start.elapsed();

                return Ok(ProcessSnapshotSample {
                    process_count: entries.len(),
                    entries,
                    cpu,
                    sample_ms: t_start.elapsed().as_secs_f64() * 1000.0,
                    syscall_ms: syscall_time.as_secs_f64() * 1000.0,
                    parse_ms: parse_dur.as_secs_f64() * 1000.0,
                    capacity: self.buffer.len(),
                    used_bytes: self.used_bytes,
                    grow_count: self.grow_count,
                });
            }

            if status == STATUS_INFO_LENGTH_MISMATCH {
                attempts += 1;
                let need = ret_len as usize;
                if need > MAX_BUFFER_BYTES {
                    return Err(MetricsError::BufferTooSmall {
                        required: need,
                        max: MAX_BUFFER_BYTES,
                    });
                }
                let new_cap = need.max(cap + cap / 2).clamp(1024 * 1024, MAX_BUFFER_BYTES);
                if new_cap <= cap || attempts > 3 {
                    return Err(MetricsError::NtStatus(status));
                }
                self.buffer.resize(new_cap, 0);
                self.grow_count += 1;
                continue;
            }

            return Err(MetricsError::NtStatus(status));
        }
    }
}

impl Default for ProcessMetricsSampler {
    fn default() -> Self {
        Self::with_default_buffer()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_u16(buf: &mut [u8], off: usize, v: u16) {
        buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
    }
    fn write_u32(buf: &mut [u8], off: usize, v: u32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn write_u64(buf: &mut [u8], off: usize, v: u64) {
        buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }
    fn write_i64(buf: &mut [u8], off: usize, v: i64) {
        write_u64(buf, off, v as u64);
    }

    /// 构造合成快照：每条记录 256 字节头 + 内联 UTF-16LE 映像名（8 字节对齐）。
    fn build_entry(name: &str) -> Vec<u8> {
        let mut e = vec![0u8; 256];
        let units: Vec<u16> = name.encode_utf16().collect();
        for u in &units {
            e.extend_from_slice(&u.to_le_bytes());
        }
        while e.len() % 8 != 0 {
            e.push(0);
        }
        e
    }

    #[allow(clippy::too_many_arguments)]
    fn set_entry(
        buf: &mut [u8],
        offset: usize,
        next: u32,
        pid: u32,
        ppid: u32,
        name_ptr: usize,
        name_len: usize,
        kernel: i64,
        user: i64,
        ws_private: i64,
        ws: u64,
        threads: u32,
        handles: u32,
        session: u32,
        create_time: i64,
    ) {
        write_u32(buf, offset, next);
        write_u32(buf, offset + OFF_NUMBER_OF_THREADS, threads);
        write_i64(buf, offset + OFF_WORKING_SET_PRIVATE_SIZE, ws_private);
        write_i64(buf, offset + OFF_CREATE_TIME, create_time);
        write_i64(buf, offset + OFF_USER_TIME, user);
        write_i64(buf, offset + OFF_KERNEL_TIME, kernel);
        write_u16(buf, offset + OFF_IMAGE_NAME_LENGTH, name_len as u16);
        write_u16(buf, offset + OFF_IMAGE_NAME_LENGTH + 2, name_len as u16);
        write_u64(buf, offset + OFF_IMAGE_NAME_BUFFER, name_ptr as u64);
        write_u64(buf, offset + OFF_UNIQUE_PROCESS_ID, pid as u64);
        write_u64(buf, offset + OFF_INHERITED_FROM_PID, ppid as u64);
        write_u32(buf, offset + OFF_HANDLE_COUNT, handles);
        write_u32(buf, offset + OFF_SESSION_ID, session);
        write_u64(buf, offset + OFF_WORKING_SET_SIZE, ws);
    }

    #[test]
    fn parse_two_entries_with_names() {
        let e1 = build_entry("chrome.exe");
        let e2 = build_entry(""); // PID 0 无映像名
        let len1 = e1.len();
        let len2 = e2.len();
        let mut buf = Vec::new();
        buf.extend_from_slice(&e1);
        buf.extend_from_slice(&e2);
        let base = buf.as_ptr() as usize;
        let name_ptr1 = base + 256;
        let name_len1 = "chrome.exe".encode_utf16().count() * 2;

        // 第二段（PID 0）名字长度为 0，name_ptr 置 0
        set_entry(
            &mut buf,
            0,
            len1 as u32,
            1234,
            4,
            name_ptr1,
            name_len1,
            50,
            70,
            2048,
            8192,
            12,
            300,
            1,
            111,
        );
        set_entry(
            &mut buf, len1, 0, 0, 0, 0, 0, 100, 0, 0, 4096, 1, 10, 0, 222,
        );
        let entries = parse_snapshot(&buf).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].pid, 1234);
        assert_eq!(entries[0].ppid, 4);
        assert_eq!(entries[0].name, "chrome.exe");
        assert_eq!(entries[0].kernel_time, 50);
        assert_eq!(entries[0].user_time, 70);
        assert_eq!(entries[0].cpu_time_100ns(), 120);
        assert_eq!(entries[0].ws_private, 2048);
        assert_eq!(entries[0].working_set, 8192);
        assert_eq!(entries[0].threads, 12);
        assert_eq!(entries[0].handles, 300);
        assert_eq!(entries[0].session_id, 1);
        assert_eq!(entries[0].create_time, 111);
        assert_eq!(entries[1].pid, 0);
        assert_eq!(entries[1].name, "System Idle Process");
        assert_eq!(entries[1].working_set, 4096);
        assert_eq!(len2 % 8, 0);
    }

    #[test]
    fn parse_device_path_uses_basename() {
        let raw = "\\Device\\HarddiskVolume3\\Windows\\System32\\svchost.exe";
        let e = build_entry(raw);
        let mut buf = e.clone();
        let base = buf.as_ptr() as usize;
        let name_len = raw.encode_utf16().count() * 2;
        set_entry(
            &mut buf,
            0,
            0,
            500,
            4,
            base + 256,
            name_len,
            0,
            0,
            0,
            0,
            1,
            1,
            0,
            0,
        );
        let entries = parse_snapshot(&buf).unwrap();
        assert_eq!(entries[0].name, "svchost.exe");
    }

    #[test]
    fn normalize_name_fallbacks() {
        assert_eq!(normalize_image_name(0, ""), "System Idle Process");
        assert_eq!(normalize_image_name(42, ""), "[pid 42]");
        assert_eq!(normalize_image_name(42, "  C:\\x\\Code.exe\0 "), "Code.exe");
        assert_eq!(normalize_image_name(42, "System"), "System");
    }

    #[test]
    fn parse_rejects_truncated_buffer() {
        assert_eq!(
            parse_snapshot(&[0u8; 10]),
            Err(ParseError::Truncated {
                offset: 0,
                needed: ENTRY_MIN_SIZE
            })
        );
        let mut buf = build_entry("a.exe");
        set_entry(&mut buf, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0);
        buf.truncate(200);
        // NextEntryOffset=0 时只要求首条头完整（152 字节），截断到 200 仍可解析；
        // 再截断到 100 字节则应报错。
        assert!(parse_snapshot(&buf).is_ok());
        buf.truncate(100);
        assert!(matches!(
            parse_snapshot(&buf),
            Err(ParseError::Truncated { .. })
        ));
    }

    #[test]
    fn parse_rejects_bad_next_offset_and_oob_string() {
        let mut buf = build_entry("a.exe");
        set_entry(&mut buf, 0, 4, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0);
        assert_eq!(
            parse_snapshot(&buf),
            Err(ParseError::InvalidNextOffset { offset: 0, next: 4 })
        );

        let mut buf = build_entry("a.exe");
        set_entry(
            &mut buf,
            0,
            0,
            1,
            0,
            0xDEAD_BEEF,
            10,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        );
        assert!(matches!(
            parse_snapshot(&buf),
            Err(ParseError::StringOutOfBounds { .. })
        ));
    }

    #[test]
    fn parse_empty_or_odd_length_string() {
        assert!(parse_snapshot(&[]).unwrap().is_empty());
        let e = build_entry("ab.exe");
        let mut buf = e.clone();
        let base = buf.as_ptr() as usize;
        // 长度为奇数（截断在 UTF-16 字符中间）时按偶数字节解码，不 panic
        set_entry(&mut buf, 0, 0, 7, 0, base + 256, 5, 0, 0, 0, 0, 0, 0, 0, 0);
        let entries = parse_snapshot(&buf).unwrap();
        assert_eq!(entries[0].name, "ab");
    }

    fn entry(pid: u32, create: i64, cpu: i64) -> RawEntry {
        RawEntry {
            pid,
            ppid: 0,
            name: format!("p{pid}.exe"),
            create_time: create,
            kernel_time: cpu / 2,
            user_time: cpu - cpu / 2,
            ws_private: 1000,
            working_set: 2000,
            threads: 1,
            handles: 10,
            session_id: 1,
        }
    }

    #[test]
    fn cpu_first_sample_is_zero_baseline() {
        let mut differ = CpuDiffer::new();
        let entries = vec![entry(0, 1, 0), entry(100, 1, 10), entry(200, 1, 20)];
        let times = SystemTimes {
            idle: 1000,
            kernel: 2000,
            user: 1000,
        };
        let frame = differ.compute(&entries, times);
        assert_eq!(frame.total_delta_100ns, 0);
        assert_eq!(frame.system_busy_pct, 0.0);
        assert_eq!(frame.system_idle_pct, 0.0);
        assert_eq!(frame.per_entry, vec![0.0, 0.0, 0.0]);
        assert_eq!(frame.sum_excl_idle_pct, 0.0);
    }

    #[test]
    fn cpu_second_sample_matches_taskmgr_caliber() {
        let mut differ = CpuDiffer::new();
        let e1 = vec![entry(0, 1, 0), entry(100, 1, 10), entry(200, 1, 20)];
        let t1 = SystemTimes {
            idle: 1000,
            kernel: 2000,
            user: 1000,
        };
        differ.compute(&e1, t1);

        // 系统容量增量 1000（kernel +500, user +500）；idle +600 → busy 40%
        let t2 = SystemTimes {
            idle: 1600,
            kernel: 2500,
            user: 1500,
        };
        // PID 100 增加 300（30%），PID 200 增加 100（10%），PID 0（idle）增加 600（60%）
        let e2 = vec![entry(0, 1, 600), entry(100, 1, 310), entry(200, 1, 120)];
        let frame = differ.compute(&e2, t2);
        assert_eq!(frame.total_delta_100ns, 1000);
        assert!((frame.system_busy_pct - 40.0).abs() < 1e-4);
        assert!((frame.system_idle_pct - 60.0).abs() < 1e-4);
        assert_eq!(frame.per_entry.len(), 3);
        assert!((frame.per_entry[0] - 60.0).abs() < 1e-4);
        assert!((frame.per_entry[1] - 30.0).abs() < 1e-4);
        assert!((frame.per_entry[2] - 10.0).abs() < 1e-4);
        // 非 idle 进程之和 = 40%，与系统忙碌占比一致（口径校验）
        assert!((frame.sum_excl_idle_pct - frame.system_busy_pct).abs() < 1e-4);
    }

    #[test]
    fn cpu_new_process_and_exited_process_and_pid_reuse() {
        let mut differ = CpuDiffer::new();
        let t1 = SystemTimes {
            idle: 0,
            kernel: 1000,
            user: 0,
        };
        differ.compute(&[entry(10, 1, 100)], t1);

        let t2 = SystemTimes {
            idle: 100,
            kernel: 1500,
            user: 500,
        };
        // PID 10 退出；PID 20 新出现（首个周期 0）；PID 10 被复用但 create_time 不同（基线重置 → 0）
        let frame = differ.compute(&[entry(20, 2, 500), entry(10, 2, 900)], t2);
        assert_eq!(frame.per_entry, vec![0.0, 0.0]);
        // 旧基线已清理：再次采样 PID 10（create_time=2）应开始计算增量
        let t3 = SystemTimes {
            idle: 600,
            kernel: 2000,
            user: 1000,
        };
        let frame = differ.compute(&[entry(20, 2, 600), entry(10, 2, 1000)], t3);
        // total_delta = (3000-2000)=1000；20 增 100 → 10%；10 增 100 → 10%；PID0 增 400 → 40%
        assert!((frame.per_entry[0] - 10.0).abs() < 1e-4);
        assert!((frame.per_entry[1] - 10.0).abs() < 1e-4);
    }

    #[test]
    fn cpu_handles_zero_or_backwards_deltas() {
        let mut differ = CpuDiffer::new();
        let t1 = SystemTimes {
            idle: 100,
            kernel: 200,
            user: 100,
        };
        differ.compute(&[entry(1, 1, 50)], t1);
        // 计数器回绕/时钟未前进：不出现负数与 NaN
        let t2 = SystemTimes {
            idle: 50,
            kernel: 150,
            user: 90,
        };
        let frame = differ.compute(&[entry(1, 1, 10)], t2);
        assert_eq!(frame.total_delta_100ns, 0);
        assert_eq!(frame.per_entry, vec![0.0]);
        assert_eq!(frame.system_busy_pct, 0.0);
        assert!(frame.system_idle_pct.is_finite());
    }

    #[test]
    fn cpu_new_entry_after_baseline_gets_zero_then_values() {
        let mut differ = CpuDiffer::new();
        let t1 = SystemTimes {
            idle: 0,
            kernel: 100,
            user: 0,
        };
        differ.compute(&[entry(1, 1, 10)], t1);
        let t2 = SystemTimes {
            idle: 50,
            kernel: 200,
            user: 100,
        };
        // PID 2 首次出现（即使其 cpu 时间不为 0 也按 0 计，避免把历史累计算进本周期）
        let f2 = differ.compute(&[entry(1, 1, 60), entry(2, 2, 9999)], t2);
        assert!((f2.per_entry[0] - (50.0 / 200.0 * 100.0)).abs() < 1e-4);
        assert_eq!(f2.per_entry[1], 0.0);
        assert_eq!(f2.sum_excl_idle_pct, f2.per_entry[0] + f2.per_entry[1]);
    }

    #[test]
    fn sampler_rejects_invalid_initial_args_clamped() {
        let s = ProcessMetricsSampler::new(1);
        assert_eq!(s.capacity(), 64 * 1024);
        let s = ProcessMetricsSampler::new(usize::MAX);
        assert_eq!(s.capacity(), MAX_BUFFER_BYTES);
    }
}
