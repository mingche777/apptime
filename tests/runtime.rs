//! v1.3.0 运行时核心测试：`TrackerCore` 的"运行即计入"多进程并行累计、空闲仍计入、
//! 锁屏停止、系统进程排除、实时状态叠加、暂停/恢复/退出落库、启动基线、跨日切分、清空与导出。

use std::collections::{BTreeMap, HashSet};

use apptime::config::Config;
use apptime::domain::model::{
    Foreground, MonoTime, ProcessGroupKind, ProcessMetricInput, Sample, SessionState,
};
use apptime::domain::process_resolver::ProcessResolver;
use apptime::domain::rules::default_process_rules;
use apptime::domain::session_state::{local_day_string, TimingConfig};
use apptime::live::LiveHandle;
use apptime::runtime::TrackerCore;
use apptime::storage::repo::META_RUN_MARKER;
use apptime::storage::{
    now_unix_sec, AppendStats, StorageConfig, StorageWriter, Store, WriterConfig,
};

const T0_WALL_MS: i64 = 1_798_682_400_000;
const OFFSET: i32 = 8 * 3600;

fn fg_proc(pid: u32, name: &str) -> Foreground {
    Foreground::Process {
        pid,
        name: name.to_string(),
    }
}

fn sample_full(
    at_ms: i64,
    wall_ms: i64,
    fg: Foreground,
    running: &[&str],
    idle_ms: u32,
    locked: bool,
    suspended: bool,
) -> Sample {
    Sample {
        at: MonoTime(at_ms),
        wall_utc_ms: wall_ms,
        local_offset_sec: OFFSET,
        foreground: fg,
        running_processes: running.iter().map(|s| s.to_string()).collect(),
        idle_ms,
        locked,
        suspended,
        media_playing_raw: false,
    }
}

fn sample(at_ms: i64, fg: Foreground, running: &[&str]) -> Sample {
    sample_full(at_ms, T0_WALL_MS + at_ms, fg, running, 0, false, false)
}

fn resolver() -> ProcessResolver {
    ProcessResolver::new(default_process_rules(), Vec::<String>::new()).with_self_pid(424_242)
}

fn open_writer(dir: &std::path::Path) -> StorageWriter {
    let store = Store::open(dir.join("data.db"), &StorageConfig::default()).expect("open store");
    StorageWriter::new(
        store,
        WriterConfig {
            flush_interval_ms: 60_000,
            ..WriterConfig::default()
        },
    )
}

fn new_tracker(dir: &std::path::Path, live: LiveHandle, now_unix: i64) -> TrackerCore {
    TrackerCore::new(
        open_writer(dir),
        resolver(),
        TimingConfig::default(),
        OFFSET,
        now_unix,
        live,
        None,
    )
    .expect("tracker")
}

fn metric(pid: u32, name: &str) -> ProcessMetricInput {
    ProcessMetricInput {
        pid,
        name: name.to_string(),
        cpu_pct: 1.0,
        mem_bytes: 1024 * 1024,
    }
}

fn daily_map(store: &Store, day: &str) -> BTreeMap<String, i64> {
    store
        .daily_stats(day)
        .unwrap()
        .into_iter()
        .map(|r| (r.process_name.to_lowercase(), r.duration_s))
        .collect()
}

