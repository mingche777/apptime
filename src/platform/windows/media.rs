//! 系统级媒体播放检测（对应方案 3.4）：
//! 1. GSMTC：枚举全部媒体会话，任一 `PlaybackStatus == Playing` 即视为播放中（来源 AUMID 命中排除列表除外）；
//! 2. WASAPI：默认渲染设备上任一音频会话 `Active` 且峰值 > -60 dBFS（进程命中排除列表除外）；
//! 3. 全屏兜底：前台窗口属于白名单应用、无标题栏且覆盖所在显示器。
//!
//! 检测按需调用（由采集器在空闲阈值附近 / Idle 低频触发），不做常驻轮询；返回原始信号，
//! 2 次确认去抖由 `domain::media::MediaGate`（状态机）负责。

use windows::core::Interface;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    eConsole, eRender, AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2,
    IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
};

use crate::domain::media::{
    aumid_matches_excluded, peak_is_playing, rect_covers_monitor, MediaSignals,
};
use crate::platform::windows::process::{self, Hwnd};

/// 系统媒体检测器。需在同一线程内使用（COM/WinRT 单线程调用）。
pub struct MediaDetector {
    excluded: Vec<String>,
    whitelist: Vec<String>,
    self_pid: u32,
    gsmtc_disabled: bool,
    wasapi_fail_count: u32,
    wasapi_disabled: bool,
}

impl MediaDetector {
    pub fn new<I, S>(excluded: I, whitelist: Vec<String>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        // 初始化 COM（MTA）；若线程已初始化则忽略返回值（含 RPC_E_CHANGED_MODE）
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self {
            excluded: excluded
                .into_iter()
                .map(|s| s.as_ref().trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
            whitelist: whitelist
                .into_iter()
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
            self_pid: process::current_process_id(),
            gsmtc_disabled: false,
            wasapi_fail_count: 0,
            wasapi_disabled: false,
        }
    }

    /// 热更新排除进程列表（排除进程的媒体会话不参与媒体状态检测）。
    pub fn set_excluded<I, S>(&mut self, excluded: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.excluded = excluded
            .into_iter()
            .map(|s| s.as_ref().trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
    }

    /// 采集三路原始信号（调用一次完成 GSMTC + WASAPI + 全屏兜底）。
    pub fn sample(&mut self, foreground: Option<(Hwnd, Option<&str>)>) -> MediaSignals {
        let gsmtc = self.sample_gsmtc();
        let wasapi = self.sample_wasapi();
        let fullscreen = match foreground {
            Some((hwnd, Some(name))) => self.is_fullscreen_media(hwnd, name),
            _ => false,
        };
        MediaSignals {
            gsmtc,
            wasapi,
            fullscreen,
        }
    }

    /// 系统当前是否有媒体在播放（三路信号任一命中）。
    pub fn any_playing(&mut self, foreground: Option<(Hwnd, Option<&str>)>) -> bool {
        self.sample(foreground).any()
    }

    pub fn gsmtc_enabled(&self) -> bool {
        !self.gsmtc_disabled
    }

    pub fn wasapi_enabled(&self) -> bool {
        !self.wasapi_disabled
    }

    fn sample_gsmtc(&mut self) -> bool {
        if self.gsmtc_disabled {
            return false;
        }
        let manager = match GlobalSystemMediaTransportControlsSessionManager::RequestAsync() {
            Ok(op) => match op.get() {
                Ok(m) => m,
                Err(_) => {
                    // API 不可用（旧版 Win10 / 无媒体会话环境）：降级到 WASAPI 与全屏兜底
                    self.gsmtc_disabled = true;
                    return false;
                }
            },
            Err(_) => {
                self.gsmtc_disabled = true;
                return false;
            }
        };
        let sessions = match manager.GetSessions() {
            Ok(s) => s,
            Err(_) => return false,
        };
        let count = match sessions.Size() {
            Ok(n) => n,
            Err(_) => return false,
        };
        for i in 0..count {
            let session = match sessions.GetAt(i) {
                Ok(s) => s,
                Err(_) => continue,
            };
            let playing = matches!(
                session.GetPlaybackInfo().and_then(|info| info.PlaybackStatus()),
                Ok(status) if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing
            );
            if !playing {
                continue;
            }
            let aumid = session
                .SourceAppUserModelId()
                .map(|h| h.to_string_lossy())
                .unwrap_or_default();
            if aumid_matches_excluded(&aumid, &self.excluded) {
                continue;
            }
            return true;
        }
        false
    }

    fn sample_wasapi(&mut self) -> bool {
        if self.wasapi_disabled {
            return false;
        }
        match self.sample_wasapi_inner() {
            Ok(v) => {
                self.wasapi_fail_count = 0;
                v
            }
            Err(_) => {
                // 默认设备不存在/无音频服务等：连续失败后降级，避免每次空转
                self.wasapi_fail_count = self.wasapi_fail_count.saturating_add(1);
                if self.wasapi_fail_count >= 3 {
                    self.wasapi_disabled = true;
                }
                false
            }
        }
    }

    fn sample_wasapi_inner(&self) -> windows::core::Result<bool> {
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
            let sessions = manager.GetSessionEnumerator()?;
            let count = sessions.GetCount()?;
            for i in 0..count {
                let Ok(ctrl) = sessions.GetSession(i) else {
                    continue;
                };
                let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                let Ok(state) = ctrl2.GetState() else {
                    continue;
                };
                if state != AudioSessionStateActive {
                    continue;
                }
                let Ok(meter) = ctrl.cast::<IAudioMeterInformation>() else {
                    continue;
                };
                let Ok(peak) = meter.GetPeakValue() else {
                    continue;
                };
                if !peak_is_playing(peak) {
                    continue;
                }
                let pid = ctrl2.GetProcessId().unwrap_or(0);
                if pid == 0 || pid == self.self_pid {
                    continue;
                }
                if let Some(name) = process::image_name_for_pid(pid) {
                    let lower = name.to_lowercase();
                    if self.excluded.iter().any(|ex| ex == &lower) {
                        continue;
                    }
                }
                return Ok(true);
            }
            Ok(false)
        }
    }

    fn is_fullscreen_media(&self, hwnd: Hwnd, process_name: &str) -> bool {
        let lower = process_name.trim().to_lowercase();
        if !self.whitelist.iter().any(|w| w == &lower) {
            return false;
        }
        let Some(window_rect) = process::window_rect(hwnd) else {
            return false;
        };
        let Some(monitor_rect) = process::monitor_rect_for_window(hwnd) else {
            return false;
        };
        let has_caption = process::window_has_caption(hwnd);
        rect_covers_monitor(window_rect, monitor_rect, has_caption)
    }
}
