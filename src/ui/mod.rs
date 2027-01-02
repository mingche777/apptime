//! M3 UI：托盘 + 主面板（进程列表/历史/设置）+ 桌面常驻小组件（原生 Win32 + GDI 自绘）。
#![allow(clippy::not_unsafe_ptr_arg_deref)]
//!
//! 线程模型（方案 10.4 简化）：
//! - 主线程：Win32 消息循环（控制器隐藏窗口 + 托盘 + 面板 + 小组件），每秒读取 `LiveState` 刷新；
//! - 采集线程（见 `main.rs`）：1s 采样 + 2s 进程指标，写入 `StorageWriter` 并发布 `LiveState`。
//!
//! 窗口生命周期：主面板打开时创建、关闭时销毁；桌面小组件常驻（关闭后销毁窗口）。
//! 托盘使用 `Shell_NotifyIconW`，图标由 `create_clock_icon` 程序化生成，不依赖外部资源文件。

pub mod first_run;
pub mod icons;
pub mod panel;
pub mod widget;
pub mod win32;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use crate::autostart::{self, AutostartKeys, AutostartState};
use crate::config::{AppPaths, Config};
use crate::domain::model::{ProcessGroupKind, SessionState};
use crate::export::ExportResult;
use crate::live::{
    format_duration, format_duration_compact, format_start_time, state_label, tray_tooltip,
    Command, LiveHandle, LiveState, ProcessSortKey,
};
use crate::platform::windows::taskmgr_jump::{
    jump_to_taskmgr, spawn_uia_select, JumpRequest, UiaOutcome,
};
use crate::storage::{format_utc_iso, now_unix_sec};

use win32::*;

pub const WM_TRAY: u32 = WM_APP + 1;
pub const WM_SHOW_PANEL: u32 = WM_APP + 2;

const TIMER_UI: usize = 1;
const TRAY_ICON_ID: u32 = 1;

const CMD_TRAY_SHOW_PANEL: usize = 101;
const CMD_TRAY_TOGGLE_PAUSE: usize = 102;
const CMD_TRAY_TOGGLE_WIDGET: usize = 103;
const CMD_TRAY_TOGGLE_WIDGET_LAYER: usize = 107;
const CMD_TRAY_SETTINGS: usize = 104;
const CMD_TRAY_EXIT: usize = 105;
const CMD_TRAY_EXIT_DISABLE_AUTOSTART: usize = 106;

const CLASS_CONTROLLER: &str = "AppTimeController";
const CLASS_PANEL: &str = "AppTimePanel";
const CLASS_WIDGET: &str = "AppTimeWidget";

/// 启动命令行开关（M3 验证/调试用）。
#[derive(Debug, Clone, Default)]
pub struct UiFlags {
    pub no_widget: bool,
    /// 强制使用置顶浮窗降级（验证小组件嵌入失败降级路径）。
    pub widget_fallback: bool,
    pub autostart: bool,
    pub smoke_exit_ms: Option<u64>,
}

pub struct Fonts {
    pub ui: HFONT,
    pub bold: HFONT,
    pub small: HFONT,
    pub title: HFONT,
    pub big: HFONT,
}

pub struct HintState {
    pub text: String,
    pub expires: Instant,
}

pub struct App {
    pub cfg: Config,
    pub paths: AppPaths,
    pub live: LiveHandle,
    pub cmd_tx: Sender<Command>,
    pub flags: UiFlags,
    pub dpi: i32,
    pub icon: HICON,
    pub fonts: Fonts,
    pub controller: HWND,
    pub tray_added: bool,
    pub tray_tip: String,
    pub panel: Option<HWND>,
    pub panel_edit: Option<HWND>,
    pub panel_edit_excl: Option<HWND>,
    pub panel_state: panel::PanelState,
    pub panel_back: BackBuffer,
    pub widget: Option<HWND>,
    pub widget_state: widget::WidgetState,
    pub widget_back: BackBuffer,
    /// 小组件父窗口（WorkerW/Progman）；None 表示置顶浮窗降级。
    pub widget_parent: Option<HWND>,
    pub widget_embed_status: String,
    pub hint: Option<HintState>,
    pub pending_uia: Option<Receiver<UiaOutcome>>,
    pub last_uia: Option<UiaOutcome>,
    pub seen_live_version: u64,
    pub recovery_shown: bool,
    pub smoke_exit_at: Option<Instant>,
    pub started: Instant,
    pub first_run: bool,
    pub log_path: PathBuf,
    pub next_trim: Instant,
    /// 开机自启项使用的注册表键/值名与期望命令（读实际状态回显）。
    pub autostart_keys: AutostartKeys,
    pub autostart_expected: String,
    pub autostart_state: AutostartState,
    pub next_autostart_refresh: Instant,
    /// config.toml 文件监听基线（内容哈希）；外部修改后自动热更新。
    pub config_watch_hash: Option<u64>,
    pub config_watch_missing_logged: bool,
    /// 进程图标异步加载缓存（上限 256）。
    pub icons: icons::IconLoader,
}