#[test]
fn hot_config_updates_idle_display_and_exclusions() {
    let dir = tempfile::tempdir().unwrap();
    let live = LiveHandle::new();
    let mut t = new_tracker(dir.path(), live, T0_WALL_MS / 1000);

    // t=0：chrome 与 QQMusic 同时运行
    t.observe(&sample(
        0,
        fg_proc(100, "chrome.exe"),
        &["chrome.exe", "QQMusic.exe"],
    ))
    .unwrap();

    // 热更新：空闲显示阈值 60s → 2s；t=2000 时 idle=2500ms 进入 Idle，但计时不中断
    let mut cfg = Config::default();
    cfg.general.idle_threshold_s = 2;
    t.apply_config(&cfg).unwrap();
    t.observe(&sample_full(
        2000,
        T0_WALL_MS + 2000,
        fg_proc(100, "chrome.exe"),
        &["chrome.exe", "QQMusic.exe"],
        2500,
        false,
        false,
    ))
    .unwrap();
    assert_eq!(t.state(), SessionState::Idle);
    let l = t.publish_live(MonoTime(2000), T0_WALL_MS + 2000);
    let cur = l.current.as_ref().unwrap();
    assert_eq!(cur.name, "chrome.exe");
    assert_eq!(cur.today_duration_s, 2, "今日累计时长含实时打开片段");
    assert_eq!(cur.today_first_used_utc_ms, T0_WALL_MS);
    assert_eq!(l.today_total_s, 4, "空闲时两个进程各 2s，合计 4s");

    // 热更新排除进程：chrome.exe 关闭片段并停止累计，QQMusic 继续；列表也不再出现
    cfg.general.idle_threshold_s = 60;
    cfg.privacy.exclude_processes = vec!["chrome.exe".into()];
    t.apply_config(&cfg).unwrap();
    t.observe(&sample(
        3000,
        fg_proc(100, "chrome.exe"),
        &["chrome.exe", "QQMusic.exe"],
    ))
    .unwrap();
    let metrics = vec![
        metric(100, "chrome.exe"),
        metric(200, "Code.exe"),
        metric(300, "svchost.exe"),
    ];
    let rows = t.merge_rows(&metrics, &HashSet::new(), None, None);
    let names: Vec<&str> = rows.iter().map(|r| r.process_name.as_str()).collect();
    assert_eq!(names, vec!["Code.exe"], "排除项与系统进程都不在列表");
    assert_eq!(t.today_duration_for("chrome.exe"), 3);
    // QQMusic 仍在运行；4s 后 chrome 解排除从 4s 重新开启
    cfg.privacy.exclude_processes.clear();
    t.apply_config(&cfg).unwrap();
    t.observe(&sample(
        4000,
        fg_proc(100, "chrome.exe"),
        &["chrome.exe", "QQMusic.exe"],
    ))
    .unwrap();
    let rows = t.merge_rows(&metrics, &HashSet::new(), None, None);
    let names: Vec<&str> = rows.iter().map(|r| r.process_name.as_str()).collect();
    assert_eq!(names, vec!["chrome.exe", "Code.exe"]);
    t.shutdown(MonoTime(4000)).unwrap();
    let day = local_day_string(T0_WALL_MS / 1000, OFFSET);
    let m = daily_map(t.store(), &day);
    assert_eq!(m.get("chrome.exe"), Some(&3));
    assert_eq!(m.get("qqmusic.exe"), Some(&4));
    assert!(!m.contains_key("svchost.exe"));
}

