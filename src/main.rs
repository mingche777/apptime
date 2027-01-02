#![windows_subsystem = "windows"]
// 主程序为 Windows GUI 子系统：双击启动与开机自启均不创建控制台窗口，日志全部写入数据目录日志文件。
// 命令行交互由控制台子系统的 apptime-cli.exe 提供。
//! AppTime 主体二进制（M5 / v1.0）：后台常驻采集 + 存储接线 + 托盘/主面板/桌面小组件 + 开机自启/配置热更新。
//!
//! 线程：
//! - 采集线程（本文件 `collector_loop`）：1s 采样（`WindowsCollector` + 全量进程快照）：
//!   按 v1.3.0 口径"运行即计入"（所有非系统、非排除的运行进程并行累计，可重叠；空闲仍计入；
//!   锁屏/休眠/暂停不计），经状态机 → `TrackerCore` → `StorageWriter`（SQLite WAL）；
//!   每 2s 刷新全量进程指标（CPU/内存/分组/PID 明细），并把实时状态发布到 `LiveHandle` 供 UI 每秒读取；
//! - UI 线程（`apptime::ui::run`）：Win32 消息循环（托盘 + 主面板 + 桌面小组件）。
//!
//! 退出：UI 收到退出命令后返回；主线程发送 `Command::Shutdown` 给采集线程并 join，
//! 采集线程结束当前片段、flush 写缓冲、清除 `run_marker`（正常退出标记）。

use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use apptime::autostart;
use apptime::config::{default_data_dir, AppPaths, Config};
use apptime::domain::model::{process_key, Foreground, ProcessMetricInput};
use apptime::domain::process_resolver::ProcessResolver;
use apptime::domain::rules::{default_media_whitelist, default_process_rules};
use apptime::domain::session_state::local_day_string;
use apptime::live::{Command, LiveHandle};
use apptime::platform::windows::collector::WindowsCollector;
use apptime::platform::windows::process::{local_offset_seconds, visible_process_ids};
use apptime::platform::windows::process_metrics::ProcessMetricsSampler;
use apptime::platform::Collector;
use apptime::runtime::TrackerCore;
use apptime::storage::{now_unix_sec, run_if_due, StorageConfig, StorageWriter, Store};
use apptime::ui::{self, log_line, UiFlags};

const USAGE: &str = "apptime — Windows 按进程口径应用使用时间工具\n\
用法: apptime [选项]\n\
  --data-dir <目录>       覆盖数据目录（默认 %LOCALAPPDATA%\\AppTimeTracker）\n\
  --autostart             开机自启静默模式（不弹任何窗口/首次引导，仅托盘+小组件并立即采集）\n\
  --no-widget             不创建桌面小组件\n\
  --widget-fallback       强制桌面小组件使用置顶浮窗降级（验证降级路径；正常使用中可在小组件右键菜单/托盘菜单切换“总在最上面/沉到最下面”）\n\
  --smoke-exit-ms <毫秒>  启动后自动正常退出（验证/冒烟）\n\
  --simulate-locked-file <文件>  验证/调试：文件存在时按锁屏处理（用于验证锁屏停止计时，不影响正常使用）\n\
  --version               显示版本\n\
  --help, -h              显示本帮助\n";

#[derive(Debug, Default)]
struct Args {
    data_dir: Option<PathBuf>,
    autostart: bool,
    no_widget: bool,
    widget_fallback: bool,
    smoke_exit_ms: Option<u64>,
    simulate_locked_file: Option<PathBuf>,
    version: bool,
    help: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args::default();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--data-dir" => {
                let v = it.next().ok_or("--data-dir 需要路径参数".to_string())?;
                args.data_dir = Some(PathBuf::from(v));
            }
            "--autostart" => args.autostart = true,
            "--no-widget" => args.no_widget = true,
            "--widget-fallback" => args.widget_fallback = true,
            "--smoke-exit-ms" => {
                let v = it
                    .next()
                    .ok_or("--smoke-exit-ms 需要毫秒参数".to_string())?;
                args.smoke_exit_ms = Some(v.parse::<u64>().map_err(|e| e.to_string())?);
            }
            "--simulate-locked-file" => {
                let v = it
                    .next()
                    .ok_or("--simulate-locked-file 需要文件路径".to_string())?;
                args.simulate_locked_file = Some(PathBuf::from(v));
            }
            "--version" => args.version = true,
            "--help" | "-h" => args.help = true,
            other => return Err(format!("未知参数：{other}")),
        }
    }
    Ok(args)
}