impl App {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: Config,
        paths: AppPaths,
        live: LiveHandle,
        cmd_tx: Sender<Command>,
        flags: UiFlags,
        first_run: bool,
    ) -> Self {
        // 先声明 DPI 感知，确保按真实像素计算字体/控件缩放（避免高分屏下界面过小或模糊）
        unsafe {
            SetProcessDPIAware();
        }
        let dpi = system_dpi();
        let icon = create_clock_icon(scale_px(32, dpi).max(16));
        let fonts = Fonts {
            ui: create_font(scale_px(14, dpi), 400, "Microsoft YaHei UI"),
            bold: create_font(scale_px(14, dpi), 700, "Microsoft YaHei UI"),
            small: create_font(scale_px(12, dpi), 400, "Microsoft YaHei UI"),
            title: create_font(scale_px(19, dpi), 700, "Microsoft YaHei UI"),
            big: create_font(scale_px(26, dpi), 700, "Microsoft YaHei UI"),
        };
        let log_path = paths.log_path.clone();
        let panel_state = panel::PanelState::new(&cfg);
        let smoke_exit_at = flags
            .smoke_exit_ms
            .map(|ms| Instant::now() + Duration::from_millis(ms));
        let next_trim = Instant::now() + Duration::from_secs(4);
        let default_dir = crate::config::default_data_dir();
        let (autostart_available, autostart_reason) = autostart::availability(&paths.data_dir);
        let autostart_keys = AutostartKeys::default_keys();
        let exe = std::env::current_exe().unwrap_or_default();
        let autostart_expected = autostart::expected_command(&exe, &paths.data_dir, &default_dir);
        let autostart_state = autostart::read_state(
            &autostart_keys,
            &autostart_expected,
            autostart_available,
            autostart_reason,
        );
        let config_watch_hash = config_file_hash(&paths.config_path);
        let next_autostart_refresh = Instant::now() + Duration::from_secs(2);
        Self {
            cfg,
            paths,
            live,
            cmd_tx,
            flags,
            dpi,
            icon,
            fonts,
            controller: std::ptr::null_mut(),
            tray_added: false,
            tray_tip: String::new(),
            panel: None,
            panel_edit: None,
            panel_edit_excl: None,
            panel_state,
            panel_back: BackBuffer::new(),
            widget: None,
            widget_state: widget::WidgetState::default(),
            widget_back: BackBuffer::new(),
            widget_parent: None,
            widget_embed_status: String::new(),
            hint: None,
            pending_uia: None,
            last_uia: None,
            seen_live_version: 0,
            recovery_shown: false,
            smoke_exit_at,
            started: Instant::now(),
            first_run,
            log_path,
            next_trim,
            autostart_keys,
            autostart_expected,
            autostart_state,
            next_autostart_refresh,
            config_watch_hash,
            config_watch_missing_logged: false,
            icons: icons::IconLoader::spawn(),
        }
    }

    pub fn scale(&self, v: i32) -> i32 {
        scale_px(v, self.dpi)
    }
}

const LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;
const LOG_BACKUPS: u32 = 3;

fn log_backup_path(path: &Path, index: u32) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(format!(".{index}"));
    PathBuf::from(s)
}

/// 日志轮转：单文件 ≥ 5MB 时轮转，保留 3 个备份（方案 6.2 #10）。
pub fn rotate_log_if_needed(path: &Path) {
    rotate_log_with(path, LOG_MAX_BYTES, LOG_BACKUPS);
}

fn rotate_log_with(path: &Path, max_bytes: u64, backups: u32) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() < max_bytes || backups == 0 {
        return;
    }
    let _ = std::fs::remove_file(log_backup_path(path, backups));
    for i in (1..backups).rev() {
        let from = log_backup_path(path, i);
        let to = log_backup_path(path, i + 1);
        if from.exists() {
            let _ = std::fs::remove_file(&to);
            let _ = std::fs::rename(&from, &to);
        }
    }
    let first = log_backup_path(path, 1);
    let _ = std::fs::remove_file(&first);
    let _ = std::fs::rename(path, &first);
}

/// 进程内日志写入锁：UI 线程与采集线程可能同时写日志，避免行交错与轮转竞争。
static LOG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn log_line(path: &Path, msg: &str) {
    use std::io::Write;
    let _guard = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    rotate_log_if_needed(path);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "[{}] {}", format_utc_iso(now_unix_sec()), msg);
    }
}

