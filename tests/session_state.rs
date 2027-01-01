//! v1.3.0 多进程并行计时状态机测试。
//!
//! 覆盖：运行即计入与多进程重叠、进程退出只关自身片段、空闲仍计入、锁屏/休眠不计、
//! 异常间隔空档不计、暂停/恢复、跨日拆段、媒体仅状态展示、配置校验。

use apptime::domain::model::{EndReason, Foreground, MonoTime, Sample, SessionState, UsageSegment};
use apptime::domain::session_state::{local_day_string, SessionStateMachine, TimingConfig};

/// 2026-12-31 16:00:00 UTC（东八区 2027-01-01 00:00:00 附近基准，测试内部自行计算本地日）。
const T0_WALL_MS: i64 = 1_798_682_400_000;
const OFFSET: i32 = 8 * 3600;

fn make_sample(
    at_ms: i64,
    wall_ms: i64,
    running: &[&str],
    idle_ms: u32,
    locked: bool,
    suspended: bool,
    media_raw: bool,
) -> Sample {
    Sample {
        at: MonoTime(at_ms),
        wall_utc_ms: wall_ms,
        local_offset_sec: OFFSET,
        foreground: Foreground::Unknown,
        running_processes: running.iter().map(|s| s.to_string()).collect(),
        idle_ms,
        locked,
        suspended,
        media_playing_raw: media_raw,
    }
}

fn base_sample(at_ms: i64, running: &[&str]) -> Sample {
    make_sample(at_ms, T0_WALL_MS + at_ms, running, 0, false, false, false)
}

#[test]
fn running_processes_accumulate_in_parallel_with_overlap() {
    let mut sm = SessionStateMachine::new(TimingConfig::default()).unwrap();

    // 0s：chrome 与 Code 同时在运行（含同名重复项，按进程名归并）
    let s0 = base_sample(0, &["chrome.exe", "Code.exe", "chrome.exe"]);
    assert!(sm.observe(&s0).is_empty());
    assert_eq!(sm.open_count(), 2);
    assert_eq!(sm.open_process_names(), vec!["chrome.exe", "Code.exe"]);

    // 实时秒数：两个进程各自增长
    let map = sm.open_elapsed_s_map(MonoTime(1500));
    assert_eq!(map.get("chrome.exe"), Some(&1));
    assert_eq!(map.get("code.exe"), Some(&1));
    assert_eq!(sm.started_wall_utc_ms_for("chrome.exe"), Some(T0_WALL_MS));
    assert_eq!(sm.started_wall_utc_ms_for("unknown.exe"), None);

    // 2s：仍在运行，不切分
    let s2 = base_sample(2000, &["chrome.exe", "Code.exe"]);
    assert!(sm.observe(&s2).is_empty());
    assert_eq!(sm.open_count(), 2);

    // 4s：同时结束；两个进程各 4s，合计 8s > 实际经过 4s
    let segs = sm.finish(MonoTime(4000), EndReason::Exit);
    assert_eq!(segs.len(), 2);
    let chrome = segs
        .iter()
        .find(|s| s.process_name == "chrome.exe")
        .expect("chrome segment");
    let code = segs
        .iter()
        .find(|s| s.process_name == "Code.exe")
        .expect("Code segment");
    assert_eq!(chrome.duration_s, 4);
    assert_eq!(code.duration_s, 4);
    assert_eq!(chrome.end_reason, EndReason::Exit);
    assert_eq!(code.end_reason, EndReason::Exit);
    assert_eq!(chrome.started_at, T0_WALL_MS / 1000);
    assert_eq!(chrome.ended_at, chrome.started_at + 4);
    assert_eq!(sm.open_count(), 0);
}

#[test]
fn process_exit_closes_only_that_process_and_new_process_starts_later() {
    let mut sm = SessionStateMachine::new(TimingConfig::default()).unwrap();
    sm.observe(&base_sample(0, &["chrome.exe", "QQMusic.exe"]));
    sm.observe(&base_sample(1000, &["chrome.exe", "QQMusic.exe"]));

    // 3s：QQMusic 退出，同时新出现 notepad.exe；只有 QQMusic 被关闭，chrome 继续
    let s3 = base_sample(3000, &["chrome.exe", "notepad.exe"]);
    let closed = sm.observe(&s3);
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0].process_name, "QQMusic.exe");
    assert_eq!(closed[0].duration_s, 3);
    assert_eq!(closed[0].end_reason, EndReason::ProcessExit);
    assert_eq!(sm.open_count(), 2);
    assert_eq!(sm.open_process_names(), vec!["chrome.exe", "notepad.exe"]);

    // 4s：结束；chrome 为 0..4s 共 4s（未因其他进程退出而切分），notepad 3..4s 共 1s
    let segs = sm.finish(MonoTime(4000), EndReason::Exit);
    assert_eq!(segs.len(), 2);
    let chrome = segs
        .iter()
        .find(|s| s.process_name == "chrome.exe")
        .unwrap();
    let notepad = segs
        .iter()
        .find(|s| s.process_name == "notepad.exe")
        .unwrap();
    assert_eq!(chrome.duration_s, 4);
    assert_eq!(chrome.started_at, T0_WALL_MS / 1000);
    assert_eq!(notepad.duration_s, 1);
    assert_eq!(notepad.started_at, (T0_WALL_MS + 3000) / 1000);
}

