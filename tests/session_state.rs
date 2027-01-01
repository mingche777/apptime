//! 状态机与计时集成测试（纯逻辑，不依赖真实桌面）。
//! 覆盖：连续采样合并、切换、空闲、媒体豁免进入/退出/宽限/抖动、锁屏优先、休眠、暂停、跨日、异常间隔等。

use apptime::domain::model::{EndReason, Foreground, MonoTime, Sample, SessionState, UsageSegment};
use apptime::domain::session_state::{
    civil_from_days, local_day_string, SessionStateMachine, TimingConfig,
};

/// 2026-12-31 10:00:00 +08:00 对应的 UTC 毫秒。
const T0_WALL_MS: i64 = 1_798_682_400_000;
const OFFSET: i32 = 8 * 3600;

fn proc(name: &str) -> Foreground {
    Foreground::Process {
        pid: 1000,
        name: name.to_string(),
    }
}

fn sample(
    t_ms: i64,
    fg: Foreground,
    idle_ms: u32,
    locked: bool,
    suspended: bool,
    media: bool,
) -> Sample {
    Sample {
        at: MonoTime(t_ms),
        wall_utc_ms: T0_WALL_MS + t_ms,
        local_offset_sec: OFFSET,
        foreground: fg,
        idle_ms,
        locked,
        suspended,
        media_playing_raw: media,
    }
}

fn cfg() -> TimingConfig {
    TimingConfig::default()
}

fn sm_default() -> SessionStateMachine {
    SessionStateMachine::new(cfg()).unwrap()
}

/// 喂入一帧：普通前台、无空闲/锁屏/休眠、无媒体。
fn feed(sm: &mut SessionStateMachine, t_ms: i64, name: &str) -> Vec<UsageSegment> {
    sm.observe(&sample(t_ms, proc(name), 0, false, false, false))
}

fn total_duration(segs: &[UsageSegment]) -> u32 {
    segs.iter().map(|s| s.duration_s).sum()
}

#[test]
fn continuous_same_process_produces_single_segment() {
    let mut sm = sm_default();
    for t in 0..=10 {
        let out = feed(&mut sm, t * 1000, "chrome.exe");
        assert!(out.is_empty(), "持续同一进程不应提前关闭片段");
    }
    assert_eq!(sm.state(), SessionState::Active);
    assert_eq!(sm.current_process(), Some("chrome.exe"));

    let segs = sm.finish(MonoTime(10_000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].process_name, "chrome.exe");
    assert_eq!(segs[0].duration_s, 10);
    assert_eq!(segs[0].started_at, 1_798_682_400);
    assert_eq!(segs[0].ended_at, 1_798_682_410);
    assert_eq!(
        segs[0].ended_at - segs[0].started_at,
        segs[0].duration_s as i64
    );
    assert_eq!(segs[0].day, "2026-12-31");
    assert_eq!(segs[0].end_reason, EndReason::Exit);
}

#[test]
fn same_name_different_pid_and_case_does_not_split() {
    let mut sm = sm_default();
    assert!(sm
        .observe(&sample(
            0,
            Foreground::Process {
                pid: 1,
                name: "chrome.exe".into()
            },
            0,
            false,
            false,
            false
        ))
        .is_empty());
    assert!(sm
        .observe(&sample(
            1000,
            Foreground::Process {
                pid: 2,
                name: "CHROME.EXE".into()
            },
            0,
            false,
            false,
            false
        ))
        .is_empty());
    assert!(sm
        .observe(&sample(
            2000,
            Foreground::Process {
                pid: 3,
                name: "Chrome.Exe".into()
            },
            0,
            false,
            false,
            false
        ))
        .is_empty());
    let segs = sm.finish(MonoTime(3000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].duration_s, 3);
}

