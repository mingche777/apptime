//! Windows 前台窗口 / 进程名解析（含 UWP 映射、可见窗口枚举、空闲、锁屏、时区）。
//!
//! 隐私边界：本模块**不读取窗口标题**；只在需要时对前台 PID（含 UWP 子窗口 PID）与媒体会话 PID
//! 读取可执行模块名/路径用于解析进程映像名，不落盘完整路径。

use std::collections::HashSet;
use std::ffi::c_void;

use crate::platform::windows::ffi;

/// 不透明窗口句柄（内部为 HWND）。
pub type Hwnd = isize;

/// 前台目标（窗口 → PID → 进程映像名；UWP 宿主已映射到真实应用进程）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForegroundTarget {
    pub hwnd: Hwnd,
    /// 解析后的真实进程 PID（UWP 为 CoreWindow 子窗口所属进程）。
    pub pid: u32,
    /// 进程映像名（如 `chrome.exe`、`SystemSettings.exe`）。
    pub name: String,
    /// 是否经 UWP `ApplicationFrameHost.exe` 映射得到。
    pub via_uwp: bool,
}

pub fn current_process_id() -> u32 {
    unsafe { ffi::GetCurrentProcessId() }
}

/// 取当前前台窗口句柄；无前台窗口返回 0。
pub fn foreground_window() -> Hwnd {
    let h = unsafe { ffi::GetForegroundWindow() };
    h as Hwnd
}

pub fn window_pid(hwnd: Hwnd) -> u32 {
    if hwnd == 0 {
        return 0;
    }
    let mut pid: u32 = 0;
    unsafe {
        ffi::GetWindowThreadProcessId(hwnd as ffi::HWND, &mut pid);
    }
    pid
}

