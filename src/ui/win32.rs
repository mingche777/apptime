//! 原生 Win32 / GDI 声明与轻量绘图工具（仅实现 UI 所需 API，避免引入重型 GUI 运行时）。
//!
//! 采用原生窗口 + GDI 自绘的原因：常驻 RSS 目标 ≤20 MB（硬上限 30 MB），egui/eframe 等
//! 立即模式 GUI 会额外引入渲染后端与较大常驻开销；自绘进程列表与小组件资源占用最低。

#![allow(non_snake_case, dead_code, clippy::not_unsafe_ptr_arg_deref)]

use core::ffi::c_void;

pub use crate::platform::windows::ffi::{BOOL, HANDLE, HWND, LPARAM, RECT};

pub type HINSTANCE = *mut c_void;
pub type HICON = *mut c_void;
pub type HCURSOR = *mut c_void;
pub type HBRUSH = *mut c_void;
pub type HFONT = *mut c_void;
pub type HMENU = *mut c_void;
pub type HDC = *mut c_void;
pub type HBITMAP = *mut c_void;
pub type HGDIOBJ = *mut c_void;
pub type HIMAGELIST = *mut c_void;
pub type WPARAM = usize;
pub type LRESULT = isize;
pub type COLORREF = u32;

pub type WNDPROC = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

// ---------- 常用常量 ----------

pub const CS_DBLCLKS: u32 = 0x0000_0008;
pub const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
pub const WS_POPUP: u32 = 0x8000_0000;
pub const WS_CHILD: u32 = 0x4000_0000;
pub const WS_VISIBLE: u32 = 0x1000_0000;
pub const WS_CLIPCHILDREN: u32 = 0x0200_0000;
pub const WS_CLIPSIBLINGS: u32 = 0x0400_0000;
pub const WS_BORDER: u32 = 0x0080_0000;
pub const WS_VSCROLL: u32 = 0x0020_0000;
pub const WS_TABSTOP: u32 = 0x0001_0000;

pub const WS_EX_TOPMOST: u32 = 0x0000_0008;
pub const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
pub const WS_EX_APPWINDOW: u32 = 0x0004_0000;
pub const WS_EX_LAYERED: u32 = 0x0008_0000;
pub const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
pub const WS_EX_TRANSPARENT: u32 = 0x0000_0020;

pub const ES_LEFT: u32 = 0x0000;
pub const ES_AUTOHSCROLL: u32 = 0x0080;
pub const ES_MULTILINE: u32 = 0x0004;
pub const ES_AUTOVSCROLL: u32 = 0x0040;
pub const ES_WANTRETURN: u32 = 0x1000;

pub const BS_PUSHBUTTON: u32 = 0x0000_0000;
pub const BS_AUTOCHECKBOX: u32 = 0x0000_0003;
pub const BS_DEFPUSHBUTTON: u32 = 0x0000_0001;

pub const SW_HIDE: i32 = 0;
pub const SW_SHOWNORMAL: i32 = 1;
pub const SW_SHOW: i32 = 5;
pub const SW_RESTORE: i32 = 9;
pub const SW_SHOWNOACTIVATE: i32 = 4;

pub const HWND_TOPMOST: HWND = (-1isize) as HWND;
pub const HWND_NOTOPMOST: HWND = (-2isize) as HWND;
pub const HWND_TOP: HWND = 0 as HWND;

pub const SWP_NOSIZE: u32 = 0x0001;
pub const SWP_NOMOVE: u32 = 0x0002;
pub const SWP_NOZORDER: u32 = 0x0004;
pub const SWP_NOACTIVATE: u32 = 0x0010;
pub const SWP_FRAMECHANGED: u32 = 0x0020;
pub const SWP_SHOWWINDOW: u32 = 0x0040;
pub const SWP_NOOWNERZORDER: u32 = 0x0200;

