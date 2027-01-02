//! `LiveState`：采集线程发布、UI 线程消费的内存实时状态（对应方案 5.1）。
//!
//! UI 与采集同进程，因此不需要 IPC；用 `Arc<Mutex<Arc<LiveState>>>` 发布不可变快照，
//! UI 每秒读取最新快照并按 `version` 决定是否重绘。本模块同时提供进程列表的过滤/排序/分组
//! 与显示格式化等纯逻辑，便于单元测试。

use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use crate::config::Config;
use crate::domain::model::{process_key, ProcessGroupKind, ProcessLiveRow, SessionState};
use crate::domain::session_state::civil_from_days;
use crate::export::ExportResult;

/// 界面提示文案：新计时口径（运行即计入，可与其他程序重叠）。
pub const TIMING_NOTE: &str = "运行即计入，可与其他程序重叠";

/// 当前前台且参与计时的进程信息（仅用于界面展示，不影响时长归属）。
///
/// 自 1.4.0 起界面按手机「屏幕使用时间」语义展示当前应用的**今日累计**与**今日首次开始使用时刻**：
/// 切换前台只切换展示对象，不重置、不停止累计；后台运行期间今日累计继续增长。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentProcessInfo {
    pub name: String,
    pub pid: u32,
    pub display_name: String,
    pub group_kind: ProcessGroupKind,
    pub group_label: Option<String>,
    /// 今日该进程累计使用秒数（已关闭片段账本 + 当前打开片段实时值；随每秒刷新增长）。
    pub today_duration_s: u32,
    /// 今日第一次开始使用该进程的 UTC 毫秒（界面按本地时区显示为 HH:MM，跨日带日期）。
    pub today_first_used_utc_ms: i64,
}

/// 实时状态快照（对应方案 5.1）。
#[derive(Debug, Clone, PartialEq)]
pub struct LiveState {
    /// 单调递增版本号；每次采集 tick / 命令处理后 +1。
    pub version: u64,
    pub state: SessionState,
    /// 系统当前有媒体在播放（已确认；仅用于界面状态展示，不影响计时归属）。
    pub media_playing: bool,
    /// 当前前台且参与计时的进程（系统进程/排除项不显示）。
    pub current: Option<CurrentProcessInfo>,
    /// 今日本地日历日 `YYYY-MM-DD`。
    pub today_day: String,
    /// 本地时区相对 UTC 的偏移秒数（用于把今日首次开始使用时刻格式化为本地时间）。
    pub local_offset_sec: i32,
    /// 今日各进程运行时长合计（含所有打开片段的实时值；同一时段可重叠，可能大于实际经过时间）。
    /// 自 1.4.0 起界面不再展示该合计，仅保留供内部日志与兼容使用。
    pub today_total_s: u32,
    /// 当前运行进程列表（同名 PID 归并；系统进程与排除项已过滤；时长列含并行打开片段的实时值）。
    pub processes: Vec<ProcessLiveRow>,
    /// 最近一次进程指标刷新时的 UTC 毫秒。
    pub metrics_updated_wall_ms: i64,
    /// 最近一次前台切换的 UTC 毫秒。
    pub last_switch_wall_ms: i64,
    /// 最近一次全量进程快照耗时（毫秒，含解析/差分）。
    pub process_snapshot_ms: f64,
    /// 最近一次进程快照中的进程数（含系统进程）。
    pub process_count: usize,
    /// 本轮启动时检测到上次异常退出的提示（一次性）。
    pub recovery_notice: Option<String>,
}

impl Default for LiveState {
    fn default() -> Self {
        Self {
            version: 0,
            state: SessionState::Active,
            media_playing: false,
            current: None,
            today_day: String::new(),
            local_offset_sec: 0,
            today_total_s: 0,
            processes: Vec::new(),
            metrics_updated_wall_ms: 0,
            last_switch_wall_ms: 0,
            process_snapshot_ms: 0.0,
            process_count: 0,
            recovery_notice: None,
        }
    }
}

/// 线程安全的实时状态句柄（读写均为同一进程内线程）。
#[derive(Debug, Clone)]
pub struct LiveHandle {
    inner: Arc<Mutex<Arc<LiveState>>>,
}