#[test]
fn switch_closes_old_and_unknown_noise_extends_previous() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    feed(&mut sm, 1000, "chrome.exe");

    // 切到 Code.exe：在切换发生的采样时刻关闭旧片段
    let out = feed(&mut sm, 2000, "Code.exe");
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].process_name, "chrome.exe");
    assert_eq!(out[0].duration_s, 2);
    assert_eq!(out[0].end_reason, EndReason::Switch);
    assert_eq!(sm.current_process(), Some("Code.exe"));

    feed(&mut sm, 3000, "Code.exe");
    // 单帧 Unknown（前台窗口 NULL）视为噪声，不切分、仍归前一状态
    let out = sm.observe(&sample(4000, Foreground::Unknown, 0, false, false, false));
    assert!(out.is_empty());
    assert_eq!(sm.current_process(), Some("Code.exe"));

    let out = feed(&mut sm, 5000, "chrome.exe");
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].process_name, "Code.exe");
    assert_eq!(out[0].duration_s, 3); // 2000 → 5000（含 Unknown 采样）
    assert_eq!(out[0].end_reason, EndReason::Switch);

    let segs = sm.finish(MonoTime(6000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].process_name, "chrome.exe");
    assert_eq!(segs[0].duration_s, 1);
    assert_eq!(segs[0].started_at, 1_798_682_405);
}

#[test]
fn excluded_foreground_closes_segment_and_counts_nothing() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    feed(&mut sm, 1000, "chrome.exe");

    let out = sm.observe(&sample(
        2000,
        Foreground::Excluded {
            pid: 999,
            name: "apptime.exe".into(),
        },
        0,
        false,
        false,
        false,
    ));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].duration_s, 2);
    assert_eq!(out[0].end_reason, EndReason::Switch);
    assert_eq!(sm.current_process(), None);

    // 排除进程在前台的 3 秒不产生任何片段
    for t in 3..=5 {
        let out = sm.observe(&sample(
            t * 1000,
            Foreground::Excluded {
                pid: 999,
                name: "apptime.exe".into(),
            },
            0,
            false,
            false,
            false,
        ));
        assert!(out.is_empty());
    }
    assert_eq!(sm.current_process(), None);

    // 回到正常进程：从当前时刻开启新片段
    assert!(feed(&mut sm, 6000, "chrome.exe").is_empty());
    let segs = sm.finish(MonoTime(8000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].duration_s, 2);
    assert_eq!(segs[0].started_at, 1_798_682_406);
}

#[test]
fn excluded_process_directly_after_idle_does_not_start_segment() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    let out = sm.observe(&sample(
        1000,
        Foreground::Excluded {
            pid: 1,
            name: "self.exe".into(),
        },
        0,
        false,
        false,
        false,
    ));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].duration_s, 1);
    assert_eq!(sm.current_process(), None);
}

#[test]
fn idle_entry_and_input_recovery() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "Code.exe");
    sm.observe(&sample(1000, proc("Code.exe"), 1000, false, false, false));
    // 空闲达到 60s：在进入空闲的采样时刻关闭片段
    let out = sm.observe(&sample(2000, proc("Code.exe"), 60_000, false, false, false));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].duration_s, 2);
    assert_eq!(out[0].end_reason, EndReason::Idle);
    assert_eq!(sm.state(), SessionState::Idle);
    assert_eq!(sm.current_process(), None);

    // 空闲期间不计时
    for t in 3..=10 {
        let out = sm.observe(&sample(
            t * 1000,
            proc("Code.exe"),
            61_000,
            false,
            false,
            false,
        ));
        assert!(out.is_empty());
    }
    assert_eq!(sm.state(), SessionState::Idle);

    // 输入恢复：回到 Active 并在恢复时刻开启新片段
    assert!(sm
        .observe(&sample(11_000, proc("Code.exe"), 0, false, false, false))
        .is_empty());
    assert_eq!(sm.state(), SessionState::Active);
    assert_eq!(sm.current_process(), Some("Code.exe"));
    let segs = sm.finish(MonoTime(13_000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].duration_s, 2);
    assert_eq!(segs[0].started_at, 1_798_682_400 + 11);
}

#[test]
fn idle_threshold_zero_disables_idle_detection() {
    let c = TimingConfig {
        idle_threshold_ms: 0,
        ..TimingConfig::default()
    };
    let mut sm = SessionStateMachine::new(c).unwrap();
    feed(&mut sm, 0, "chrome.exe");
    let out = sm.observe(&sample(
        1000,
        proc("chrome.exe"),
        999_999,
        false,
        false,
        false,
    ));
    assert!(out.is_empty());
    assert_eq!(sm.state(), SessionState::Active);
    let segs = sm.finish(MonoTime(2000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].duration_s, 2);
}

