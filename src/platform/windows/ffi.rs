//! 最小化的 Win32 FFI 声明（仅声明采集所需接口，避免引入不必要的 API 面）。
//!
//! 说明：进程全量指标用 `NtQuerySystemInformation`（ntdll），媒体检测（GSMTC/WASAPI）走 `windows` crate；
//! 其余简单接口在这里直接声明，签名与 Windows SDK 保持一致。

#![allow(non_snake_case, dead_code)]

use core::ffi::c_void;

pub type HWND = *mut c_void;
pub type HANDLE = *mut c_void;
pub type HMONITOR = *mut c_void;
pub type HDESK = *mut c_void;
pub type BOOL = i32;
pub type LPARAM = isize;

pub const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

pub const GWL_STYLE: i32 = -16;
pub const GWL_EXSTYLE: i32 = -20;
pub const WS_CAPTION: u32 = 0x00C0_0000;
pub const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
pub const GW_OWNER: u32 = 4;

pub const DWMWA_CLOAKED: u32 = 14;

pub const MONITOR_DEFAULTTONEAREST: u32 = 2;

pub const UOI_NAME: i32 = 2;
pub const DESKTOP_READOBJECTS: u32 = 0x0001;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct FILETIME {
    pub dwLowDateTime: u32,
    pub dwHighDateTime: u32,
}

impl FILETIME {
    pub fn to_u64(self) -> u64 {
        ((self.dwHighDateTime as u64) << 32) | self.dwLowDateTime as u64
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct LASTINPUTINFO {
    pub cbSize: u32,
    pub dwTime: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RECT {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct MONITORINFO {
    pub cbSize: u32,
    pub rcMonitor: RECT,
    pub rcWork: RECT,
    pub dwFlags: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct SYSTEMTIME {
    pub wYear: u16,
    pub wMonth: u16,
    pub wDayOfWeek: u16,
    pub wDay: u16,
    pub wHour: u16,
    pub wMinute: u16,
    pub wSecond: u16,
    pub wMilliseconds: u16,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TIME_ZONE_INFORMATION {
    pub Bias: i32,
    pub StandardName: [u16; 32],
    pub StandardDate: SYSTEMTIME,
    pub StandardBias: i32,
    pub DaylightName: [u16; 32],
    pub DaylightDate: SYSTEMTIME,
    pub DaylightBias: i32,
}

impl Default for TIME_ZONE_INFORMATION {
    fn default() -> Self {
        // SAFETY: 全零是合法的 POD 初值
        unsafe { core::mem::zeroed() }
    }
}

pub type EnumWindowsProc = unsafe extern "system" fn(HWND, LPARAM) -> BOOL;

#[link(name = "user32")]
extern "system" {
    pub fn GetForegroundWindow() -> HWND;
    pub fn GetWindowThreadProcessId(hwnd: HWND, lpdwProcessId: *mut u32) -> u32;
    pub fn GetClassNameW(hwnd: HWND, lpClassName: *mut u16, nMaxCount: i32) -> i32;
    pub fn EnumWindows(lpEnumFunc: Option<EnumWindowsProc>, lParam: LPARAM) -> BOOL;
    pub fn EnumChildWindows(
        hwndParent: HWND,
        lpEnumFunc: Option<EnumWindowsProc>,
        lParam: LPARAM,
    ) -> BOOL;
    pub fn IsWindowVisible(hwnd: HWND) -> BOOL;
    pub fn GetWindowRect(hwnd: HWND, lpRect: *mut RECT) -> BOOL;
    pub fn GetWindowLongW(hwnd: HWND, nIndex: i32) -> i32;
    pub fn GetLastInputInfo(plii: *mut LASTINPUTINFO) -> BOOL;
    pub fn MonitorFromWindow(hwnd: HWND, dwFlags: u32) -> HMONITOR;
    pub fn GetMonitorInfoW(hMonitor: HMONITOR, lpmi: *mut MONITORINFO) -> BOOL;
    pub fn GetWindow(hwnd: HWND, uCmd: u32) -> HWND;
    pub fn GetWindowModuleFileNameW(hwnd: HWND, pszFileName: *mut u16, cchFileNameMax: u32) -> u32;
    pub fn OpenInputDesktop(dwFlags: u32, fInherit: BOOL, dwDesiredAccess: u32) -> HDESK;
    pub fn CloseDesktop(hDesktop: HDESK) -> BOOL;
    pub fn GetUserObjectInformationW(
        hObj: HANDLE,
        nIndex: i32,
        pvInfo: *mut c_void,
        nLength: u32,
        lpnLengthNeeded: *mut u32,
    ) -> BOOL;
}

#[link(name = "kernel32")]
extern "system" {
    pub fn GetTickCount() -> u32;
    pub fn GetSystemTimes(
        lpIdleTime: *mut FILETIME,
        lpKernelTime: *mut FILETIME,
        lpUserTime: *mut FILETIME,
    ) -> BOOL;
    pub fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: BOOL, dwProcessId: u32) -> HANDLE;
    pub fn CloseHandle(hObject: HANDLE) -> BOOL;
    pub fn QueryFullProcessImageNameW(
        hProcess: HANDLE,
        dwFlags: u32,
        lpExeName: *mut u16,
        lpdwSize: *mut u32,
    ) -> BOOL;
    pub fn GetCurrentProcessId() -> u32;
    pub fn GetTimeZoneInformation(lpTimeZoneInformation: *mut TIME_ZONE_INFORMATION) -> u32;
}

#[link(name = "ntdll")]
extern "system" {
    pub fn NtQuerySystemInformation(
        SystemInformationClass: u32,
        SystemInformation: *mut c_void,
        SystemInformationLength: u32,
        ReturnLength: *mut u32,
    ) -> i32;
}

#[link(name = "dwmapi")]
extern "system" {
    pub fn DwmGetWindowAttribute(
        hwnd: HWND,
        dwAttribute: u32,
        pvAttribute: *mut c_void,
        cbAttribute: u32,
    ) -> i32;
}
