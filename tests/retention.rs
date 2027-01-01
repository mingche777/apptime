mod common;

use common::{cfg, open, seg_switch};
use tempfile::tempdir;

use apptime::storage::repo::META_LAST_CLEANUP_MONTH;
use apptime::storage::{run_if_due, CleanupReason, RetentionConfig, StorageError};

fn seed(store: &apptime::storage::Store) {
    let segments = vec![
        seg_switch("chrome.exe", 100, 10, "2027-01-01"),
        seg_switch("chrome.exe", 110, 5, "2027-01-01"),
        seg_switch("notepad.exe", 120, 4, "2027-01-01"),
        seg_switch("chrome.exe", 200, 20, "2027-01-02"),
        seg_switch("notepad.exe", 220, 6, "2027-01-02"),
        seg_switch("chrome.exe", 300, 30, "2027-01-03"),
        seg_switch("notepad.exe", 330, 7, "2027-01-03"),
    ];
    store.append_segments(&segments).unwrap();
}

#[test]
fn monthly_cleanup_rules_end_to_end() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    let log_path = dir.path().join("logs").join("apptime.log");
    let store = open(&db_path, &cfg(false, Some(log_path.clone())));
    seed(&store);
    assert_eq!(store.count_sessions().unwrap(), 7);
    assert_eq!(store.count_daily_rows().unwrap(), 6);
    // 清理前各日汇总总量。
    let day1_before = store.daily_stats("2027-01-01").unwrap();
    let day1_total_before = store.total_duration_for_day("2027-01-01").unwrap();
    let day2_before = store.daily_stats("2027-01-02").unwrap();
    let day3_before = store.daily_stats("2027-01-03").unwrap();
    assert_eq!(day1_total_before, 19);
    assert_eq!(store.total_duration_all().unwrap(), 19 + 26 + 37);

    let auto = RetentionConfig { auto_cleanup: true };

    // 2027-01 首次：只删最早一天 2027-01-01 的 3 条明细，日汇总保留。
    let r1 = run_if_due(&store, "2027-01", &auto).unwrap();
    assert!(r1.ran);
    assert_eq!(r1.reason, CleanupReason::DeletedEarliestDay);
    assert_eq!(r1.month, "2027-01");
    assert_eq!(r1.previous_cleanup_month, None);
    assert_eq!(r1.new_cleanup_month.as_deref(), Some("2027-01"));
    assert_eq!(r1.deleted_day.as_deref(), Some("2027-01-01"));
    assert_eq!(r1.deleted_sessions, 3);
    assert_eq!(r1.daily_rows_kept, 2);
    assert_eq!(r1.detail_days_remaining, 2);
    assert_eq!(r1.detail_sessions_remaining, 4);
    assert!(store.sessions_for_day("2027-01-01").unwrap().is_empty());
    assert_eq!(store.sessions_for_day("2027-01-02").unwrap().len(), 2);
    assert_eq!(store.sessions_for_day("2027-01-03").unwrap().len(), 2);
    assert_eq!(store.count_sessions().unwrap(), 4);
    assert_eq!(store.daily_stats("2027-01-01").unwrap(), day1_before);
    assert_eq!(store.daily_stats("2027-01-02").unwrap(), day2_before);
    assert_eq!(store.daily_stats("2027-01-03").unwrap(), day3_before);
    assert_eq!(store.total_duration_all().unwrap(), 19 + 26 + 37);
    assert_eq!(
        store.meta_get(META_LAST_CLEANUP_MONTH).unwrap().as_deref(),
        Some("2027-01")
    );
    assert_eq!(store.cleaned_days().unwrap(), vec!["2027-01-01"]);
    // 已清理日：校验识别"仅剩日汇总"并通过；未清理日照常重算通过。
    let v1 = store.verify_day("2027-01-01").unwrap();
    assert!(v1.ok && v1.detail_cleaned, "{v1:?}");
    assert_eq!(v1.detail_duration_s, 0);
    assert_eq!(v1.daily_duration_s, 19);
    assert_eq!(v1.daily_session_cnt, 3);
    let v2 = store.verify_day("2027-01-02").unwrap();
    assert!(v2.ok && !v2.detail_cleaned);
    assert!(store.verify_all_days().unwrap().iter().all(|r| r.ok));

    // 同月再次触发：跳过，不删任何数据。
    let r2 = run_if_due(&store, "2027-01", &auto).unwrap();
    assert!(!r2.ran);
    assert_eq!(r2.reason, CleanupReason::AlreadyDoneThisMonth);
    assert_eq!(r2.deleted_day, None);
    assert_eq!(r2.deleted_sessions, 0);
    assert_eq!(r2.detail_days_remaining, 2);
    assert_eq!(store.count_sessions().unwrap(), 4);
    assert_eq!(
        store.meta_get(META_LAST_CLEANUP_MONTH).unwrap().as_deref(),
        Some("2027-01")
    );

    // 跨月 2027-02：删除下一个最早日 2027-01-02，日汇总继续保留。
    let r3 = run_if_due(&store, "2027-02", &auto).unwrap();
    assert!(r3.ran);
    assert_eq!(r3.reason, CleanupReason::DeletedEarliestDay);
    assert_eq!(r3.previous_cleanup_month.as_deref(), Some("2027-01"));
    assert_eq!(r3.deleted_day.as_deref(), Some("2027-01-02"));
    assert_eq!(r3.deleted_sessions, 2);
    assert_eq!(r3.daily_rows_kept, 2);
    assert_eq!(r3.detail_days_remaining, 1);
    assert_eq!(r3.detail_sessions_remaining, 2);
    assert_eq!(
        store.cleaned_days().unwrap(),
        vec!["2027-01-01", "2027-01-02"]
    );
    assert!(store.verify_day("2027-01-02").unwrap().detail_cleaned);
    assert_eq!(store.daily_stats("2027-01-02").unwrap(), day2_before);

    // 关闭自动清理：不删、不更新 meta。
    let manual_off = RetentionConfig {
        auto_cleanup: false,
    };
    let r4 = run_if_due(&store, "2027-03", &manual_off).unwrap();
    assert!(!r4.ran);
    assert_eq!(r4.reason, CleanupReason::Disabled);
    assert_eq!(r4.deleted_day, None);
    assert_eq!(r4.previous_cleanup_month.as_deref(), Some("2027-02"));
    assert_eq!(r4.new_cleanup_month.as_deref(), Some("2027-02"));
    assert_eq!(r4.detail_days_remaining, 1);
    assert_eq!(store.count_sessions().unwrap(), 2);
    assert_eq!(
        store.meta_get(META_LAST_CLEANUP_MONTH).unwrap().as_deref(),
        Some("2027-02")
    );

    // 同月后续开启自动清理：删最后一天 2027-01-03 明细；日汇总 6 行仍在。
    let r5 = run_if_due(&store, "2027-03", &auto).unwrap();
    assert!(r5.ran);
    assert_eq!(r5.reason, CleanupReason::DeletedEarliestDay);
    assert_eq!(r5.deleted_day.as_deref(), Some("2027-01-03"));
    assert_eq!(r5.deleted_sessions, 2);
    assert_eq!(r5.daily_rows_kept, 2);
    assert_eq!(r5.detail_days_remaining, 0);
    assert_eq!(r5.detail_sessions_remaining, 0);
    assert_eq!(store.count_sessions().unwrap(), 0);
    assert_eq!(store.count_daily_rows().unwrap(), 6);
    assert_eq!(store.total_duration_all().unwrap(), 19 + 26 + 37);
    assert_eq!(store.daily_stats("2027-01-03").unwrap(), day3_before);
    let verify = store.verify_all_days().unwrap();
    assert_eq!(verify.len(), 3);
    assert!(verify.iter().all(|r| r.ok && r.detail_cleaned));

    // 2027-04 无可删明细：空跑并记录月份，不报错。
    let r6 = run_if_due(&store, "2027-04", &auto).unwrap();
    assert!(r6.ran);
    assert_eq!(r6.reason, CleanupReason::NoDetailData);
    assert_eq!(r6.deleted_day, None);
    assert_eq!(r6.deleted_sessions, 0);
    assert_eq!(r6.daily_rows_kept, 0);
    assert_eq!(r6.detail_days_remaining, 0);
    assert_eq!(
        store.meta_get(META_LAST_CLEANUP_MONTH).unwrap().as_deref(),
        Some("2027-04")
    );
    assert_eq!(store.count_daily_rows().unwrap(), 6);

    // 清理日志落盘。
    let log_text = std::fs::read_to_string(&log_path).unwrap();
    assert!(log_text.contains("cleanup month=2027-01"));
    assert!(log_text.contains("deleted_day=Some(\"2027-01-01\")"));
    assert!(log_text.contains("cleanup month=2027-02"));
    assert!(log_text.contains("cleanup month=2027-04"));
    store.end_run().unwrap();
}