#[test]
fn idle_boundary_forward_truncation() {
    // 前向截断：在 idle_ms 首次达到阈值的采样时刻关闭片段
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    let out = sm.observe(&sample(
        1000,
        proc("chrome.exe"),
        59_999,
        false,
        false,
        false,
    ));
    assert!(out.is_empty());
    let out = sm.observe(&sample(
        2000,
        proc("chrome.exe"),
        60_000,
        false,
        false,
        false,
    ));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].duration_s, 2);
    assert_eq!(out[0].end_reason, EndReason::Idle);
}

#[test]
fn media_exemption_entry_keeps_segment_continuous() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    sm.observe(&sample(1000, proc("chrome.exe"), 1000, false, false, false));
    // 第一次 raw=true：进入确认中，不关闭片段，不计入返回
    let out = sm.observe(&sample(
        2000,
        proc("chrome.exe"),
        60_000,
        false,
        false,
        true,
    ));
    assert!(out.is_empty());
    assert_eq!(sm.state(), SessionState::Active);
    assert_eq!(sm.current_process(), Some("chrome.exe"));
    assert!(!sm.media_confirmed());

    // 第二次 raw=true：确认播放，继续原片段（不切分）
    let out = sm.observe(&sample(
        3000,
        proc("chrome.exe"),
        61_000,
        false,
        false,
        true,
    ));
    assert!(out.is_empty());
    assert!(sm.media_confirmed());
    assert_eq!(sm.state(), SessionState::Active);

    // 播放中切到其他进程：按系统级豁免，仍正常计时与切换
    let out = feed(&mut sm, 4000, "Code.exe");
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].process_name, "chrome.exe");
    assert_eq!(out[0].duration_s, 4);
    assert_eq!(out[0].end_reason, EndReason::Switch);

    let segs = sm.finish(MonoTime(5000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].process_name, "Code.exe");
    assert_eq!(segs[0].duration_s, 1);
}

#[test]
fn media_single_sample_spike_is_not_confirmed() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    sm.observe(&sample(
        1000,
        proc("chrome.exe"),
        59_000,
        false,
        false,
        false,
    ));
    // 第 1 次 raw=true（待确认）
    let out = sm.observe(&sample(
        2000,
        proc("chrome.exe"),
        60_000,
        false,
        false,
        true,
    ));
    assert!(out.is_empty());
    // 下一帧恢复 raw=false：确认失败，片段截止到待确认的那次采样时刻
    let out = sm.observe(&sample(
        3000,
        proc("chrome.exe"),
        61_000,
        false,
        false,
        false,
    ));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].duration_s, 2);
    assert_eq!(out[0].end_reason, EndReason::Idle);
    assert_eq!(sm.state(), SessionState::Idle);
    assert!(!sm.media_confirmed());
}

#[test]
fn media_exit_debounce_and_grace_period() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    sm.observe(&sample(
        1000,
        proc("chrome.exe"),
        59_000,
        false,
        false,
        false,
    ));
    sm.observe(&sample(
        2000,
        proc("chrome.exe"),
        60_000,
        false,
        false,
        true,
    ));
    sm.observe(&sample(
        3000,
        proc("chrome.exe"),
        61_000,
        false,
        false,
        true,
    ));
    assert!(sm.media_confirmed());

    // 停止播放：第 1 次 false 仍保持豁免
    let out = sm.observe(&sample(
        4000,
        proc("chrome.exe"),
        62_000,
        false,
        false,
        false,
    ));
    assert!(out.is_empty());
    assert!(sm.media_confirmed());
    assert_eq!(sm.state(), SessionState::Active);

    // 第 2 次 false：取消豁免，但从此刻重新按 60s 倒计时（宽限期内继续计时）
    let out = sm.observe(&sample(
        5000,
        proc("chrome.exe"),
        63_000,
        false,
        false,
        false,
    ));
    assert!(out.is_empty());
    assert!(!sm.media_confirmed());
    assert_eq!(sm.state(), SessionState::Active);

    // 宽限期内（5s + 60s 之前，采样到 64s）仍继续计时
    for t in 6..=64 {
        let out = sm.observe(&sample(
            t * 1000,
            proc("chrome.exe"),
            64_000,
            false,
            false,
            false,
        ));
        assert!(out.is_empty(), "宽限期内 t={t}s 不应进入空闲");
    }
    // 到 5s + 60s = 65s 的采样：进入空闲，片段截止到精确的 65s
    let out = sm.observe(&sample(
        65_000,
        proc("chrome.exe"),
        125_000,
        false,
        false,
        false,
    ));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].duration_s, 65);
    assert_eq!(out[0].started_at, 1_798_682_400);
    assert_eq!(out[0].ended_at, 1_798_682_465);
    assert_eq!(out[0].end_reason, EndReason::Idle);
    assert_eq!(sm.state(), SessionState::Idle);
}

