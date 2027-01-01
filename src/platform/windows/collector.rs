//! Windows 采集器实现：每 Δ 产出一帧 `Sample`。
//!
//! - 前台窗口 → PID → 映像名（UWP 映射到真实进程）；本工具自身 PID 与排除列表标记为 `Excluded`；
//! - 前台切换去抖动（连续 2 个有效采样一致才切换；NULL 视为噪声）；
//! - 空闲：`GetLastInputInfo`；锁屏：输入桌面是否为 Winlogon/Disconnect；
//! - 媒体检测按需：仅在空闲阈值 75% 以上或 Idle 期间触发，且上一结果为"无播放"时每 5 秒才查询一次；
//! - 休眠/待机事件在后续里程碑接入事件钩子；M1 由状态机的异常间隔处理覆盖睡眠唤醒。

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::domain::model::{Foreground, MonoTime, Sample};
use crate::domain::process_resolver::{ForegroundDebouncer, ProcessResolver};
use crate::platform::windows::media::MediaDetector;
use crate::platform::windows::process;
use crate::platform::Collector;

/// 空闲期间（上一媒体查询结果为"无播放"时）的媒体低频巡检间隔。
const IDLE_MEDIA_PROBE_INTERVAL: Duration = Duration::from_secs(5);

/// Windows 采集器。
pub struct WindowsCollector {
    resolver: ProcessResolver,
    media_whitelist: Vec<String>,
    idle_threshold_ms: i64,
    media_exempt_idle: bool,
    debouncer: ForegroundDebouncer,
    media: Option<MediaDetector>,
    started: Instant,
    last_media_raw: bool,
    last_media_query: Option<Instant>,
}

impl WindowsCollector {
    /// 创建采集器。`idle_threshold_ms == 0` 表示不检测空闲，此时不初始化媒体检测。
    pub fn new(
        resolver: ProcessResolver,
        media_whitelist: Vec<String>,
        idle_threshold_ms: i64,
        media_exempt_idle: bool,
    ) -> Self {
        let media_enabled = media_exempt_idle && idle_threshold_ms > 0;
        let media = if media_enabled {
            Some(MediaDetector::new(
                resolver.excluded_names(),
                media_whitelist.clone(),
            ))
        } else {
            None
        };
        Self {
            resolver,
            media_whitelist,
            idle_threshold_ms,
            media_exempt_idle,
            debouncer: ForegroundDebouncer::new(),
            media,
            started: Instant::now(),
            last_media_raw: false,
            last_media_query: None,
        }
    }

    pub fn resolver(&self) -> &ProcessResolver {
        &self.resolver
    }

    /// 热更新采集配置：排除进程、空闲阈值、媒体豁免。
    ///
    /// 排除列表变化立即影响下一次采样的前台归属与媒体会话过滤；
    /// 媒体豁免关闭时释放检测器，开启时按需重建。
    pub fn apply_config(
        &mut self,
        exclude_processes: &[String],
        idle_threshold_ms: i64,
        media_exempt_idle: bool,
    ) {
        self.resolver
            .set_excluded(exclude_processes.iter().cloned());
        self.idle_threshold_ms = idle_threshold_ms;
        self.media_exempt_idle = media_exempt_idle;
        let media_enabled = media_exempt_idle && idle_threshold_ms > 0;
        if !media_enabled {
            self.media = None;
        } else {
            let names = self.resolver.excluded_names();
            match self.media.as_mut() {
                Some(m) => m.set_excluded(names),
                None => {
                    self.media = Some(MediaDetector::new(names, self.media_whitelist.clone()));
                }
            }
        }
        self.last_media_raw = false;
        self.last_media_query = None;
    }

    /// 当前生效的空闲阈值（毫秒），便于热更新后核对。
    pub fn idle_threshold_ms(&self) -> i64 {
        self.idle_threshold_ms
    }

    /// 当前生效的媒体豁免开关。
    pub fn media_exempt_idle(&self) -> bool {
        self.media_exempt_idle
    }

    /// 采集器单调时钟当前值（与采样 `Sample.at` 同一时间基准），用于暂停/退出时结束片段。
    pub fn now_mono(&self) -> MonoTime {
        MonoTime(self.started.elapsed().as_millis() as i64)
    }

    /// 媒体检测诊断（GSMTC/WASAPI 是否可用）；未启用媒体检测时返回 (false, false)。
    pub fn media_availability(&self) -> (bool, bool) {
        match &self.media {
            Some(m) => (m.gsmtc_enabled(), m.wasapi_enabled()),
            None => (false, false),
        }
    }
}

impl Collector for WindowsCollector {
    fn poll(&mut self) -> Sample {
        let at = MonoTime(self.started.elapsed().as_millis() as i64);
        let wall_utc_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let local_offset_sec = process::local_offset_seconds();
        let idle_ms = process::idle_milliseconds();
        let locked = process::is_workstation_locked();

        // 1) 原始前台 → 排除判定 → 去抖动
        let raw_target = process::foreground_target();
        let raw_fg = match &raw_target {
            None => Foreground::Unknown,
            Some(t) => {
                if self.resolver.is_suppressed(t.pid, &t.name) {
                    Foreground::Excluded {
                        pid: t.pid,
                        name: t.name.clone(),
                    }
                } else {
                    Foreground::Process {
                        pid: t.pid,
                        name: t.name.clone(),
                    }
                }
            }
        };
        let stable_fg = self.debouncer.observe(raw_fg);

        // 2) 媒体检测（按需；不满足条件时零调用）
        let mut media_playing_raw = false;
        if let Some(media) = self.media.as_mut() {
            let near_idle = !locked
                && self.idle_threshold_ms > 0
                && idle_ms as i64 >= self.idle_threshold_ms * 3 / 4;
            if near_idle {
                let now = Instant::now();
                let due = self.last_media_raw
                    || self
                        .last_media_query
                        .map(|t| now.duration_since(t) >= IDLE_MEDIA_PROBE_INTERVAL)
                        .unwrap_or(true);
                if due {
                    let fg_for_media = raw_target.as_ref().and_then(|t| {
                        if self.resolver.is_suppressed(t.pid, &t.name) {
                            None
                        } else {
                            Some((t.hwnd, Some(t.name.as_str())))
                        }
                    });
                    let raw = media.any_playing(fg_for_media);
                    self.last_media_raw = raw;
                    self.last_media_query = Some(now);
                }
                media_playing_raw = self.last_media_raw;
            } else {
                self.last_media_raw = false;
                self.last_media_query = None;
            }
        }

        Sample {
            at,
            wall_utc_ms,
            local_offset_sec,
            foreground: stable_fg,
            idle_ms,
            locked,
            suspended: false,
            media_playing_raw,
        }
    }
}
