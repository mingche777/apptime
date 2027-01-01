//! 领域数据模型。全部为纯数据类型，不依赖 Windows API，便于单元测试。

use serde::{Deserialize, Serialize};

/// 单调时钟时间点（毫秒）。仅用于计算时长，不用于落库时间戳。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct MonoTime(pub i64);

impl MonoTime {
    pub fn as_ms(self) -> i64 {
        self.0
    }

    /// `self - earlier` 的毫秒差（可能为负）。
    pub fn diff_ms(self, earlier: MonoTime) -> i64 {
        self.0 - earlier.0
    }
}

/// 采集器 / 状态机会话状态（对应方案 3.5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Active,
    Idle,
    Locked,
    Suspended,
    Paused,
}

impl SessionState {
    pub fn as_str(self) -> &'static str {
        match self {
            SessionState::Active => "active",
            SessionState::Idle => "idle",
            SessionState::Locked => "locked",
            SessionState::Suspended => "suspended",
            SessionState::Paused => "paused",
        }
    }
}

/// 任务管理器"进程"页的三类分组。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProcessGroupKind {
    App,
    Background,
    Windows,
}

impl ProcessGroupKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ProcessGroupKind::App => "app",
            ProcessGroupKind::Background => "background",
            ProcessGroupKind::Windows => "windows",
        }
    }
}

/// 进程身份与任务管理器风格展示信息（统计键 = 进程映像名，不区分大小写）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub pid: u32,
    /// 进程映像名（如 `chrome.exe`、`System`）。
    pub name: String,
    pub display_name: String,
    pub group_kind: ProcessGroupKind,
    /// 任务管理器"进程"页应用分组显示名（如 `Google Chrome`、`Windows 资源管理器`）；后台/系统进程为 None。
    pub group_label: Option<String>,
}

/// 进程名归一化键：去首尾空白 + 转小写（Windows 进程映像名不区分大小写）。
pub fn process_key(name: &str) -> String {
    name.trim().to_lowercase()
}

/// 前台窗口归属：区分"正常进程 / 被排除项 / 未知（NULL 等噪声）"。
///
/// - `Unknown`：`GetForegroundWindow` 返回空等瞬时情况，按噪声处理（沿用上一状态，不切分片段）。
/// - `Excluded`：本工具自身或 `exclude_processes` 中的进程，不计时，并截断当前片段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Foreground {
    Process { pid: u32, name: String },
    Excluded { pid: u32, name: String },
    Unknown,
}

impl Foreground {
    pub fn process(&self) -> Option<(&str, u32)> {
        match self {
            Foreground::Process { pid, name } => Some((name.as_str(), *pid)),
            _ => None,
        }
    }

    /// 用于去抖动比较的键（忽略 PID：同名不同 PID 不视为切换）。
    pub fn switch_key(&self) -> Option<(bool, String)> {
        match self {
            Foreground::Process { name, .. } => Some((true, process_key(name))),
            Foreground::Excluded { name, .. } => Some((false, process_key(name))),
            Foreground::Unknown => None,
        }
    }
}

/// 状态机输入的一次采样（由平台 Collector 或测试注入）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    pub at: MonoTime,
    /// 采样时刻的 UTC 毫秒（用于片段起止时间与跨日切分；时长仍由单调时钟差值决定）。
    pub wall_utc_ms: i64,
    /// 采样时刻本地时区相对 UTC 的偏移秒数（东八区为 +28800）。
    pub local_offset_sec: i32,
    /// 前台窗口归属（仅用于界面展示"当前前台进程"与高亮，不再决定计时归属）。
    pub foreground: Foreground,
    /// 采样时刻正在运行的进程映像名列表（同名去重前可含重复）。
    /// 自 1.3.0 起运行即计入：列表中的每个非系统、非排除进程名都会独立累计时长，可相互重叠。
    pub running_processes: Vec<String>,
    /// 距上次键鼠输入的毫秒数（`GetLastInputInfo` 口径；仅用于界面状态显示，空闲仍计入时长）。
    pub idle_ms: u32,
    /// 当前会话是否锁屏（或已断开）。
    pub locked: bool,
    /// 系统是否处于休眠/待机。
    pub suspended: bool,
    /// 系统当前是否有媒体在播放（原始值，未去抖；仅用于界面状态展示，不影响计时归属）。
    pub media_playing_raw: bool,
}

/// 片段结束原因（与数据库 `usage_session.end_reason` 枚举一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EndReason {
    /// 旧版前台切换口径遗留值，仅用于兼容历史记录。
    Switch,
    /// 旧版空闲口径遗留值，仅用于兼容历史记录。
    Idle,
    Lock,
    Suspend,
    Pause,
    Exit,
    DayBoundary,
    UnknownGap,
    /// 进程退出（或不再计入）时结束该进程的片段；其他仍在运行的进程继续累计。
    ProcessExit,
}

impl EndReason {
    pub fn as_str(self) -> &'static str {
        match self {
            EndReason::Switch => "switch",
            EndReason::Idle => "idle",
            EndReason::Lock => "lock",
            EndReason::Suspend => "suspend",
            EndReason::Pause => "pause",
            EndReason::Exit => "exit",
            EndReason::DayBoundary => "day_boundary",
            EndReason::UnknownGap => "unknown_gap",
            EndReason::ProcessExit => "process_exit",
        }
    }
}

/// 经状态机确认后落库的使用片段（同一进程名的一段连续运行时间）。
///
/// 自 1.3.0 起多个进程同时运行时各自生成片段，同一时段允许重叠，
/// 因此同一日所有片段 `duration_s` 之和可能大于实际经过时间。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageSegment {
    /// 进程映像名（同一进程名大小写以首次出现为准）。
    pub process_name: String,
    /// Unix 秒（UTC）。
    pub started_at: i64,
    /// Unix 秒（UTC），半开区间 `[started_at, ended_at)`；`ended_at - started_at == duration_s`。
    pub ended_at: i64,
    pub duration_s: u32,
    /// 本地日历日 `YYYY-MM-DD`；跨日已切分。
    pub day: String,
    pub end_reason: EndReason,
}

/// 单 PID 的进程指标（由全量进程快照 + CPU 差分得到，不入库）。
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessMetricInput {
    pub pid: u32,
    pub name: String,
    /// CPU%（任务管理器口径：100% = 全部逻辑核心满载）。
    pub cpu_pct: f32,
    /// 私有工作集字节数（与任务管理器"内存"列口径一致）。
    pub mem_bytes: u64,
}

/// 同名进程行中展开可见的单 PID 明细。
#[derive(Debug, Clone, PartialEq)]
pub struct PidMetrics {
    pub pid: u32,
    pub is_foreground: bool,
    pub cpu_pct: f32,
    pub mem_bytes: u64,
}

/// 进程列表一行（同名 PID 已归并；对应方案 5.1 `ProcessLiveRow`）。
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessLiveRow {
    pub process_name: String,
    pub display_name: String,
    pub group_kind: ProcessGroupKind,
    pub group_label: Option<String>,
    pub pids: Vec<PidMetrics>,
    pub cpu_pct: f32,
    pub mem_bytes: u64,
    /// 今日该进程名累计有效使用秒数（M1 恒为 0，由后续实时/存储层填充）。
    pub today_duration_s: u32,
    pub is_foreground: bool,
}
