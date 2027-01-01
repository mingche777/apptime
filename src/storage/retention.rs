//! 月度自动清理（方案 4.5 / F17）：
//!
//! - 每月最多执行一次：比较 `meta.last_cleanup_month` 与当前本地月份 `YYYY-MM`；
//! - 每次只删除 `usage_session` 中**最早一个 `day`** 的全部明细片段（固定 1 天）；
//! - `daily_process_stat` 日汇总保留；被清理的日记录到 `meta.cleaned_detail_days` 供重算校验识别；
//! - 删除明细与更新 `meta.last_cleanup_month` 在同一 `BEGIN IMMEDIATE` 事务内；
//! - 明细为空时仍标记本月已清理（空跑），不报错；
//! - `auto_cleanup=false` 时不清理、不更新 `last_cleanup_month`。

use rusqlite::params;
use serde::Serialize;

use super::repo::{
    meta_get_conn, meta_set_conn, with_immediate_tx, Store, META_CLEANED_DAYS,
    META_LAST_CLEANUP_AT, META_LAST_CLEANUP_DAY, META_LAST_CLEANUP_MONTH,
};
use super::{append_log_line, is_valid_month, now_unix_sec, StorageError, StorageResult};

/// 清理配置（对应 `[retention]`）。
#[derive(Debug, Clone)]
pub struct RetentionConfig {
    /// `retention.auto_cleanup`：是否启用自动清理。
    pub auto_cleanup: bool,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self { auto_cleanup: true }
    }
}

/// 一次检查的结果原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupReason {
    /// 自动清理已关闭。
    Disabled,
    /// 当前月份已执行过清理（每月最多一次）。
    AlreadyDoneThisMonth,
    /// 本月首次执行，但已无可删明细（空跑并记录月份）。
    NoDetailData,
    /// 本月首次执行，已删除最早一天明细。
    DeletedEarliestDay,
}

impl CleanupReason {
    pub fn as_str(self) -> &'static str {
        match self {
            CleanupReason::Disabled => "disabled",
            CleanupReason::AlreadyDoneThisMonth => "already_done_this_month",
            CleanupReason::NoDetailData => "no_detail_data",
            CleanupReason::DeletedEarliestDay => "deleted_earliest_day",
        }
    }
}

/// 月度清理结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CleanupResult {
    /// 本月是否执行了清理流程（含空跑）；Disabled/AlreadyDoneThisMonth 为 false。
    pub ran: bool,
    pub reason: CleanupReason,
    pub month: String,
    pub previous_cleanup_month: Option<String>,
    pub new_cleanup_month: Option<String>,
    pub deleted_day: Option<String>,
    pub deleted_sessions: usize,
    /// 被删明细日保留的 `daily_process_stat` 行数。
    pub daily_rows_kept: usize,
    /// 清理后仍保留明细的天数。
    pub detail_days_remaining: usize,
    /// 清理后剩余的明细片段总数。
    pub detail_sessions_remaining: usize,
}

