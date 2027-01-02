//! `Store`：进程/片段/日汇总/元数据/恢复/查询/重算校验/清空。

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::Serialize;
use uuid::Uuid;

use crate::domain::model::{process_key, ProcessGroupKind, UsageSegment};
use crate::domain::process_resolver::ProcessResolver;
use crate::domain::rules::default_process_rules;

use super::db;
use super::{
    append_log_line, is_valid_day, now_unix_sec, StorageConfig, StorageError, StorageResult,
};

pub const META_INSTALL_ID: &str = "install_id";
pub const META_SCHEMA_VERSION: &str = "schema_version";
pub const META_LAST_FLUSH_AT: &str = "last_flush_at";
pub const META_LAST_CLEANUP_MONTH: &str = "last_cleanup_month";
pub const META_LAST_CLEANUP_AT: &str = "last_cleanup_at";
pub const META_LAST_CLEANUP_DAY: &str = "last_cleanup_deleted_day";
pub const META_CLEANED_DAYS: &str = "cleaned_detail_days";
pub const META_RUN_MARKER: &str = "run_marker";
pub const META_LAST_CLEAN_EXIT_AT: &str = "last_clean_exit_at";
pub const META_LAST_START_AT: &str = "last_start_at";
pub const META_CRASH_COUNT: &str = "crash_count";
pub const META_LAST_CRASH_AT: &str = "last_crash_at";
pub const META_LAST_RECOVERY_AT: &str = "last_recovery_at";
pub const META_LAST_RECOVERY_PREV_MARKER: &str = "last_recovery_prev_marker";
pub const META_LAST_RECOVERY_LAST_FLUSH_AT: &str = "last_recovery_last_flush_at";

fn default_resolver() -> &'static ProcessResolver {
    static RESOLVER: OnceLock<ProcessResolver> = OnceLock::new();
    RESOLVER.get_or_init(|| ProcessResolver::new(default_process_rules(), Vec::<String>::new()))
}

/// 进程元数据（写入 `process` 表；`image_path` 受 `store_process_path` 门控）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessMeta {
    pub name: String,
    pub group_kind: ProcessGroupKind,
    pub group_label: Option<String>,
    pub display_name: String,
    pub image_path: Option<String>,
    pub icon_path: Option<String>,
    pub hidden: bool,
}

impl ProcessMeta {
    /// 仅依据内置规则（不看可见窗口）给出默认分类：应用规则 → 应用；Windows 白名单 → Windows 进程；其余 → 后台进程。
    /// 调用方（采集器/UI）可用真实可见窗口信息通过 `upsert_process` 覆盖。
    pub fn from_name(name: &str) -> Self {
        let trimmed = name.trim();
        let c = default_resolver().classify(trimmed, false);
        Self {
            name: trimmed.to_string(),
            group_kind: c.group_kind,
            group_label: c.group_label,
            display_name: if c.display_name.trim().is_empty() {
                trimmed.to_string()
            } else {
                c.display_name
            },
            image_path: None,
            icon_path: None,
            hidden: c.hidden,
        }
    }
}

/// 显式 upsert 进程（可带完整路径；`store_process_path=false` 时路径不会落盘）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInput {
    pub name: String,
    pub group_kind: ProcessGroupKind,
    pub group_label: Option<String>,
    pub display_name: String,
    pub image_path: Option<String>,
    pub icon_path: Option<String>,
    pub hidden: bool,
    pub seen_at: i64,
}

impl ProcessInput {
    pub fn from_meta(meta: &ProcessMeta, seen_at: i64) -> Self {
        Self {
            name: meta.name.clone(),
            group_kind: meta.group_kind,
            group_label: meta.group_label.clone(),
            display_name: meta.display_name.clone(),
            image_path: meta.image_path.clone(),
            icon_path: meta.icon_path.clone(),
            hidden: meta.hidden,
            seen_at,
        }
    }
}

/// 一次批量追加的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AppendStats {
    pub segments: usize,
    pub processes_touched: usize,
    pub sessions_inserted: usize,
    pub daily_rows_affected: usize,
}

/// 进程表行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProcessRow {
    pub id: i64,
    pub name: String,
    pub group_kind: String,
    pub group_label: Option<String>,
    pub display_name: Option<String>,
    pub image_path: Option<String>,
    pub icon_path: Option<String>,
    pub first_seen_at: i64,
    pub last_seen_at: i64,
    pub hidden: bool,
}

