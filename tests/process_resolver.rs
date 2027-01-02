//! 进程解析 / 分组 / 同名归并 / 排除列表 / 前台去抖动测试。

use std::collections::HashSet;

use apptime::domain::model::{Foreground, ProcessGroupKind, ProcessMetricInput};
use apptime::domain::process_resolver::{ForegroundDebouncer, ProcessResolver};
use apptime::domain::rules::{
    default_media_whitelist, default_process_rules, load_media_whitelist_from_str,
    load_process_rules_from_str,
};

const TEST_RULES: &str = r#"
[apps."chrome.exe"]
display_name = "Google Chrome"
group_label = "Google Chrome"

[apps."Code.exe"]
display_name = "Visual Studio Code"

[windows_processes]
names = ["System", "System Idle Process", "svchost.exe"]

[background_processes]
names = ["RuntimeBroker.exe"]

[uwp]
hosts = ["ApplicationFrameHost.exe"]
"#;

fn resolver_with(excluded: &[&str], self_pid: Option<u32>) -> ProcessResolver {
    let rules = load_process_rules_from_str(TEST_RULES).unwrap();
    let mut r = ProcessResolver::new(rules, excluded.iter().map(|s| s.to_string()));
    if let Some(pid) = self_pid {
        r.set_self_pid(pid);
    }
    r
}

#[test]
fn hot_update_excluded_processes() {
    let mut r = resolver_with(&["1password.exe"], Some(4242));
    assert!(r.is_excluded("1Password.exe"));
    assert!(r.is_suppressed(4242, "chrome.exe"));
    assert!(!r.is_suppressed(100, "chrome.exe"));

    // 热更新：移除旧排除项、加入新排除项（不区分大小写）
    r.set_excluded(["NOTEPAD.EXE", " chrome.exe "]);
    assert!(!r.is_excluded("1Password.exe"));
    assert!(r.is_excluded("notepad.exe"));
    assert!(r.is_suppressed(100, "Chrome.exe"));
    assert_eq!(r.excluded_names(), vec!["chrome.exe", "notepad.exe"]);

    // merge_rows 立即按新排除列表过滤
    let metrics = vec![
        ProcessMetricInput {
            pid: 100,
            name: "chrome.exe".into(),
            cpu_pct: 1.0,
            mem_bytes: 100,
        },
        ProcessMetricInput {
            pid: 200,
            name: "notepad.exe".into(),
            cpu_pct: 1.0,
            mem_bytes: 100,
        },
        ProcessMetricInput {
            pid: 300,
            name: "Code.exe".into(),
            cpu_pct: 1.0,
            mem_bytes: 100,
        },
    ];
    let rows = r.merge_rows(&metrics, &HashSet::new(), None, None);
    let names: Vec<&str> = rows.iter().map(|x| x.process_name.as_str()).collect();
    assert_eq!(names, vec!["Code.exe"]);

    // 清空排除列表后恢复
    r.set_excluded(Vec::<String>::new());
    let rows = r.merge_rows(&metrics, &HashSet::new(), None, None);
    assert_eq!(rows.len(), 3);
}

#[test]
fn classify_app_from_rules_and_window() {
    let r = resolver_with(&[], None);
    let c = r.classify("chrome.exe", false);
    assert_eq!(c.group_kind, ProcessGroupKind::App);
    assert_eq!(c.display_name, "Google Chrome");
    assert_eq!(c.group_label.as_deref(), Some("Google Chrome"));
    assert!(!c.hidden);

    // 不区分大小写；未配置 group_label 时回退 display_name
    let c = r.classify("CODE.EXE", false);
    assert_eq!(c.group_kind, ProcessGroupKind::App);
    assert_eq!(c.display_name, "Visual Studio Code");
    assert_eq!(c.group_label.as_deref(), Some("Visual Studio Code"));

    // 未在规则中但有可见窗口 → 应用，显示名/分组名回退为进程名
    let c = r.classify("mygame.exe", true);
    assert_eq!(c.group_kind, ProcessGroupKind::App);
    assert_eq!(c.display_name, "mygame.exe");
    assert_eq!(c.group_label.as_deref(), Some("mygame.exe"));
}