#[test]
fn media_exit_flicker_does_not_cancel_exemption() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    sm.observe(&sample(
        1000,
        proc("chrome.exe"),
        59_000,
        false,
        false,
        false,
    ));
    sm.observe(&sample(
        2000,
        proc("chrome.exe"),
        60_000,
        false,
        false,
        true,
    ));
    sm.observe(&sample(
        3000,
        proc("chrome.exe"),
        61_000,
        false,
        false,
        true,
    ));
    // 切歌/缓冲间隙：false → true → false → false
    assert!(sm
        .observe(&sample(
            4000,
            proc("chrome.exe"),
            62_000,
            false,
            false,
            false
        ))
        .is_empty());
    assert!(sm.media_confirmed());
    assert!(sm
        .observe(&sample(
            5000,
            proc("chrome.exe"),
            63_000,
            false,
            false,
            true
        ))
        .is_empty());
    assert!(sm.media_confirmed());
    assert!(sm
        .observe(&sample(
            6000,
            proc("chrome.exe"),
            64_000,
            false,
            false,
            false
        ))
        .is_empty());
    assert!(sm.media_confirmed());
    assert!(sm
        .observe(&sample(
            7000,
            proc("chrome.exe"),
            65_000,
            false,
            false,
            false
        ))
        .is_empty());
    assert!(!sm.media_confirmed());

    // 全程未切分，仍是一个片段
    let segs = sm.finish(MonoTime(8000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].duration_s, 8);
}

#[test]
fn media_grace_is_cleared_when_input_returns() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    sm.observe(&sample(
        1000,
        proc("chrome.exe"),
        59_000,
        false,
        false,
        false,
    ));
    sm.observe(&sample(
        2000,
        proc("chrome.exe"),
        60_000,
        false,
        false,
        true,
    ));
    sm.observe(&sample(
        3000,
        proc("chrome.exe"),
        61_000,
        false,
        false,
        true,
    ));
    sm.observe(&sample(
        4000,
        proc("chrome.exe"),
        62_000,
        false,
        false,
        false,
    ));
    sm.observe(&sample(
        5000,
        proc("chrome.exe"),
        63_000,
        false,
        false,
        false,
    ));
    assert!(!sm.media_confirmed()); // 进入宽限
                                    // 宽限期内用户回来操作：宽限清除，正常继续计时
    let out = sm.observe(&sample(6000, proc("chrome.exe"), 0, false, false, false));
    assert!(out.is_empty());
    assert_eq!(sm.state(), SessionState::Active);
    // 之后再次空闲超过 60s（逐秒采样，避免触发异常间隔）：
    // 按普通规则在 6000 + 60_000 = 66s 进入空闲，不会沿用旧宽限
    for t in 7..=65 {
        let out = sm.observe(&sample(
            t * 1000,
            proc("chrome.exe"),
            (t * 1000 - 6000) as u32,
            false,
            false,
            false,
        ));
        assert!(out.is_empty(), "t={t}s 不应进入空闲");
    }
    let out = sm.observe(&sample(
        66_000,
        proc("chrome.exe"),
        60_000,
        false,
        false,
        false,
    ));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].duration_s, 66);
    assert_eq!(out[0].ended_at, 1_798_682_400 + 66);
    assert_eq!(out[0].end_reason, EndReason::Idle);
}