pub const WM_CREATE: u32 = 0x0001;
pub const WM_DESTROY: u32 = 0x0002;
pub const WM_MOVE: u32 = 0x0003;
pub const WM_SIZE: u32 = 0x0005;
pub const WM_ACTIVATE: u32 = 0x0006;
pub const WM_SETFOCUS: u32 = 0x0007;
pub const WM_KILLFOCUS: u32 = 0x0008;
pub const WM_SETTEXT: u32 = 0x000C;
pub const WM_GETTEXT: u32 = 0x000D;
pub const WM_GETTEXTLENGTH: u32 = 0x000E;
pub const WM_PAINT: u32 = 0x000F;
pub const WM_CLOSE: u32 = 0x0010;
pub const WM_QUIT: u32 = 0x0012;
pub const WM_ERASEBKGND: u32 = 0x0014;
pub const WM_SHOWWINDOW: u32 = 0x0018;
pub const WM_QUERYENDSESSION: u32 = 0x0011;
pub const WM_ENDSESSION: u32 = 0x0016;
pub const WM_COMMAND: u32 = 0x0111;
pub const WM_TIMER: u32 = 0x0113;
pub const WM_SETFONT: u32 = 0x0030;
pub const WM_KEYDOWN: u32 = 0x0100;
pub const WM_CHAR: u32 = 0x0102;
pub const WM_CTLCOLOREDIT: u32 = 0x0133;
pub const WM_MOUSEMOVE: u32 = 0x0200;
pub const WM_LBUTTONDOWN: u32 = 0x0201;
pub const WM_LBUTTONUP: u32 = 0x0202;
pub const WM_LBUTTONDBLCLK: u32 = 0x0203;
pub const WM_RBUTTONDOWN: u32 = 0x0204;
pub const WM_RBUTTONUP: u32 = 0x0205;
pub const WM_MOUSEWHEEL: u32 = 0x020A;
pub const WM_MOUSEACTIVATE: u32 = 0x0021;
pub const WM_SETCURSOR: u32 = 0x0020;
pub const WM_CAPTURECHANGED: u32 = 0x0215;
pub const WM_CONTEXTMENU: u32 = 0x007B;
pub const WM_NULL: u32 = 0x0000;
pub const WM_APP: u32 = 0x8000;

pub const MA_NOACTIVATE: isize = 3;
pub const HTCLIENT: u32 = 1;

pub const IDC_SIZENWSE: usize = 32642;
pub const IDC_SIZENESW: usize = 32643;
pub const IDC_SIZEWE: usize = 32644;
pub const IDC_SIZENS: usize = 32645;

pub const EN_CHANGE: u16 = 0x0300;
pub const EN_SETFOCUS: u16 = 0x0100;
pub const EN_KILLFOCUS: u16 = 0x0200;

pub const NIM_ADD: u32 = 0;
pub const NIM_MODIFY: u32 = 1;
pub const NIM_DELETE: u32 = 2;
pub const NIF_MESSAGE: u32 = 0x0001;
pub const NIF_ICON: u32 = 0x0002;
pub const NIF_TIP: u32 = 0x0004;

pub const MF_STRING: u32 = 0x0000;
pub const MF_GRAYED: u32 = 0x0001;
pub const MF_DISABLED: u32 = 0x0002;
pub const MF_CHECKED: u32 = 0x0008;
pub const MF_SEPARATOR: u32 = 0x0800;
pub const TPM_LEFTALIGN: u32 = 0x0000;
pub const TPM_RIGHTBUTTON: u32 = 0x0002;
pub const TPM_RETURNCMD: u32 = 0x0100;

pub const DT_LEFT: u32 = 0x0000;
pub const DT_CENTER: u32 = 0x0001;
pub const DT_RIGHT: u32 = 0x0002;
pub const DT_VCENTER: u32 = 0x0004;
pub const DT_SINGLELINE: u32 = 0x0020;
pub const DT_NOPREFIX: u32 = 0x0800;
pub const DT_END_ELLIPSIS: u32 = 0x8000;
pub const DT_WORDBREAK: u32 = 0x0010;
pub const DT_CALCRECT: u32 = 0x0400;

pub const TRANSPARENT: i32 = 1;
pub const OPAQUE: i32 = 2;

pub const SRCCOPY: u32 = 0x00CC_0020;
pub const DIB_RGB_COLORS: u32 = 0;

pub const SM_CXSCREEN: i32 = 0;
pub const SM_CYSCREEN: i32 = 1;
pub const SM_CXVSCROLL: i32 = 2;
pub const SM_CXICON: i32 = 11;
pub const SM_CYICON: i32 = 12;
pub const SM_CXSMICON: i32 = 49;
pub const SM_CYSMICON: i32 = 50;

pub const SPI_GETWORKAREA: u32 = 0x0030;
pub const LWA_ALPHA: u32 = 0x0002;

pub const GWL_STYLE: i32 = -16;
pub const GWL_EXSTYLE: i32 = -20;
pub const GWLP_USERDATA: i32 = -21;
pub const GWLP_WNDPROC: i32 = -4;

pub const IDC_ARROW: usize = 32512;
pub const IDC_HAND: usize = 32649;
pub const WHITE_BRUSH: usize = 0;
pub const LTGRAY_BRUSH: usize = 1;
pub const NULL_PEN: usize = 8;
pub const NULL_BRUSH: usize = 5;

pub const LOGPIXELSX: i32 = 88;
pub const LOGPIXELSY: i32 = 90;

pub const SMTO_ABORTIFHUNG: u32 = 0x0002;

pub const VK_RETURN: u32 = 0x0D;
pub const VK_ESCAPE: u32 = 0x1B;

