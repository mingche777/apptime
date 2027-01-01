//! M3 运行时核心测试：`TrackerCore` 把采样状态机、今日累计、写缓冲、实时状态与存储接线。
//! 覆盖：实时时长逐秒增长、切换/暂停/恢复/退出落库、启动基线恢复、跨日切分、空闲截断。

use std::collections::HashSet;

use apptime::config::Config;
use apptime::domain::model::{Foreground, MonoTime, ProcessMetricInput, Sample, SessionState};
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

fn sample(
    at_ms: i64,
    wall_ms: i64,
    offset_sec: i32,
    fg: Foreground,
    idle_ms: u32,
    locked: bool,
    suspended: bool,
) -> Sample {
    Sample {
        at: MonoTime(at_ms),
        wall_utc_ms: wall_ms,
        local_offset_sec: offset_sec,
        foreground: fg,
        idle_ms,
        locked,
        suspended,
        media_playing_raw: false,
    }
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

fn daily_map(store: &Store, day: &str) -> std::collections::BTreeMap<String, i64> {
    store
        .daily_stats(day)
        .unwrap()
        .into_iter()
        .map(|r| (r.process_name.to_lowercase(), r.duration_s))
        .collect()
}

#[test]
fn hot_config_updates_idle_threshold_and_exclusions() {
    let dir = tempfile::tempdir().unwrap();
    let live = LiveHandle::new();
    let mut t = new_tracker(dir.path(), live, T0_WALL_MS / 1000);

    // t=0 正常前台
    t.observe(&sample(
        0,
        T0_WALL_MS,
        OFFSET,
        fg_proc(100, "chrome.exe"),
        0,
        false,
        false,
    ))
    .unwrap();

    // 热更新：空闲阈值 60s → 2s；t=2000 时 idle=2500ms 应立即进入空闲（旧阈值下仍 Active）
    let mut cfg = Config::default();
    cfg.general.idle_threshold_s = 2;
    t.apply_config(&cfg).unwrap();
    t.observe(&sample(
        2000,
        T0_WALL_MS + 2000,
        OFFSET,
        fg_proc(100, "chrome.exe"),
        2500,
        false,
        false,
    ))
    .unwrap();
    assert_eq!(t.state(), SessionState::Idle);

    // 热更新排除进程：chrome.exe 不出现在合并后的实时列表中
    cfg.general.idle_threshold_s = 60;
    cfg.privacy.exclude_processes = vec!["chrome.exe".into()];
    t.apply_config(&cfg).unwrap();
    let metrics = vec![
        ProcessMetricInput {
            pid: 100,
            name: "chrome.exe".into(),
            cpu_pct: 0.0,
            mem_bytes: 1024,
        },
        ProcessMetricInput {
            pid: 200,
            name: "Code.exe".into(),
            cpu_pct: 0.0,
            mem_bytes: 2048,
        },
    ];
    let rows = t.merge_rows(&metrics, &HashSet::new(), None, None);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].process_name, "Code.exe");

    // 取消排除后恢复
    cfg.privacy.exclude_processes.clear();
    t.apply_config(&cfg).unwrap();
    let rows = t.merge_rows(&metrics, &HashSet::new(), None, None);
    assert_eq!(rows.len(), 2);
}