pub fn set_hint(app: &mut App, text: impl Into<String>, secs: u64) {
    app.hint = Some(HintState {
        text: text.into(),
        expires: Instant::now() + Duration::from_secs(secs),
    });
    invalidate_windows(app);
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

pub fn config_file_hash(path: &Path) -> Option<u64> {
    std::fs::read(path).ok().map(|b| hash_bytes(&b))
}

/// 通知采集线程应用新配置（排除列表/采样/空闲显示阈值/媒体状态检测/flush 间隔等热更新）。
pub fn notify_collector_config(app: &App) {
    if let Err(e) = app.cmd_tx.send(Command::ReloadConfig(app.cfg.clone())) {
        log_line(&app.log_path, &format!("send reload config failed: {e}"));
    }
}

/// 保存配置并通知采集线程热更新（UI 设置项变更用）。
pub fn save_config(app: &mut App) {
    persist_config(app);
    notify_collector_config(app);
}

/// 仅落盘配置并刷新监听基线（如拖动小组件坐标，无需触发采集线程重载）。
pub fn save_config_only(app: &mut App) {
    persist_config(app);
}

fn persist_config(app: &mut App) {
    if let Err(e) = app.cfg.save(&app.paths.config_path) {
        log_line(&app.log_path, &format!("config save failed: {e}"));
    }
    app.config_watch_hash = config_file_hash(&app.paths.config_path);
    app.config_watch_missing_logged = false;
}

/// 读取开机自启实际状态并在变化时记日志/重绘。
pub fn refresh_autostart_state(app: &mut App) {
    let (available, reason) = autostart::availability(&app.paths.data_dir);
    let state = autostart::read_state(
        &app.autostart_keys,
        &app.autostart_expected,
        available,
        reason,
    );
    if state != app.autostart_state {
        log_line(
            &app.log_path,
            &format!("autostart state changed {}", state.summary()),
        );
        app.autostart_state = state;
        invalidate_panel(app);
    }
}

/// 配置热更新后同步 UI 侧派生状态（小组件开关/透明度/TopN、排序），并通知采集线程。
fn apply_ui_config_change(ptr: *mut App, old: &Config) {
    let (want_widget, has_widget, layer_changed) = {
        let app = unsafe { &*ptr };
        (
            app.cfg.ui.widget_enabled && !app.flags.no_widget,
            app.widget.is_some(),
            old.ui.widget_layer != app.cfg.ui.widget_layer,
        )
    };
    if want_widget && !has_widget {
        widget::create_widget(ptr);
    } else if !want_widget && has_widget {
        widget::destroy_widget(ptr);
    } else if want_widget {
        if layer_changed {
            let app = unsafe { &*ptr };
            log_line(
                &app.log_path,
                &format!(
                    "widget layer changed by config -> rebuild (widget_layer={})",
                    app.cfg.ui.widget_layer
                ),
            );
            widget::destroy_widget(ptr);
            widget::create_widget(ptr);
        } else {
            widget::apply_config(ptr);
        }
    }
    let app = unsafe { &mut *ptr };
    if old.ui.process_list_sort != app.cfg.ui.process_list_sort {
        let key = ProcessSortKey::from_config_str(&app.cfg.ui.process_list_sort);
        app.panel_state.sort_key = key;
        app.panel_state.sort_desc = key.default_desc();
    }
    // 外部编辑 start_on_login 时同步系统启动项（与设置页开关保持一致语义）
    if old.general.start_on_login != app.cfg.general.start_on_login {
        let (available, _) = autostart::availability(&app.paths.data_dir);
        if available {
            let result = if app.cfg.general.start_on_login {
                autostart::enable(&app.autostart_keys, &app.autostart_expected)
            } else {
                autostart::disable(&app.autostart_keys)
            };
            match result {
                Ok(()) => log_line(
                    &app.log_path,
                    &format!(
                        "autostart synced from config change start_on_login={}",
                        app.cfg.general.start_on_login
                    ),
                ),
                Err(e) => log_line(&app.log_path, &format!("autostart sync failed: {e}")),
            }
            refresh_autostart_state(app);
        }
    }
    notify_collector_config(app);
    invalidate_windows(app);
}

/// 每秒检查 config.toml 内容是否被外部修改；有变化则热更新（解析失败保留当前配置）。
fn poll_config_file(ptr: *mut App) {
    let path = {
        let app = unsafe { &*ptr };
        app.paths.config_path.clone()
    };
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            let app = unsafe { &mut *ptr };
            if app.config_watch_hash.is_some() {
                app.config_watch_hash = None;
                if !app.config_watch_missing_logged {
                    app.config_watch_missing_logged = true;
                    log_line(
                        &app.log_path,
                        &format!("config file read failed (keeping current config): {e}"),
                    );
                }
            }
            return;
        }
    };
    let h = hash_bytes(&bytes);
    {
        let app = unsafe { &mut *ptr };
        app.config_watch_missing_logged = false;
        if app.config_watch_hash == Some(h) {
            return;
        }
        // 先更新基线：解析失败时不重复刷日志，等文件再次修改再尝试
        app.config_watch_hash = Some(h);
    }
    let loaded = Config::load(&path);
    if let Some(err) = loaded.parse_error {
        let text = format!("config reload parse error, keeping current config: {err}");
        let app = unsafe { &mut *ptr };
        log_line(&app.log_path, &text);
        if app.panel.is_some() {
            app.panel_state.settings_note = Some((
                format!("config.toml 解析失败，保留当前配置：{err}"),
                Instant::now() + Duration::from_secs(8),
            ));
        }
        set_hint(
            &mut *app,
            "config.toml 解析失败，已保留当前配置（详见设置/日志）",
            4,
        );
        return;
    }
    {
        let app = unsafe { &*ptr };
        if loaded.config == app.cfg {
            return;
        }
    }
    let old = {
        let app = unsafe { &mut *ptr };
        std::mem::replace(&mut app.cfg, loaded.config)
    };
    let (changed, excl) = {
        let app = unsafe { &*ptr };
        (
            Config::changed_sections(&old, &app.cfg),
            app.cfg.privacy.exclude_processes.join(","),
        )
    };
    log_line(
        unsafe { &(*ptr).log_path },
        &format!("config reloaded from file changed={changed:?} exclude_processes=[{excl}]"),
    );
    apply_ui_config_change(ptr, &old);
    let app = unsafe { &mut *ptr };
    log_line(&app.log_path, "config hot reload applied");
    if app.panel.is_some() {
        app.panel_state.settings_note = Some((
            format!("config.toml 已热更新：{}", changed.join(", ")),
            Instant::now() + Duration::from_secs(6),
        ));
    }
    set_hint(app, "config.toml 已热更新", 3);
}

