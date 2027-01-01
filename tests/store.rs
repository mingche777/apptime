mod common;

use common::{cfg, open, seg_switch};
use rusqlite::Connection;
use tempfile::tempdir;

use apptime::domain::model::{EndReason, ProcessGroupKind};
use apptime::storage::db;
use apptime::storage::repo::{
    META_CLEANED_DAYS, META_CRASH_COUNT, META_INSTALL_ID, META_LAST_FLUSH_AT,
    META_LAST_RECOVERY_AT, META_RUN_MARKER,
};
use apptime::storage::{ProcessInput, ProcessMeta, StorageError};

fn list_columns(conn: &Connection, table: &str) -> Vec<String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .unwrap();
    stmt.query_map([], |r| r.get::<_, String>(1))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

fn table_names(conn: &Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap();
    stmt.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

fn index_names(conn: &Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='index' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap();
    stmt.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

#[test]
fn schema_pragmas_and_migration_are_idempotent() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    let config = cfg(false, None);

    // 直接检查连接 PRAGMA（方案 4.1）。
    let conn = db::open_connection(&db_path, 5000).unwrap();
    db::migrate(&conn).unwrap();
    let journal: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(journal.to_lowercase(), "wal");
    let sync: i64 = conn
        .query_row("PRAGMA synchronous", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sync, 1, "synchronous=NORMAL");
    let cache: i64 = conn
        .query_row("PRAGMA cache_size", [], |r| r.get(0))
        .unwrap();
    assert_eq!(cache, -2000);
    let temp_store: i64 = conn
        .query_row("PRAGMA temp_store", [], |r| r.get(0))
        .unwrap();
    assert_eq!(temp_store, 2, "temp_store=MEMORY");
    let mmap: i64 = conn
        .query_row("PRAGMA mmap_size", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mmap, 0);
    let fk: i64 = conn
        .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
        .unwrap();
    assert_eq!(fk, 1);
    let user_version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(user_version, 1);

    // 与方案 4.2 表结构一致。
    assert_eq!(
        table_names(&conn),
        vec!["daily_process_stat", "meta", "process", "usage_session"]
    );
    assert_eq!(
        list_columns(&conn, "process"),
        vec![
            "id",
            "name",
            "group_kind",
            "group_label",
            "display_name",
            "image_path",
            "icon_path",
            "first_seen_at",
            "last_seen_at",
            "hidden"
        ]
    );
    assert_eq!(
        list_columns(&conn, "usage_session"),
        vec![
            "id",
            "process_id",
            "started_at",
            "ended_at",
            "duration_s",
            "day",
            "end_reason",
            "created_at"
        ]
    );
    assert_eq!(
        list_columns(&conn, "daily_process_stat"),
        vec![
            "day",
            "process_id",
            "duration_s",
            "session_cnt",
            "updated_at"
        ]
    );
    assert_eq!(list_columns(&conn, "meta"), vec!["k", "v"]);
    let indexes = index_names(&conn);
    assert!(indexes.contains(&"idx_session_day_process".to_string()));
    assert!(indexes.contains(&"idx_session_started".to_string()));

    // 隐私边界：无窗口标题/URL/域名列，无 PID/CPU/内存列。
    for table in table_names(&conn) {
        for col in list_columns(&conn, &table) {
            let lower = col.to_lowercase();
            for forbidden in ["title", "url", "host", "domain", "window", "cpu", "mem"] {
                assert!(!lower.contains(forbidden), "forbidden column {table}.{col}");
            }
        }
    }

    // image_path 列默认 NULL。
    conn.execute(
        "INSERT INTO process(name, group_kind, display_name, first_seen_at, last_seen_at)
         VALUES ('raw.exe', 'background', 'raw.exe', 100, 100)",
        [],
    )
    .unwrap();
    let image_path: Option<String> = conn
        .query_row(
            "SELECT image_path FROM process WHERE name = 'raw.exe'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(image_path, None);
    let hidden: i64 = conn
        .query_row(
            "SELECT hidden FROM process WHERE name = 'raw.exe'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(hidden, 0);
    drop(conn);

    // 再次迁移幂等；install_id 持久；user_version 保持 1。
    db::migrate(&db::open_connection(&db_path, 5000).unwrap()).unwrap();
    let store = open(&db_path, &config);
    let name = ProcessMeta::from_name("raw.exe");
    let first_seen_before: i64 = store
        .get_process_by_name("raw.exe")
        .unwrap()
        .unwrap()
        .first_seen_at;
    assert_eq!(first_seen_before, 100);
    let install_id = store.install_id().unwrap();
    assert_eq!(install_id.len(), 36);
    assert_eq!(
        store.meta_get("schema_version").unwrap().as_deref(),
        Some("1")
    );
    store.end_run().unwrap();

    let store2 = open(&db_path, &config);
    assert_eq!(store2.install_id().unwrap(), install_id);
    assert!(store2.recovery_report().is_none());
    store2.end_run().unwrap();
    let _ = name;
}

#[test]
fn process_upsert_defaults_and_image_path_privacy() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    let config = cfg(false, None);
    let store = open(&db_path, &config);

    let a = seg_switch("Chrome.EXE", 1_000, 10, "2027-01-01");
    let b = seg_switch("chrome.exe", 1_010, 5, "2027-01-01");
    let stats = store.append_segments(&[a, b]).unwrap();
    assert_eq!(stats.segments, 2);
    assert_eq!(stats.processes_touched, 1, "case-insensitive merge");
    assert_eq!(store.count_processes().unwrap(), 1);

    let row = store.get_process_by_name("chrome.exe").unwrap().unwrap();
    assert_eq!(row.name, "Chrome.EXE", "first-seen casing kept");
    assert_eq!(row.group_kind, "app");
    assert_eq!(row.group_label.as_deref(), Some("Google Chrome"));
    assert_eq!(row.display_name.as_deref(), Some("Google Chrome"));
    assert_eq!(
        row.image_path, None,
        "image_path 默认 NULL / 隐私关闭不写入"
    );
    assert_eq!(row.first_seen_at, 1_000);
    assert_eq!(row.last_seen_at, 1_015);
    assert!(!row.hidden);

    // 显式 upsert 带路径：store_process_path=false 时路径不得落盘；元数据可更新、first_seen 保留、last_seen 取最大。
    let input = ProcessInput {
        name: "CHROME.exe".to_string(),
        group_kind: ProcessGroupKind::App,
        group_label: Some("Google Chrome".to_string()),
        display_name: "Chrome Custom".to_string(),
        image_path: Some("C:\\Program Files\\Chrome\\chrome.exe".to_string()),
        icon_path: Some("icons/chrome.png".to_string()),
        hidden: true,
        seen_at: 2_000,
    };
    let id = store.upsert_process(&input).unwrap();
    let row = store.get_process_by_name("chrome.exe").unwrap().unwrap();
    assert_eq!(row.id, id);
    assert_eq!(row.name, "Chrome.EXE");
    assert_eq!(row.display_name.as_deref(), Some("Chrome Custom"));
    assert_eq!(
        row.image_path, None,
        "store_process_path=false 必须保持 NULL"
    );
    assert_eq!(row.icon_path.as_deref(), Some("icons/chrome.png"));
    assert!(row.hidden);
    assert_eq!(row.first_seen_at, 1_000);
    assert_eq!(row.last_seen_at, 2_000);

    // 新批次不会覆盖显式元数据；last_seen 只增不减。
    store
        .append_segments(&[seg_switch("chrome.exe", 1_500, 20, "2027-01-01")])
        .unwrap();
    let row = store.get_process_by_name("chrome.exe").unwrap().unwrap();
    assert_eq!(row.display_name.as_deref(), Some("Chrome Custom"));
    assert!(row.hidden);
    assert_eq!(row.last_seen_at, 2_000, "max last_seen preserved");
    store.end_run().unwrap();

    // store_process_path=true 时路径落盘；追加片段不覆盖已有元数据。
    let db_path2 = dir.path().join("path.db");
    let store2 = open(&db_path2, &cfg(true, None));
    store2.upsert_process(&input).unwrap();
    let row = store2.get_process_by_name("chrome.exe").unwrap().unwrap();
    assert_eq!(
        row.image_path.as_deref(),
        Some("C:\\Program Files\\Chrome\\chrome.exe")
    );
    store2
        .append_segments(&[seg_switch("chrome.exe", 3_000, 5, "2027-01-01")])
        .unwrap();
    let row = store2.get_process_by_name("chrome.exe").unwrap().unwrap();
    assert_eq!(
        row.image_path.as_deref(),
        Some("C:\\Program Files\\Chrome\\chrome.exe")
    );
    assert_eq!(row.last_seen_at, 3_005);
    store2.end_run().unwrap();
}

#[test]
fn append_aggregates_queries_and_verify() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    let store = open(&db_path, &cfg(false, None));

    let day1 = "2027-01-01";
    let day2 = "2027-01-02";
    let segments = vec![
        seg_switch("chrome.exe", 100, 10, day1),
        seg_switch("notepad.exe", 110, 4, day1),
        seg_switch("chrome.exe", 200, 5, day1),
        seg_switch("chrome.exe", 300, 7, day1),
        seg_switch("notepad.exe", 400, 6, day1),
        seg_switch("chrome.exe", 900, 9, day2),
    ];
    let stats = store.append_segments_at(&segments, 1_234).unwrap();
    assert_eq!(stats.segments, 6);
    assert_eq!(stats.sessions_inserted, 6);
    assert_eq!(stats.processes_touched, 2);
    assert_eq!(
        store.meta_get(META_LAST_FLUSH_AT).unwrap().as_deref(),
        Some("1234")
    );

    let daily = store.daily_stats(day1).unwrap();
    assert_eq!(daily.len(), 2);
    assert_eq!(daily[0].process_name, "chrome.exe");
    assert_eq!(daily[0].duration_s, 22);
    assert_eq!(daily[0].session_cnt, 3);
    assert_eq!(daily[0].group_kind, "app");
    assert_eq!(daily[1].process_name, "notepad.exe");
    assert_eq!(daily[1].duration_s, 10);
    assert_eq!(daily[1].session_cnt, 2);
    assert_eq!(store.total_duration_for_day(day1).unwrap(), 32);
    assert_eq!(store.total_duration_for_day(day2).unwrap(), 9);

    let detail = store.sessions_for_day(day1).unwrap();
    assert_eq!(detail.len(), 5);
    assert_eq!(detail[0].started_at, 100);
    assert_eq!(detail[4].started_at, 400);
    assert_eq!(detail[0].process_name, "chrome.exe");
    assert_eq!(detail[0].image_path, None);

    // 进程过滤不区分大小写；范围查询。
    let only_chrome = store
        .sessions_filtered(Some(day1), Some(day2), Some("CHROME.EXE"))
        .unwrap();
    assert_eq!(only_chrome.len(), 4);
    let range = store.daily_stats_filtered(Some(day2), Some(day2)).unwrap();
    assert_eq!(range.len(), 1);
    assert_eq!(range[0].day, day2);
    assert_eq!(store.detail_days().unwrap(), vec![day1, day2]);
    assert_eq!(store.all_days().unwrap(), vec![day1, day2]);
    assert_eq!(store.oldest_detail_day().unwrap().as_deref(), Some(day1));

    // 重算校验通过。
    let v1 = store.verify_day(day1).unwrap();
    assert!(v1.ok, "{v1:?}");
    assert!(!v1.detail_cleaned);
    assert_eq!(v1.detail_duration_s, 32);
    assert_eq!(v1.detail_session_cnt, 5);
    assert_eq!(v1.daily_duration_s, 32);
    assert_eq!(v1.daily_session_cnt, 5);
    assert_eq!(v1.daily_row_count, 2);
    assert!(v1.mismatches.is_empty());
    assert!(store.verify_all_days().unwrap().iter().all(|r| r.ok));

    // 直接篡改日汇总：duration 不一致。
    let conn = Connection::open(&db_path).unwrap();
    let chrome_id: i64 = conn
        .query_row("SELECT id FROM process WHERE name='chrome.exe'", [], |r| {
            r.get(0)
        })
        .unwrap();
    conn.execute(
        "UPDATE daily_process_stat SET duration_s = duration_s + 1 WHERE day=?1 AND process_id=?2",
        rusqlite::params![day1, chrome_id],
    )
    .unwrap();
    let bad = store.verify_day(day1).unwrap();
    assert!(!bad.ok);
    assert_eq!(bad.mismatches.len(), 1);
    assert_eq!(bad.mismatches[0].kind, "duration_mismatch");
    assert_eq!(bad.mismatches[0].process_name, "chrome.exe");
    assert_eq!(bad.mismatches[0].detail_duration_s, 22);
    assert_eq!(bad.mismatches[0].daily_duration_s, 23);

    // 恢复时长、篡改 session_cnt → count_mismatch。
    conn.execute(
        "UPDATE daily_process_stat SET duration_s = duration_s - 1, session_cnt = session_cnt + 1 WHERE day=?1 AND process_id=?2",
        rusqlite::params![day1, chrome_id],
    )
    .unwrap();
    let bad = store.verify_day(day1).unwrap();
    assert!(!bad.ok);
    assert_eq!(bad.mismatches[0].kind, "count_mismatch");

    // 删除明细行 → 汇总仍多于明细（duration_mismatch）。
    conn.execute(
        "UPDATE daily_process_stat SET session_cnt = session_cnt - 1 WHERE day=?1 AND process_id=?2",
        rusqlite::params![day1, chrome_id],
    )
    .unwrap();
    conn.execute(
        "DELETE FROM usage_session WHERE id = (SELECT MAX(id) FROM usage_session WHERE process_id=?1 AND day=?2)",
        rusqlite::params![chrome_id, day1],
    )
    .unwrap();
    let bad = store.verify_day(day1).unwrap();
    assert!(!bad.ok);
    assert_eq!(bad.mismatches[0].kind, "duration_mismatch");

    // 删除 notepad 日汇总行 → missing_in_daily。
    let notepad_id: i64 = conn
        .query_row("SELECT id FROM process WHERE name='notepad.exe'", [], |r| {
            r.get(0)
        })
        .unwrap();
    conn.execute(
        "DELETE FROM daily_process_stat WHERE day=?1 AND process_id=?2",
        rusqlite::params![day1, notepad_id],
    )
    .unwrap();
    let bad = store.verify_day(day1).unwrap();
    assert!(bad
        .mismatches
        .iter()
        .any(|m| m.kind == "missing_in_daily" && m.process_name == "notepad.exe"));

    // 日汇总孤儿行 → missing_in_detail（LEFT JOIN 也要能识别）。
    conn.execute(
        "INSERT INTO daily_process_stat(day, process_id, duration_s, session_cnt, updated_at)
         VALUES (?1, 99999, 3, 1, 0)",
        rusqlite::params![day1],
    )
    .unwrap();
    let bad = store.verify_day(day1).unwrap();
    let orphan = bad
        .mismatches
        .iter()
        .find(|m| m.process_id == 99999)
        .expect("orphan daily row must be detected");
    assert_eq!(orphan.kind, "missing_in_detail");
    assert_eq!(orphan.process_name, "[process_id 99999]");
    store.end_run().unwrap();
}

#[test]
fn append_is_atomic_on_mid_batch_failure_and_validates_input() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    let store = open(&db_path, &cfg(false, None));

    // 注入触发器：第 2 条片段（duration_s=777）失败 → 整批回滚。
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER fail_second BEFORE INSERT ON usage_session
         WHEN NEW.duration_s = 777
         BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
    )
    .unwrap();
    let good = seg_switch("good.exe", 100, 10, "2027-01-01");
    let bad = seg_switch("bad.exe", 110, 777, "2027-01-01");
    let result = store.append_segments_at(&[good, bad], 999);
    assert!(result.is_err(), "injected failure must fail the batch");
    assert_eq!(
        store.count_processes().unwrap(),
        0,
        "process insert rolled back"
    );
    assert_eq!(
        store.count_sessions().unwrap(),
        0,
        "session insert rolled back"
    );
    assert_eq!(
        store.count_daily_rows().unwrap(),
        0,
        "daily upsert rolled back"
    );
    assert_eq!(store.meta_get(META_LAST_FLUSH_AT).unwrap(), None);

    conn.execute_batch("DROP TRIGGER fail_second").unwrap();

    // 参数校验失败：整批不落库。
    let invalid_cases = vec![
        seg_switch("", 1, 1, "2027-01-01"),
        seg_switch("x.exe", 1, 0, "2027-01-01"),
        apptime::domain::model::UsageSegment {
            process_name: "x.exe".to_string(),
            started_at: 10,
            ended_at: 14,
            duration_s: 3,
            day: "2027-01-01".to_string(),
            end_reason: EndReason::Switch,
        },
        seg_switch("x.exe", 1, 1, "2027/01/01"),
        seg_switch("x.exe", 1, 1, "2027-13-01"),
    ];
    for bad_seg in invalid_cases {
        let err = store
            .append_segments_at(&[seg_switch("ok.exe", 1, 1, "2027-01-01"), bad_seg], 999)
            .unwrap_err();
        assert!(matches!(err, StorageError::InvalidSegment(_)), "{err:?}");
    }
    assert_eq!(store.count_sessions().unwrap(), 0);

    // 空批次：不开启写入、不更新 last_flush_at。
    let stats = store.append_segments_at(&[], 999).unwrap();
    assert_eq!(stats.segments, 0);
    assert_eq!(store.meta_get(META_LAST_FLUSH_AT).unwrap(), None);

    // 合法批次在移除触发器后成功。
    store
        .append_segments_at(&[seg_switch("good.exe", 100, 10, "2027-01-01")], 1000)
        .unwrap();
    assert_eq!(store.count_sessions().unwrap(), 1);
    assert_eq!(
        store.meta_get(META_LAST_FLUSH_AT).unwrap().as_deref(),
        Some("1000")
    );
    assert!(store.verify_day("2027-01-01").unwrap().ok);
    store.end_run().unwrap();
}

