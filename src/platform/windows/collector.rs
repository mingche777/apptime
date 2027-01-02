//! Windows 采集器实现：每 Δ 产出一帧 `Sample`。
//!
//! - 前台窗口 → PID → 映像名（UWP 映射到真实进程）；本工具自身进程映射为 `Unknown`（沿用上一个
//!   当前应用，打开本工具面板不会把"当前前台应用"切成本工具或清空）；排除列表标记为 `Excluded`；
//!   前台仅用于界面展示"当前前台应用"与高亮，不再决定计时归属；
//! - 前台切换去抖动（连续 2 个有效采样一致才切换；NULL 视为噪声）；
//! - 锁屏期间不更新前台去抖动（保持锁屏前的当前应用展示不变）；
//! - 空闲：`GetLastInputInfo`（仅用于界面 Idle 状态显示，空闲仍计入时长）；
//! - 锁屏：输入桌面是否为 Winlogon/Disconnect；锁屏/休眠不计时；
//! - 媒体检测按需（用于界面状态展示，不影响计时归属）：仅在空闲阈值 75% 以上触发，
//!   且上一结果为"无播放"时每 5 秒才查询一次；
//! - 当前运行进程名列表由采集线程填入 `Sample.running_processes`（来自全量进程快照）。

use std::path::PathBuf;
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
    media_status_detection: bool,
    /// 验证/调试用：文件存在时强制按锁屏处理（不影响正常使用；不传则只读系统锁屏状态）。
    lock_override_file: Option<PathBuf>,
    debouncer: ForegroundDebouncer,
    media: Option<MediaDetector>,
    started: Instant,
    last_media_raw: bool,
    last_media_query: Option<Instant>,
}

impl WindowsCollector {
    /// 创建采集器。`idle_threshold_ms == 0` 表示不判定空闲状态，此时不初始化媒体检测。
    pub fn new(
        resolver: ProcessResolver,
        media_whitelist: Vec<String>,
        idle_threshold_ms: i64,
        media_status_detection: bool,
    ) -> Self {
        let media_enabled = media_status_detection && idle_threshold_ms > 0;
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
            media_status_detection,
            lock_override_file: None,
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

    /// 验证/调试用：设置锁屏信号覆盖文件（文件存在时视为锁屏）。
    pub fn set_lock_override_file(&mut self, path: Option<PathBuf>) {
        self.lock_override_file = path;
    }

    pub fn lock_override_file(&self) -> Option<&PathBuf> {
        self.lock_override_file.as_ref()
    }

    /// 热更新采集配置：排除进程、空闲显示阈值、媒体状态检测开关。
    ///
    /// 排除列表变化立即影响下一次采样的前台归属与媒体会话过滤；
    /// 媒体状态检测关闭时释放检测器，开启时按需重建。
    pub fn apply_config(
        &mut self,
        exclude_processes: &[String],
        idle_threshold_ms: i64,
        media_status_detection: bool,
    ) {
        self.resolver
            .set_excluded(exclude_processes.iter().cloned());
        self.idle_threshold_ms = idle_threshold_ms;
        self.media_status_detection = media_status_detection;
        let media_enabled = media_status_detection && idle_threshold_ms > 0;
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

    /// 当前生效的空闲状态显示阈值（毫秒），便于热更新后核对。
    pub fn idle_threshold_ms(&self) -> i64 {
        self.idle_threshold_ms
    }

    /// 当前生效的媒体状态检测开关（仅界面展示）。
    pub fn media_status_detection(&self) -> bool {
        self.media_status_detection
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
        let forced_locked = self.lock_override_file.as_ref().is_some_and(|p| p.exists());
        let locked = forced_locked || process::is_workstation_locked();

        // 1) 原始前台 → 排除判定 → 去抖动
        let raw_target = process::foreground_target();
        let raw_fg = match &raw_target {
            None => Foreground::Unknown,
            Some(t) => {
                if self.resolver.is_own_process(t.pid, &t.name) {
                    // 本工具自身面板/窗口成为前台时视为"无前台变化"，保持上一个当前应用。
                    Foreground::Unknown
                } else if self.resolver.is_suppressed(t.pid, &t.name) {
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
        // 锁屏期间不喂给去抖动器，保持稳定值仍为锁屏前的当前应用（避免 LockApp 等系统进程
        // 把当前应用冲掉；锁屏/暂停期间今日累计本身由状态机关闭全部片段）。
        let stable_fg = if locked {
            self.debouncer
                .stable()
                .cloned()
                .unwrap_or(Foreground::Unknown)
        } else {
            self.debouncer.observe(raw_fg)
        };

        // 2) 媒体状态检测（按需低频；仅用于界面展示，不影响计时）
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
            running_processes: Vec::new(),
            idle_ms,
            locked,
            suspended: false,
            media_playing_raw,
        }
    }
}