#[test]
fn classify_background_and_windows_processes() {
    let r = resolver_with(&[], None);
    let c = r.classify("svchost.exe", false);
    assert_eq!(c.group_kind, ProcessGroupKind::Windows);
    assert_eq!(c.group_label, None);
    assert_eq!(c.display_name, "svchost.exe");

    let c = r.classify("System", false);
    assert_eq!(c.group_kind, ProcessGroupKind::Windows);

    let c = r.classify("RuntimeBroker.exe", false);
    assert_eq!(c.group_kind, ProcessGroupKind::Background);
    assert_eq!(c.group_label, None);

    let c = r.classify("something-else.exe", false);
    assert_eq!(c.group_kind, ProcessGroupKind::Background);

    // PID 0 的 System Idle Process 即使被错误标记为有窗口也不归入应用
    let c = r.classify("System Idle Process", true);
    assert_eq!(c.group_kind, ProcessGroupKind::Windows);

    // 有可见窗口的后台进程归入应用
    let c = r.classify("RuntimeBroker.exe", true);
    assert_eq!(c.group_kind, ProcessGroupKind::App);
}

#[test]
fn classify_uwp_host_hidden_unless_it_has_own_window() {
    let r = resolver_with(&[], None);
    let c = r.classify("applicationframehost.exe", false);
    assert!(c.hidden);
    let c = r.classify("ApplicationFrameHost.exe", true);
    assert!(!c.hidden);
    // 真实 UWP 进程走自己的规则（默认为后台/规则），此处验证不隐藏
    let c = r.classify("SystemSettings.exe", true);
    assert!(!c.hidden);
    assert_eq!(c.group_kind, ProcessGroupKind::App);
}

#[test]
fn identity_for_handles_empty_name_and_unknown_pid() {
    let r = resolver_with(&[], None);
    let id = r.identity_for(77, "", false);
    assert_eq!(id.pid, 77);
    assert_eq!(id.name, "[pid 77]");
    assert_eq!(id.display_name, "[pid 77]");
    assert_eq!(id.group_kind, ProcessGroupKind::Background);

    let id = r.identity_for(10, "chrome.exe", true);
    assert_eq!(id.name, "chrome.exe");
    assert_eq!(id.display_name, "Google Chrome");
    assert_eq!(id.group_kind, ProcessGroupKind::App);
}

#[test]
fn exclusion_is_case_insensitive_and_includes_self_pid() {
    let r = resolver_with(&["1Password.exe", " KeePassXC.exe "], Some(4242));
    assert!(r.is_excluded("1password.exe"));
    assert!(r.is_excluded("KEEPASSXC.EXE"));
    assert!(!r.is_excluded("chrome.exe"));
    assert_eq!(r.excluded_names().len(), 2);
    assert!(r.excluded_names().iter().all(|n| *n == n.to_lowercase()));

    assert!(r.is_suppressed(4242, "chrome.exe"));
    assert!(r.is_suppressed(123, "1password.exe"));
    assert!(!r.is_suppressed(123, "chrome.exe"));
    // 自身进程识别（采集器据此把本工具面板成为前台视为无前台变化，而非普通排除项）
    assert!(r.is_own_process(4242, "chrome.exe"));
    assert!(!r.is_own_process(123, "chrome.exe"));
    assert!(!r.is_own_process(123, "1password.exe"));
    let named = ProcessResolver::new(default_process_rules(), Vec::<String>::new())
        .with_self_name("apptime.exe");
    assert!(named.is_own_process(1, "AppTime.exe"));
    assert!(!named.is_own_process(1, "chrome.exe"));
}

