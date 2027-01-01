mod common;

use std::time::{Duration, Instant};

use common::{cfg, seg, seg_switch};
use tempfile::tempdir;

use apptime::domain::model::EndReason;
use apptime::storage::{StorageWriter, Store, WriterConfig};

fn new_writer(db_path: &std::path::Path, flush_interval_ms: u64) -> StorageWriter {
    let store = Store::open(db_path, &cfg(false, None)).unwrap();
    StorageWriter::new(
        store,
        WriterConfig {
            flush_interval_ms,
            ..Default::default()
        },
    )
}

#[test]
fn batch_threshold_30_flushes() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    let mut writer = new_writer(&db_path, 60_000);
    let t0 = Instant::now();
    for i in 0..29u32 {
        let out = writer
            .push_at(
                seg_switch("chrome.exe", 1000 + i as i64, 1, "2027-01-01"),
                t0 + Duration::from_millis(i as u64),
            )
            .unwrap();
        assert!(!out.flushed, "push #{i} should stay buffered");
    }
    assert_eq!(writer.pending_len(), 29);
    assert_eq!(writer.stats().flush_batches, 0);
    let out = writer
        .push_at(
            seg_switch("chrome.exe", 1029, 1, "2027-01-01"),
            t0 + Duration::from_millis(29),
        )
        .unwrap();
    assert!(out.flushed);
    assert_eq!(out.segments, 30);
    assert_eq!(out.batch_index, 1);
    assert_eq!(writer.pending_len(), 0);
    assert_eq!(writer.stats().pushed, 30);
    assert_eq!(writer.stats().flushed_segments, 30);
    assert_eq!(writer.stats().flush_batches, 1);
    assert_eq!(writer.stats().max_batch_segments, 30);
    assert_eq!(writer.store().count_sessions().unwrap(), 30);
    assert_eq!(
        writer.store().total_duration_for_day("2027-01-01").unwrap(),
        30
    );
    assert!(writer.store().verify_day("2027-01-01").unwrap().ok);
    writer.shutdown().unwrap();
}

#[test]
fn time_based_flush_500ms_and_2s() {
    for flush_ms in [500u64, 2000u64] {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("data.db");
        let mut writer = new_writer(&db_path, flush_ms);
        let t0 = Instant::now();
        let out = writer
            .push_at(seg_switch("app.exe", 100, 1, "2027-01-01"), t0)
            .unwrap();
        assert!(!out.flushed);

        let just_before = t0 + Duration::from_millis(flush_ms - 1);
        let out = writer.maybe_flush_at(just_before).unwrap();
        assert!(!out.flushed, "flush_ms={flush_ms}: should not flush early");

        let at_interval = t0 + Duration::from_millis(flush_ms);
        let out = writer.maybe_flush_at(at_interval).unwrap();
        assert!(out.flushed, "flush_ms={flush_ms}: time-based flush due");
        assert_eq!(out.segments, 1);
        assert_eq!(out.batch_index, 1);
        assert_eq!(writer.pending_len(), 0);

        // 第二次时间窗：从上次成功提交起算。
        let out = writer
            .push_at(
                seg_switch("app.exe", 101, 1, "2027-01-01"),
                t0 + Duration::from_millis(flush_ms + 100),
            )
            .unwrap();
        assert!(!out.flushed);
        let out = writer
            .maybe_flush_at(t0 + Duration::from_millis(flush_ms * 2 - 1))
            .unwrap();
        assert!(!out.flushed);
        let out = writer
            .maybe_flush_at(t0 + Duration::from_millis(flush_ms * 2))
            .unwrap();
        assert!(out.flushed);
        assert_eq!(out.batch_index, 2);
        assert_eq!(writer.store().count_sessions().unwrap(), 2);
        assert!(writer.store().verify_day("2027-01-01").unwrap().ok);
        writer.shutdown().unwrap();
    }
}