impl Default for LiveHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveHandle {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Arc::new(LiveState::default()))),
        }
    }

    /// 取当前快照（只增加引用计数，不复制进程列表）。
    pub fn snapshot(&self) -> Arc<LiveState> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 发布新状态：自动把 `version` 设为上一版本 +1。
    pub fn publish(&self, mut state: LiveState) -> Arc<LiveState> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state.version = guard.version.saturating_add(1);
        let arc = Arc::new(state);
        *guard = arc.clone();
        arc
    }
}

/// UI → 采集线程命令。
#[derive(Debug)]
pub enum Command {
    /// 暂停记录（立即结束当前片段并落库）。
    Pause,
    /// 继续记录。
    Resume,
    /// 正常退出：结束当前片段、flush 剩余缓冲、清除 run_marker。
    Shutdown,
    /// 刷盘后导出 CSV（设置页/托盘使用）。
    ExportCsv {
        dir: PathBuf,
        reply: Sender<Result<ExportResult, String>>,
    },
    /// 清空全部数据并重建数据库（先 flush/清空缓冲，再重建）。
    ClearAll { reply: Sender<Result<(), String>> },
    /// 配置热更新：采集线程按新配置更新排除列表/计时参数/媒体状态检测/flush 间隔。
    ReloadConfig(Config),
}

/// 把秒数格式化为 `1h 02m 03s` / `12m 03s` / `45s`。
pub fn format_duration(sec: u32) -> String {
    let h = sec / 3600;
    let m = (sec % 3600) / 60;
    let s = sec % 60;
    if h > 0 {
        format!("{h}h {m:02}m {s:02}s")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

/// 紧凑格式（小组件 TopN / 托盘提示用）：`1h 02m` / `12m` / `45s`。
pub fn format_duration_compact(sec: u32) -> String {
    let h = sec / 3600;
    let m = (sec % 3600) / 60;
    let s = sec % 60;
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

/// 字节 → MB（1 位小数）。
pub fn format_memory_mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

/// CPU% 文本（任务管理器口径：100% = 全部核心满载）。
pub fn format_cpu_pct(pct: f32) -> String {
    if !pct.is_finite() || pct < 0.0 {
        "0.0%".to_string()
    } else if pct >= 10.0 {
        format!("{pct:.0}%")
    } else {
        format!("{pct:.1}%")
    }
}

/// UI 状态文案（对应方案 5.4 / 桌面小组件显示状态）。
///
/// 自 1.3.0 起空闲仍照常计时，媒体播放仅用于状态展示，不再影响时长归属。
pub fn state_label(state: SessionState, media_playing: bool) -> &'static str {
    match state {
        SessionState::Active => {
            if media_playing {
                "媒体播放中（仍在计时）"
            } else {
                "计时中"
            }
        }
        SessionState::Idle => {
            if media_playing {
                "空闲中 · 媒体播放中（仍在计时）"
            } else {
                "空闲中（仍在计时）"
            }
        }
        SessionState::Locked => "已锁屏（暂停计时）",
        SessionState::Suspended => "已休眠（暂停计时）",
        SessionState::Paused => "已暂停",
    }
}

/// 把「今日首次开始使用时刻」格式化为本地时间文本。
///
/// - 与 `today_day`（当前本地日历日 `YYYY-MM-DD`）同一天：`HH:MM`；
/// - 跨日（开始日期不是今天）：附带日期 `YYYY-MM-DD HH:MM`。
pub fn format_start_time(first_used_utc_ms: i64, today_day: &str, local_offset_sec: i32) -> String {
    let local_ms = first_used_utc_ms.saturating_add(local_offset_sec as i64 * 1000);
    let local_day_ms = local_ms.rem_euclid(86_400_000);
    let hh = local_day_ms / 3_600_000;
    let mm = (local_day_ms % 3_600_000) / 60_000;
    let (y, m, d) = civil_from_days(local_ms.div_euclid(86_400_000));
    let start_day = format!("{y:04}-{m:02}-{d:02}");
    if start_day == today_day {
        format!("{hh:02}:{mm:02}")
    } else {
        format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
    }
}

/// 托盘提示文本（≤ 127 字符，Windows 托盘 tooltip 上限 128）。
///
/// 自 1.4.0 起展示当前前台应用的今日累计与开始时间，不再展示今日合计。
pub fn tray_tooltip(live: &LiveState) -> String {
    let mut s = if let Some(cur) = &live.current {
        let display = if cur.display_name.trim().is_empty() {
            cur.name.as_str()
        } else {
            cur.display_name.as_str()
        };
        let start = format_start_time(
            cur.today_first_used_utc_ms,
            &live.today_day,
            live.local_offset_sec,
        );
        format!(
            "应用使用时间 · {} 今日 {} · 开始 {}",
            display,
            format_duration(cur.today_duration_s),
            start
        )
    } else {
        format!(
            "应用使用时间 · {}",
            state_label(live.state, live.media_playing)
        )
    };
    if s.chars().count() > 120 {
        let truncated: String = s.chars().take(117).collect();
        s = format!("{truncated}...");
    }
    s
}

/// 主列表排序键。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessSortKey {
    Duration,
    Cpu,
    Memory,
    Name,
}

impl ProcessSortKey {
    pub fn from_config_str(s: &str) -> Self {
        match s {
            "cpu" => Self::Cpu,
            "memory" => Self::Memory,
            "name" => Self::Name,
            _ => Self::Duration,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Duration => "duration",
            Self::Cpu => "cpu",
            Self::Memory => "memory",
            Self::Name => "name",
        }
    }

    /// 该排序键的默认方向（时长/CPU/内存默认降序；名称默认升序）。
    pub fn default_desc(self) -> bool {
        !matches!(self, Self::Name)
    }
}

/// 分组显示标题与顺序（任务管理器三类分组）。
pub fn group_kind_order(kind: ProcessGroupKind) -> u8 {
    match kind {
        ProcessGroupKind::App => 0,
        ProcessGroupKind::Background => 1,
        ProcessGroupKind::Windows => 2,
    }
}

pub fn group_title(kind: ProcessGroupKind) -> &'static str {
    match kind {
        ProcessGroupKind::App => "应用",
        ProcessGroupKind::Background => "后台进程",
        ProcessGroupKind::Windows => "Windows 进程",
    }
}