/// 日汇总查询行（含进程展示信息）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DailyStatRow {
    pub day: String,
    pub process_id: i64,
    pub process_name: String,
    pub display_name: Option<String>,
    pub group_kind: String,
    pub group_label: Option<String>,
    pub image_path: Option<String>,
    pub duration_s: i64,
    pub session_cnt: i64,
    pub updated_at: i64,
}

/// 明细片段查询行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsageSessionRow {
    pub id: i64,
    pub process_id: i64,
    pub process_name: String,
    pub started_at: i64,
    pub ended_at: i64,
    pub duration_s: i64,
    pub day: String,
    pub end_reason: String,
    pub created_at: i64,
    /// 仅当 `store_process_path=true` 写入过时非空；导出默认不包含。
    pub image_path: Option<String>,
}

/// 异常退出恢复报告（启动时发现上一轮遗留 `run_marker`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecoveryReport {
    pub previous_marker: String,
    pub previous_run_started_at: Option<i64>,
    pub last_flush_at: Option<i64>,
    pub recovered_at: i64,
    /// `recovered_at - last_flush_at`：未落盘已关闭片段的墙上时间上界；不伪造任何时长。
    pub lost_window_upper_bound_s: Option<i64>,
    pub crash_count: u32,
}

/// 日汇总重算不一致项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifyMismatch {
    pub process_id: i64,
    pub process_name: String,
    pub kind: String,
    pub detail_duration_s: i64,
    pub daily_duration_s: i64,
    pub detail_session_cnt: i64,
    pub daily_session_cnt: i64,
}

/// 单日明细与日汇总重算校验结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifyReport {
    pub day: String,
    pub ok: bool,
    /// 该日明细已被月度清理（仅剩日汇总），此时跳过逐进程重算。
    pub detail_cleaned: bool,
    pub detail_duration_s: i64,
    pub detail_session_cnt: i64,
    pub daily_duration_s: i64,
    pub daily_session_cnt: i64,
    pub daily_row_count: usize,
    pub mismatches: Vec<VerifyMismatch>,
}

/// 存储入口：持有一个 SQLite 连接。
///
/// `Store::open` 为跟踪器模式（写入/清除 `run_marker`，检测异常退出）；
/// `Store::open_existing` 为工具模式（查询/导出/清理，不触碰 `run_marker`）。
pub struct Store {
    db_path: PathBuf,
    conn: Option<Connection>,
    config: StorageConfig,
    recovery: Option<RecoveryReport>,
    track_run: bool,
}

impl Store {
    /// 以跟踪器身份打开/创建数据库：迁移、生成 `install_id`、检测上次异常退出并写入本轮 `run_marker`。
    pub fn open(path: impl AsRef<Path>, config: &StorageConfig) -> StorageResult<Self> {
        Self::open_internal(path.as_ref(), config, true, false)
    }

    /// 以工具身份打开已存在的数据库：不写 `run_marker`、不做异常退出判定。
    pub fn open_existing(path: impl AsRef<Path>, config: &StorageConfig) -> StorageResult<Self> {
        Self::open_internal(path.as_ref(), config, false, true)
    }

    fn open_internal(
        path: &Path,
        config: &StorageConfig,
        track_run: bool,
        must_exist: bool,
    ) -> StorageResult<Self> {
        let conn = if must_exist {
            db::open_existing_connection(path, config.busy_timeout_ms)?
        } else {
            db::open_connection(path, config.busy_timeout_ms)?
        };
        db::migrate(&conn)?;
        ensure_install_id(&conn)?;
        let recovery = if track_run {
            begin_run(&conn, config)?
        } else {
            None
        };
        Ok(Self {
            db_path: path.to_path_buf(),
            conn: Some(conn),
            config: config.clone(),
            recovery,
            track_run,
        })
    }

    pub fn path(&self) -> &Path {
        &self.db_path
    }

    pub fn config(&self) -> &StorageConfig {
        &self.config
    }

    /// 本轮打开时是否检测到上一轮异常退出（仅 `Store::open` 可能为 Some）。
    pub fn recovery_report(&self) -> Option<&RecoveryReport> {
        self.recovery.as_ref()
    }

    pub(crate) fn conn(&self) -> &Connection {
        self.conn
            .as_ref()
            .expect("Store connection is closed (clear_all in progress)")
    }

    // ---------- meta ----------

    pub fn meta_get(&self, key: &str) -> StorageResult<Option<String>> {
        meta_get_conn(self.conn(), key)
    }