#[test]
fn merge_rows_aggregates_same_name_and_filters() {
    let r = resolver_with(&["1password.exe"], Some(999));
    let metrics = vec![
        ProcessMetricInput {
            pid: 10,
            name: "chrome.exe".into(),
            cpu_pct: 5.0,
            mem_bytes: 100,
        },
        ProcessMetricInput {
            pid: 11,
            name: "CHROME.EXE".into(),
            cpu_pct: 2.5,
            mem_bytes: 50,
        },
        ProcessMetricInput {
            pid: 12,
            name: "1Password.exe".into(),
            cpu_pct: 9.0,
            mem_bytes: 900,
        },
        ProcessMetricInput {
            pid: 999,
            name: "apptime.exe".into(),
            cpu_pct: 1.0,
            mem_bytes: 10,
        },
        ProcessMetricInput {
            pid: 4,
            name: "System".into(),
            cpu_pct: 1.0,
            mem_bytes: 20,
        },
        ProcessMetricInput {
            pid: 20,
            name: "SystemSettings.exe".into(),
            cpu_pct: 0.5,
            mem_bytes: 30,
        },
        ProcessMetricInput {
            pid: 30,
            name: "ApplicationFrameHost.exe".into(),
            cpu_pct: 0.0,
            mem_bytes: 5,
        },
        ProcessMetricInput {
            pid: 40,
            name: "unknown.exe".into(),
            cpu_pct: 3.0,
            mem_bytes: 40,
        },
        ProcessMetricInput {
            pid: 41,
            name: "unknown.exe".into(),
            cpu_pct: 0.25,
            mem_bytes: 5,
        },
    ];
    let visible: HashSet<u32> = [11, 20, 40].into_iter().collect();
    let rows = r.merge_rows(&metrics, &visible, Some(10), Some("chrome.exe"));

    // 排除项 / 自身 PID / 隐藏的 UWP 宿主不出现
    assert!(!rows
        .iter()
        .any(|x| x.process_name.eq_ignore_ascii_case("1Password.exe")));
    assert!(!rows.iter().any(|x| x.process_name == "apptime.exe"));
    assert!(!rows.iter().any(|x| x
        .process_name
        .eq_ignore_ascii_case("ApplicationFrameHost.exe")));

    // 同名归并：chrome.exe 一行，两个 PID，CPU/内存累加
    let chrome = rows
        .iter()
        .find(|x| x.process_name.eq_ignore_ascii_case("chrome.exe"))
        .unwrap();
    assert_eq!(chrome.process_name, "chrome.exe");
    assert_eq!(chrome.pids.len(), 2);
    assert_eq!(
        chrome.pids.iter().map(|p| p.pid).collect::<Vec<_>>(),
        vec![10, 11]
    );
    assert!(chrome.pids[0].is_foreground);
    assert!(!chrome.pids[1].is_foreground);
    assert!((chrome.cpu_pct - 7.5).abs() < f32::EPSILON);
    assert_eq!(chrome.mem_bytes, 150);
    assert!(chrome.is_foreground);
    assert_eq!(chrome.group_kind, ProcessGroupKind::App);
    assert_eq!(chrome.display_name, "Google Chrome");
    assert_eq!(chrome.today_duration_s, 0);

    // 未知进程：有一个 PID 有可见窗口 → 归入应用，两个 PID 仍合并
    let unknown = rows
        .iter()
        .find(|x| x.process_name == "unknown.exe")
        .unwrap();
    assert_eq!(unknown.group_kind, ProcessGroupKind::App);
    assert_eq!(unknown.group_label.as_deref(), Some("unknown.exe"));
    assert_eq!(unknown.pids.len(), 2);
    assert!((unknown.cpu_pct - 3.25).abs() < f32::EPSILON);
    assert_eq!(unknown.mem_bytes, 45);

    // 自 1.3.0 起"Windows 进程"分组固定排除：不计时也不在主列表显示
    assert!(!rows.iter().any(|x| x.process_name == "System"));
    assert!(!r.is_timed_name("System"));
    assert!(!r.is_timed_name("System Idle Process"));
    assert!(!r.is_timed_name("svchost.exe"));
    assert!(r.is_timed_name("chrome.exe"));
    assert!(r.is_timed_name("unknown.exe"));
    assert!(!r.is_timed_name("1Password.exe"));
    // 默认规则表中的系统进程（csrss/dwm 等）同样不计时
    let default_r = ProcessResolver::new(default_process_rules(), Vec::<String>::new());
    assert!(!default_r.is_timed_name("csrss.exe"));
    assert!(!default_r.is_timed_name("dwm.exe"));
    assert!(!default_r.is_timed_name("System"));
    assert!(default_r.is_timed_name("QQMusic.exe"));
    assert!(default_r.is_timed_name("Code.exe"));
    // 本工具自身进程名（含多实例）不计时、不在列表显示
    let self_r = ProcessResolver::new(default_process_rules(), Vec::<String>::new())
        .with_self_name("apptime.exe");
    assert!(!self_r.is_timed_name("apptime.exe"));
    assert!(!self_r.is_timed_name("AppTime.EXE"));
    assert!(self_r.is_timed_name("QQMusic.exe"));

    // UWP 真实进程（可见）→ 应用，回退显示名
    let settings = rows
        .iter()
        .find(|x| x.process_name == "SystemSettings.exe")
        .unwrap();
    assert_eq!(settings.group_kind, ProcessGroupKind::App);
    assert_eq!(settings.group_label.as_deref(), Some("SystemSettings.exe"));

    // 输出按进程名排序（不区分大小写，稳定确定）
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows.iter()
            .map(|x| x.process_name.as_str())
            .collect::<Vec<_>>(),
        vec!["chrome.exe", "SystemSettings.exe", "unknown.exe"]
    );
}

