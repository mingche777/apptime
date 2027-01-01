//! 会话状态机与防漂移计时（对应方案 2.2 / 3.4 / 3.5 / 附录 A）。
//!
//! 纯逻辑实现：输入为 `Sample` 序列（可由 Windows 采集器或 `FakeCollector` 提供），输出为
//! 已确认的 `UsageSegment` 列表。核心规则：
//! - 只有前台窗口所属进程产生使用时间；进程名相同（不区分大小写）不切分片段（同名不同 PID 不切分）；
//! - 空闲（`idle_ms >= 阈值`，阈值 0 表示不检测）、锁屏、休眠、手动暂停均不计时；
//! - 媒体豁免按系统级判断：系统当前有媒体在播放（含后台音乐）即使超过空闲阈值仍保持 Active；
//!   进入/退出各需连续 2 次采样确认；取消豁免后从取消时刻重新按阈值倒计时；
//! - 片段时长用单调时钟差值计算，墙钟仅用于起止时间与跨日切分；跨本地午夜自动拆段；
//! - 采样间隔异常（> 5Δ）时只把上一状态计到 `prev + Δ`，空档标 `unknown_gap` 不计给任何进程。

use std::fmt;

use crate::domain::media::MediaGate;
use crate::domain::model::{
    process_key, EndReason, Foreground, MonoTime, Sample, SessionState, UsageSegment,
};

/// 状态机配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimingConfig {
    /// 采样周期 Δ（毫秒），默认 1000；用于异常间隔判定与正常空闲边界。
    pub sample_interval_ms: i64,
    /// 空闲阈值（毫秒），默认 60_000；`0` 表示不检测空闲（永不因空闲停止计时）。
    pub idle_threshold_ms: i64,
    /// 媒体豁免（系统当前有媒体播放时不算空闲）。默认 true。
    pub media_exempt_idle: bool,
    /// 异常间隔倍数（默认 5Δ）。
    pub gap_factor: i64,
}

