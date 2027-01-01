//! 任务管理器联动（对应方案 5.5 / F20）。
//!
//! 基线（始终执行、≤2s）：
//! 1. 已有任务管理器主窗口（类名 `TaskManagerWindow`）则恢复并置前；未运行则启动 `taskmgr.exe`；
//! 2. 把目标进程名写入剪贴板；
//! 3. 返回提示文本供主面板/小组件显示 3 秒。
//!
//! 可选增强（UIA，可访问时异步执行）：
//! - 完成基线后由 `spawn_uia_select` 在短生命周期线程内尝试 `IUIAutomation`：在任务管理器窗口
//!   枚举列表项/数据项，按进程名/显示名匹配后选中并滚动到可见；超时 1.8s 或 UIPI 拒绝/找不到行
//!   时静默返回状态，不影响基线、不报错、不重试、不请求 UAC。
//! - 不结束/修改任何进程，不写任务管理器配置。

use std::ptr;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use crate::platform::windows::ffi::{self, BOOL, HANDLE, HWND, LPARAM};

const TASKMGR_CLASS: &str = "TaskManagerWindow";
const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;
const STILL_ACTIVE: u32 = 259;
const SW_RESTORE: i32 = 9;
const SW_SHOW: i32 = 5;

#[link(name = "user32")]
extern "system" {
    fn FindWindowW(lpClassName: *const u16, lpWindowName: *const u16) -> HWND;
    fn IsWindow(hwnd: HWND) -> BOOL;
    fn IsWindowVisible(hwnd: HWND) -> BOOL;
    fn IsIconic(hwnd: HWND) -> BOOL;
    fn ShowWindow(hwnd: HWND, nCmdShow: i32) -> BOOL;
    fn SetForegroundWindow(hwnd: HWND) -> BOOL;
    fn BringWindowToTop(hwnd: HWND) -> BOOL;
    fn AttachThreadInput(idAttach: u32, idAttachTo: u32, fAttach: BOOL) -> BOOL;
    fn OpenClipboard(hWndNewOwner: HWND) -> BOOL;
    fn EmptyClipboard() -> BOOL;
    fn SetClipboardData(uFormat: u32, hMem: HANDLE) -> HANDLE;
    fn GetClipboardData(uFormat: u32) -> HANDLE;
    fn CloseClipboard() -> BOOL;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThreadId() -> u32;
    fn GetExitCodeProcess(hProcess: HANDLE, lpExitCode: *mut u32) -> BOOL;
    fn GlobalAlloc(uFlags: u32, dwBytes: usize) -> HANDLE;
    fn GlobalLock(hMem: HANDLE) -> *mut core::ffi::c_void;
    fn GlobalUnlock(hMem: HANDLE) -> BOOL;
    fn GlobalFree(hMem: HANDLE) -> HANDLE;
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn class_is_taskmgr(hwnd: HWND) -> bool {
    let mut buf = [0u16; 128];
    let n = unsafe { ffi::GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return false;
    }
    String::from_utf16_lossy(&buf[..n as usize]) == TASKMGR_CLASS
}

/// 查找任务管理器主窗口（优先可见窗口）。
pub fn find_taskmgr_window() -> Option<isize> {
    let class_w = to_wide(TASKMGR_CLASS);
    let direct = unsafe { FindWindowW(class_w.as_ptr(), ptr::null()) };
    if !direct.is_null() {
        return Some(direct as isize);
    }
    struct Ctx {
        found: Option<HWND>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam as *mut Ctx);
        if !class_is_taskmgr(hwnd) {
            return 1;
        }
        // 排除被拥有/工具窗口，优先可见的顶层窗口
        if unsafe { IsWindowVisible(hwnd) } != 0 {
            ctx.found = Some(hwnd);
            return 0;
        }
        if ctx.found.is_none() {
            ctx.found = Some(hwnd);
        }
        1
    }
    let mut ctx = Ctx { found: None };
    unsafe {
        ffi::EnumWindows(Some(cb), &mut ctx as *mut Ctx as LPARAM);
    }
    ctx.found.map(|h| h as isize)
}