#[test]
fn live_durations_switch_pause_resume_shutdown_persist() {
    let dir = tempfile::tempdir().unwrap();
    let live = LiveHandle::new();
    let mut t = new_tracker(dir.path(), live.clone(), T0_WALL_MS / 1000);
    let day = local_day_string(T0_WALL_MS / 1000, OFFSET);
    assert_eq!(day, "2026-12-31");

    // t=0：chrome 开始前台；此时活动片段刚开始，实时时长 0
    let s0 = sample(
        0,
        T0_WALL_MS,
        OFFSET,
        fg_proc(100, "chrome.exe"),
        0,
        false,
        false,
    );
    t.observe(&s0).unwrap();
    let l0 = t.publish_live(MonoTime(0), T0_WALL_MS);
    assert_eq!(l0.state, SessionState::Active);
    let cur = l0.current.as_ref().expect("current process");
    assert_eq!(cur.name, "chrome.exe");
    assert_eq!(cur.pid, 100);
    assert_eq!(cur.elapsed_s, 0);
    assert_eq!(l0.today_total_s, 0);
    // 指标尚未刷新时补一条合成行，主列表立刻可见
    let row = l0
        .processes
        .iter()
        .find(|r| r.process_name == "chrome.exe")
        .expect("synthetic row");
    assert!(row.is_foreground);
    assert_eq!(row.today_duration_s, 0);

    // t=1000 / t=3000：同一进程，实时时长逐秒增长（不落库）
    let s1 = sample(
        1000,
        T0_WALL_MS + 1000,
        OFFSET,
        fg_proc(100, "chrome.exe"),
        0,
        false,
        false,
    );
    t.observe(&s1).unwrap();
    let l1 = t.publish_live(MonoTime(1000), T0_WALL_MS + 1000);
    assert_eq!(l1.current.as_ref().unwrap().elapsed_s, 1);
    assert_eq!(l1.today_total_s, 1);
    let s3 = sample(
        3000,
        T0_WALL_MS + 3000,
        OFFSET,
        fg_proc(100, "chrome.exe"),
        0,
        false,
        false,
    );
    t.observe(&s3).unwrap();
    let l3 = t.publish_live(MonoTime(3500), T0_WALL_MS + 3500);
    // 3.5s → 向下取整 3s
    assert_eq!(l3.current.as_ref().unwrap().elapsed_s, 3);
    assert_eq!(l3.today_total_s, 3);
    assert_eq!(l3.current.as_ref().unwrap().started_wall_utc_ms, T0_WALL_MS);

    // t=4000 切到 Code.exe：chrome 片段 [0,4000) 关闭并计入今日账本（未 flush 也可实时显示）
    let s4 = sample(
        4000,
        T0_WALL_MS + 4000,
        OFFSET,
        fg_proc(200, "Code.exe"),
        0,
        false,
        false,
    );
    t.observe(&s4).unwrap();
    // 注入一行全量指标，验证同名 PID 归并 + 当前前台高亮 + 实时叠加
    let metrics = vec![
        ProcessMetricInput {
            pid: 100,
            name: "chrome.exe".into(),
            cpu_pct: 5.0,
            mem_bytes: 300 * 1024 * 1024,
        },
        ProcessMetricInput {
            pid: 101,
            name: "chrome.exe".into(),
            cpu_pct: 1.0,
            mem_bytes: 100 * 1024 * 1024,
        },
        ProcessMetricInput {
            pid: 200,
            name: "Code.exe".into(),
            cpu_pct: 2.0,
            mem_bytes: 200 * 1024 * 1024,
        },
        ProcessMetricInput {
            pid: 300,
            name: "svchost.exe".into(),
            cpu_pct: 0.1,
            mem_bytes: 10 * 1024 * 1024,
        },
    ];
    let mut visible = HashSet::new();
    visible.insert(200u32);
    let rows = resolver().merge_rows(&metrics, &visible, Some(200), Some("Code.exe"));
    t.set_metrics_rows(rows, 1.5, 4, T0_WALL_MS + 4000);
    let l4 = t.publish_live(MonoTime(5000), T0_WALL_MS + 5000);
    assert_eq!(l4.state, SessionState::Active);
    let cur4 = l4.current.as_ref().unwrap();
    assert_eq!(cur4.name, "Code.exe");
    assert_eq!(cur4.elapsed_s, 1); // 4000→5000
                                   // 今日总时长 = 已关闭 chrome 4s + 当前 Code 1s
    assert_eq!(l4.today_total_s, 5);
    let chrome_row = l4
        .processes
        .iter()
        .find(|r| r.process_name == "chrome.exe")
        .unwrap();
    assert!(!chrome_row.is_foreground);
    assert_eq!(chrome_row.today_duration_s, 4);
    assert_eq!(chrome_row.pids.len(), 2);
    assert_eq!(chrome_row.cpu_pct, 6.0);
    assert_eq!(chrome_row.mem_bytes, 400 * 1024 * 1024);
    let code_row = l4
        .processes
        .iter()
        .find(|r| r.process_name == "Code.exe")
        .unwrap();
    assert!(code_row.is_foreground);
    assert_eq!(code_row.today_duration_s, 1);
    assert!(code_row.pids[0].is_foreground);
    assert_eq!(l4.metrics_updated_wall_ms, T0_WALL_MS + 4000);
    assert_eq!(l4.process_snapshot_ms, 1.5);
    assert_eq!(l4.process_count, 4);
    assert_eq!(l4.last_switch_wall_ms, T0_WALL_MS + 4000);
    // 未 flush 前库里还没有日汇总
    assert!(daily_map(t.store(), &day).is_empty());

    // 暂停：t=6000 关闭 Code 片段（4000→6000 = 2s），关键事件立即 flush
    t.pause(MonoTime(6000)).unwrap();
    let l5 = t.publish_live(MonoTime(6000), T0_WALL_MS + 6000);
    assert_eq!(l5.state, SessionState::Paused);
    assert!(l5.current.is_none());
    assert_eq!(l5.today_total_s, 6);
    assert_eq!(
        l5.processes
            .iter()
            .find(|r| r.process_name == "Code.exe")
            .unwrap()
            .today_duration_s,
        2
    );
    assert_eq!(t.pending_segments(), 0);
    let m = daily_map(t.store(), &day);
    assert_eq!(m.get("chrome.exe"), Some(&4));
    assert_eq!(m.get("code.exe"), Some(&2));

    // 恢复后 t=7000 重新开始 chrome，t=9000 退出：新片段 2s 落库
    t.resume();
    let s7 = sample(
        7000,
        T0_WALL_MS + 7000,
        OFFSET,
        fg_proc(100, "chrome.exe"),
        0,
        false,
        false,
    );
    t.observe(&s7).unwrap();
    let l6 = t.publish_live(MonoTime(8000), T0_WALL_MS + 8000);
    assert_eq!(l6.state, SessionState::Active);
    assert_eq!(l6.current.as_ref().unwrap().name, "chrome.exe");
    assert_eq!(l6.today_total_s, 7); // 6 + 1
    t.shutdown(MonoTime(9000)).unwrap();
    assert_eq!(t.pending_segments(), 0);
    let m = daily_map(t.store(), &day);
    assert_eq!(m.get("chrome.exe"), Some(&6)); // 4 + 2
    assert_eq!(m.get("code.exe"), Some(&2));
    // 正常退出清除了 run_marker
    assert!(t.store().meta_get(META_RUN_MARKER).unwrap().is_none());
    assert_eq!(t.today_day(), day);
    // 进程元数据：首次成为前台时写入了 process 表
    let p = t.store().get_process_by_name("Code.exe").unwrap().unwrap();
    assert_eq!(p.group_kind, "app");
    assert_eq!(p.display_name.as_deref(), Some("Visual Studio Code"));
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
    // 发布日期内无当前进程时，今日总时长来自启动基线
    let l = t.publish_live(MonoTime(0), T0_WALL_MS);
    assert_eq!(l.today_day, day);
    assert_eq!(l.today_total_s, 10);
    assert!(l.current.is_none());
    // 查询账本
    assert_eq!(t.today_duration_for("chrome.exe"), 10);
    assert_eq!(t.today_total_s(), 10);

    // 再叠加新片段：基线与新片段累加
    let s0 = sample(
        0,
        T0_WALL_MS,
        OFFSET,
        fg_proc(100, "Code.exe"),
        0,
        false,
        false,
    );
    t.observe(&s0).unwrap();
    let s1 = sample(
        2000,
        T0_WALL_MS + 2000,
        OFFSET,
        fg_proc(100, "Code.exe"),
        0,
        false,
        false,
    );
    t.observe(&s1).unwrap();
    let l2 = t.publish_live(MonoTime(2000), T0_WALL_MS + 2000);
    assert_eq!(l2.today_total_s, 12);
    t.shutdown(MonoTime(2000)).unwrap();
    let m = daily_map(t.store(), &day);
    assert_eq!(m.get("chrome.exe"), Some(&10));
    assert_eq!(m.get("code.exe"), Some(&2));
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
        t0_wall / 1000 - 10, // 启动时 day = 2026-12-31（23:59:48 本地）
        live,
        None,
    )
    .unwrap();
    assert_eq!(t.today_day(), "2026-12-31");

    let s0 = sample(
        0,
        t0_wall,
        OFFSET,
        fg_proc(100, "chrome.exe"),
        0,
        false,
        false,
    );
    t.observe(&s0).unwrap();
    let s1 = sample(
        1000,
        t0_wall + 1000,
        OFFSET,
        fg_proc(100, "chrome.exe"),
        0,
        false,
        false,
    );
    t.observe(&s1).unwrap();
    // 跨过午夜：t=2000 对应当地 2027-01-01 00:00:00
    let s2 = sample(
        2000,
        t0_wall + 2000,
        OFFSET,
        fg_proc(100, "chrome.exe"),
        0,
        false,
        false,
    );
    t.observe(&s2).unwrap();
    let l = t.publish_live(MonoTime(3000), t0_wall + 3000);
    assert_eq!(t.today_day(), "2027-01-01");
    assert_eq!(l.today_day, "2027-01-01");
    // 旧日 2s 归旧日账本；新的一天从 00:00:00 重新开始，当前片段 1s
    assert_eq!(l.today_total_s, 1);
    assert_eq!(t.today_duration_for("chrome.exe"), 0);
    let cur = l.current.as_ref().unwrap();
    assert_eq!(cur.elapsed_s, 1);
    assert_eq!(cur.started_wall_utc_ms, t0_wall + 2000);

    t.shutdown(MonoTime(4000)).unwrap();
    let old_day = daily_map(t.store(), "2026-12-31");
    let new_day = daily_map(t.store(), "2027-01-01");
    assert_eq!(old_day.get("chrome.exe"), Some(&2));
    assert_eq!(new_day.get("chrome.exe"), Some(&2));
}