pub fn invalidate_windows(app: &mut App) {
    unsafe {
        if let Some(h) = app.panel {
            if IsWindow(h) != 0 {
                InvalidateRect(h, std::ptr::null(), 0);
            }
        }
        if let Some(h) = app.widget {
            if IsWindow(h) != 0 {
                InvalidateRect(h, std::ptr::null(), 0);
            }
        }
    }
}

fn invalidate_panel(app: &mut App) {
    unsafe {
        if let Some(h) = app.panel {
            if IsWindow(h) != 0 {
                InvalidateRect(h, std::ptr::null(), 0);
            }
        }
    }
}

fn invalidate_widget(app: &mut App) {
    unsafe {
        if let Some(h) = app.widget {
            if IsWindow(h) != 0 {
                InvalidateRect(h, std::ptr::null(), 0);
            }
        }
    }
}

/// 暂停/继续切换（托盘/面板/小组件共用）。
pub fn toggle_pause(app: &mut App) {
    let live = app.live.snapshot();
    let paused = live.state == SessionState::Paused;
    let cmd = if paused {
        Command::Resume
    } else {
        Command::Pause
    };
    if let Err(e) = app.cmd_tx.send(cmd) {
        log_line(&app.log_path, &format!("send pause command failed: {e}"));
    }
    let text = if paused {
        "已继续记录".to_string()
    } else {
        "已暂停记录（当前片段已保存）".to_string()
    };
    set_hint(app, text, 2);
}

/// 任务管理器跳转（基线 + 异步 UIA 增强）。
pub fn trigger_jump(
    app: &mut App,
    process_name: &str,
    pid: Option<u32>,
    display_name: Option<&str>,
    owner: HWND,
) {
    let req = JumpRequest {
        process_name: process_name.to_string(),
        pid,
        display_name: display_name.map(str::to_string),
        owner_hwnd: owner as isize,
    };
    let outcome = jump_to_taskmgr(&req);
    log_line(
        &app.log_path,
        &format!(
            "jump process={} pid={:?} exited={} was_running={} launched={} clipboard_ok={} baseline_ms={:.1}",
            process_name,
            pid,
            outcome.pid_exited,
            outcome.taskmgr_was_running,
            outcome.launched,
            outcome.clipboard_ok,
            outcome.baseline_ms
        ),
    );
    set_hint(app, outcome.message.clone(), 3);
    if !outcome.pid_exited {
        let rx = spawn_uia_select(
            outcome.taskmgr_hwnd,
            process_name.to_string(),
            display_name.map(str::to_string),
        );
        app.pending_uia = Some(rx);
    }
}