/// 恢复并置前已存在的窗口。
fn bring_to_front(hwnd: isize) -> bool {
    let h = hwnd as HWND;
    if h.is_null() || unsafe { IsWindow(h) } == 0 {
        return false;
    }
    unsafe {
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_RESTORE);
        } else {
            ShowWindow(h, SW_SHOW);
        }
        let fg = ffi::GetForegroundWindow();
        let fg_thread = if !fg.is_null() {
            ffi::GetWindowThreadProcessId(fg, ptr::null_mut())
        } else {
            0
        };
        let cur_thread = GetCurrentThreadId();
        let attached = fg_thread != 0
            && fg_thread != cur_thread
            && AttachThreadInput(cur_thread, fg_thread, 1) != 0;
        BringWindowToTop(h);
        SetForegroundWindow(h);
        if attached {
            AttachThreadInput(cur_thread, fg_thread, 0);
        }
    }
    true
}

/// 写入剪贴板（带短暂重试，避免剪贴板被其他程序占用时直接失败）。
pub fn write_clipboard_text(owner_hwnd: isize, text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();
    for attempt in 0..10 {
        let opened = unsafe { OpenClipboard(owner_hwnd as HWND) };
        if opened != 0 {
            let ok = unsafe {
                EmptyClipboard();
                let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
                if hmem.is_null() {
                    CloseClipboard();
                    return false;
                }
                let dst = GlobalLock(hmem) as *mut u16;
                if dst.is_null() {
                    GlobalFree(hmem);
                    CloseClipboard();
                    return false;
                }
                ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                GlobalUnlock(hmem);
                let res = SetClipboardData(CF_UNICODETEXT, hmem);
                if res.is_null() {
                    // 所有权未转移，需要释放
                    GlobalFree(hmem);
                    false
                } else {
                    true
                }
            };
            unsafe {
                CloseClipboard();
            }
            if ok {
                return true;
            }
        }
        if attempt < 9 {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    false
}

/// 读取剪贴板文本（测试/诊断用）。
pub fn read_clipboard_text() -> Option<String> {
    unsafe {
        if OpenClipboard(ptr::null_mut()) == 0 {
            return None;
        }
        let h = GetClipboardData(CF_UNICODETEXT);
        if h.is_null() {
            CloseClipboard();
            return None;
        }
        let p = GlobalLock(h) as *const u16;
        if p.is_null() {
            CloseClipboard();
            return None;
        }
        let mut len = 0usize;
        while *p.add(len) != 0 && len < 4096 {
            len += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
        GlobalUnlock(h);
        CloseClipboard();
        Some(s)
    }
}

/// PID 是否仍在运行（用于"目标进程已退出"提示）。
pub fn process_is_running(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let h = unsafe { ffi::OpenProcess(ffi::PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return false;
    }
    let mut code: u32 = 0;
    let ok = unsafe { GetExitCodeProcess(h, &mut code) };
    unsafe {
        ffi::CloseHandle(h);
    }
    ok != 0 && code == STILL_ACTIVE
}

/// 任务管理器跳转请求。
#[derive(Debug, Clone, Default)]
pub struct JumpRequest {
    /// 进程映像名（写入剪贴板，如 `chrome.exe`）。
    pub process_name: String,
    /// 目标 PID（用于检测是否已退出、UIA 提示；可为 None）。
    pub pid: Option<u32>,
    /// 与任务管理器一致的显示名（UIA 匹配用，可为 None）。
    pub display_name: Option<String>,
    /// 调用方窗口句柄（剪贴板所有者，可为 0）。
    pub owner_hwnd: isize,
}

/// 基线跳转结果。
#[derive(Debug, Clone)]
pub struct JumpOutcome {
    pub taskmgr_was_running: bool,
    pub taskmgr_hwnd: Option<isize>,
    pub launched: bool,
    pub clipboard_ok: bool,
    pub copied_text: String,
    pub pid_exited: bool,
    pub baseline_ms: f64,
    /// 非阻塞提示（主面板/小组件显示 3 秒）。
    pub message: String,
}

/// 执行任务管理器跳转基线：打开/置前 + 复制进程名 + 提示文本。
pub fn jump_to_taskmgr(req: &JumpRequest) -> JumpOutcome {
    let started = Instant::now();
    let name = req.process_name.trim().to_string();
    let pid_exited = req.pid.is_some_and(|pid| !process_is_running(pid));

    let mut taskmgr_hwnd = find_taskmgr_window();
    let was_running = taskmgr_hwnd.is_some() && !pid_exited;
    let mut launched = false;

    if pid_exited {
        // 目标进程已退出：仍打开/置前任务管理器并复制进程名，但不再尝试定位。
        if let Some(h) = taskmgr_hwnd {
            bring_to_front(h);
        } else {
            launched = spawn_taskmgr();
            if launched {
                taskmgr_hwnd = None;
            }
        }
    } else if let Some(h) = taskmgr_hwnd {
        bring_to_front(h);
    } else {
        launched = spawn_taskmgr();
        // 启动后短暂等待窗口出现，便于异步 UIA 立即开始
        let deadline = Instant::now() + Duration::from_millis(350);
        while Instant::now() < deadline {
            if let Some(h) = find_taskmgr_window() {
                taskmgr_hwnd = Some(h);
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    let copied_text = name.clone();
    let clipboard_ok = write_clipboard_text(req.owner_hwnd, &copied_text);

    let message = if pid_exited {
        format!("该进程已退出，已打开任务管理器，已复制 `{name}`")
    } else if clipboard_ok {
        format!("已打开任务管理器，已复制 `{name}`，可在任务管理器搜索框粘贴定位")
    } else {
        format!("已打开任务管理器（剪贴板不可用，请手动搜索 `{name}`）")
    };

    JumpOutcome {
        taskmgr_was_running: was_running,
        taskmgr_hwnd,
        launched,
        clipboard_ok,
        copied_text,
        pid_exited,
        baseline_ms: started.elapsed().as_secs_f64() * 1000.0,
        message,
    }
}

fn spawn_taskmgr() -> bool {
    std::process::Command::new("taskmgr.exe").spawn().is_ok()
}

/// UIA 自动选中结果（可选增强）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiaOutcome {
    Selected { matched: String, elapsed_ms: u64 },
    ScrolledIntoView { matched: String, elapsed_ms: u64 },
    NoRows { elapsed_ms: u64 },
    NotFound { elapsed_ms: u64 },
    Unavailable { reason: String, elapsed_ms: u64 },
    Timeout { elapsed_ms: u64 },
}

impl UiaOutcome {
    pub fn is_success(&self) -> bool {
        matches!(
            self,
            UiaOutcome::Selected { .. } | UiaOutcome::ScrolledIntoView { .. }
        )
    }

    pub fn summary(&self) -> String {
        match self {
            UiaOutcome::Selected {
                matched,
                elapsed_ms,
            } => {
                format!("uia_selected matched={matched} elapsed_ms={elapsed_ms}")
            }
            UiaOutcome::ScrolledIntoView {
                matched,
                elapsed_ms,
            } => {
                format!("uia_scrolled matched={matched} elapsed_ms={elapsed_ms}")
            }
            UiaOutcome::NoRows { elapsed_ms } => format!("uia_no_rows elapsed_ms={elapsed_ms}"),
            UiaOutcome::NotFound { elapsed_ms } => format!("uia_not_found elapsed_ms={elapsed_ms}"),
            UiaOutcome::Unavailable { reason, elapsed_ms } => {
                format!("uia_unavailable reason={reason} elapsed_ms={elapsed_ms}")
            }
            UiaOutcome::Timeout { elapsed_ms } => format!("uia_timeout elapsed_ms={elapsed_ms}"),
        }
    }
}

/// 异步尝试 UIA 选中（不阻塞 UI/采集线程）。超时 1.8 秒（含等待任务管理器窗口出现）。
pub fn spawn_uia_select(
    taskmgr_hwnd: Option<isize>,
    process_name: String,
    display_name: Option<String>,
) -> Receiver<UiaOutcome> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("apptime-uia".to_string())
        .spawn(move || {
            let outcome =
                uia_select_with_timeout(taskmgr_hwnd, &process_name, display_name.as_deref());
            let _ = tx.send(outcome);
        })
        .ok();
    rx
}

fn uia_select_with_timeout(
    taskmgr_hwnd: Option<isize>,
    process_name: &str,
    display_name: Option<&str>,
) -> UiaOutcome {
    let started = Instant::now();
    let deadline = started + Duration::from_millis(1800);
    let elapsed = || started.elapsed().as_millis() as u64;

    // 等待任务管理器窗口就绪（刚启动时可能尚未创建）
    let mut hwnd = taskmgr_hwnd;
    if hwnd.is_none() {
        while Instant::now() < deadline {
            if let Some(h) = find_taskmgr_window() {
                hwnd = Some(h);
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    let Some(hwnd) = hwnd else {
        return UiaOutcome::Unavailable {
            reason: "taskmgr_window_not_found".to_string(),
            elapsed_ms: elapsed(),
        };
    };

    match uia_select_impl(hwnd, process_name, display_name, deadline, &started) {
        Ok(Some((matched, selected))) => {
            if selected {
                UiaOutcome::Selected {
                    matched,
                    elapsed_ms: elapsed(),
                }
            } else {
                UiaOutcome::ScrolledIntoView {
                    matched,
                    elapsed_ms: elapsed(),
                }
            }
        }
        Ok(None) => UiaOutcome::NotFound {
            elapsed_ms: elapsed(),
        },
        Err(reason) => {
            if Instant::now() >= deadline {
                UiaOutcome::Timeout {
                    elapsed_ms: elapsed(),
                }
            } else {
                UiaOutcome::Unavailable {
                    reason,
                    elapsed_ms: elapsed(),
                }
            }
        }
    }
}

#[cfg(windows)]
fn uia_select_impl(
    hwnd: isize,
    process_name: &str,
    display_name: Option<&str>,
    deadline: Instant,
    started: &Instant,
) -> Result<Option<(String, bool)>, String> {
    use windows::core::VARIANT;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationScrollItemPattern,
        IUIAutomationSelectionItemPattern, TreeScope_Descendants, UIA_ControlTypePropertyId,
        UIA_DataItemControlTypeId, UIA_ListItemControlTypeId, UIA_ScrollItemPatternId,
        UIA_SelectionItemPatternId,
    };

    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
    let result = (|| -> Result<Option<(String, bool)>, String> {
        let uia: IUIAutomation = unsafe {
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("cocreate_failed:{e}"))?
        };
        let root: IUIAutomationElement = unsafe {
            let tm_hwnd = windows::Win32::Foundation::HWND(hwnd as *mut core::ffi::c_void);
            uia.ElementFromHandle(tm_hwnd)
                .map_err(|e| format!("element_from_handle:{e}"))?
        };

        let mut matches: Vec<(String, IUIAutomationElement)> = Vec::new();
        for ct in [UIA_ListItemControlTypeId, UIA_DataItemControlTypeId] {
            if Instant::now() >= deadline {
                return Err("timeout".to_string());
            }
            let cond = match unsafe {
                let variant = VARIANT::from(ct.0);
                uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &variant)
            } {
                Ok(c) => c,
                Err(e) => return Err(format!("create_condition:{e}")),
            };
            let arr = match unsafe { root.FindAll(TreeScope_Descendants, &cond) } {
                Ok(a) => a,
                Err(e) => return Err(format!("find_all:{e}")),
            };
            let len = unsafe { arr.Length().unwrap_or(0) };
            for i in 0..len {
                if Instant::now() >= deadline {
                    return Err("timeout".to_string());
                }
                let Ok(el) = (unsafe { arr.GetElement(i) }) else {
                    continue;
                };
                let Ok(name) = (unsafe { el.CurrentName() }) else {
                    continue;
                };
                let name_s = name.to_string();
                if element_matches(&name_s, process_name, display_name) {
                    matches.push((name_s, el));
                    break;
                }
            }
            if !matches.is_empty() {
                break;
            }
        }
        if Instant::now() >= deadline {
            return Err("timeout".to_string());
        }
        let Some((matched, el)) = matches.into_iter().next() else {
            return Ok(None);
        };

        // 优先选中；拿不到 SelectionItemPattern 时尝试滚动到可见
        if let Ok(pattern) = unsafe {
            el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
        } {
            if unsafe { pattern.Select() }.is_ok() {
                return Ok(Some((matched, true)));
            }
        }
        if let Ok(pattern) = unsafe {
            el.GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId)
        } {
            if unsafe { pattern.ScrollIntoView() }.is_ok() {
                return Ok(Some((matched, false)));
            }
        }
        Ok(Some((matched, false)))
    })();
    if com_ok {
        unsafe {
            CoUninitialize();
        }
    }
    let _ = started;
    result
}

#[cfg(not(windows))]
fn uia_select_impl(
    _hwnd: isize,
    _process_name: &str,
    _display_name: Option<&str>,
    _deadline: Instant,
    _started: &Instant,
) -> Result<Option<(String, bool)>, String> {
    Err("not_windows".to_string())
}

/// 判断 UIA 元素名是否匹配目标任务（显示名/进程名，忽略大小写与 `.exe` 后缀）。
fn element_matches(element_name: &str, process_name: &str, display_name: Option<&str>) -> bool {
    let el = element_name.trim().to_lowercase();
    if el.is_empty() {
        return false;
    }
    let pn = process_name.trim().to_lowercase();
    let pn_stem = pn.strip_suffix(".exe").unwrap_or(&pn);
    if !pn.is_empty()
        && (el == pn || el.contains(&pn) || (pn_stem.len() >= 2 && el.contains(pn_stem)))
    {
        return true;
    }
    if let Some(dn) = display_name {
        let d = dn.trim().to_lowercase();
        if d.len() >= 2 && (el == d || el.contains(&d)) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn element_name_matching() {
        assert!(element_matches("chrome.exe", "chrome.exe", None));
        assert!(element_matches(
            "Google Chrome",
            "chrome.exe",
            Some("Google Chrome")
        ));
        assert!(element_matches(
            "Visual Studio Code (6)",
            "Code.exe",
            Some("Visual Studio Code")
        ));
        assert!(!element_matches(
            "任务管理器",
            "chrome.exe",
            Some("Google Chrome")
        ));
        assert!(!element_matches("", "chrome.exe", None));
        assert!(element_matches("a.exe", "a.exe", None));
    }

    #[test]
    fn uia_outcome_helpers() {
        let s = UiaOutcome::Selected {
            matched: "chrome.exe".into(),
            elapsed_ms: 12,
        };
        assert!(s.is_success());
        assert!(s.summary().contains("uia_selected"));
        let t = UiaOutcome::Timeout { elapsed_ms: 1800 };
        assert!(!t.is_success());
        assert!(t.summary().contains("uia_timeout"));
    }

    #[test]
    fn process_is_running_self_and_invalid() {
        assert!(process_is_running(std::process::id()));
        assert!(!process_is_running(0));
        // 不存在的 PID 通常 OpenProcess 失败
        assert!(!process_is_running(0xFFFF_FF00));
    }
}