#[test]
fn merge_rows_foreground_by_name_fallback_and_none() {
    let r = resolver_with(&[], None);
    let metrics = vec![
        ProcessMetricInput {
            pid: 1,
            name: "Code.exe".into(),
            cpu_pct: 0.0,
            mem_bytes: 1,
        },
        ProcessMetricInput {
            pid: 2,
            name: "cmd.exe".into(),
            cpu_pct: 0.0,
            mem_bytes: 1,
        },
    ];
    let rows = r.merge_rows(&metrics, &HashSet::new(), None, Some("code.exe"));
    let code = rows.iter().find(|x| x.process_name == "Code.exe").unwrap();
    let cmd = rows.iter().find(|x| x.process_name == "cmd.exe").unwrap();
    assert!(code.is_foreground);
    assert!(!code.pids[0].is_foreground); // PID 未知时不标记具体 PID
    assert!(!cmd.is_foreground);

    let rows = r.merge_rows(&metrics, &HashSet::new(), None, None);
    assert!(rows.iter().all(|x| !x.is_foreground));
    assert!(rows.iter().all(|x| x.pids.iter().all(|p| !p.is_foreground)));
}

#[test]
fn merge_rows_empty_name_fallback_and_empty_input() {
    let r = resolver_with(&[], None);
    assert!(r.merge_rows(&[], &HashSet::new(), None, None).is_empty());
    let metrics = vec![ProcessMetricInput {
        pid: 55,
        name: "  ".into(),
        cpu_pct: 0.0,
        mem_bytes: 0,
    }];
    let rows = r.merge_rows(&metrics, &HashSet::new(), Some(55), None);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].process_name, "[pid 55]");
    assert!(rows[0].is_foreground);
}

#[test]
fn merge_rows_foreground_excluded_or_self_marks_nothing() {
    let r = resolver_with(&["secret.exe"], Some(5));
    let metrics = vec![
        ProcessMetricInput {
            pid: 5,
            name: "apptime.exe".into(),
            cpu_pct: 0.0,
            mem_bytes: 0,
        },
        ProcessMetricInput {
            pid: 6,
            name: "chrome.exe".into(),
            cpu_pct: 0.0,
            mem_bytes: 0,
        },
    ];
    let rows = r.merge_rows(&metrics, &HashSet::new(), Some(5), Some("apptime.exe"));
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].is_foreground);
}