#[test]
fn critical_reasons_flush_immediately() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    let mut writer = new_writer(&db_path, 60_000);
    let t0 = Instant::now();

    // 非关键原因：继续缓冲。
    for (i, reason) in [
        EndReason::Switch,
        EndReason::DayBoundary,
        EndReason::UnknownGap,
    ]
    .into_iter()
    .enumerate()
    {
        let out = writer
            .push_at(
                seg("app.exe", 100 + i as i64, 1, "2027-01-01", reason),
                t0 + Duration::from_millis(i as u64),
            )
            .unwrap();
        assert!(!out.flushed, "{reason:?} should not force flush");
    }
    assert_eq!(writer.pending_len(), 3);

    // 关键原因：立即提交包括之前缓冲的全部片段。
    let out = writer
        .push_at(
            seg("app.exe", 200, 1, "2027-01-01", EndReason::Lock),
            t0 + Duration::from_millis(10),
        )
        .unwrap();
    assert!(out.flushed);
    assert_eq!(out.segments, 4);
    assert_eq!(writer.pending_len(), 0);

    for (i, reason) in [
        EndReason::Idle,
        EndReason::Suspend,
        EndReason::Pause,
        EndReason::Exit,
    ]
    .into_iter()
    .enumerate()
    {
        let out = writer
            .push_at(
                seg("app.exe", 300 + i as i64, 1, "2027-01-01", reason),
                t0 + Duration::from_millis(20 + i as u64),
            )
            .unwrap();
        assert!(out.flushed, "{reason:?} must flush immediately");
        assert_eq!(out.segments, 1);
        assert_eq!(writer.pending_len(), 0);
    }
    assert_eq!(writer.store().count_sessions().unwrap(), 8);
    writer.shutdown().unwrap();
}

#[test]
fn buffer_hard_caps_500_entries_and_5_minutes() {
    // 500 条硬上限（即使 batch_threshold 配得很大）。
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    let store = Store::open(&db_path, &cfg(false, None)).unwrap();
    let mut writer = StorageWriter::new(
        store,
        WriterConfig {
            flush_interval_ms: 10_000_000,
            batch_threshold: 10_000,
            max_buffered: 500,
            max_buffer_age_ms: 300_000,
            retry_backoff_ms: 1000,
        },
    );
    let t0 = Instant::now();
    for i in 0..499u32 {
        let out = writer
            .push_at(seg_switch("cap.exe", 100 + i as i64, 1, "2027-01-01"), t0)
            .unwrap();
        assert!(!out.flushed);
    }
    let out = writer
        .push_at(seg_switch("cap.exe", 599, 1, "2027-01-01"), t0)
        .unwrap();
    assert!(out.flushed);
    assert_eq!(out.segments, 500);
    assert_eq!(writer.pending_len(), 0);
    writer.shutdown().unwrap();

    // 5 分钟最老缓冲强制刷。
    let db_path2 = dir.path().join("age.db");
    let store2 = Store::open(&db_path2, &cfg(false, None)).unwrap();
    let mut writer2 = StorageWriter::new(
        store2,
        WriterConfig {
            flush_interval_ms: 10_000_000,
            batch_threshold: 10_000,
            max_buffered: 10_000,
            max_buffer_age_ms: 300_000,
            retry_backoff_ms: 1000,
        },
    );
    let t0 = Instant::now();
    writer2
        .push_at(seg_switch("age.exe", 100, 1, "2027-01-01"), t0)
        .unwrap();
    let out = writer2
        .maybe_flush_at(t0 + Duration::from_millis(299_999))
        .unwrap();
    assert!(!out.flushed);
    let out = writer2
        .maybe_flush_at(t0 + Duration::from_millis(300_000))
        .unwrap();
    assert!(out.flushed);
    assert_eq!(out.segments, 1);
    writer2.shutdown().unwrap();
}