#[test]
fn live_durations_all_running_overlap_pause_resume_shutdown_persist() {
    let dir = tempfile::tempdir().unwrap();
    let live = LiveHandle::new();
    let mut t = new_tracker(dir.path(), live.clone(), T0_WALL_MS / 1000);
    let day = local_day_string(T0_WALL_MS / 1000, OFFSET);
    assert_eq!(day, "2026-12-31");

    // t=0：chrome 在前台，Code 在后台运行，svchost 为系统进程
    let running = ["chrome.exe", "Code.exe", "svchost.exe"];
    t.observe(&sample(0, fg_proc(100, "chrome.exe"), &running))
        .unwrap();
    let l0 = t.publish_live(MonoTime(0), T0_WALL_MS);
    assert_eq!(l0.state, SessionState::Active);
    let cur = l0.current.as_ref().expect("current process");
    assert_eq!(cur.name, "chrome.exe");
    assert_eq!(cur.pid, 100);
    assert_eq!(cur.today_duration_s, 0);
    assert_eq!(cur.today_first_used_utc_ms, T0_WALL_MS);
    assert_eq!(l0.today_total_s, 0);

    // 注入全量指标行（同名 chrome PID 归并；svchost 被过滤）
    let metrics = vec![
        metric(100, "chrome.exe"),
        metric(101, "chrome.exe"),
        metric(200, "Code.exe"),
        metric(300, "svchost.exe"),
    ];
    let mut visible = HashSet::new();
    visible.insert(200u32);
    let rows = t.merge_rows(&metrics, &visible, Some(100), Some("chrome.exe"));
    assert_eq!(rows.len(), 2);
    t.set_metrics_rows(rows, 1.5, 4, T0_WALL_MS);

    // t=1000 仍在运行；在 1500ms 发布：两个进程各 1s，合计 2s（可重叠，大于经过时间 1.5s）
    t.observe(&sample(1000, fg_proc(100, "chrome.exe"), &running))
        .unwrap();
    let l1 = t.publish_live(MonoTime(1500), T0_WALL_MS + 1500);
    assert_eq!(l1.current.as_ref().unwrap().today_duration_s, 1);
    assert_eq!(
        l1.current.as_ref().unwrap().today_first_used_utc_ms,
        T0_WALL_MS
    );
    assert_eq!(l1.today_total_s, 2);
    let chrome_row = l1
        .processes
        .iter()
        .find(|r| r.process_name == "chrome.exe")
        .unwrap();
    let code_row = l1
        .processes
        .iter()
        .find(|r| r.process_name == "Code.exe")
        .unwrap();
    assert_eq!(chrome_row.today_duration_s, 1);
    assert_eq!(code_row.today_duration_s, 1);
    assert!(chrome_row.is_foreground);
    assert!(!code_row.is_foreground);
    assert_eq!(chrome_row.pids.len(), 2);
    assert_eq!(
        l1.processes.get(1).unwrap().group_kind,
        ProcessGroupKind::App
    );

    // t=3000 前台切到 Code.exe：两者仍在运行，chrome 不切分；两者各 3s，合计 6s
    t.observe(&sample(3000, fg_proc(200, "Code.exe"), &running))
        .unwrap();
    let l3 = t.publish_live(MonoTime(3000), T0_WALL_MS + 3000);
    let cur3 = l3.current.as_ref().unwrap();
    assert_eq!(cur3.name, "Code.exe");
    assert_eq!(
        cur3.today_duration_s, 3,
        "切到 Code 时显示其今日累计，不重置"
    );
    assert_eq!(cur3.today_first_used_utc_ms, T0_WALL_MS);
    assert_eq!(l3.today_total_s, 6);
    let chrome_row = l3
        .processes
        .iter()
        .find(|r| r.process_name == "chrome.exe")
        .unwrap();
    let code_row = l3
        .processes
        .iter()
        .find(|r| r.process_name == "Code.exe")
        .unwrap();
    assert!(!chrome_row.is_foreground);
    assert_eq!(chrome_row.today_duration_s, 3);
    assert!(code_row.is_foreground);
    assert_eq!(code_row.today_duration_s, 3);
    assert_eq!(l3.last_switch_wall_ms, T0_WALL_MS + 3000);
    assert!(
        daily_map(t.store(), &day).is_empty(),
        "未 flush 前库里还没有日汇总"
    );

    // 暂停：t=4000 关闭两个进程片段（各 4s），立即 flush 落库
    t.pause(MonoTime(4000)).unwrap();
    let l4 = t.publish_live(MonoTime(4000), T0_WALL_MS + 4000);
    assert_eq!(l4.state, SessionState::Paused);
    let cur4 = l4
        .current
        .as_ref()
        .expect("暂停期间保留当前前台应用展示且今日累计冻结");
    assert_eq!(cur4.name, "Code.exe");
    assert_eq!(cur4.today_duration_s, 4);
    assert_eq!(cur4.today_first_used_utc_ms, T0_WALL_MS);
    assert_eq!(l4.today_total_s, 8);
    for name in ["chrome.exe", "Code.exe"] {
        let r = l4
            .processes
            .iter()
            .find(|r| r.process_name == name)
            .unwrap();
        assert_eq!(r.today_duration_s, 4);
    }
    assert_eq!(t.pending_segments(), 0);
    let m = daily_map(t.store(), &day);
    assert_eq!(m.get("chrome.exe"), Some(&4));
    assert_eq!(m.get("code.exe"), Some(&4));
    assert!(!m.contains_key("svchost.exe"));

    // 恢复后 5000→8000 退出：两个进程各新增 3s
    t.resume();
    t.observe(&sample(5000, fg_proc(100, "chrome.exe"), &running))
        .unwrap();
    t.observe(&sample(7000, fg_proc(100, "chrome.exe"), &running))
        .unwrap();
    let l7 = t.publish_live(MonoTime(8000), T0_WALL_MS + 8000);
    assert_eq!(l7.today_total_s, 14);
    let cur7 = l7.current.as_ref().unwrap();
    assert_eq!(cur7.name, "chrome.exe");
    assert_eq!(cur7.today_duration_s, 7);
    assert_eq!(cur7.today_first_used_utc_ms, T0_WALL_MS);
    t.shutdown(MonoTime(8000)).unwrap();
    assert_eq!(t.pending_segments(), 0);
    let m = daily_map(t.store(), &day);
    assert_eq!(m.get("chrome.exe"), Some(&7));
    assert_eq!(m.get("code.exe"), Some(&7));
    assert!(t.store().meta_get(META_RUN_MARKER).unwrap().is_none());
    assert_eq!(t.today_day(), day);
    let p = t.store().get_process_by_name("Code.exe").unwrap().unwrap();
    assert_eq!(p.group_kind, "app");
    assert_eq!(p.display_name.as_deref(), Some("Visual Studio Code"));
}