#[test]
fn idle_still_counts_and_only_affects_display_state() {
    let mut sm = SessionStateMachine::new(TimingConfig::default()).unwrap();
    sm.observe(&base_sample(0, &["QQMusic.exe"]));
    sm.observe(&make_sample(
        1000,
        T0_WALL_MS + 1000,
        &["QQMusic.exe"],
        0,
        false,
        false,
        false,
    ));
    // 2s 起无键鼠输入超过 60s 阈值：显示 Idle，但片段不关闭、继续累计
    let segs = sm.observe(&make_sample(
        2000,
        T0_WALL_MS + 2000,
        &["QQMusic.exe"],
        120_000,
        false,
        false,
        false,
    ));
    assert!(segs.is_empty());
    assert_eq!(sm.state(), SessionState::Idle);
    assert_eq!(sm.open_count(), 1);
    sm.observe(&make_sample(
        3000,
        T0_WALL_MS + 3000,
        &["QQMusic.exe"],
        121_000,
        false,
        false,
        false,
    ));

    // 4s 结束：空闲期间照常计入，共 4s
    let segs = sm.finish(MonoTime(4000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].process_name, "QQMusic.exe");
    assert_eq!(segs[0].duration_s, 4);

    // 阈值 0 表示不判定空闲
    let mut sm0 = SessionStateMachine::new(TimingConfig {
        idle_threshold_ms: 0,
        ..TimingConfig::default()
    })
    .unwrap();
    sm0.observe(&make_sample(
        0,
        T0_WALL_MS,
        &["chrome.exe"],
        999_999,
        false,
        false,
        false,
    ));
    assert_eq!(sm0.state(), SessionState::Active);
    assert_eq!(sm0.open_count(), 1);
}

#[test]
fn lock_stops_all_processes_and_unlock_resumes() {
    let mut sm = SessionStateMachine::new(TimingConfig::default()).unwrap();
    sm.observe(&base_sample(0, &["chrome.exe", "QQMusic.exe"]));
    sm.observe(&base_sample(1000, &["chrome.exe", "QQMusic.exe"]));

    // 2s 锁屏：关闭全部打开片段（各 2s，原因 lock）
    let locked = make_sample(
        2000,
        T0_WALL_MS + 2000,
        &["chrome.exe", "QQMusic.exe"],
        0,
        true,
        false,
        false,
    );
    let segs = sm.observe(&locked);
    assert_eq!(segs.len(), 2);
    assert!(segs.iter().all(|s| s.end_reason == EndReason::Lock));
    assert!(segs
        .iter()
        .all(|s| s.process_name != "chrome.exe" || s.duration_s == 2));
    assert!(segs
        .iter()
        .all(|s| s.process_name != "QQMusic.exe" || s.duration_s == 2));
    assert_eq!(sm.state(), SessionState::Locked);
    assert_eq!(sm.open_count(), 0);

    // 锁屏期间不开启任何片段
    let still_locked = make_sample(
        4000,
        T0_WALL_MS + 4000,
        &["chrome.exe", "QQMusic.exe"],
        0,
        true,
        false,
        false,
    );
    assert!(sm.observe(&still_locked).is_empty());
    assert_eq!(sm.open_count(), 0);

    // 5s 解锁：重新按当前运行进程开启
    let unlocked = base_sample(5000, &["chrome.exe", "QQMusic.exe"]);
    assert!(sm.observe(&unlocked).is_empty());
    assert_eq!(sm.state(), SessionState::Active);
    assert_eq!(sm.open_count(), 2);
    sm.observe(&base_sample(6000, &["chrome.exe", "QQMusic.exe"]));

    let segs = sm.finish(MonoTime(7000), EndReason::Exit);
    assert_eq!(segs.len(), 2);
    for name in ["chrome.exe", "QQMusic.exe"] {
        let s = segs.iter().find(|s| s.process_name == name).unwrap();
        assert_eq!(s.duration_s, 2, "{name} 解锁后 5000→7000 应计 2s");
        assert_eq!(s.started_at, (T0_WALL_MS + 5000) / 1000);
    }
}