/// UI 主入口：注册窗口类、创建控制器窗口与托盘、进入消息循环；退出时清理并返回退出码。
pub fn run(mut app: Box<App>) -> i32 {
    let app_ptr: *mut App = &mut *app;
    register_classes(&mut *app);
    let title = wide(&app.paths.data_dir.display().to_string());
    let class = wide(CLASS_CONTROLLER);
    let controller = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance(),
            std::ptr::null_mut(),
        )
    };
    if controller.is_null() {
        log_line(&app.log_path, "fatal: CreateWindowExW(controller) failed");
        cleanup_gdi(&mut app);
        return 1;
    }
    unsafe {
        SetWindowLongPtrW(controller, GWLP_USERDATA, app_ptr as isize);
    }
    app.controller = controller;
    log_line(&app.log_path, "ui controller created");

    // 托盘图标
    app.tray_added = tray_add(&mut *app);
    // 桌面小组件
    if app.cfg.ui.widget_enabled && !app.flags.no_widget {
        widget::create_widget(app_ptr);
    }
    // 定时器：每秒刷新 UI（托盘提示/面板/小组件按需重绘）
    unsafe {
        SetTimer(controller, TIMER_UI, 1000, None);
    }
    // 首次运行隐私说明页（M3）：作为启动提示呈现（点击后消失），不阻塞计时线程
    if app.first_run {
        set_hint(&mut app, "首次运行：本工具只记录进程名与使用时长，不读取窗口标题/网址，数据仅存本机。点击任意处知晓。", 12);
    }

    // 消息循环
    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
        if ret <= 0 {
            break;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // 清理：移除托盘、销毁窗口、释放 GDI 资源
    unsafe {
        KillTimer(controller, TIMER_UI);
    }
    if app.tray_added {
        tray_remove_hwnd(controller);
        app.tray_added = false;
    }
    if let Some(h) = app.panel.take() {
        unsafe {
            if IsWindow(h) != 0 {
                DestroyWindow(h);
            }
        }
    }
    app.panel_edit = None;
    app.panel_edit_excl = None;
    app.icons.destroy_all();
    widget::destroy_widget(app_ptr);
    unsafe {
        DestroyWindow(controller);
        if !app.icon.is_null() {
            DestroyIcon(app.icon);
        }
    }
    cleanup_gdi(&mut app);
    log_line(&app.log_path, "ui loop exited");
    0
}

fn cleanup_gdi(app: &mut App) {
    app.panel_back.release();
    app.widget_back.release();
    unsafe {
        for f in [
            app.fonts.ui,
            app.fonts.bold,
            app.fonts.small,
            app.fonts.title,
            app.fonts.big,
        ] {
            if !f.is_null() {
                DeleteObject(f as HGDIOBJ);
            }
        }
    }
}

fn register_class(name: &str, proc: WNDPROC, icon: HICON, cursor: HCURSOR) {
    let cls = wide(name);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        // 需要 CS_DBLCLKS 才会收到 WM_LBUTTONDBLCLK（面板行/小组件双击跳转任务管理器）
        style: CS_DBLCLKS,
        lpfnWndProc: Some(proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance(),
        hIcon: icon,
        hCursor: cursor,
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: cls.as_ptr(),
        hIconSm: icon,
    };
    unsafe {
        RegisterClassExW(&wc);
    }
    // RegisterClassExW 不复制类名指针，必须让缓冲活到进程结束，否则外部 FindWindow 按类名找不到窗口
    std::mem::forget(cls);
}

fn register_classes(app: &mut App) {
    let cursor = unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW as *const u16) };
    register_class(CLASS_CONTROLLER, controller_proc, app.icon, cursor);
    register_class(CLASS_PANEL, panel::panel_proc, app.icon, cursor);
    register_class(CLASS_WIDGET, widget::widget_proc, app.icon, cursor);
}

// ---------- 托盘 ----------

fn tray_add(app: &mut App) -> bool {
    let live = app.live.snapshot();
    let tip = tray_tooltip(&live);
    let mut nid = NOTIFYICONDATAW::default();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = app.controller;
    nid.uID = TRAY_ICON_ID;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = app.icon;
    copy_to_fixed(&mut nid.szTip, &tip);
    let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) != 0 };
    if ok {
        app.tray_tip = tip;
    } else {
        log_line(&app.log_path, "tray icon add failed");
    }
    ok
}

fn tray_update_tip(app: &mut App, tip: &str) {
    if !app.tray_added || app.tray_tip == tip {
        return;
    }
    let mut nid = NOTIFYICONDATAW::default();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = app.controller;
    nid.uID = TRAY_ICON_ID;
    nid.uFlags = NIF_TIP;
    copy_to_fixed(&mut nid.szTip, tip);
    unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
    app.tray_tip = tip.to_string();
}