    pub fn meta_set(&self, key: &str, value: &str) -> StorageResult<()> {
        meta_set_conn(self.conn(), key, value)
    }

    pub fn meta_delete(&self, key: &str) -> StorageResult<()> {
        self.conn()
            .execute("DELETE FROM meta WHERE k = ?1", params![key])?;
        Ok(())
    }

    pub fn meta_all(&self) -> StorageResult<Vec<(String, String)>> {
        let mut stmt = self
            .conn()
            .prepare("SELECT k, v FROM meta ORDER BY k ASC")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn install_id(&self) -> StorageResult<String> {
        self.meta_get(META_INSTALL_ID)?
            .ok_or_else(|| StorageError::InvalidData("meta.install_id missing".to_string()))
    }

    pub fn last_flush_at(&self) -> StorageResult<Option<i64>> {
        Ok(self
            .meta_get(META_LAST_FLUSH_AT)?
            .and_then(|v| v.parse::<i64>().ok()))
    }

    pub fn meta_get_i64(&self, key: &str) -> StorageResult<Option<i64>> {
        Ok(self.meta_get(key)?.and_then(|v| v.parse::<i64>().ok()))
    }

    // ---------- run marker / recovery ----------

    /// 正常退出：清除本轮 `run_marker`，记录 `last_clean_exit_at`。
    pub fn end_run(&self) -> StorageResult<()> {
        let now = now_unix_sec();
        self.meta_delete(META_RUN_MARKER)?;
        self.meta_set(META_LAST_CLEAN_EXIT_AT, &now.to_string())?;
        // 正常退出时尽量把 WAL 合并回主库并截断（有其它连接时可能 busy，忽略）。
        let _ = db::wal_checkpoint_truncate(self.conn());
        Ok(())
    }

    pub fn has_run_marker(&self) -> StorageResult<bool> {
        Ok(self.meta_get(META_RUN_MARKER)?.is_some())
    }

    // ---------- process ----------

    /// 显式写入/更新进程元数据与 `last_seen_at`；`first_seen_at` 保留首次值。
    pub fn upsert_process(&self, input: &ProcessInput) -> StorageResult<i64> {
        let name = input.name.trim();
        if name.is_empty() {
            return Err(StorageError::InvalidData(
                "process name is empty".to_string(),
            ));
        }
        let image_path = if self.config.store_process_path {
            input.image_path.clone()
        } else {
            None
        };
        let sql = "INSERT INTO process(
                        name, group_kind, group_label, display_name, image_path, icon_path,
                        first_seen_at, last_seen_at, hidden
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8)
                    ON CONFLICT(name) DO UPDATE SET
                        group_kind = excluded.group_kind,
                        group_label = excluded.group_label,
                        display_name = excluded.display_name,
                        image_path = CASE WHEN ?9 = 1 THEN excluded.image_path ELSE process.image_path END,
                        icon_path = COALESCE(excluded.icon_path, process.icon_path),
                        last_seen_at = MAX(process.last_seen_at, excluded.last_seen_at),
                        hidden = excluded.hidden
                    RETURNING id";
        let id: i64 = self.conn().query_row(
            sql,
            params![
                name,
                input.group_kind.as_str(),
                input.group_label,
                input.display_name,
                image_path,
                input.icon_path,
                input.seen_at,
                input.hidden as i64,
                self.config.store_process_path as i64,
            ],
            |r| r.get(0),
        )?;
        Ok(id)
    }