#[test]
fn merge_rows_uwp_host_hidden_only_when_no_child_mapped() {
    let r = resolver_with(&[], None);
    let metrics = vec![ProcessMetricInput {
        pid: 30,
        name: "ApplicationFrameHost.exe".into(),
        cpu_pct: 0.0,
        mem_bytes: 5,
    }];
    // 宿主未标记可见（UWP 窗口已映射到子进程）→ 隐藏
    let rows = r.merge_rows(&metrics, &HashSet::new(), None, None);
    assert!(rows.is_empty());
    // 映射失败回退：宿主 PID 被标记可见 → 作为一行保留
    let visible: HashSet<u32> = [30].into_iter().collect();
    let rows = r.merge_rows(&metrics, &visible, None, None);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].process_name, "ApplicationFrameHost.exe");
}

#[test]
fn default_rules_cover_required_processes() {
    let rules = default_process_rules();
    assert!(rules.app_count() >= 20);
    assert!(rules.windows_process_count() >= 40);

    let r = ProcessResolver::new(default_process_rules(), Vec::<String>::new());

    let chrome = r.classify("chrome.exe", true);
    assert_eq!(chrome.group_kind, ProcessGroupKind::App);
    assert_eq!(chrome.display_name, "Google Chrome");
    assert_eq!(chrome.group_label.as_deref(), Some("Google Chrome"));

    let explorer = r.classify("explorer.exe", true);
    assert_eq!(explorer.group_kind, ProcessGroupKind::App);
    assert_eq!(explorer.group_label.as_deref(), Some("Windows 资源管理器"));

    let settings = r.classify("SystemSettings.exe", true);
    assert_eq!(settings.group_kind, ProcessGroupKind::App);
    assert_eq!(settings.display_name, "设置");
    assert_eq!(settings.group_label.as_deref(), Some("设置"));

    let idle = r.classify("System Idle Process", false);
    assert_eq!(idle.group_kind, ProcessGroupKind::Windows);

    let svc = r.classify("svchost.exe", false);
    assert_eq!(svc.group_kind, ProcessGroupKind::Windows);

    let start_menu = r.classify("StartMenuExperienceHost.exe", true);
    assert_eq!(start_menu.group_kind, ProcessGroupKind::App);

    let host = r.classify("ApplicationFrameHost.exe", false);
    assert!(host.hidden);
}

#[test]
fn rules_loader_validates_input() {
    assert!(load_process_rules_from_str("[apps.\"a.exe\"]\ndisplay_name = \"A\"\n").is_ok());
    assert!(load_process_rules_from_str("not = [valid toml").is_err());
    let err = load_process_rules_from_str("[apps.\"a.exe\"]\ndisplay_name = \"\"\n").unwrap_err();
    assert!(err.to_string().contains("display_name"));
    let err = load_process_rules_from_str("[apps.\"\"]\ndisplay_name = \"A\"\n").unwrap_err();
    assert!(err.to_string().contains("空"));

    // 空配置合法（全部回退默认判定）
    let r = load_process_rules_from_str("").unwrap();
    assert_eq!(r.app_count(), 0);
    assert_eq!(r.windows_process_count(), 0);
}

#[test]
fn media_whitelist_loader_and_defaults() {
    let wl = load_media_whitelist_from_str(
        "[media]\napps = [\"Chrome.exe\", \"chrome.exe\", \" \", \"Spotify.exe\"]\n",
    )
    .unwrap();
    // 归一化小写并去重
    assert_eq!(
        wl,
        vec!["chrome.exe".to_string(), "spotify.exe".to_string()]
    );

    let default_wl = default_media_whitelist();
    assert!(default_wl.contains(&"chrome.exe".to_string()));
    assert!(default_wl.contains(&"msedge.exe".to_string()));
    assert!(default_wl.contains(&"spotify.exe".to_string()));
    assert!(wl.iter().all(|w| w == &w.to_lowercase()));
}

