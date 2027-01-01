//! 桌面常驻小组件（对应方案 5.4 / F16）。
#![allow(clippy::not_unsafe_ptr_arg_deref)]
//!
//! - 无边框、无任务栏图标（`WS_EX_TOOLWINDOW`）、不抢焦点（`WS_EX_NOACTIVATE`）、不在 Alt+Tab；
//! - 优先嵌入桌面层：`SetParent` 到承载壁纸的 `WorkerW`（`Progman` 兜底）；若嵌入失败（或强制降级），
//!   自动退化为置顶浮窗（`WS_EX_TOPMOST`，可拖动），功能不缺失；
//! - 内容：当前前台进程（显示名/进程名/分组）+ 本次/今日已用 + 今日总时长 + Top N 进程；
//! - 交互：空白区拖动（位置保存到 config.toml）、右键菜单、双击进程/列表项跳转任务管理器、
//!   双击空白打开主面板；状态显示 Active/Idle/媒体播放中/已暂停；每秒最多重绘一次。

use std::ffi::c_void;

use crate::domain::model::ProcessLiveRow;
use crate::live::{format_duration, format_duration_compact, state_label, LiveState};

use super::win32::*;
use super::{trigger_jump, App};

const WM_TRAY_UNUSED: u32 = 0;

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
}