    pub fn get_process_by_name(&self, name: &str) -> StorageResult<Option<ProcessRow>> {
        let row = self
            .conn()
            .query_row(
                "SELECT id, name, group_kind, group_label, display_name, image_path, icon_path,
                        first_seen_at, last_seen_at, hidden
                 FROM process WHERE name = ?1 COLLATE NOCASE",
                params![name.trim()],
                map_process_row,
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_processes(&self) -> StorageResult<Vec<ProcessRow>> {
        let mut stmt = self.conn().prepare(
            "SELECT id, name, group_kind, group_label, display_name, image_path, icon_path,
                    first_seen_at, last_seen_at, hidden
             FROM process ORDER BY name COLLATE NOCASE ASC",
        )?;
        let rows = stmt
            .query_map([], map_process_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    // ---------- batch append ----------

    /// 批量追加片段（未指定时间戳时用当前时间更新 `meta.last_flush_at`）。
    pub fn append_segments(&self, segments: &[UsageSegment]) -> StorageResult<AppendStats> {
        self.append_segments_at(segments, now_unix_sec())
    }

    /// 在单个 `BEGIN IMMEDIATE` 事务内完成：进程 ensure、片段批量 INSERT、日汇总 UPSERT、`meta.last_flush_at`。
    /// 任一片段校验失败或 SQL 失败则整批回滚，不留半写数据。
    pub fn append_segments_at(
        &self,
        segments: &[UsageSegment],
        now: i64,
    ) -> StorageResult<AppendStats> {
        validate_segments(segments)?;
        if segments.is_empty() {
            return Ok(AppendStats::default());
        }

        // 本批涉及的进程（按小写名归并，BTreeMap 保证插入顺序稳定）。
        struct ProcAcc {
            meta: ProcessMeta,
            first_seen_at: i64,
            last_seen_at: i64,
        }
        let mut procs: BTreeMap<String, ProcAcc> = BTreeMap::new();
        for seg in segments {
            let key = process_key(&seg.process_name);
            let entry = procs.entry(key).or_insert_with(|| ProcAcc {
                meta: ProcessMeta::from_name(&seg.process_name),
                first_seen_at: seg.started_at,
                last_seen_at: seg.ended_at,
            });
            entry.first_seen_at = entry.first_seen_at.min(seg.started_at);
            entry.last_seen_at = entry.last_seen_at.max(seg.ended_at);
        }

        let conn = self.conn();
        let store_path = self.config.store_process_path;
        with_immediate_tx(conn, |tx| {
            let mut ids: BTreeMap<String, i64> = BTreeMap::new();
            for (key, acc) in &procs {
                let id = ensure_process_conn(
                    tx,
                    &acc.meta,
                    acc.first_seen_at,
                    acc.last_seen_at,
                    store_path,
                )?;
                ids.insert(key.clone(), id);
            }

            let mut insert_session = tx.prepare(
                "INSERT INTO usage_session(
                    process_id, started_at, ended_at, duration_s, day, end_reason, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            let mut upsert_daily = tx.prepare(
                "INSERT INTO daily_process_stat(day, process_id, duration_s, session_cnt, updated_at)
                 VALUES (?1, ?2, ?3, 1, ?4)
                 ON CONFLICT(day, process_id) DO UPDATE SET
                    duration_s = daily_process_stat.duration_s + excluded.duration_s,
                    session_cnt = daily_process_stat.session_cnt + 1,
                    updated_at = excluded.updated_at",
            )?;

            let mut stats = AppendStats {
                segments: segments.len(),
                processes_touched: procs.len(),
                sessions_inserted: 0,
                daily_rows_affected: 0,
            };
            for seg in segments {
                let key = process_key(&seg.process_name);
                let pid = ids
                    .get(&key)
                    .copied()
                    .ok_or_else(|| StorageError::InvalidData("process id missing".to_string()))?;
                insert_session.execute(params![
                    pid,
                    seg.started_at,
                    seg.ended_at,
                    seg.duration_s as i64,
                    seg.day,
                    seg.end_reason.as_str(),
                    now,
                ])?;
                upsert_daily.execute(params![seg.day, pid, seg.duration_s as i64, now])?;
                stats.sessions_inserted += 1;
                stats.daily_rows_affected += 1;
            }

            meta_set_conn(tx, META_LAST_FLUSH_AT, &now.to_string())?;
            Ok(stats)
        })
    }

    // ---------- queries ----------

    pub fn daily_stats(&self, day: &str) -> StorageResult<Vec<DailyStatRow>> {
        self.daily_stats_filtered(Some(day), Some(day))
    }

    /// 按日期范围查询日汇总（闭区间；None 表示不限）。按天升序、时长降序、进程名升序。
    pub fn daily_stats_filtered(
        &self,
        from_day: Option<&str>,
        to_day: Option<&str>,
    ) -> StorageResult<Vec<DailyStatRow>> {
        let mut sql = String::from(
            "SELECT d.day, d.process_id, p.name, p.display_name, p.group_kind, p.group_label,
                    p.image_path, d.duration_s, d.session_cnt, d.updated_at
             FROM daily_process_stat d
             JOIN process p ON p.id = d.process_id",
        );
        let mut clauses: Vec<String> = Vec::new();
        let mut args: Vec<Value> = Vec::new();
        if let Some(from) = from_day {
            args.push(Value::Text(from.to_string()));
            clauses.push(format!("d.day >= ?{}", args.len()));
        }
        if let Some(to) = to_day {
            args.push(Value::Text(to.to_string()));
            clauses.push(format!("d.day <= ?{}", args.len()));
        }
        if !clauses.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&clauses.join(" AND "));
        }
        sql.push_str(" ORDER BY d.day ASC, d.duration_s DESC, p.name COLLATE NOCASE ASC");
        let mut stmt = self.conn().prepare(&sql)?;
        let rows = stmt
            .query_map(params_from_iter(args.iter()), |r| {
                Ok(DailyStatRow {
                    day: r.get(0)?,
                    process_id: r.get(1)?,
                    process_name: r.get(2)?,
                    display_name: r.get(3)?,
                    group_kind: r.get(4)?,
                    group_label: r.get(5)?,
                    image_path: r.get(6)?,
                    duration_s: r.get(7)?,
                    session_cnt: r.get(8)?,
                    updated_at: r.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn sessions_for_day(&self, day: &str) -> StorageResult<Vec<UsageSessionRow>> {
        self.sessions_filtered(Some(day), Some(day), None)
    }

    /// 某日各进程在 `usage_session` 中的最早片段开始时间（UTC 秒），按进程名返回。
    ///
    /// 仅用于启动时恢复「今日第一次开始使用时刻」；若该日明细已被月度清理则返回空。
    pub fn daily_first_started_at(&self, day: &str) -> StorageResult<Vec<(String, i64)>> {
        let mut stmt = self.conn().prepare(
            "SELECT p.name, MIN(s.started_at)
             FROM usage_session s
             JOIN process p ON p.id = s.process_id
             WHERE s.day = ?1
             GROUP BY s.process_id, p.name",
        )?;
        let rows = stmt
            .query_map(params![day], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 按日期范围/进程名（不区分大小写）查询明细片段；按开始时间升序。
    pub fn sessions_filtered(
        &self,
        from_day: Option<&str>,
        to_day: Option<&str>,
        process_name: Option<&str>,
    ) -> StorageResult<Vec<UsageSessionRow>> {
        let mut sql = String::from(
            "SELECT s.id, s.process_id, p.name, s.started_at, s.ended_at, s.duration_s,
                    s.day, s.end_reason, s.created_at, p.image_path
             FROM usage_session s
             JOIN process p ON p.id = s.process_id",
        );
        let mut clauses: Vec<String> = Vec::new();
        let mut args: Vec<Value> = Vec::new();
        if let Some(from) = from_day {
            args.push(Value::Text(from.to_string()));
            clauses.push(format!("s.day >= ?{}", args.len()));
        }
        if let Some(to) = to_day {
            args.push(Value::Text(to.to_string()));
            clauses.push(format!("s.day <= ?{}", args.len()));
        }
        if let Some(name) = process_name {
            args.push(Value::Text(process_key(name)));
            clauses.push(format!("lower(p.name) = ?{}", args.len()));
        }
        if !clauses.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&clauses.join(" AND "));
        }
        sql.push_str(" ORDER BY s.started_at ASC, s.id ASC");
        let mut stmt = self.conn().prepare(&sql)?;
        let rows = stmt
            .query_map(params_from_iter(args.iter()), |r| {
                Ok(UsageSessionRow {
                    id: r.get(0)?,
                    process_id: r.get(1)?,
                    process_name: r.get(2)?,
                    started_at: r.get(3)?,
                    ended_at: r.get(4)?,
                    duration_s: r.get(5)?,
                    day: r.get(6)?,
                    end_reason: r.get(7)?,
                    created_at: r.get(8)?,
                    image_path: r.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn total_duration_for_day(&self, day: &str) -> StorageResult<i64> {
        let total: i64 = self.conn().query_row(
            "SELECT COALESCE(SUM(duration_s), 0) FROM daily_process_stat WHERE day = ?1",
            params![day],
            |r| r.get(0),
        )?;
        Ok(total)
    }

    pub fn total_duration_all(&self) -> StorageResult<i64> {
        let total: i64 = self.conn().query_row(
            "SELECT COALESCE(SUM(duration_s), 0) FROM daily_process_stat",
            [],
            |r| r.get(0),
        )?;
        Ok(total)
    }

    pub fn oldest_detail_day(&self) -> StorageResult<Option<String>> {
        let day: Option<String> = self
            .conn()
            .query_row("SELECT MIN(day) FROM usage_session", [], |r| r.get(0))
            .optional()?
            .flatten();
        Ok(day)
    }

    pub fn detail_days(&self) -> StorageResult<Vec<String>> {
        let mut stmt = self
            .conn()
            .prepare("SELECT DISTINCT day FROM usage_session ORDER BY day ASC")?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn all_days(&self) -> StorageResult<Vec<String>> {
        let mut stmt = self.conn().prepare(
            "SELECT day FROM daily_process_stat
             UNION
             SELECT day FROM usage_session
             ORDER BY day ASC",
        )?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn count_processes(&self) -> StorageResult<i64> {
        count_query(self.conn(), "SELECT COUNT(*) FROM process")
    }

    pub fn count_sessions(&self) -> StorageResult<i64> {
        count_query(self.conn(), "SELECT COUNT(*) FROM usage_session")
    }

    pub fn count_daily_rows(&self) -> StorageResult<i64> {
        count_query(self.conn(), "SELECT COUNT(*) FROM daily_process_stat")
    }

    pub fn count_detail_days(&self) -> StorageResult<i64> {
        count_query(self.conn(), "SELECT COUNT(DISTINCT day) FROM usage_session")
    }

    /// 明细片段的 `(MIN(started_at), MAX(started_at))`。
    pub fn min_max_session_started_at(&self) -> StorageResult<(Option<i64>, Option<i64>)> {
        let row: (Option<i64>, Option<i64>) = self.conn().query_row(
            "SELECT MIN(started_at), MAX(started_at) FROM usage_session",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(row)
    }

    pub fn cleaned_days(&self) -> StorageResult<Vec<String>> {
        Ok(self
            .meta_get(META_CLEANED_DAYS)?
            .map(|s| {
                s.split(',')
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default())
    }

    // ---------- verification ----------

    /// 用 `usage_session` 重算指定日的各进程时长/片段数，与 `daily_process_stat` 比对。
    ///
    /// 若该日明细已被月度清理（`cleaned_detail_days` 含该日且明细为空），则按"仅剩日汇总"通过。
    pub fn verify_day(&self, day: &str) -> StorageResult<VerifyReport> {
        if !is_valid_day(day) {
            return Err(StorageError::InvalidData(format!("invalid day '{day}'")));
        }
        // process_id -> (name, duration_s, session_cnt)
        let mut detail: BTreeMap<i64, (String, i64, i64)> = BTreeMap::new();
        {
            let mut stmt = self.conn().prepare(
                "SELECT s.process_id,
                        COALESCE(p.name, '[process_id ' || s.process_id || ']'),
                        SUM(s.duration_s), COUNT(*)
                 FROM usage_session s
                 LEFT JOIN process p ON p.id = s.process_id
                 WHERE s.day = ?1
                 GROUP BY s.process_id",
            )?;
            let rows = stmt
                .query_map(params![day], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (pid, name, dur, cnt) in rows {
                detail.insert(pid, (name, dur, cnt));
            }
        }
        let mut daily: BTreeMap<i64, (String, i64, i64)> = BTreeMap::new();
        {
            let mut stmt = self.conn().prepare(
                "SELECT d.process_id,
                        COALESCE(p.name, '[process_id ' || d.process_id || ']'),
                        d.duration_s, d.session_cnt
                 FROM daily_process_stat d
                 LEFT JOIN process p ON p.id = d.process_id
                 WHERE d.day = ?1",
            )?;
            let rows = stmt
                .query_map(params![day], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (pid, name, dur, cnt) in rows {
                daily.insert(pid, (name, dur, cnt));
            }
        }

        let detail_duration_s: i64 = detail.values().map(|(_, d, _)| *d).sum();
        let detail_session_cnt: i64 = detail.values().map(|(_, _, c)| *c).sum();
        let daily_duration_s: i64 = daily.values().map(|(_, d, _)| *d).sum();
        let daily_session_cnt: i64 = daily.values().map(|(_, _, c)| *c).sum();

        if detail.is_empty() && !daily.is_empty() {
            let cleaned_days = self.cleaned_days()?;
            if cleaned_days.iter().any(|d| d == day) {
                return Ok(VerifyReport {
                    day: day.to_string(),
                    ok: true,
                    detail_cleaned: true,
                    detail_duration_s: 0,
                    detail_session_cnt: 0,
                    daily_duration_s,
                    daily_session_cnt,
                    daily_row_count: daily.len(),
                    mismatches: Vec::new(),
                });
            }
        }

        let mut keys: Vec<i64> = detail.keys().chain(daily.keys()).copied().collect();
        keys.sort_unstable();
        keys.dedup();
        let mut mismatches = Vec::new();
        for pid in keys {
            let (d_name, dd, dc) = detail
                .get(&pid)
                .cloned()
                .unwrap_or_else(|| ("".to_string(), 0, 0));
            let (s_name, sd, sc) = daily
                .get(&pid)
                .cloned()
                .unwrap_or_else(|| ("".to_string(), 0, 0));
            if dd == sd && dc == sc {
                continue;
            }
            let name = if !d_name.is_empty() { d_name } else { s_name };
            let kind = if dd == 0 && sd > 0 {
                "missing_in_detail"
            } else if sd == 0 && dd > 0 {
                "missing_in_daily"
            } else if dd != sd {
                "duration_mismatch"
            } else {
                "count_mismatch"
            };
            mismatches.push(VerifyMismatch {
                process_id: pid,
                process_name: name,
                kind: kind.to_string(),
                detail_duration_s: dd,
                daily_duration_s: sd,
                detail_session_cnt: dc,
                daily_session_cnt: sc,
            });
        }

        Ok(VerifyReport {
            day: day.to_string(),
            ok: mismatches.is_empty(),
            detail_cleaned: false,
            detail_duration_s,
            detail_session_cnt,
            daily_duration_s,
            daily_session_cnt,
            daily_row_count: daily.len(),
            mismatches,
        })
    }

    pub fn verify_all_days(&self) -> StorageResult<Vec<VerifyReport>> {
        let mut reports = Vec::new();
        for day in self.all_days()? {
            reports.push(self.verify_day(&day)?);
        }
        Ok(reports)
    }

    // ---------- maintenance ----------

    pub fn integrity_check(&self) -> StorageResult<String> {
        db::integrity_check(self.conn())
    }

    pub fn checkpoint(&self) -> StorageResult<(i64, i64, i64)> {
        db::wal_checkpoint_truncate(self.conn())
    }

    /// 清空全部数据：关闭连接、删除 `data.db`（含 `-wal`/`-shm`/`-journal`）并重建 schema。
    pub fn clear_all(&mut self) -> StorageResult<()> {
        let old = self.conn.take();
        drop(old);

        let mut candidates = vec![self.db_path.clone()];
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut s = self.db_path.as_os_str().to_os_string();
            s.push(suffix);
            candidates.push(PathBuf::from(s));
        }
        for p in &candidates {
            match fs::remove_file(p) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }

        let conn = db::open_connection(&self.db_path, self.config.busy_timeout_ms)?;
        db::migrate(&conn)?;
        ensure_install_id(&conn)?;
        self.conn = Some(conn);
        if self.track_run {
            let recovery = begin_run(self.conn(), &self.config)?;
            self.recovery = recovery;
        } else {
            self.recovery = None;
        }
        Ok(())
    }
}

// ---------- internal helpers ----------

fn map_process_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProcessRow> {
    Ok(ProcessRow {
        id: r.get(0)?,
        name: r.get(1)?,
        group_kind: r.get(2)?,
        group_label: r.get(3)?,
        display_name: r.get(4)?,
        image_path: r.get(5)?,
        icon_path: r.get(6)?,
        first_seen_at: r.get(7)?,
        last_seen_at: r.get(8)?,
        hidden: r.get::<_, i64>(9)? != 0,
    })
}

fn count_query(conn: &Connection, sql: &str) -> StorageResult<i64> {
    let n: i64 = conn.query_row(sql, [], |r| r.get(0))?;
    Ok(n)
}

pub(crate) fn meta_get_conn(conn: &Connection, key: &str) -> StorageResult<Option<String>> {
    let v = conn
        .query_row("SELECT v FROM meta WHERE k = ?1", params![key], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(v)
}

pub(crate) fn meta_set_conn(conn: &Connection, key: &str, value: &str) -> StorageResult<()> {
    conn.execute(
        "INSERT INTO meta(k, v) VALUES (?1, ?2)
         ON CONFLICT(k) DO UPDATE SET v = excluded.v",
        params![key, value],
    )?;
    Ok(())
}

pub(crate) fn with_immediate_tx<T>(
    conn: &Connection,
    f: impl FnOnce(&Connection) -> StorageResult<T>,
) -> StorageResult<T> {
    conn.execute_batch("BEGIN IMMEDIATE")?;
    match f(conn) {
        Ok(v) => {
            if let Err(e) = conn.execute_batch("COMMIT") {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e.into());
            }
            Ok(v)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

fn ensure_install_id(conn: &Connection) -> StorageResult<()> {
    if meta_get_conn(conn, META_INSTALL_ID)?.is_none() {
        meta_set_conn(conn, META_INSTALL_ID, &Uuid::new_v4().to_string())?;
    }
    Ok(())
}

fn begin_run(conn: &Connection, config: &StorageConfig) -> StorageResult<Option<RecoveryReport>> {
    let now = now_unix_sec();
    let prev_marker = meta_get_conn(conn, META_RUN_MARKER)?;
    let last_flush_at =
        meta_get_conn(conn, META_LAST_FLUSH_AT)?.and_then(|v| v.parse::<i64>().ok());

    let mut report = None;
    if let Some(previous_marker) = prev_marker {
        let crash_count = meta_get_conn(conn, META_CRASH_COUNT)?
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(0)
            .saturating_add(1);
        let previous_run_started_at = previous_marker
            .split(':')
            .nth(1)
            .and_then(|s| s.parse::<i64>().ok());
        let lost_window_upper_bound_s = last_flush_at.map(|t| (now - t).max(0));
        meta_set_conn(conn, META_CRASH_COUNT, &crash_count.to_string())?;
        meta_set_conn(conn, META_LAST_CRASH_AT, &now.to_string())?;
        meta_set_conn(conn, META_LAST_RECOVERY_AT, &now.to_string())?;
        meta_set_conn(conn, META_LAST_RECOVERY_PREV_MARKER, &previous_marker)?;
        if let Some(t) = last_flush_at {
            meta_set_conn(conn, META_LAST_RECOVERY_LAST_FLUSH_AT, &t.to_string())?;
        }
        let r = RecoveryReport {
            previous_marker,
            previous_run_started_at,
            last_flush_at,
            recovered_at: now,
            lost_window_upper_bound_s,
            crash_count,
        };
        append_log_line(
            config,
            &format!(
                "abnormal exit detected: previous_marker={} last_flush_at={:?} lost_window_upper_bound_s={:?} crash_count={}; unflushed segments discarded, no duration fabricated",
                r.previous_marker, r.last_flush_at, r.lost_window_upper_bound_s, r.crash_count
            ),
        );
        report = Some(r);
    }

    let marker = format!("{}:{}:{}", std::process::id(), now, Uuid::new_v4());
    meta_set_conn(conn, META_RUN_MARKER, &marker)?;
    meta_set_conn(conn, META_LAST_START_AT, &now.to_string())?;
    Ok(report)
}

fn ensure_process_conn(
    conn: &Connection,
    meta: &ProcessMeta,
    first_seen_at: i64,
    last_seen_at: i64,
    store_process_path: bool,
) -> StorageResult<i64> {
    let image_path = if store_process_path {
        meta.image_path.clone()
    } else {
        None
    };
    let id: i64 = conn.query_row(
        "INSERT INTO process(
            name, group_kind, group_label, display_name, image_path, icon_path,
            first_seen_at, last_seen_at, hidden
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(name) DO UPDATE SET
            last_seen_at = MAX(process.last_seen_at, excluded.last_seen_at)
         RETURNING id",
        params![
            meta.name,
            meta.group_kind.as_str(),
            meta.group_label,
            meta.display_name,
            image_path,
            meta.icon_path,
            first_seen_at,
            last_seen_at,
            meta.hidden as i64,
        ],
        |r| r.get(0),
    )?;
    Ok(id)
}

fn validate_segments(segments: &[UsageSegment]) -> StorageResult<()> {
    for (i, seg) in segments.iter().enumerate() {
        if seg.process_name.trim().is_empty() {
            return Err(StorageError::InvalidSegment(format!(
                "segment #{i}: empty process_name"
            )));
        }
        if seg.duration_s == 0 {
            return Err(StorageError::InvalidSegment(format!(
                "segment #{i}: non-positive duration_s"
            )));
        }
        let diff = seg.ended_at.checked_sub(seg.started_at).ok_or_else(|| {
            StorageError::InvalidSegment(format!("segment #{i}: timestamp overflow"))
        })?;
        if diff != seg.duration_s as i64 {
            return Err(StorageError::InvalidSegment(format!(
                "segment #{i}: ended_at - started_at ({diff}) != duration_s ({})",
                seg.duration_s
            )));
        }
        if !is_valid_day(&seg.day) {
            return Err(StorageError::InvalidSegment(format!(
                "segment #{i}: invalid day '{}'",
                seg.day
            )));
        }
    }
    Ok(())
}
