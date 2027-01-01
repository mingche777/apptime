//! 媒体状态检测纯逻辑测试（仅用于界面展示，不影响计时）：2 次确认去抖、三路信号聚合、
//! WASAPI 峰值阈值、AUMID 排除、全屏几何判定。

use apptime::domain::media::{
    aumid_matches_excluded, peak_is_playing, rect_covers_monitor, MediaGate, MediaSignals,
    WASAPI_PEAK_THRESHOLD_LINEAR,
};

#[test]
fn media_gate_requires_two_true_samples() {
    let mut g = MediaGate::new();
    assert!(!g.confirmed());
    // 单次 true（短促提示音）不触发媒体状态确认
    assert!(!g.observe(true));
    assert!(!g.observe(false));
    assert!(!g.observe(true));
    assert!(!g.observe(false));
    assert!(!g.confirmed());

    // 连续 2 次 true 才确认
    assert!(!g.observe(true));
    assert!(g.observe(true));
    assert!(g.confirmed());
    // 确认后保持
    assert!(g.observe(true));
}

#[test]
fn media_gate_requires_two_false_samples_to_exit() {
    let mut g = MediaGate::new();
    g.observe(true);
    g.observe(true);
    assert!(g.confirmed());

    // 切歌/缓冲间隙：单次 false 不取消
    assert!(g.observe(false));
    assert!(g.observe(true));
    assert!(g.confirmed());

    // 连续 2 次 false 才取消
    assert!(g.observe(false));
    assert!(!g.observe(false));
    assert!(!g.confirmed());

    // 重新确认仍需 2 次 true
    assert!(!g.observe(true));
    assert!(g.observe(true));
}

#[test]
fn media_gate_reset_returns_to_unconfirmed_and_requires_two_samples() {
    let mut g = MediaGate::new();
    g.observe(true);
    g.observe(true);
    assert!(g.confirmed());
    g.reset();
    assert!(!g.confirmed());
    assert_eq!(g.true_streak(), 0);
    assert_eq!(g.false_streak(), 0);
    assert!(!g.observe(true));
    assert!(g.observe(true));
}

#[test]
fn media_gate_streaks_do_not_overflow() {
    let mut g = MediaGate::new();
    for _ in 0..300 {
        g.observe(true);
    }
    assert!(g.confirmed());
    for _ in 0..300 {
        g.observe(false);
    }
    assert!(!g.confirmed());
}

#[test]
fn media_signals_any_is_logical_or() {
    assert!(!MediaSignals::default().any());
    assert!(MediaSignals {
        gsmtc: true,
        ..Default::default()
    }
    .any());
    assert!(MediaSignals {
        wasapi: true,
        ..Default::default()
    }
    .any());
    assert!(MediaSignals {
        fullscreen: true,
        ..Default::default()
    }
    .any());
    assert!(!MediaSignals {
        gsmtc: false,
        wasapi: false,
        fullscreen: false
    }
    .any());
}

#[test]
fn peak_threshold_is_minus_60_dbfs_strict() {
    assert!((WASAPI_PEAK_THRESHOLD_LINEAR - 0.001).abs() < 1e-9);
    assert!(!peak_is_playing(0.0));
    assert!(!peak_is_playing(0.000_999));
    assert!(!peak_is_playing(0.001)); // 严格大于
    assert!(peak_is_playing(0.001_001));
    assert!(peak_is_playing(0.5));
    assert!(!peak_is_playing(f32::NAN));
    assert!(!peak_is_playing(f32::INFINITY));
}

#[test]
fn aumid_exclusion_matches_best_effort() {
    let excluded = vec!["Spotify.exe".to_string(), "chrome.exe".to_string()];
    assert!(aumid_matches_excluded(
        "SpotifyAB.SpotifyMusic_zpdnekdrzwa0!Spotify",
        &excluded
    ));
    assert!(aumid_matches_excluded("Chrome", &excluded));
    assert!(aumid_matches_excluded("chrome.exe", &excluded));
    assert!(aumid_matches_excluded(
        "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
        &excluded
    ));
    assert!(!aumid_matches_excluded(
        "Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic",
        &excluded
    ));
    assert!(!aumid_matches_excluded("", &excluded));
    assert!(!aumid_matches_excluded("anything", &[]));

    // 1 个字符的词干不做 contains，避免误匹配
    let short = vec!["x.exe".to_string()];
    assert!(aumid_matches_excluded("x.exe", &short));
    assert!(!aumid_matches_excluded("flex", &short));
}

#[test]
fn fullscreen_geometry_check() {
    let monitor = (0, 0, 1920, 1080);
    // 精确覆盖显示器且无标题栏
    assert!(rect_covers_monitor((0, 0, 1920, 1080), monitor, false));
    // 超出边界（更大）也算覆盖
    assert!(rect_covers_monitor((-5, -5, 1930, 1090), monitor, false));
    // 2px 容差内
    assert!(rect_covers_monitor((2, 2, 1918, 1078), monitor, false));
    // 超过容差 → 不是全屏
    assert!(!rect_covers_monitor((3, 3, 1918, 1078), monitor, false));
    // 带标题栏的窗口不算全屏（普通最大化）
    assert!(!rect_covers_monitor((0, 0, 1920, 1080), monitor, true));
    // 只覆盖工作区（任务栏下方）不算覆盖显示器
    assert!(!rect_covers_monitor((0, 0, 1920, 1040), monitor, false));
    // 空矩形
    assert!(!rect_covers_monitor((100, 100, 100, 1080), monitor, false));
    // 副显示器偏移
    assert!(rect_covers_monitor(
        (1920, 0, 3840, 1080),
        (1920, 0, 3840, 1080),
        false
    ));
}
