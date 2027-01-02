//! 主面板：今日进程列表（主视图）+ 历史记录 + 设置（原生 Win32 + GDI 自绘）。
#![allow(clippy::not_unsafe_ptr_arg_deref)]
//!
//! 今日页：
//! - 列：进程名（显示名+进程名/分组标签）｜今日运行时长｜CPU｜内存；
//! - 任务管理器分组（应用 / 后台进程；Windows 系统进程固定排除，不计时也不显示），可折叠/展开；
//! - 顶部搜索框按进程名/显示名/分组过滤；点击列头切换排序（时长/CPU/内存/名称）；
//! - 当前前台进程行高亮且时长逐秒增长；展开行显示同名 PID 明细；
//! - 双击行 / 右键"在任务管理器中查看"跳转任务管理器定位（基线 + UIA 可选增强）；
//! - 底部非阻塞提示 3 秒自动消失。

use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::domain::model::{process_key, ProcessGroupKind};
use crate::export::ExportResult;
use crate::live::{
    format_cpu_pct, format_duration, format_duration_compact, format_memory_mb, format_start_time,
    group_kind_order, group_title, row_secondary_text, sort_row_indices, state_label,
    visible_row_indices, ProcessSortKey,
};
use crate::storage::{DailyStatRow, StorageConfig, Store};

use super::win32::*;
use super::{group_color, group_filter, trigger_jump, App};