#[test]
fn lock_before_first_sample_does_not_open_segments() {
    let mut sm = SessionStateMachine::new(TimingConfig::default()).unwrap();
    let locked = make_sample(0, T0_WALL_MS, &["chrome.exe"], 0, true, false, false);
    assert!(sm.observe(&locked).is_empty());
    assert_eq!(sm.state(), SessionState::Locked);
    assert_eq!(sm.open_count(), 0);
}

#[test]
fn suspend_stops_timing() {
    let mut sm = SessionStateMachine::new(TimingConfig::default()).unwrap();
    sm.observe(&base_sample(0, &["chrome.exe"]));
    sm.observe(&base_sample(1000, &["chrome.exe"]));
    let suspended = make_sample(
        2000,
        T0_WALL_MS + 2000,
        &["chrome.exe"],
        0,
        false,
        true,
        false,
    );
    let segs = sm.observe(&suspended);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].duration_s, 2);
    assert_eq!(segs[0].end_reason, EndReason::Suspend);
    assert_eq!(sm.state(), SessionState::Suspended);
    assert_eq!(sm.open_count(), 0);

    // 休眠期间不计
    assert!(sm
        .observe(&make_sample(
            5000,
            T0_WALL_MS + 5000,
            &["chrome.exe"],
            0,
            false,
            true,
            false,
        ))
        .is_empty());
    assert_eq!(sm.open_count(), 0);

    // 唤醒后重新开启
    sm.observe(&base_sample(6000, &["chrome.exe"]));
    sm.observe(&base_sample(7000, &["chrome.exe"]));
    let segs = sm.finish(MonoTime(8000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].duration_s, 2);
    assert_eq!(segs[0].started_at, (T0_WALL_MS + 6000) / 1000);
}

#[test]
fn abnormal_gap_closes_at_prev_plus_interval_and_does_not_count_gap() {
    let mut sm = SessionStateMachine::new(TimingConfig::default()).unwrap();
    sm.observe(&base_sample(0, &["chrome.exe", "QQMusic.exe"]));
    sm.observe(&base_sample(1000, &["chrome.exe", "QQMusic.exe"]));

    // 下一帧出现在 20s（>5Δ）：只计到 prev+Δ=2s，空档 2s..20s 不计
    let after_gap = base_sample(20_000, &["chrome.exe", "QQMusic.exe"]);
    let segs = sm.observe(&after_gap);
    assert_eq!(segs.len(), 2);
    for s in &segs {
        assert_eq!(s.duration_s, 2);
        assert_eq!(s.end_reason, EndReason::UnknownGap);
    }
    // 新片段从 20s 重新开始
    assert_eq!(sm.open_count(), 2);
    assert_eq!(
        sm.open_elapsed_s_map(MonoTime(20_000)).get("chrome.exe"),
        Some(&0)
    );
    sm.observe(&base_sample(22_000, &["chrome.exe", "QQMusic.exe"]));
    let segs = sm.finish(MonoTime(22_000), EndReason::Exit);
    assert_eq!(segs.len(), 2);
    assert!(segs.iter().all(|s| s.duration_s == 2));
    assert!(segs
        .iter()
        .all(|s| s.started_at == (T0_WALL_MS + 20_000) / 1000));
}

#[test]
fn pause_closes_all_segments_and_resume_reopens_running() {
    let mut sm = SessionStateMachine::new(TimingConfig::default()).unwrap();
    sm.observe(&base_sample(0, &["chrome.exe", "QQMusic.exe"]));
    sm.observe(&base_sample(1000, &["chrome.exe", "QQMusic.exe"]));

    let segs = sm.pause(MonoTime(2000));
    assert_eq!(segs.len(), 2);
    assert!(segs
        .iter()
        .all(|s| s.end_reason == EndReason::Pause && s.duration_s == 2));
    assert_eq!(sm.state(), SessionState::Paused);
    assert_eq!(sm.open_count(), 0);

    // 暂停期间采样被忽略，不开启片段
    assert!(sm
        .observe(&base_sample(3000, &["chrome.exe", "QQMusic.exe"]))
        .is_empty());
    assert_eq!(sm.open_count(), 0);

    // 恢复后下一次采样重新开启
    sm.resume();
    assert_eq!(sm.state(), SessionState::Active);
    assert!(sm
        .observe(&base_sample(4000, &["chrome.exe", "QQMusic.exe"]))
        .is_empty());
    assert_eq!(sm.open_count(), 2);
    sm.observe(&base_sample(6000, &["chrome.exe", "QQMusic.exe"]));
    let segs = sm.finish(MonoTime(6000), EndReason::Exit);
    assert_eq!(segs.len(), 2);
    assert!(segs.iter().all(|s| s.duration_s == 2));
}