fn tray_remove_hwnd(controller: HWND) {
    let mut nid = NOTIFYICONDATAW::default();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = controller;
    nid.uID = TRAY_ICON_ID;
    unsafe {
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn show_tray_menu(ptr: *mut App) {
    // 1) 生成菜单项（读取快照后立即释放可变借用，避免 TrackPopupMenu 内部消息重入冲突）
    let (items, controller, pt, layer_topmost) = {
        let app = unsafe { &mut *ptr };
        let live = app.live.snapshot();
        let mut items: Vec<(usize, String, bool)> = Vec::new();
        let cur_text = match &live.current {
            Some(c) => {
                let display = if c.display_name.trim().is_empty() {
                    c.name.as_str()
                } else {
                    c.display_name.as_str()
                };
                let start = format_start_time(
                    c.today_first_used_utc_ms,
                    &live.today_day,
                    live.local_offset_sec,
                );
                format!(
                    "当前：{} · 今日 {} · 开始 {}",
                    display,
                    format_duration(c.today_duration_s),
                    start
                )
            }
            None => format!("当前：{}", state_label(live.state, live.media_playing)),
        };
        items.push((1001, cur_text, false));

        let mut rows: Vec<&crate::domain::model::ProcessLiveRow> = live
            .processes
            .iter()
            .filter(|r| r.today_duration_s > 0)
            .collect();
        rows.sort_by(|a, b| b.today_duration_s.cmp(&a.today_duration_s));
        if !rows.is_empty() {
            items.push((0, String::new(), false));
            for r in rows.iter().take(5) {
                items.push((
                    1100,
                    format!(
                        "  {}  {}",
                        r.display_name,
                        format_duration_compact(r.today_duration_s)
                    ),
                    false,
                ));
            }
        }
        items.push((0, String::new(), false));
        items.push((CMD_TRAY_SHOW_PANEL, "显示主面板".to_string(), true));
        let paused = live.state == SessionState::Paused;
        items.push((
            CMD_TRAY_TOGGLE_PAUSE,
            if paused {
                "继续记录"
            } else {
                "暂停记录"
            }
            .to_string(),
            true,
        ));
        let widget_visible = app.widget.is_some();
        items.push((
            CMD_TRAY_TOGGLE_WIDGET,
            if widget_visible {
                "隐藏桌面小组件"
            } else {
                "显示桌面小组件"
            }
            .to_string(),
            true,
        ));
        let layer_topmost = if widget_visible {
            app.widget_parent.is_none()
        } else {
            app.cfg.ui.widget_layer == "topmost"
        };
        items.push((
            CMD_TRAY_TOGGLE_WIDGET_LAYER,
            if layer_topmost {
                "桌面小组件：沉到最下面（桌面层）"
            } else {
                "桌面小组件：总在最上面"
            }
            .to_string(),
            true,
        ));
        items.push((CMD_TRAY_SETTINGS, "设置…".to_string(), true));
        items.push((0, String::new(), false));
        items.push((CMD_TRAY_EXIT, "退出（保留开机自启）".to_string(), true));
        items.push((
            CMD_TRAY_EXIT_DISABLE_AUTOSTART,
            "退出并关闭开机自启".to_string(),
            true,
        ));

        let mut pt = POINT::default();
        unsafe {
            GetCursorPos(&mut pt);
        }
        (items, app.controller, pt, layer_topmost)
    };

    let cmd = show_popup_menu(controller, &items, pt.x, pt.y);
    match cmd {
        CMD_TRAY_SHOW_PANEL => show_panel(ptr, None),
        CMD_TRAY_TOGGLE_PAUSE => {
            let app = unsafe { &mut *ptr };
            toggle_pause(app);
        }
        CMD_TRAY_TOGGLE_WIDGET => toggle_widget(ptr),
        CMD_TRAY_TOGGLE_WIDGET_LAYER => set_widget_layer(ptr, !layer_topmost),
        CMD_TRAY_SETTINGS => show_panel(ptr, Some(panel::PanelTab::Settings)),
        CMD_TRAY_EXIT => unsafe {
            PostQuitMessage(0);
        },
        CMD_TRAY_EXIT_DISABLE_AUTOSTART => {
            let app = unsafe { &mut *ptr };
            match autostart::disable(&app.autostart_keys) {
                Ok(()) => {
                    app.cfg.general.start_on_login = false;
                    save_config(app);
                    log_line(
                        &app.log_path,
                        &format!(
                            "autostart disabled on exit value_name={}",
                            app.autostart_keys.value_name
                        ),
                    );
                }
                Err(e) => {
                    log_line(
                        &app.log_path,
                        &format!("autostart disable on exit failed: {e}"),
                    );
                }
            }
            refresh_autostart_state(app);
            unsafe {
                PostQuitMessage(0);
            }
        }
        _ => {}
    }
}

pub fn toggle_widget(ptr: *mut App) {
    let (currently_visible, enabled) = {
        let app = unsafe { &mut *ptr };
        let vis = app.widget.is_some();
        app.cfg.ui.widget_enabled = !vis;
        save_config(app);
        (vis, app.cfg.ui.widget_enabled)
    };
    if currently_visible {
        widget::destroy_widget(ptr);
        let app = unsafe { &mut *ptr };
        log_line(
            &app.log_path,
            "widget hidden (config ui.widget_enabled=false; 恢复入口：托盘菜单“显示桌面小组件”/设置页“显示桌面小组件”)",
        );
        set_hint(app, "桌面小组件已隐藏（托盘菜单或设置页可恢复显示）", 3);
    } else if enabled {
        widget::create_widget(ptr);
        let app = unsafe { &mut *ptr };
        log_line(
            &app.log_path,
            "widget shown (config ui.widget_enabled=true)",
        );
        set_hint(app, "桌面小组件已显示", 2);
    }
}

/// 切换桌面小组件层级：
/// - topmost=true：总在所有程序最上面（置顶浮窗）；
/// - topmost=false：沉到所有程序最下面（嵌入桌面层；若当前带 --widget-fallback 强制降级标记会一并解除）。
/// 变更写入 config.toml（ui.widget_layer）并重建窗口以应用新层级，保留位置/尺寸/透明度。
pub fn set_widget_layer(ptr: *mut App, topmost: bool) {
    let target = if topmost { "topmost" } else { "bottom" };
    let (had_widget, enabled) = {
        let app = unsafe { &mut *ptr };
        app.cfg.ui.widget_layer = target.to_string();
        if !topmost {
            app.flags.widget_fallback = false;
        }
        save_config_only(app);
        (
            app.widget.is_some(),
            app.cfg.ui.widget_enabled && !app.flags.no_widget,
        )
    };
    {
        let app = unsafe { &*ptr };
        log_line(
            &app.log_path,
            &format!("widget layer switched to {target} (ui.widget_layer={target})"),
        );
    }
    if had_widget {
        widget::destroy_widget(ptr);
        if enabled {
            widget::create_widget(ptr);
        }
    }
    let app = unsafe { &mut *ptr };
    set_hint(
        app,
        if topmost {
            "小组件已设为总在最上面"
        } else {
            "小组件已沉到最下面（桌面层）"
        },
        2,
    );
}

pub fn show_panel(ptr: *mut App, tab: Option<panel::PanelTab>) {
    panel::show_panel(ptr, tab);
}

// ---------- 控制器窗口过程 ----------

pub unsafe extern "system" fn controller_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TIMER => {
            if wparam == TIMER_UI {
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
                if !ptr.is_null() {
                    on_tick(ptr);
                }
            }
            0
        }
        WM_TRAY => {
            let event = lparam as u32 & 0xFFFF;
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                match event {
                    WM_RBUTTONUP | WM_CONTEXTMENU => show_tray_menu(ptr),
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => show_panel(ptr, None),
                    _ => {}
                }
            }
            0
        }
        WM_SHOW_PANEL => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
            if !ptr.is_null() {
                show_panel(ptr, None);
            }
            0
        }
        WM_CLOSE => {
            PostQuitMessage(0);
            0
        }
        WM_ENDSESSION => {
            if wparam != 0 {
                PostQuitMessage(0);
            }
            0
        }
        WM_QUERYENDSESSION => 1,
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn on_tick(ptr: *mut App) {
    // 0) 配置文件热更新监听 + 系统启动项状态回显（每 2s 读取一次注册表）
    poll_config_file(ptr);
    {
        let app = unsafe { &mut *ptr };
        if Instant::now() >= app.next_autostart_refresh {
            app.next_autostart_refresh = Instant::now() + Duration::from_secs(2);
            refresh_autostart_state(app);
        }
    }
    let app = unsafe { &mut *ptr };
    let live = app.live.snapshot();
    // 0.5) 收取异步加载的进程图标；有新图标则刷新面板
    if app.icons.poll() {
        invalidate_panel(app);
    }

    // 1) 托盘提示
    let tip = tray_tooltip(&live);
    tray_update_tip(app, &tip);

    // 2) 恢复提示（启动时检测到上次异常退出，显示一次）
    if !app.recovery_shown {
        if let Some(notice) = &live.recovery_notice {
            let text = format!("检测到上次异常退出：{notice}（未落盘片段不补记）");
            set_hint(app, text, 5);
            app.recovery_shown = true;
        }
    }

    // 3) 提示过期
    let mut hint_changed = false;
    if let Some(h) = &app.hint {
        if Instant::now() >= h.expires {
            app.hint = None;
            hint_changed = true;
        }
    }

    // 4) UIA 异步结果
    let mut uia_done = None;
    if let Some(rx) = &app.pending_uia {
        match rx.try_recv() {
            Ok(outcome) => uia_done = Some(outcome),
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                uia_done = Some(UiaOutcome::Unavailable {
                    reason: "thread_end".to_string(),
                    elapsed_ms: 0,
                });
            }
        }
    }
    if let Some(outcome) = uia_done {
        app.pending_uia = None;
        log_line(&app.log_path, &format!("jump {}", outcome.summary()));
        if outcome.is_success() {
            let msg = format!("任务管理器已定位目标（{}）", outcome.summary());
            set_hint(app, msg, 3);
            hint_changed = true;
        }
        app.last_uia = Some(outcome);
    }

    // 5) 设置页异步操作结果
    panel::poll_async_results(app);

    // 6) 重绘（仅在实时状态变化或提示变化时）
    let version_changed = app.seen_live_version != live.version;
    if version_changed || hint_changed {
        app.seen_live_version = live.version;
        invalidate_panel(app);
        invalidate_widget(app);
    }
    // 嵌在桌面层时保持小组件位于桌面图标层（SHELLDLL_DefView）之上，鼠标消息才不会被桌面拦截
    widget::ensure_desktop_z_order(app);

    // 7) 周期性收缩工作集（启动 4s 后首次，此后每 15s），把常驻 RSS 压到目标内
    if Instant::now() >= app.next_trim {
        trim_working_set();
        app.next_trim = Instant::now() + Duration::from_secs(15);
    }

    // 8) 冒烟自动退出
    if let Some(deadline) = app.smoke_exit_at {
        if Instant::now() >= deadline {
            log_line(&app.log_path, "smoke exit timer reached");
            app.smoke_exit_at = None;
            unsafe {
                PostQuitMessage(0);
            }
        }
    }
}

