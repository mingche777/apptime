//! 首次运行隐私与数据说明页（对应方案 1.3 / F12）。
//!
//! 独立于主界面：首次运行（配置文件不存在且非 `--autostart`）时在采集线程启动前弹出，
//! 用户点击"我知道了，开始记录"后才开始计时；直接关闭窗口则不启动计时。
//! 说明文本使用只读多行 EDIT 控件承载，原生支持滚动条/键盘滚动，便于长文本阅读。

use std::sync::atomic::{AtomicBool, Ordering};

use super::win32::*;

const ID_ACK: usize = 1;
const BN_CLICKED: u16 = 0;
const ES_READONLY: u32 = 0x0800;
const WM_CTLCOLORSTATIC: u32 = 0x0138;

static ACKED: AtomicBool = AtomicBool::new(false);

const PRIVACY_TEXT: &str = "欢迎使用「应用使用时间」（AppTime）\n\n\
一、记录什么\n\
  • 正在运行的用户应用与后台进程的进程名、分组、开始/结束时间段与运行时长；\n\
  • 前台窗口所属进程仅用于展示“当前前台进程”；\n\
  • 主列表展示所需的进程 CPU/内存指标。\n\n\
二、不记录什么\n\
  • 不读取窗口标题、网址、页面内容或文档名；\n\
  • 不记录键鼠输入内容，不截屏，不读取剪贴板；\n\
  • 默认不把可执行文件完整路径写入数据库；\n\
  • 默认不联网、不更新检查，所有数据仅保存在本机数据目录（%LOCALAPPDATA%\\AppTimeTracker\\）。\n\n\
三、统计口径\n\
  • 按 Windows 任务管理器的进程口径归并；同名进程（如多个 chrome.exe）合并为一行；\n\
  • 运行即计入：进程只要在运行就累计时长，多个进程同时运行各自累计（同一时段可重叠，合计可能大于实际经过时间）；\n\
  • 无键鼠输入（空闲）仍照常计入；媒体播放状态仅用于界面展示，不影响时长归属；\n\
  • Windows 系统进程（任务管理器“Windows 进程”分组，如 System、svchost、csrss、dwm）不计入也不在列表显示；\n\
  • 锁屏、休眠、注销/关机与手动暂停期间不计时；本工具自身不计时。\n\n\
四、你的控制权\n\
  • 托盘菜单或桌面小组件右键可随时暂停/继续记录、退出；\n\
  • 可在设置中隐藏桌面小组件、导出 CSV 或清空全部数据，可编辑 config.toml 排除进程；\n\
  • 不安装后台服务/驱动，退出后不残留自启进程。\n\n\
点击下方「我知道了，开始记录」后开始计时。";

