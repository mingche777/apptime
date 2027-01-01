//! M1 实机探针：验证采集/口径内核在真实 Windows 上的行为。
//!
//! 用法：
//!   cargo run --example m1_probe                 # 实时采样 10 秒并打印状态/片段/进程列表
//!   cargo run --example m1_probe -- --seconds 20 # 指定实时采样秒数
//!   cargo run --example m1_probe -- --bench 300  # 进程快照性能/CPU 口径/媒体检测基准
//!
//! 不读取窗口标题；仅在内存中解析进程映像名与指标。

use std::collections::HashSet;
use std::thread;
use std::time::{Duration, Instant};

use apptime::domain::media::MediaSignals;
use apptime::domain::model::{EndReason, Foreground, MonoTime, ProcessGroupKind, Sample};
use apptime::domain::process_resolver::ProcessResolver;
use apptime::domain::rules::{default_media_whitelist, default_process_rules};
use apptime::domain::session_state::{SessionStateMachine, TimingConfig};
use apptime::platform::windows::media::MediaDetector;
use apptime::platform::windows::process;
use apptime::platform::windows::process_metrics::{
    ProcessMetricsSampler, DEFAULT_INITIAL_BUFFER_BYTES,
};
use apptime::platform::windows::WindowsCollector;
use apptime::platform::Collector;

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn fmt_fg(fg: &Foreground) -> String {
    match fg {
        Foreground::Process { pid, name } => format!("Process({name}, pid={pid})"),
        Foreground::Excluded { pid, name } => format!("Excluded({name}, pid={pid})"),
        Foreground::Unknown => "Unknown".to_string(),
    }
}

fn main() {
    let mut seconds: u64 = 10;
    let mut bench_n: Option<usize> = None;
    let mut media_only = false;
    let mut uwp_only = false;
    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--seconds" => {
                if i + 1 < args.len() {
                    seconds = args[i + 1].parse().unwrap_or(10);
                    i += 1;
                }
            }
            "--bench" => {
                if i + 1 < args.len() {
                    bench_n = args[i + 1].parse().ok();
                    i += 1;
                }
            }
            "--media" => media_only = true,
            "--uwp" => uwp_only = true,
            _ => {}
        }
        i += 1;
    }

    println!("== apptime M1 探针 ==");
    println!("self_pid = {}", process::current_process_id());
    println!(
        "idle_ms = {}, local_offset_sec = {}, input_desktop = {:?}, locked = {}",
        process::idle_milliseconds(),
        process::local_offset_seconds(),
        process::input_desktop_name(),
        process::is_workstation_locked()
    );
    if let Some(fg) = process::foreground_target() {
        println!(
            "foreground target: hwnd={:#x} pid={} name={} via_uwp={} class={}",
            fg.hwnd,
            fg.pid,
            fg.name,
            fg.via_uwp,
            process::class_name(fg.hwnd)
        );
    } else {
        println!("foreground target: None");
    }

    let rules = default_process_rules();
    let resolver = ProcessResolver::new(rules, Vec::<String>::new())
        .with_self_pid(process::current_process_id());
    println!(
        "rules: apps={}, windows_processes={}",
        resolver.rules().app_count(),
        resolver.rules().windows_process_count()
    );

    let visible = process::visible_process_ids();
    println!("visible_process_ids ({}): {:?}", visible.len(), visible);

    if let Some(n) = bench_n {
        run_bench(&resolver, n);
    } else if media_only {
        run_media_probe(seconds);
    } else if uwp_only {
        run_uwp_probe();
    } else {
        run_live(&resolver, seconds);
    }
}

fn run_uwp_probe() {
    use apptime::platform::windows::ffi;
    unsafe extern "system" fn cb(h: ffi::HWND, lparam: ffi::LPARAM) -> ffi::BOOL {
        let out = &mut *(lparam as *mut Vec<process::Hwnd>);
        let hw = h as process::Hwnd;
        if process::class_name(hw).eq_ignore_ascii_case("ApplicationFrameWindow") {
            out.push(hw);
        }
        1
    }
    let mut frames: Vec<process::Hwnd> = Vec::new();
    unsafe {
        ffi::EnumWindows(Some(cb), &mut frames as *mut _ as ffi::LPARAM);
    }
    println!("\n-- UWP 映射检查 --");
    println!("ApplicationFrameWindow 顶层窗口数：{}", frames.len());
    for h in frames {
        let host_pid = process::window_pid(h);
        println!(
            "  hwnd={:#x} host_pid={} host_name={:?} -> {:?}",
            h,
            host_pid,
            process::image_name_for_pid(host_pid),
            process::resolve_foreground_target(h)
        );
    }
    let visible = process::visible_process_ids();
    println!("visible_process_ids（{}）：", visible.len());
    for pid in visible {
        println!(
            "  pid={pid} name={:?} pid0={pid:04}",
            process::image_name_for_pid(pid)
        );
    }
}

