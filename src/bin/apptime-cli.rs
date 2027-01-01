//! `apptime-cli`：M2 无 UI 验证入口。
//!
//! 子命令：init / import / query / export / cleanup / verify / stats / db-info / clear /
//! recover / simulate / simulate-half-txn。
//! 全局参数：`--db <path>`；输出 `--json` 可选。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::json;

use apptime::domain::model::{EndReason, UsageSegment};
use apptime::domain::session_state::local_day_string;
use apptime::export::{export_csv_files, ExportOptions};
use apptime::storage::db;
use apptime::storage::{
    format_utc_iso, local_month_string, now_unix_sec, run_if_due, CleanupResult, DailyStatRow,
    RecoveryReport, RetentionConfig, StorageConfig, StorageWriter, Store, VerifyReport,
    WriterConfig,
};

const VALUE_OPTS: &[&str] = &[
    "--db",
    "--file",
    "--out",
    "--day",
    "--from",
    "--to",
    "--month",
    "--process",
    "--log",
    "--flush-interval-ms",
    "--flush-tick-ms",
    "--segment-interval-ms",
    "--seg-seconds",
    "--duration-ms",
    "--base-ts",
    "--sleep-ms",
];

const BOOL_FLAGS: &[&str] = &[
    "--json",
    "--detail",
    "--all",
    "--yes",
    "--no-auto",
    "--store-process-path",
    "--quiet",
    "--help",
    "-h",
];

#[derive(Debug, Default)]
struct Args {
    cmd: String,
    opts: HashMap<String, String>,
    flags: HashSet<String>,
    positional: Vec<String>,
}

impl Args {
    fn parse(raw: &[String]) -> Result<Self, String> {
        let mut args = Args::default();
        let mut i = 0;
        while i < raw.len() {
            let a = &raw[i];
            if a == "-h" || a == "--help" {
                args.flags.insert("help".to_string());
                i += 1;
                continue;
            }
            if let Some(rest) = a.strip_prefix("--") {
                let (name, inline) = match rest.split_once('=') {
                    Some((n, v)) => (format!("--{n}"), Some(v.to_string())),
                    None => (a.clone(), None),
                };
                if BOOL_FLAGS.contains(&name.as_str()) {
                    args.flags.insert(name);
                    i += 1;
                } else if VALUE_OPTS.contains(&name.as_str()) {
                    let value = if let Some(v) = inline {
                        v
                    } else if i + 1 < raw.len() {
                        i += 1;
                        raw[i].clone()
                    } else {
                        return Err(format!("missing value for {name}"));
                    };
                    args.opts.insert(name, value);
                    i += 1;
                } else {
                    return Err(format!("unknown option {name}"));
                }
            } else if args.cmd.is_empty() {
                args.cmd = a.clone();
                i += 1;
            } else {
                args.positional.push(a.clone());
                i += 1;
            }
        }
        Ok(args)
    }

    fn flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }

    fn opt(&self, name: &str) -> Option<&str> {
        self.opts.get(name).map(String::as_str)
    }

    fn req(&self, name: &str) -> Result<&str, String> {
        self.opt(name)
            .ok_or_else(|| format!("missing required option {name}"))
    }

    fn u64_opt(&self, name: &str, default: u64) -> Result<u64, String> {
        match self.opt(name) {
            Some(v) => v
                .parse::<u64>()
                .map_err(|_| format!("invalid integer for {name}: '{v}'")),
            None => Ok(default),
        }
    }

    fn i64_opt(&self, name: &str) -> Result<Option<i64>, String> {
        match self.opt(name) {
            Some(v) => v
                .parse::<i64>()
                .map(Some)
                .map_err(|_| format!("invalid integer for {name}: '{v}'")),
            None => Ok(None),
        }
    }
}

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let code = match Args::parse(&raw).and_then(run) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    };
    std::process::exit(code);
}

fn run(args: Args) -> Result<i32, String> {
    if args.flag("help") || args.cmd.is_empty() {
        print_help();
        return Ok(if args.cmd.is_empty() && !args.flag("help") {
            2
        } else {
            0
        });
    }
    match args.cmd.as_str() {
        "init" => cmd_init(&args).map(|_| 0),
        "import" => cmd_import(&args).map(|_| 0),
        "query" => cmd_query(&args).map(|_| 0),
        "export" => cmd_export(&args).map(|_| 0),
        "cleanup" => cmd_cleanup(&args).map(|_| 0),
        "verify" => cmd_verify(&args),
        "stats" => cmd_stats(&args).map(|_| 0),
        "db-info" => cmd_db_info(&args).map(|_| 0),
        "clear" => cmd_clear(&args).map(|_| 0),
        "recover" => cmd_recover(&args).map(|_| 0),
        "simulate" => cmd_simulate(&args).map(|_| 0),
        "simulate-half-txn" => cmd_simulate_half_txn(&args).map(|_| 0),
        other => Err(format!("unknown command '{other}' (use --help for usage)")),
    }
}