/// 进程行是否命中搜索（进程名/显示名/分组标签，不区分大小写）。
pub fn row_matches_query(row: &ProcessLiveRow, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    row.process_name.to_lowercase().contains(query_lower)
        || row.display_name.to_lowercase().contains(query_lower)
        || row
            .group_label
            .as_deref()
            .map(|g| g.to_lowercase().contains(query_lower))
            .unwrap_or(false)
}

/// 过滤出应当显示的进程行索引（按配置隐藏后台分组 + 搜索过滤）。
///
/// "Windows 进程"分组自 1.3.0 起固定排除（不计时也不显示）。
pub fn visible_row_indices(
    rows: &[ProcessLiveRow],
    query: &str,
    show_background: bool,
) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    rows.iter()
        .enumerate()
        .filter(|(_, r)| match r.group_kind {
            ProcessGroupKind::App => true,
            ProcessGroupKind::Background => show_background,
            ProcessGroupKind::Windows => false,
        })
        .filter(|(_, r)| row_matches_query(r, &q))
        .map(|(i, _)| i)
        .collect()
}

/// 对索引列表按排序键排序（同值按进程名不区分大小写升序稳定排序）。
pub fn sort_row_indices(
    rows: &[ProcessLiveRow],
    indices: &mut [usize],
    key: ProcessSortKey,
    desc: bool,
) {
    indices.sort_by(|&a, &b| {
        let ra = &rows[a];
        let rb = &rows[b];
        let ord = match key {
            ProcessSortKey::Duration => ra.today_duration_s.cmp(&rb.today_duration_s),
            ProcessSortKey::Cpu => ra.cpu_pct.total_cmp(&rb.cpu_pct),
            ProcessSortKey::Memory => ra.mem_bytes.cmp(&rb.mem_bytes),
            ProcessSortKey::Name => std::cmp::Ordering::Equal,
        };
        let ord = if desc { ord.reverse() } else { ord };
        ord.then_with(|| process_key(&ra.process_name).cmp(&process_key(&rb.process_name)))
    });
}