#[test]
fn debouncer_initial_accepts_first_valid_sample() {
    let mut d = ForegroundDebouncer::new();
    assert_eq!(d.observe(Foreground::Unknown), Foreground::Unknown);
    let a = Foreground::Process {
        pid: 1,
        name: "chrome.exe".into(),
    };
    assert_eq!(d.observe(a.clone()), a);
    assert_eq!(d.stable(), Some(&a));
}

#[test]
fn debouncer_requires_two_samples_to_switch() {
    let mut d = ForegroundDebouncer::new();
    let a = Foreground::Process {
        pid: 1,
        name: "chrome.exe".into(),
    };
    let b = Foreground::Process {
        pid: 2,
        name: "Code.exe".into(),
    };
    assert_eq!(d.observe(a.clone()), a);
    // 第 1 次看到 B：仍返回 A
    assert_eq!(d.observe(b.clone()), a);
    // 第 2 次连续看到 B：切换
    assert_eq!(d.observe(b.clone()), b);
    assert_eq!(d.stable(), Some(&b));
    // B 持续：保持 B
    assert_eq!(d.observe(b.clone()), b);
}

#[test]
fn debouncer_ignores_unknown_noise_and_flicker() {
    let mut d = ForegroundDebouncer::new();
    let a = Foreground::Process {
        pid: 1,
        name: "chrome.exe".into(),
    };
    let b = Foreground::Process {
        pid: 2,
        name: "Code.exe".into(),
    };
    assert_eq!(d.observe(a.clone()), a);
    // Unknown 视为噪声：沿用 A
    assert_eq!(d.observe(Foreground::Unknown), a);
    // 单帧 B 后遇到 Unknown：候选状态保留，但当前仍为 A；再来一次 B 即切换
    assert_eq!(d.observe(b.clone()), a);
    assert_eq!(d.observe(Foreground::Unknown), a);
    assert_eq!(d.observe(b.clone()), b);

    // A → B → A 抖动（每次都只出现一次）：不切换
    let mut d = ForegroundDebouncer::new();
    d.observe(a.clone());
    assert_eq!(d.observe(b.clone()), a);
    assert_eq!(d.observe(a.clone()), a); // 回到稳定值，候选被清除
    assert_eq!(d.observe(b.clone()), a);
    assert_eq!(d.observe(a.clone()), a);
    assert_eq!(d.stable(), Some(&a));
}

#[test]
fn debouncer_same_name_different_pid_updates_pid_without_switch_delay() {
    let mut d = ForegroundDebouncer::new();
    let a1 = Foreground::Process {
        pid: 1,
        name: "chrome.exe".into(),
    };
    let a2 = Foreground::Process {
        pid: 2,
        name: "CHROME.EXE".into(),
    };
    assert_eq!(d.observe(a1.clone()), a1);
    assert_eq!(d.observe(a2.clone()), a2);
    assert_eq!(d.stable(), Some(&a2));
}

#[test]
fn debouncer_process_and_excluded_are_distinct_keys() {
    let mut d = ForegroundDebouncer::new();
    let a = Foreground::Process {
        pid: 1,
        name: "chrome.exe".into(),
    };
    let ex = Foreground::Excluded {
        pid: 1,
        name: "chrome.exe".into(),
    };
    assert_eq!(d.observe(a.clone()), a);
    assert_eq!(d.observe(ex.clone()), a);
    assert_eq!(d.observe(ex.clone()), ex.clone());
    assert_eq!(d.observe(Foreground::Unknown), ex);
}

#[test]
fn debouncer_reset_clears_state() {
    let mut d = ForegroundDebouncer::new();
    let a = Foreground::Process {
        pid: 1,
        name: "chrome.exe".into(),
    };
    d.observe(a.clone());
    d.reset();
    assert_eq!(d.stable(), None);
    assert_eq!(d.observe(Foreground::Unknown), Foreground::Unknown);
    let b = Foreground::Process {
        pid: 2,
        name: "Code.exe".into(),
    };
    assert_eq!(d.observe(b.clone()), b);
}