#[test]
fn media_during_idle_resumes_active_without_backfill() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    // 空闲进入
    let out = sm.observe(&sample(
        1000,
        proc("chrome.exe"),
        60_000,
        false,
        false,
        false,
    ));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].duration_s, 1);
    assert_eq!(out[0].end_reason, EndReason::Idle);
    assert_eq!(sm.state(), SessionState::Idle);

    // 空闲期间系统开始播放后台音乐：第 1 次 raw=true 仅待确认，不回到 Active
    let out = sm.observe(&sample(
        5000,
        proc("chrome.exe"),
        61_000,
        false,
        false,
        true,
    ));
    assert!(out.is_empty());
    assert_eq!(sm.state(), SessionState::Idle);
    // 第 2 次 raw=true：从确认时刻起 Active 并开启新片段（不补计 1s→5s 的空闲段）
    let out = sm.observe(&sample(
        6000,
        proc("chrome.exe"),
        62_000,
        false,
        false,
        true,
    ));
    assert!(out.is_empty());
    assert_eq!(sm.state(), SessionState::Active);
    assert_eq!(sm.current_process(), Some("chrome.exe"));

    let segs = sm.finish(MonoTime(8000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].duration_s, 2);
    assert_eq!(segs[0].started_at, 1_798_682_406);
}

#[test]
fn media_resume_from_idle_requires_two_confirmations_after_reset() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    sm.observe(&sample(
        1000,
        proc("chrome.exe"),
        60_000,
        false,
        false,
        false,
    ));
    assert_eq!(sm.state(), SessionState::Idle);
    // 单次 true 不足确认
    sm.observe(&sample(
        2000,
        proc("chrome.exe"),
        61_000,
        false,
        false,
        true,
    ));
    sm.observe(&sample(
        3000,
        proc("chrome.exe"),
        62_000,
        false,
        false,
        false,
    ));
    assert_eq!(sm.state(), SessionState::Idle);
    assert!(!sm.media_confirmed());
    let segs = sm.finish(MonoTime(4000), EndReason::Exit);
    assert!(segs.is_empty());
}

#[test]
fn media_exempt_disabled_ignores_media_playing() {
    let c = TimingConfig {
        media_exempt_idle: false,
        ..TimingConfig::default()
    };
    let mut sm = SessionStateMachine::new(c).unwrap();
    feed(&mut sm, 0, "chrome.exe");
    let out = sm.observe(&sample(
        1000,
        proc("chrome.exe"),
        60_000,
        false,
        false,
        true,
    ));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].duration_s, 1);
    assert_eq!(out[0].end_reason, EndReason::Idle);
    assert_eq!(sm.state(), SessionState::Idle);
    let out = sm.observe(&sample(
        2000,
        proc("chrome.exe"),
        61_000,
        false,
        false,
        true,
    ));
    assert!(out.is_empty());
    assert_eq!(sm.state(), SessionState::Idle);
}

#[test]
fn lock_has_priority_over_idle_and_media() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    sm.observe(&sample(
        1000,
        proc("chrome.exe"),
        59_000,
        false,
        false,
        false,
    ));
    sm.observe(&sample(
        2000,
        proc("chrome.exe"),
        60_000,
        false,
        false,
        true,
    ));
    sm.observe(&sample(
        3000,
        proc("chrome.exe"),
        61_000,
        false,
        false,
        true,
    ));
    assert!(sm.media_confirmed());

    // 媒体播放中锁屏：立即关闭当前片段，原因 lock，不豁免
    let out = sm.observe(&sample(4000, proc("chrome.exe"), 62_000, true, false, true));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].duration_s, 4);
    assert_eq!(out[0].end_reason, EndReason::Lock);
    assert_eq!(sm.state(), SessionState::Locked);
    assert_eq!(sm.current_process(), None);
    assert!(!sm.media_confirmed());

    // 锁屏期间即使媒体仍在播放、raw=true 也不计时
    for t in 5..=10 {
        let out = sm.observe(&sample(t * 1000, proc("chrome.exe"), 0, true, false, true));
        assert!(out.is_empty());
        assert_eq!(sm.state(), SessionState::Locked);
    }

    // 解锁且有输入：恢复 Active 并开启新片段
    let out = sm.observe(&sample(11_000, proc("chrome.exe"), 0, false, false, true));
    assert!(out.is_empty());
    assert_eq!(sm.state(), SessionState::Active);
    assert_eq!(sm.current_process(), Some("chrome.exe"));
    let segs = sm.finish(MonoTime(12_000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].duration_s, 1);
    assert_eq!(segs[0].started_at, 1_798_682_400 + 11);
}