#[test]
fn background_qqmusic_accumulates_while_foreground_code_and_idle() {
    let dir = tempfile::tempdir().unwrap();
    let live = LiveHandle::new();
    let mut t = new_tracker(dir.path(), live, T0_WALL_MS / 1000);
    let day = local_day_string(T0_WALL_MS / 1000, OFFSET);
    let running = [
        "Code.exe",
        "QQMusic.exe",
        "svchost.exe",
        "csrss.exe",
        "dwm.exe",
        "System",
        "System Idle Process",
        "Registry",
        "Memory Compression",
    ];
    let metrics: Vec<ProcessMetricInput> = vec![
        metric(200, "Code.exe"),
        metric(400, "QQMusic.exe"),
        metric(100, "svchost.exe"),
        metric(101, "csrss.exe"),
        metric(102, "dwm.exe"),
        metric(4, "System"),
        metric(0, "System Idle Process"),
        metric(103, "Registry"),
        metric(104, "Memory Compression"),
    ];
    // 合并列表：仅用户应用 Code/QQMusic，系统进程全部不出现
    let rows = t.merge_rows(&metrics, &HashSet::new(), Some(200), Some("Code.exe"));
    let names: Vec<&str> = rows.iter().map(|r| r.process_name.as_str()).collect();
    assert_eq!(names, vec!["Code.exe", "QQMusic.exe"]);
    t.set_metrics_rows(rows, 1.0, metrics.len(), T0_WALL_MS);

    // QQMusic 始终在后台播放，前台是 Code.exe；用户空闲（idle 120s）仍照常计时
    t.observe(&sample_full(
        0,
        T0_WALL_MS,
        fg_proc(200, "Code.exe"),
        &running,
        0,
        false,
        false,
    ))
    .unwrap();
    t.observe(&sample_full(
        5000,
        T0_WALL_MS + 5000,
        fg_proc(200, "Code.exe"),
        &running,
        120_000,
        false,
        false,
    ))
    .unwrap();
    let l = t.publish_live(MonoTime(5000), T0_WALL_MS + 5000);
    assert_eq!(l.state, SessionState::Idle);
    let cur = l.current.as_ref().unwrap();
    assert_eq!(cur.name, "Code.exe");
    assert_eq!(cur.today_duration_s, 5);
    assert_eq!(cur.today_first_used_utc_ms, T0_WALL_MS);
    let qq = l
        .processes
        .iter()
        .find(|r| r.process_name == "QQMusic.exe")
        .expect("QQMusic 行");
    assert_eq!(qq.display_name, "QQ音乐");
    assert!(!qq.is_foreground);
    assert_eq!(qq.today_duration_s, 5);
    let code = l
        .processes
        .iter()
        .find(|r| r.process_name == "Code.exe")
        .unwrap();
    assert_eq!(code.today_duration_s, 5);
    assert_eq!(l.today_total_s, 10, "两个进程各 5s 重叠累计");
    for sys_name in [
        "svchost.exe",
        "csrss.exe",
        "dwm.exe",
        "System",
        "System Idle Process",
        "Registry",
        "Memory Compression",
    ] {
        assert!(
            !l.processes.iter().any(|r| r.process_name == sys_name),
            "系统进程 {sys_name} 不应出现在列表"
        );
    }

    // 再运行 3s 后退出：QQMusic 与 Code 各 8s；DB 中不含任何系统进程
    t.observe(&sample_full(
        8000,
        T0_WALL_MS + 8000,
        fg_proc(200, "Code.exe"),
        &running,
        120_000,
        false,
        false,
    ))
    .unwrap();
    t.shutdown(MonoTime(8000)).unwrap();
    let m = daily_map(t.store(), &day);
    assert_eq!(m.get("qqmusic.exe"), Some(&8));
    assert_eq!(m.get("code.exe"), Some(&8));
    for sys_key in [
        "svchost.exe",
        "csrss.exe",
        "dwm.exe",
        "system",
        "system idle process",
        "registry",
        "memory compression",
    ] {
        assert!(!m.contains_key(sys_key), "系统进程 {sys_key} 不应计费");
    }
}

#[test]
fn startup_loads_today_baseline_from_store() {
    let dir = tempfile::tempdir().unwrap();
    let day = local_day_string(T0_WALL_MS / 1000, OFFSET);
    // 预置今日已落库数据 10s
    {
        let store = Store::open(dir.path().join("data.db"), &StorageConfig::default()).unwrap();
        let seg = apptime::domain::model::UsageSegment {
            process_name: "chrome.exe".into(),
            started_at: T0_WALL_MS / 1000 - 20,
            ended_at: T0_WALL_MS / 1000 - 10,
            duration_s: 10,
            day: day.clone(),
            end_reason: apptime::domain::model::EndReason::Switch,
        };
        let stats: AppendStats = store.append_segments(&[seg]).unwrap();
        assert_eq!(stats.sessions_inserted, 1);
        store.end_run().unwrap();
    }
    let live = LiveHandle::new();
    let mut t = new_tracker(dir.path(), live, T0_WALL_MS / 1000);
    let l = t.publish_live(MonoTime(0), T0_WALL_MS);
    assert_eq!(l.today_day, day);
    assert_eq!(l.today_total_s, 10);
    assert!(l.current.is_none());
    assert_eq!(t.today_duration_for("chrome.exe"), 10);

    // 再叠加新片段：chrome 基线 10s + 实时 2s，Code 实时 2s
    let metrics = vec![metric(100, "chrome.exe"), metric(200, "Code.exe")];
    let rows = t.merge_rows(&metrics, &HashSet::new(), Some(200), Some("Code.exe"));
    t.set_metrics_rows(rows, 1.0, 2, T0_WALL_MS);
    t.observe(&sample(
        0,
        fg_proc(100, "Code.exe"),
        &["chrome.exe", "Code.exe"],
    ))
    .unwrap();
    t.observe(&sample(
        2000,
        fg_proc(100, "Code.exe"),
        &["chrome.exe", "Code.exe"],
    ))
    .unwrap();
    let l2 = t.publish_live(MonoTime(2000), T0_WALL_MS + 2000);
    assert_eq!(l2.today_total_s, 14);
    let cur2 = l2.current.as_ref().unwrap();
    assert_eq!(cur2.name, "Code.exe");
    assert_eq!(cur2.today_duration_s, 2);
    assert_eq!(cur2.today_first_used_utc_ms, T0_WALL_MS);
    let chrome = l2
        .processes
        .iter()
        .find(|r| r.process_name == "chrome.exe")
        .unwrap();
    assert_eq!(chrome.today_duration_s, 12);
    t.shutdown(MonoTime(2000)).unwrap();
    let m = daily_map(t.store(), &day);
    assert_eq!(m.get("chrome.exe"), Some(&12));
    assert_eq!(m.get("code.exe"), Some(&2));
}