#[test]
fn idle_and_lock_truncate_and_clear_current() {
    let dir = tempfile::tempdir().unwrap();
    let live = LiveHandle::new();
    let mut t = new_tracker(dir.path(), live, T0_WALL_MS / 1000);
    // 0s 开始 chrome
    let s0 = sample(
        0,
        T0_WALL_MS,
        OFFSET,
        fg_proc(100, "chrome.exe"),
        0,
        false,
        false,
    );
    t.observe(&s0).unwrap();
    let s1 = sample(
        1000,
        T0_WALL_MS + 1000,
        OFFSET,
        fg_proc(100, "chrome.exe"),
        0,
        false,
        false,
    );
    t.observe(&s1).unwrap();
    // 2s 时进入空闲（阈值 60s）：关闭 chrome 片段 2s，状态 Idle，无当前进程
    let s2 = sample(
        2000,
        T0_WALL_MS + 2000,
        OFFSET,
        fg_proc(100, "chrome.exe"),
        61_000,
        false,
        false,
    );
    t.observe(&s2).unwrap();
    let l = t.publish_live(MonoTime(3000), T0_WALL_MS + 3000);
    assert_eq!(l.state, SessionState::Idle);
    assert!(l.current.is_none());
    assert_eq!(l.today_total_s, 2);

    // 3s 恢复输入，重新打开 chrome 片段
    let s3 = sample(
        3000,
        T0_WALL_MS + 3000,
        OFFSET,
        fg_proc(100, "chrome.exe"),
        0,
        false,
        false,
    );
    t.observe(&s3).unwrap();
    let l2 = t.publish_live(MonoTime(4000), T0_WALL_MS + 4000);
    assert_eq!(l2.state, SessionState::Active);
    assert_eq!(l2.today_total_s, 3);

    // 4s 锁屏：关闭片段，状态 Locked
    let s4 = sample(
        4000,
        T0_WALL_MS + 4000,
        OFFSET,
        fg_proc(100, "chrome.exe"),
        0,
        true,
        false,
    );
    t.observe(&s4).unwrap();
    let l3 = t.publish_live(MonoTime(4500), T0_WALL_MS + 4500);
    assert_eq!(l3.state, SessionState::Locked);
    assert!(l3.current.is_none());
    assert_eq!(l3.today_total_s, 3);
    t.shutdown(MonoTime(5000)).unwrap();
    let day = local_day_string(T0_WALL_MS / 1000, OFFSET);
    assert_eq!(daily_map(t.store(), &day).get("chrome.exe"), Some(&3));
}