#[test]
fn unlock_while_idle_requires_media_confirmation() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    let out = sm.observe(&sample(1000, proc("chrome.exe"), 0, true, false, false));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].end_reason, EndReason::Lock);
    assert_eq!(sm.state(), SessionState::Locked);

    // 解锁但无输入已达空闲阈值（且媒体在播）：需 2 次确认后才回到 Active
    let out = sm.observe(&sample(
        2000,
        proc("chrome.exe"),
        70_000,
        false,
        false,
        true,
    ));
    assert!(out.is_empty());
    assert_eq!(sm.state(), SessionState::Idle);
    let out = sm.observe(&sample(
        3000,
        proc("chrome.exe"),
        71_000,
        false,
        false,
        true,
    ));
    assert!(out.is_empty());
    assert_eq!(sm.state(), SessionState::Active);
    let segs = sm.finish(MonoTime(4000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].duration_s, 1);
    assert_eq!(segs[0].started_at, 1_798_682_400 + 3);
}

#[test]
fn unlock_without_media_and_still_idle_stays_idle() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    sm.observe(&sample(1000, proc("chrome.exe"), 0, true, false, false));
    let out = sm.observe(&sample(
        2000,
        proc("chrome.exe"),
        70_000,
        false,
        false,
        false,
    ));
    assert!(out.is_empty());
    assert_eq!(sm.state(), SessionState::Idle);
    assert_eq!(sm.current_process(), None);
    let out = sm.observe(&sample(3000, proc("chrome.exe"), 0, false, false, false));
    assert!(out.is_empty());
    assert_eq!(sm.state(), SessionState::Active);
    let segs = sm.finish(MonoTime(4000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].started_at, 1_798_682_400 + 3);
}

#[test]
fn suspend_closes_and_blocks_timing() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    let out = sm.observe(&sample(1000, proc("chrome.exe"), 0, false, true, false));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].duration_s, 1);
    assert_eq!(out[0].end_reason, EndReason::Suspend);
    assert_eq!(sm.state(), SessionState::Suspended);
    let out = sm.observe(&sample(2000, proc("chrome.exe"), 0, false, true, true));
    assert!(out.is_empty());
    let out = sm.observe(&sample(3000, proc("chrome.exe"), 0, false, false, false));
    assert!(out.is_empty());
    assert_eq!(sm.state(), SessionState::Active);
    let segs = sm.finish(MonoTime(4500), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].duration_s, 2); // 3000→4500 四舍五入 2s
}

#[test]
fn pause_and_resume() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    feed(&mut sm, 1000, "chrome.exe");
    let out = sm.pause(MonoTime(2000));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].duration_s, 2);
    assert_eq!(out[0].end_reason, EndReason::Pause);
    assert_eq!(sm.state(), SessionState::Paused);
    assert_eq!(sm.current_process(), None);
    // 重复暂停无副作用
    assert!(sm.pause(MonoTime(2500)).is_empty());

    // 暂停期间采样被忽略
    let out = feed(&mut sm, 3000, "Code.exe");
    assert!(out.is_empty());
    assert_eq!(sm.state(), SessionState::Paused);
    assert_eq!(sm.current_process(), None);

    sm.resume();
    assert_eq!(sm.state(), SessionState::Active);
    assert_eq!(sm.current_process(), None);
    feed(&mut sm, 4000, "chrome.exe");
    let segs = sm.finish(MonoTime(6000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].duration_s, 2);
    assert_eq!(segs[0].started_at, 1_798_682_400 + 4);
}

#[test]
fn finish_while_no_active_segment_returns_empty() {
    let mut sm = sm_default();
    assert!(sm.finish(MonoTime(1000), EndReason::Exit).is_empty());
    feed(&mut sm, 0, "chrome.exe");
    let out = sm.finish(MonoTime(1000), EndReason::Exit);
    assert_eq!(out.len(), 1);
    assert!(sm.finish(MonoTime(2000), EndReason::Exit).is_empty());
}