pub const MB_OK: u32 = 0x0000_0000;
pub const MB_YESNO: u32 = 0x0000_0004;
pub const MB_ICONWARNING: u32 = 0x0000_0030;
pub const MB_ICONINFORMATION: u32 = 0x0000_0040;
pub const IDYES: i32 = 6;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct POINT {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SIZE {
    pub cx: i32,
    pub cy: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct GUID {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

#[repr(C)]
pub struct WNDCLASSEXW {
    pub cbSize: u32,
    pub style: u32,
    pub lpfnWndProc: Option<WNDPROC>,
    pub cbClsExtra: i32,
    pub cbWndExtra: i32,
    pub hInstance: HINSTANCE,
    pub hIcon: HICON,
    pub hCursor: HCURSOR,
    pub hbrBackground: HBRUSH,
    pub lpszMenuName: *const u16,
    pub lpszClassName: *const u16,
    pub hIconSm: HICON,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PAINTSTRUCT {
    pub hdc: HDC,
    pub fErase: BOOL,
    pub rcPaint: RECT,
    pub fRestore: BOOL,
    pub fIncUpdate: BOOL,
    pub rgbReserved: [u8; 32],
}

impl Default for PAINTSTRUCT {
    fn default() -> Self {
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MSG {
    pub hwnd: HWND,
    pub message: u32,
    pub wParam: WPARAM,
    pub lParam: LPARAM,
    pub time: u32,
    pub pt: POINT,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NOTIFYICONDATAW {
    pub cbSize: u32,
    pub hWnd: HWND,
    pub uID: u32,
    pub uFlags: u32,
    pub uCallbackMessage: u32,
    pub hIcon: HICON,
    pub szTip: [u16; 128],
    pub dwState: u32,
    pub dwStateMask: u32,
    pub szInfo: [u16; 256],
    pub uVersion: u32,
    pub szInfoTitle: [u16; 64],
    pub dwInfoFlags: u32,
    pub guidItem: GUID,
    pub hBalloonIcon: HICON,
}

impl Default for NOTIFYICONDATAW {
    fn default() -> Self {
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ICONINFO {
    pub fIcon: BOOL,
    pub xHotspot: u32,
    pub yHotspot: u32,
    pub hbmMask: HBITMAP,
    pub hbmColor: HBITMAP,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct BITMAPINFOHEADER {
    pub biSize: u32,
    pub biWidth: i32,
    pub biHeight: i32,
    pub biPlanes: u16,
    pub biBitCount: u16,
    pub biCompression: u32,
    pub biSizeImage: u32,
    pub biXPelsPerMeter: i32,
    pub biYPelsPerMeter: i32,
    pub biClrUsed: u32,
    pub biClrImportant: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct BITMAPINFO {
    pub bmiHeader: BITMAPINFOHEADER,
    pub bmiColors: [u32; 1],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DRAWITEMSTRUCT {
    pub CtlType: u32,
    pub CtlID: u32,
    pub itemID: u32,
    pub itemAction: u32,
    pub itemState: u32,
    pub hwndItem: HWND,
    pub hDC: HDC,
    pub rcItem: RECT,
    pub itemData: usize,
}

#[link(name = "user32")]
extern "system" {
    pub fn RegisterClassExW(lpWndClass: *const WNDCLASSEXW) -> u16;
    pub fn UnregisterClassW(lpClassName: *const u16, hInstance: HINSTANCE) -> BOOL;
    pub fn CreateWindowExW(
        dwExStyle: u32,
        lpClassName: *const u16,
        lpWindowName: *const u16,
        dwStyle: u32,
        X: i32,
        Y: i32,
        nWidth: i32,
        nHeight: i32,
        hWndParent: HWND,
        hMenu: HMENU,
        hInstance: HINSTANCE,
        lpParam: *mut c_void,
    ) -> HWND;
    pub fn DestroyWindow(hWnd: HWND) -> BOOL;
    pub fn DefWindowProcW(hWnd: HWND, Msg: u32, wParam: WPARAM, lParam: LPARAM) -> LRESULT;
    pub fn ShowWindow(hWnd: HWND, nCmdShow: i32) -> BOOL;
    pub fn UpdateWindow(hWnd: HWND) -> BOOL;
    pub fn SetWindowPos(
        hWnd: HWND,
        hWndInsertAfter: HWND,
        X: i32,
        Y: i32,
        cx: i32,
        cy: i32,
        uFlags: u32,
    ) -> BOOL;
    pub fn MoveWindow(
        hWnd: HWND,
        X: i32,
        Y: i32,
        nWidth: i32,
        nHeight: i32,
        bRepaint: BOOL,
    ) -> BOOL;
    pub fn GetClientRect(hWnd: HWND, lpRect: *mut RECT) -> BOOL;
    pub fn GetWindowRect(hWnd: HWND, lpRect: *mut RECT) -> BOOL;
    pub fn InvalidateRect(hWnd: HWND, lpRect: *const RECT, bErase: BOOL) -> BOOL;
    pub fn SetFocus(hWnd: HWND) -> HWND;
    pub fn GetFocus() -> HWND;
    pub fn BeginPaint(hWnd: HWND, lpPaint: *mut PAINTSTRUCT) -> HDC;
    pub fn EndPaint(hWnd: HWND, lpPaint: *const PAINTSTRUCT) -> BOOL;
    pub fn GetDC(hWnd: HWND) -> HDC;
    pub fn ReleaseDC(hWnd: HWND, hDC: HDC) -> i32;
    pub fn GetSystemMetrics(nIndex: i32) -> i32;
    pub fn GetCursorPos(lpPoint: *mut POINT) -> BOOL;
    pub fn ScreenToClient(hWnd: HWND, lpPoint: *mut POINT) -> BOOL;
    pub fn ClientToScreen(hWnd: HWND, lpPoint: *mut POINT) -> BOOL;
    pub fn SetCapture(hWnd: HWND) -> HWND;
    pub fn ReleaseCapture() -> BOOL;
    pub fn GetCapture() -> HWND;
    pub fn GetWindowLongPtrW(hWnd: HWND, nIndex: i32) -> isize;
    pub fn SetWindowLongPtrW(hWnd: HWND, nIndex: i32, dwNewLong: isize) -> isize;
    pub fn GetWindowLongW(hWnd: HWND, nIndex: i32) -> i32;
    pub fn SetWindowLongW(hWnd: HWND, nIndex: i32, dwNewLong: i32) -> i32;
    pub fn GetMessageW(lpMsg: *mut MSG, hWnd: HWND, wMsgFilterMin: u32, wMsgFilterMax: u32)
        -> BOOL;
    pub fn TranslateMessage(lpMsg: *const MSG) -> BOOL;
    pub fn DispatchMessageW(lpMsg: *const MSG) -> LRESULT;
    pub fn PostQuitMessage(nExitCode: i32);
    pub fn PostMessageW(hWnd: HWND, Msg: u32, wParam: WPARAM, lParam: LPARAM) -> BOOL;
    pub fn SendMessageW(hWnd: HWND, Msg: u32, wParam: WPARAM, lParam: LPARAM) -> LRESULT;
    pub fn SendMessageTimeoutW(
        hWnd: HWND,
        Msg: u32,
        wParam: WPARAM,
        lParam: LPARAM,
        fuFlags: u32,
        uTimeout: u32,
        lpdwResult: *mut usize,
    ) -> LRESULT;
    pub fn SetTimer(
        hWnd: HWND,
        nIDEvent: usize,
        uElapse: u32,
        lpTimerFunc: Option<WNDPROC>,
    ) -> usize;
    pub fn KillTimer(hWnd: HWND, uIDEvent: usize) -> BOOL;
    pub fn LoadCursorW(hInstance: HINSTANCE, lpCursorName: *const u16) -> HCURSOR;
    pub fn SetForegroundWindow(hWnd: HWND) -> BOOL;
    pub fn GetForegroundWindow() -> HWND;
    pub fn CreatePopupMenu() -> HMENU;
    pub fn AppendMenuW(hMenu: HMENU, uFlags: u32, uIDNewItem: usize, lpNewItem: *const u16)
        -> BOOL;
    pub fn DestroyMenu(hMenu: HMENU) -> BOOL;
    pub fn TrackPopupMenu(
        hMenu: HMENU,
        uFlags: u32,
        x: i32,
        y: i32,
        nReserved: i32,
        hWnd: HWND,
        prcRect: *const RECT,
    ) -> BOOL;
    pub fn GetWindowTextW(hWnd: HWND, lpString: *mut u16, nMaxCount: i32) -> i32;
    pub fn GetWindowTextLengthW(hWnd: HWND) -> i32;
    pub fn SetWindowTextW(hWnd: HWND, lpString: *const u16) -> BOOL;
    pub fn AdjustWindowRectEx(lpRect: *mut RECT, dwStyle: u32, bMenu: BOOL, dwExStyle: u32)
        -> BOOL;
    pub fn SetProcessDPIAware() -> BOOL;
    pub fn SystemParametersInfoW(
        uAction: u32,
        uiParam: u32,
        pvParam: *mut c_void,
        fWinIni: u32,
    ) -> BOOL;
    pub fn FindWindowW(lpClassName: *const u16, lpWindowName: *const u16) -> HWND;
    pub fn FindWindowExW(
        hWndParent: HWND,
        hWndChildAfter: HWND,
        lpszClass: *const u16,
        lpszWindow: *const u16,
    ) -> HWND;
    pub fn IsWindow(hWnd: HWND) -> BOOL;
    pub fn IsWindowVisible(hWnd: HWND) -> BOOL;
    pub fn GetAncestor(hWnd: HWND, gaFlags: u32) -> HWND;
    pub fn GetClassNameW(hWnd: HWND, lpClassName: *mut u16, nMaxCount: i32) -> i32;
    pub fn SetParent(hWndChild: HWND, hWndNewParent: HWND) -> HWND;
    pub fn GetParent(hWnd: HWND) -> HWND;
    pub fn SetLayeredWindowAttributes(
        hWnd: HWND,
        crKey: COLORREF,
        bAlpha: u8,
        dwFlags: u32,
    ) -> BOOL;
    pub fn SetCursor(hCursor: HCURSOR) -> HCURSOR;
    pub fn MessageBoxW(hWnd: HWND, lpText: *const u16, lpCaption: *const u16, uType: u32) -> i32;
    pub fn EnableWindow(hWnd: HWND, bEnable: BOOL) -> BOOL;
    pub fn GetKeyState(nVirtKey: i32) -> i16;
}

#[link(name = "gdi32")]
extern "system" {
    pub fn CreateCompatibleDC(hdc: HDC) -> HDC;
    pub fn CreateCompatibleBitmap(hdc: HDC, cx: i32, cy: i32) -> HBITMAP;
    pub fn CreateBitmap(
        nWidth: i32,
        nHeight: i32,
        nPlanes: u32,
        nBitCount: u32,
        lpBits: *const c_void,
    ) -> HBITMAP;
    pub fn CreateDIBSection(
        hdc: HDC,
        pbmi: *const BITMAPINFO,
        usage: u32,
        ppvBits: *mut *mut c_void,
        hSection: HANDLE,
        offset: u32,
    ) -> HBITMAP;
    pub fn SelectObject(hdc: HDC, h: HGDIOBJ) -> HGDIOBJ;
    pub fn DeleteDC(hdc: HDC) -> BOOL;
    pub fn DeleteObject(h: HGDIOBJ) -> BOOL;
    pub fn BitBlt(
        hdc: HDC,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        hdcSrc: HDC,
        x1: i32,
        y1: i32,
        rop: u32,
    ) -> BOOL;
    pub fn CreateSolidBrush(color: COLORREF) -> HBRUSH;
    pub fn CreatePen(style: i32, width: i32, color: COLORREF) -> HGDIOBJ;
    pub fn CreateFontW(
        cHeight: i32,
        cWidth: i32,
        cEscapement: i32,
        cOrientation: i32,
        cWeight: i32,
        bItalic: u32,
        bUnderline: u32,
        bStrikeOut: u32,
        iCharSet: u32,
        iOutPrecision: u32,
        iClipPrecision: u32,
        iQuality: u32,
        iPitchAndFamily: u32,
        pszFaceName: *const u16,
    ) -> HFONT;
    pub fn SetTextColor(hdc: HDC, color: COLORREF) -> COLORREF;
    pub fn SetBkMode(hdc: HDC, mode: i32) -> i32;
    pub fn SetBkColor(hdc: HDC, color: COLORREF) -> COLORREF;
    pub fn DrawTextW(
        hdc: HDC,
        lpchText: *const u16,
        cchText: i32,
        lprc: *mut RECT,
        format: u32,
    ) -> i32;
    pub fn FillRect(hdc: HDC, lprc: *const RECT, hbr: HBRUSH) -> i32;
    pub fn RoundRect(
        hdc: HDC,
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
        width: i32,
        height: i32,
    ) -> BOOL;
    pub fn Rectangle(hdc: HDC, left: i32, top: i32, right: i32, bottom: i32) -> BOOL;
    pub fn Ellipse(hdc: HDC, left: i32, top: i32, right: i32, bottom: i32) -> BOOL;
    pub fn MoveToEx(hdc: HDC, x: i32, y: i32, lppt: *mut POINT) -> BOOL;
    pub fn LineTo(hdc: HDC, x: i32, y: i32) -> BOOL;
    pub fn Polygon(hdc: HDC, apt: *const POINT, cpt: i32) -> BOOL;
    pub fn GetTextExtentPoint32W(hdc: HDC, lpString: *const u16, c: i32, psizl: *mut SIZE) -> BOOL;
    pub fn GetStockObject(i: i32) -> HGDIOBJ;
    pub fn GetDeviceCaps(hdc: HDC, index: i32) -> i32;
    pub fn SaveDC(hdc: HDC) -> i32;
    pub fn RestoreDC(hdc: HDC, nSavedDC: i32) -> BOOL;
    pub fn IntersectClipRect(hdc: HDC, left: i32, top: i32, right: i32, bottom: i32) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    pub fn Shell_NotifyIconW(dwMessage: u32, lpData: *const NOTIFYICONDATAW) -> BOOL;
}

#[link(name = "kernel32")]
extern "system" {
    pub fn GetModuleHandleW(lpModuleName: *const u16) -> HINSTANCE;
    pub fn GetLastError() -> u32;
    pub fn CreateMutexW(
        lpMutexAttributes: *mut c_void,
        bInitialOwner: BOOL,
        lpName: *const u16,
    ) -> HANDLE;
    pub fn CloseHandle(hObject: HANDLE) -> BOOL;
    pub fn SetLastError(dwErrCode: u32);
    pub fn GetCurrentProcess() -> HANDLE;
    pub fn SetProcessWorkingSetSize(
        hProcess: HANDLE,
        dwMinimumWorkingSetSize: usize,
        dwMaximumWorkingSetSize: usize,
    ) -> BOOL;
}

#[link(name = "user32")]
extern "system" {
    pub fn CreateIconIndirect(piconinfo: *const ICONINFO) -> HICON;
    pub fn DestroyIcon(hIcon: HICON) -> BOOL;
    pub fn DrawIconEx(
        hdc: HDC,
        xLeft: i32,
        yTop: i32,
        hIcon: HICON,
        cxWidth: i32,
        cyWidth: i32,
        istepIfAniCur: u32,
        hbrFlickerFreeDraw: HBRUSH,
        diFlags: u32,
    ) -> BOOL;
}

/// 以指定像素尺寸绘制进程图标（DI_NORMAL = 图标 + 掩码）。
pub fn draw_icon(hdc: HDC, x: i32, y: i32, icon: HICON, size: i32) {
    unsafe {
        DrawIconEx(hdc, x, y, icon, size, size, 0, std::ptr::null_mut(), 3);
    }
}

// ---------- 辅助函数 ----------

/// UTF-16 NUL 结尾宽字符串。
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 把 UTF-16 缓冲（到 NUL 或结尾）转为 String。
pub fn from_wide(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// `0x00BBGGRR`。
pub fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

pub fn hinstance() -> HINSTANCE {
    unsafe { GetModuleHandleW(std::ptr::null()) }
}

/// 系统 DPI（96 = 100%）。
pub fn system_dpi() -> i32 {
    unsafe {
        let dc = GetDC(std::ptr::null_mut());
        if dc.is_null() {
            return 96;
        }
        let dpi = GetDeviceCaps(dc, LOGPIXELSY);
        ReleaseDC(std::ptr::null_mut(), dc);
        if dpi <= 0 {
            96
        } else {
            dpi
        }
    }
}

/// 逻辑像素（按 96dpi 设计）→ 实际像素。
pub fn scale_px(px: i32, dpi: i32) -> i32 {
    ((px as f64) * (dpi as f64) / 96.0).round() as i32
}

pub fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

pub fn rect_w(r: &RECT) -> i32 {
    (r.right - r.left).max(0)
}

pub fn rect_h(r: &RECT) -> i32 {
    (r.bottom - r.top).max(0)
}

use std::cell::RefCell;
use std::collections::HashMap;

thread_local! {
    /// 自绘调色板固定，缓存 GDI 画刷/画笔避免每帧反复 Create/Delete（降低面板打开态 CPU）。
    static GDI_BRUSHES: RefCell<HashMap<COLORREF, HBRUSH>> = RefCell::new(HashMap::new());
    static GDI_PENS: RefCell<HashMap<(COLORREF, i32), HGDIOBJ>> = RefCell::new(HashMap::new());
}

fn cached_brush(color: COLORREF) -> HBRUSH {
    GDI_BRUSHES.with(|cell| {
        let mut map = cell.borrow_mut();
        *map.entry(color)
            .or_insert_with(|| unsafe { CreateSolidBrush(color) })
    })
}

fn cached_pen(color: COLORREF, width: i32) -> HGDIOBJ {
    GDI_PENS.with(|cell| {
        let mut map = cell.borrow_mut();
        *map.entry((color, width))
            .or_insert_with(|| unsafe { CreatePen(0, width, color) })
    })
}

pub fn fill_rect(hdc: HDC, r: &RECT, color: COLORREF) {
    unsafe {
        let brush = cached_brush(color);
        FillRect(hdc, r, brush);
    }
}

pub fn fill_round_rect(hdc: HDC, r: &RECT, radius: i32, fill: COLORREF, border: Option<COLORREF>) {
    unsafe {
        let brush = cached_brush(fill);
        let pen = match border {
            Some(c) => cached_pen(c, 1),
            None => GetStockObject(NULL_PEN as i32) as HGDIOBJ,
        };
        let old_brush = SelectObject(hdc, brush);
        let old_pen = SelectObject(hdc, pen);
        RoundRect(
            hdc,
            r.left,
            r.top,
            r.right,
            r.bottom,
            radius * 2,
            radius * 2,
        );
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
    }
}

/// 单行绘制文本（垂直居中、可省略号）。`align` 用 DT_LEFT/DT_CENTER/DT_RIGHT。
pub fn draw_text(hdc: HDC, text: &str, r: &RECT, color: COLORREF, align: u32, font: HFONT) {
    if text.is_empty() {
        return;
    }
    let w = wide(text);
    unsafe {
        let old = SelectObject(hdc, font as HGDIOBJ);
        SetTextColor(hdc, color);
        SetBkMode(hdc, TRANSPARENT);
        let mut rc = *r;
        DrawTextW(
            hdc,
            w.as_ptr(),
            (w.len() - 1) as i32,
            &mut rc,
            DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS | align,
        );
        SelectObject(hdc, old);
    }
}

/// 多行绘制文本（用于首次运行隐私页/设置说明）。
pub fn draw_text_multiline(hdc: HDC, text: &str, r: &RECT, color: COLORREF, font: HFONT) {
    let w = wide(text);
    unsafe {
        let old = SelectObject(hdc, font as HGDIOBJ);
        SetTextColor(hdc, color);
        SetBkMode(hdc, TRANSPARENT);
        let mut rc = *r;
        DrawTextW(
            hdc,
            w.as_ptr(),
            (w.len() - 1) as i32,
            &mut rc,
            DT_LEFT | DT_WORDBREAK | DT_NOPREFIX,
        );
        SelectObject(hdc, old);
    }
}

pub fn text_width(hdc: HDC, text: &str, font: HFONT) -> i32 {
    let w = wide(text);
    unsafe {
        let old = SelectObject(hdc, font as HGDIOBJ);
        let mut sz = SIZE::default();
        GetTextExtentPoint32W(hdc, w.as_ptr(), (w.len() - 1) as i32, &mut sz);
        SelectObject(hdc, old);
        sz.cx
    }
}

pub fn create_font(height_px: i32, weight: i32, face: &str) -> HFONT {
    let face_w = wide(face);
    unsafe {
        CreateFontW(
            -height_px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            1, // DEFAULT_CHARSET
            0,
            0,
            5, // CLEARTYPE_QUALITY
            0,
            face_w.as_ptr(),
        )
    }
}

/// 绘制圆点状态指示。
pub fn fill_circle(hdc: HDC, cx: i32, cy: i32, radius: i32, color: COLORREF) {
    unsafe {
        let brush = cached_brush(color);
        let old_brush = SelectObject(hdc, brush);
        let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN as i32) as HGDIOBJ);
        Ellipse(hdc, cx - radius, cy - radius, cx + radius, cy + radius);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
    }
}

/// 绘制三角形（排序箭头）。
pub fn fill_triangle(hdc: HDC, cx: i32, cy: i32, size: i32, up: bool, color: COLORREF) {
    let pts = if up {
        [
            POINT {
                x: cx,
                y: cy - size,
            },
            POINT {
                x: cx - size,
                y: cy + size,
            },
            POINT {
                x: cx + size,
                y: cy + size,
            },
        ]
    } else {
        [
            POINT {
                x: cx,
                y: cy + size,
            },
            POINT {
                x: cx - size,
                y: cy - size,
            },
            POINT {
                x: cx + size,
                y: cy - size,
            },
        ]
    };
    unsafe {
        let brush = cached_brush(color);
        let old_brush = SelectObject(hdc, brush);
        let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN as i32) as HGDIOBJ);
        Polygon(hdc, pts.as_ptr(), 3);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
    }
}

/// 双缓冲位图（随窗口大小复用）。
pub struct BackBuffer {
    pub dc: HDC,
    pub bmp: HBITMAP,
    pub old_bmp: HGDIOBJ,
    pub w: i32,
    pub h: i32,
}

impl BackBuffer {
    pub fn new() -> Self {
        Self {
            dc: std::ptr::null_mut(),
            bmp: std::ptr::null_mut(),
            old_bmp: std::ptr::null_mut(),
            w: 0,
            h: 0,
        }
    }

    /// 确保有至少 w×h 的后备缓冲，返回其 DC。
    pub fn ensure(&mut self, ref_hdc: HDC, w: i32, h: i32) -> HDC {
        let w = w.max(1);
        let h = h.max(1);
        if !self.dc.is_null() && self.w >= w && self.h >= h {
            return self.dc;
        }
        self.release();
        unsafe {
            let dc = CreateCompatibleDC(ref_hdc);
            let bmp = CreateCompatibleBitmap(ref_hdc, w, h);
            let old = SelectObject(dc, bmp as HGDIOBJ);
            self.dc = dc;
            self.bmp = bmp;
            self.old_bmp = old;
            self.w = w;
            self.h = h;
        }
        self.dc
    }

    pub fn release(&mut self) {
        if !self.dc.is_null() {
            unsafe {
                if !self.old_bmp.is_null() {
                    SelectObject(self.dc, self.old_bmp);
                }
                if !self.bmp.is_null() {
                    DeleteObject(self.bmp as HGDIOBJ);
                }
                DeleteDC(self.dc);
            }
        }
        self.dc = std::ptr::null_mut();
        self.bmp = std::ptr::null_mut();
        self.old_bmp = std::ptr::null_mut();
        self.w = 0;
        self.h = 0;
    }
}

impl Default for BackBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for BackBuffer {
    fn drop(&mut self) {
        self.release();
    }
}

/// 收缩本进程工作集（把不常用页面换出/释放物理页），用于常驻低内存目标。
pub fn trim_working_set() {
    unsafe {
        let me = GetCurrentProcess();
        let _ = SetProcessWorkingSetSize(me, usize::MAX, usize::MAX);
    }
}

/// 程序化生成应用图标（蓝色圆底 + 白色时钟指针），不依赖外部资源文件。
pub fn create_clock_icon(size: i32) -> HICON {
    let size = size.max(16);
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [0],
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    unsafe {
        let hdc = GetDC(std::ptr::null_mut());
        let color_bmp = CreateDIBSection(
            hdc,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        ReleaseDC(std::ptr::null_mut(), hdc);
        if color_bmp.is_null() || bits.is_null() {
            if !color_bmp.is_null() {
                DeleteObject(color_bmp as HGDIOBJ);
            }
            return std::ptr::null_mut();
        }
        let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, (size * size * 4) as usize);
        let cx = (size as f32 - 1.0) / 2.0;
        let cy = (size as f32 - 1.0) / 2.0;
        let radius = size as f32 * 0.48;
        for y in 0..size {
            for x in 0..size {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let dist = (dx * dx + dy * dy).sqrt();
                let idx = ((y * size + x) * 4) as usize;
                if dist <= radius {
                    // 圆内：蓝色底；指针：白色
                    let mut rgb = (59u8, 130u8, 246u8);
                    // 分针：向上；时针：向右上
                    let hand =
                        (dx.abs() <= size as f32 * 0.055 && dy <= 0.0 && dy >= -radius * 0.62)
                            || ((dx - dy * 0.55).abs() <= size as f32 * 0.045
                                && dx >= 0.0
                                && dy <= 0.0);
                    let center_dot = dist <= radius * 0.13;
                    if hand || center_dot {
                        rgb = (255, 255, 255);
                    }
                    pixels[idx] = rgb.2;
                    pixels[idx + 1] = rgb.1;
                    pixels[idx + 2] = rgb.0;
                    pixels[idx + 3] = 255;
                } else {
                    pixels[idx..idx + 4].fill(0);
                }
            }
        }
        let mask_bmp = CreateBitmap(size, size, 1, 1, std::ptr::null());
        let mut info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&mut info);
        DeleteObject(mask_bmp as HGDIOBJ);
        DeleteObject(color_bmp as HGDIOBJ);
        let _ = &mut bmi;
        icon
    }
}

/// 把字符串复制到固定长度 UTF-16 缓冲（NUL 结尾，超长截断）。
pub fn copy_to_fixed(dst: &mut [u16], src: &str) {
    dst.fill(0);
    let max = dst.len().saturating_sub(1);
    for (i, ch) in src.encode_utf16().take(max).enumerate() {
        dst[i] = ch;
    }
}

/// 弹出右键菜单并返回命令号（0 表示取消）。
pub fn show_popup_menu(hwnd_owner: HWND, items: &[(usize, String, bool)], x: i32, y: i32) -> usize {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return 0;
        }
        for (id, text, enabled) in items {
            if *id == 0 && text.is_empty() {
                AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                continue;
            }
            let flags = if *enabled {
                MF_STRING
            } else {
                MF_STRING | MF_GRAYED
            };
            let w = wide(text);
            AppendMenuW(menu, flags, *id, w.as_ptr());
        }
        SetForegroundWindow(hwnd_owner);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_LEFTALIGN,
            x,
            y,
            0,
            hwnd_owner,
            std::ptr::null(),
        ) as usize;
        PostMessageW(hwnd_owner, WM_NULL, 0, 0);
        DestroyMenu(menu);
        cmd
    }
}

/// 取窗口文本。
pub fn window_text(hwnd: HWND) -> String {
    if hwnd.is_null() {
        return String::new();
    }
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        let mut buf = vec![0u16; (len.max(0) as usize) + 1];
        let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if n <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize])
    }
}