fn print_help() {
    println!(
        "apptime-cli (M2 storage verification)\n\
\n\
Usage: apptime-cli <command> --db <path> [options]\n\
\n\
Commands:\n\
  init                  create/migrate DB, print install_id/schema\n\
  import --file <f>     import segments from JSONL / JSON array / CSV\n\
  query [--day D|--from F --to T] [--detail] [--process P] [--json]\n\
  export --out <dir> [--from F] [--to T] [--store-process-path] [--json]\n\
  cleanup [--month YYYY-MM] [--no-auto] [--json]\n\
  verify [--day D] [--all] [--json]\n\
  stats [--json]        DB counts/files/meta/verify summary\n\
  db-info [--json]      PRAGMAs, schema, meta, file sizes, integrity\n\
  clear --yes           delete DB files and recreate empty schema\n\
  recover [--json]      open as tracker, report+clear abnormal-exit marker\n\
  simulate --flush-interval-ms F --segment-interval-ms S --duration-ms D --log <file>\n\
           [--flush-tick-ms 50] [--seg-seconds 1] [--process Name] [--base-ts T]\n\
  simulate-half-txn --log <file> [--sleep-ms 60000]\n\
\n\
Global: --db <path>, --json, --log <path>, --store-process-path"
    );
}

fn local_offset() -> i32 {
    #[cfg(windows)]
    {
        apptime::platform::windows::process::local_offset_seconds()
    }
    #[cfg(not(windows))]
    {
        0
    }
}

fn default_log_path(db_path: &Path) -> Option<PathBuf> {
    let dir = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    Some(dir.join("logs").join("apptime.log"))
}

fn storage_config(args: &Args, db_path: &Path) -> StorageConfig {
    let log_path = match args.opt("--log") {
        Some("") => None,
        Some(p) => Some(PathBuf::from(p)),
        None => default_log_path(db_path),
    };
    StorageConfig {
        store_process_path: args.flag("--store-process-path"),
        log_path,
        ..Default::default()
    }
}

fn db_path(args: &Args) -> Result<PathBuf, String> {
    Ok(PathBuf::from(args.req("--db")?))
}

fn print_json<T: Serialize>(value: &T) -> Result<(), String> {
    let s = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    println!("{s}");
    Ok(())
}

fn file_size(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn wal_path(db_path: &Path) -> PathBuf {
    let mut s = db_path.as_os_str().to_os_string();
    s.push("-wal");
    PathBuf::from(s)
}

fn shm_path(db_path: &Path) -> PathBuf {
    let mut s = db_path.as_os_str().to_os_string();
    s.push("-shm");
    PathBuf::from(s)
}

// ---------- init ----------

fn cmd_init(args: &Args) -> Result<(), String> {
    let dbp = db_path(args)?;
    let cfg = storage_config(args, &dbp);
    let store = Store::open(&dbp, &cfg).map_err(|e| e.to_string())?;
    let output = json!({
        "db": dbp.display().to_string(),
        "schema_version": store.meta_get("schema_version").map_err(|e| e.to_string())?,
        "install_id": store.install_id().map_err(|e| e.to_string())?,
        "journal_mode": "wal",
    });
    store.end_run().map_err(|e| e.to_string())?;
    if args.flag("--json") {
        print_json(&output)?;
    } else {
        println!("initialized {}", dbp.display());
        println!("schema_version={}", output["schema_version"]);
        println!("install_id={}", output["install_id"]);
    }
    Ok(())
}

// ---------- import ----------

#[derive(Debug, Deserialize)]
struct ImportSegment {
    #[serde(alias = "name")]
    process_name: String,
    started_at: i64,
    ended_at: i64,
    #[serde(default)]
    duration_s: Option<u32>,
    #[serde(default)]
    day: Option<String>,
    end_reason: String,
}

fn parse_end_reason(s: &str) -> Result<EndReason, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "switch" => Ok(EndReason::Switch),
        "idle" => Ok(EndReason::Idle),
        "lock" => Ok(EndReason::Lock),
        "suspend" => Ok(EndReason::Suspend),
        "pause" => Ok(EndReason::Pause),
        "exit" => Ok(EndReason::Exit),
        "day_boundary" => Ok(EndReason::DayBoundary),
        "unknown_gap" => Ok(EndReason::UnknownGap),
        "process_exit" => Ok(EndReason::ProcessExit),
        other => Err(format!("invalid end_reason '{other}'")),
    }
}