/// 生成某进程行的次要显示文本：显示名与进程名不同则附进程名；否则附分组标签/分组名。
pub fn row_secondary_text(row: &ProcessLiveRow) -> String {
    let pname = row.process_name.trim();
    let dname = row.display_name.trim();
    if !dname.eq_ignore_ascii_case(pname) && !dname.is_empty() {
        pname.to_string()
    } else if let Some(label) = row.group_label.as_deref() {
        if !label.trim().is_empty() && !label.eq_ignore_ascii_case(dname) {
            label.to_string()
        } else {
            String::new()
        }
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::model::{PidMetrics, ProcessGroupKind};

    fn row(
        name: &str,
        display: &str,
        kind: ProcessGroupKind,
        dur: u32,
        cpu: f32,
        mem: u64,
    ) -> ProcessLiveRow {
        ProcessLiveRow {
            process_name: name.to_string(),
            display_name: display.to_string(),
            group_kind: kind,
            group_label: None,
            pids: vec![PidMetrics {
                pid: 1,
                is_foreground: false,
                cpu_pct: cpu,
                mem_bytes: mem,
            }],
            cpu_pct: cpu,
            mem_bytes: mem,
            today_duration_s: dur,
            is_foreground: false,
        }
    }

    #[test]
    fn duration_formatting() {
        assert_eq!(format_duration(0), "0s");
        assert_eq!(format_duration(59), "59s");
        assert_eq!(format_duration(60), "1m 00s");
        assert_eq!(format_duration(3661), "1h 01m 01s");
        assert_eq!(format_duration_compact(59), "59s");
        assert_eq!(format_duration_compact(60), "1m 00s");
        assert_eq!(format_duration_compact(3661), "1h 01m");
        assert_eq!(format_memory_mb(1024 * 1024), "1.0 MB");
        assert_eq!(format_cpu_pct(0.0), "0.0%");
        assert_eq!(format_cpu_pct(1.234), "1.2%");
        assert_eq!(format_cpu_pct(12.6), "13%");
        assert_eq!(format_cpu_pct(f32::NAN), "0.0%");
    }

    #[test]
    fn state_labels() {
        assert_eq!(state_label(SessionState::Active, false), "计时中");
        assert_eq!(
            state_label(SessionState::Active, true),
            "媒体播放中（仍在计时）"
        );
        assert_eq!(state_label(SessionState::Idle, false), "空闲中（仍在计时）");
        assert_eq!(
            state_label(SessionState::Idle, true),
            "空闲中 · 媒体播放中（仍在计时）"
        );
        assert_eq!(state_label(SessionState::Paused, true), "已暂停");
        assert_eq!(
            state_label(SessionState::Locked, false),
            "已锁屏（暂停计时）"
        );
    }

    #[test]
    fn filter_and_sort_rows() {
        let rows = vec![
            row(
                "chrome.exe",
                "Google Chrome",
                ProcessGroupKind::App,
                120,
                5.0,
                300,
            ),
            row(
                "Code.exe",
                "Visual Studio Code",
                ProcessGroupKind::App,
                300,
                1.0,
                200,
            ),
            row(
                "svchost.exe",
                "svchost.exe",
                ProcessGroupKind::Windows,
                0,
                0.5,
                50,
            ),
            row(
                "steam.exe",
                "Steam",
                ProcessGroupKind::Background,
                42,
                2.0,
                400,
            ),
        ];
        // 显示后台；Windows 进程固定隐藏（svchost 不出现）
        let idx = visible_row_indices(&rows, "", true);
        assert_eq!(idx, vec![0, 1, 3]);
        // 隐藏后台
        let idx = visible_row_indices(&rows, "", false);
        assert_eq!(idx, vec![0, 1]);
        // 搜索（显示名/进程名/分组标签）
        let idx = visible_row_indices(&rows, "chrome", true);
        assert_eq!(idx, vec![0]);
        let idx = visible_row_indices(&rows, "code", true);
        assert_eq!(idx, vec![1]);
        let idx = visible_row_indices(&rows, "  ", true);
        assert_eq!(idx.len(), 3);
        // 搜索系统进程也不会出现在列表中
        let idx = visible_row_indices(&rows, "svchost", true);
        assert!(idx.is_empty());

        let mut idx = visible_row_indices(&rows, "", true);
        sort_row_indices(&rows, &mut idx, ProcessSortKey::Duration, true);
        // 时长降序：Code(300), chrome(120), steam(42)
        let names: Vec<&str> = idx.iter().map(|&i| rows[i].process_name.as_str()).collect();
        assert_eq!(names, vec!["Code.exe", "chrome.exe", "steam.exe"]);

        sort_row_indices(&rows, &mut idx, ProcessSortKey::Cpu, true);
        let names: Vec<&str> = idx.iter().map(|&i| rows[i].process_name.as_str()).collect();
        assert_eq!(names, vec!["chrome.exe", "steam.exe", "Code.exe"]);

        sort_row_indices(&rows, &mut idx, ProcessSortKey::Memory, false);
        let names: Vec<&str> = idx.iter().map(|&i| rows[i].process_name.as_str()).collect();
        assert_eq!(names, vec!["Code.exe", "chrome.exe", "steam.exe"]);

        sort_row_indices(&rows, &mut idx, ProcessSortKey::Name, false);
        let names: Vec<&str> = idx.iter().map(|&i| rows[i].process_name.as_str()).collect();
        assert_eq!(names, vec!["chrome.exe", "Code.exe", "steam.exe"]);
    }

    #[test]
    fn live_handle_publishes_incrementing_version() {
        let h = LiveHandle::new();
        let s0 = h.snapshot();
        assert_eq!(s0.version, 0);
        let s1 = h.publish(LiveState {
            today_total_s: 5,
            ..Default::default()
        });
        assert_eq!(s1.version, 1);
        let s2 = h.publish(LiveState {
            today_total_s: 9,
            ..Default::default()
        });
        assert_eq!(s2.version, 2);
        assert_eq!(h.snapshot().today_total_s, 9);
    }

    #[test]
    fn start_time_formatting() {
        const OFFSET: i32 = 8 * 3600;
        // 2026-12-31 00:00:00 +08:00（UTC 2026-12-30 16:00）
        const T0_LOCAL_MS: i64 = 1_798_646_400_000;
        // 同一天：HH:MM
        let start = T0_LOCAL_MS + (9 * 3600 + 5 * 60) * 1000;
        assert_eq!(format_start_time(start, "2026-12-31", OFFSET), "09:05");
        // 跨日（开始日期早于今天）：带日期
        let prev_day = T0_LOCAL_MS - 2 * 3600 * 1000; // 2026-12-30 22:00 +08:00
        assert_eq!(
            format_start_time(prev_day, "2026-12-31", OFFSET),
            "2026-12-30 22:00"
        );
        // 跨年同样带完整日期
        let cross_year = T0_LOCAL_MS - 60 * 1000; // 2026-12-30 23:59 +08:00
        assert_eq!(
            format_start_time(cross_year, "2027-01-01", OFFSET),
            "2026-12-30 23:59"
        );
        // 零点边界
        assert_eq!(
            format_start_time(T0_LOCAL_MS, "2026-12-31", OFFSET),
            "00:00"
        );
    }

    #[test]
    fn tooltip_and_secondary_text() {
        const OFFSET: i32 = 8 * 3600;
        const T0_LOCAL_MS: i64 = 1_798_646_400_000;
        let mut live = LiveState::default();
        live.today_day = "2026-12-31".into();
        live.local_offset_sec = OFFSET;
        live.today_total_s = 3725;
        live.current = Some(CurrentProcessInfo {
            name: "chrome.exe".into(),
            pid: 10,
            display_name: "Google Chrome".into(),
            group_kind: ProcessGroupKind::App,
            group_label: Some("Google Chrome".into()),
            today_duration_s: 3725,
            today_first_used_utc_ms: T0_LOCAL_MS + (9 * 3600 + 5 * 60) * 1000,
        });
        let tip = tray_tooltip(&live);
        assert!(tip.contains("1h 02m 05s"));
        assert!(tip.contains("Google Chrome"));
        assert!(tip.contains("09:05"));
        assert!(!tip.contains("今日合计"));

        let mut r = row(
            "chrome.exe",
            "Google Chrome",
            ProcessGroupKind::App,
            0,
            0.0,
            0,
        );
        assert_eq!(row_secondary_text(&r), "chrome.exe");
        r.group_label = Some("Google Chrome".into());
        r.display_name = "chrome.exe".into();
        assert_eq!(row_secondary_text(&r), "Google Chrome");
    }
}
