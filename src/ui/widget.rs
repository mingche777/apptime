//! 桌面常驻小组件（对应方案 5.4 / F16）。
#![allow(clippy::not_unsafe_ptr_arg_deref)]
//!
//! - 无边框、无任务栏图标（`WS_EX_TOOLWINDOW`）、不抢焦点（`WS_EX_NOACTIVATE`）、不在 Alt+Tab；
//! - 两种形态，可在右键菜单/托盘菜单/设置页/`config.toml` 中自由切换（`ui.widget_layer`）：
//!   - `"bottom"`（默认，沉到所有程序最下面）：作为承载桌面图标的宿主窗口（`Progman` 或含
//!     `SHELLDLL_DefView` 的 `WorkerW`）的子窗口，并置于 `SHELLDLL_DefView` 之上，鼠标消息可达；
//!     若嵌入失败自动降级为置顶浮窗；
//!   - `"topmost"`（总在所有程序最上面）：置顶浮窗（`WS_EX_TOPMOST`）；
//! - 内容：当前前台应用（应用名/进程名/分组）+ 今日累计时长（含实时）+ 今日第一次开始使用时刻 + Top N 进程；
//!   自 1.4.0 起移除「今日合计」总时长展示，主位置按「屏幕使用时间」语义显示当前应用的今日累计与开始时间；
//! - 交互：空白区拖动（位置保存到 config.toml）、拖四边/四角缩放（尺寸保存到 config.toml）、
//!   右键菜单（暂停/继续、打开主面板、任务管理器跳转、隐藏、置顶/置底切换、重置大小）、
//!   双击进程/列表项跳转任务管理器、双击空白打开主面板；状态显示计时中/空闲中（仍在计时）/媒体播放中/已暂停；
//!   自 1.3.0 起运行即计入（所有运行中的用户进程并行累计，可重叠）；每秒最多重绘一次。

use std::ffi::c_void;

use crate::domain::model::ProcessLiveRow;
use crate::live::{
    format_duration, format_duration_compact, format_start_time, state_label, LiveState,
};

use super::win32::*;
use super::{trigger_jump, App};

const WM_TRAY_UNUSED: u32 = 0;

/// 缩放手柄命中边标志。
const EDGE_LEFT: u8 = 1;
const EDGE_RIGHT: u8 = 2;
const EDGE_TOP: u8 = 4;
const EDGE_BOTTOM: u8 = 8;

/// 小组件尺寸约束（逻辑像素，经 DPI 缩放）。
const WIDGET_MIN_W: i32 = 220;
const WIDGET_MAX_W: i32 = 900;
const WIDGET_MIN_H: i32 = 170;
const WIDGET_MAX_H: i32 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HitTarget {
    Current,
    Process(usize),
}

pub struct WidgetState {
    pub dragging: bool,
    drag_grab_dx: i32,
    drag_grab_dy: i32,
    row_hits: Vec<(RECT, HitTarget)>,
    /// 正在缩放时命中的边（0 表示未缩放）。
    resizing: u8,
    resize_start_w: i32,
    resize_start_h: i32,
    resize_start_x: i32,
    resize_start_y: i32,
    resize_cursor_x: i32,
    resize_cursor_y: i32,
}

impl Default for WidgetState {
    fn default() -> Self {
        Self {
            dragging: false,
            drag_grab_dx: 0,
            drag_grab_dy: 0,
            row_hits: Vec::new(),
            resizing: 0,
            resize_start_w: 0,
            resize_start_h: 0,
            resize_start_x: 0,
            resize_start_y: 0,
            resize_cursor_x: 0,
            resize_cursor_y: 0,
        }
    }
}

fn class_name_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

/// 查找可承载桌面小组件的桌面宿主窗口（承载桌面图标的 Progman / WorkerW）。
///
/// 注意：不能把小组件挂到“壁纸层 WorkerW”（位于 SHELLDLL_DefView 之下且常带 WS_EX_TRANSPARENT）：
/// 桌面图标列表控件 SHELLDLL_DefView/SysListView32 覆盖整个屏幕，会拦截所有鼠标消息，
/// 导致拖动/双击/右键全部失效。这里返回直接包含 SHELLDLL_DefView 的宿主窗口，
/// 并把小组件作为它的子窗口置于顶层（见 create_widget / position_widget 的 HWND_TOP）。
fn find_desktop_parent(force_fallback: bool) -> Result<HWND, String> {
    if force_fallback {
        return Err("forced_by_flag".to_string());
    }
    let progman_cls = wide("Progman");
    let progman = unsafe { FindWindowW(progman_cls.as_ptr(), std::ptr::null()) };
    if progman.is_null() {
        return Err("progman_not_found".to_string());
    }
    // 请求 Progman 完成桌面层初始化（经典桌面小组件技巧；失败不致命）
    let mut result: usize = 0;
    unsafe {
        SendMessageTimeoutW(progman, 0x052C, 0, 0, SMTO_ABORTIFHUNG, 1000, &mut result);
    }

    // 直接承载 SHELLDLL_DefView（桌面图标）的顶层窗口：Win11 常见为 Progman，经典结构为某个顶层 WorkerW
    struct Ctx {
        icon_host: Option<HWND>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: isize) -> i32 {
        let ctx = &mut *(lparam as *mut Ctx);
        let defview_cls = wide("SHELLDLL_DefView");
        let defview = FindWindowExW(
            hwnd,
            std::ptr::null_mut(),
            defview_cls.as_ptr(),
            std::ptr::null(),
        );
        if !defview.is_null() {
            ctx.icon_host = Some(hwnd);
            return 0;
        }
        1
    }
    let mut ctx = Ctx { icon_host: None };
    unsafe {
        crate::platform::windows::ffi::EnumWindows(Some(cb), &mut ctx as *mut Ctx as isize);
    }
    if let Some(host) = ctx.icon_host {
        if unsafe { IsWindow(host) } != 0 {
            return Ok(host);
        }
    }
    // 兜底：Progman 本身（在部分系统/壁纸设置下仍可承载）
    Ok(progman)
}