struct CollectorInit {
    writer: StorageWriter,
    cfg: Config,
    live: LiveHandle,
    cmd_rx: mpsc::Receiver<Command>,
    log_path: PathBuf,
    recovery_notice: Option<String>,
    offset_sec: i32,
    process_started_at: Instant,
    metrics_trace: bool,
    simulate_locked_file: Option<PathBuf>,
}

fn now_wall_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn main() {
    let code = real_main();
    std::process::exit(code);
}

fn real_main() -> i32 {
    let process_started_at = Instant::now();
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}\n\n{USAGE}");
            return 2;
        }
    };
    if args.help {
        println!("{USAGE}");
        return 0;
    }
    if args.version {
        println!("apptime {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }

    let paths = AppPaths::resolve(args.data_dir.as_deref());
    if let Err(e) = paths.ensure_dirs() {
        eprintln!("无法创建数据目录 {}: {e}", paths.data_dir.display());
        return 1;
    }
    let log_path = paths.log_path.clone();

    // 单实例：按数据目录派生互斥体名。
    // - 普通重复启动：通知已有实例弹出主面板后退出（方案 7.3）；
    // - --autostart 重复启动（如登录脚本/用户误触发）：静默退出，绝不弹面板（M4）。
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    paths
        .data_dir
        .display()
        .to_string()
        .to_lowercase()
        .hash(&mut hasher);
    let mutex_name = format!(
        "Local\\AppTimeTracker_SingleInstance_{:016x}",
        hasher.finish()
    );
    let mutex_w = ui::win32::wide(&mutex_name);
    let mutex = unsafe { ui::win32::CreateMutexW(std::ptr::null_mut(), 1, mutex_w.as_ptr()) };
    if unsafe { ui::win32::GetLastError() } == 183 {
        // ERROR_ALREADY_EXISTS
        if args.autostart {
            log_line(
                &log_path,
                "another instance is running; autostart duplicate exiting silently",
            );
        } else {
            let cls = ui::win32::wide("AppTimeController");
            let title = ui::win32::wide(&paths.data_dir.display().to_string());
            let mut hwnd = std::ptr::null_mut();
            for _ in 0..10 {
                hwnd = unsafe { ui::win32::FindWindowW(cls.as_ptr(), title.as_ptr()) };
                if !hwnd.is_null() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if !hwnd.is_null() {
                unsafe {
                    ui::win32::PostMessageW(hwnd, ui::WM_SHOW_PANEL, 0, 0);
                }
            }
            log_line(
                &log_path,
                "another instance is running; signaled show panel and exiting",
            );
        }
        if !mutex.is_null() {
            unsafe {
                ui::win32::CloseHandle(mutex);
            }
        }
        return 0;
    }

    let loaded = Config::load(&paths.config_path);
    let mut cfg = loaded.config;
    // 安装器首选项（M5）：安装/升级时写入 HKCU\Software\AppTimeTracker\StartOnLogin（DWORD）。
    // 每次启动若存在则应用到配置并消费（删除该值），随后以 config.toml 为准：
    // 保证安装/升级时的勾选（含取消勾选）不会被旧配置覆盖，也不影响安装后在设置页里的手动开关。
    if let Some(pref) = autostart::consume_install_start_on_login_pref() {
        cfg.general.start_on_login = pref;
        if loaded.existed {
            if let Err(e) = cfg.save(&paths.config_path) {
                log_line(
                    &log_path,
                    &format!("save config with installer preference failed: {e}"),
                );
            }
        }
        log_line(
            &log_path,
            &format!("installer autostart preference applied start_on_login={pref}"),
        );
    }
    let first_run = !loaded.existed && !args.autostart;
    if let Some(err) = &loaded.parse_error {
        log_line(
            &log_path,
            &format!("config parse error, using defaults: {err}"),
        );
    }
    // 首次运行：在开始计时前显示隐私与数据说明页（--autostart 静默启动除外）
    if first_run {
        log_line(&log_path, "first run: showing privacy notice page");
        if !ui::first_run::show_privacy_page() {
            log_line(
                &log_path,
                "first run privacy page closed without acknowledgement; exiting",
            );
            return 0;
        }
        log_line(&log_path, "first run privacy notice acknowledged");
    }
    if !loaded.existed {
        // 首次运行（或说明页已确认）落盘一份默认配置，便于用户直接编辑
        let _ = cfg.save(&paths.config_path);
    }

    // 开机自启：启动时把配置与系统 Run/StartupApproved 项对齐（路径变化自动修复；系统禁用状态保留）
    let default_dir = default_data_dir();
    let (autostart_available, autostart_reason) = autostart::availability(&paths.data_dir);
    let autostart_keys = autostart::AutostartKeys::default_keys();
    match std::env::current_exe() {
        Ok(exe) => {
            let expected = autostart::expected_command(&exe, &paths.data_dir, &default_dir);
            match autostart::reconcile_on_start(
                &autostart_keys,
                cfg.general.start_on_login,
                &expected,
                autostart_available,
            ) {
                Ok(action) => log_line(
                    &log_path,
                    &format!(
                        "autostart reconcile action={} value_name={} available={} start_on_login={} reason={:?} command={}",
                        action.as_str(),
                        autostart_keys.value_name,
                        autostart_available,
                        cfg.general.start_on_login,
                        autostart_reason,
                        expected
                    ),
                ),
                Err(e) => log_line(&log_path, &format!("autostart reconcile failed: {e}")),
            }
        }
        Err(e) => log_line(&log_path, &format!("autostart resolve exe failed: {e}")),
    }

    log_line(
        &log_path,
        &format!(
            "start apptime version={} pid={} data_dir={} sample_ms={} idle_s={} metrics_ms={} widget_enabled={} autostart={} start_on_login={} parse_reloaded=true",
            env!("CARGO_PKG_VERSION"),
            std::process::id(),
            paths.data_dir.display(),
            cfg.general.sample_interval_ms,
            cfg.general.idle_threshold_s,
            cfg.metrics.interval_ms,
            cfg.ui.widget_enabled,
            args.autostart,
            cfg.general.start_on_login
        ),
    );

    // 打开存储（跟踪器模式：写 run_marker、检测上次异常退出）
    let storage_cfg = StorageConfig {
        store_process_path: cfg.privacy.store_process_path,
        log_path: Some(paths.log_path.clone()),
        busy_timeout_ms: 5000,
    };
    let store = match Store::open(&paths.db_path, &storage_cfg) {
        Ok(s) => s,
        Err(e) => {
            log_line(&log_path, &format!("fatal: open store failed: {e}"));
            eprintln!("无法打开数据库 {}: {e}", paths.db_path.display());
            if !mutex.is_null() {
                unsafe {
                    ui::win32::CloseHandle(mutex);
                }
            }
            return 1;
        }
    };
    let recovery_notice = store.recovery_report().map(|r| {
        format!(
            "崩溃计数 {}，最后 flush 距恢复约 {} 秒",
            r.crash_count,
            r.lost_window_upper_bound_s.unwrap_or(0)
        )
    });
    if let Some(r) = store.recovery_report() {
        log_line(
            &log_path,
            &format!(
                "recovered previous run marker={} crash_count={} lost_upper_bound_s={:?}",
                r.previous_marker, r.crash_count, r.lost_window_upper_bound_s
            ),
        );
    }

    // 月度清理（启动时检查是否到点；只删最早一天明细、保留日汇总）
    let offset_sec = local_offset_seconds();
    let today = local_day_string(now_unix_sec(), offset_sec);
    let month = today[..7.min(today.len())].to_string();
    match run_if_due(&store, &month, &cfg.retention_config()) {
        Ok(res) => {
            if res.ran {
                log_line(
                    &log_path,
                    &format!(
                        "retention ran reason={:?} deleted_day={:?} deleted_sessions={} detail_days_remaining={}",
                        res.reason, res.deleted_day, res.deleted_sessions, res.detail_days_remaining
                    ),
                );
            }
        }
        Err(e) => log_line(&log_path, &format!("retention check failed: {e}")),
    }

    // 采集依赖：解析器（含自身 PID/进程名与排除列表）、写缓冲、实时状态
    let self_name = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| "apptime.exe".to_string());
    let resolver = ProcessResolver::new(
        default_process_rules(),
        cfg.privacy.exclude_processes.clone(),
    )
    .with_self_pid(std::process::id())
    .with_self_name(&self_name);
    let writer = StorageWriter::new(store, cfg.writer_config());
    let live = LiveHandle::new();
    let (cmd_tx, cmd_rx) = mpsc::channel::<Command>();
    let timing = cfg.timing_config();

    let init = CollectorInit {
        writer,
        cfg: cfg.clone(),
        live: live.clone(),
        cmd_rx,
        log_path: log_path.clone(),
        recovery_notice,
        offset_sec,
        process_started_at,
        metrics_trace: std::env::var_os("APPTIME_METRICS_TRACE").is_some(),
        simulate_locked_file: args.simulate_locked_file.clone(),
    };
    let media_whitelist = default_media_whitelist();
    let idle_threshold_ms = timing.idle_threshold_ms;
    let media_status_detection = timing.media_status_detection;
    let collector_thread = std::thread::Builder::new()
        .name("apptime-collector".to_string())
        .spawn(move || {
            collector_loop(
                init,
                resolver,
                media_whitelist,
                idle_threshold_ms,
                media_status_detection,
            );
        });

    // UI（主线程）
    let ui_flags = UiFlags {
        no_widget: args.no_widget,
        widget_fallback: args.widget_fallback,
        autostart: args.autostart,
        smoke_exit_ms: args.smoke_exit_ms,
    };
    let app = ui::App::new(
        cfg,
        paths.clone(),
        live,
        cmd_tx.clone(),
        ui_flags,
        first_run,
    );
    log_line(
        &log_path,
        &format!(
            "main init done elapsed_ms={}",
            process_started_at.elapsed().as_millis()
        ),
    );
    let ui_code = ui::run(Box::new(app));

    // 通知采集线程正常退出（结束当前片段 + flush + end_run）并等待其完成
    let _ = cmd_tx.send(Command::Shutdown);
    drop(cmd_tx);
    if let Ok(handle) = collector_thread {
        if handle.join().is_err() {
            log_line(&log_path, "collector thread panicked");
        }
    }
    log_line(&log_path, &format!("exit cleanly code={ui_code}"));
    if !mutex.is_null() {
        unsafe {
            ui::win32::CloseHandle(mutex);
        }
    }
    ui_code
}

fn collector_loop(
    init: CollectorInit,
    resolver: ProcessResolver,
    media_whitelist: Vec<String>,
    idle_threshold_ms: i64,
    media_status_detection: bool,
) {
    let CollectorInit {
        writer,
        cfg,
        live,
        cmd_rx,
        log_path,
        recovery_notice,
        offset_sec,
        process_started_at,
        metrics_trace,
        simulate_locked_file,
    } = init;
    let tracker_resolver = resolver;

    let mut collector = WindowsCollector::new(
        tracker_resolver.clone(),
        media_whitelist,
        idle_threshold_ms,
        media_status_detection,
    );
    collector.set_lock_override_file(simulate_locked_file.clone());
    let mut metrics_sampler = ProcessMetricsSampler::with_default_buffer();

    let mut tracker = match TrackerCore::new(
        writer,
        tracker_resolver.clone(),
        cfg.timing_config(),
        offset_sec,
        now_unix_sec(),
        live.clone(),
        recovery_notice,
    ) {
        Ok(t) => t,
        Err(e) => {
            log_line(&log_path, &format!("fatal: init tracker failed: {e}"));
            return;
        }
    };

    let sample_ms = cfg.general.sample_interval_ms;
    let mut interval = Duration::from_millis(sample_ms);
    let mut metrics_every = (cfg.metrics.interval_ms / sample_ms).max(1);
    // 启动即发布一帧（当前为空状态），UI 不必等首秒
    tracker.publish_live(collector.now_mono(), now_wall_ms());
    log_line(
        &log_path,
        &format!(
            "collector started sample_ms={} metrics_every_ticks={} timing_mode=all_running overlap=true idle_counts=true media_status_detect={} media_available={:?} lock_override={:?} metrics_buffer_bytes={} startup_ms={}",
            sample_ms,
            metrics_every,
            media_status_detection,
            collector.media_availability(),
            collector.lock_override_file().map(|p| p.display().to_string()),
            metrics_sampler.capacity(),
            process_started_at.elapsed().as_millis()
        ),
    );

    let mut tick_no: u64 = 0;
    let mut next_tick = Instant::now() + interval;
    let mut shutdown_done = false;
    let mut last_running: Vec<String> = Vec::new();
    let mut last_state: Option<apptime::domain::model::SessionState> = None;
    let mut last_current: Option<(String, i64)> = None;

    loop {
        let wait = next_tick.saturating_duration_since(Instant::now());
        match cmd_rx.recv_timeout(wait) {
            Ok(cmd) => match cmd {
                Command::ReloadConfig(new_cfg) => {
                    if let Err(e) = tracker.apply_config(&new_cfg) {
                        log_line(&log_path, &format!("collector apply config failed: {e}"));
                    }
                    let new_timing = new_cfg.timing_config();
                    collector.apply_config(
                        &new_cfg.privacy.exclude_processes,
                        new_timing.idle_threshold_ms,
                        new_timing.media_status_detection,
                    );
                    let new_sample_ms = new_cfg.general.sample_interval_ms;
                    interval = Duration::from_millis(new_sample_ms);
                    metrics_every = (new_cfg.metrics.interval_ms / new_sample_ms).max(1);
                    next_tick = Instant::now() + interval;
                    log_line(
                            &log_path,
                            &format!(
                                "collector config applied sample_ms={} idle_ms={} metrics_every_ticks={} media_status_detect={} media_available={:?} excluded=[{}]",
                                new_sample_ms,
                                new_timing.idle_threshold_ms,
                                metrics_every,
                                new_timing.media_status_detection,
                                collector.media_availability(),
                                new_cfg.privacy.exclude_processes.join(",")
                            ),
                        );
                    continue;
                }
                other => {
                    let done = handle_command(other, &mut tracker, &collector, &live, &log_path);
                    if done {
                        shutdown_done = true;
                        break;
                    }
                    continue;
                }
            },
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                break;
            }
        }

        // 1) 每 tick 采样一帧界面状态 + 一次全量进程快照
        //    （快照既提供"运行即计入"的当前运行进程集合，也用于每 metrics_every tick 刷新指标行）
        let mut sample = collector.poll();
        let metrics_due = tick_no.is_multiple_of(metrics_every);
        match metrics_sampler.sample() {
            Ok(snap) => {
                if metrics_trace && metrics_due {
                    log_line(
                        &log_path,
                        &format!(
                            "metrics snapshot_ms={:.3} processes={} buffer_bytes={}",
                            snap.sample_ms,
                            snap.process_count,
                            metrics_sampler.capacity()
                        ),
                    );
                }
                let self_pid = std::process::id();
                let running: Vec<String> = snap
                    .entries
                    .iter()
                    .filter(|e| e.pid != self_pid)
                    .map(|e| e.name.clone())
                    .collect();
                last_running = running.clone();
                sample.running_processes = running;

                // 每 2s 刷新全量进程指标（CPU/内存/分组/PID 明细；系统进程在归并时过滤）
                if metrics_due {
                    let metrics: Vec<ProcessMetricInput> = snap
                        .entries
                        .iter()
                        .enumerate()
                        .filter(|(_, e)| e.pid != 0)
                        .map(|(i, e)| {
                            let cpu_pct = snap.cpu.per_entry.get(i).copied().unwrap_or(0.0);
                            let mem_bytes = if e.ws_private > 0 {
                                e.ws_private as u64
                            } else {
                                e.working_set
                            };
                            ProcessMetricInput {
                                pid: e.pid,
                                name: e.name.clone(),
                                cpu_pct,
                                mem_bytes,
                            }
                        })
                        .collect();
                    let visible = visible_process_ids();
                    let (fg_pid, fg_name) = match &sample.foreground {
                        Foreground::Process { pid, name } => (Some(*pid), Some(name.clone())),
                        _ => (None, None),
                    };
                    let rows = tracker.merge_rows(&metrics, &visible, fg_pid, fg_name.as_deref());
                    tracker.set_metrics_rows(
                        rows,
                        snap.sample_ms,
                        snap.process_count,
                        now_wall_ms(),
                    );
                }
            }
            Err(e) => {
                // 快照失败时沿用上一次运行进程集合，避免误关全部打开片段
                sample.running_processes = last_running.clone();
                if tick_no.is_multiple_of(metrics_every * 30) {
                    log_line(&log_path, &format!("process metrics sample failed: {e}"));
                }
            }
        }

        // 2) 状态机 + 多进程并行累计 + 写缓冲
        if let Err(e) = tracker.observe(&sample) {
            log_line(&log_path, &format!("observe/store error: {e}"));
        }
        let cur_state = tracker.state();
        if last_state != Some(cur_state) {
            log_line(
                &log_path,
                &format!(
                    "session state {} -> {}",
                    last_state.map(|s| s.as_str()).unwrap_or("none"),
                    cur_state.as_str()
                ),
            );
            last_state = Some(cur_state);
        }

        // 3) 发布实时状态；当前前台应用变化时写一行日志，便于实机验证核对今日累计与开始时刻
        let live_snap = tracker.publish_live(collector.now_mono(), now_wall_ms());
        let current_tag = live_snap
            .current
            .as_ref()
            .map(|c| (process_key(&c.name), c.today_first_used_utc_ms));
        if current_tag != last_current {
            match &live_snap.current {
                Some(cur) => log_line(
                    &log_path,
                    &format!(
                        "current app name={} display={} today_s={} first_used_utc_ms={} state={}",
                        cur.name,
                        cur.display_name,
                        cur.today_duration_s,
                        cur.today_first_used_utc_ms,
                        cur_state.as_str()
                    ),
                ),
                None => log_line(
                    &log_path,
                    &format!("current app none state={}", cur_state.as_str()),
                ),
            }
            last_current = current_tag;
        }

        tick_no = tick_no.wrapping_add(1);
        next_tick += interval;
        let now = Instant::now();
        if next_tick <= now {
            // 系统睡眠/卡顿后不追赶积压 tick，直接对齐到下一个周期
            next_tick = now + interval;
        }
    }

    if !shutdown_done {
        if let Err(e) = tracker.shutdown(collector.now_mono()) {
            log_line(&log_path, &format!("collector shutdown error: {e}"));
        }
    }
    log_line(
        &log_path,
        &format!(
            "collector stopped ticks={} today_day={} today_total_s={} pending_segments={}",
            tick_no,
            tracker.today_day(),
            tracker.today_total_s(),
            tracker.pending_segments()
        ),
    );
}