#[test]
fn day_boundary_splits_segment_at_local_midnight() {
    // 2027-01-01 00:00:00 +08:00 == 2026-12-31 16:00:00 UTC == 1_798_732_800
    let midnight_utc = 1_798_732_800i64;
    let start_utc = midnight_utc - 2; // 2026-12-31 23:59:58 +08:00
    let mut sm = sm_default();
    let s0 = Sample {
        at: MonoTime(0),
        wall_utc_ms: start_utc * 1000,
        local_offset_sec: OFFSET,
        foreground: proc("chrome.exe"),
        idle_ms: 0,
        locked: false,
        suspended: false,
        media_playing_raw: false,
    };
    assert!(sm.observe(&s0).is_empty());
    // 持续到次日 00:00:02（共 4 秒）
    let s1 = Sample {
        at: MonoTime(4000),
        wall_utc_ms: (midnight_utc + 2) * 1000,
        ..s0.clone()
    };
    assert!(sm.observe(&s1).is_empty());
    let segs = sm.finish(MonoTime(4000), EndReason::Exit);
    assert_eq!(segs.len(), 2);

    assert_eq!(segs[0].day, "2026-12-31");
    assert_eq!(segs[0].started_at, start_utc);
    assert_eq!(segs[0].ended_at, midnight_utc);
    assert_eq!(segs[0].duration_s, 2);
    assert_eq!(segs[0].end_reason, EndReason::DayBoundary);

    assert_eq!(segs[1].day, "2027-01-01");
    assert_eq!(segs[1].started_at, midnight_utc);
    assert_eq!(segs[1].ended_at, midnight_utc + 2);
    assert_eq!(segs[1].duration_s, 2);
    assert_eq!(segs[1].end_reason, EndReason::Exit);
    assert_eq!(total_duration(&segs), 4);
}

#[test]
fn switch_carries_reason_to_last_part_after_midnight() {
    let midnight_utc = 1_798_732_800i64;
    let start_utc = midnight_utc - 1;
    let mut sm = sm_default();
    let base = Sample {
        at: MonoTime(0),
        wall_utc_ms: start_utc * 1000,
        local_offset_sec: OFFSET,
        foreground: proc("chrome.exe"),
        idle_ms: 0,
        locked: false,
        suspended: false,
        media_playing_raw: false,
    };
    sm.observe(&base);
    let s1 = Sample {
        at: MonoTime(3000),
        wall_utc_ms: (midnight_utc + 2) * 1000,
        foreground: proc("Code.exe"),
        ..base.clone()
    };
    let out = sm.observe(&s1);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].end_reason, EndReason::DayBoundary);
    assert_eq!(out[0].day, "2026-12-31");
    assert_eq!(out[0].duration_s, 1);
    assert_eq!(out[1].end_reason, EndReason::Switch);
    assert_eq!(out[1].day, "2027-01-01");
    assert_eq!(out[1].duration_s, 2);
    let segs = sm.finish(MonoTime(3500), EndReason::Exit);
    assert_eq!(segs[0].process_name, "Code.exe");
    assert_eq!(segs[0].day, "2027-01-01");
}

#[test]
fn abnormal_gap_only_counts_until_previous_plus_interval() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    feed(&mut sm, 1000, "chrome.exe");
    // 间隔 9s > 5Δ：上一片段只计到 1000 + 1000 = 2000ms
    let out = feed(&mut sm, 10_000, "chrome.exe");
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].duration_s, 2);
    assert_eq!(out[0].ended_at, 1_798_682_400 + 2);
    assert_eq!(out[0].end_reason, EndReason::UnknownGap);
    assert_eq!(sm.state(), SessionState::Active);
    assert_eq!(sm.current_process(), Some("chrome.exe"));

    // 空档 2s→10s 不计；新片段从 10s 开始
    let segs = sm.finish(MonoTime(12_000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].duration_s, 2);
    assert_eq!(segs[0].started_at, 1_798_682_400 + 10);
}

#[test]
fn abnormal_gap_at_exact_limit_is_not_treated_as_gap() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    let out = feed(&mut sm, 5000, "chrome.exe");
    assert!(out.is_empty());
    let segs = sm.finish(MonoTime(6000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].duration_s, 6);
    assert_eq!(segs[0].end_reason, EndReason::Exit);
}