#[test]
fn finish_splits_open_segments_at_local_midnight() {
    // 本地 2026-12-31 23:59:58（UTC 15:59:58；T0_WALL_MS 对应当地 10:00:00）
    let start_wall = T0_WALL_MS + (13 * 3600 + 59 * 60 + 58) * 1000;
    assert_eq!(local_day_string(start_wall / 1000, OFFSET), "2026-12-31");
    let mut sm = SessionStateMachine::new(TimingConfig::default()).unwrap();
    let s0 = make_sample(
        0,
        start_wall,
        &["chrome.exe", "QQMusic.exe"],
        0,
        false,
        false,
        false,
    );
    sm.observe(&s0);
    // 计 4s：跨午夜（午夜在 +2s），两个进程各自拆成旧日 2s + 新日 2s
    let segs = sm.finish(MonoTime(4000), EndReason::Exit);
    assert_eq!(segs.len(), 4);
    for name in ["chrome.exe", "QQMusic.exe"] {
        let mut parts: Vec<&UsageSegment> =
            segs.iter().filter(|s| s.process_name == name).collect();
        parts.sort_by_key(|a| a.started_at);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].day, "2026-12-31");
        assert_eq!(parts[0].duration_s, 2);
        assert_eq!(parts[0].end_reason, EndReason::DayBoundary);
        assert_eq!(parts[1].day, "2027-01-01");
        assert_eq!(parts[1].duration_s, 2);
        assert_eq!(parts[1].end_reason, EndReason::Exit);
    }
}

#[test]
fn media_status_is_display_only_and_does_not_affect_timing() {
    let mut sm = SessionStateMachine::new(TimingConfig::default()).unwrap();
    sm.observe(&base_sample(0, &["QQMusic.exe"]));
    let s1 = make_sample(
        1000,
        T0_WALL_MS + 1000,
        &["QQMusic.exe"],
        120_000,
        false,
        false,
        true,
    );
    sm.observe(&s1);
    assert_eq!(sm.state(), SessionState::Idle);
    assert!(!sm.media_confirmed(), "第 1 次 raw=true 尚未去抖确认");
    let s2 = make_sample(
        2000,
        T0_WALL_MS + 2000,
        &["QQMusic.exe"],
        120_000,
        false,
        false,
        true,
    );
    sm.observe(&s2);
    assert_eq!(sm.state(), SessionState::Idle, "媒体播放不改变 Idle 状态");
    assert!(sm.media_confirmed(), "连续 2 次确认媒体播放用于状态展示");
    assert_eq!(sm.open_count(), 1, "媒体/空闲不影响计时，片段持续打开");
    sm.observe(&make_sample(
        3000,
        T0_WALL_MS + 3000,
        &["QQMusic.exe"],
        120_000,
        false,
        false,
        true,
    ));
    let segs = sm.finish(MonoTime(4000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].duration_s, 4, "空闲且媒体播放期间仍连续计入 4s");

    // 关闭媒体状态检测后不确认、不影响已有片段
    sm.update_timing(TimingConfig {
        media_status_detection: false,
        ..TimingConfig::default()
    })
    .unwrap();
    sm.observe(&make_sample(
        5000,
        T0_WALL_MS + 5000,
        &["QQMusic.exe"],
        120_000,
        false,
        false,
        true,
    ));
    assert!(!sm.media_confirmed());
    assert_eq!(sm.open_count(), 1);
}

#[test]
fn timing_config_validation_and_hot_update() {
    assert!(SessionStateMachine::new(TimingConfig {
        sample_interval_ms: 0,
        ..TimingConfig::default()
    })
    .is_err());
    assert!(SessionStateMachine::new(TimingConfig {
        idle_threshold_ms: -1,
        ..TimingConfig::default()
    })
    .is_err());
    assert!(SessionStateMachine::new(TimingConfig {
        gap_factor: 1,
        ..TimingConfig::default()
    })
    .is_err());

    let mut sm = SessionStateMachine::new(TimingConfig::default()).unwrap();
    sm.observe(&base_sample(0, &["chrome.exe"]));
    // 热更新阈值/采样周期不关闭当前片段
    sm.update_timing(TimingConfig {
        sample_interval_ms: 500,
        idle_threshold_ms: 5_000,
        media_status_detection: true,
        gap_factor: 5,
    })
    .unwrap();
    assert_eq!(sm.open_count(), 1);
    assert_eq!(sm.config().sample_interval_ms, 500);
    let s = make_sample(
        500,
        T0_WALL_MS + 500,
        &["chrome.exe"],
        6_000,
        false,
        false,
        false,
    );
    sm.observe(&s);
    assert_eq!(sm.state(), SessionState::Idle);
    assert_eq!(sm.open_count(), 1);
}
