use std::fs;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::tempdir;

fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_apptime-cli"))
        .args(args)
        .output()
        .expect("run apptime-cli")
}

fn stdout_json(out: &Output) -> Value {
    let s = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(&s).unwrap_or_else(|e| panic!("invalid JSON ({e}): {s}"))
}

#[test]
fn cli_import_query_verify_export_cleanup_stats_clear() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("data.db");
    let db_s = db.to_string_lossy().to_string();

    // CSV 导入（显式 day；duration_s 可省略，由 ended_at-started_at 推导）。
    let csv_path = dir.path().join("segments.csv");
    fs::write(
        &csv_path,
        "process_name,started_at,ended_at,day,duration_s,end_reason\n\
         chrome.exe,100,110,2027-01-01,10,switch\n\
         chrome.exe,110,115,2027-01-01,,switch\n\
         notepad.exe,200,206,2027-01-02,6,idle\n",
    )
    .unwrap();
    let out = cli(&[
        "import",
        "--db",
        &db_s,
        "--file",
        &csv_path.to_string_lossy(),
        "--json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v = stdout_json(&out);
    assert_eq!(v["stats"]["segments"], 3);
    assert_eq!(v["stats"]["sessions_inserted"], 3);

    // 查询：明细 / 汇总 / 过滤。
    let out = cli(&[
        "query",
        "--db",
        &db_s,
        "--day",
        "2027-01-01",
        "--detail",
        "--json",
    ]);
    assert!(out.status.success());
    let detail = stdout_json(&out);
    assert_eq!(detail.as_array().unwrap().len(), 2);
    assert_eq!(detail[0]["process_name"], "chrome.exe");

    let out = cli(&[
        "query",
        "--db",
        &db_s,
        "--from",
        "2027-01-01",
        "--to",
        "2027-01-02",
        "--json",
    ]);
    assert!(out.status.success());
    let summary = stdout_json(&out);
    let rows = summary.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let chrome_day1 = rows
        .iter()
        .find(|r| r["day"] == "2027-01-01")
        .expect("chrome day1 summary");
    assert_eq!(chrome_day1["duration_s"], 15);
    assert_eq!(chrome_day1["session_cnt"], 2);
    assert_eq!(chrome_day1["group_label"], "Google Chrome");

    let out = cli(&[
        "query",
        "--db",
        &db_s,
        "--day",
        "2027-01-01",
        "--process",
        "CHROME.EXE",
        "--json",
    ]);
    assert!(out.status.success());
    assert_eq!(stdout_json(&out).as_array().unwrap().len(), 1);

    // verify（JSON + 退出码）。
    let out = cli(&["verify", "--db", &db_s, "--json"]);
    assert!(out.status.success());
    let reports = stdout_json(&out);
    assert_eq!(reports.as_array().unwrap().len(), 2);
    assert!(reports.as_array().unwrap().iter().all(|r| r["ok"] == true));

    // export。
    let export_dir = dir.path().join("out");
    let out = cli(&[
        "export",
        "--db",
        &db_s,
        "--out",
        &export_dir.to_string_lossy(),
        "--json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let exp = stdout_json(&out);
    assert_eq!(exp["summary_rows"], 2);
    assert_eq!(exp["detail_rows"], 3);
    assert_eq!(exp["include_process_path"], false);
    let summary_csv = fs::read_to_string(export_dir.join("summary.csv")).unwrap();
    let detail_csv = fs::read_to_string(export_dir.join("sessions.csv")).unwrap();
    assert!(summary_csv.starts_with("day,process_name,display_name"));
    assert!(!detail_csv.contains("image_path"));

    // stats。
    let out = cli(&["stats", "--db", &db_s, "--json"]);
    assert!(out.status.success());
    let stats = stdout_json(&out);
    assert_eq!(stats["sessions"], 3);
    assert_eq!(stats["daily_rows"], 2);
    assert_eq!(stats["processes"], 2);
    assert_eq!(stats["verify_all_ok"], true);
    assert_eq!(stats["integrity"], "ok");
    assert_eq!(stats["meta"]["schema_version"], "1");

    // db-info PRAGMA 检查。
    let out = cli(&["db-info", "--db", &db_s, "--json"]);
    assert!(out.status.success());
    let info = stdout_json(&out);
    assert_eq!(info["pragmas"]["journal_mode"], "wal");
    assert_eq!(info["pragmas"]["synchronous"], 1);
    assert_eq!(info["pragmas"]["cache_size"], -2000);
    assert_eq!(info["pragmas"]["temp_store"], 2);
    assert_eq!(info["pragmas"]["mmap_size"], 0);
    assert_eq!(info["pragmas"]["user_version"], 1);
    assert_eq!(info["integrity"], "ok");
    let tables: Vec<String> = info["tables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect();
    for t in ["process", "usage_session", "daily_process_stat", "meta"] {
        assert!(tables.contains(&t.to_string()), "missing table {t}");
    }

    // cleanup：2027-01 删最早一天 2027-01-01；同月重复跳过；关闭自动清理不删。
    let out = cli(&["cleanup", "--db", &db_s, "--month", "2027-01", "--json"]);
    assert!(out.status.success());
    let c1 = stdout_json(&out);
    assert_eq!(c1["ran"], true);
    assert_eq!(c1["reason"], "deleted_earliest_day");
    assert_eq!(c1["deleted_day"], "2027-01-01");
    assert_eq!(c1["deleted_sessions"], 2);
    assert_eq!(c1["daily_rows_kept"], 1);

    let out = cli(&["cleanup", "--db", &db_s, "--month", "2027-01", "--json"]);
    assert!(out.status.success());
    let c2 = stdout_json(&out);
    assert_eq!(c2["ran"], false);
    assert_eq!(c2["reason"], "already_done_this_month");

    let out = cli(&[
        "cleanup",
        "--db",
        &db_s,
        "--month",
        "2027-02",
        "--no-auto",
        "--json",
    ]);
    assert!(out.status.success());
    let c3 = stdout_json(&out);
    assert_eq!(c3["ran"], false);
    assert_eq!(c3["reason"], "disabled");
    assert_eq!(c3["detail_days_remaining"], 1);

    // 清理后 verify 仍通过（已清理日识别为仅剩日汇总）。
    let out = cli(&["verify", "--db", &db_s, "--json"]);
    assert!(out.status.success());
    let reports = stdout_json(&out);
    let day1 = reports
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["day"] == "2027-01-01")
        .unwrap();
    assert_eq!(day1["ok"], true);
    assert_eq!(day1["detail_cleaned"], true);

    // clear 无 --yes 拒绝；带 --yes 清空并重建。
    let out = cli(&["clear", "--db", &db_s]);
    assert!(!out.status.success());
    assert!(db.exists());
    let out = cli(&["clear", "--db", &db_s, "--yes", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cleared = stdout_json(&out);
    assert_eq!(cleared["cleared"], true);
    assert_ne!(cleared["old_install_id"], cleared["new_install_id"]);

    let out = cli(&["stats", "--db", &db_s, "--json"]);
    assert!(out.status.success());
    let stats = stdout_json(&out);
    assert_eq!(stats["sessions"], 0);
    assert_eq!(stats["daily_rows"], 0);
    assert_eq!(stats["processes"], 0);
    assert_eq!(stats["verify_all_ok"], true);
}

#[test]
fn cli_import_jsonl_and_recover_command() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("jsonl.db");
    let db_s = db.to_string_lossy().to_string();
    let jsonl = dir.path().join("segments.jsonl");
    fs::write(
        &jsonl,
        "{\"process_name\":\"Code.exe\",\"started_at\":100,\"ended_at\":110,\"day\":\"2027-02-01\",\"end_reason\":\"switch\"}\n\
         {\"process_name\":\"Code.exe\",\"started_at\":110,\"ended_at\":125,\"day\":\"2027-02-01\",\"end_reason\":\"exit\"}\n",
    )
    .unwrap();
    let out = cli(&[
        "import",
        "--db",
        &db_s,
        "--file",
        &jsonl.to_string_lossy(),
        "--json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v = stdout_json(&out);
    assert_eq!(v["stats"]["sessions_inserted"], 2);

    let out = cli(&["query", "--db", &db_s, "--day", "2027-02-01", "--json"]);
    let rows = stdout_json(&out);
    assert_eq!(rows[0]["duration_s"], 25);
    assert_eq!(rows[0]["group_label"], "Visual Studio Code");

    // recover 在无崩溃时为 clean；模拟崩溃需要真实进程，由 recovery_kill 测试覆盖。
    let out = cli(&["recover", "--db", &db_s, "--json"]);
    assert!(out.status.success());
    let v = stdout_json(&out);
    assert_eq!(v["abnormal_exit_detected"], false);
    assert_eq!(v["crash_count"], 0);
}