#[test]
fn failed_flush_keeps_buffer_and_retries_with_backoff() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    let store = Store::open(&db_path, &cfg(false, None)).unwrap();
    // 让包含 duration_s=42 的片段插入失败。
    let raw = rusqlite::Connection::open(&db_path).unwrap();
    raw.execute_batch(
        "CREATE TRIGGER fail_42 BEFORE INSERT ON usage_session
         WHEN NEW.duration_s = 42
         BEGIN SELECT RAISE(ABORT, 'disk full simulation'); END;",
    )
    .unwrap();
    drop(raw);

    let mut writer = StorageWriter::new(
        store,
        WriterConfig {
            flush_interval_ms: 500,
            retry_backoff_ms: 1000,
            ..Default::default()
        },
    );
    let t0 = Instant::now();
    writer
        .push_at(seg_switch("retry.exe", 100, 42, "2027-01-01"), t0)
        .unwrap();
    let err = writer.flush_at(t0 + Duration::from_millis(10)).unwrap_err();
    assert!(err.to_string().contains("disk full simulation"), "{err}");
    assert_eq!(writer.pending_len(), 1, "buffer restored on failure");
    assert_eq!(writer.stats().failed_flushes, 1);
    assert_eq!(writer.stats().flush_batches, 0);
    assert_eq!(writer.store().count_sessions().unwrap(), 0);

    // 退避窗口内 no-op，不重复尝试。
    let out = writer
        .maybe_flush_at(t0 + Duration::from_millis(500))
        .unwrap();
    assert!(!out.flushed);
    assert_eq!(writer.stats().failed_flushes, 1);

    // 移除故障源，退避结束后重试成功。
    let raw = rusqlite::Connection::open(&db_path).unwrap();
    raw.execute_batch("DROP TRIGGER fail_42").unwrap();
    drop(raw);
    let out = writer
        .maybe_flush_at(t0 + Duration::from_millis(1010))
        .unwrap();
    assert!(out.flushed);
    assert_eq!(out.segments, 1);
    assert_eq!(writer.stats().failed_flushes, 1);
    assert_eq!(writer.stats().flush_batches, 1);
    assert_eq!(writer.store().count_sessions().unwrap(), 1);
    assert!(writer.store().verify_day("2027-01-01").unwrap().ok);
    writer.shutdown().unwrap();
}

#[test]
fn shutdown_flushes_pending_and_clears_run_marker() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    let mut writer = new_writer(&db_path, 60_000);
    let t0 = Instant::now();
    writer
        .push_at(seg_switch("a.exe", 100, 1, "2027-01-01"), t0)
        .unwrap();
    writer
        .push_at(seg_switch("b.exe", 101, 2, "2027-01-01"), t0)
        .unwrap();
    assert_eq!(writer.pending_len(), 2);
    assert!(writer.store().has_run_marker().unwrap());

    let out = writer.shutdown().unwrap();
    assert!(out.flushed);
    assert_eq!(out.segments, 2);
    assert_eq!(writer.pending_len(), 0);
    assert!(!writer.store().has_run_marker().unwrap());
    assert_eq!(writer.store().count_sessions().unwrap(), 2);
    assert!(writer.store().verify_day("2027-01-01").unwrap().ok);

    // 正常关闭后重新打开不应报告异常退出。
    let reopened = Store::open(&db_path, &cfg(false, None)).unwrap();
    assert!(reopened.recovery_report().is_none());
    let mut writer2 = StorageWriter::new(reopened, WriterConfig::default());
    let out = writer2.shutdown().unwrap();
    assert!(!out.flushed, "empty buffer shutdown is a no-op flush");
    assert!(!writer2.store().has_run_marker().unwrap());
}

#[test]
fn failed_shutdown_leaves_run_marker_for_recovery() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    let mut writer = new_writer(&db_path, 60_000);
    let raw = rusqlite::Connection::open(&db_path).unwrap();
    raw.execute_batch(
        "CREATE TRIGGER fail_shutdown BEFORE INSERT ON usage_session
         WHEN NEW.duration_s = 99
         BEGIN SELECT RAISE(ABORT, 'shutdown failure'); END;",
    )
    .unwrap();
    drop(raw);
    writer
        .push_at(seg_switch("x.exe", 100, 99, "2027-01-01"), Instant::now())
        .unwrap();
    assert!(writer.shutdown().is_err());
    assert!(writer.store().has_run_marker().unwrap());
    assert_eq!(writer.pending_len(), 1);

    // 模拟崩溃后重开：报异常退出，且无半写数据。
    drop(writer);
    let reopened = Store::open(&db_path, &cfg(false, None)).unwrap();
    assert!(reopened.recovery_report().is_some());
    assert_eq!(reopened.count_sessions().unwrap(), 0);
    assert!(reopened.verify_day("2027-01-01").unwrap().ok);
    reopened.end_run().unwrap();
}