fn build_segment(raw: ImportSegment, offset: i32) -> Result<UsageSegment, String> {
    let diff = raw
        .ended_at
        .checked_sub(raw.started_at)
        .ok_or_else(|| "timestamp overflow".to_string())?;
    let duration_s = match raw.duration_s {
        Some(d) => d,
        None => {
            if diff <= 0 || diff > u32::MAX as i64 {
                return Err(format!(
                    "cannot derive duration_s from started_at/ended_at (diff={diff})"
                ));
            }
            diff as u32
        }
    };
    let day = raw
        .day
        .unwrap_or_else(|| local_day_string(raw.started_at, offset));
    let end_reason = parse_end_reason(&raw.end_reason)?;
    Ok(UsageSegment {
        process_name: raw.process_name,
        started_at: raw.started_at,
        ended_at: raw.ended_at,
        duration_s,
        day,
        end_reason,
    })
}

fn load_import_file(path: &Path, offset: i32) -> Result<Vec<UsageSegment>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let trimmed = text.trim_start();
    let raw_items: Vec<ImportSegment> = if trimmed.starts_with('[') {
        serde_json::from_str(&text).map_err(|e| format!("parse JSON array: {e}"))?
    } else if trimmed.starts_with('{') {
        let mut items = Vec::new();
        for (lineno, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let item: ImportSegment = serde_json::from_str(line)
                .map_err(|e| format!("parse JSONL line {}: {e}", lineno + 1))?;
            items.push(item);
        }
        items
    } else {
        parse_csv_segments(&text)?
    };
    raw_items
        .into_iter()
        .map(|r| build_segment(r, offset))
        .collect()
}

fn parse_csv_segments(text: &str) -> Result<Vec<ImportSegment>, String> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header_line = lines
        .next()
        .ok_or_else(|| "empty CSV import file".to_string())?;
    let headers: Vec<String> = parse_csv_line(header_line)
        .into_iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .collect();
    let idx = |names: &[&str]| -> Option<usize> {
        headers.iter().position(|h| names.iter().any(|n| h == n))
    };
    let i_name = idx(&["process_name", "name"]).ok_or("CSV missing process_name column")?;
    let i_start = idx(&["started_at"]).ok_or("CSV missing started_at column")?;
    let i_end = idx(&["ended_at"]).ok_or("CSV missing ended_at column")?;
    let i_reason = idx(&["end_reason"]).ok_or("CSV missing end_reason column")?;
    let i_dur = idx(&["duration_s"]);
    let i_day = idx(&["day"]);

    let mut out = Vec::new();
    for (lineno, line) in lines.enumerate() {
        let fields = parse_csv_line(line);
        let get = |i: usize, col: &str| -> Result<String, String> {
            fields
                .get(i)
                .cloned()
                .ok_or_else(|| format!("CSV line {}: missing column {col}", lineno + 2))
        };
        let started_at: i64 = get(i_start, "started_at")?
            .trim()
            .parse()
            .map_err(|e| format!("CSV line {}: started_at: {e}", lineno + 2))?;
        let ended_at: i64 = get(i_end, "ended_at")?
            .trim()
            .parse()
            .map_err(|e| format!("CSV line {}: ended_at: {e}", lineno + 2))?;
        let duration_s = match i_dur {
            Some(i) => {
                let v = get(i, "duration_s")?;
                if v.trim().is_empty() {
                    None
                } else {
                    Some(
                        v.trim()
                            .parse::<u32>()
                            .map_err(|e| format!("CSV line {}: duration_s: {e}", lineno + 2))?,
                    )
                }
            }
            None => None,
        };
        let day = match i_day {
            Some(i) => {
                let v = get(i, "day")?;
                if v.trim().is_empty() {
                    None
                } else {
                    Some(v.trim().to_string())
                }
            }
            None => None,
        };
        out.push(ImportSegment {
            process_name: get(i_name, "process_name")?,
            started_at,
            ended_at,
            duration_s,
            day,
            end_reason: get(i_reason, "end_reason")?,
        });
    }
    Ok(out)
}