/// 按 `current_local_month`（`YYYY-MM`）判断是否到期并执行清理。
pub fn run_if_due(
    store: &Store,
    current_local_month: &str,
    config: &RetentionConfig,
) -> StorageResult<CleanupResult> {
    if !is_valid_month(current_local_month) {
        return Err(StorageError::InvalidData(format!(
            "invalid month '{current_local_month}' (expected YYYY-MM)"
        )));
    }
    let previous_cleanup_month = store.meta_get(META_LAST_CLEANUP_MONTH)?;

    if !config.auto_cleanup {
        let (detail_days_remaining, detail_sessions_remaining) = detail_counts(store.conn())?;
        return Ok(CleanupResult {
            ran: false,
            reason: CleanupReason::Disabled,
            month: current_local_month.to_string(),
            previous_cleanup_month: previous_cleanup_month.clone(),
            new_cleanup_month: previous_cleanup_month,
            deleted_day: None,
            deleted_sessions: 0,
            daily_rows_kept: 0,
            detail_days_remaining,
            detail_sessions_remaining,
        });
    }

    if previous_cleanup_month.as_deref() == Some(current_local_month) {
        let (detail_days_remaining, detail_sessions_remaining) = detail_counts(store.conn())?;
        return Ok(CleanupResult {
            ran: false,
            reason: CleanupReason::AlreadyDoneThisMonth,
            month: current_local_month.to_string(),
            previous_cleanup_month,
            new_cleanup_month: Some(current_local_month.to_string()),
            deleted_day: None,
            deleted_sessions: 0,
            daily_rows_kept: 0,
            detail_days_remaining,
            detail_sessions_remaining,
        });
    }

    let now = now_unix_sec();
    let tx_result = with_immediate_tx(store.conn(), |tx| {
        let oldest: Option<String> =
            tx.query_row("SELECT MIN(day) FROM usage_session", [], |r| {
                r.get::<_, Option<String>>(0)
            })?;
        if let Some(day) = oldest {
            let deleted_sessions =
                tx.execute("DELETE FROM usage_session WHERE day = ?1", params![day])?;
            let daily_rows_kept: i64 = tx.query_row(
                "SELECT COUNT(*) FROM daily_process_stat WHERE day = ?1",
                params![day],
                |r| r.get(0),
            )?;
            meta_set_conn(tx, META_LAST_CLEANUP_MONTH, current_local_month)?;
            meta_set_conn(tx, META_LAST_CLEANUP_AT, &now.to_string())?;
            meta_set_conn(tx, META_LAST_CLEANUP_DAY, &day)?;
            // 记录已清理明细的日期（供 verify_day 识别"仅剩日汇总"）。
            let mut cleaned: Vec<String> = meta_get_conn(tx, META_CLEANED_DAYS)?
                .map(|s| {
                    s.split(',')
                        .map(str::trim)
                        .filter(|x| !x.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if !cleaned.iter().any(|d| d == &day) {
                cleaned.push(day.clone());
                meta_set_conn(tx, META_CLEANED_DAYS, &cleaned.join(","))?;
            }
            let (days_left, sessions_left) = detail_counts(tx)?;
            Ok((
                CleanupReason::DeletedEarliestDay,
                Some(day),
                deleted_sessions,
                daily_rows_kept as usize,
                days_left,
                sessions_left,
            ))
        } else {
            meta_set_conn(tx, META_LAST_CLEANUP_MONTH, current_local_month)?;
            meta_set_conn(tx, META_LAST_CLEANUP_AT, &now.to_string())?;
            tx.execute(
                "DELETE FROM meta WHERE k = ?1",
                params![META_LAST_CLEANUP_DAY],
            )?;
            Ok((CleanupReason::NoDetailData, None, 0, 0, 0, 0))
        }
    })?;

    let (
        reason,
        deleted_day,
        deleted_sessions,
        daily_rows_kept,
        detail_days_remaining,
        detail_sessions_remaining,
    ) = tx_result;

    // 删除后尽量把 WAL 合并并截断（有其它连接时可能 busy，不视为失败）。
    let _ = store.checkpoint();

    append_log_line(
        store.config(),
        &format!(
            "cleanup month={} reason={} deleted_day={:?} deleted_sessions={} daily_rows_kept={} detail_days_remaining={}",
            current_local_month,
            reason.as_str(),
            deleted_day,
            deleted_sessions,
            daily_rows_kept,
            detail_days_remaining
        ),
    );

    Ok(CleanupResult {
        ran: true,
        reason,
        month: current_local_month.to_string(),
        previous_cleanup_month,
        new_cleanup_month: Some(current_local_month.to_string()),
        deleted_day,
        deleted_sessions,
        daily_rows_kept,
        detail_days_remaining,
        detail_sessions_remaining,
    })
}

fn detail_counts(conn: &rusqlite::Connection) -> StorageResult<(usize, usize)> {
    let days: i64 = conn.query_row("SELECT COUNT(DISTINCT day) FROM usage_session", [], |r| {
        r.get(0)
    })?;
    let sessions: i64 = conn.query_row("SELECT COUNT(*) FROM usage_session", [], |r| r.get(0))?;
    Ok((days as usize, sessions as usize))
}
