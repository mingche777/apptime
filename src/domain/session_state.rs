//! 多进程并行计时状态机与防漂移计时（自 v1.3.0 起的新口径）。
//!
//! 纯逻辑实现：输入为 `Sample` 序列（可由 Windows 采集器或测试提供），输出为
//! 已确认的 `UsageSegment` 列表。核心规则：
//! - **运行即计入**：采样中正在运行的每个进程（按进程映像名归并）各自累计时长，不再要求处于前台；
//!   多个进程同时运行会同时存在多个打开片段，同一时段相互重叠，合计可超过实际经过时间；
//! - **空闲仍计入**：无键鼠输入只影响界面状态显示（`Idle`），不截断/扣除时长；
//! - **不计时**：锁屏、休眠、手动暂停；异常采样间隔（> 5Δ）只把上一状态计到 `prev + Δ`，
//!   空档标 `unknown_gap` 不计给任何进程；
//! - 进程退出（或不再在运行列表中，如被排除）时仅结束该进程片段（`process_exit`），其他进程继续；
//! - 媒体播放仅用于界面状态展示（去抖确认），不影响时长归属；
//! - 片段时长用单调时钟差值计算，墙钟仅用于起止时间与跨日切分；跨本地午夜自动拆段。

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use crate::domain::media::MediaGate;
use crate::domain::model::{process_key, EndReason, MonoTime, Sample, SessionState, UsageSegment};

/// 状态机配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimingConfig {
    /// 采样周期 Δ（毫秒），默认 1000；用于异常间隔判定。
    pub sample_interval_ms: i64,
    /// 空闲状态判定阈值（毫秒），默认 60_000；`0` 表示不判定空闲。
    /// 自 1.3.0 起仅用于界面状态显示（Idle），不影响计时。
    pub idle_threshold_ms: i64,
    /// 是否在空闲时探测系统媒体播放用于界面状态展示（不影响计时归属）。默认 true。
    pub media_status_detection: bool,
    /// 异常间隔倍数（默认 5Δ）。
    pub gap_factor: i64,
}

impl Default for TimingConfig {
    fn default() -> Self {
        Self {
            sample_interval_ms: 1000,
            idle_threshold_ms: 60_000,
            media_status_detection: true,
            gap_factor: 5,
        }
    }
}

/// 状态机错误（如非法配置）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimingConfigError(pub String);

impl fmt::Display for TimingConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid timing config: {}", self.0)
    }
}

impl std::error::Error for TimingConfigError {}

