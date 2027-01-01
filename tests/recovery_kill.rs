#![cfg(windows)]

mod common;

use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use common::{cfg, open_existing};
use tempfile::tempdir;

use apptime::storage::Store;

fn cli_bin() -> &'static str {
    env!("CARGO_BIN_EXE_apptime-cli")
}

struct KillGuard {
    child: Option<Child>,
}

impl KillGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn kill(&mut self) {
        if let Some(mut c) = self.child.take() {
            let pid = c.id().to_string();
            let _ = Command::new("taskkill")
                .args(["/F", "/PID", &pid])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = c.wait();
        }
    }
}

impl Drop for KillGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

fn wait_for_log(path: &Path, needle: &str, timeout: Duration) -> String {
    let start = Instant::now();
    loop {
        if let Ok(text) = fs::read_to_string(path) {
            if text.contains(needle) {
                return text;
            }
        }
        if start.elapsed() > timeout {
            let content = fs::read_to_string(path).unwrap_or_default();
            panic!(
                "timeout waiting for '{needle}' in {}; content:\n{content}",
                path.display()
            );
        }
        thread::sleep(Duration::from_millis(15));
    }
}

fn parse_kv(line: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for part in line.split_whitespace() {
        if let Some((k, v)) = part.split_once('=') {
            map.insert(k.to_string(), v.to_string());
        } else if !part.is_empty() {
            map.insert(part.to_string(), "1".to_string());
        }
    }
    map
}

#[derive(Debug)]
struct SimTrial {
    generated: u64,
    committed: u64,
    last_flush_upto: u64,
    lost: u64,
}