/// 简单 CSV 行解析（支持双引号包裹与 `""` 转义）。
fn parse_csv_line(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    cur.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == '"' {
            in_quotes = true;
        } else if c == ',' {
            fields.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    fields.push(cur);
    fields
}

fn cmd_import(args: &Args) -> Result<(), String> {
    let dbp = db_path(args)?;
    let file = PathBuf::from(args.req("--file")?);
    let offset = local_offset();
    let segments = load_import_file(&file, offset)?;
    let cfg = storage_config(args, &dbp);
    let store = Store::open(&dbp, &cfg).map_err(|e| e.to_string())?;
    if let Some(report) = store.recovery_report() {
        if !args.flag("--quiet") {
            eprintln!(
                "recovered abnormal exit: crash_count={} last_flush_at={:?}",
                report.crash_count, report.last_flush_at
            );
        }
    }
    let stats = store
        .append_segments(&segments)
        .map_err(|e| e.to_string())?;
    store.end_run().map_err(|e| e.to_string())?;
    let output = json!({
        "db": dbp.display().to_string(),
        "file": file.display().to_string(),
        "stats": stats,
    });
    if args.flag("--json") {
        print_json(&output)?;
    } else {
        println!(
            "imported {} segments ({} processes, {} sessions, {} daily rows) into {}",
            stats.segments,
            stats.processes_touched,
            stats.sessions_inserted,
            stats.daily_rows_affected,
            dbp.display()
        );
    }
    Ok(())
}

// ---------- query ----------

fn cmd_query(args: &Args) -> Result<(), String> {
    let dbp = db_path(args)?;
    let cfg = storage_config(args, &dbp);
    let store = Store::open_existing(&dbp, &cfg).map_err(|e| e.to_string())?;
    let day = args.opt("--day");
    let from = day.or(args.opt("--from"));
    let to = day.or(args.opt("--to"));
    let process_name = args.opt("--process");
    if args.flag("--detail") {
        let rows = store
            .sessions_filtered(from, to, process_name)
            .map_err(|e| e.to_string())?;
        if args.flag("--json") {
            print_json(&rows)?;
        } else {
            println!(
                "{:>5}  {:<10}  {:<24}  {:<20}  {:<20}  {:>8}  end_reason",
                "id", "day", "process", "started_utc", "ended_utc", "dur_s"
            );
            for r in &rows {
                println!(
                    "{:>5}  {:<10}  {:<24}  {:<20}  {:<20}  {:>8}  {}",
                    r.id,
                    r.day,
                    r.process_name,
                    format_utc_iso(r.started_at),
                    format_utc_iso(r.ended_at),
                    r.duration_s,
                    r.end_reason
                );
            }
            println!("{} sessions", rows.len());
        }
    } else {
        let mut rows: Vec<DailyStatRow> = store
            .daily_stats_filtered(from, to)
            .map_err(|e| e.to_string())?;
        if let Some(p) = process_name {
            let key = p.trim().to_lowercase();
            rows.retain(|r| r.process_name.to_lowercase() == key);
        }
        if args.flag("--json") {
            print_json(&rows)?;
        } else {
            println!(
                "{:<10}  {:<24}  {:<10}  {:>10}  {:>8}",
                "day", "process", "group", "duration_s", "sessions"
            );
            let mut total = 0i64;
            for r in &rows {
                println!(
                    "{:<10}  {:<24}  {:<10}  {:>10}  {:>8}",
                    r.day, r.process_name, r.group_kind, r.duration_s, r.session_cnt
                );
                total += r.duration_s;
            }
            println!("{} rows, total duration_s = {}", rows.len(), total);
        }
    }
    Ok(())
}

// ---------- export ----------

fn cmd_export(args: &Args) -> Result<(), String> {
    let dbp = db_path(args)?;
    let out_dir = PathBuf::from(args.req("--out")?);
    let cfg = storage_config(args, &dbp);
    let store = Store::open_existing(&dbp, &cfg).map_err(|e| e.to_string())?;
    let opts = ExportOptions {
        from_day: args.opt("--day").or(args.opt("--from")).map(str::to_string),
        to_day: args.opt("--day").or(args.opt("--to")).map(str::to_string),
    };
    let result = export_csv_files(&store, &out_dir, &opts).map_err(|e| e.to_string())?;
    if args.flag("--json") {
        print_json(&result)?;
    } else {
        println!(
            "exported summary rows={} -> {}",
            result.summary_rows,
            result.summary_path.display()
        );
        println!(
            "exported detail rows={} -> {} (include_process_path={})",
            result.detail_rows,
            result.detail_path.display(),
            result.include_process_path
        );
    }
    Ok(())
}

// ---------- cleanup ----------

fn cmd_cleanup(args: &Args) -> Result<(), String> {
    let dbp = db_path(args)?;
    let cfg = storage_config(args, &dbp);
    let store = Store::open_existing(&dbp, &cfg).map_err(|e| e.to_string())?;
    let month = match args.opt("--month") {
        Some(m) => m.to_string(),
        None => local_month_string(now_unix_sec(), local_offset()),
    };
    let config = RetentionConfig {
        auto_cleanup: !args.flag("--no-auto"),
    };
    let result: CleanupResult = run_if_due(&store, &month, &config).map_err(|e| e.to_string())?;
    if args.flag("--json") {
        print_json(&result)?;
    } else {
        println!(
            "month={} ran={} reason={} deleted_day={:?} deleted_sessions={} daily_rows_kept={} detail_days_remaining={} detail_sessions_remaining={}",
            result.month,
            result.ran,
            result.reason.as_str(),
            result.deleted_day,
            result.deleted_sessions,
            result.daily_rows_kept,
            result.detail_days_remaining,
            result.detail_sessions_remaining
        );
    }
    Ok(())
}

// ---------- verify ----------

fn cmd_verify(args: &Args) -> Result<i32, String> {
    let dbp = db_path(args)?;
    let cfg = storage_config(args, &dbp);
    let store = Store::open_existing(&dbp, &cfg).map_err(|e| e.to_string())?;
    let reports: Vec<VerifyReport> = if let Some(day) = args.opt("--day") {
        vec![store.verify_day(day).map_err(|e| e.to_string())?]
    } else {
        store.verify_all_days().map_err(|e| e.to_string())?
    };
    let all_ok = reports.iter().all(|r| r.ok);
    if args.flag("--json") {
        print_json(&reports)?;
    } else {
        for r in &reports {
            println!(
                "day={} ok={} detail_cleaned={} detail={}s/{} rows daily={}s/{} rows mismatches={}",
                r.day,
                r.ok,
                r.detail_cleaned,
                r.detail_duration_s,
                r.detail_session_cnt,
                r.daily_duration_s,
                r.daily_session_cnt,
                r.mismatches.len()
            );
            for m in &r.mismatches {
                println!(
                    "  mismatch {} pid={} {}: detail={}s/{} daily={}s/{}",
                    m.process_name,
                    m.process_id,
                    m.kind,
                    m.detail_duration_s,
                    m.detail_session_cnt,
                    m.daily_duration_s,
                    m.daily_session_cnt
                );
            }
        }
        println!(
            "verify {} day(s): {}",
            reports.len(),
            if all_ok { "OK" } else { "FAILED" }
        );
    }
    Ok(if all_ok { 0 } else { 2 })
}

// ---------- stats ----------

#[derive(Debug, Serialize)]
struct StatsOutput {
    db_path: String,
    schema_version: Option<String>,
    install_id: String,
    processes: i64,
    sessions: i64,
    daily_rows: i64,
    detail_days: i64,
    min_started_at: Option<i64>,
    max_started_at: Option<i64>,
    total_duration_s: i64,
    verify_days: usize,
    verify_all_ok: bool,
    verify_failed_days: Vec<String>,
    integrity: String,
    db_bytes: u64,
    wal_bytes: u64,
    shm_bytes: u64,
    run_marker_present: bool,
    crash_count: i64,
    meta: BTreeMap<String, String>,
}

fn cmd_stats(args: &Args) -> Result<(), String> {
    let dbp = db_path(args)?;
    let cfg = storage_config(args, &dbp);
    let store = Store::open_existing(&dbp, &cfg).map_err(|e| e.to_string())?;
    let (min_started_at, max_started_at) = store
        .min_max_session_started_at()
        .map_err(|e| e.to_string())?;
    let reports = store.verify_all_days().map_err(|e| e.to_string())?;
    let verify_failed_days: Vec<String> = reports
        .iter()
        .filter(|r| !r.ok)
        .map(|r| r.day.clone())
        .collect();
    let meta: BTreeMap<String, String> = store
        .meta_all()
        .map_err(|e| e.to_string())?
        .into_iter()
        .collect();
    let output = StatsOutput {
        db_path: dbp.display().to_string(),
        schema_version: store
            .meta_get("schema_version")
            .map_err(|e| e.to_string())?,
        install_id: store.install_id().map_err(|e| e.to_string())?,
        processes: store.count_processes().map_err(|e| e.to_string())?,
        sessions: store.count_sessions().map_err(|e| e.to_string())?,
        daily_rows: store.count_daily_rows().map_err(|e| e.to_string())?,
        detail_days: store.count_detail_days().map_err(|e| e.to_string())?,
        min_started_at,
        max_started_at,
        total_duration_s: store.total_duration_all().map_err(|e| e.to_string())?,
        verify_days: reports.len(),
        verify_all_ok: verify_failed_days.is_empty(),
        verify_failed_days,
        integrity: store.integrity_check().map_err(|e| e.to_string())?,
        db_bytes: file_size(&dbp),
        wal_bytes: file_size(&wal_path(&dbp)),
        shm_bytes: file_size(&shm_path(&dbp)),
        run_marker_present: store.has_run_marker().map_err(|e| e.to_string())?,
        crash_count: store
            .meta_get_i64("crash_count")
            .map_err(|e| e.to_string())?
            .unwrap_or(0),
        meta,
    };
    if args.flag("--json") {
        print_json(&output)?;
    } else {
        println!("db_path={}", output.db_path);
        println!("schema_version={:?}", output.schema_version);
        println!("install_id={}", output.install_id);
        println!("processes={}", output.processes);
        println!("sessions={}", output.sessions);
        println!("daily_rows={}", output.daily_rows);
        println!("detail_days={}", output.detail_days);
        println!("min_started_at={:?}", output.min_started_at);
        println!("max_started_at={:?}", output.max_started_at);
        println!("total_duration_s={}", output.total_duration_s);
        println!(
            "verify_days={} verify_all_ok={}",
            output.verify_days, output.verify_all_ok
        );
        println!("integrity={}", output.integrity);
        println!(
            "db_bytes={} wal_bytes={} shm_bytes={}",
            output.db_bytes, output.wal_bytes, output.shm_bytes
        );
        println!(
            "run_marker_present={} crash_count={}",
            output.run_marker_present, output.crash_count
        );
        for (k, v) in &output.meta {
            println!("meta.{k}={v}");
        }
    }
    Ok(())
}

// ---------- db-info ----------

fn pragma_value(conn: &Connection, pragma: &str) -> Result<serde_json::Value, String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA {pragma}"))
        .map_err(|e| e.to_string())?;
    let v: rusqlite::types::Value = stmt
        .query_row([], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    Ok(match v {
        rusqlite::types::Value::Null => serde_json::Value::Null,
        rusqlite::types::Value::Integer(i) => json!(i),
        rusqlite::types::Value::Real(f) => json!(f),
        rusqlite::types::Value::Text(s) => json!(s),
        rusqlite::types::Value::Blob(_) => json!("<blob>"),
    })
}

fn cmd_db_info(args: &Args) -> Result<(), String> {
    let dbp = db_path(args)?;
    if !dbp.exists() {
        return Err(format!("database not found: {}", dbp.display()));
    }
    let conn = Connection::open(&dbp).map_err(|e| e.to_string())?;
    db::configure(&conn, 5000).map_err(|e| e.to_string())?;
    let pragmas = [
        "journal_mode",
        "synchronous",
        "foreign_keys",
        "cache_size",
        "temp_store",
        "mmap_size",
        "user_version",
        "page_size",
        "page_count",
        "freelist_count",
    ];
    let mut map = serde_json::Map::new();
    for p in pragmas {
        map.insert(p.to_string(), pragma_value(&conn, p)?);
    }
    let mut meta_stmt = conn
        .prepare("SELECT k, v FROM meta ORDER BY k ASC")
        .map_err(|e| e.to_string())?;
    let mut meta = serde_json::Map::new();
    let meta_rows = meta_stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| e.to_string())?;
    for (k, v) in meta_rows {
        meta.insert(k, json!(v));
    }
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let tables: Vec<String> = {
        let mut stmt = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .map_err(|e| e.to_string())?;
        let collected = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| e.to_string())?;
        collected
    };
    let output = json!({
        "db_path": dbp.display().to_string(),
        "pragmas": map,
        "meta": meta,
        "tables": tables,
        "integrity": integrity,
        "db_bytes": file_size(&dbp),
        "wal_bytes": file_size(&wal_path(&dbp)),
        "shm_bytes": file_size(&shm_path(&dbp)),
    });
    if args.flag("--json") {
        print_json(&output)?;
    } else {
        println!("db_path={}", dbp.display());
        for (k, v) in output["pragmas"].as_object().unwrap() {
            println!("pragma.{k}={v}");
        }
        println!("tables={:?}", tables);
        println!("integrity={integrity}");
        println!(
            "db_bytes={} wal_bytes={} shm_bytes={}",
            output["db_bytes"], output["wal_bytes"], output["shm_bytes"]
        );
        for (k, v) in output["meta"].as_object().unwrap() {
            println!("meta.{k}={v}");
        }
    }
    Ok(())
}