#[test]
fn crash_recovery_detects_unclean_exit_and_never_fabricates_duration() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    let log_path = dir.path().join("logs").join("apptime.log");
    let config = cfg(false, Some(log_path.clone()));

    // 正常启动 → 写入一条已提交片段 → 不调用 end_run（模拟崩溃）直接丢弃连接。
    let store = open(&db_path, &config);
    assert!(store.recovery_report().is_none());
    assert!(store.has_run_marker().unwrap());
    store
        .append_segments_at(&[seg_switch("chrome.exe", 100, 10, "2027-01-01")], 500)
        .unwrap();
    let marker_before = store.meta_get(META_RUN_MARKER).unwrap().unwrap();
    drop(store);

    // 重启：检测到异常退出；浪费窗口上界 = now - last_flush_at；不新增任何时长/行。
    let reopened = open(&db_path, &config);
    let report = reopened
        .recovery_report()
        .expect("run_marker left behind must be detected")
        .clone();
    assert_eq!(report.previous_marker, marker_before);
    assert!(report.previous_run_started_at.is_some());
    assert_eq!(report.last_flush_at, Some(500));
    assert_eq!(report.crash_count, 1);
    assert!(report.lost_window_upper_bound_s.unwrap() >= 0);
    assert_eq!(reopened.count_sessions().unwrap(), 1, "no fabricated rows");
    assert!(reopened.verify_day("2027-01-01").unwrap().ok);
    assert_eq!(
        reopened.meta_get(META_CRASH_COUNT).unwrap().as_deref(),
        Some("1")
    );
    assert!(reopened.meta_get(META_LAST_RECOVERY_AT).unwrap().is_some());
    let log_text = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        log_text.contains("abnormal exit detected"),
        "recovery must be logged: {log_text}"
    );
    assert!(log_text.contains(marker_before.as_str()));
    reopened.end_run().unwrap();

    // 正常重启：不再报告异常，crash_count 保留。
    let clean = open(&db_path, &config);
    assert!(clean.recovery_report().is_none());
    assert_eq!(
        clean.meta_get(META_CRASH_COUNT).unwrap().as_deref(),
        Some("1")
    );
    assert!(clean.has_run_marker().unwrap());
    clean.end_run().unwrap();
    assert!(!clean.has_run_marker().unwrap());

    // 没有 last_flush_at 的首次崩溃：报告 None，不伪造数据。
    let db_path2 = dir.path().join("data2.db");
    let crashed_early = open(&db_path2, &config);
    drop(crashed_early);
    let recovered_early = open(&db_path2, &config);
    let report = recovered_early.recovery_report().unwrap();
    assert_eq!(report.last_flush_at, None);
    assert_eq!(report.lost_window_upper_bound_s, None);
    assert_eq!(report.crash_count, 1);
    assert_eq!(recovered_early.count_sessions().unwrap(), 0);
    recovered_early.end_run().unwrap();
}