fn run_simulate_kill_trial(
    flush_ms: u64,
    segment_interval_ms: u64,
    kill_delay_after_first_flush: Duration,
) -> SimTrial {
    let dir = tempdir().unwrap();
    let db = dir.path().join("sim.db");
    let log = dir.path().join("sim.log");
    let db_s = db.to_string_lossy().to_string();
    let log_s = log.to_string_lossy().to_string();

    let child = Command::new(cli_bin())
        .args([
            "simulate",
            "--db",
            &db_s,
            "--log",
            &log_s,
            "--flush-interval-ms",
            &flush_ms.to_string(),
            "--flush-tick-ms",
            "50",
            "--segment-interval-ms",
            &segment_interval_ms.to_string(),
            "--duration-ms",
            "60000",
            "--process",
            "SimApp.exe",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn simulate");
    let mut guard = KillGuard::new(child);

    // 等待首次 FLUSH（保证至少有一批已提交），随后再等指定时间强杀。
    wait_for_log(&log, "FLUSH", Duration::from_secs(20));
    thread::sleep(kill_delay_after_first_flush);
    guard.kill();

    let content = fs::read_to_string(&log).unwrap();
    let mut generated = 0u64;
    let mut last_flush_upto = 0u64;
    let mut base_ts = 0i64;
    let mut seg_s = 1i64;
    for line in content.lines() {
        let kv = parse_kv(line);
        if line.starts_with("BASE ") {
            base_ts = kv["ts"].parse().unwrap();
            seg_s = kv["seg_s"].parse().unwrap();
        } else if line.starts_with("GEN ") {
            let seq: u64 = kv["seq"].parse().unwrap();
            generated = generated.max(seq);
        } else if line.starts_with("FLUSH ") {
            last_flush_upto = kv["upto_seq"].parse().unwrap();
        }
    }
    assert!(generated > 0, "no GEN lines in log:\n{content}");
    assert!(last_flush_upto > 0, "no FLUSH lines in log:\n{content}");

    // 校验持久化结果：已提交片段 == 最后一次 FLUSH 的 upto_seq，前缀连续、无重复、无半写。
    let committed = {
        let store = open_existing(&db);
        let sessions = store
            .sessions_filtered(None, None, Some("SimApp.exe"))
            .unwrap();
        let committed = sessions.len() as u64;
        assert_eq!(
            committed, last_flush_upto,
            "DB rows must equal last flushed batch boundary\nlog:\n{content}"
        );
        assert!(committed <= generated);
        for (i, s) in sessions.iter().enumerate() {
            let expected_start = base_ts + i as i64 * seg_s;
            assert_eq!(
                s.started_at, expected_start,
                "committed rows must be a contiguous prefix with no duplicates"
            );
            assert_eq!(s.duration_s, seg_s);
            assert_eq!(s.ended_at, s.started_at + s.duration_s);
            assert_eq!(s.end_reason, "switch");
        }
        let mut seen = std::collections::HashSet::new();
        for s in &sessions {
            assert!(
                seen.insert(s.started_at),
                "duplicate started_at {}",
                s.started_at
            );
        }
        let reports = store.verify_all_days().unwrap();
        assert!(
            reports.iter().all(|r| r.ok),
            "daily vs detail mismatch after kill: {reports:?}"
        );
        assert_eq!(store.integrity_check().unwrap(), "ok");
        assert!(
            store.meta_get("run_marker").unwrap().is_some(),
            "killed tracker must leave run_marker"
        );
        committed
    };

    // 重启（跟踪器身份）：检测异常退出、计数、不伪造数据。
    let log_file = dir.path().join("logs").join("apptime.log");
    let store = Store::open(&db, &cfg(false, Some(log_file.clone()))).unwrap();
    let report = store
        .recovery_report()
        .expect("restart must detect abnormal exit")
        .clone();
    assert!(report.crash_count >= 1);
    assert_eq!(
        store.count_sessions().unwrap(),
        committed as i64,
        "recovery must not fabricate or duplicate rows"
    );
    let recovery_log = fs::read_to_string(&log_file).unwrap();
    assert!(recovery_log.contains("abnormal exit detected"));
    store.end_run().unwrap();

    SimTrial {
        generated,
        committed,
        last_flush_upto,
        lost: generated - committed,
    }
}

#[test]
fn real_kill_with_unflushed_buffer_2s_flush() {
    let trial = run_simulate_kill_trial(2000, 200, Duration::from_millis(250));
    assert!(
        trial.lost <= 12,
        "loss bound exceeded: {trial:?} (generated {} committed {})",
        trial.generated,
        trial.committed
    );
    assert_eq!(trial.committed, trial.last_flush_upto);
}

#[test]
fn real_kill_with_unflushed_buffer_500ms_flush() {
    let trial = run_simulate_kill_trial(500, 200, Duration::from_millis(100));
    assert!(
        trial.lost <= 6,
        "loss bound exceeded: {trial:?} (generated {} committed {})",
        trial.generated,
        trial.committed
    );
    assert_eq!(trial.committed, trial.last_flush_upto);
}

#[test]
fn real_kill_mid_transaction_rolls_back_cleanly() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("half.db");
    let log = dir.path().join("half.log");
    let db_s = db.to_string_lossy().to_string();
    let log_s = log.to_string_lossy().to_string();

    let child = Command::new(cli_bin())
        .args([
            "simulate-half-txn",
            "--db",
            &db_s,
            "--log",
            &log_s,
            "--sleep-ms",
            "60000",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn simulate-half-txn");
    let mut guard = KillGuard::new(child);
    wait_for_log(&log, "HALF_TXN_READY", Duration::from_secs(10));

    // 子进程持有未提交事务期间：另一连接看不到任何半写数据。
    {
        let reader = open_existing(&db);
        assert_eq!(reader.count_sessions().unwrap(), 0);
        assert_eq!(reader.count_processes().unwrap(), 0);
        assert_eq!(reader.count_daily_rows().unwrap(), 0);
        assert!(reader.all_days().unwrap().is_empty());
        assert_eq!(reader.get_process_by_name("SimHalf.exe").unwrap(), None);
    }

    // 强杀持有未提交事务的进程。
    guard.kill();

    // 重启后：SQLite 自动回滚未提交事务；无脏数据、无半写、完整性 OK。
    let store = Store::open_existing(&db, &cfg(false, None)).unwrap();
    assert_eq!(store.count_sessions().unwrap(), 0);
    assert_eq!(store.count_processes().unwrap(), 0);
    assert_eq!(store.count_daily_rows().unwrap(), 0);
    assert!(store.all_days().unwrap().is_empty());
    assert_eq!(store.get_process_by_name("SimHalf.exe").unwrap(), None);
    assert_eq!(store.integrity_check().unwrap(), "ok");
    let report = store.verify_day("2099-01-01").unwrap();
    assert!(report.ok, "no dirty rows after rollback: {report:?}");
    assert_eq!(report.daily_duration_s, 0);
    assert_eq!(report.detail_duration_s, 0);
    drop(store);

    // 没有 run_marker 残留（半写模拟使用工具模式打开）。
    let tracker = Store::open(&db, &cfg(false, None)).unwrap();
    assert!(tracker.recovery_report().is_none());
    tracker.end_run().unwrap();
}