#[test]
fn cleanup_on_empty_database_and_invalid_month() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("empty.db");
    let store = open(&db_path, &cfg(false, None));
    let auto = RetentionConfig::default();

    let err = run_if_due(&store, "2027-13", &auto).unwrap_err();
    assert!(matches!(err, StorageError::InvalidData(_)), "{err:?}");
    let err = run_if_due(&store, "2027-1", &auto).unwrap_err();
    assert!(matches!(err, StorageError::InvalidData(_)), "{err:?}");
    assert_eq!(store.meta_get(META_LAST_CLEANUP_MONTH).unwrap(), None);

    let r = run_if_due(&store, "2027-01", &auto).unwrap();
    assert!(r.ran);
    assert_eq!(r.reason, CleanupReason::NoDetailData);
    assert_eq!(r.deleted_day, None);
    assert_eq!(r.deleted_sessions, 0);
    assert_eq!(r.detail_days_remaining, 0);
    assert_eq!(
        store.meta_get(META_LAST_CLEANUP_MONTH).unwrap().as_deref(),
        Some("2027-01")
    );

    // 同月再次调用：只运行一次。
    let r2 = run_if_due(&store, "2027-01", &auto).unwrap();
    assert!(!r2.ran);
    assert_eq!(r2.reason, CleanupReason::AlreadyDoneThisMonth);
    store.end_run().unwrap();
}

#[test]
fn cleanup_deletes_only_one_day_even_with_many_days() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("many.db");
    let store = open(&db_path, &cfg(false, None));
    let mut segments = Vec::new();
    for d in 1..=10u32 {
        let day = format!("2027-01-{d:02}");
        segments.push(seg_switch("chrome.exe", 1000 + d as i64 * 10, 5, &day));
    }
    store.append_segments(&segments).unwrap();
    let auto = RetentionConfig::default();
    let r = run_if_due(&store, "2027-01", &auto).unwrap();
    assert_eq!(r.deleted_day.as_deref(), Some("2027-01-01"));
    assert_eq!(r.deleted_sessions, 1);
    assert_eq!(r.detail_days_remaining, 9);
    assert_eq!(store.count_daily_rows().unwrap(), 10);
    assert_eq!(store.count_detail_days().unwrap(), 9);
    store.end_run().unwrap();
}