#[test]
fn clear_all_deletes_files_and_rebuilds_schema() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    let config = cfg(false, None);
    let mut store = open(&db_path, &config);
    store
        .append_segments(&[seg_switch("chrome.exe", 100, 10, "2027-01-01")])
        .unwrap();
    let old_id = store.install_id().unwrap();
    assert!(db_path.exists());

    store.clear_all().unwrap();
    assert!(db_path.exists());
    assert_eq!(store.count_processes().unwrap(), 0);
    assert_eq!(store.count_sessions().unwrap(), 0);
    assert_eq!(store.count_daily_rows().unwrap(), 0);
    assert!(store.all_days().unwrap().is_empty());
    let new_id = store.install_id().unwrap();
    assert_ne!(old_id, new_id, "recreated DB gets fresh install_id");
    assert_eq!(
        store.meta_get("schema_version").unwrap().as_deref(),
        Some("1")
    );
    assert!(
        store.meta_get(META_RUN_MARKER).unwrap().is_some(),
        "track_run store begins a fresh run after clear"
    );

    // 清空后照常写入并校验。
    store
        .append_segments(&[seg_switch("notepad.exe", 200, 4, "2027-01-02")])
        .unwrap();
    assert_eq!(store.count_sessions().unwrap(), 1);
    assert!(store.verify_day("2027-01-02").unwrap().ok);
    store.end_run().unwrap();

    // 重新打开无异常退出。
    let reopened = open(&db_path, &config);
    assert!(reopened.recovery_report().is_none());
    reopened.end_run().unwrap();
}