impl TimingConfig {
    pub fn validate(&self) -> Result<(), TimingConfigError> {
        if self.sample_interval_ms <= 0 {
            return Err(TimingConfigError("sample_interval_ms 必须 > 0".into()));
        }
        if self.idle_threshold_ms < 0 {
            return Err(TimingConfigError("idle_threshold_ms 不能为负".into()));
        }
        if self.gap_factor < 2 {
            return Err(TimingConfigError("gap_factor 必须 >= 2".into()));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct OpenSegment {
    name: String,
    start_mono: MonoTime,
    start_wall_utc_ms: i64,
    offset_sec: i32,
}

/// 多进程并行计时状态机。调用方每条采样调用一次 `observe`，把返回的片段交给存储层。
#[derive(Debug, Clone)]
pub struct SessionStateMachine {
    cfg: TimingConfig,
    state: SessionState,
    /// 当前正在累计时长的进程片段，键为 `process_key(name)`；多个进程可同时存在。
    open: BTreeMap<String, OpenSegment>,
    /// 媒体播放状态去抖器（仅用于界面状态展示）。
    gate: MediaGate,
    last_sample_mono: Option<MonoTime>,
}

impl SessionStateMachine {
    pub fn new(cfg: TimingConfig) -> Result<Self, TimingConfigError> {
        cfg.validate()?;
        Ok(Self {
            cfg,
            state: SessionState::Active,
            open: BTreeMap::new(),
            gate: MediaGate::new(),
            last_sample_mono: None,
        })
    }

    pub fn config(&self) -> &TimingConfig {
        &self.cfg
    }

    /// 热更新计时参数（采样周期/空闲显示阈值/媒体状态检测）。
    ///
    /// 不结束当前片段；媒体状态检测开关变化时重置媒体确认去抖，避免沿用旧判定。
    pub fn update_timing(&mut self, cfg: TimingConfig) -> Result<(), TimingConfigError> {
        cfg.validate()?;
        let media_changed = self.cfg.media_status_detection != cfg.media_status_detection;
        self.cfg = cfg;
        if media_changed {
            self.gate.reset();
        }
        Ok(())
    }

    pub fn state(&self) -> SessionState {
        self.state
    }

    /// 当前是否处于"已确认的系统媒体播放"状态（仅用于界面状态展示，不影响计时）。
    pub fn media_confirmed(&self) -> bool {
        self.cfg.media_status_detection && self.gate.confirmed()
    }

    /// 当前正在计时的进程名列表（已归一化，按字典序稳定排列）。
    pub fn open_process_names(&self) -> Vec<&str> {
        self.open.values().map(|o| o.name.as_str()).collect()
    }

    /// 当前正在计时的进程个数。
    pub fn open_count(&self) -> usize {
        self.open.len()
    }

    /// 各打开片段截至 `now` 的实时秒数（键为 `process_key(name)`，向下取整）。
    /// 用于把打开片段叠加到今日账本与进程列表时长列（多个进程可同时增长）。
    pub fn open_elapsed_s_map(&self, now: MonoTime) -> HashMap<String, u32> {
        self.open
            .iter()
            .map(|(key, seg)| {
                let ms = now.0.saturating_sub(seg.start_mono.0).max(0);
                (key.clone(), (ms / 1000) as u32)
            })
            .collect()
    }

    /// 某打开片段开始时的 UTC 毫秒（无该进程打开片段时为 None）。
    pub fn started_wall_utc_ms_for(&self, name: &str) -> Option<i64> {
        self.open
            .get(&process_key(name))
            .map(|seg| seg.start_wall_utc_ms)
    }

    fn reset_transient(&mut self) {
        self.gate.reset();
    }

    fn close_all(&mut self, end: MonoTime, reason: EndReason) -> Vec<UsageSegment> {
        let mut out = Vec::new();
        let open = std::mem::take(&mut self.open);
        for (_, seg) in open {
            out.extend(self.finish_current(seg, end, reason));
        }
        out
    }

    /// 手动暂停：立即以 `pause` 结束所有打开片段，并忽略后续采样直到 `resume`。
    pub fn pause(&mut self, now: MonoTime) -> Vec<UsageSegment> {
        if self.state == SessionState::Paused {
            return Vec::new();
        }
        let out = self.close_all(now, EndReason::Pause);
        self.state = SessionState::Paused;
        self.reset_transient();
        self.last_sample_mono = None;
        out
    }

    /// 从暂停恢复：下一次采样按当前运行进程重新开启片段。
    pub fn resume(&mut self) {
        if self.state == SessionState::Paused {
            self.state = SessionState::Active;
            self.reset_transient();
            self.last_sample_mono = None;
        }
    }

    /// 结束所有打开片段（退出/关机/跨日等），不改变后续采样语义。
    pub fn finish(&mut self, now: MonoTime, reason: EndReason) -> Vec<UsageSegment> {
        let out = self.close_all(now, reason);
        self.reset_transient();
        self.last_sample_mono = None;
        out
    }

    /// 检测异常采样间隔（休眠/卡顿）：仅把上一状态计到 `prev + Δ`，空档不计给任何进程。
    ///
    /// 供 `TrackerCore` 在跨日切分前先处理（避免跨午夜长空档被计入）；
    /// `observe` 内部也会调用，因此重复调用是安全的（空档关闭后 `open` 已清空）。
    pub fn close_abnormal_gap(&mut self, sample: &Sample) -> Vec<UsageSegment> {
        let Some(prev) = self.last_sample_mono else {
            return Vec::new();
        };
        let gap_limit = self
            .cfg
            .sample_interval_ms
            .saturating_mul(self.cfg.gap_factor);
        if sample.at.diff_ms(prev) <= gap_limit {
            return Vec::new();
        }
        let end = MonoTime(prev.0.saturating_add(self.cfg.sample_interval_ms));
        let out = self.close_all(end, EndReason::UnknownGap);
        self.reset_transient();
        out
    }

    /// 处理一次采样（使用 `sample.running_processes` 作为运行进程集合）。
    pub fn observe(&mut self, sample: &Sample) -> Vec<UsageSegment> {
        self.observe_running(sample, &sample.running_processes)
    }

    /// 处理一次采样，并以调用方过滤后的运行进程名列表（已排除系统/排除项）进行协调。
    pub fn observe_running(
        &mut self,
        sample: &Sample,
        running_processes: &[String],
    ) -> Vec<UsageSegment> {
        if self.state == SessionState::Paused {
            return Vec::new();
        }

        // 1) 异常间隔：只把上一状态计到 prev + Δ，空档不计给任何进程
        let mut out = self.close_abnormal_gap(sample);
        self.last_sample_mono = Some(sample.at);

        // 2) 锁屏 / 休眠：结束所有打开片段并停止累计
        if sample.locked {
            if self.state != SessionState::Locked {
                out.extend(self.close_all(sample.at, EndReason::Lock));
                self.state = SessionState::Locked;
                self.reset_transient();
            }
            return out;
        }
        if sample.suspended {
            if self.state != SessionState::Suspended {
                out.extend(self.close_all(sample.at, EndReason::Suspend));
                self.state = SessionState::Suspended;
                self.reset_transient();
            }
            return out;
        }
        if matches!(self.state, SessionState::Locked | SessionState::Suspended) {
            self.reset_transient();
        }

        // 3) 空闲仅影响界面状态显示，不截断也不扣除时长
        let threshold = self.cfg.idle_threshold_ms;
        let in_idle = threshold > 0 && sample.idle_ms as i64 >= threshold;
        self.state = if in_idle {
            SessionState::Idle
        } else {
            SessionState::Active
        };

        // 4) 媒体播放仅用于界面状态展示（去抖确认），不影响时长归属
        if self.cfg.media_status_detection {
            self.gate.observe(sample.media_playing_raw);
        } else {
            self.gate.reset();
        }

        // 5) 按本次运行进程集合协调打开片段：退出者关闭，新出现者开启，持续运行的不切分
        let mut desired: BTreeMap<String, String> = BTreeMap::new();
        for raw in running_processes {
            let name = raw.trim();
            if name.is_empty() {
                continue;
            }
            let key = process_key(name);
            if key.is_empty() {
                continue;
            }
            desired.entry(key).or_insert_with(|| name.to_string());
        }

        let vanished: Vec<String> = self
            .open
            .keys()
            .filter(|key| !desired.contains_key(*key))
            .cloned()
            .collect();
        for key in vanished {
            if let Some(seg) = self.open.remove(&key) {
                out.extend(self.finish_current(seg, sample.at, EndReason::ProcessExit));
            }
        }

        for (key, name) in desired {
            self.open.entry(key).or_insert_with(|| OpenSegment {
                name,
                start_mono: sample.at,
                start_wall_utc_ms: sample.wall_utc_ms,
                offset_sec: sample.local_offset_sec,
            });
        }

        out
    }

    /// 结束一个片段：用单调时钟差计算时长，按本地午夜切分，时长四舍五入到秒并丢弃 0 秒段。
    fn finish_current(
        &self,
        cur: OpenSegment,
        end: MonoTime,
        reason: EndReason,
    ) -> Vec<UsageSegment> {
        let dur_ms = end.0.saturating_sub(cur.start_mono.0);
        if dur_ms <= 0 {
            return Vec::new();
        }
        let wall_start_ms = cur.start_wall_utc_ms;
        let wall_end_ms = wall_start_ms.saturating_add(dur_ms);
        let offset_ms = cur.offset_sec as i64 * 1000;
        let mut out = Vec::new();
        let mut part_start = wall_start_ms;
        while part_start < wall_end_ms {
            let local_start = part_start + offset_ms;
            let day_index = local_start.div_euclid(86_400_000);
            let next_local_midnight = (day_index + 1) * 86_400_000;
            let boundary_utc = next_local_midnight - offset_ms;
            let part_end = wall_end_ms.min(boundary_utc);
            let part_ms = part_end - part_start;
            let duration_s = ((part_ms + 500) / 1000) as u32;
            if duration_s > 0 {
                let started_at = part_start.div_euclid(1000);
                out.push(UsageSegment {
                    process_name: cur.name.clone(),
                    started_at,
                    ended_at: started_at + duration_s as i64,
                    duration_s,
                    day: format_local_day_from_local_ms(local_start),
                    end_reason: if part_end < wall_end_ms {
                        EndReason::DayBoundary
                    } else {
                        reason
                    },
                });
            }
            part_start = part_end;
        }
        out
    }
}

/// 本地日历日字符串 `YYYY-MM-DD`（由 UTC 秒 + 本地偏移秒得到）。
pub fn local_day_string(utc_sec: i64, offset_sec: i32) -> String {
    let local_ms = utc_sec.saturating_mul(1000) + offset_sec as i64 * 1000;
    format_local_day_from_local_ms(local_ms)
}

/// 由本地毫秒时间戳（自 Unix 纪元）生成 `YYYY-MM-DD`。
pub fn format_local_day_from_local_ms(local_ms: i64) -> String {
    let days = local_ms.div_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    format!("{:04}-{:02}-{:02}", y, m, d)
}

/// Howard Hinnant 的 civil_from_days：自 1970-01-01 起的天数 → (年, 月, 日)。
pub fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}