const CLASS_FIRST_RUN: &str = "AppTimeFirstRun";

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = rect(0, 0, 0, 0);
            GetClientRect(hwnd, &mut rc);
            fill_rect(hdc, &rc, rgb(255, 255, 255));
            EndPaint(hwnd, &ps);
            0
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            let hdc = wparam as HDC;
            SetTextColor(hdc, rgb(31, 41, 55));
            SetBkColor(hdc, rgb(255, 255, 255));
            GetStockObject(WHITE_BRUSH as i32) as LRESULT
        }
        WM_COMMAND => {
            let id = wparam & 0xFFFF;
            let code = ((wparam >> 16) & 0xFFFF) as u16;
            if id == ID_ACK && code == BN_CLICKED {
                ACKED.store(true, Ordering::SeqCst);
                DestroyWindow(hwnd);
            }
            0
        }
        WM_KEYDOWN => {
            let vk = wparam as u32;
            if vk == VK_RETURN || vk == VK_ESCAPE {
                ACKED.store(true, Ordering::SeqCst);
                DestroyWindow(hwnd);
            }
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 显示首次运行隐私说明页；返回 true 表示用户点击了"我知道了"（开始计时），false 表示关闭退出。
pub fn show_privacy_page() -> bool {
    ACKED.store(false, Ordering::SeqCst);
    unsafe {
        SetProcessDPIAware();
    }
    let dpi = system_dpi();
    let cursor = unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW as *const u16) };
    let cls = wide(CLASS_FIRST_RUN);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(wndproc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance(),
        hIcon: std::ptr::null_mut(),
        hCursor: cursor,
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: cls.as_ptr(),
        hIconSm: std::ptr::null_mut(),
    };
    unsafe {
        RegisterClassExW(&wc);
    }
    // 类名缓冲需活到进程结束（RegisterClassExW 不复制字符串）
    std::mem::forget(cls);

    let style = WS_OVERLAPPEDWINDOW & !(0x0001_0000 | 0x0002_0000); // 不可最大化/最小化
    let mut rc = rect(0, 0, scale_px(760, dpi), scale_px(560, dpi));
    unsafe {
        AdjustWindowRectEx(&mut rc, style, 0, 0);
    }
    let win_w = rect_w(&rc);
    let win_h = rect_h(&rc);
    let mut work = rect(0, 0, 1920, 1080);
    unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            &mut work as *mut RECT as *mut core::ffi::c_void,
            0,
        );
    }
    let x = work.left + ((rect_w(&work) - win_w) / 2).max(0);
    let y = work.top + ((rect_h(&work) - win_h) / 2).max(0);
    let title = wide("首次运行 · 应用使用时间 隐私与数据说明");
    let cls_w = wide(CLASS_FIRST_RUN);
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            cls_w.as_ptr(),
            title.as_ptr(),
            style | WS_CLIPCHILDREN,
            x,
            y,
            win_w,
            win_h,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance(),
            std::ptr::null_mut(),
        )
    };
    if hwnd.is_null() {
        return false;
    }

    let font_ui = create_font(scale_px(14, dpi), 400, "Microsoft YaHei UI");
    let font_bold = create_font(scale_px(14, dpi), 700, "Microsoft YaHei UI");

    let edit_cls = wide("EDIT");
    let pad = scale_px(18, dpi);
    let btn_h = scale_px(34, dpi);
    let btn_w = scale_px(190, dpi);
    let mut client = rect(0, 0, 0, 0);
    unsafe {
        GetClientRect(hwnd, &mut client);
    }
    let edit_w = rect_w(&client) - pad * 2;
    let edit_h = rect_h(&client) - pad * 3 - btn_h;
    let edit = unsafe {
        CreateWindowExW(
            0,
            edit_cls.as_ptr(),
            std::ptr::null(),
            WS_CHILD
                | WS_VISIBLE
                | WS_VSCROLL
                | ES_MULTILINE
                | ES_AUTOVSCROLL
                | ES_READONLY
                | ES_WANTRETURN,
            pad,
            pad,
            edit_w.max(100),
            edit_h.max(100),
            hwnd,
            200usize as HMENU,
            hinstance(),
            std::ptr::null_mut(),
        )
    };
    if !edit.is_null() {
        unsafe {
            SendMessageW(edit, WM_SETFONT, font_ui as usize, 1);
        }
        // 多行 EDIT 控件用 CRLF 才会换行显示
        let txt = wide(&PRIVACY_TEXT.replace('\n', "\r\n"));
        unsafe {
            SendMessageW(edit, WM_SETTEXT, 0, txt.as_ptr() as LPARAM);
        }
    }
    let btn_cls = wide("BUTTON");
    let btn_txt = wide("我知道了，开始记录");
    let btn = unsafe {
        CreateWindowExW(
            0,
            btn_cls.as_ptr(),
            btn_txt.as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON,
            rect_w(&client) - pad - btn_w,
            rect_h(&client) - pad - btn_h,
            btn_w,
            btn_h,
            hwnd,
            ID_ACK as HMENU,
            hinstance(),
            std::ptr::null_mut(),
        )
    };
    if !btn.is_null() {
        unsafe {
            SendMessageW(btn, WM_SETFONT, font_bold as usize, 1);
            SetFocus(btn);
        }
    }

    unsafe {
        ShowWindow(hwnd, SW_SHOWNORMAL);
        SetForegroundWindow(hwnd);
        let mut msg = MSG::default();
        loop {
            let ret = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
            if ret <= 0 {
                break;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if !font_ui.is_null() {
            DeleteObject(font_ui as HGDIOBJ);
        }
        if !font_bold.is_null() {
            DeleteObject(font_bold as HGDIOBJ);
        }
    }
    ACKED.load(Ordering::SeqCst)
}