#[test]
fn clear_all_resets_ledger_rows_and_database() {
    let dir = tempfile::tempdir().unwrap();
    let live = LiveHandle::new();
    let mut t = new_tracker(dir.path(), live, T0_WALL_MS / 1000);
    let s0 = sample(
        0,
        T0_WALL_MS,
        OFFSET,
        fg_proc(100, "chrome.exe"),
        0,
        false,
        false,
    );
    t.observe(&s0).unwrap();
    let s1 = sample(
        2000,
        T0_WALL_MS + 2000,
        OFFSET,
        fg_proc(100, "chrome.exe"),
        0,
        false,
        false,
    );
    t.observe(&s1).unwrap();
    t.pause(MonoTime(2000)).unwrap();
    let day = local_day_string(T0_WALL_MS / 1000, OFFSET);
    assert!(!daily_map(t.store(), &day).is_empty());

    t.clear_all(MonoTime(3000), now_unix_sec()).unwrap();
    // 清空后数据库重建、今日账本归零、待写缓冲清空
    assert!(daily_map(t.store(), &day).is_empty());
    assert_eq!(t.today_total_s(), 0);
    assert_eq!(t.pending_segments(), 0);
    let l = t.publish_live(MonoTime(3000), T0_WALL_MS + 3000);
    assert_eq!(l.today_total_s, 0);
    assert!(l.processes.iter().all(|r| r.today_duration_s == 0));

    // 清空后继续记录新片段可正常工作（若之前暂停则保持暂停，需要恢复）
    t.resume();
    let s2 = sample(
        4000,
        T0_WALL_MS + 4000,
        OFFSET,
        fg_proc(200, "Code.exe"),
        0,
        false,
        false,
    );
    t.observe(&s2).unwrap();
    let s3 = sample(
        6000,
        T0_WALL_MS + 6000,
        OFFSET,
        fg_proc(200, "Code.exe"),
        0,
        false,
        false,
    );
    t.observe(&s3).unwrap();
    t.shutdown(MonoTime(6000)).unwrap();
    assert_eq!(daily_map(t.store(), &day).get("code.exe"), Some(&2));
}