/// 导出辅助（面板设置页使用）。
pub fn spawn_export(app: &mut App) -> Receiver<Result<ExportResult, String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let dir = app.paths.data_dir.join("exports");
    if let Err(e) = app.cmd_tx.send(Command::ExportCsv { dir, reply: tx }) {
        log_line(&app.log_path, &format!("send export command failed: {e}"));
    }
    rx
}

/// 清空数据命令（面板设置页使用）。
pub fn send_clear_all(app: &mut App) -> Receiver<Result<(), String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    if let Err(e) = app.cmd_tx.send(Command::ClearAll { reply: tx }) {
        log_line(&app.log_path, &format!("send clear command failed: {e}"));
    }
    rx
}

/// 把配置里的进程分组过滤状态取出（供面板绘制使用；Windows 系统进程固定排除）。
pub fn group_filter(cfg: &Config) -> bool {
    cfg.metrics.show_background_processes
}

/// 小组件/主面板共用的状态颜色。
pub fn state_color(state: SessionState, media_playing: bool) -> COLORREF {
    match state {
        SessionState::Active => {
            if media_playing {
                rgb(59, 130, 246)
            } else {
                rgb(34, 197, 94)
            }
        }
        SessionState::Idle => rgb(245, 158, 11),
        SessionState::Paused => rgb(156, 163, 175),
        SessionState::Locked | SessionState::Suspended => rgb(156, 163, 175),
    }
}