#[test]
fn current_app_switches_use_today_totals_and_first_used_from_store() {
    // 预置今日 chrome 基线 10s（首次开始于 T0 前 20s），验证：
    // 1) 切换前台只切换显示对象，今日累计不重置、后台继续增长；
    // 2) 今日首次开始使用时刻取当天最早片段（来自库内基线），不因切走/切回而改变；
    // 3) 面板实时今日累计与落库后的今日累计一致。
    let dir = tempfile::tempdir().unwrap();
    let day = local_day_string(T0_WALL_MS / 1000, OFFSET);
    let baseline_start = T0_WALL_MS / 1000 - 20;
    {
        let store = Store::open(dir.path().join("data.db"), &StorageConfig::default()).unwrap();
        let seg = apptime::domain::model::UsageSegment {
            process_name: "chrome.exe".into(),
            started_at: baseline_start,
            ended_at: baseline_start + 10,
            duration_s: 10,
            day: day.clone(),
            end_reason: apptime::domain::model::EndReason::Switch,
        };
        store.append_segments(&[seg]).unwrap();
        store.end_run().unwrap();
    }
    let live = LiveHandle::new();
    let mut t = new_tracker(dir.path(), live, T0_WALL_MS / 1000);
    let running = ["chrome.exe", "Code.exe"];
    let metrics = vec![metric(100, "chrome.exe"), metric(200, "Code.exe")];
    let rows = t.merge_rows(&metrics, &HashSet::new(), None, None);
    t.set_metrics_rows(rows, 1.0, 2, T0_WALL_MS);

    // t=0：chrome 前台；t=2000：切到 Code；3000 发布
    t.observe(&sample(0, fg_proc(100, "chrome.exe"), &running))
        .unwrap();
    t.observe(&sample(2000, fg_proc(200, "Code.exe"), &running))
        .unwrap();
    let l3 = t.publish_live(MonoTime(3000), T0_WALL_MS + 3000);
    let code3 = l3.current.as_ref().unwrap();
    assert_eq!(code3.name, "Code.exe");
    assert_eq!(code3.today_duration_s, 3);
    assert_eq!(code3.today_first_used_utc_ms, T0_WALL_MS);
    let chrome_row = l3
        .processes
        .iter()
        .find(|r| r.process_name == "chrome.exe")
        .unwrap();
    assert_eq!(chrome_row.today_duration_s, 13, "基线 10s + 实时 3s");

    // t=4000 切回 chrome；5000 发布：今日累计 10+5=15s，首次开始时刻取库内基线
    t.observe(&sample(4000, fg_proc(100, "chrome.exe"), &running))
        .unwrap();
    let l5 = t.publish_live(MonoTime(5000), T0_WALL_MS + 5000);
    let chrome5 = l5.current.as_ref().unwrap();
    assert_eq!(chrome5.name, "chrome.exe");
    assert_eq!(chrome5.today_duration_s, 15);
    assert_eq!(chrome5.today_first_used_utc_ms, baseline_start * 1000);

    // t=6000 再切到 Code；8000 发布：Code 不因 4~6s 不在前台而停止，累计到 8s
    t.observe(&sample(6000, fg_proc(200, "Code.exe"), &running))
        .unwrap();
    let l8 = t.publish_live(MonoTime(8000), T0_WALL_MS + 8000);
    let code8 = l8.current.as_ref().unwrap();
    assert_eq!(code8.name, "Code.exe");
    assert_eq!(
        code8.today_duration_s, 8,
        "切走期间后台继续增长，切回不归零"
    );

    // t=9000 切回 chrome；10000 发布：今日累计 10+10=20s（大于 15s，未归零），开始时刻不变
    t.observe(&sample(9000, fg_proc(100, "chrome.exe"), &running))
        .unwrap();
    let l10 = t.publish_live(MonoTime(10000), T0_WALL_MS + 10000);
    let chrome10 = l10.current.as_ref().unwrap();
    assert_eq!(chrome10.name, "chrome.exe");
    assert_eq!(chrome10.today_duration_s, 20);
    assert_eq!(chrome10.today_first_used_utc_ms, baseline_start * 1000);

    // 退出落库后核对：面板最后一次显示的 chrome 今日累计 20s 与库内一致
    t.shutdown(MonoTime(10000)).unwrap();
    let m = daily_map(t.store(), &day);
    assert_eq!(m.get("chrome.exe"), Some(&20));
    assert_eq!(m.get("code.exe"), Some(&10));
}

