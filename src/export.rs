//! CSV 导出（方案 4.5 / F12）：
//!
//! - 汇总 `summary.csv`：day / process_name / display_name / group_kind / group_label / duration_s / session_cnt；
//! - 明细 `sessions.csv`：id / day / process_name / started_at / ended_at / started_at_utc / ended_at_utc /
//!   duration_s / end_reason；
//! - 仅当 `StorageConfig.store_process_path=true` 时追加 `image_path` 列；
//! - 永不包含窗口标题/URL/域名等字段。

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::storage::{format_utc_iso, DailyStatRow, StorageResult, Store, UsageSessionRow};

/// 导出选项：可选日期范围（闭区间）。
#[derive(Debug, Clone, Default)]
pub struct ExportOptions {
    pub from_day: Option<String>,
    pub to_day: Option<String>,
}

/// 导出文件结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExportResult {
    pub summary_path: PathBuf,
    pub detail_path: PathBuf,
    pub summary_rows: usize,
    pub detail_rows: usize,
    pub include_process_path: bool,
}

/// 生成日汇总 CSV 文本。
pub fn summary_csv(store: &Store, opts: &ExportOptions) -> StorageResult<String> {
    let rows = store.daily_stats_filtered(opts.from_day.as_deref(), opts.to_day.as_deref())?;
    Ok(summary_rows_to_csv(
        &rows,
        store.config().store_process_path,
    ))
}

/// 生成明细片段 CSV 文本。
pub fn detail_csv(store: &Store, opts: &ExportOptions) -> StorageResult<String> {
    let rows = store.sessions_filtered(opts.from_day.as_deref(), opts.to_day.as_deref(), None)?;
    Ok(detail_rows_to_csv(&rows, store.config().store_process_path))
}

/// 写出 `summary.csv` 与 `sessions.csv` 到 `out_dir`。
pub fn export_csv_files(
    store: &Store,
    out_dir: &Path,
    opts: &ExportOptions,
) -> StorageResult<ExportResult> {
    let summary_rows =
        store.daily_stats_filtered(opts.from_day.as_deref(), opts.to_day.as_deref())?;
    let detail_rows =
        store.sessions_filtered(opts.from_day.as_deref(), opts.to_day.as_deref(), None)?;
    let include_process_path = store.config().store_process_path;
    let summary = summary_rows_to_csv(&summary_rows, include_process_path);
    let detail = detail_rows_to_csv(&detail_rows, include_process_path);
    fs::create_dir_all(out_dir)?;
    let summary_path = out_dir.join("summary.csv");
    let detail_path = out_dir.join("sessions.csv");
    fs::write(&summary_path, summary.as_bytes())?;
    fs::write(&detail_path, detail.as_bytes())?;
    Ok(ExportResult {
        summary_path,
        detail_path,
        summary_rows: summary_rows.len(),
        detail_rows: detail_rows.len(),
        include_process_path,
    })
}

pub fn summary_rows_to_csv(rows: &[DailyStatRow], include_process_path: bool) -> String {
    let mut out = String::new();
    out.push_str("day,process_name,display_name,group_kind,group_label,duration_s,session_cnt");
    if include_process_path {
        out.push_str(",image_path");
    }
    out.push('\n');
    for r in rows {
        let fields = [
            r.day.clone(),
            r.process_name.clone(),
            r.display_name.clone().unwrap_or_default(),
            r.group_kind.clone(),
            r.group_label.clone().unwrap_or_default(),
            r.duration_s.to_string(),
            r.session_cnt.to_string(),
        ];
        push_csv_row(&mut out, &fields);
        if include_process_path {
            out.push(',');
            out.push_str(&csv_field(r.image_path.as_deref().unwrap_or("")));
        }
        out.push('\n');
    }
    out
}

pub fn detail_rows_to_csv(rows: &[UsageSessionRow], include_process_path: bool) -> String {
    let mut out = String::new();
    out.push_str(
        "id,day,process_name,started_at,ended_at,started_at_utc,ended_at_utc,duration_s,end_reason",
    );
    if include_process_path {
        out.push_str(",image_path");
    }
    out.push('\n');
    for r in rows {
        let fields = [
            r.id.to_string(),
            r.day.clone(),
            r.process_name.clone(),
            r.started_at.to_string(),
            r.ended_at.to_string(),
            format_utc_iso(r.started_at),
            format_utc_iso(r.ended_at),
            r.duration_s.to_string(),
            r.end_reason.clone(),
        ];
        push_csv_row(&mut out, &fields);
        if include_process_path {
            out.push(',');
            out.push_str(&csv_field(r.image_path.as_deref().unwrap_or("")));
        }
        out.push('\n');
    }
    out
}

fn push_csv_row(out: &mut String, fields: &[String]) {
    for (i, f) in fields.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&csv_field(f));
    }
}

/// RFC 4180 风格转义：含逗号/引号/换行的字段加引号，内部引号翻倍。
pub fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}