/// 应用透明度：<255 使用分层透明；=255 移除分层样式（避免不必要的合成开销）。
fn apply_opacity(hwnd: HWND, opacity: u8) {
    unsafe {
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if opacity < 255 {
            SetWindowLongW(hwnd, GWL_EXSTYLE, (ex | WS_EX_LAYERED) as i32);
            SetLayeredWindowAttributes(hwnd, 0, opacity, LWA_ALPHA);
        } else if ex & WS_EX_LAYERED != 0 {
            SetWindowLongW(hwnd, GWL_EXSTYLE, (ex & !WS_EX_LAYERED) as i32);
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

fn default_widget_height(app: &App) -> i32 {
    let top_n = app.cfg.ui.widget_show_top_n.min(10) as i32;
    // 头部(8+18+4) + 当前应用(56) + 分隔线(1) + Top N + 底部提示(44)
    app.scale(8 + 18 + 4 + 56 + 1)
        + if top_n > 0 {
            app.scale(6) + top_n * app.scale(24)
        } else {
            0
        }
        + app.scale(44)
}

fn default_widget_width(app: &App) -> i32 {
    app.scale(300)
}

fn widget_min_w(app: &App) -> i32 {
    app.scale(WIDGET_MIN_W)
}

fn widget_max_w(app: &App) -> i32 {
    app.scale(WIDGET_MAX_W).max(widget_min_w(app))
}

fn widget_min_h(app: &App) -> i32 {
    app.scale(WIDGET_MIN_H)
}

fn widget_max_h(app: &App) -> i32 {
    app.scale(WIDGET_MAX_H).max(widget_min_h(app))
}

/// 当前生效的小组件尺寸：优先使用 config.toml 持久化的自定义尺寸（widget_w/widget_h），
/// 否则按 Top N 计算默认大小；统一夹取到最小/最大范围。
fn widget_size(app: &App) -> (i32, i32) {
    let w = app
        .cfg
        .ui
        .widget_w
        .unwrap_or_else(|| default_widget_width(app))
        .clamp(widget_min_w(app), widget_max_w(app));
    let h = app
        .cfg
        .ui
        .widget_h
        .unwrap_or_else(|| default_widget_height(app))
        .clamp(widget_min_h(app), widget_max_h(app));
    (w, h)
}

fn work_area() -> RECT {
    let mut work = rect(0, 0, 1920, 1080);
    unsafe {
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut RECT as *mut c_void, 0);
    }
    work
}

fn clamp_screen_pos(x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    let work = work_area();
    let max_x = (work.right - w).max(work.left);
    let max_y = (work.bottom - h).max(work.top);
    (x.clamp(work.left, max_x), y.clamp(work.top, max_y))
}

fn position_widget(hwnd: HWND, screen_x: i32, screen_y: i32, w: i32, h: i32, parent: Option<HWND>) {
    let (sx, sy) = clamp_screen_pos(screen_x, screen_y, w, h);
    match parent {
        Some(p) => {
            let mut pt = POINT { x: sx, y: sy };
            unsafe {
                ScreenToClient(p, &mut pt);
                // HWND_TOP：置于宿主窗口所有子窗口（含桌面图标层 SHELLDLL_DefView）之上，确保鼠标消息可达
                SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    pt.x,
                    pt.y,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
        }
        None => unsafe {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                sx,
                sy,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        },
    }
}

/// 仅移动/缩放，不改变 Z 序（拖动与边框缩放过程中使用）。
fn set_widget_rect(hwnd: HWND, screen_x: i32, screen_y: i32, w: i32, h: i32, parent: Option<HWND>) {
    let (sx, sy) = clamp_screen_pos(screen_x, screen_y, w, h);
    match parent {
        Some(p) => {
            let mut pt = POINT { x: sx, y: sy };
            unsafe {
                ScreenToClient(p, &mut pt);
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    pt.x,
                    pt.y,
                    w,
                    h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        None => unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                sx,
                sy,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        },
    }
}

/// 命中窗口四边/四角的缩放手柄位置（返回 EDGE_* 位掩码；0 表示不在手柄上）。
fn hit_edges(x: i32, y: i32, w: i32, h: i32, margin: i32) -> u8 {
    if x < 0 || y < 0 || x >= w || y >= h {
        return 0;
    }
    let mut e = 0u8;
    if x < margin {
        e |= EDGE_LEFT;
    } else if x >= w - margin {
        e |= EDGE_RIGHT;
    }
    if y < margin {
        e |= EDGE_TOP;
    } else if y >= h - margin {
        e |= EDGE_BOTTOM;
    }
    e
}

fn resize_cursor_id(edges: u8) -> usize {
    if edges == 0 {
        return 0;
    }
    let l = edges & EDGE_LEFT != 0;
    let r = edges & EDGE_RIGHT != 0;
    let t = edges & EDGE_TOP != 0;
    let b = edges & EDGE_BOTTOM != 0;
    if (l && t) || (r && b) {
        IDC_SIZENWSE
    } else if (r && t) || (l && b) {
        IDC_SIZENESW
    } else if l || r {
        IDC_SIZEWE
    } else {
        IDC_SIZENS
    }
}

/// 创建桌面小组件窗口（嵌入桌面层，失败自动降级为置顶浮窗）。
pub fn create_widget(ptr: *mut App) {
    {
        let app = unsafe { &mut *ptr };
        if let Some(h) = app.widget {
            if unsafe { IsWindow(h) } != 0 {
                unsafe {
                    ShowWindow(h, SW_SHOWNOACTIVATE);
                    InvalidateRect(h, std::ptr::null(), 0);
                }
                return;
            }
            app.widget = None;
        }
    }
    let (dpi, w, h, opacity, default_pos, force_fallback, cfg_topmost, log_path) = {
        let app = unsafe { &mut *ptr };
        let (w, h) = widget_size(app);
        let work = work_area();
        let def = match (app.cfg.ui.widget_x, app.cfg.ui.widget_y) {
            (Some(x), Some(y)) => (x, y),
            _ => (work.right - w - app.scale(24), work.top + app.scale(24)),
        };
        (
            app.dpi,
            w,
            h,
            app.cfg.widget_opacity_byte(),
            def,
            app.flags.widget_fallback,
            app.cfg.ui.widget_layer == "topmost",
            app.log_path.clone(),
        )
    };
    let _ = dpi;
    let cls = wide("AppTimeWidget");
    let title = wide("AppTimeWidget");
    let use_layered = opacity < 255;
    let ex_style =
        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | if use_layered { WS_EX_LAYERED } else { 0 };
    let style = WS_POPUP;
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            cls.as_ptr(),
            title.as_ptr(),
            style,
            0,
            0,
            w,
            h,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance(),
            std::ptr::null_mut(),
        )
    };
    if hwnd.is_null() {
        super::log_line(&log_path, "create widget window failed");
        return;
    }
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
    }
    {
        let app = unsafe { &mut *ptr };
        app.widget = Some(hwnd);
    }

    // 层级：配置为 topmost 时直接使用置顶浮窗；默认 "bottom" 尝试嵌入桌面层（失败自动降级为置顶浮窗）
    let mut parent: Option<HWND> = None;
    let status;
    if cfg_topmost && !force_fallback {
        status = "topmost:configured".to_string();
    } else {
        match find_desktop_parent(force_fallback) {
            Ok(target) => {
                let target_cls = class_name_of(target);
                let target_ok = unsafe { IsWindow(target) } != 0;
                unsafe {
                    SetLastError(0);
                }
                let old = unsafe { SetParent(hwnd, target) };
                let err = unsafe { GetLastError() };
                let parent_ok = err == 0 && !old.is_null();
                if parent_ok && target_ok {
                    // SetParent 不修改样式；改为 WS_CHILD 使坐标相对父窗口且 GetParent 可靠
                    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
                    let new_style = (style & !WS_POPUP) | WS_CHILD | WS_VISIBLE;
                    unsafe {
                        SetWindowLongPtrW(hwnd, GWL_STYLE, new_style as isize);
                    }
                    let got = unsafe { GetParent(hwnd) };
                    let anc = unsafe { GetAncestor(hwnd, 1) };
                    if got == target || anc == target {
                        parent = Some(target);
                        status = format!("embedded:{target_cls}");
                    } else {
                        status = "fallback:topmost:parent_mismatch".to_string();
                        unsafe {
                            SetParent(hwnd, std::ptr::null_mut());
                        }
                    }
                } else {
                    status = "fallback:topmost:set_parent_failed".to_string();
                    let _ = (old, err);
                }
            }
            Err(reason) => {
                status = format!("fallback:topmost:{reason}");
            }
        }
    }

    if parent.is_none() {
        let ex = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
        unsafe {
            SetWindowLongW(hwnd, GWL_EXSTYLE, (ex | WS_EX_TOPMOST) as i32);
        }
    }
    apply_opacity(hwnd, opacity);
    position_widget(hwnd, default_pos.0, default_pos.1, w, h, parent);
    unsafe {
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
    {
        let app = unsafe { &mut *ptr };
        app.widget_parent = parent;
        app.widget_embed_status = status.clone();
    }
    trim_working_set();
    let mut wr = rect(0, 0, 0, 0);
    unsafe {
        GetWindowRect(hwnd, &mut wr);
    }
    super::log_line(
        &log_path,
        &format!(
            "widget created {w}x{h} status={status} layer={} pos=({},{})",
            if parent.is_some() {
                "bottom"
            } else {
                "topmost"
            },
            wr.left,
            wr.top
        ),
    );
}

/// 销毁小组件窗口（隐藏/关闭时释放窗口与位图资源）。
pub fn destroy_widget(ptr: *mut App) {
    let hwnd = {
        let app = unsafe { &mut *ptr };
        app.widget.take()
    };
    if let Some(hwnd) = hwnd {
        unsafe {
            if IsWindow(hwnd) != 0 {
                DestroyWindow(hwnd);
            }
        }
    }
    let app = unsafe { &mut *ptr };
    app.widget = None;
    app.widget_parent = None;
    app.widget_state = WidgetState::default();
    app.widget_back.release();
}

/// 配置变更后应用（透明度 / TopN 高度 / 自定义尺寸变化），保持当前位置。
pub fn apply_config(ptr: *mut App) {
    let (hwnd, opacity, w, h, parent, cfg_pos) = {
        let app = unsafe { &mut *ptr };
        let Some(hwnd) = app.widget else {
            return;
        };
        if unsafe { IsWindow(hwnd) } == 0 {
            return;
        }
        let (w, h) = widget_size(app);
        (
            hwnd,
            app.cfg.widget_opacity_byte(),
            w,
            h,
            app.widget_parent,
            match (app.cfg.ui.widget_x, app.cfg.ui.widget_y) {
                (Some(x), Some(y)) => Some((x, y)),
                _ => None,
            },
        )
    };
    apply_opacity(hwnd, opacity);
    unsafe {
        let mut r = rect(0, 0, 0, 0);
        GetWindowRect(hwnd, &mut r);
        let (px, py) = cfg_pos.unwrap_or((r.left, r.top));
        position_widget(hwnd, px, py, w, h, parent);
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
}

/// 嵌入桌面层时周期性确认小组件处于宿主子窗口 Z 序顶层（高于桌面图标层 SHELLDLL_DefView），
/// 避免“显示桌面”/Explorer 刷新后图标列表重新盖住小组件并拦截鼠标消息。
pub fn ensure_desktop_z_order(app: &App) {
    if app.widget_parent.is_none() {
        return;
    }
    let Some(hwnd) = app.widget else {
        return;
    };
    unsafe {
        if IsWindow(hwnd) == 0 {
            return;
        }
        SetWindowPos(
            hwnd,
            HWND_TOP,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
}

fn top_rows(live: &LiveState, top_n: usize) -> Vec<(usize, &ProcessLiveRow)> {
    let mut rows: Vec<(usize, &ProcessLiveRow)> = live
        .processes
        .iter()
        .enumerate()
        .filter(|(_, r)| r.today_duration_s > 0)
        .collect();
    rows.sort_by(|a, b| b.1.today_duration_s.cmp(&a.1.today_duration_s));
    rows.truncate(top_n.min(10));
    rows
}

fn draw_widget(app: &mut App, hdc: HDC, w: i32, h: i32) {
    let live = app.live.snapshot();
    let top_n = app.cfg.ui.widget_show_top_n.min(10) as usize;
    let font_ui = app.fonts.ui;
    let font_bold = app.fonts.bold;
    let font_small = app.fonts.small;
    let font_title = app.fonts.title;

    let bg = rgb(24, 28, 38);
    let border = rgb(55, 65, 81);
    let text_main = rgb(243, 244, 246);
    let text_muted = rgb(156, 163, 175);
    let accent = rgb(96, 165, 250);
    let green = rgb(74, 222, 128);

    fill_rect(hdc, &rect(0, 0, w, h), bg);
    // 内描边
    fill_rect(hdc, &rect(0, 0, w, 1), border);
    fill_rect(hdc, &rect(0, h - 1, w, h), border);
    fill_rect(hdc, &rect(0, 0, 1, h), border);
    fill_rect(hdc, &rect(w - 1, 0, w, h), border);

    let pad = app.scale(14);
    let mut y = app.scale(8);
    let mut hits: Vec<(RECT, HitTarget)> = Vec::new();

    // 1) 状态行
    let header_h = app.scale(18);
    let dot_r = app.scale(4).max(3);
    fill_circle(
        hdc,
        pad + dot_r,
        y + header_h / 2,
        dot_r,
        super::state_color(live.state, live.media_playing),
    );
    let state_text = state_label(live.state, live.media_playing);
    let state_x = pad + dot_r * 2 + app.scale(6);
    let state_rc = rect(state_x, y, w - pad, y + header_h);
    draw_text(hdc, state_text, &state_rc, text_muted, DT_LEFT, font_small);
    // 新计时口径说明（宽度足够时右对齐显示在状态行右侧）
    let state_w = text_width(hdc, state_text, font_small);
    let note_w = text_width(hdc, crate::live::TIMING_NOTE, font_small);
    if w - pad * 2 - state_w - app.scale(12) >= note_w {
        let note_left = (w - pad - note_w - app.scale(2)).max(state_x + state_w + app.scale(12));
        let note_rc = rect(note_left, y, w - pad, y + header_h);
        draw_text(
            hdc,
            crate::live::TIMING_NOTE,
            &note_rc,
            text_muted,
            DT_RIGHT,
            font_small,
        );
    }
    y += header_h + app.scale(4);

    // 2) 当前前台应用：应用名 + 今日累计时长（实时）+ 今日第一次开始使用时刻
    //    自 1.4.0 起不再显示「今日合计」；今日累计沿用运行即累计口径，后台/切走仍继续增长。
    let cur_h = app.scale(56);
    let cur_block = rect(0, y, w, y + cur_h);
    if let Some(cur) = &live.current {
        let display = if cur.display_name.trim().is_empty() {
            cur.name.as_str()
        } else {
            cur.display_name.as_str()
        };
        let secondary = {
            let pn = cur.name.trim();
            let dn = cur.display_name.trim();
            if !dn.eq_ignore_ascii_case(pn) && !dn.is_empty() {
                pn.to_string()
            } else if let Some(label) = &cur.group_label {
                if !label.trim().eq_ignore_ascii_case(dn) && !label.trim().is_empty() {
                    label.clone()
                } else {
                    String::new()
                }
            } else {
                String::new()
            }
        };
        let sec_w = if secondary.is_empty() {
            0
        } else {
            text_width(hdc, &secondary, font_small)
        };
        let name_r = if secondary.is_empty() {
            w - pad
        } else {
            (w - pad - sec_w - app.scale(10)).max(pad + app.scale(40))
        };
        let name_rc = rect(pad, y, name_r, y + app.scale(26));
        draw_text(hdc, display, &name_rc, text_main, DT_LEFT, font_title);
        if !secondary.is_empty() {
            let sec_rc = rect(name_r + app.scale(6), y, w - pad, y + app.scale(26));
            draw_text(hdc, &secondary, &sec_rc, text_muted, DT_RIGHT, font_small);
        }

        // 第二行右侧：开始 HH:MM（跨日自动带日期）
        let start_text = format!(
            "开始 {}",
            format_start_time(
                cur.today_first_used_utc_ms,
                &live.today_day,
                live.local_offset_sec
            )
        );
        let start_w = text_width(hdc, &start_text, font_small);
        let start_rc = rect(
            w - pad - start_w - app.scale(2),
            y + app.scale(26),
            w - pad,
            y + app.scale(52),
        );
        draw_text(
            hdc,
            &start_text,
            &start_rc,
            text_muted,
            DT_RIGHT,
            font_small,
        );

        // 第二行左侧：今日 + 今日累计时长（按秒显示并持续刷新，宽度不足自动降字号）
        let label_text = "今日";
        let label_w = text_width(hdc, label_text, font_small);
        let label_rc = rect(
            pad,
            y + app.scale(26),
            pad + label_w + app.scale(2),
            y + app.scale(52),
        );
        draw_text(hdc, label_text, &label_rc, text_muted, DT_LEFT, font_small);
        let dur_text = format_duration(cur.today_duration_s);
        let dur_left = pad + label_w + app.scale(6);
        let dur_right = (w - pad - start_w - app.scale(12)).max(dur_left + app.scale(30));
        let dur_avail = (dur_right - dur_left).max(app.scale(30));
        let mut dur_font = app.fonts.big;
        if text_width(hdc, &dur_text, dur_font) > dur_avail {
            dur_font = font_title;
        }
        if text_width(hdc, &dur_text, dur_font) > dur_avail {
            dur_font = font_bold;
        }
        if text_width(hdc, &dur_text, dur_font) > dur_avail {
            dur_font = font_ui;
        }
        let dur_rc = rect(dur_left, y + app.scale(24), dur_right, y + app.scale(52));
        draw_text(hdc, &dur_text, &dur_rc, green, DT_LEFT, dur_font);
        hits.push((cur_block, HitTarget::Current));
    } else {
        let name_rc = rect(pad, y + app.scale(6), w - pad, y + app.scale(30));
        draw_text(hdc, "暂无前台应用", &name_rc, text_muted, DT_LEFT, font_ui);
        let sub = match live.state {
            crate::domain::model::SessionState::Paused => "点击托盘或右键继续记录",
            crate::domain::model::SessionState::Locked => "已锁屏（暂停计时）",
            crate::domain::model::SessionState::Suspended => "系统休眠/挂起（暂停计时）",
            _ => "等待前台窗口活动",
        };
        let sub_rc = rect(pad, y + app.scale(28), w - pad, y + app.scale(48));
        draw_text(hdc, sub, &sub_rc, text_muted, DT_LEFT, font_small);
    }
    y += cur_h;
    fill_rect(hdc, &rect(pad, y, w - pad, y + 1), border);
    y += 1;

    // 底部提示区高度预先确定：Top N 行只绘制能容纳在提示区之上的部分（缩放窗口时自适应）
    let footer_h = app.scale(44);
    let footer_top = h - footer_h;

    // 4) Top N
    if top_n > 0 {
        y += app.scale(6);
        let row_h = app.scale(24);
        let max_rows = ((footer_top - y) / row_h).max(0) as usize;
        let rows = top_rows(&live, top_n.min(max_rows));
        if rows.is_empty() {
            let rc = rect(pad, y, w - pad, y + row_h);
            draw_text(
                hdc,
                "今日暂无使用记录",
                &rc,
                text_muted,
                DT_LEFT,
                font_small,
            );
        } else {
            for (rank, (idx, row)) in rows.iter().enumerate() {
                let y0 = y;
                let y1 = y + row_h;
                y = y1;
                if row.is_foreground {
                    let hl = rect(0, y0, w, y1);
                    // 用略亮的背景条高亮当前前台进程
                    let hl_color = rgb(38, 46, 64);
                    fill_rect(hdc, &hl, hl_color);
                    fill_rect(hdc, &rect(0, y0, app.scale(3), y1), accent);
                }
                let rank_rc = rect(pad, y0, pad + app.scale(20), y1);
                draw_text(
                    hdc,
                    &format!("{}", rank + 1),
                    &rank_rc,
                    text_muted,
                    DT_LEFT,
                    font_small,
                );
                let name = if row.display_name.trim().is_empty() {
                    row.process_name.clone()
                } else {
                    row.display_name.clone()
                };
                let name_rc = rect(pad + app.scale(20), y0, w - pad - app.scale(72), y1);
                draw_text(
                    hdc,
                    &name,
                    &name_rc,
                    if row.is_foreground { accent } else { text_main },
                    DT_LEFT,
                    if row.is_foreground {
                        font_bold
                    } else {
                        font_ui
                    },
                );
                let dur_rc = rect(w - pad - app.scale(72), y0, w - pad, y1);
                draw_text(
                    hdc,
                    &format_duration_compact(row.today_duration_s),
                    &dur_rc,
                    text_muted,
                    DT_RIGHT,
                    font_small,
                );
                hits.push((rect(0, y0, w, y1), HitTarget::Process(*idx)));
            }
        }
    }

    // 5) 底部提示/操作说明
    let footer = rect(0, footer_top, w, h);
    fill_rect(hdc, &rect(pad, footer.top, w - pad, footer.top + 1), border);
    let now = std::time::Instant::now();
    let text = match app.hint.as_ref().filter(|hh| hh.expires > now) {
        Some(hh) => hh.text.clone(),
        None => "拖动空白处移动 · 拖边缘缩放 · 双击进程跳转任务管理器 · 右键菜单".to_string(),
    };
    let rc = rect(
        pad,
        footer.top + app.scale(6),
        w - pad,
        footer.top + footer_h - app.scale(4),
    );
    draw_text_multiline(
        hdc,
        &text,
        &rc,
        if app.hint.as_ref().is_some_and(|hh| hh.expires > now) {
            accent
        } else {
            text_muted
        },
        font_small,
    );

    app.widget_state.row_hits = hits;
}

pub unsafe extern "system" fn widget_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_PAINT => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if ptr.is_null() {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            let app = &mut *ptr;
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = rect(0, 0, 0, 0);
            GetClientRect(hwnd, &mut rc);
            let w = rect_w(&rc);
            let h = rect_h(&rc);
            if w > 0 && h > 0 {
                let mem = app.widget_back.ensure(hdc, w, h);
                if !mem.is_null() {
                    draw_widget(app, mem, w, h);
                    BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
                } else {
                    fill_rect(hdc, &rc, rgb(24, 28, 38));
                }
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_DESTROY => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                let app = &mut *ptr;
                app.widget = None;
                app.widget_parent = None;
                app.widget_state = WidgetState::default();
                app.widget_back.release();
            }
            0
        }
        WM_SETCURSOR => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() && (lparam & 0xFFFF) as u32 == HTCLIENT {
                let app = &*ptr;
                let mut rc = rect(0, 0, 0, 0);
                GetClientRect(hwnd, &mut rc);
                let margin = app.scale(6).max(4);
                let mut pt = POINT::default();
                GetCursorPos(&mut pt);
                ScreenToClient(hwnd, &mut pt);
                let id = resize_cursor_id(hit_edges(pt.x, pt.y, rect_w(&rc), rect_h(&rc), margin));
                if id != 0 {
                    let hcur = LoadCursorW(std::ptr::null_mut(), id as *const u16);
                    if !hcur.is_null() {
                        SetCursor(hcur);
                    }
                    return 1;
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CAPTURECHANGED => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                let app = &mut *ptr;
                app.widget_state.dragging = false;
                app.widget_state.resizing = 0;
            }
            0
        }
        WM_LBUTTONDOWN => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                let (x, y) = lparam_xy(lparam);
                let app = &mut *ptr;
                let mut rc = rect(0, 0, 0, 0);
                GetClientRect(hwnd, &mut rc);
                let margin = app.scale(6).max(4);
                let edges = hit_edges(x, y, rect_w(&rc), rect_h(&rc), margin);
                if edges != 0 {
                    // 命中四边/四角：进入缩放（优先于行点击）
                    let mut cursor = POINT::default();
                    let mut wr = rect(0, 0, 0, 0);
                    GetCursorPos(&mut cursor);
                    GetWindowRect(hwnd, &mut wr);
                    let st = &mut app.widget_state;
                    st.dragging = false;
                    st.resizing = edges;
                    st.resize_start_w = rect_w(&wr);
                    st.resize_start_h = rect_h(&wr);
                    st.resize_start_x = wr.left;
                    st.resize_start_y = wr.top;
                    st.resize_cursor_x = cursor.x;
                    st.resize_cursor_y = cursor.y;
                    SetCapture(hwnd);
                } else {
                    let on_target = app
                        .widget_state
                        .row_hits
                        .iter()
                        .any(|(r, _)| point_in(r, x, y));
                    if !on_target {
                        let mut cursor = POINT::default();
                        let mut wr = rect(0, 0, 0, 0);
                        GetCursorPos(&mut cursor);
                        GetWindowRect(hwnd, &mut wr);
                        let st = &mut app.widget_state;
                        st.dragging = true;
                        st.drag_grab_dx = cursor.x - wr.left;
                        st.drag_grab_dy = cursor.y - wr.top;
                        SetCapture(hwnd);
                    }
                }
            }
            0
        }
        WM_MOUSEMOVE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                let resizing = (*ptr).widget_state.resizing;
                let dragging = (*ptr).widget_state.dragging;
                if resizing != 0 {
                    let (
                        start_w,
                        start_h,
                        start_x,
                        start_y,
                        cursor_x,
                        cursor_y,
                        parent,
                        min_w,
                        max_w,
                        min_h,
                        max_h,
                    ) = {
                        let app = &*ptr;
                        let st = &app.widget_state;
                        (
                            st.resize_start_w,
                            st.resize_start_h,
                            st.resize_start_x,
                            st.resize_start_y,
                            st.resize_cursor_x,
                            st.resize_cursor_y,
                            app.widget_parent,
                            widget_min_w(app),
                            widget_max_w(app),
                            widget_min_h(app),
                            widget_max_h(app),
                        )
                    };
                    let mut cursor = POINT::default();
                    GetCursorPos(&mut cursor);
                    let dx = cursor.x - cursor_x;
                    let dy = cursor.y - cursor_y;
                    let mut nw = start_w + if resizing & EDGE_RIGHT != 0 { dx } else { 0 }
                        - if resizing & EDGE_LEFT != 0 { dx } else { 0 };
                    let mut nh = start_h + if resizing & EDGE_BOTTOM != 0 { dy } else { 0 }
                        - if resizing & EDGE_TOP != 0 { dy } else { 0 };
                    nw = nw.clamp(min_w, max_w);
                    nh = nh.clamp(min_h, max_h);
                    let nx = start_x
                        + if resizing & EDGE_LEFT != 0 {
                            start_w - nw
                        } else {
                            0
                        };
                    let ny = start_y
                        + if resizing & EDGE_TOP != 0 {
                            start_h - nh
                        } else {
                            0
                        };
                    set_widget_rect(hwnd, nx, ny, nw, nh, parent);
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                } else if dragging {
                    let (grab_dx, grab_dy, parent, w, h) = {
                        let app = &*ptr;
                        let st = &app.widget_state;
                        let (w, h) = widget_size(app);
                        (st.drag_grab_dx, st.drag_grab_dy, app.widget_parent, w, h)
                    };
                    let mut cursor = POINT::default();
                    GetCursorPos(&mut cursor);
                    let sx = cursor.x - grab_dx;
                    let sy = cursor.y - grab_dy;
                    let (sx, sy) = clamp_screen_pos(sx, sy, w, h);
                    set_widget_rect(hwnd, sx, sy, w, h, parent);
                }
            }
            0
        }
        WM_LBUTTONUP => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                let (was_dragging, was_resizing) = {
                    let app = &mut *ptr;
                    let d = app.widget_state.dragging;
                    let rz = app.widget_state.resizing;
                    app.widget_state.dragging = false;
                    app.widget_state.resizing = 0;
                    (d, rz)
                };
                if was_dragging || was_resizing != 0 {
                    ReleaseCapture();
                    let mut wr = rect(0, 0, 0, 0);
                    GetWindowRect(hwnd, &mut wr);
                    let (w, h) = (rect_w(&wr), rect_h(&wr));
                    let app = &mut *ptr;
                    app.cfg.ui.widget_x = Some(wr.left);
                    app.cfg.ui.widget_y = Some(wr.top);
                    if was_resizing != 0 {
                        app.cfg.ui.widget_w = Some(w);
                        app.cfg.ui.widget_h = Some(h);
                    }
                    super::save_config_only(app);
                    if was_resizing != 0 {
                        super::log_line(
                            &app.log_path,
                            &format!("widget resized to {w}x{h} at ({},{})", wr.left, wr.top),
                        );
                        super::set_hint(app, format!("小组件大小已保存：{w}×{h}"), 2);
                    } else {
                        super::log_line(
                            &app.log_path,
                            &format!("widget moved to ({},{})", wr.left, wr.top),
                        );
                    }
                }
            }
            0
        }
        WM_LBUTTONDBLCLK => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                let (x, y) = lparam_xy(lparam);
                on_widget_double_click(ptr, hwnd, x, y);
            }
            0
        }
        WM_RBUTTONUP => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                on_widget_right_click(ptr, hwnd);
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn lparam_xy(lp: isize) -> (i32, i32) {
    let x = (lp & 0xFFFF) as u16 as i16 as i32;
    let y = ((lp >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

fn point_in(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn hit_target(app: &App, x: i32, y: i32) -> Option<HitTarget> {
    app.widget_state
        .row_hits
        .iter()
        .find(|(r, _)| point_in(r, x, y))
        .map(|(_, t)| *t)
}

fn on_widget_double_click(ptr: *mut App, hwnd: HWND, x: i32, y: i32) {
    let target = {
        let app = unsafe { &mut *ptr };
        hit_target(app, x, y)
    };
    match target {
        None => {
            {
                let app = unsafe { &mut *ptr };
                super::log_line(
                    &app.log_path,
                    "widget double-click empty area -> open panel",
                );
            }
            super::show_panel(ptr, None);
        }
        Some(HitTarget::Current) => {
            let (name, pid, display) = {
                let app = unsafe { &mut *ptr };
                let live = app.live.snapshot();
                match &live.current {
                    Some(c) => (
                        c.name.clone(),
                        if c.pid != 0 { Some(c.pid) } else { None },
                        Some(c.display_name.clone()),
                    ),
                    None => return,
                }
            };
            let app = unsafe { &mut *ptr };
            super::log_line(
                &app.log_path,
                &format!("widget double-click current process={name}"),
            );
            trigger_jump(app, &name, pid, display.as_deref(), hwnd);
        }
        Some(HitTarget::Process(idx)) => {
            let info = {
                let app = unsafe { &mut *ptr };
                let live = app.live.snapshot();
                match live.processes.get(idx) {
                    Some(r) => {
                        let pid = if r.pids.len() == 1 {
                            Some(r.pids[0].pid)
                        } else {
                            None
                        };
                        Some((r.process_name.clone(), pid, Some(r.display_name.clone())))
                    }
                    None => None,
                }
            };
            if let Some((name, pid, display)) = info {
                let app = unsafe { &mut *ptr };
                super::log_line(
                    &app.log_path,
                    &format!("widget double-click process={name}"),
                );
                trigger_jump(app, &name, pid, display.as_deref(), hwnd);
            }
        }
    }
}

fn on_widget_right_click(ptr: *mut App, hwnd: HWND) {
    let (items, controller, pt, cur_info, is_topmost, custom_size) = {
        let app = unsafe { &mut *ptr };
        let live = app.live.snapshot();
        let paused = live.state == crate::domain::model::SessionState::Paused;
        let cur = live.current.as_ref().map(|c| {
            (
                c.name.clone(),
                if c.pid != 0 { Some(c.pid) } else { None },
                c.display_name.clone(),
            )
        });
        let is_topmost = app.widget_parent.is_none();
        let custom_size = app.cfg.ui.widget_w.is_some() || app.cfg.ui.widget_h.is_some();
        let items = vec![
            (
                201usize,
                if paused {
                    "继续记录"
                } else {
                    "暂停记录"
                }
                .to_string(),
                true,
            ),
            (202usize, "打开主面板".to_string(), true),
            (
                203usize,
                "在任务管理器中查看当前进程".to_string(),
                cur.is_some(),
            ),
            (0usize, String::new(), false),
            (204usize, "隐藏小组件".to_string(), true),
            (
                205usize,
                if is_topmost {
                    "沉到所有程序最下面（嵌入桌面层）"
                } else {
                    "总在所有程序最上面"
                }
                .to_string(),
                true,
            ),
            (206usize, "重置为默认大小".to_string(), custom_size),
        ];
        let mut pt = POINT::default();
        unsafe {
            GetCursorPos(&mut pt);
        }
        (items, app.controller, pt, cur, is_topmost, custom_size)
    };
    let cmd = show_popup_menu(controller, &items, pt.x, pt.y);
    {
        let app = unsafe { &mut *ptr };
        super::log_line(
            &app.log_path,
            &format!(
                "widget right-click menu command={cmd} items=7 current={}",
                if cur_info.is_some() { "yes" } else { "no" }
            ),
        );
    }
    match cmd {
        201 => {
            let app = unsafe { &mut *ptr };
            super::toggle_pause(app);
        }
        202 => super::show_panel(ptr, None),
        203 => {
            if let Some((name, pid, display)) = cur_info {
                let app = unsafe { &mut *ptr };
                trigger_jump(app, &name, pid, Some(&display), hwnd);
            }
        }
        204 => super::toggle_widget(ptr),
        205 => super::set_widget_layer(ptr, !is_topmost),
        206 if custom_size => {
            {
                let app = unsafe { &mut *ptr };
                app.cfg.ui.widget_w = None;
                app.cfg.ui.widget_h = None;
                super::save_config_only(app);
                super::log_line(&app.log_path, "widget size reset to default");
                super::set_hint(app, "已恢复默认大小", 2);
            }
            apply_config(ptr);
        }
        _ => {}
    }
}

const _: u32 = WM_TRAY_UNUSED;
