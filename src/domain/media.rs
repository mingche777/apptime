//! 媒体播放状态检测的纯逻辑（对应方案 3.4）：
//!
//! 自 v1.3.0 起媒体播放仅用于界面状态展示，不再豁免空闲或影响时长归属。
//! - `MediaGate`：进入/退出播放态的 2 次采样确认去抖；
//! - `MediaSignals`：GSMTC / WASAPI / 全屏兜底三路信号的或聚合；
//! - WASAPI 峰值阈值、GSMTC AUMID 排除匹配、全屏矩形判定等可单测的小函数。

/// 进入/退出播放态所需的连续采样次数（方案 3.4：连续 2 次采样，≥1s）。
pub const MEDIA_CONFIRM_SAMPLES: u8 = 2;

/// WASAPI 峰值阈值：-60 dBFS = 10^(-60/20) = 0.001（线性幅度）。
pub const WASAPI_PEAK_THRESHOLD_LINEAR: f32 = 0.001;

/// 三路媒体检测信号（原始值，未去抖）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MediaSignals {
    /// 任一 GSMTC 会话 `PlaybackStatus == Playing`（排除列表来源除外）。
    pub gsmtc: bool,
    /// 任一 WASAPI 音频会话处于 Active 且峰值超阈值（排除列表进程除外）。
    pub wasapi: bool,
    /// 前台窗口为白名单应用的无边框全屏窗口（仅兜底）。
    pub fullscreen: bool,
}

impl MediaSignals {
    pub fn any(self) -> bool {
        self.gsmtc || self.wasapi || self.fullscreen
    }
}

/// 媒体播放确认去抖器：
/// - 进入：连续 2 次 `raw = true` 才 `confirmed = true`；
/// - 退出：连续 2 次 `raw = false` 才 `confirmed = false`；
/// - 单次短促提示音/切歌间隙不足以改变确认状态。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaGate {
    confirmed: bool,
    true_streak: u8,
    false_streak: u8,
}

impl MediaGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn confirmed(&self) -> bool {
        self.confirmed
    }

    pub fn true_streak(&self) -> u8 {
        self.true_streak
    }

    pub fn false_streak(&self) -> u8 {
        self.false_streak
    }

    /// 清空确认状态与计数（恢复到"未确认播放"）。
    pub fn reset(&mut self) {
        self.confirmed = false;
        self.true_streak = 0;
        self.false_streak = 0;
    }

    /// 喂入一次原始采样，返回去抖后的"是否在播放"。
    pub fn observe(&mut self, raw: bool) -> bool {
        if raw {
            self.true_streak = self.true_streak.saturating_add(1);
            self.false_streak = 0;
            if !self.confirmed && self.true_streak >= MEDIA_CONFIRM_SAMPLES {
                self.confirmed = true;
            }
        } else {
            self.false_streak = self.false_streak.saturating_add(1);
            self.true_streak = 0;
            if self.confirmed && self.false_streak >= MEDIA_CONFIRM_SAMPLES {
                self.confirmed = false;
            }
        }
        self.confirmed
    }
}

/// WASAPI 线性峰值是否超过 -60 dBFS 阈值。
pub fn peak_is_playing(peak_linear: f32) -> bool {
    peak_linear.is_finite() && peak_linear > WASAPI_PEAK_THRESHOLD_LINEAR
}

/// GSMTC 会话来源 AUMID 是否命中排除列表（尽力匹配：AUMID 并非总是 exe 名）。
///
/// 匹配规则（不区分大小写）：相等、以 `\exe` 结尾，或包含去掉 `.exe` 后的进程名词干（长度 ≥2）。
/// 精确排除优先依赖 WASAPI 会话 PID → 进程名；GSMTC 仅作补充。
pub fn aumid_matches_excluded(aumid: &str, excluded: &[String]) -> bool {
    let a = aumid.trim().to_lowercase();
    if a.is_empty() {
        return false;
    }
    excluded.iter().any(|ex| {
        let ex = ex.trim().to_lowercase();
        if ex.is_empty() {
            return false;
        }
        if a == ex || a.ends_with(&format!("\\{}", ex)) {
            return true;
        }
        let stem = ex.strip_suffix(".exe").unwrap_or(&ex);
        stem.chars().count() >= 2 && a.contains(stem)
    })
}

/// 窗口矩形是否覆盖目标显示器矩形（容差 2px），且窗口无标题栏（`WS_CAPTION` 未置位）。
/// 仅作为全屏媒体兜底判定的一部分，还需进程命中白名单。
pub fn rect_covers_monitor(
    window: (i32, i32, i32, i32),
    monitor: (i32, i32, i32, i32),
    has_caption: bool,
) -> bool {
    const TOLERANCE: i32 = 2;
    if has_caption {
        return false;
    }
    let (wl, wt, wr, wb) = window;
    let (ml, mt, mr, mb) = monitor;
    wl <= ml + TOLERANCE
        && wt <= mt + TOLERANCE
        && wr >= mr - TOLERANCE
        && wb >= mb - TOLERANCE
        && (wr - wl) > 0
        && (wb - wt) > 0
}