#[test]
fn abnormal_gap_resets_media_confirmation() {
    let mut sm = sm_default();
    sm.observe(&sample(0, proc("chrome.exe"), 0, false, false, false));
    sm.observe(&sample(
        1000,
        proc("chrome.exe"),
        60_000,
        false,
        false,
        true,
    )); // pending
        // 异常间隔（>5s）且仍空闲：旧片段以 unknown_gap 截止到 prev+Δ=2000，
        // 媒体确认状态重置，当前 raw=true 仅为第 1 次（待确认保持 Active，但没有活动片段），不立刻确认
    let out = sm.observe(&sample(
        10_000,
        proc("chrome.exe"),
        70_000,
        false,
        false,
        true,
    ));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].end_reason, EndReason::UnknownGap);
    assert_eq!(out[0].ended_at, 1_798_682_400 + 2);
    assert_eq!(sm.state(), SessionState::Active);
    assert_eq!(sm.current_process(), None);
    assert!(!sm.media_confirmed());

    // 第 2 次 raw=true：确认后从 11s 起开启新片段（空档 2s→11s 不计）
    let out = sm.observe(&sample(
        11_000,
        proc("chrome.exe"),
        71_000,
        false,
        false,
        true,
    ));
    assert!(out.is_empty());
    assert_eq!(sm.state(), SessionState::Active);
    assert!(sm.media_confirmed());
    let segs = sm.finish(MonoTime(12_000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].started_at, 1_798_682_400 + 11);
    assert_eq!(segs[0].duration_s, 1);
}

#[test]
fn short_segments_are_rounded_and_zero_second_dropped() {
    let mut sm = sm_default();
    feed(&mut sm, 0, "chrome.exe");
    // 400ms → 四舍五入为 0s，丢弃
    let out = feed(&mut sm, 400, "Code.exe");
    assert!(out.is_empty());
    // Code.exe 1499ms → 1s
    let out = feed(&mut sm, 1899, "chrome.exe");
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].process_name, "Code.exe");
    assert_eq!(out[0].duration_s, 1);
    // chrome.exe 500ms → 1s
    let out = feed(&mut sm, 2399, "Code.exe");
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].process_name, "chrome.exe");
    assert_eq!(out[0].duration_s, 1);
}

#[test]
fn invalid_timing_configs_are_rejected() {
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
}

#[test]
fn local_day_string_and_civil_conversion() {
    assert_eq!(civil_from_days(0), (1970, 1, 1));
    assert_eq!(civil_from_days(19_723), (2024, 1, 1));
    assert_eq!(civil_from_days(20_818), (2026, 12, 31));
    assert_eq!(civil_from_days(-1), (1969, 12, 31));

    assert_eq!(local_day_string(1_798_682_400, OFFSET), "2026-12-31");
    assert_eq!(local_day_string(1_798_732_800, OFFSET), "2027-01-01");
    // 同一 UTC 时刻在 UTC 时区仍是 2026-12-31 16:00
    assert_eq!(local_day_string(1_798_732_800, 0), "2026-12-31");
    // 西五区：2027-01-01 00:00 UTC = 2026-12-31 19:00 本地
    assert_eq!(local_day_string(1_798_761_600, -5 * 3600), "2026-12-31");
}

#[test]
fn wall_clock_jump_backwards_does_not_affect_duration() {
    let mut sm = sm_default();
    let s0 = sample(0, proc("chrome.exe"), 0, false, false, false);
    sm.observe(&s0);
    // 系统时间被调回 1 小时，但单调时钟照常前进
    let s1 = Sample {
        at: MonoTime(5000),
        wall_utc_ms: T0_WALL_MS - 3_600_000 + 5000,
        ..s0.clone()
    };
    assert!(sm.observe(&s1).is_empty());
    let segs = sm.finish(MonoTime(5000), EndReason::Exit);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].duration_s, 5); // 时长来自单调时钟，不受墙钟回拨影响
    assert_eq!(segs[0].started_at, 1_798_682_400);
    assert_eq!(segs[0].day, "2026-12-31");
}