fn handle_command(
    cmd: Command,
    tracker: &mut TrackerCore,
    collector: &WindowsCollector,
    live: &LiveHandle,
    log_path: &std::path::Path,
) -> bool {
    match cmd {
        Command::Pause => {
            let now = collector.now_mono();
            if let Err(e) = tracker.pause(now) {
                log_line(log_path, &format!("pause error: {e}"));
            }
            let snap = tracker.publish_live(now, now_wall_ms());
            if let Some(cur) = &snap.current {
                log_line(
                    log_path,
                    &format!(
                        "paused current name={} display={} today_s={} first_used_utc_ms={}",
                        cur.name,
                        cur.display_name,
                        cur.today_duration_s,
                        cur.today_first_used_utc_ms
                    ),
                );
            }
            log_line(log_path, "paused recording by user");
            let _ = live;
            false
        }
        Command::Resume => {
            tracker.resume();
            let _ = tracker.publish_live(collector.now_mono(), now_wall_ms());
            log_line(log_path, "resumed recording by user");
            false
        }
        Command::Shutdown => {
            if let Err(e) = tracker.shutdown(collector.now_mono()) {
                log_line(log_path, &format!("shutdown error: {e}"));
            }
            true
        }
        Command::ExportCsv { dir, reply } => {
            let res = tracker.export_csv(&dir);
            if let Ok(r) = &res {
                log_line(
                    log_path,
                    &format!(
                        "exported csv summary_rows={} detail_rows={} dir={}",
                        r.summary_rows,
                        r.detail_rows,
                        dir.display()
                    ),
                );
            } else if let Err(e) = &res {
                log_line(log_path, &format!("export csv failed: {e}"));
            }
            let _ = reply.send(res);
            false
        }
        Command::ReloadConfig(_) => false,
        Command::ClearAll { reply } => {
            let res = tracker
                .clear_all(collector.now_mono(), now_unix_sec())
                .map_err(|e| e.to_string());
            if res.is_ok() {
                log_line(log_path, "cleared all data");
            } else if let Err(e) = &res {
                log_line(log_path, &format!("clear all failed: {e}"));
            }
            let _ = reply.send(res);
            let _ = tracker.publish_live(collector.now_mono(), now_wall_ms());
            false
        }
    }
}