#[test]
fn unknown_foreground_keeps_current_while_excluded_clears() {
    let dir = tempfile::tempdir().unwrap();
    let live = LiveHandle::new();
    let mut t = new_tracker(dir.path(), live, T0_WALL_MS / 1000);
    let running = ["chrome.exe", "Code.exe"];
    t.observe(&sample(0, fg_proc(100, "chrome.exe"), &running))
        .unwrap();
    // Unknown（如本工具自身面板成为前台时采集器映射的结果）：保持当前应用与原累计
    t.observe(&sample(1000, Foreground::Unknown, &running))
        .unwrap();
    let l1 = t.publish_live(MonoTime(1000), T0_WALL_MS + 1000);
    let cur1 = l1.current.as_ref().expect("Unknown 不清空当前应用");
    assert_eq!(cur1.name, "chrome.exe");
    assert_eq!(cur1.today_duration_s, 1);
    // 显式 Excluded（如用户排除的进程/系统外壳成为前台）：清除当前应用
    t.observe(&sample(
        2000,
        Foreground::Excluded {
            pid: 999,
            name: "LockApp.exe".into(),
        },
        &running,
    ))
    .unwrap();
    let l2 = t.publish_live(MonoTime(2000), T0_WALL_MS + 2000);
    assert!(l2.current.is_none());
    // 切回 chrome：今日累计继续增长（不因离开而停止），首次开始时刻仍为首次运行时刻
    t.observe(&sample(3000, fg_proc(100, "chrome.exe"), &running))
        .unwrap();
    let l3 = t.publish_live(MonoTime(3000), T0_WALL_MS + 3000);
    let cur3 = l3.current.as_ref().unwrap();
    assert_eq!(cur3.name, "chrome.exe");
    assert_eq!(cur3.today_duration_s, 3);
    assert_eq!(cur3.today_first_used_utc_ms, T0_WALL_MS);
    t.shutdown(MonoTime(3000)).unwrap();
}

#[test]
fn day_rollover_splits_at_midnight_and_switches_ledger() {
    // 2026-12-31 23:59:58 +08:00（UTC 15:59:58）
    let t0_wall = T0_WALL_MS + (13 * 3600 + 59 * 60 + 58) * 1000;
    assert_eq!(local_day_string(t0_wall / 1000, OFFSET), "2026-12-31");
    let dir = tempfile::tempdir().unwrap();
    let live = LiveHandle::new();
    let mut t = TrackerCore::new(
        open_writer(dir.path()),
        resolver(),
        TimingConfig::default(),
        OFFSET,
        t0_wall / 1000 - 10,
        live,
        None,
    )
    .unwrap();
    assert_eq!(t.today_day(), "2026-12-31");
    let running = ["chrome.exe", "QQMusic.exe"];
    let metrics = vec![metric(100, "chrome.exe"), metric(400, "QQMusic.exe")];
    let rows = t.merge_rows(&metrics, &HashSet::new(), None, None);
    t.set_metrics_rows(rows, 1.0, 2, t0_wall);

    t.observe(&sample_full(
        0,
        t0_wall,
        fg_proc(100, "chrome.exe"),
        &running,
        0,
        false,
        false,
    ))
    .unwrap();
    t.observe(&sample_full(
        1000,
        t0_wall + 1000,
        fg_proc(100, "chrome.exe"),
        &running,
        0,
        false,
        false,
    ))
    .unwrap();
    // 跨过午夜：t=2000 对应当地 2027-01-01 00:00:00
    t.observe(&sample_full(
        2000,
        t0_wall + 2000,
        fg_proc(100, "chrome.exe"),
        &running,
        0,
        false,
        false,
    ))
    .unwrap();
    let l = t.publish_live(MonoTime(3000), t0_wall + 3000);
    assert_eq!(t.today_day(), "2027-01-01");
    assert_eq!(l.today_day, "2027-01-01");
    // 旧日两个进程各 2s；新的一天从 00:00:00 重新打开，两个进程各 1s
    assert_eq!(l.today_total_s, 2);
    assert_eq!(t.today_duration_for("chrome.exe"), 0);
    let cur = l.current.as_ref().unwrap();
    assert_eq!(cur.today_duration_s, 1);
    assert_eq!(
        cur.today_first_used_utc_ms,
        t0_wall + 2000,
        "跨日后显示当天首次使用时刻（00:00）"
    );
    let qq = l
        .processes
        .iter()
        .find(|r| r.process_name == "QQMusic.exe")
        .unwrap();
    assert_eq!(qq.today_duration_s, 1);

    t.shutdown(MonoTime(4000)).unwrap();
    let old_day = daily_map(t.store(), "2026-12-31");
    let new_day = daily_map(t.store(), "2027-01-01");
    assert_eq!(old_day.get("chrome.exe"), Some(&2));
    assert_eq!(old_day.get("qqmusic.exe"), Some(&2));
    assert_eq!(new_day.get("chrome.exe"), Some(&2));
    assert_eq!(new_day.get("qqmusic.exe"), Some(&2));
}

