//! M2 存储层：SQLite（WAL）schema/迁移、批量写入、崩溃恢复标记、日汇总校验、月度清理与导出。
//!
//! - `db`：连接与 PRAGMA 配置、迁移（`migrations/001_init.sql`）。
//! - `repo`：`Store`（进程/片段/日汇总/元数据/恢复/查询/重算校验/清空）。
//! - `writer`：`StorageWriter` 批量缓冲与 flush 策略（30 条 / 60 秒，硬上限 500 条 / 5 分钟，关键事件立即刷）。
//! - `retention`：每月最多一次、每次仅删除最早一天 `usage_session` 明细，保留日汇总。
//!
//! 时间戳统一使用 Unix 秒（UTC）；`day` 为写入时的本地日历日 `YYYY-MM-DD`。

pub mod db;
pub mod repo;
pub mod retention;
pub mod writer;

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use rusqlite::Error as SqliteError;

pub use repo::{
    AppendStats, DailyStatRow, ProcessInput, ProcessMeta, ProcessRow, RecoveryReport, Store,
    UsageSessionRow, VerifyMismatch, VerifyReport,
};
pub use retention::{run_if_due, CleanupReason, CleanupResult, RetentionConfig};
pub use writer::{FlushOutcome, StorageWriter, WriterConfig, WriterStats};

/// 存储配置（对应方案 4.4 中与存储/隐私/清理相关的项）。
#[derive(Debug, Clone)]
pub struct StorageConfig {
    /// `privacy.store_process_path`：是否允许把完整可执行路径写入 `process.image_path`。默认 false。
    pub store_process_path: bool,
    /// 日志文件路径（异常退出恢复、清理记录）；None 表示不写文件日志。
    pub log_path: Option<PathBuf>,
    /// SQLite busy_timeout（毫秒），默认 5000。
    pub busy_timeout_ms: u64,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            store_process_path: false,
            log_path: None,
            busy_timeout_ms: 5000,
        }
    }
}

/// 存储层错误。
#[derive(Debug)]
pub enum StorageError {
    Io(std::io::Error),
    Sqlite(SqliteError),
    /// 待写入片段非法（空进程名/时长不一致/非正时长/非法日期等）；整批不落库。
    InvalidSegment(String),
    /// 参数或元数据非法。
    InvalidData(String),
    /// 数据库 schema 版本高于当前程序支持版本。
    UnsupportedSchema {
        found: i64,
        supported: i64,
    },
    /// 数据库文件不存在（工具型只读打开时）。
    NotFound(String),
    /// 数据库损坏/完整性检查失败。
    Corrupt(String),
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StorageError::Io(e) => write!(f, "io error: {e}"),
            StorageError::Sqlite(e) => write!(f, "sqlite error: {e}"),
            StorageError::InvalidSegment(msg) => write!(f, "invalid segment: {msg}"),
            StorageError::InvalidData(msg) => write!(f, "invalid data: {msg}"),
            StorageError::UnsupportedSchema { found, supported } => write!(
                f,
                "unsupported schema version {found} (supported: {supported})"
            ),
            StorageError::NotFound(path) => write!(f, "database not found: {path}"),
            StorageError::Corrupt(msg) => write!(f, "corrupt database: {msg}"),
        }
    }
}

impl std::error::Error for StorageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StorageError::Io(e) => Some(e),
            StorageError::Sqlite(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for StorageError {
    fn from(e: std::io::Error) -> Self {
        StorageError::Io(e)
    }
}

impl From<SqliteError> for StorageError {
    fn from(e: SqliteError) -> Self {
        StorageError::Sqlite(e)
    }
}

pub type StorageResult<T> = Result<T, StorageError>;

/// 当前 Unix 秒（UTC）。
pub fn now_unix_sec() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 把 Unix 秒格式化为 UTC ISO-8601（`YYYY-MM-DDTHH:MM:SSZ`）。
pub fn format_utc_iso(utc_sec: i64) -> String {
    let days = utc_sec.div_euclid(86_400);
    let sod = utc_sec.rem_euclid(86_400);
    let (y, m, d) = crate::domain::session_state::civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        y,
        m,
        d,
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

/// 由 UTC 秒 + 本地时区偏移秒得到本地月份 `YYYY-MM`。
pub fn local_month_string(utc_sec: i64, offset_sec: i32) -> String {
    let day = crate::domain::session_state::local_day_string(utc_sec, offset_sec);
    day[..7.min(day.len())].to_string()
}

/// 校验 `YYYY-MM` 月份字符串。
pub fn is_valid_month(month: &str) -> bool {
    let b = month.as_bytes();
    if b.len() != 7 || b[4] != b'-' {
        return false;
    }
    if !b[..4].iter().all(|c| c.is_ascii_digit()) || !b[5..].iter().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let m: u32 = month[5..].parse().unwrap_or(0);
    (1..=12).contains(&m)
}

/// 校验 `YYYY-MM-DD` 日期字符串（基本形状与月份/日期范围）。
pub fn is_valid_day(day: &str) -> bool {
    let b = day.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    if !b[..4].iter().all(|c| c.is_ascii_digit())
        || !b[5..7].iter().all(|c| c.is_ascii_digit())
        || !b[8..].iter().all(|c| c.is_ascii_digit())
    {
        return false;
    }
    let month: u32 = day[5..7].parse().unwrap_or(0);
    let dom: u32 = day[8..].parse().unwrap_or(0);
    (1..=12).contains(&month) && (1..=31).contains(&dom)
}

/// 追加写一行存储日志（尽力而为；失败不影响主流程）。
pub(crate) fn append_log_line(config: &StorageConfig, line: &str) {
    let Some(path) = &config.log_path else {
        return;
    };
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "[{}] {}", format_utc_iso(now_unix_sec()), line);
    }
}