#[test]
fn export_csv_after_flush_contains_segments() {
    let dir = tempfile::tempdir().unwrap();
    let live = LiveHandle::new();
    let mut t = new_tracker(dir.path(), live, T0_WALL_MS / 1000);
    let s0 = sample(
        0,
        T0_WALL_MS,
        OFFSET,
        fg_proc(100, "chrome.exe"),
        0,
        false,
        false,
    );
    t.observe(&s0).unwrap();
    let s1 = sample(
        3000,
        T0_WALL_MS + 3000,
        OFFSET,
        fg_proc(200, "Code.exe"),
        0,
        false,
        false,
    );
    t.observe(&s1).unwrap();
    let out = dir.path().join("exports");
    let res = t.export_csv(&out).unwrap();
    assert!(res.summary_rows >= 1);
    assert!(res.detail_rows >= 1);
    assert!(out.join("summary.csv").exists());
    assert!(out.join("sessions.csv").exists());
    let content = std::fs::read_to_string(out.join("sessions.csv")).unwrap();
    assert!(content.contains("chrome.exe"));
    // 导出 flush 后数据已落库
    let day = local_day_string(T0_WALL_MS / 1000, OFFSET);
    assert_eq!(daily_map(t.store(), &day).get("chrome.exe"), Some(&3));
    t.shutdown(MonoTime(3000)).unwrap();
}