fn utf16_buf_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// 取窗口类名（不读窗口标题）。
pub fn class_name(hwnd: Hwnd) -> String {
    if hwnd == 0 {
        return String::new();
    }
    let mut buf = [0u16; 256];
    let n = unsafe { ffi::GetClassNameW(hwnd as ffi::HWND, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

/// 路径/模块名取 basename（同时兼容 `/` 与 `\`，去除末尾分隔符）。
pub fn basename(path: &str) -> &str {
    let trimmed = path.trim().trim_end_matches(['\\', '/']);
    match trimmed.rsplit(['\\', '/']).next() {
        Some(name) => name,
        None => trimmed,
    }
}

/// 对指定 PID 取可执行映像名（basename）。仅用于前台 PID / UWP 子 PID / 媒体会话 PID。
/// 权限不足（如高完整性进程）返回 None，由调用方降级。
pub fn image_name_for_pid(pid: u32) -> Option<String> {
    if pid == 0 {
        return Some("System Idle Process".to_string());
    }
    let handle = unsafe { ffi::OpenProcess(ffi::PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut buf = [0u16; 1024];
    let mut size = buf.len() as u32;
    let ok = unsafe { ffi::QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size) };
    unsafe {
        ffi::CloseHandle(handle);
    }
    if ok == 0 || size == 0 {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..size as usize]);
    let name = basename(&full);
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

/// 降级路径：取窗口所属模块文件名（仅当 `image_name_for_pid` 失败时使用）。
pub fn module_name_for_window(hwnd: Hwnd) -> Option<String> {
    if hwnd == 0 {
        return None;
    }
    let mut buf = [0u16; 1024];
    let n = unsafe {
        ffi::GetWindowModuleFileNameW(hwnd as ffi::HWND, buf.as_mut_ptr(), buf.len() as u32)
    };
    if n == 0 {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..n as usize]);
    let name = basename(&full);
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

/// 在 UWP 框架窗口的子窗口中查找 `Windows.UI.Core.CoreWindow` 所属的真实应用进程 PID。
pub fn find_core_window_child_pid(hwnd: Hwnd) -> Option<u32> {
    if hwnd == 0 {
        return None;
    }
    struct Ctx {
        parent_pid: u32,
        found: Option<u32>,
    }
    unsafe extern "system" fn cb(child: ffi::HWND, lparam: ffi::LPARAM) -> ffi::BOOL {
        let ctx = &mut *(lparam as *mut Ctx);
        let child_hwnd = child as Hwnd;
        if class_name(child_hwnd).eq_ignore_ascii_case("Windows.UI.Core.CoreWindow") {
            let cpid = window_pid(child_hwnd);
            if cpid != 0 && cpid != ctx.parent_pid {
                ctx.found = Some(cpid);
                return 0; // 停止枚举
            }
        }
        1
    }
    let mut ctx = Ctx {
        parent_pid: window_pid(hwnd),
        found: None,
    };
    unsafe {
        ffi::EnumChildWindows(
            hwnd as ffi::HWND,
            Some(cb),
            &mut ctx as *mut Ctx as ffi::LPARAM,
        );
    }
    ctx.found
}

/// 解析窗口 → 真实前台目标。`ApplicationFrameHost.exe` 的 UWP 窗口映射到 CoreWindow 子窗口所属进程；
/// 映射失败时回退为宿主进程名。
pub fn resolve_foreground_target(hwnd: Hwnd) -> Option<ForegroundTarget> {
    if hwnd == 0 {
        return None;
    }
    let host_pid = window_pid(hwnd);
    if host_pid == 0 {
        return None;
    }
    let host_name = image_name_for_pid(host_pid)
        .or_else(|| module_name_for_window(hwnd))
        .unwrap_or_else(|| format!("[pid {}]", host_pid));
    if host_name.eq_ignore_ascii_case("ApplicationFrameHost.exe") {
        if let Some(child_pid) = find_core_window_child_pid(hwnd) {
            if let Some(child_name) = image_name_for_pid(child_pid) {
                return Some(ForegroundTarget {
                    hwnd,
                    pid: child_pid,
                    name: child_name,
                    via_uwp: true,
                });
            }
        }
    }
    Some(ForegroundTarget {
        hwnd,
        pid: host_pid,
        name: host_name,
        via_uwp: false,
    })
}

/// 解析当前前台窗口。
pub fn foreground_target() -> Option<ForegroundTarget> {
    resolve_foreground_target(foreground_window())
}

/// 枚举当前拥有可见顶层窗口的 PID 集合（用于"应用"分组判定）。
///
/// 判定：可见 + 未被 DWM cloaked + 非 `WS_EX_TOOLWINDOW` + 窗口矩形非空；
/// UWP 框架窗口（`ApplicationFrameWindow` 且属于 `ApplicationFrameHost.exe`）映射为 CoreWindow 子进程 PID，
/// 宿主自身不标记为可见（映射失败时才回退为宿主 PID）。
pub fn visible_process_ids() -> HashSet<u32> {
    struct Ctx {
        pids: HashSet<u32>,
    }
    unsafe extern "system" fn cb(hwnd: ffi::HWND, lparam: ffi::LPARAM) -> ffi::BOOL {
        let ctx = &mut *(lparam as *mut Ctx);
        let h = hwnd as Hwnd;
        if unsafe { ffi::IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let mut cloaked: u32 = 0;
        unsafe {
            ffi::DwmGetWindowAttribute(
                hwnd,
                ffi::DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut c_void,
                core::mem::size_of::<u32>() as u32,
            );
        }
        if cloaked != 0 {
            return 1;
        }
        let ex_style = unsafe { ffi::GetWindowLongW(hwnd, ffi::GWL_EXSTYLE) } as u32;
        if ex_style & ffi::WS_EX_TOOLWINDOW != 0 {
            return 1;
        }
        let mut rect = ffi::RECT::default();
        if unsafe { ffi::GetWindowRect(hwnd, &mut rect) } == 0 {
            return 1;
        }
        if rect.right <= rect.left || rect.bottom <= rect.top {
            return 1;
        }
        let pid = window_pid(h);
        if pid == 0 {
            return 1;
        }
        let class = class_name(h);
        if class.eq_ignore_ascii_case("ApplicationFrameWindow") {
            let is_host = image_name_for_pid(pid)
                .map(|n| n.eq_ignore_ascii_case("ApplicationFrameHost.exe"))
                .unwrap_or(false);
            if is_host {
                if let Some(cpid) = find_core_window_child_pid(h) {
                    ctx.pids.insert(cpid);
                } else {
                    ctx.pids.insert(pid);
                }
                return 1;
            }
        }
        ctx.pids.insert(pid);
        1
    }

    let mut ctx = Ctx {
        pids: HashSet::new(),
    };
    unsafe {
        ffi::EnumWindows(Some(cb), &mut ctx as *mut Ctx as ffi::LPARAM);
    }
    ctx.pids
}

/// 距上次键鼠输入的毫秒数（`GetLastInputInfo` 32 位 tick 回绕安全计算）。
pub fn idle_milliseconds() -> u32 {
    let mut lii = ffi::LASTINPUTINFO {
        cbSize: core::mem::size_of::<ffi::LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    let ok = unsafe { ffi::GetLastInputInfo(&mut lii) };
    if ok == 0 {
        return 0;
    }
    let now = unsafe { ffi::GetTickCount() };
    now.wrapping_sub(lii.dwTime)
}

/// 当前本地时区相对 UTC 的偏移秒数（东八区 = +28800）。
/// 注意 `TIME_ZONE_INFORMATION.Bias` 的符号与 UTC 偏移相反（UTC = 本地 + Bias 分钟）。
pub fn local_offset_seconds() -> i32 {
    let mut tz = ffi::TIME_ZONE_INFORMATION::default();
    let state = unsafe { ffi::GetTimeZoneInformation(&mut tz) };
    if state == u32::MAX {
        return 0;
    }
    let extra = if state == 2 { tz.DaylightBias } else { 0 };
    let bias_minutes = tz.Bias.saturating_add(extra);
    bias_minutes.saturating_mul(-60)
}

/// 当前输入桌面名称（`Default` 为正常桌面，`Winlogon` 为锁屏安全桌面）；打开失败返回 None。
pub fn input_desktop_name() -> Option<String> {
    let hdesk = unsafe { ffi::OpenInputDesktop(0, 0, ffi::DESKTOP_READOBJECTS) };
    if hdesk.is_null() {
        return None;
    }
    let mut buf = [0u16; 128];
    let mut needed: u32 = 0;
    let ok = unsafe {
        ffi::GetUserObjectInformationW(
            hdesk as ffi::HANDLE,
            ffi::UOI_NAME,
            buf.as_mut_ptr() as *mut c_void,
            (buf.len() * 2) as u32,
            &mut needed,
        )
    };
    unsafe {
        ffi::CloseDesktop(hdesk);
    }
    if ok == 0 {
        return None;
    }
    Some(utf16_buf_to_string(&buf))
}

/// 当前会话是否处于锁屏/断开等不可计时桌面。
/// 无法判断（OpenInputDesktop/查询失败）时返回 false，避免误判导致长时间不计时。
pub fn is_workstation_locked() -> bool {
    match input_desktop_name() {
        Some(name) => matches!(
            name.to_ascii_lowercase().as_str(),
            "winlogon" | "disconnect" | "screensaver"
        ),
        None => false,
    }
}

/// 窗口矩形 `(left, top, right, bottom)`。
pub fn window_rect(hwnd: Hwnd) -> Option<(i32, i32, i32, i32)> {
    if hwnd == 0 {
        return None;
    }
    let mut r = ffi::RECT::default();
    if unsafe { ffi::GetWindowRect(hwnd as ffi::HWND, &mut r) } == 0 {
        return None;
    }
    Some((r.left, r.top, r.right, r.bottom))
}

/// 窗口所在显示器的矩形 `(left, top, right, bottom)`。
pub fn monitor_rect_for_window(hwnd: Hwnd) -> Option<(i32, i32, i32, i32)> {
    if hwnd == 0 {
        return None;
    }
    let hmon = unsafe { ffi::MonitorFromWindow(hwnd as ffi::HWND, ffi::MONITOR_DEFAULTTONEAREST) };
    if hmon.is_null() {
        return None;
    }
    let mut mi = ffi::MONITORINFO {
        cbSize: core::mem::size_of::<ffi::MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { ffi::GetMonitorInfoW(hmon, &mut mi) } == 0 {
        return None;
    }
    Some((
        mi.rcMonitor.left,
        mi.rcMonitor.top,
        mi.rcMonitor.right,
        mi.rcMonitor.bottom,
    ))
}

/// 窗口是否带标题栏框（`WS_CAPTION` 完整置位）。全屏媒体兜底要求无标题栏 + 覆盖显示器。
pub fn window_has_caption(hwnd: Hwnd) -> bool {
    if hwnd == 0 {
        return true;
    }
    let style = unsafe { ffi::GetWindowLongW(hwnd as ffi::HWND, ffi::GWL_STYLE) } as u32;
    (style & ffi::WS_CAPTION) == ffi::WS_CAPTION
}