impl Default for TimingConfig {
    fn default() -> Self {
        Self {
            sample_interval_ms: 1000,
            idle_threshold_ms: 60_000,
            media_exempt_idle: true,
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

/// 会话状态机。调用方每条采样调用一次 `observe`，把返回的片段交给存储层。
#[derive(Debug, Clone)]
pub struct SessionStateMachine {
    cfg: TimingConfig,
    state: SessionState,
    current: Option<OpenSegment>,
    gate: MediaGate,
    /// 进入媒体豁免的确认期间（第 1 次 raw=true）暂不关闭片段，记录待确认时刻。
    pending_media_since: Option<MonoTime>,
    /// 已确认播放 → 连续 2 次 raw=false 取消豁免后的 60s 重新倒计时起点。
    idle_grace_since: Option<MonoTime>,
    last_sample_mono: Option<MonoTime>,
}

impl SessionStateMachine {
    pub fn new(cfg: TimingConfig) -> Result<Self, TimingConfigError> {
        cfg.validate()?;
        Ok(Self {
            cfg,
            state: SessionState::Active,
            current: None,
            gate: MediaGate::new(),
            pending_media_since: None,
            idle_grace_since: None,
            last_sample_mono: None,
        })
    }

    pub fn config(&self) -> &TimingConfig {
        &self.cfg
    }

    /// 热更新计时参数（采样周期/空闲阈值/媒体豁免）。
    ///
    /// 不结束当前片段；媒体豁免开关变化时重置媒体确认去抖，避免沿用旧判定。
    pub fn update_timing(&mut self, cfg: TimingConfig) -> Result<(), TimingConfigError> {
        cfg.validate()?;
        let media_changed = self.cfg.media_exempt_idle != cfg.media_exempt_idle;
        self.cfg = cfg;
        if media_changed {
            self.reset_transient();
        }
        Ok(())
    }

    pub fn state(&self) -> SessionState {
        self.state
    }

    /// 当前正在计时的进程名（无活动片段时为 None）。
    pub fn current_process(&self) -> Option<&str> {
        self.current.as_ref().map(|c| c.name.as_str())
    }

    /// 当前是否处于"已确认的系统媒体播放豁免"状态。
    pub fn media_confirmed(&self) -> bool {
        self.gate.confirmed()
    }

    /// 当前活动片段自开始以来的毫秒数（无活动片段时为 None）。用于实时展示逐秒增长。
    pub fn current_elapsed_ms(&self, now: MonoTime) -> Option<i64> {
        self.current
            .as_ref()
            .map(|c| now.0.saturating_sub(c.start_mono.0).max(0))
    }

    /// 当前活动片段开始时的 UTC 毫秒（无活动片段时为 None）。
    pub fn current_started_wall_utc_ms(&self) -> Option<i64> {
        self.current.as_ref().map(|c| c.start_wall_utc_ms)
    }

    fn reset_transient(&mut self) {
        self.gate.reset();
        self.pending_media_since = None;
        self.idle_grace_since = None;
    }

    /// 手动暂停：立即以 `pause` 结束当前片段，并忽略后续采样直到 `resume`。
    pub fn pause(&mut self, now: MonoTime) -> Vec<UsageSegment> {
        let mut out = Vec::new();
        if self.state == SessionState::Paused {
            return out;
        }
        if let Some(cur) = self.current.take() {
            out.extend(self.finish_current(cur, now, EndReason::Pause));
        }
        self.state = SessionState::Paused;
        self.reset_transient();
        self.last_sample_mono = None;
        out
    }

    /// 从暂停恢复：下一次采样按当前空闲/媒体状态重新判定。
    pub fn resume(&mut self) {
        if self.state == SessionState::Paused {
            self.state = SessionState::Active;
            self.reset_transient();
            self.last_sample_mono = None;
        }
    }

    /// 结束当前片段（退出/关机等），不改变后续采样语义；通常随后不再调用 `observe`。
    pub fn finish(&mut self, now: MonoTime, reason: EndReason) -> Vec<UsageSegment> {
        let mut out = Vec::new();
        if let Some(cur) = self.current.take() {
            out.extend(self.finish_current(cur, now, reason));
        }
        self.reset_transient();
        self.last_sample_mono = None;
        out
    }

    /// 处理一次采样，返回本次采样触发的已关闭片段（可能为空或多条——跨日拆段）。
    pub fn observe(&mut self, sample: &Sample) -> Vec<UsageSegment> {
        let mut out = Vec::new();
        if self.state == SessionState::Paused {
            return out;
        }

        // 1) 异常间隔：只把上一状态计到 prev + Δ，空档不计给任何进程
        self.handle_abnormal_gap(sample, &mut out);
        self.last_sample_mono = Some(sample.at);

        // 2) 锁屏 / 休眠优先于空闲与媒体豁免
        if sample.locked {
            if self.state != SessionState::Locked {
                self.state = SessionState::Locked;
                if let Some(cur) = self.current.take() {
                    out.extend(self.finish_current(cur, sample.at, EndReason::Lock));
                }
                self.reset_transient();
            }
            return out;
        }
        if sample.suspended {
            if self.state != SessionState::Suspended {
                self.state = SessionState::Suspended;
                if let Some(cur) = self.current.take() {
                    out.extend(self.finish_current(cur, sample.at, EndReason::Suspend));
                }
                self.reset_transient();
            }
            return out;
        }

        // 3) 解锁/唤醒后先进入"无片段"的判定态，再按输入/空闲/媒体决定
        if matches!(self.state, SessionState::Locked | SessionState::Suspended) {
            self.state = SessionState::Idle;
            self.reset_transient();
        }

        let threshold = self.cfg.idle_threshold_ms;
        let in_idle_zone = threshold > 0 && sample.idle_ms as i64 >= threshold;

        if !in_idle_zone {
            // 有键鼠输入（或空闲检测关闭）：直接 Active；媒体检测在此时不参与
            self.state = SessionState::Active;
            self.reset_transient();
            self.active_observe(sample, &mut out);
            return out;
        }

        match self.state {
            SessionState::Active => self.observe_active_idle_zone(sample, threshold, &mut out),
            SessionState::Idle => {
                if self.cfg.media_exempt_idle && self.gate.observe(sample.media_playing_raw) {
                    // 空闲期间系统开始播放媒体（含后台音乐）：从确认时刻起回到 Active，不补计空闲段
                    self.state = SessionState::Active;
                    self.pending_media_since = None;
                    self.idle_grace_since = None;
                    self.active_observe(sample, &mut out);
                }
            }
            SessionState::Paused | SessionState::Locked | SessionState::Suspended => {
                unreachable!("已在前面处理")
            }
        }
        out
    }

    fn handle_abnormal_gap(&mut self, sample: &Sample, out: &mut Vec<UsageSegment>) {
        let Some(prev) = self.last_sample_mono else {
            return;
        };
        let interval = self.cfg.sample_interval_ms;
        let gap_limit = interval.saturating_mul(self.cfg.gap_factor);
        if sample.at.diff_ms(prev) > gap_limit {
            if let Some(cur) = self.current.take() {
                let end = MonoTime(prev.0.saturating_add(interval));
                out.extend(self.finish_current(cur, end, EndReason::UnknownGap));
            }
            self.reset_transient();
            // 若处于 Idle，保持 Idle；若 Active，后面的 active_observe 会在新时刻开启新片段
        }
    }

    fn observe_active_idle_zone(
        &mut self,
        sample: &Sample,
        threshold: i64,
        out: &mut Vec<UsageSegment>,
    ) {
        let raw = sample.media_playing_raw;

        if !self.cfg.media_exempt_idle {
            self.state = SessionState::Idle;
            self.pending_media_since = None;
            self.idle_grace_since = None;
            if let Some(cur) = self.current.take() {
                out.extend(self.finish_current(cur, sample.at, EndReason::Idle));
            }
            return;
        }

        let was_confirmed = self.gate.confirmed();
        let confirmed = self.gate.observe(raw);

        if confirmed {
            // 豁免生效（或保持）：片段不切分，继续计时
            self.pending_media_since = None;
            self.idle_grace_since = None;
            self.active_observe(sample, out);
            return;
        }

        if was_confirmed {
            // 刚完成退出确认（连续 2 次 raw=false）：取消豁免，从此刻重新按阈值倒计时
            self.idle_grace_since = Some(sample.at);
            self.pending_media_since = None;
            self.active_observe(sample, out);
            return;
        }

        if raw {
            // 进入确认中（第 1 次 raw=true）：
            // - 若处于取消豁免后的倒计时宽限期，则继续计时（不丢失采样）
            // - 否则暂不关闭片段，记录待确认时刻；下一次采样决定豁免或按该时刻判空闲
            if self.idle_grace_since.is_some() {
                self.active_observe(sample, out);
            } else if self.pending_media_since.is_none() {
                self.pending_media_since = Some(sample.at);
            }
            return;
        }

        // raw = false 且未确认播放
        if let Some(grace_since) = self.idle_grace_since {
            let deadline = grace_since.0.saturating_add(threshold);
            if sample.at.0 >= deadline {
                self.state = SessionState::Idle;
                self.idle_grace_since = None;
                self.pending_media_since = None;
                if let Some(cur) = self.current.take() {
                    out.extend(self.finish_current(cur, MonoTime(deadline), EndReason::Idle));
                }
            } else {
                // 宽限期内继续计时
                self.active_observe(sample, out);
            }
            return;
        }

        self.state = SessionState::Idle;
        if let Some(pending) = self.pending_media_since.take() {
            // 进入确认失败：片段截止到首次 raw=true 的采样时刻（最多多计不足 1 个采样周期）
            if let Some(cur) = self.current.take() {
                out.extend(self.finish_current(cur, pending, EndReason::Idle));
            }
        } else if let Some(cur) = self.current.take() {
            out.extend(self.finish_current(cur, sample.at, EndReason::Idle));
        }
    }

    fn active_observe(&mut self, sample: &Sample, out: &mut Vec<UsageSegment>) {
        match &sample.foreground {
            Foreground::Unknown => {
                // 切换瞬间 NULL 视为噪声：沿用上一状态（当前片段延续到本次采样，不切分）
                // 注：片段结束时刻由关闭时的采样时刻决定，这里无需额外记录。
            }
            Foreground::Excluded { .. } => {
                // 自身/排除进程在前台：不计时，并截断当前片段
                if let Some(cur) = self.current.take() {
                    out.extend(self.finish_current(cur, sample.at, EndReason::Switch));
                }
            }
            Foreground::Process { name, .. } => {
                let key = process_key(name);
                if let Some(cur) = &self.current {
                    if process_key(&cur.name) == key {
                        // 同名进程（含同名不同 PID）不切分片段
                        return;
                    }
                }
                if let Some(cur) = self.current.take() {
                    out.extend(self.finish_current(cur, sample.at, EndReason::Switch));
                }
                self.current = Some(OpenSegment {
                    name: name.trim().to_string(),
                    start_mono: sample.at,
                    start_wall_utc_ms: sample.wall_utc_ms,
                    offset_sec: sample.local_offset_sec,
                });
            }
        }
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