fn run_media_probe(seconds: u64) {
    println!("\n-- 媒体检测采样 {seconds} 秒（每秒 1 次）--");
    let mut detector = MediaDetector::new(Vec::<String>::new(), default_media_whitelist());
    for i in 1..=seconds {
        let fg = process::foreground_target();
        let fg_arg = fg.as_ref().map(|t| (t.hwnd, Some(t.name.as_str())));
        let t0 = Instant::now();
        let signals = detector.sample(fg_arg);
        println!(
            "t={}s signals={:?} any={} elapsed={:.2}ms gsmtc_enabled={} wasapi_enabled={} fg={:?}",
            i,
            signals,
            signals.any(),
            t0.elapsed().as_secs_f64() * 1000.0,
            detector.gsmtc_enabled(),
            detector.wasapi_enabled(),
            fg.as_ref().map(|t| t.name.as_str())
        );
        thread::sleep(Duration::from_secs(1));
    }
}

fn run_live(resolver: &ProcessResolver, seconds: u64) {
    println!("\n-- 实时采样 {seconds} 秒（Δ=1s，指标每 2s，空闲阈值 60s，媒体豁免开）--");
    let mut collector =
        WindowsCollector::new(resolver.clone(), default_media_whitelist(), 60_000, true);
    let mut sm = SessionStateMachine::new(TimingConfig::default()).unwrap();
    let mut metrics = ProcessMetricsSampler::with_default_buffer();
    let mut all_segments = Vec::new();
    let mut sample_times: Vec<f64> = Vec::new();
    let start = Instant::now();

    for tick in 1..=seconds {
        // 对齐到 1s 节拍
        let target = Duration::from_millis(tick * 1000);
        let elapsed = start.elapsed();
        if target > elapsed {
            thread::sleep(target - elapsed);
        }

        let sample: Sample = collector.poll();
        let segs = sm.observe(&sample);
        for s in &segs {
            println!(
                "  [segment] {} {}s day={} reason={} ({}..{})",
                s.process_name,
                s.duration_s,
                s.day,
                s.end_reason.as_str(),
                s.started_at,
                s.ended_at
            );
        }
        all_segments.extend(segs);

        let fg = sample.foreground.process().map(|(n, p)| (p, n.to_string()));
        println!(
            "t={:>5}ms state={:<6} fg={:<38} idle={:>6}ms locked={} media_raw={} confirmed_media={} open={:?}",
            sample.at.as_ms(),
            sm.state().as_str(),
            fmt_fg(&sample.foreground),
            sample.idle_ms,
            sample.locked,
            sample.media_playing_raw,
            sm.media_confirmed(),
            sm.open_process_names()
        );

        // 指标：每 2 个 tick（2s）刷新一次
        if tick % 2 == 1 || seconds == 1 {
            match metrics.sample() {
                Ok(snap) => {
                    sample_times.push(snap.sample_ms);
                    let visible = process::visible_process_ids();
                    let rows = resolver.merge_rows(
                        &snap_to_metrics(&snap),
                        &visible,
                        fg.as_ref().map(|(p, _)| *p),
                        fg.as_ref().map(|(_, n)| n.as_str()),
                    );
                    let mut apps = 0;
                    let mut bg = 0;
                    let mut win = 0;
                    for r in &rows {
                        match r.group_kind {
                            ProcessGroupKind::App => apps += 1,
                            ProcessGroupKind::Background => bg += 1,
                            ProcessGroupKind::Windows => win += 1,
                        }
                    }
                    println!(
                        "  [metrics] procs={} rows={} (app={} bg={} win={}) sample={:.2}ms syscall={:.2}ms parse={:.2}ms buf={}KB/{}KB grow={} sys_busy={:.2}% sum_excl_idle={:.2}%",
                        snap.process_count,
                        rows.len(),
                        apps,
                        bg,
                        win,
                        snap.sample_ms,
                        snap.syscall_ms,
                        snap.parse_ms,
                        snap.used_bytes / 1024,
                        snap.capacity / 1024,
                        snap.grow_count,
                        snap.cpu.system_busy_pct,
                        snap.cpu.sum_excl_idle_pct
                    );
                    let mut top: Vec<_> = rows.iter().collect();
                    top.sort_by(|a, b| {
                        b.cpu_pct
                            .partial_cmp(&a.cpu_pct)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                    for r in top.iter().take(5) {
                        println!(
                            "    row {:<28} kind={:<10} label={:<18} cpu={:>5.2}% mem={:>8.1}MB pids={} fg={}",
                            r.process_name,
                            r.group_kind.as_str(),
                            r.group_label.as_deref().unwrap_or("-"),
                            r.cpu_pct,
                            r.mem_bytes as f64 / 1024.0 / 1024.0,
                            r.pids.len(),
                            r.is_foreground
                        );
                    }
                }
                Err(e) => println!("  [metrics] 失败：{e}"),
            }
        }
    }

    let mono_now = MonoTime(start.elapsed().as_millis() as i64);
    let tail = sm.finish(mono_now, EndReason::Exit);
    for s in &tail {
        println!(
            "  [segment] {} {}s day={} reason={}",
            s.process_name,
            s.duration_s,
            s.day,
            s.end_reason.as_str()
        );
    }
    all_segments.extend(tail);

    let total: u32 = all_segments.iter().map(|s| s.duration_s).sum();
    println!(
        "\n采集结束：共 {} 条片段，合计 {}s；media detector (gsmtc, wasapi) = {:?}",
        all_segments.len(),
        total,
        collector.media_availability()
    );
    if !sample_times.is_empty() {
        println!(
            "指标采样 {} 次，平均 {:.2}ms",
            sample_times.len(),
            sample_times.iter().sum::<f64>() / sample_times.len() as f64
        );
    }
}

fn snap_to_metrics(
    snap: &apptime::platform::windows::process_metrics::ProcessSnapshotSample,
) -> Vec<apptime::domain::model::ProcessMetricInput> {
    snap.entries
        .iter()
        .zip(snap.cpu.per_entry.iter())
        .map(|(e, &cpu)| apptime::domain::model::ProcessMetricInput {
            pid: e.pid,
            name: e.name.clone(),
            cpu_pct: cpu,
            mem_bytes: e.ws_private.max(0) as u64,
        })
        .collect()
}

fn run_bench(resolver: &ProcessResolver, n: usize) {
    println!("\n-- 进程快照基准（n={n}）--");
    let mut sampler = ProcessMetricsSampler::with_default_buffer();
    println!("初始缓冲：{} KB", DEFAULT_INITIAL_BUFFER_BYTES / 1024);
    for _ in 0..5 {
        let _ = sampler.sample();
    }
    let mut total_ms = Vec::with_capacity(n);
    let mut syscall_ms = Vec::with_capacity(n);
    let mut parse_ms = Vec::with_capacity(n);
    let mut counts = Vec::with_capacity(n);
    let mut used = 0usize;
    let mut cap = sampler.capacity();
    for _ in 0..n {
        match sampler.sample() {
            Ok(s) => {
                total_ms.push(s.sample_ms);
                syscall_ms.push(s.syscall_ms);
                parse_ms.push(s.parse_ms);
                counts.push(s.process_count);
                used = s.used_bytes;
                cap = s.capacity;
            }
            Err(e) => {
                println!("采样失败：{e}");
                return;
            }
        }
    }
    let mut sorted = total_ms.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mean = total_ms.iter().sum::<f64>() / total_ms.len() as f64;
    let mut sys_sorted = syscall_ms.clone();
    sys_sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mut parse_sorted = parse_ms.clone();
    parse_sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mut c_sorted = counts.clone();
    c_sorted.sort_unstable();

    println!(
        "total_ms: mean={mean:.2} p50={:.2} p95={:.2} p99={:.2} max={:.2}",
        percentile(&sorted, 0.50),
        percentile(&sorted, 0.95),
        percentile(&sorted, 0.99),
        sorted.last().copied().unwrap_or(0.0)
    );
    println!(
        "syscall_ms: p50={:.2} p95={:.2} max={:.2}",
        percentile(&sys_sorted, 0.50),
        percentile(&sys_sorted, 0.95),
        sys_sorted.last().copied().unwrap_or(0.0)
    );
    println!(
        "parse+cpu_ms: p50={:.2} p95={:.2} max={:.2}",
        percentile(&parse_sorted, 0.50),
        percentile(&parse_sorted, 0.95),
        parse_sorted.last().copied().unwrap_or(0.0)
    );
    println!(
        "process_count: min={} p50={} max={}",
        c_sorted.first().copied().unwrap_or(0),
        c_sorted[c_sorted.len() / 2],
        c_sorted.last().copied().unwrap_or(0)
    );
    println!(
        "buffer: used={}KB capacity={}KB grow_count={}",
        used / 1024,
        cap / 1024,
        sampler.grow_count()
    );

    // CPU / 内存口径校验（1s 间隔）与进程列表归并
    println!("\n-- CPU/内存口径校验（间隔 1s）--");
    let mut cal = ProcessMetricsSampler::with_default_buffer();
    if let Ok(first) = cal.sample() {
        println!("基线快照：{} 进程", first.process_count);
        // 找几个有代表性的进程名（不做修改，仅打印）
        let _ = first;
        thread::sleep(Duration::from_secs(1));
        match cal.sample() {
            Ok(second) => {
                let diff = second.cpu.sum_excl_idle_pct - second.cpu.system_busy_pct;
                println!(
                    "system_busy={:.2}% sum_excl_idle={:.2}% diff={:+.2}pp",
                    second.cpu.system_busy_pct, second.cpu.sum_excl_idle_pct, diff
                );
                let mut idx: Vec<usize> = (0..second.entries.len()).collect();
                idx.sort_by(|&a, &b| {
                    second.cpu.per_entry[b]
                        .partial_cmp(&second.cpu.per_entry[a])
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                println!("CPU Top 8（任务管理器口径，100% = 全部逻辑核心）：");
                for &i in idx.iter().take(8) {
                    let e = &second.entries[i];
                    println!(
                        "  pid={:<6} {:<28} cpu={:>6.2}% mem={:>8.1}MB ws={:>8.1}MB",
                        e.pid,
                        e.name,
                        second.cpu.per_entry[i],
                        e.ws_private.max(0) as f64 / 1024.0 / 1024.0,
                        e.working_set as f64 / 1024.0 / 1024.0
                    );
                }
                let mem_total: f64 = second
                    .entries
                    .iter()
                    .map(|e| e.ws_private.max(0) as f64)
                    .sum::<f64>()
                    / 1024.0
                    / 1024.0;
                println!("同名私有工作集总量（全部进程）：{mem_total:.1} MB");

                let visible: HashSet<u32> = process::visible_process_ids();
                let fg = process::foreground_target();
                let metrics = snap_to_metrics(&second);
                let rows = resolver.merge_rows(
                    &metrics,
                    &visible,
                    fg.as_ref().map(|t| t.pid),
                    fg.as_ref().map(|t| t.name.as_str()),
                );
                let mut app = 0;
                let mut bg = 0;
                let mut win = 0;
                for r in &rows {
                    match r.group_kind {
                        ProcessGroupKind::App => app += 1,
                        ProcessGroupKind::Background => bg += 1,
                        ProcessGroupKind::Windows => win += 1,
                    }
                }
                println!(
                    "进程归并：{} PID → {} 行（应用 {} / 后台 {} / Windows {}）",
                    second.process_count,
                    rows.len(),
                    app,
                    bg,
                    win
                );
                println!("应用分组行：");
                for r in rows
                    .iter()
                    .filter(|r| r.group_kind == ProcessGroupKind::App)
                    .take(20)
                {
                    println!(
                        "  {:<28} display={:<22} label={:<22} pids={} fg={}",
                        r.process_name,
                        r.display_name,
                        r.group_label.as_deref().unwrap_or("-"),
                        r.pids.len(),
                        r.is_foreground
                    );
                }
                // UWP 映射验证（若“设置”正在运行）
                let settings = rows
                    .iter()
                    .find(|r| r.process_name.eq_ignore_ascii_case("SystemSettings.exe"));
                let host = rows.iter().find(|r| {
                    r.process_name
                        .eq_ignore_ascii_case("ApplicationFrameHost.exe")
                });
                println!(
                    "UWP 检查：SystemSettings 行={}，ApplicationFrameHost 行={}",
                    settings.is_some(),
                    host.is_some()
                );
            }
            Err(e) => println!("二次采样失败：{e}"),
        }
    }

    // 媒体检测耗时与信号
    println!("\n-- 媒体检测（GSMTC + WASAPI + 全屏兜底）--");
    let mut detector = MediaDetector::new(Vec::<String>::new(), default_media_whitelist());
    let fg = process::foreground_target();
    let fg_arg = fg.as_ref().map(|t| (t.hwnd, Some(t.name.as_str())));
    let t0 = Instant::now();
    let signals: MediaSignals = detector.sample(fg_arg);
    let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "signals={:?} any={} elapsed={:.2}ms gsmtc_enabled={} wasapi_enabled={}",
        signals,
        signals.any(),
        elapsed,
        detector.gsmtc_enabled(),
        detector.wasapi_enabled()
    );
    let t1 = Instant::now();
    let second = detector.sample(fg_arg);
    println!(
        "第二次：signals={:?} elapsed={:.2}ms",
        second,
        t1.elapsed().as_secs_f64() * 1000.0
    );
}