// ---------- clear ----------

fn cmd_clear(args: &Args) -> Result<(), String> {
    if !args.flag("--yes") {
        return Err("refusing to clear all data without --yes".to_string());
    }
    let dbp = db_path(args)?;
    let cfg = storage_config(args, &dbp);
    let mut store = Store::open_existing(&dbp, &cfg).map_err(|e| e.to_string())?;
    let old_install_id = store.install_id().map_err(|e| e.to_string())?;
    store.clear_all().map_err(|e| e.to_string())?;
    let new_install_id = store.install_id().map_err(|e| e.to_string())?;
    if args.flag("--json") {
        print_json(&json!({
            "cleared": true,
            "old_install_id": old_install_id,
            "new_install_id": new_install_id,
        }))?;
    } else {
        println!(
            "cleared {} (old install_id={}, new install_id={})",
            dbp.display(),
            old_install_id,
            new_install_id
        );
    }
    if store.has_run_marker().map_err(|e| e.to_string())? {
        store.end_run().map_err(|e| e.to_string())?;
    }
    Ok(())
}

// ---------- recover ----------

fn cmd_recover(args: &Args) -> Result<(), String> {
    let dbp = db_path(args)?;
    let cfg = storage_config(args, &dbp);
    let store = Store::open(&dbp, &cfg).map_err(|e| e.to_string())?;
    let report: Option<RecoveryReport> = store.recovery_report().cloned();
    let crash_count = store
        .meta_get_i64("crash_count")
        .map_err(|e| e.to_string())?
        .unwrap_or(0);
    store.end_run().map_err(|e| e.to_string())?;
    if args.flag("--json") {
        print_json(&json!({
            "abnormal_exit_detected": report.is_some(),
            "recovery": report,
            "crash_count": crash_count,
        }))?;
    } else if let Some(r) = report {
        println!(
            "abnormal exit detected: previous_marker={} last_flush_at={:?} lost_window_upper_bound_s={:?} crash_count={}",
            r.previous_marker, r.last_flush_at, r.lost_window_upper_bound_s, r.crash_count
        );
    } else {
        println!("no abnormal exit detected (clean start)");
    }
    Ok(())
}