/// 进程分组配色（图标占位方块）。
pub fn group_color(kind: ProcessGroupKind) -> COLORREF {
    match kind {
        ProcessGroupKind::App => rgb(59, 130, 246),
        ProcessGroupKind::Background => rgb(107, 114, 128),
        ProcessGroupKind::Windows => rgb(139, 92, 246),
    }
}

/// 排序键的中文列名。
pub fn sort_column_label(key: ProcessSortKey) -> &'static str {
    match key {
        ProcessSortKey::Duration => "今日使用时长",
        ProcessSortKey::Cpu => "CPU",
        ProcessSortKey::Memory => "内存",
        ProcessSortKey::Name => "进程名",
    }
}

impl LiveState {
    /// UI 侧取当前前台进程显示名（无则 None）。
    pub fn current_display(&self) -> Option<String> {
        self.current.as_ref().map(|c| {
            if c.display_name.trim().is_empty() {
                c.name.clone()
            } else {
                c.display_name.clone()
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_rotation_keeps_limited_backups() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("apptime.log");
        for i in 1..=5 {
            std::fs::write(&path, format!("log-content-{i}")).unwrap();
            rotate_log_with(&path, 5, 3);
        }
        assert!(!path.exists());
        assert_eq!(
            std::fs::read_to_string(log_backup_path(&path, 1)).unwrap(),
            "log-content-5"
        );
        assert_eq!(
            std::fs::read_to_string(log_backup_path(&path, 2)).unwrap(),
            "log-content-4"
        );
        assert_eq!(
            std::fs::read_to_string(log_backup_path(&path, 3)).unwrap(),
            "log-content-3"
        );
        assert!(!log_backup_path(&path, 4).exists());

        // 小于阈值不轮转
        std::fs::write(&path, "small").unwrap();
        rotate_log_with(&path, 100, 3);
        assert!(path.exists());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "small");
    }
}