impl Default for WidgetState {
    fn default() -> Self {
        Self {
            dragging: false,
            drag_grab_dx: 0,
            drag_grab_dy: 0,
            row_hits: Vec::new(),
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

/// 查找可承载桌面小组件的 WorkerW / Progman。
fn find_desktop_parent(force_fallback: bool) -> Result<HWND, String> {
    if force_fallback {
        return Err("forced_by_flag".to_string());
    }
    let progman_cls = wide("Progman");
    let progman = unsafe { FindWindowW(progman_cls.as_ptr(), std::ptr::null()) };
    if progman.is_null() {
        return Err("progman_not_found".to_string());
    }
    // 请求 Progman 创建承载壁纸的 WorkerW（经典桌面小组件技巧；失败不致命）
    let mut result: usize = 0;
    unsafe {
        SendMessageTimeoutW(progman, 0x052C, 0, 0, SMTO_ABORTIFHUNG, 1000, &mut result);
    }

    // 找到拥有 SHELLDLL_DefView 的 WorkerW（图标宿主），其后的下一个 WorkerW 为壁纸层。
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
    let worker_cls = wide("WorkerW");
    if let Some(host) = ctx.icon_host {
        // 经典结构：图标宿主 WorkerW 之后的下一个顶层 WorkerW 为壁纸层
        let next = unsafe {
            FindWindowExW(
                std::ptr::null_mut(),
                host,
                worker_cls.as_ptr(),
                std::ptr::null(),
            )
        };
        if !next.is_null() && next != host {
            return Ok(next);
        }
    }
    // 新版 Windows（如 Win11 24H2）：壁纸层 WorkerW 是 Progman 的直接子窗口
    let child_worker = unsafe {
        FindWindowExW(
            progman,
            std::ptr::null_mut(),
            worker_cls.as_ptr(),
            std::ptr::null(),
        )
    };
    if !child_worker.is_null() {
        return Ok(child_worker);
    }
    // 兜底：Progman 本身（在部分系统/壁纸设置下仍可承载）
    if !progman.is_null() {
        return Ok(progman);
    }
    Err("workerw_not_found".to_string())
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

fn widget_height(app: &App) -> i32 {
    let top_n = app.cfg.ui.widget_show_top_n.min(10) as i32;
    app.scale(24 + 60 + 1 + 38 + 1)
        + if top_n > 0 {
            app.scale(6) + top_n * app.scale(24)
        } else {
            0
        }
        + app.scale(44)
}

fn widget_width(app: &App) -> i32 {
    app.scale(300)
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
    let (dpi, w, h, opacity, default_pos, force_fallback, log_path) = {
        let app = unsafe { &mut *ptr };
        let w = widget_width(app);
        let h = widget_height(app);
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

    // 嵌入桌面层；失败则降级为置顶浮窗
    let mut parent: Option<HWND> = None;
    let status;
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
            if parent_ok {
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
                    let _ = target_ok;
                    unsafe {
                        SetParent(hwnd, std::ptr::null_mut());
                    }
                }
            } else {
                status = "fallback:topmost:set_parent_failed".to_string();
                let _ = (target_ok, old, err);
            }
        }
        Err(reason) => {
            status = format!("fallback:topmost:{reason}");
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
    super::log_line(
        &log_path,
        &format!(
            "widget created {w}x{h} status={status} pos=({},{})",
            default_pos.0, default_pos.1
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

/// 配置变更后应用（透明度 / TopN 高度变化），保持当前位置。
pub fn apply_config(ptr: *mut App) {
    let (hwnd, opacity, w, h, parent, cfg_pos) = {
        let app = unsafe { &mut *ptr };
        let Some(hwnd) = app.widget else {
            return;
        };
        if unsafe { IsWindow(hwnd) } == 0 {
            return;
        }
        (
            hwnd,
            app.cfg.widget_opacity_byte(),
            widget_width(app),
            widget_height(app),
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
    let state_rc = rect(pad + dot_r * 2 + app.scale(6), y, w - pad, y + header_h);
    draw_text(hdc, state_text, &state_rc, text_muted, DT_LEFT, font_small);
    y += header_h + app.scale(4);

    // 2) 当前前台进程
    let cur_h = app.scale(56);
    let cur_block = rect(0, y, w, y + cur_h);
    if let Some(cur) = &live.current {
        let name_rc = rect(pad, y, w - pad - app.scale(92), y + app.scale(26));
        draw_text(
            hdc,
            &cur.display_name,
            &name_rc,
            text_main,
            DT_LEFT,
            font_title,
        );
        let elapsed_text = format!("本次 {}", format_duration_compact(cur.elapsed_s));
        let elapsed_rc = rect(w - pad - app.scale(96), y, w - pad, y + app.scale(26));
        draw_text(hdc, &elapsed_text, &elapsed_rc, green, DT_RIGHT, font_small);
        let secondary = {
            let pn = cur.name.trim();
            let dn = cur.display_name.trim();
            if !dn.eq_ignore_ascii_case(pn) && !dn.is_empty() {
                pn.to_string()
            } else if let Some(label) = &cur.group_label {
                label.clone()
            } else {
                pn.to_string()
            }
        };
        let sec_rc = rect(
            pad,
            y + app.scale(26),
            w - pad - app.scale(92),
            y + app.scale(48),
        );
        draw_text(hdc, &secondary, &sec_rc, text_muted, DT_LEFT, font_small);
        let today_text = format!("今日 {}", format_duration_compact(cur.today_duration_s));
        let today_rc = rect(
            w - pad - app.scale(96),
            y + app.scale(26),
            w - pad,
            y + app.scale(48),
        );
        draw_text(
            hdc,
            &today_text,
            &today_rc,
            text_muted,
            DT_RIGHT,
            font_small,
        );
        hits.push((cur_block, HitTarget::Current));
    } else {
        let name_rc = rect(pad, y + app.scale(6), w - pad, y + app.scale(30));
        draw_text(hdc, "暂无前台进程", &name_rc, text_muted, DT_LEFT, font_ui);
        let sub = match live.state {
            crate::domain::model::SessionState::Paused => "点击托盘或右键继续记录",
            _ => "等待前台窗口活动",
        };
        let sub_rc = rect(pad, y + app.scale(28), w - pad, y + app.scale(48));
        draw_text(hdc, sub, &sub_rc, text_muted, DT_LEFT, font_small);
    }
    y += cur_h;
    fill_rect(hdc, &rect(pad, y, w - pad, y + 1), border);
    y += 1;

    // 3) 今日合计
    let total_h = app.scale(38);
    let total_label = rect(pad, y, w / 2, y + total_h);
    draw_text(hdc, "今日合计", &total_label, text_muted, DT_LEFT, font_ui);
    let total_val = rect(w / 2, y, w - pad, y + total_h);
    draw_text(
        hdc,
        &format_duration(live.today_total_s),
        &total_val,
        text_main,
        DT_RIGHT,
        app.fonts.big,
    );
    y += total_h;
    fill_rect(hdc, &rect(pad, y, w - pad, y + 1), border);
    y += 1;

    // 4) Top N
    if top_n > 0 {
        y += app.scale(6);
        let rows = top_rows(&live, top_n);
        let row_h = app.scale(24);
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
    let footer_h = app.scale(44);
    let footer = rect(0, h - footer_h, w, h);
    fill_rect(hdc, &rect(pad, footer.top, w - pad, footer.top + 1), border);
    let now = std::time::Instant::now();
    let text = match app.hint.as_ref().filter(|hh| hh.expires > now) {
        Some(hh) => hh.text.clone(),
        None => "拖动空白处移动 · 双击进程跳转任务管理器 · 右键菜单".to_string(),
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
        WM_LBUTTONDOWN => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                let (x, y) = lparam_xy(lparam);
                let on_target = {
                    let app = &mut *ptr;
                    app.widget_state
                        .row_hits
                        .iter()
                        .any(|(r, _)| point_in(r, x, y))
                };
                if !on_target {
                    let mut cursor = POINT::default();
                    let mut wr = rect(0, 0, 0, 0);
                    GetCursorPos(&mut cursor);
                    GetWindowRect(hwnd, &mut wr);
                    {
                        let app = &mut *ptr;
                        app.widget_state.dragging = true;
                        app.widget_state.drag_grab_dx = cursor.x - wr.left;
                        app.widget_state.drag_grab_dy = cursor.y - wr.top;
                    }
                    SetCapture(hwnd);
                }
            }
            0
        }
        WM_MOUSEMOVE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                let (dragging, grab_dx, grab_dy, parent, w, h) = {
                    let app = &mut *ptr;
                    (
                        app.widget_state.dragging,
                        app.widget_state.drag_grab_dx,
                        app.widget_state.drag_grab_dy,
                        app.widget_parent,
                        widget_width(app),
                        widget_height(app),
                    )
                };
                if dragging {
                    let mut cursor = POINT::default();
                    GetCursorPos(&mut cursor);
                    let sx = cursor.x - grab_dx;
                    let sy = cursor.y - grab_dy;
                    let (sx, sy) = clamp_screen_pos(sx, sy, w, h);
                    if let Some(p) = parent {
                        let mut pt = POINT { x: sx, y: sy };
                        ScreenToClient(p, &mut pt);
                        SetWindowPos(
                            hwnd,
                            std::ptr::null_mut(),
                            pt.x,
                            pt.y,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    } else {
                        SetWindowPos(
                            hwnd,
                            std::ptr::null_mut(),
                            sx,
                            sy,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
            }
            0
        }
        WM_LBUTTONUP => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                let was_dragging = {
                    let app = &mut *ptr;
                    let d = app.widget_state.dragging;
                    app.widget_state.dragging = false;
                    d
                };
                if was_dragging {
                    ReleaseCapture();
                    let mut wr = rect(0, 0, 0, 0);
                    GetWindowRect(hwnd, &mut wr);
                    let app = &mut *ptr;
                    app.cfg.ui.widget_x = Some(wr.left);
                    app.cfg.ui.widget_y = Some(wr.top);
                    super::save_config_only(app);
                    super::log_line(
                        &app.log_path,
                        &format!("widget moved to ({},{})", wr.left, wr.top),
                    );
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
        None => super::show_panel(ptr, None),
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
                trigger_jump(app, &name, pid, display.as_deref(), hwnd);
            }
        }
    }
}

fn on_widget_right_click(ptr: *mut App, hwnd: HWND) {
    let (items, controller, pt, cur_info) = {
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
        ];
        let mut pt = POINT::default();
        unsafe {
            GetCursorPos(&mut pt);
        }
        (items, app.controller, pt, cur)
    };
    let cmd = show_popup_menu(controller, &items, pt.x, pt.y);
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
        _ => {}
    }
}

const _: u32 = WM_TRAY_UNUSED;