// ---------- simulate (writer + real kill experiments) ----------

struct EventLog {
    file: Option<File>,
}

impl EventLog {
    fn new(path: Option<&Path>) -> Result<Self, String> {
        let file = match path {
            Some(p) => {
                if let Some(parent) = p.parent() {
                    if !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                }
                Some(
                    OpenOptions::new()
                        .create(true)
                        .truncate(true)
                        .write(true)
                        .open(p)
                        .map_err(|e| format!("open log {}: {e}", p.display()))?,
                )
            }
            None => None,
        };
        Ok(Self { file })
    }

    fn line(&mut self, s: &str) {
        if let Some(f) = &mut self.file {
            let _ = writeln!(f, "{s}");
            let _ = f.flush();
        } else {
            println!("{s}");
        }
    }
}

fn cmd_simulate(args: &Args) -> Result<(), String> {
    let dbp = db_path(args)?;
    let flush_interval_ms = args.u64_opt("--flush-interval-ms", 500)?;
    let flush_tick_ms = args.u64_opt("--flush-tick-ms", 50)?.max(1);
    let segment_interval_ms = args.u64_opt("--segment-interval-ms", 1000)?.max(1);
    let duration_ms = args.u64_opt("--duration-ms", 10_000)?;
    let seg_seconds = args.u64_opt("--seg-seconds", 1)?;
    if seg_seconds == 0 || seg_seconds > u32::MAX as u64 {
        return Err("--seg-seconds must be in 1..=u32::MAX".to_string());
    }
    let seg_seconds = seg_seconds as u32;
    let process_name = args.opt("--process").unwrap_or("SimApp.exe").to_string();
    let base_ts = args.i64_opt("--base-ts")?.unwrap_or_else(now_unix_sec);
    let log_path = args.opt("--log").map(PathBuf::from);
    let mut log = EventLog::new(log_path.as_deref())?;

    let cfg = storage_config(args, &dbp);
    let store = Store::open(&dbp, &cfg).map_err(|e| e.to_string())?;
    let recovery = store.recovery_report().cloned();
    let writer_cfg = WriterConfig {
        flush_interval_ms,
        ..Default::default()
    };
    let mut writer = StorageWriter::new(store, writer_cfg);
    let pid = std::process::id();
    if let Some(r) = &recovery {
        log.line(&format!(
            "RECOVERY crash_count={} last_flush_at={:?}",
            r.crash_count, r.last_flush_at
        ));
    }
    log.line(&format!(
        "BASE ts={base_ts} seg_s={seg_seconds} flush_ms={flush_interval_ms} seg_interval_ms={segment_interval_ms} flush_tick_ms={flush_tick_ms} pid={pid} process={process_name}"
    ));
    log.line("READY");

    let offset = local_offset();
    let start = Instant::now();
    let mut seq: u64 = 0;
    let mut next_gen = Duration::ZERO;
    let mut next_tick = Duration::from_millis(flush_tick_ms);
    let seg_ms = Duration::from_millis(segment_interval_ms);
    let dur = Duration::from_millis(duration_ms);

    let log_flush = |log: &mut EventLog,
                     outcome: apptime::storage::FlushOutcome,
                     seq: u64,
                     elapsed_ms: u128| {
        if outcome.flushed {
            log.line(&format!(
                "FLUSH batch={} count={} upto_seq={} ts_ms={} wal_bytes={} db_bytes={}",
                outcome.batch_index,
                outcome.segments,
                seq,
                elapsed_ms,
                file_size(&wal_path(&dbp)),
                file_size(&dbp),
            ));
        }
    };

    loop {
        let elapsed = start.elapsed();
        if elapsed >= dur {
            break;
        }
        let now = Instant::now();
        while elapsed >= next_gen && start.elapsed() < dur {
            seq += 1;
            let started_at = base_ts + ((seq - 1) * seg_seconds as u64) as i64;
            let ended_at = started_at + seg_seconds as i64;
            let segment = UsageSegment {
                process_name: process_name.clone(),
                started_at,
                ended_at,
                duration_s: seg_seconds,
                day: local_day_string(started_at, offset),
                end_reason: EndReason::Switch,
            };
            let outcome = writer.push_at(segment, now).map_err(|e| e.to_string())?;
            log.line(&format!(
                "GEN seq={seq} ts_ms={} started_at={started_at}",
                start.elapsed().as_millis()
            ));
            log_flush(&mut log, outcome, seq, start.elapsed().as_millis());
            next_gen += seg_ms;
        }
        if elapsed >= next_tick {
            let outcome = writer.maybe_flush_at(now).map_err(|e| e.to_string())?;
            log_flush(&mut log, outcome, seq, start.elapsed().as_millis());
            while next_tick <= elapsed {
                next_tick += Duration::from_millis(flush_tick_ms);
            }
        }
        let remaining = dur.saturating_sub(start.elapsed());
        let sleep_for = Duration::from_millis(2).min(remaining);
        if !sleep_for.is_zero() {
            thread::sleep(sleep_for);
        }
    }

    // 先提交剩余缓冲并记录此刻 WAL 大小（此时尚未 checkpoint/截断），再标记正常退出。
    let shutdown_outcome = writer.flush().map_err(|e| e.to_string())?;
    log_flush(&mut log, shutdown_outcome, seq, start.elapsed().as_millis());
    writer.store().end_run().map_err(|e| e.to_string())?;
    let stats = writer.stats().clone();
    log.line(&format!(
        "DONE generated={seq} flushed_segments={} flush_batches={} failed_flushes={} max_batch={} avg_flush_us={:.1} max_flush_us={} pending={}",
        stats.flushed_segments,
        stats.flush_batches,
        stats.failed_flushes,
        stats.max_batch_segments,
        stats.avg_flush_us(),
        stats.max_flush_us,
        writer.pending_len()
    ));
    Ok(())
}