const EDIT_ID: usize = 1001;
const EDIT_EXCL_ID: usize = 1002;
/// 设置页右侧排除进程列表可见行数（滚轮翻页）。
const EXCL_VISIBLE_ROWS: usize = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelTab {
    Today,
    History,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowKind {
    Group(ProcessGroupKind),
    Process(usize),
    Pid(usize, usize),
}

#[derive(Debug, Clone, Copy)]
struct RowHit {
    y0: i32,
    y1: i32,
    kind: RowKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsAction {
    ToggleWidget,
    ToggleWidgetTopmost,
    ToggleShowBackground,
    ToggleAutoCleanup,
    ToggleMediaStatus,
    SampleMinus,
    SamplePlus,
    IdleMinus,
    IdlePlus,
    TopNMinus,
    TopNPlus,
    OpacityMinus,
    OpacityPlus,
    ToggleAutostart,
    ReenableAutostart,
    ExcludeAdd,
    ExcludeRemove(usize),
    ExportCsv,
    ClearAll,
}

#[derive(Debug, Clone)]
pub struct HistoryDayRow {
    pub day: String,
    pub total_s: u64,
}

pub struct PanelState {
    pub tab: PanelTab,
    pub search: String,
    pub sort_key: ProcessSortKey,
    pub sort_desc: bool,
    /// 分组折叠状态：[应用, 后台进程, Windows 进程]。
    pub collapsed: [bool; 3],
    pub expanded: Option<String>,
    pub scroll: i32,
    pub content_h: i32,
    pub list_top: i32,
    pub list_bottom: i32,
    row_hits: Vec<RowHit>,
    header_hits: Vec<(RECT, ProcessSortKey)>,
    tab_hits: Vec<(RECT, PanelTab)>,
    action_hits: Vec<(RECT, SettingsAction)>,
    day_hits: Vec<(RECT, String)>,
    pub history_days: Vec<HistoryDayRow>,
    pub history_selected: Option<String>,
    pub history_stats: Vec<DailyStatRow>,
    pub history_session_count: usize,
    pub history_total_s: u64,
    pub history_cleaned: bool,
    pub history_note: Option<String>,
    pub settings_note: Option<(String, Instant)>,
    pub pending_export: Option<Receiver<Result<ExportResult, String>>>,
    pub pending_clear: Option<Receiver<Result<(), String>>>,
    /// 排除进程输入框当前文本（EN_CHANGE 同步）。
    pub exclude_input: String,
    /// 排除进程列表滚动起点。
    pub excl_scroll: usize,
}

impl PanelState {
    pub fn new(cfg: &Config) -> Self {
        let sort_key = ProcessSortKey::from_config_str(&cfg.ui.process_list_sort);
        Self {
            tab: PanelTab::Today,
            search: String::new(),
            sort_key,
            sort_desc: sort_key.default_desc(),
            collapsed: [false, true, true],
            expanded: None,
            scroll: 0,
            content_h: 0,
            list_top: 0,
            list_bottom: 0,
            row_hits: Vec::new(),
            header_hits: Vec::new(),
            tab_hits: Vec::new(),
            action_hits: Vec::new(),
            day_hits: Vec::new(),
            history_days: Vec::new(),
            history_selected: None,
            history_stats: Vec::new(),
            history_session_count: 0,
            history_total_s: 0,
            history_cleaned: false,
            history_note: None,
            settings_note: None,
            pending_export: None,
            pending_clear: None,
            exclude_input: String::new(),
            excl_scroll: 0,
        }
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

// ---------- 面板创建/切换 ----------

pub fn show_panel(ptr: *mut App, tab: Option<PanelTab>) {
    // 已有面板：显示并置前（不跨可能触发消息处理的调用持有可变借用）
    let existing = {
        let app = unsafe { &mut *ptr };
        match app.panel {
            Some(h) if unsafe { IsWindow(h) } != 0 => Some(h),
            Some(_) => {
                app.panel = None;
                app.panel_edit = None;
                app.panel_edit_excl = None;
                None
            }
            None => None,
        }
    };
    if let Some(h) = existing {
        unsafe {
            ShowWindow(h, SW_SHOWNORMAL);
            SetForegroundWindow(h);
        }
        if let Some(t) = tab {
            switch_tab(ptr, t);
        } else {
            unsafe {
                InvalidateRect(h, std::ptr::null(), 0);
            }
        }
        return;
    }

    let (dpi, log_path, prev_tab, search) = {
        let app = unsafe { &mut *ptr };
        (
            app.dpi,
            app.log_path.clone(),
            app.panel_state.tab,
            app.panel_state.search.clone(),
        )
    };
    let cls = wide("AppTimePanel");
    let title = wide("应用使用时间 · AppTime");
    let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
    let ex_style = 0u32;
    let mut rc = rect(0, 0, scale_px(880, dpi), scale_px(640, dpi));
    unsafe {
        AdjustWindowRectEx(&mut rc, style, 0, ex_style);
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

    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            cls.as_ptr(),
            title.as_ptr(),
            style,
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
        super::log_line(&log_path, "create panel window failed");
        return;
    }
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
    }

    // 搜索框（原生 EDIT，支持中文输入法）
    let font_ui = unsafe { (*ptr).fonts.ui };
    let edit_cls = wide("EDIT");
    let edit = unsafe {
        CreateWindowExW(
            0,
            edit_cls.as_ptr(),
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_BORDER | ES_AUTOHSCROLL | WS_TABSTOP,
            scale_px(70, dpi),
            scale_px(48, dpi),
            scale_px(240, dpi),
            scale_px(26, dpi),
            hwnd,
            EDIT_ID as usize as HMENU,
            hinstance(),
            std::ptr::null_mut(),
        )
    };
    if !edit.is_null() {
        unsafe {
            SendMessageW(edit, WM_SETFONT, font_ui as usize, 1);
        }
        if !search.is_empty() {
            let w = wide(&search);
            unsafe {
                SetWindowTextW(edit, w.as_ptr());
            }
        }
    }
    // 设置页“排除进程”输入框（与搜索框一样用原生 EDIT 以支持中文输入法）
    let excl_edit = unsafe {
        CreateWindowExW(
            0,
            edit_cls.as_ptr(),
            std::ptr::null(),
            WS_CHILD | WS_BORDER | ES_AUTOHSCROLL | WS_TABSTOP,
            0,
            0,
            scale_px(120, dpi),
            scale_px(26, dpi),
            hwnd,
            EDIT_EXCL_ID as usize as HMENU,
            hinstance(),
            std::ptr::null_mut(),
        )
    };
    if !excl_edit.is_null() {
        unsafe {
            SendMessageW(excl_edit, WM_SETFONT, font_ui as usize, 1);
        }
    }

    let new_tab = tab.unwrap_or(prev_tab);
    {
        let app = unsafe { &mut *ptr };
        app.panel = Some(hwnd);
        app.panel_edit = if edit.is_null() { None } else { Some(edit) };
        app.panel_edit_excl = if excl_edit.is_null() {
            None
        } else {
            Some(excl_edit)
        };
        app.panel_state.tab = new_tab;
        // 面板可能在上次关闭后保留输入文本；以当前配置/空输入重新开始
        app.panel_state.exclude_input.clear();
    }
    if new_tab == PanelTab::History {
        let app = unsafe { &mut *ptr };
        load_history(app, None);
    }
    update_edit_visibility(ptr);

    unsafe {
        ShowWindow(hwnd, SW_SHOWNORMAL);
        SetForegroundWindow(hwnd);
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
    // 打开面板会分配 GDI 后备位图，立即收缩一次工作集
    trim_working_set();
}

/// 设置页左右分栏：(left_x, left_w, right_x, right_w)，单位为实际像素。
fn settings_columns(app: &App, w: i32) -> (i32, i32, i32, i32) {
    let left_x = app.scale(32);
    let right_margin = app.scale(28);
    let gap = app.scale(22);
    let avail = (w - right_margin - left_x).max(app.scale(640));
    let right_w = ((avail * 43) / 100).max(app.scale(300));
    let right_x = w - right_margin - right_w;
    let left_w = (right_x - gap - left_x).max(app.scale(340));
    (left_x, left_w, right_x, right_w)
}

fn excl_add_btn_w(app: &App) -> i32 {
    app.scale(68)
}

fn excl_row_top(app: &App) -> i32 {
    app.scale(48) + app.scale(36)
}

/// 设置页排除进程输入框位置：(x, y, w, h)。
fn excl_edit_bounds(app: &App, w: i32) -> (i32, i32, i32, i32) {
    let (_, _, right_x, right_w) = settings_columns(app, w);
    let btn_w = excl_add_btn_w(app);
    let gap = app.scale(8);
    let ew = (right_w - btn_w - gap).max(app.scale(80));
    (right_x, excl_row_top(app) + app.scale(3), ew, app.scale(26))
}

fn update_edit_visibility(ptr: *mut App) {
    let app = unsafe { &mut *ptr };
    let Some(panel) = app.panel else {
        return;
    };
    let mut rc = rect(0, 0, 0, 0);
    unsafe {
        GetClientRect(panel, &mut rc);
    }
    let w = rect_w(&rc);
    let dpi = app.dpi;
    let tab = app.panel_state.tab;
    let move_edit = |edit: HWND, show: bool, x: i32, y: i32, ew: i32, eh: i32| unsafe {
        ShowWindow(edit, if show { SW_SHOW } else { SW_HIDE });
        if show {
            MoveWindow(edit, x, y, ew, eh, 1);
        }
    };
    if let Some(edit) = app.panel_edit {
        let show = tab == PanelTab::Today;
        move_edit(
            edit,
            show,
            scale_px(74, dpi),
            scale_px(47, dpi),
            scale_px(250, dpi).max(120),
            scale_px(26, dpi),
        );
    }
    if let Some(edit) = app.panel_edit_excl {
        let show = tab == PanelTab::Settings;
        let (x, y, ew, eh) = excl_edit_bounds(app, w);
        move_edit(edit, show, x, y, ew, eh);
    }
}

pub fn switch_tab(ptr: *mut App, tab: PanelTab) {
    let changed = {
        let app = unsafe { &mut *ptr };
        if app.panel_state.tab == tab {
            false
        } else {
            app.panel_state.tab = tab;
            app.panel_state.scroll = 0;
            true
        }
    };
    if !changed {
        return;
    }
    if tab == PanelTab::History {
        let app = unsafe { &mut *ptr };
        let sel = app.panel_state.history_selected.clone();
        load_history(app, sel);
    }
    update_edit_visibility(ptr);
    let panel = unsafe { (*ptr).panel };
    if let Some(h) = panel {
        unsafe {
            InvalidateRect(h, std::ptr::null(), 0);
        }
    }
}

// ---------- 历史数据加载 ----------

fn open_read_store(app: &App) -> Result<Store, String> {
    let cfg = StorageConfig {
        store_process_path: app.cfg.privacy.store_process_path,
        log_path: None,
        ..Default::default()
    };
    Store::open_existing(&app.paths.db_path, &cfg).map_err(|e| e.to_string())
}

fn load_history(app: &mut App, select_day: Option<String>) {
    let store = match open_read_store(app) {
        Ok(s) => s,
        Err(e) => {
            let state = &mut app.panel_state;
            state.history_note = Some(format!("无法读取历史数据：{e}"));
            state.history_days.clear();
            state.history_stats.clear();
            state.history_session_count = 0;
            state.history_cleaned = false;
            return;
        }
    };
    let rows = match store.daily_stats_filtered(None, None) {
        Ok(r) => r,
        Err(e) => {
            app.panel_state.history_note = Some(format!("查询历史失败：{e}"));
            return;
        }
    };
    let mut totals: BTreeMap<String, u64> = BTreeMap::new();
    for r in &rows {
        let e = totals.entry(r.day.clone()).or_insert(0);
        *e = e.saturating_add(r.duration_s.max(0) as u64);
    }
    let mut days: Vec<HistoryDayRow> = totals
        .into_iter()
        .map(|(day, total_s)| HistoryDayRow { day, total_s })
        .collect();
    days.sort_by(|a, b| b.day.cmp(&a.day));
    days.truncate(90);
    let state = &mut app.panel_state;
    state.history_note = None;
    state.history_days = days;
    let chosen = select_day
        .filter(|d| state.history_days.iter().any(|x| &x.day == d))
        .or_else(|| state.history_days.first().map(|d| d.day.clone()));
    state.history_selected = chosen.clone();
    load_history_day(state, &store, chosen);
}

fn load_history_day(state: &mut PanelState, store: &Store, day: Option<String>) {
    state.history_stats.clear();
    state.history_session_count = 0;
    state.history_total_s = 0;
    state.history_cleaned = false;
    let Some(day) = day else {
        return;
    };
    match store.daily_stats(&day) {
        Ok(mut rows) => {
            rows.sort_by(|a, b| b.duration_s.cmp(&a.duration_s));
            state.history_total_s = rows.iter().map(|r| r.duration_s.max(0) as u64).sum();
            state.history_stats = rows;
        }
        Err(e) => {
            state.history_note = Some(format!("查询 {day} 失败：{e}"));
        }
    }
    if let Ok(sessions) = store.sessions_for_day(&day) {
        state.history_session_count = sessions.len();
    }
    if let Ok(cleaned) = store.cleaned_days() {
        state.history_cleaned = cleaned.iter().any(|d| d == &day);
    }
}

fn set_async_note(app: &mut App, msg: String) {
    let now = Instant::now();
    app.panel_state.settings_note = Some((msg.clone(), now + Duration::from_secs(8)));
    app.hint = Some(super::HintState {
        text: msg,
        expires: now + Duration::from_secs(5),
    });
    super::invalidate_windows(app);
}

pub fn poll_async_results(app: &mut App) {
    // 导出结果
    let mut export_done = false;
    if let Some(rx) = &app.panel_state.pending_export {
        match rx.try_recv() {
            Ok(Ok(res)) => {
                export_done = true;
                let msg = format!(
                    "已导出 summary.csv（{} 行）与 sessions.csv（{} 行）到 {}",
                    res.summary_rows,
                    res.detail_rows,
                    app.paths.data_dir.join("exports").display()
                );
                set_async_note(app, msg);
            }
            Ok(Err(e)) => {
                export_done = true;
                set_async_note(app, format!("导出失败：{e}"));
            }
            Err(TryRecvError::Disconnected) => {
                export_done = true;
                set_async_note(app, "导出任务已结束（无结果）".to_string());
            }
            Err(TryRecvError::Empty) => {}
        }
    }
    if export_done {
        app.panel_state.pending_export = None;
    }

    // 清空数据结果
    let mut clear_done = false;
    if let Some(rx) = &app.panel_state.pending_clear {
        match rx.try_recv() {
            Ok(Ok(())) => {
                clear_done = true;
                app.seen_live_version = 0;
                set_async_note(app, "已清空全部数据并重建数据库".to_string());
            }
            Ok(Err(e)) => {
                clear_done = true;
                set_async_note(app, format!("清空数据失败：{e}"));
            }
            Err(TryRecvError::Disconnected) => {
                clear_done = true;
                set_async_note(app, "清空数据任务已结束（无结果）".to_string());
            }
            Err(TryRecvError::Empty) => {}
        }
    }
    if clear_done {
        app.panel_state.pending_clear = None;
    }
}

// ---------- 窗口过程 ----------

pub unsafe extern "system" fn panel_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_SIZE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                let need_edit = {
                    let app = &mut *ptr;
                    app.panel_edit.is_some() || app.panel_edit_excl.is_some()
                };
                if need_edit {
                    update_edit_visibility(ptr);
                }
                let app = &mut *ptr;
                let mut rc = rect(0, 0, 0, 0);
                GetClientRect(hwnd, &mut rc);
                let dpi = app.dpi;
                let list_top = scale_px(104, dpi);
                let list_bottom = (rc.bottom - scale_px(28, dpi)).max(list_top);
                app.panel_state.list_top = list_top;
                app.panel_state.list_bottom = list_bottom;
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            0
        }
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
                let mem = app.panel_back.ensure(hdc, w, h);
                if !mem.is_null() {
                    match app.panel_state.tab {
                        PanelTab::Today => draw_today(app, mem, w, h),
                        PanelTab::History => draw_history(app, mem, w, h),
                        PanelTab::Settings => draw_settings(app, mem, w, h),
                    }
                    BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
                } else {
                    fill_rect(hdc, &rc, rgb(255, 255, 255));
                }
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                let app = &mut *ptr;
                app.panel = None;
                app.panel_edit = None;
                app.panel_edit_excl = None;
                app.panel_back.release();
            }
            trim_working_set();
            0
        }
        WM_CTLCOLOREDIT => {
            let hdc = wparam as HDC;
            unsafe {
                SetTextColor(hdc, rgb(17, 24, 39));
                SetBkColor(hdc, rgb(255, 255, 255));
                GetStockObject(WHITE_BRUSH as i32) as LRESULT
            }
        }
        WM_COMMAND => {
            let id = wparam & 0xFFFF;
            let code = ((wparam >> 16) & 0xFFFF) as u16;
            if id == EDIT_ID && code == EN_CHANGE {
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
                if !ptr.is_null() {
                    let app = &mut *ptr;
                    if let Some(edit) = app.panel_edit {
                        app.panel_state.search = window_text(edit);
                        app.panel_state.scroll = 0;
                        app.panel_state.expanded = None;
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                }
            } else if id == EDIT_EXCL_ID && code == EN_CHANGE {
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
                if !ptr.is_null() {
                    let app = &mut *ptr;
                    if let Some(edit) = app.panel_edit_excl {
                        app.panel_state.exclude_input = window_text(edit);
                    }
                }
            }
            0
        }
        WM_MOUSEWHEEL => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                let app = &mut *ptr;
                let delta = ((wparam >> 16) & 0xFFFF) as u16 as i16 as i32;
                match app.panel_state.tab {
                    PanelTab::Today => {
                        let step = (delta / 120) * scale_px(28, app.dpi) * 3;
                        app.panel_state.scroll -= step;
                        clamp_scroll(app);
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    PanelTab::Settings => {
                        let total = app.cfg.privacy.exclude_processes.len();
                        let max_scroll = total.saturating_sub(EXCL_VISIBLE_ROWS);
                        let next = if delta > 0 {
                            app.panel_state.excl_scroll.saturating_sub(1)
                        } else if delta < 0 {
                            (app.panel_state.excl_scroll + 1).min(max_scroll)
                        } else {
                            app.panel_state.excl_scroll
                        };
                        if next != app.panel_state.excl_scroll {
                            app.panel_state.excl_scroll = next;
                            InvalidateRect(hwnd, std::ptr::null(), 0);
                        }
                    }
                    PanelTab::History => {}
                }
            }
            0
        }
        WM_LBUTTONDOWN => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                let (x, y) = lparam_xy(lparam);
                on_panel_click(ptr, x, y);
            }
            0
        }
        WM_LBUTTONDBLCLK => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                let (x, y) = lparam_xy(lparam);
                on_panel_double_click(ptr, hwnd, x, y);
            }
            0
        }
        WM_RBUTTONUP => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                let (x, y) = lparam_xy(lparam);
                on_panel_right_click(ptr, hwnd, x, y);
            }
            0
        }
        WM_KEYDOWN => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() && wparam as u32 == VK_ESCAPE {
                let app = &mut *ptr;
                if app.panel_state.tab != PanelTab::Today {
                    switch_tab(ptr, PanelTab::Today);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn clamp_scroll(app: &mut App) {
    let st = &mut app.panel_state;
    let view_h = (st.list_bottom - st.list_top).max(1);
    let max_scroll = (st.content_h - view_h).max(0);
    if st.scroll > max_scroll {
        st.scroll = max_scroll;
    }
    if st.scroll < 0 {
        st.scroll = 0;
    }
}

fn hit_row(st: &PanelState, y: i32) -> Option<RowKind> {
    if y < st.list_top || y >= st.list_bottom {
        return None;
    }
    st.row_hits
        .iter()
        .find(|h| y >= h.y0 && y < h.y1)
        .map(|h| h.kind)
}

fn on_panel_click(ptr: *mut App, x: i32, y: i32) {
    // 先在短借用内完成命中测试，再按动作分发（避免在可能触发重入的调用期间持有借用）
    enum ClickAction {
        SwitchTab(PanelTab),
        Sort(ProcessSortKey),
        ToggleRow(RowKind),
        SelectDay(String),
        Settings(SettingsAction),
        None,
    }
    let action = {
        let app = unsafe { &mut *ptr };
        let mut hit = ClickAction::None;
        for (r, t) in &app.panel_state.tab_hits {
            if point_in(r, x, y) {
                hit = ClickAction::SwitchTab(*t);
                break;
            }
        }
        if matches!(hit, ClickAction::None) {
            match app.panel_state.tab {
                PanelTab::Today => {
                    for (r, key) in &app.panel_state.header_hits {
                        if point_in(r, x, y) {
                            hit = ClickAction::Sort(*key);
                            break;
                        }
                    }
                    if matches!(hit, ClickAction::None) {
                        if let Some(kind) = hit_row(&app.panel_state, y) {
                            hit = ClickAction::ToggleRow(kind);
                        }
                    }
                }
                PanelTab::History => {
                    for (r, day) in &app.panel_state.day_hits {
                        if point_in(r, x, y) {
                            hit = ClickAction::SelectDay(day.clone());
                            break;
                        }
                    }
                }
                PanelTab::Settings => {
                    if let Some((_, a)) = app
                        .panel_state
                        .action_hits
                        .iter()
                        .find(|(r, _)| point_in(r, x, y))
                    {
                        hit = ClickAction::Settings(*a);
                    }
                }
            }
        }
        hit
    };
    match action {
        ClickAction::SwitchTab(t) => switch_tab(ptr, t),
        ClickAction::Sort(key) => {
            let app = unsafe { &mut *ptr };
            let st = &mut app.panel_state;
            if st.sort_key == key {
                st.sort_desc = !st.sort_desc;
            } else {
                st.sort_key = key;
                st.sort_desc = key.default_desc();
            }
            st.scroll = 0;
            if let Some(h) = app.panel {
                unsafe {
                    InvalidateRect(h, std::ptr::null(), 0);
                }
            }
        }
        ClickAction::ToggleRow(kind) => {
            let app = unsafe { &mut *ptr };
            match kind {
                RowKind::Group(g) => {
                    let idx = group_kind_order(g) as usize;
                    app.panel_state.collapsed[idx] = !app.panel_state.collapsed[idx];
                }
                RowKind::Process(i) => {
                    let key = app
                        .live
                        .snapshot()
                        .processes
                        .get(i)
                        .map(|r| process_key(&r.process_name));
                    if let Some(key) = key {
                        if app.panel_state.expanded.as_deref() == Some(key.as_str()) {
                            app.panel_state.expanded = None;
                        } else {
                            app.panel_state.expanded = Some(key);
                        }
                    }
                }
                RowKind::Pid(_, _) => {}
            }
            clamp_scroll(app);
            if let Some(h) = app.panel {
                unsafe {
                    InvalidateRect(h, std::ptr::null(), 0);
                }
            }
        }
        ClickAction::SelectDay(day) => {
            let app = unsafe { &mut *ptr };
            app.panel_state.history_selected = Some(day.clone());
            let loaded = open_read_store(app)
                .ok()
                .map(|store| {
                    load_history_day(&mut app.panel_state, &store, Some(day));
                })
                .is_some();
            let _ = loaded;
            if let Some(h) = app.panel {
                unsafe {
                    InvalidateRect(h, std::ptr::null(), 0);
                }
            }
        }
        ClickAction::Settings(act) => handle_settings_action(ptr, act),
        ClickAction::None => {}
    }
}

fn on_panel_double_click(ptr: *mut App, hwnd: HWND, x: i32, y: i32) {
    let (name, pid, display, kind) = {
        let app = unsafe { &mut *ptr };
        if app.panel_state.tab != PanelTab::Today {
            return;
        }
        let Some(kind) = hit_row(&app.panel_state, y) else {
            return;
        };
        let live = app.live.snapshot();
        match kind {
            RowKind::Process(i) => match live.processes.get(i) {
                Some(r) => {
                    let pid = if r.pids.len() == 1 {
                        Some(r.pids[0].pid)
                    } else {
                        None
                    };
                    (
                        r.process_name.clone(),
                        pid,
                        Some(r.display_name.clone()),
                        kind,
                    )
                }
                None => return,
            },
            RowKind::Pid(i, pj) => match live.processes.get(i) {
                Some(r) => match r.pids.get(pj) {
                    Some(p) => (
                        r.process_name.clone(),
                        Some(p.pid),
                        Some(r.display_name.clone()),
                        kind,
                    ),
                    None => return,
                },
                None => return,
            },
            RowKind::Group(_) => return,
        }
    };
    let _ = kind;
    let _ = (x, y);
    let app = unsafe { &mut *ptr };
    trigger_jump(app, &name, pid, display.as_deref(), hwnd);
}

fn on_panel_right_click(ptr: *mut App, hwnd: HWND, x: i32, y: i32) {
    // 读取行信息后释放借用，弹出菜单（TrackPopupMenu 会泵消息）
    let (name, pid, display, row_kind, key, screen_pt) = {
        let app = unsafe { &mut *ptr };
        if app.panel_state.tab != PanelTab::Today {
            return;
        }
        let Some(kind) = hit_row(&app.panel_state, y) else {
            return;
        };
        let live = app.live.snapshot();
        let (idx, pidx) = match kind {
            RowKind::Process(i) => (i, None),
            RowKind::Pid(i, pj) => (i, Some(pj)),
            RowKind::Group(_) => return,
        };
        let Some(row) = live.processes.get(idx) else {
            return;
        };
        let (pid, display_name) = match pidx {
            Some(pj) => match row.pids.get(pj) {
                Some(p) => (Some(p.pid), Some(row.display_name.clone())),
                None => (None, Some(row.display_name.clone())),
            },
            None => (
                if row.pids.len() == 1 {
                    Some(row.pids[0].pid)
                } else {
                    None
                },
                Some(row.display_name.clone()),
            ),
        };
        let mut pt = POINT { x, y };
        unsafe {
            ClientToScreen(hwnd, &mut pt);
        }
        (
            row.process_name.clone(),
            pid,
            display_name,
            kind,
            process_key(&row.process_name),
            pt,
        )
    };
    let items = vec![
        (1usize, "在任务管理器中查看".to_string(), true),
        (2usize, "展开/收起 PID 明细".to_string(), true),
    ];
    let cmd = show_popup_menu(hwnd, &items, screen_pt.x, screen_pt.y);
    let app = unsafe { &mut *ptr };
    match cmd {
        1 => trigger_jump(app, &name, pid, display.as_deref(), hwnd),
        2 => {
            if app.panel_state.expanded.as_deref() == Some(key.as_str()) {
                app.panel_state.expanded = None;
            } else {
                app.panel_state.expanded = Some(key);
            }
            unsafe {
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
        }
        _ => {
            let _ = row_kind;
        }
    }
}

fn handle_settings_action(ptr: *mut App, action: SettingsAction) {
    match action {
        SettingsAction::ToggleWidget => {
            super::toggle_widget(ptr);
        }
        SettingsAction::ToggleWidgetTopmost => {
            let to_topmost = {
                let app = unsafe { &*ptr };
                app.cfg.ui.widget_layer != "topmost"
            };
            super::set_widget_layer(ptr, to_topmost);
            let app = unsafe { &mut *ptr };
            super::invalidate_windows(app);
        }
        SettingsAction::ToggleShowBackground => {
            let app = unsafe { &mut *ptr };
            app.cfg.metrics.show_background_processes = !app.cfg.metrics.show_background_processes;
            super::save_config(app);
            super::invalidate_windows(app);
        }
        SettingsAction::ToggleAutoCleanup => {
            let app = unsafe { &mut *ptr };
            app.cfg.retention.auto_cleanup = !app.cfg.retention.auto_cleanup;
            super::save_config(app);
            super::invalidate_windows(app);
        }
        SettingsAction::ToggleMediaStatus => {
            let app = unsafe { &mut *ptr };
            app.cfg.advanced.media_status_detection = !app.cfg.advanced.media_status_detection;
            super::save_config(app);
            super::invalidate_windows(app);
        }
        SettingsAction::SampleMinus | SettingsAction::SamplePlus => {
            let app = unsafe { &mut *ptr };
            let step: u64 = 500;
            let cur = app.cfg.general.sample_interval_ms;
            let next = if action == SettingsAction::SamplePlus {
                cur.saturating_add(step)
            } else {
                cur.saturating_sub(step).max(500)
            };
            app.cfg.general.sample_interval_ms = next;
            app.cfg.sanitize();
            super::save_config(app);
            super::invalidate_windows(app);
        }
        SettingsAction::IdleMinus | SettingsAction::IdlePlus => {
            let app = unsafe { &mut *ptr };
            let step: u64 = 5;
            let cur = app.cfg.general.idle_threshold_s;
            let next = if action == SettingsAction::IdlePlus {
                cur.saturating_add(step).min(3600)
            } else {
                cur.saturating_sub(step)
            };
            app.cfg.general.idle_threshold_s = next;
            super::save_config(app);
            super::invalidate_windows(app);
        }
        SettingsAction::TopNMinus | SettingsAction::TopNPlus => {
            let app = unsafe { &mut *ptr };
            let cur = app.cfg.ui.widget_show_top_n;
            let next = if action == SettingsAction::TopNPlus {
                cur.saturating_add(1).min(10)
            } else {
                cur.saturating_sub(1)
            };
            app.cfg.ui.widget_show_top_n = next;
            super::save_config(app);
            super::widget::apply_config(ptr);
            super::invalidate_windows(app);
        }
        SettingsAction::OpacityMinus | SettingsAction::OpacityPlus => {
            let app = unsafe { &mut *ptr };
            let delta = 0.05;
            let cur = app.cfg.ui.widget_opacity;
            let next = if action == SettingsAction::OpacityPlus {
                (cur + delta).min(1.0)
            } else {
                (cur - delta).max(0.2)
            };
            app.cfg.ui.widget_opacity = next;
            super::save_config(app);
            super::widget::apply_config(ptr);
            super::invalidate_windows(app);
        }
        SettingsAction::ToggleAutostart => handle_autostart_toggle(ptr),
        SettingsAction::ReenableAutostart => enable_autostart(ptr, true),
        SettingsAction::ExcludeAdd => handle_exclude_add(ptr),
        SettingsAction::ExcludeRemove(idx) => handle_exclude_remove(ptr, idx),
        SettingsAction::ExportCsv => {
            let app = unsafe { &mut *ptr };
            let rx = super::spawn_export(app);
            app.panel_state.pending_export = Some(rx);
            app.panel_state.settings_note = Some((
                "正在导出 CSV 到数据目录 exports/ …".to_string(),
                Instant::now() + Duration::from_secs(10),
            ));
            super::invalidate_windows(app);
        }
        SettingsAction::ClearAll => {
            let controller = unsafe { (*ptr).controller };
            let text = wide("确定清空全部使用时间数据吗？\n\n将删除数据库并重建（日汇总与明细全部清除），不可恢复。");
            let caption = wide("清空全部数据");
            let ret = unsafe {
                MessageBoxW(
                    controller,
                    text.as_ptr(),
                    caption.as_ptr(),
                    MB_YESNO | MB_ICONWARNING,
                )
            };
            if ret == IDYES {
                let app = unsafe { &mut *ptr };
                let rx = super::send_clear_all(app);
                app.panel_state.pending_clear = Some(rx);
                app.panel_state.settings_note = Some((
                    "正在清空数据…".to_string(),
                    Instant::now() + Duration::from_secs(10),
                ));
                super::invalidate_windows(app);
            }
        }
    }
}

fn handle_autostart_toggle(ptr: *mut App) {
    let app = unsafe { &mut *ptr };
    if !app.autostart_state.available {
        let reason = app
            .autostart_state
            .unavailable_reason
            .clone()
            .unwrap_or_else(|| "不可用".to_string());
        super::set_hint(app, format!("未管理系统启动项：{reason}"), 3);
        return;
    }
    if app.autostart_state.effective_enabled {
        match crate::autostart::disable(&app.autostart_keys) {
            Ok(()) => {
                app.cfg.general.start_on_login = false;
                super::save_config(app);
                let value_name = app.autostart_keys.value_name.clone();
                super::log_line(
                    &app.log_path,
                    &format!("autostart disabled by user value_name={value_name}"),
                );
                super::refresh_autostart_state(app);
                app.panel_state.settings_note = Some((
                    "已关闭开机自启：已删除 Run 与 StartupApproved 项".to_string(),
                    Instant::now() + Duration::from_secs(8),
                ));
                super::set_hint(app, "已关闭开机自启并移除系统启动项", 3);
            }
            Err(e) => {
                super::log_line(&app.log_path, &format!("autostart disable failed: {e}"));
                super::set_hint(app, format!("关闭开机自启失败：{e}"), 4);
            }
        }
    } else {
        enable_autostart(ptr, false);
    }
}

fn enable_autostart(ptr: *mut App, reenable: bool) {
    let app = unsafe { &mut *ptr };
    if !app.autostart_state.available {
        let reason = app
            .autostart_state
            .unavailable_reason
            .clone()
            .unwrap_or_else(|| "不可用".to_string());
        super::set_hint(app, format!("未管理系统启动项：{reason}"), 3);
        return;
    }
    let expected = app.autostart_expected.clone();
    match crate::autostart::enable(&app.autostart_keys, &expected) {
        Ok(()) => {
            app.cfg.general.start_on_login = true;
            super::save_config(app);
            let value_name = app.autostart_keys.value_name.clone();
            let verb = if reenable { "re-enabled" } else { "enabled" };
            super::log_line(
                &app.log_path,
                &format!("autostart {verb} by user value_name={value_name} command={expected}"),
            );
            super::refresh_autostart_state(app);
            let note = if reenable {
                "已重新启用开机自启（已清除系统禁用状态）"
            } else {
                "已开启开机自启（登录后静默启动）"
            };
            app.panel_state.settings_note = Some((
                format!("{note}：Run 项已写入并清除禁用标记"),
                Instant::now() + Duration::from_secs(8),
            ));
            super::set_hint(app, note, 3);
        }
        Err(e) => {
            super::log_line(&app.log_path, &format!("autostart enable failed: {e}"));
            super::set_hint(app, format!("开启开机自启失败：{e}"), 4);
        }
    }
}

fn handle_exclude_add(ptr: *mut App) {
    // 短借用：读取输入框文本与现有排除列表
    let (raw, existing, edit_hwnd) = {
        let app = unsafe { &mut *ptr };
        let raw = match app.panel_edit_excl {
            Some(h) => {
                let text = window_text(h);
                if text.trim().is_empty() {
                    app.panel_state.exclude_input.clone()
                } else {
                    text
                }
            }
            None => app.panel_state.exclude_input.clone(),
        };
        (
            raw,
            app.cfg.privacy.exclude_processes.clone(),
            app.panel_edit_excl,
        )
    };
    let mut added: Vec<String> = Vec::new();
    let mut dup: Vec<String> = Vec::new();
    for part in
        raw.split(|c: char| matches!(c, ',' | ';' | '，' | '；' | '\n' | '\r' | '\t' | ' ' | '、'))
    {
        let mut name = part.trim().trim_matches('"').trim().to_string();
        if name.is_empty() {
            continue;
        }
        if !name.contains('.') {
            name.push_str(".exe");
        }
        let key = name.to_lowercase();
        let already = existing.iter().any(|x| x.to_lowercase() == key)
            || added.iter().any(|x| x.to_lowercase() == key);
        if already {
            dup.push(name);
        } else {
            added.push(name);
        }
    }
    if added.is_empty() {
        let app = unsafe { &mut *ptr };
        let msg = if dup.is_empty() {
            "请输入要排除的进程名（如 notepad.exe）".to_string()
        } else {
            format!("已在排除列表：{}", dup.join(", "))
        };
        super::set_hint(app, msg, 3);
        return;
    }
    // 落盘并通知采集线程热更新（不跨 Win32 消息调用持有借用）
    let total = {
        let app = unsafe { &mut *ptr };
        app.cfg
            .privacy
            .exclude_processes
            .extend(added.iter().cloned());
        app.cfg.sanitize();
        super::save_config(app);
        let total = app.cfg.privacy.exclude_processes.len();
        super::log_line(
            &app.log_path,
            &format!(
                "exclude processes added=[{}] total={}",
                added.join(","),
                total
            ),
        );
        total
    };
    // 清空输入框（SetWindowTextW 会同步触发 EN_CHANGE 回到本窗口过程，此时不持有可变借用）
    if let Some(h) = edit_hwnd {
        let empty = wide("");
        unsafe {
            SetWindowTextW(h, empty.as_ptr());
        }
    }
    let app = unsafe { &mut *ptr };
    app.panel_state.exclude_input.clear();
    let max_scroll = total.saturating_sub(EXCL_VISIBLE_ROWS);
    if app.panel_state.excl_scroll > max_scroll {
        app.panel_state.excl_scroll = max_scroll;
    }
    let msg = format!("已添加排除进程：{}（立即生效）", added.join(", "));
    app.panel_state.settings_note = Some((msg.clone(), Instant::now() + Duration::from_secs(8)));
    super::set_hint(app, msg, 3);
    super::invalidate_windows(app);
}

fn handle_exclude_remove(ptr: *mut App, idx: usize) {
    let app = unsafe { &mut *ptr };
    if idx >= app.cfg.privacy.exclude_processes.len() {
        return;
    }
    let removed = app.cfg.privacy.exclude_processes.remove(idx);
    app.cfg.sanitize();
    super::save_config(app);
    let total = app.cfg.privacy.exclude_processes.len();
    super::log_line(
        &app.log_path,
        &format!("exclude process removed name={removed} total={total}"),
    );
    let max_scroll = total.saturating_sub(EXCL_VISIBLE_ROWS);
    if app.panel_state.excl_scroll > max_scroll {
        app.panel_state.excl_scroll = max_scroll;
    }
    let msg = format!("已移除排除进程：{removed}（立即生效）");
    app.panel_state.settings_note = Some((msg.clone(), Instant::now() + Duration::from_secs(8)));
    super::set_hint(app, msg, 3);
    super::invalidate_windows(app);
}

// ---------- 绘制：公共部分 ----------

fn c_text() -> COLORREF {
    rgb(17, 24, 39)
}
fn c_muted() -> COLORREF {
    rgb(107, 114, 128)
}
fn c_border() -> COLORREF {
    rgb(229, 231, 235)
}
fn c_blue() -> COLORREF {
    rgb(37, 99, 235)
}

fn draw_top_bar(app: &mut App, hdc: HDC, w: i32, h: i32, live: &crate::live::LiveState) {
    let font_title = app.fonts.title;
    let font_bold = app.fonts.bold;
    let font_ui = app.fonts.ui;
    let font_small = app.fonts.small;
    let top_h = app.scale(44);
    fill_rect(hdc, &rect(0, 0, w, h), rgb(255, 255, 255));

    // 右侧标签页（先算位置，左侧主信息区不得覆盖标签页）
    let tabs = [
        (PanelTab::Today, "今日"),
        (PanelTab::History, "历史"),
        (PanelTab::Settings, "设置"),
    ];
    let tab_w = app.scale(58);
    let tab_h = app.scale(28);
    let gap = app.scale(4);
    let total_w = tab_w * 3 + gap * 2;
    let tabs_left = w - app.scale(16) - total_w;
    let content_left = app.scale(16);
    let content_right = tabs_left - app.scale(12);

    // 主位置：当前前台应用（应用名 + 今日累计时长 + 今日第一次开始使用时刻）。
    // 已按 1.4.0 要求移除「今日合计」；今日累计随每秒刷新，切走/后台仍继续增长。
    let row1_rc = rect(content_left, app.scale(2), content_right, app.scale(26));
    let row2_y0 = app.scale(23);
    let row2_y1 = app.scale(42);
    let row2_cy = (row2_y0 + row2_y1) / 2;
    let dot_r = app.scale(5).max(3);
    let state_text = state_label(live.state, live.media_playing);
    let note_w = text_width(hdc, crate::live::TIMING_NOTE, font_small);
    let mut row2_x = content_left;

    if let Some(cur) = &live.current {
        let display = if cur.display_name.trim().is_empty() {
            cur.name.as_str()
        } else {
            cur.display_name.as_str()
        };
        let dur_text = format!("今日 {}", format_duration(cur.today_duration_s));
        // 时长用醒目的主字号；若与长应用名挤在一起则降一级字号
        let avail = (content_right - content_left).max(app.scale(120));
        let dur_font = if text_width(hdc, &dur_text, font_title) * 100 / avail.max(1) <= 55 {
            font_title
        } else {
            font_bold
        };
        let dur_w = text_width(hdc, &dur_text, dur_font);
        let dur_rc = rect(
            content_right - dur_w - app.scale(2),
            app.scale(2),
            content_right,
            app.scale(26),
        );
        draw_text(hdc, &dur_text, &dur_rc, c_blue(), DT_RIGHT, dur_font);
        let name_rc = rect(
            content_left,
            app.scale(2),
            (content_right - dur_w - app.scale(10)).max(content_left + app.scale(40)),
            app.scale(26),
        );
        draw_text(hdc, display, &name_rc, c_text(), DT_LEFT, font_title);

        // 第二行：开始时间 + 状态 + 口径说明
        let start_text = format!(
            "开始 {}",
            format_start_time(
                cur.today_first_used_utc_ms,
                &live.today_day,
                live.local_offset_sec
            )
        );
        let start_w = text_width(hdc, &start_text, font_small);
        let start_rc = rect(row2_x, row2_y0, row2_x + start_w + app.scale(4), row2_y1);
        draw_text(hdc, &start_text, &start_rc, c_muted(), DT_LEFT, font_small);
        row2_x += start_w + app.scale(14);
    } else {
        draw_text(hdc, "暂无前台应用", &row1_rc, c_text(), DT_LEFT, font_title);
    }

    // 状态点 + 状态文案 + 新计时口径说明
    let dot_x = row2_x + dot_r;
    fill_circle(
        hdc,
        dot_x,
        row2_cy,
        dot_r,
        super::state_color(live.state, live.media_playing),
    );
    let state_x = row2_x + dot_r * 2 + app.scale(6);
    let state_w = text_width(hdc, state_text, font_small);
    let state_rc = rect(
        state_x,
        row2_y0,
        (state_x + state_w + app.scale(4)).min(content_right),
        row2_y1,
    );
    draw_text(hdc, state_text, &state_rc, c_muted(), DT_LEFT, font_small);
    let note_x = state_x + state_w + app.scale(14);
    if note_x + note_w <= content_right {
        let note_rc = rect(note_x, row2_y0, note_x + note_w + app.scale(2), row2_y1);
        draw_text(
            hdc,
            crate::live::TIMING_NOTE,
            &note_rc,
            c_muted(),
            DT_LEFT,
            font_small,
        );
    }

    let tab_y = (top_h - tab_h) / 2;
    app.panel_state.tab_hits.clear();
    for (i, (tab, label)) in tabs.iter().enumerate() {
        let x0 = tabs_left + i as i32 * (tab_w + gap);
        let r = rect(x0, tab_y, x0 + tab_w, tab_y + tab_h);
        let active = app.panel_state.tab == *tab;
        if active {
            fill_round_rect(hdc, &r, app.scale(6), rgb(239, 246, 255), None);
        }
        let color = if active { c_blue() } else { c_muted() };
        draw_text(
            hdc,
            label,
            &r,
            color,
            DT_CENTER,
            if active { font_bold } else { font_ui },
        );
        app.panel_state.tab_hits.push((r, *tab));
    }
    // 顶栏下边框
    fill_rect(hdc, &rect(0, top_h - 1, w, top_h), c_border());

    // 今日页工具栏：搜索标签 + 排序/进程数说明
    if app.panel_state.tab == PanelTab::Today {
        let label_rc = rect(app.scale(16), app.scale(47), app.scale(70), app.scale(73));
        draw_text(hdc, "搜索", &label_rc, c_muted(), DT_LEFT, font_small);
        let count = live.processes.len();
        let right_text = format!("共 {} 个进程 · 指标每 2s 刷新", count);
        let right_rc = rect(
            w - app.scale(300),
            app.scale(47),
            w - app.scale(16),
            app.scale(73),
        );
        draw_text(hdc, &right_text, &right_rc, c_muted(), DT_RIGHT, font_small);
    }
    let _ = h;
}

fn column_bounds(app: &App, w: i32) -> (i32, i32, i32, i32, i32, i32) {
    // 返回 (name_left, dur_left, cpu_left, mem_left, mem_right, name_right)
    let left = app.scale(16);
    let right = w - app.scale(16);
    let mem_w = app.scale(105);
    let cpu_w = app.scale(78);
    let dur_w = app.scale(128);
    let mem_left = right - mem_w;
    let cpu_left = mem_left - cpu_w;
    let dur_left = cpu_left - dur_w;
    (
        left,
        dur_left,
        cpu_left,
        mem_left,
        right,
        dur_left - app.scale(8),
    )
}

fn draw_today_columns(app: &mut App, hdc: HDC, w: i32, y0: i32) {
    let font_bold = app.fonts.bold;
    let font_small = app.fonts.small;
    let (name_left, dur_left, cpu_left, mem_left, mem_right, name_right) = column_bounds(app, w);
    let header_h = app.scale(28);
    let y1 = y0 + header_h;
    fill_rect(hdc, &rect(0, y0, w, y1), rgb(249, 250, 251));
    fill_rect(hdc, &rect(0, y1 - 1, w, y1), c_border());
    let hdr_rc = |l: i32, r: i32| rect(l, y0, r, y1);
    let mut hits: Vec<(RECT, ProcessSortKey)> = Vec::new();

    let draw_col = |hdc: HDC,
                    r: RECT,
                    label: &str,
                    key: ProcessSortKey,
                    align: u32,
                    hits: &mut Vec<(RECT, ProcessSortKey)>| {
        let active = app.panel_state.sort_key == key;
        let color = if active { c_text() } else { c_muted() };
        draw_text(
            hdc,
            label,
            &r,
            color,
            align,
            if active { font_bold } else { font_small },
        );
        if active {
            let cx = if align == DT_RIGHT {
                r.left + app.scale(8)
            } else {
                r.right - app.scale(10)
            };
            fill_triangle(
                hdc,
                cx,
                (r.top + r.bottom) / 2,
                app.scale(4),
                !app.panel_state.sort_desc,
                c_blue(),
            );
        }
        hits.push((r, key));
    };

    draw_col(
        hdc,
        hdr_rc(name_left, name_right),
        "进程名",
        ProcessSortKey::Name,
        DT_LEFT,
        &mut hits,
    );
    // 时长列标题带排序箭头，右侧留箭头空间
    let dur_rc = hdr_rc(dur_left, cpu_left - app.scale(4));
    draw_col(
        hdc,
        dur_rc,
        "今日使用时长",
        ProcessSortKey::Duration,
        DT_RIGHT,
        &mut hits,
    );
    draw_col(
        hdc,
        hdr_rc(cpu_left, mem_left - app.scale(4)),
        "CPU",
        ProcessSortKey::Cpu,
        DT_RIGHT,
        &mut hits,
    );
    draw_col(
        hdc,
        hdr_rc(mem_left, mem_right),
        "内存",
        ProcessSortKey::Memory,
        DT_RIGHT,
        &mut hits,
    );
    app.panel_state.header_hits = hits;
}

fn draw_status_bar(app: &mut App, hdc: HDC, w: i32, h: i32, live: &crate::live::LiveState) {
    let bar_h = app.scale(28);
    let y0 = h - bar_h;
    fill_rect(hdc, &rect(0, y0, w, h), rgb(249, 250, 251));
    fill_rect(hdc, &rect(0, y0, w, y0 + 1), c_border());
    let font_ui = app.fonts.ui;
    let font_small = app.fonts.small;
    let now = Instant::now();
    let hint = app
        .hint
        .as_ref()
        .filter(|hh| hh.expires > now)
        .map(|hh| hh.text.clone());
    let hint_some = hint.is_some();
    let (text, color) = if let Some(msg) = hint {
        (msg, c_blue())
    } else {
        let cur = live
            .current
            .as_ref()
            .map(|c| format!("当前：{}", c.name))
            .unwrap_or_else(|| format!("当前：{}", state_label(live.state, live.media_playing)));
        (
            format!(
                "{cur} · 双击行跳转任务管理器 · 右键查看更多 · 数据仅存本机（不记录标题/网址）"
            ),
            c_muted(),
        )
    };
    let has_hint = hint_some;
    let rc = rect(app.scale(16), y0, w - app.scale(16), h);
    draw_text(
        hdc,
        &text,
        &rc,
        color,
        DT_LEFT,
        if has_hint { font_ui } else { font_small },
    );
}

enum DisplayItem {
    Group(ProcessGroupKind, usize, u32),
    Process(usize),
    Pid(usize, usize),
}

fn build_display_items(app: &App, live: &crate::live::LiveState) -> (Vec<DisplayItem>, Vec<usize>) {
    let cfg = &app.cfg;
    let st = &app.panel_state;
    let show_bg = group_filter(cfg);
    let mut indices = visible_row_indices(&live.processes, &st.search, show_bg);
    sort_row_indices(&live.processes, &mut indices, st.sort_key, st.sort_desc);
    let search_active = !st.search.trim().is_empty();
    let mut items: Vec<DisplayItem> = Vec::new();
    for kind in [
        ProcessGroupKind::App,
        ProcessGroupKind::Background,
        ProcessGroupKind::Windows,
    ] {
        let group_idx = group_kind_order(kind) as usize;
        let group_rows: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| live.processes[i].group_kind == kind)
            .collect();
        if group_rows.is_empty() {
            continue;
        }
        let total: u32 = group_rows
            .iter()
            .map(|&i| live.processes[i].today_duration_s)
            .fold(0u32, |a, b| a.saturating_add(b));
        items.push(DisplayItem::Group(kind, group_rows.len(), total));
        let collapsed = !search_active && st.collapsed[group_idx];
        if collapsed {
            continue;
        }
        for i in group_rows {
            items.push(DisplayItem::Process(i));
            let key = process_key(&live.processes[i].process_name);
            if st.expanded.as_deref() == Some(key.as_str()) {
                for pj in 0..live.processes[i].pids.len() {
                    items.push(DisplayItem::Pid(i, pj));
                }
            }
        }
    }
    let _ = &mut indices;
    (items, indices)
}

fn draw_today(app: &mut App, hdc: HDC, w: i32, h: i32) {
    let live = app.live.snapshot();
    draw_top_bar(app, hdc, w, h, &live);

    let top_bar = app.scale(44);
    let toolbar_h = app.scale(34);
    let header_h = app.scale(28);
    let list_top = top_bar + toolbar_h + header_h;
    let status_h = app.scale(28);
    let list_bottom = (h - status_h).max(list_top);

    let font_ui = app.fonts.ui;
    let font_bold = app.fonts.bold;
    let font_small = app.fonts.small;

    // 列头
    draw_today_columns(app, hdc, w, top_bar + toolbar_h);

    // 构建显示项
    let (items, _) = build_display_items(app, &live);
    let group_h = app.scale(30);
    let row_h = app.scale(28);
    let pid_h = app.scale(22);
    let mut content_h = 0i32;
    for item in &items {
        content_h += match item {
            DisplayItem::Group(_, _, _) => group_h,
            DisplayItem::Process(_) => row_h,
            DisplayItem::Pid(_, _) => pid_h,
        };
    }
    let view_h = (list_bottom - list_top).max(1);
    let max_scroll = (content_h - view_h).max(0);
    if app.panel_state.scroll > max_scroll {
        app.panel_state.scroll = max_scroll;
    }
    if app.panel_state.scroll < 0 {
        app.panel_state.scroll = 0;
    }
    app.panel_state.content_h = content_h;
    app.panel_state.list_top = list_top;
    app.panel_state.list_bottom = list_bottom;

    let scroll = app.panel_state.scroll;
    let (name_left, dur_left, cpu_left, mem_left, mem_right, name_right) = column_bounds(app, w);
    let icon_sz = app.scale(16);

    let mut row_hits: Vec<RowHit> = Vec::new();
    let mut icon_requests = 0usize;
    // 裁剪到列表区域
    let saved = unsafe { SaveDC(hdc) };
    unsafe {
        IntersectClipRect(hdc, 0, list_top, w, list_bottom);
    }
    let mut y = list_top - scroll;
    for item in &items {
        let h_item = match item {
            DisplayItem::Group(_, _, _) => group_h,
            DisplayItem::Process(_) => row_h,
            DisplayItem::Pid(_, _) => pid_h,
        };
        let y0 = y;
        let y1 = y + h_item;
        y = y1;
        if y1 <= list_top || y0 >= list_bottom {
            // 仍记录不可见项不参与命中
            continue;
        }
        match item {
            DisplayItem::Group(kind, count, total) => {
                let r = rect(0, y0, w, y1);
                fill_rect(hdc, &r, rgb(243, 244, 246));
                fill_rect(hdc, &rect(0, y1 - 1, w, y1), c_border());
                let gi = group_kind_order(*kind) as usize;
                let search_active = !app.panel_state.search.trim().is_empty();
                let collapsed = !search_active && app.panel_state.collapsed[gi];
                let arrow_cx = app.scale(18);
                let arrow_cy = (y0 + y1) / 2;
                fill_triangle(hdc, arrow_cx, arrow_cy, app.scale(4), !collapsed, c_muted());
                let title = format!("{}  ({})", group_title(*kind), count);
                let title_rc = rect(app.scale(32), y0, w - app.scale(140), y1);
                draw_text(hdc, &title, &title_rc, c_text(), DT_LEFT, font_bold);
                let total_rc = rect(w - app.scale(140), y0, w - app.scale(16), y1);
                draw_text(
                    hdc,
                    &format!("合计 {}", format_duration_compact(*total)),
                    &total_rc,
                    c_muted(),
                    DT_RIGHT,
                    font_small,
                );
                row_hits.push(RowHit {
                    y0,
                    y1,
                    kind: RowKind::Group(*kind),
                });
            }
            DisplayItem::Process(i) => {
                let Some(row) = live.processes.get(*i) else {
                    continue;
                };
                let r = rect(0, y0, w, y1);
                if row.is_foreground {
                    fill_rect(hdc, &r, rgb(232, 242, 255));
                    fill_rect(hdc, &rect(0, y0, app.scale(3), y1), c_blue());
                } else {
                    fill_rect(hdc, &r, rgb(255, 255, 255));
                }
                fill_rect(hdc, &rect(0, y1 - 1, w, y1), rgb(243, 244, 246));

                // 进程图标（异步加载缓存）；未就绪时显示分组配色圆角方块占位
                let icon_rect = rect(
                    name_left,
                    (y0 + y1 - icon_sz) / 2,
                    name_left + icon_sz,
                    (y0 + y1 + icon_sz) / 2,
                );
                let loaded_icon = app.icons.get(&row.process_name);
                if let Some(hicon) = loaded_icon {
                    draw_icon(hdc, icon_rect.left, icon_rect.top, hicon, icon_sz);
                } else {
                    fill_round_rect(
                        hdc,
                        &icon_rect,
                        app.scale(4),
                        group_color(row.group_kind),
                        None,
                    );
                    // 仅对当前可见行按需异步请求（每帧最多 8 个），不在采集线程打开进程
                    if icon_requests < 8 {
                        if let Some(first_pid) = row.pids.first() {
                            app.icons.request(&row.process_name, first_pid.pid);
                            icon_requests += 1;
                        }
                    }
                }

                let text_left = name_left + icon_sz + app.scale(8);
                let sec = row_secondary_text(row);
                let main = if row.display_name.trim().is_empty() {
                    row.process_name.clone()
                } else {
                    row.display_name.clone()
                };
                let main_color = if row.is_foreground {
                    c_text()
                } else {
                    c_text()
                };
                let main_font = if row.is_foreground {
                    font_bold
                } else {
                    font_ui
                };
                if sec.is_empty() {
                    let rc = rect(text_left, y0, name_right, y1);
                    draw_text(hdc, &main, &rc, main_color, DT_LEFT, main_font);
                } else {
                    let mw = text_width(hdc, &main, main_font);
                    let main_rc = rect(text_left, y0, (text_left + mw + 6).min(name_right), y1);
                    draw_text(hdc, &main, &main_rc, main_color, DT_LEFT, main_font);
                    let sec_left = text_left + mw + app.scale(8);
                    if sec_left + app.scale(20) < name_right {
                        let sec_rc = rect(sec_left, y0, name_right, y1);
                        draw_text(hdc, &sec, &sec_rc, c_muted(), DT_LEFT, font_small);
                    }
                }

                // 时长
                let dur_text = format_duration(row.today_duration_s);
                let dur_rc = rect(dur_left, y0, cpu_left - app.scale(6), y1);
                let dur_color = if row.is_foreground {
                    c_blue()
                } else {
                    c_text()
                };
                draw_text(
                    hdc,
                    &dur_text,
                    &dur_rc,
                    dur_color,
                    DT_RIGHT,
                    if row.is_foreground {
                        font_bold
                    } else {
                        font_ui
                    },
                );
                // CPU
                let cpu_rc = rect(cpu_left, y0, mem_left - app.scale(6), y1);
                draw_text(
                    hdc,
                    &format_cpu_pct(row.cpu_pct),
                    &cpu_rc,
                    c_text(),
                    DT_RIGHT,
                    font_ui,
                );
                // 内存
                let mem_rc = rect(mem_left, y0, mem_right, y1);
                draw_text(
                    hdc,
                    &format_memory_mb(row.mem_bytes),
                    &mem_rc,
                    c_text(),
                    DT_RIGHT,
                    font_ui,
                );
                row_hits.push(RowHit {
                    y0,
                    y1,
                    kind: RowKind::Process(*i),
                });
            }
            DisplayItem::Pid(i, pj) => {
                let Some(row) = live.processes.get(*i) else {
                    continue;
                };
                let Some(p) = row.pids.get(*pj) else {
                    continue;
                };
                let r = rect(0, y0, w, y1);
                fill_rect(hdc, &r, rgb(248, 250, 252));
                let indent = name_left + icon_sz + app.scale(8);
                let fg_mark = if p.is_foreground { "（前台）" } else { "" };
                let label = format!("PID {} {}", p.pid, fg_mark);
                let pid_rc = rect(indent, y0, name_right, y1);
                draw_text(
                    hdc,
                    &label,
                    &pid_rc,
                    if p.is_foreground { c_blue() } else { c_muted() },
                    DT_LEFT,
                    font_small,
                );
                let cpu_rc = rect(cpu_left, y0, mem_left - app.scale(6), y1);
                draw_text(
                    hdc,
                    &format_cpu_pct(p.cpu_pct),
                    &cpu_rc,
                    c_muted(),
                    DT_RIGHT,
                    font_small,
                );
                let mem_rc = rect(mem_left, y0, mem_right, y1);
                draw_text(
                    hdc,
                    &format_memory_mb(p.mem_bytes),
                    &mem_rc,
                    c_muted(),
                    DT_RIGHT,
                    font_small,
                );
                row_hits.push(RowHit {
                    y0,
                    y1,
                    kind: RowKind::Pid(*i, *pj),
                });
            }
        }
    }
    if items.is_empty() {
        let msg = if !app.panel_state.search.trim().is_empty() {
            "没有匹配的进程"
        } else {
            "等待首帧采集数据…"
        };
        let rc = rect(0, list_top + app.scale(40), w, list_top + app.scale(80));
        draw_text(hdc, msg, &rc, c_muted(), DT_CENTER, font_ui);
    }
    unsafe {
        RestoreDC(hdc, saved);
    }
    app.panel_state.row_hits = row_hits;

    // 滚动条（简易指示）
    if max_scroll > 0 {
        let track = rect(w - app.scale(8), list_top, w - app.scale(2), list_bottom);
        fill_rect(hdc, &track, rgb(243, 244, 246));
        let thumb_h = ((view_h as f64 / content_h as f64) * track.bottom as f64)
            .max(app.scale(24) as f64) as i32;
        let avail = (list_bottom - list_top - thumb_h).max(1);
        let thumb_y = list_top + ((scroll as f64 / max_scroll as f64) * avail as f64) as i32;
        let thumb = rect(track.left, thumb_y, track.right, thumb_y + thumb_h);
        fill_round_rect(hdc, &thumb, app.scale(2), rgb(203, 213, 225), None);
    }

    draw_status_bar(app, hdc, w, h, &live);
}

// ---------- 绘制：历史 ----------

fn draw_history(app: &mut App, hdc: HDC, w: i32, h: i32) {
    let live = app.live.snapshot();
    draw_top_bar(app, hdc, w, h, &live);
    let font_ui = app.fonts.ui;
    let font_bold = app.fonts.bold;
    let font_small = app.fonts.small;
    let font_title = app.fonts.title;
    let top = app.scale(44);
    fill_rect(hdc, &rect(0, top, w, h), rgb(255, 255, 255));
    fill_rect(hdc, &rect(0, top, w, top + 1), c_border());

    // 左侧日期列表
    let left_w = app.scale(250);
    fill_rect(hdc, &rect(0, top, left_w, h), rgb(249, 250, 251));
    fill_rect(hdc, &rect(left_w - 1, top, left_w, h), c_border());
    let header_rc = rect(
        app.scale(16),
        top + app.scale(8),
        left_w - app.scale(12),
        top + app.scale(36),
    );
    draw_text(
        hdc,
        "历史记录（最近 90 天）",
        &header_rc,
        c_text(),
        DT_LEFT,
        font_bold,
    );

    let mut day_hits: Vec<(RECT, String)> = Vec::new();
    let list_top = top + app.scale(40);
    let row_h = app.scale(28);
    if app.panel_state.history_days.is_empty() {
        let rc = rect(
            app.scale(16),
            list_top + app.scale(8),
            left_w - app.scale(16),
            list_top + app.scale(40),
        );
        draw_text(hdc, "暂无历史数据", &rc, c_muted(), DT_LEFT, font_small);
    } else {
        let max_total = app
            .panel_state
            .history_days
            .iter()
            .map(|d| d.total_s)
            .max()
            .unwrap_or(1)
            .max(1);
        let saved = unsafe { SaveDC(hdc) };
        unsafe {
            IntersectClipRect(hdc, 0, list_top, left_w - app.scale(10), h);
        }
        let mut y = list_top;
        for d in &app.panel_state.history_days {
            let y0 = y;
            let y1 = y + row_h;
            y = y1;
            if y1 <= list_top || y0 >= h {
                continue;
            }
            let r = rect(0, y0, left_w - app.scale(10), y1);
            let selected = app.panel_state.history_selected.as_deref() == Some(d.day.as_str());
            if selected {
                fill_rect(hdc, &r, rgb(232, 242, 255));
                fill_rect(hdc, &rect(0, y0, app.scale(3), y1), c_blue());
            }
            // 底色条
            let bar_w = ((d.total_s as f64 / max_total as f64) * app.scale(90) as f64) as i32;
            let bar = rect(
                left_w - app.scale(110),
                y0 + app.scale(8),
                left_w - app.scale(110) + bar_w.max(2),
                y1 - app.scale(8),
            );
            fill_round_rect(hdc, &bar, app.scale(3), rgb(219, 234, 254), None);
            let day_rc = rect(app.scale(14), y0, left_w - app.scale(114), y1);
            draw_text(
                hdc,
                &d.day,
                &day_rc,
                c_text(),
                DT_LEFT,
                if selected { font_bold } else { font_ui },
            );
            let dur_rc = rect(left_w - app.scale(110), y0, left_w - app.scale(12), y1);
            draw_text(
                hdc,
                &format_duration_compact(d.total_s.min(u32::MAX as u64) as u32),
                &dur_rc,
                c_muted(),
                DT_RIGHT,
                font_small,
            );
            day_hits.push((r, d.day.clone()));
        }
        unsafe {
            RestoreDC(hdc, saved);
        }
    }
    app.panel_state.day_hits = day_hits;

    // 右侧选中日详情
    let rx = left_w + app.scale(18);
    if let Some(note) = &app.panel_state.history_note {
        let rc = rect(
            rx,
            top + app.scale(16),
            w - app.scale(16),
            top + app.scale(60),
        );
        draw_text(hdc, note, &rc, rgb(185, 28, 28), DT_LEFT, font_ui);
    }
    if let Some(day) = &app.panel_state.history_selected {
        let title = format!(
            "{} · 合计 {}",
            day,
            format_duration(app.panel_state.history_total_s.min(u32::MAX as u64) as u32)
        );
        let title_rc = rect(
            rx,
            top + app.scale(12),
            w - app.scale(16),
            top + app.scale(44),
        );
        draw_text(hdc, &title, &title_rc, c_text(), DT_LEFT, font_title);

        let meta = if app.panel_state.history_cleaned && app.panel_state.history_session_count == 0
        {
            format!(
                "{} 个进程 · 该日明细已按月度清理规则删除（日汇总保留）",
                app.panel_state.history_stats.len()
            )
        } else {
            format!(
                "{} 个进程 · 明细 {} 条",
                app.panel_state.history_stats.len(),
                app.panel_state.history_session_count
            )
        };
        let meta_rc = rect(
            rx,
            top + app.scale(46),
            w - app.scale(16),
            top + app.scale(68),
        );
        draw_text(hdc, &meta, &meta_rc, c_muted(), DT_LEFT, font_small);

        // 进程列表
        let col_y = top + app.scale(78);
        let name_r = rect(rx, col_y, w - app.scale(160), col_y + app.scale(24));
        let dur_r = rect(
            w - app.scale(160),
            col_y,
            w - app.scale(16),
            col_y + app.scale(24),
        );
        fill_rect(
            hdc,
            &rect(0, col_y + app.scale(24) - 1, w, col_y + app.scale(24)),
            c_border(),
        );
        draw_text(hdc, "进程", &name_r, c_muted(), DT_LEFT, font_small);
        draw_text(hdc, "使用时长", &dur_r, c_muted(), DT_RIGHT, font_small);

        let row_h = app.scale(28);
        let mut y = col_y + app.scale(26);
        let max_rows = ((h - app.scale(20) - y) / row_h).max(0) as usize;
        let stats = &app.panel_state.history_stats;
        for row in stats.iter().take(max_rows) {
            if y + row_h > h - app.scale(8) {
                break;
            }
            let main = row
                .display_name
                .clone()
                .unwrap_or_else(|| row.process_name.clone());
            let sec = if !main.eq_ignore_ascii_case(&row.process_name) {
                row.process_name.clone()
            } else {
                row.group_label.clone().unwrap_or_default()
            };
            let name_rc = rect(rx, y, w - app.scale(160), y + row_h);
            if sec.is_empty() {
                draw_text(hdc, &main, &name_rc, c_text(), DT_LEFT, font_ui);
            } else {
                let mw = text_width(hdc, &main, font_ui);
                let m_rc = rect(rx, y, (rx + mw + 6).min(w - app.scale(160)), y + row_h);
                draw_text(hdc, &main, &m_rc, c_text(), DT_LEFT, font_ui);
                let s_left = rx + mw + app.scale(8);
                if s_left + app.scale(20) < w - app.scale(160) {
                    let s_rc = rect(s_left, y, w - app.scale(160), y + row_h);
                    draw_text(hdc, &sec, &s_rc, c_muted(), DT_LEFT, font_small);
                }
            }
            let dur_rc = rect(w - app.scale(160), y, w - app.scale(16), y + row_h);
            draw_text(
                hdc,
                &format_duration(row.duration_s.max(0) as u32),
                &dur_rc,
                c_text(),
                DT_RIGHT,
                font_ui,
            );
            fill_rect(
                hdc,
                &rect(rx, y + row_h - 1, w - app.scale(16), y + row_h),
                rgb(243, 244, 246),
            );
            y += row_h;
        }
        if stats.len() > max_rows && max_rows > 0 {
            let more_rc = rect(rx, y, w - app.scale(16), y + app.scale(22));
            draw_text(
                hdc,
                &format!("… 另有 {} 个进程未显示", stats.len() - max_rows),
                &more_rc,
                c_muted(),
                DT_LEFT,
                font_small,
            );
        }
    } else {
        let rc = rect(
            rx,
            top + app.scale(24),
            w - app.scale(16),
            top + app.scale(60),
        );
        draw_text(
            hdc,
            "选择左侧日期查看该日各进程使用时长",
            &rc,
            c_muted(),
            DT_LEFT,
            font_ui,
        );
    }
}

// ---------- 绘制：设置 ----------

fn draw_toggle(
    app: &mut App,
    hdc: HDC,
    label: &str,
    on: bool,
    y: i32,
    x0: i32,
    right: i32,
    action: SettingsAction,
) {
    let row_r = rect(x0, y, right, y + app.scale(34));
    let label_rc = rect(x0, y, right - app.scale(104), y + app.scale(34));
    draw_text(hdc, label, &label_rc, c_text(), DT_LEFT, app.fonts.ui);
    let pill = rect(
        right - app.scale(88),
        y + app.scale(4),
        right - app.scale(4),
        y + app.scale(30),
    );
    let (bg, fg, txt) = if on {
        (rgb(37, 99, 235), rgb(255, 255, 255), "开")
    } else {
        (rgb(229, 231, 235), rgb(75, 85, 99), "关")
    };
    fill_round_rect(hdc, &pill, app.scale(13), bg, None);
    draw_text(hdc, txt, &pill, fg, DT_CENTER, app.fonts.small);
    app.panel_state.action_hits.push((row_r, action));
}

fn draw_stepper(
    app: &mut App,
    hdc: HDC,
    label: &str,
    value: &str,
    y: i32,
    x0: i32,
    right: i32,
    minus: SettingsAction,
    plus: SettingsAction,
) {
    let label_rc = rect(x0, y, right - app.scale(176), y + app.scale(34));
    draw_text(hdc, label, &label_rc, c_text(), DT_LEFT, app.fonts.ui);
    let btn = app.scale(26);
    let rx = right - app.scale(4);
    let plus_r = rect(rx - btn, y + app.scale(4), rx, y + app.scale(30));
    let val_r = rect(
        rx - btn - app.scale(84),
        y + app.scale(4),
        rx - btn,
        y + app.scale(30),
    );
    let minus_r = rect(
        rx - btn - app.scale(84) - btn,
        y + app.scale(4),
        rx - btn - app.scale(84),
        y + app.scale(30),
    );
    for (r, t, act) in [(&plus_r, "+", plus), (&minus_r, "-", minus)] {
        fill_round_rect(hdc, r, app.scale(5), rgb(243, 244, 246), Some(c_border()));
        draw_text(hdc, t, r, c_text(), DT_CENTER, app.fonts.bold);
        app.panel_state.action_hits.push((*r, act));
    }
    draw_text(hdc, value, &val_r, c_text(), DT_CENTER, app.fonts.bold);
}

fn draw_button(
    app: &mut App,
    hdc: HDC,
    label: &str,
    y: i32,
    x: i32,
    w_btn: i32,
    action: SettingsAction,
    danger: bool,
) {
    let r = rect(x, y, x + w_btn, y + app.scale(32));
    let bg = if danger {
        rgb(254, 242, 242)
    } else {
        rgb(239, 246, 255)
    };
    let border = if danger {
        rgb(252, 165, 165)
    } else {
        rgb(191, 219, 254)
    };
    let fg = if danger {
        rgb(185, 28, 28)
    } else {
        rgb(37, 99, 235)
    };
    fill_round_rect(hdc, &r, app.scale(6), bg, Some(border));
    draw_text(hdc, label, &r, fg, DT_CENTER, app.fonts.ui);
    app.panel_state.action_hits.push((r, action));
}

/// 开机自启行：开关（实际状态回显）+ 系统禁用提示 + “重新启用”按钮。返回占用高度。
fn draw_autostart_row(app: &mut App, hdc: HDC, y: i32, x0: i32, right: i32) -> i32 {
    let st = app.autostart_state.clone();
    let row_h = app.scale(34);
    let label_rc = rect(x0, y, right - app.scale(104), y + row_h);
    draw_text(
        hdc,
        "开机自启动",
        &label_rc,
        c_text(),
        DT_LEFT,
        app.fonts.ui,
    );
    let pill = rect(
        right - app.scale(88),
        y + app.scale(4),
        right - app.scale(4),
        y + app.scale(30),
    );
    let (bg, fg, txt) = if !st.available {
        (rgb(229, 231, 235), rgb(156, 163, 175), "—")
    } else if st.effective_enabled {
        (rgb(37, 99, 235), rgb(255, 255, 255), "开")
    } else {
        (rgb(229, 231, 235), rgb(75, 85, 99), "关")
    };
    fill_round_rect(hdc, &pill, app.scale(13), bg, None);
    draw_text(hdc, txt, &pill, fg, DT_CENTER, app.fonts.small);
    app.panel_state.action_hits.push((
        rect(x0, y, right, y + row_h),
        SettingsAction::ToggleAutostart,
    ));

    let (status, color, need_btn) = if !st.available {
        (
            st.unavailable_reason
                .clone()
                .unwrap_or_else(|| "不可用".to_string()),
            c_muted(),
            false,
        )
    } else if st.disabled_by_system {
        (
            "已被系统禁用（任务管理器启动项已关闭）".to_string(),
            rgb(217, 119, 6),
            true,
        )
    } else if st.registered && !st.command_matches {
        (
            "启动项路径不一致（点击重新启用修复）".to_string(),
            rgb(217, 119, 6),
            true,
        )
    } else if st.effective_enabled {
        (
            "已启用：登录后静默启动（仅托盘+小组件）".to_string(),
            rgb(22, 163, 74),
            false,
        )
    } else {
        ("未启用".to_string(), c_muted(), false)
    };
    let status_y = y + app.scale(32);
    let btn_w = app.scale(84);
    let status_right = if need_btn {
        right - btn_w - app.scale(8)
    } else {
        right
    };
    let status_rc = rect(x0, status_y, status_right, status_y + app.scale(22));
    draw_text(hdc, &status, &status_rc, color, DT_LEFT, app.fonts.small);
    if need_btn {
        let br = rect(right - btn_w, status_y, right, status_y + app.scale(22));
        fill_round_rect(
            hdc,
            &br,
            app.scale(5),
            rgb(255, 247, 237),
            Some(rgb(253, 186, 116)),
        );
        draw_text(
            hdc,
            "重新启用",
            &br,
            rgb(180, 83, 9),
            DT_CENTER,
            app.fonts.small,
        );
        app.panel_state
            .action_hits
            .push((br, SettingsAction::ReenableAutostart));
    }
    app.scale(54)
}

fn draw_settings(app: &mut App, hdc: HDC, w: i32, h: i32) {
    let live = app.live.snapshot();
    draw_top_bar(app, hdc, w, h, &live);
    let top = app.scale(48);
    fill_rect(hdc, &rect(0, top - app.scale(4), w, h), rgb(255, 255, 255));
    app.panel_state.action_hits.clear();

    let cfg = app.cfg.clone();
    let saved = unsafe { SaveDC(hdc) };
    unsafe {
        IntersectClipRect(hdc, 0, top - app.scale(4), w, h);
    }
    let (lx, lw, rx, rw) = settings_columns(app, w);
    let left_right = lx + lw;
    let right_edge = rx + rw;

    // ---------- 左栏：常规设置 ----------
    let mut y = top;
    let step = app.scale(36);
    let title_rc = rect(lx, y, left_right, y + app.scale(24));
    draw_text(
        hdc,
        "设置（修改即时保存到 config.toml 并热更新，无需重启）",
        &title_rc,
        c_muted(),
        DT_LEFT,
        app.fonts.small,
    );
    y += app.scale(28);
    y += draw_autostart_row(app, hdc, y, lx, left_right);
    let widget_shown = app.widget.is_some();
    draw_toggle(
        app,
        hdc,
        "显示桌面小组件",
        widget_shown,
        y,
        lx,
        left_right,
        SettingsAction::ToggleWidget,
    );
    y += step;
    draw_toggle(
        app,
        hdc,
        "小组件总在最前（关闭则沉到桌面层）",
        cfg.ui.widget_layer == "topmost",
        y,
        lx,
        left_right,
        SettingsAction::ToggleWidgetTopmost,
    );
    y += step;
    draw_toggle(
        app,
        hdc,
        "主列表显示“后台进程”分组",
        cfg.metrics.show_background_processes,
        y,
        lx,
        left_right,
        SettingsAction::ToggleShowBackground,
    );
    y += step;
    draw_toggle(
        app,
        hdc,
        "每月自动清理最早一天明细（保留日汇总）",
        cfg.retention.auto_cleanup,
        y,
        lx,
        left_right,
        SettingsAction::ToggleAutoCleanup,
    );
    y += step;
    draw_toggle(
        app,
        hdc,
        "空闲时检测媒体播放（仅状态展示，不影响计时）",
        cfg.advanced.media_status_detection,
        y,
        lx,
        left_right,
        SettingsAction::ToggleMediaStatus,
    );
    y += step;
    draw_stepper(
        app,
        hdc,
        "空闲状态显示阈值（秒，不影响计时）",
        &format!("{} s", cfg.general.idle_threshold_s),
        y,
        lx,
        left_right,
        SettingsAction::IdleMinus,
        SettingsAction::IdlePlus,
    );
    y += step;
    draw_stepper(
        app,
        hdc,
        "采样周期（毫秒）",
        &format!("{} ms", cfg.general.sample_interval_ms),
        y,
        lx,
        left_right,
        SettingsAction::SampleMinus,
        SettingsAction::SamplePlus,
    );
    y += step;
    draw_stepper(
        app,
        hdc,
        "桌面小组件 Top N 进程",
        &format!("{}", cfg.ui.widget_show_top_n),
        y,
        lx,
        left_right,
        SettingsAction::TopNMinus,
        SettingsAction::TopNPlus,
    );
    y += step;
    draw_stepper(
        app,
        hdc,
        "桌面小组件透明度",
        &format!("{:.2}", cfg.ui.widget_opacity),
        y,
        lx,
        left_right,
        SettingsAction::OpacityMinus,
        SettingsAction::OpacityPlus,
    );
    y += step;

    y += app.scale(2);
    fill_rect(hdc, &rect(lx, y, left_right, y + 1), c_border());
    y += app.scale(8);
    let export_w = app.scale(190);
    draw_button(
        app,
        hdc,
        "导出 CSV（汇总 + 明细）",
        y,
        lx,
        export_w,
        SettingsAction::ExportCsv,
        false,
    );
    draw_button(
        app,
        hdc,
        "清空全部数据…",
        y,
        lx + export_w + app.scale(10),
        app.scale(140),
        SettingsAction::ClearAll,
        true,
    );
    y += app.scale(40);

    if let Some((note, until)) = &app.panel_state.settings_note {
        if Instant::now() < *until {
            let rc = rect(lx, y, left_right, y + app.scale(24));
            draw_text(hdc, note, &rc, c_blue(), DT_LEFT, app.fonts.small);
            y += app.scale(26);
        }
    }
    let _ = y;

    // ---------- 右栏：排除进程界面化编辑 ----------
    let rtitle = rect(rx, top, right_edge, top + app.scale(24));
    draw_text(
        hdc,
        "排除进程（不计时、不显示；立即生效）",
        &rtitle,
        c_text(),
        DT_LEFT,
        app.fonts.bold,
    );
    let row_top = excl_row_top(app);
    let btn_w = excl_add_btn_w(app);
    let add_x = right_edge - btn_w;
    draw_button(
        app,
        hdc,
        "添加",
        row_top,
        add_x,
        btn_w,
        SettingsAction::ExcludeAdd,
        false,
    );

    let list_y = row_top + app.scale(42);
    let item_h = app.scale(30);
    let excl = cfg.privacy.exclude_processes.clone();
    let total = excl.len();
    let max_scroll = total.saturating_sub(EXCL_VISIBLE_ROWS);
    if app.panel_state.excl_scroll > max_scroll {
        app.panel_state.excl_scroll = max_scroll;
    }
    let start = app.panel_state.excl_scroll.min(max_scroll);
    if total == 0 {
        let empty_rc = rect(rx, list_y, right_edge, list_y + app.scale(28));
        draw_text(
            hdc,
            "（暂无排除进程）",
            &empty_rc,
            c_muted(),
            DT_LEFT,
            app.fonts.small,
        );
    } else {
        let shown = total - start;
        for (offset, name) in excl.iter().skip(start).take(EXCL_VISIBLE_ROWS).enumerate() {
            let idx = start + offset;
            let ry = list_y + offset as i32 * item_h;
            let name_rc = rect(
                rx,
                ry,
                right_edge - app.scale(64),
                ry + item_h - app.scale(2),
            );
            draw_text(hdc, name, &name_rc, c_text(), DT_LEFT, app.fonts.ui);
            let br = rect(
                right_edge - app.scale(56),
                ry + app.scale(2),
                right_edge,
                ry + item_h - app.scale(4),
            );
            fill_round_rect(
                hdc,
                &br,
                app.scale(5),
                rgb(254, 242, 242),
                Some(rgb(252, 165, 165)),
            );
            draw_text(
                hdc,
                "移除",
                &br,
                rgb(185, 28, 28),
                DT_CENTER,
                app.fonts.small,
            );
            app.panel_state
                .action_hits
                .push((br, SettingsAction::ExcludeRemove(idx)));
            fill_rect(
                hdc,
                &rect(rx, ry + item_h - 1, right_edge, ry + item_h),
                rgb(243, 244, 246),
            );
        }
        let visible_n = shown.min(EXCL_VISIBLE_ROWS) as i32;
        let list_end = list_y + visible_n * item_h;
        let hint = if total > EXCL_VISIBLE_ROWS {
            format!(
                "第 {}-{} 项 / 共 {} 项（滚轮翻页）",
                start + 1,
                (start + EXCL_VISIBLE_ROWS).min(total),
                total
            )
        } else {
            format!("共 {} 项", total)
        };
        let hint_rc = rect(
            rx,
            list_end + app.scale(2),
            right_edge,
            list_end + app.scale(22),
        );
        draw_text(hdc, &hint, &hint_rc, c_muted(), DT_LEFT, app.fonts.small);
    }

    let info_y = list_y + app.scale((EXCL_VISIBLE_ROWS as i32) * 30 + 28);
    let info = format!(
        "输入进程映像名（如 notepad.exe，多个用逗号/空格分隔）后点击“添加”；\n\
         排除项立即生效（不计时、不在列表显示，其媒体会话也不参与状态检测）。\n\n\
         数据目录：{}\n\
         小组件宿主：{}\n\
         隐私边界：只记录进程名/分组与时间段；不读取窗口标题、网址或页面内容；不采集键鼠/剪贴板/截屏；默认不落盘完整路径；全程无网络请求。\n\
         热更新：直接编辑 config.toml 也会在 1 秒内自动加载；解析失败保留当前配置。",
        app.paths.data_dir.display(),
        if app.widget_embed_status.is_empty() {
            "未知"
        } else {
            &app.widget_embed_status
        }
    );
    let info_rc = rect(
        rx,
        info_y,
        right_edge,
        (h - app.scale(8)).max(info_y + app.scale(40)),
    );
    draw_text_multiline(hdc, &info, &info_rc, c_muted(), app.fonts.small);
    unsafe {
        RestoreDC(hdc, saved);
    }
}
