//! 领域模型基础方法测试。

use apptime::domain::model::{
    process_key, EndReason, Foreground, MonoTime, ProcessGroupKind, ProcessIdentity, SessionState,
};

#[test]
fn mono_time_helpers() {
    let a = MonoTime(1000);
    let b = MonoTime(1500);
    assert_eq!(a.as_ms(), 1000);
    assert_eq!(b.diff_ms(a), 500);
    assert_eq!(a.diff_ms(b), -500);
    assert!(a < b);
    assert_eq!(MonoTime::default(), MonoTime(0));
}

#[test]
fn session_state_str_values() {
    assert_eq!(SessionState::Active.as_str(), "active");
    assert_eq!(SessionState::Idle.as_str(), "idle");
    assert_eq!(SessionState::Locked.as_str(), "locked");
    assert_eq!(SessionState::Suspended.as_str(), "suspended");
    assert_eq!(SessionState::Paused.as_str(), "paused");
}

#[test]
fn process_group_kind_str_values() {
    assert_eq!(ProcessGroupKind::App.as_str(), "app");
    assert_eq!(ProcessGroupKind::Background.as_str(), "background");
    assert_eq!(ProcessGroupKind::Windows.as_str(), "windows");
}

#[test]
fn end_reason_str_values() {
    assert_eq!(EndReason::Switch.as_str(), "switch");
    assert_eq!(EndReason::Idle.as_str(), "idle");
    assert_eq!(EndReason::Lock.as_str(), "lock");
    assert_eq!(EndReason::Suspend.as_str(), "suspend");
    assert_eq!(EndReason::Pause.as_str(), "pause");
    assert_eq!(EndReason::Exit.as_str(), "exit");
    assert_eq!(EndReason::DayBoundary.as_str(), "day_boundary");
    assert_eq!(EndReason::UnknownGap.as_str(), "unknown_gap");
}

#[test]
fn process_key_normalizes() {
    assert_eq!(process_key("  Chrome.EXE "), "chrome.exe");
    assert_eq!(process_key("System"), "system");
    assert_eq!(process_key(""), "");
}

#[test]
fn foreground_accessors() {
    let p = Foreground::Process {
        pid: 10,
        name: "Chrome.EXE".into(),
    };
    assert_eq!(p.process(), Some(("Chrome.EXE", 10)));
    assert_eq!(p.switch_key(), Some((true, "chrome.exe".to_string())));

    let e = Foreground::Excluded {
        pid: 11,
        name: "1Password.exe".into(),
    };
    assert_eq!(e.process(), None);
    assert_eq!(e.switch_key(), Some((false, "1password.exe".to_string())));

    let u = Foreground::Unknown;
    assert_eq!(u.process(), None);
    assert_eq!(u.switch_key(), None);
}

#[test]
fn process_identity_construction() {
    let id = ProcessIdentity {
        pid: 42,
        name: "chrome.exe".into(),
        display_name: "Google Chrome".into(),
        group_kind: ProcessGroupKind::App,
        group_label: Some("Google Chrome".into()),
    };
    assert_eq!(id.pid, 42);
    assert_eq!(id.group_kind, ProcessGroupKind::App);
}