#[test]
fn day_rollover_carries_post_midnight_part_into_new_ledger() {
    // 2026-12-31 23:59:58 +08:00，下一帧在 00:00:01 才到（采样跨过午夜 1s，无异常间隔）
    let t0_wall = T0_WALL_MS + (13 * 3600 + 59 * 60 + 58) * 1000;
    let dir = tempfile::tempdir().unwrap();
    let live = LiveHandle::new();
    let mut t = TrackerCore::new(
        open_writer(dir.path()),
        resolver(),
        TimingConfig::default(),
        OFFSET,
        t0_wall / 1000 - 10,
        live,
        None,
    )
    .unwrap();
    t.observe(&sample_full(
        0,
        t0_wall,
        fg_proc(100, "chrome.exe"),
        &["chrome.exe"],
        0,
        false,
        false,
    ))
    .unwrap();
    t.observe(&sample_full(
        1000,
        t0_wall + 1000,
        fg_proc(100, "chrome.exe"),
        &["chrome.exe"],
        0,
        false,
        false,
    ))
    .unwrap();
    // 本地 00:00:01：旧片段拆成旧日 2s + 新日 1s，新日 1s 需立即进入新账本
    t.observe(&sample_full(
        3000,
        t0_wall + 3000,
        fg_proc(100, "chrome.exe"),
        &["chrome.exe"],
        0,
        false,
        false,
    ))
    .unwrap();
    let l = t.publish_live(MonoTime(4000), t0_wall + 4000);
    assert_eq!(t.today_day(), "2027-01-01");
    assert_eq!(l.today_total_s, 2, "新日已落账 1s + 当前打开片段 1s = 2s");
    let cur = l.current.as_ref().unwrap();
    assert_eq!(cur.today_duration_s, 2);
    assert_eq!(
        cur.today_first_used_utc_ms,
        t0_wall + 2000,
        "今日首次开始使用时刻取跨日切片的 00:00:00 起点"
    );

    t.shutdown(MonoTime(4000)).unwrap();
    let old_day = daily_map(t.store(), "2026-12-31");
    let new_day = daily_map(t.store(), "2027-01-01");
    assert_eq!(old_day.get("chrome.exe"), Some(&2));
    assert_eq!(new_day.get("chrome.exe"), Some(&2));
}

#[test]
fn idle_continues_and_lock_stops_growth() {
    let dir = tempfile::tempdir().unwrap();
    let live = LiveHandle::new();
    let mut t = new_tracker(dir.path(), live, T0_WALL_MS / 1000);
    let running = ["chrome.exe", "QQMusic.exe"];
    t.observe(&sample(0, fg_proc(100, "chrome.exe"), &running))
        .unwrap();
    t.observe(&sample(1000, fg_proc(100, "chrome.exe"), &running))
        .unwrap();
    // 2s 进入空闲：仍计入
    t.observe(&sample_full(
        2000,
        T0_WALL_MS + 2000,
        fg_proc(100, "chrome.exe"),
        &running,
        61_000,
        false,
        false,
    ))
    .unwrap();
    let l_idle = t.publish_live(MonoTime(3000), T0_WALL_MS + 3000);
    assert_eq!(l_idle.state, SessionState::Idle);
    assert_eq!(l_idle.today_total_s, 6, "空闲期间两个进程各 3s 持续增长");
    let cur_idle = l_idle.current.as_ref().expect("空闲仍显示当前应用");
    assert_eq!(cur_idle.name, "chrome.exe");
    assert_eq!(cur_idle.today_duration_s, 3);
    assert_eq!(cur_idle.today_first_used_utc_ms, T0_WALL_MS);

    // 4s 锁屏：关闭两个片段（各 4s），之后不再增长；当前应用展示冻结为已累计值
    t.observe(&sample_full(
        4000,
        T0_WALL_MS + 4000,
        fg_proc(100, "chrome.exe"),
        &running,
        61_000,
        true,
        false,
    ))
    .unwrap();
    let l_locked = t.publish_live(MonoTime(5000), T0_WALL_MS + 5000);
    assert_eq!(l_locked.state, SessionState::Locked);
    let cur_locked = l_locked
        .current
        .as_ref()
        .expect("锁屏期间保留当前应用展示且今日累计冻结");
    assert_eq!(cur_locked.name, "chrome.exe");
    assert_eq!(cur_locked.today_duration_s, 4);
    assert_eq!(cur_locked.today_first_used_utc_ms, T0_WALL_MS);
    assert_eq!(l_locked.today_total_s, 8);
    // 7s 仍锁屏：总时长与当前应用今日累计都保持 4s 不增长
    t.observe(&sample_full(
        7000,
        T0_WALL_MS + 7000,
        fg_proc(100, "chrome.exe"),
        &running,
        61_000,
        true,
        false,
    ))
    .unwrap();
    let l_locked2 = t.publish_live(MonoTime(8000), T0_WALL_MS + 8000);
    assert_eq!(l_locked2.state, SessionState::Locked);
    assert_eq!(l_locked2.today_total_s, 8, "锁屏期间不增长");
    assert_eq!(
        l_locked2.current.as_ref().unwrap().today_duration_s,
        4,
        "锁屏期间当前应用今日累计冻结"
    );

    // 解锁后继续累计：8s 解锁，9s 发布时 chrome 今日累计 4+1=5s，与解锁后打开的片段一致
    t.observe(&sample(9000, fg_proc(100, "chrome.exe"), &running))
        .unwrap();
    let l_unlocked = t.publish_live(MonoTime(10000), T0_WALL_MS + 10000);
    assert_eq!(l_unlocked.state, SessionState::Active);
    let cur_unlocked = l_unlocked.current.as_ref().unwrap();
    assert_eq!(cur_unlocked.today_duration_s, 5);
    assert_eq!(cur_unlocked.today_first_used_utc_ms, T0_WALL_MS);
    assert_eq!(l_unlocked.today_total_s, 10);

    t.shutdown(MonoTime(10000)).unwrap();
    let day = local_day_string(T0_WALL_MS / 1000, OFFSET);
    let m = daily_map(t.store(), &day);
    assert_eq!(m.get("chrome.exe"), Some(&5));
    assert_eq!(m.get("qqmusic.exe"), Some(&5));
}