#[test]
fn errors_for_missing_db_and_invalid_day() {
    let dir = tempdir().unwrap();
    let missing = dir.path().join("missing.db");
    let err = match apptime::storage::Store::open_existing(&missing, &cfg(false, None)) {
        Ok(_) => panic!("missing db must fail"),
        Err(e) => e,
    };
    assert!(matches!(err, StorageError::NotFound(_)), "{err:?}");

    let db_path = dir.path().join("data.db");
    let store = open(&db_path, &cfg(false, None));
    let err = store.verify_day("2027-13-01").unwrap_err();
    assert!(matches!(err, StorageError::InvalidData(_)), "{err:?}");
    let err = store
        .upsert_process(&ProcessInput {
            name: "   ".to_string(),
            group_kind: ProcessGroupKind::App,
            group_label: None,
            display_name: "x".to_string(),
            image_path: None,
            icon_path: None,
            hidden: false,
            seen_at: 1,
        })
        .unwrap_err();
    assert!(matches!(err, StorageError::InvalidData(_)), "{err:?}");
    store.end_run().unwrap();
}

#[test]
fn meta_helpers_and_cleaned_days_roundtrip() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    let store = open(&db_path, &cfg(false, None));
    store.meta_set("custom_k", "custom_v").unwrap();
    assert_eq!(
        store.meta_get("custom_k").unwrap().as_deref(),
        Some("custom_v")
    );
    store
        .meta_set(META_CLEANED_DAYS, "2027-01-01, 2027-01-02")
        .unwrap();
    assert_eq!(
        store.cleaned_days().unwrap(),
        vec!["2027-01-01".to_string(), "2027-01-02".to_string()]
    );
    store.meta_delete("custom_k").unwrap();
    assert_eq!(store.meta_get("custom_k").unwrap(), None);
    assert!(store.meta_get_i64(META_INSTALL_ID).unwrap().is_none());
    assert!(store
        .meta_all()
        .unwrap()
        .iter()
        .any(|(k, _)| k == "install_id"));
    store.end_run().unwrap();
}