// ---------- simulate-half-txn (kill mid-transaction) ----------

fn cmd_simulate_half_txn(args: &Args) -> Result<(), String> {
    let dbp = db_path(args)?;
    let sleep_ms = args.u64_opt("--sleep-ms", 60_000)?;
    let log_path = args.opt("--log").map(PathBuf::from);
    let mut log = EventLog::new(log_path.as_deref())?;

    // 确保 schema 存在；结束一轮空 run，保证不残留 run_marker。
    {
        let cfg = storage_config(args, &dbp);
        let store = Store::open(&dbp, &cfg).map_err(|e| e.to_string())?;
        store.end_run().map_err(|e| e.to_string())?;
    }
    let conn = Connection::open(&dbp).map_err(|e| e.to_string())?;
    db::configure(&conn, 5000).map_err(|e| e.to_string())?;
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| e.to_string())?;
    let now = now_unix_sec();
    conn.execute(
        "INSERT INTO process(name, group_kind, group_label, display_name, image_path, icon_path, first_seen_at, last_seen_at, hidden)
         VALUES ('SimHalf.exe', 'background', NULL, 'SimHalf.exe', NULL, NULL, ?1, ?1, 0)",
        rusqlite::params![now],
    )
    .map_err(|e| e.to_string())?;
    let pid: i64 = conn
        .query_row(
            "SELECT id FROM process WHERE name = 'SimHalf.exe' COLLATE NOCASE",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    let started_at = 4_070_908_800i64; // 2099-01-01T00:00:00Z
    conn.execute(
        "INSERT INTO usage_session(process_id, started_at, ended_at, duration_s, day, end_reason, created_at)
         VALUES (?1, ?2, ?3, ?4, '2099-01-01', 'switch', ?5)",
        rusqlite::params![pid, started_at, started_at + 5, 5, now],
    )
    .map_err(|e| e.to_string())?;
    // 故意不写 daily_process_stat、不 COMMIT：留下半写事务等待外部强杀。
    log.line("HALF_TXN_READY");
    thread::sleep(Duration::from_millis(sleep_ms));
    let _ = conn.execute_batch("ROLLBACK");
    log.line("HALF_TXN_ROLLED_BACK");
    Ok(())
}