#[test]
fn clear_all_resets_ledger_rows_and_database() {
    let dir = tempfile::tempdir().unwrap();
    let live = LiveHandle::new();
    let mut t = new_tracker(dir.path(), live, T0_WALL_MS / 1000);
    let running = ["chrome.exe", "QQMusic.exe"];
    t.observe(&sample(0, fg_proc(100, "chrome.exe"), &running))
        .unwrap();
    t.observe(&sample(2000, fg_proc(100, "chrome.exe"), &running))
        .unwrap();
    t.pause(MonoTime(2000)).unwrap();
    let day = local_day_string(T0_WALL_MS / 1000, OFFSET);
    assert!(!daily_map(t.store(), &day).is_empty());

    t.clear_all(MonoTime(3000), now_unix_sec()).unwrap();
    assert!(daily_map(t.store(), &day).is_empty());
    assert_eq!(t.today_total_s(), 0);
    assert_eq!(t.pending_segments(), 0);
    let l = t.publish_live(MonoTime(3000), T0_WALL_MS + 3000);
    assert_eq!(l.today_total_s, 0);
    assert!(l.processes.iter().all(|r| r.today_duration_s == 0));

    // 清空后恢复记录正常工作
    t.resume();
    t.observe(&sample(4000, fg_proc(200, "Code.exe"), &["Code.exe"]))
        .unwrap();
    t.observe(&sample(6000, fg_proc(200, "Code.exe"), &["Code.exe"]))
        .unwrap();
    t.shutdown(MonoTime(6000)).unwrap();
    assert_eq!(daily_map(t.store(), &day).get("code.exe"), Some(&2));
}

#[test]
fn export_csv_after_flush_contains_segments() {
    let dir = tempfile::tempdir().unwrap();
    let live = LiveHandle::new();
    let mut t = new_tracker(dir.path(), live, T0_WALL_MS / 1000);
    t.observe(&sample(
        0,
        fg_proc(100, "chrome.exe"),
        &["chrome.exe", "QQMusic.exe"],
    ))
    .unwrap();
    // 3000 时 QQMusic 退出，chrome 继续
    t.observe(&sample(3000, fg_proc(100, "chrome.exe"), &["chrome.exe"]))
        .unwrap();
    let out = dir.path().join("exports");
    let res = t.export_csv(&out).unwrap();
    assert!(res.summary_rows >= 1);
    assert!(res.detail_rows >= 1);
    assert!(out.join("summary.csv").exists());
    assert!(out.join("sessions.csv").exists());
    let content = std::fs::read_to_string(out.join("sessions.csv")).unwrap();
    // 导出时 QQMusic 已退出（片段已关闭并随 flush 落库）；chrome 仍在运行，片段尚未关闭
    assert!(content.contains("QQMusic.exe"));
    assert!(!content.contains("chrome.exe"));
    // 导出 flush 后数据已落库（QQMusic 3s 已关闭，chrome 仍打开）
    let day = local_day_string(T0_WALL_MS / 1000, OFFSET);
    assert_eq!(daily_map(t.store(), &day).get("qqmusic.exe"), Some(&3));
    t.shutdown(MonoTime(3000)).unwrap();
    assert_eq!(daily_map(t.store(), &day).get("chrome.exe"), Some(&3));
}
