//! SQLite 连接、PRAGMA 配置与 schema 迁移。

use std::fs;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension};

use super::{StorageError, StorageResult};

/// 当前 schema 版本（对应 `PRAGMA user_version` 与 `meta.schema_version`）。
pub const SCHEMA_VERSION: i64 = 1;

const MIGRATION_001: &str = include_str!("migrations/001_init.sql");

/// 打开（必要时创建）数据库连接并配置 PRAGMA。
///
/// 方案 4.1：SQLite WAL + `synchronous=NORMAL` + `cache_size=-2000` + `temp_store=MEMORY` + `mmap_size=0`。
pub fn open_connection(path: &Path, busy_timeout_ms: u64) -> StorageResult<Connection> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let conn = Connection::open(path)?;
    configure(&conn, busy_timeout_ms)?;
    Ok(conn)
}

/// 打开已存在的数据库（工具型命令使用；不创建新文件）。
pub fn open_existing_connection(path: &Path, busy_timeout_ms: u64) -> StorageResult<Connection> {
    if !path.exists() {
        return Err(StorageError::NotFound(path.display().to_string()));
    }
    let conn = Connection::open(path)?;
    configure(&conn, busy_timeout_ms)?;
    Ok(conn)
}

/// 连接级 PRAGMA 配置。`journal_mode=WAL` 持久化在数据库文件中，其余为连接级。
pub fn configure(conn: &Connection, busy_timeout_ms: u64) -> StorageResult<()> {
    conn.busy_timeout(Duration::from_millis(busy_timeout_ms))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA cache_size = -2000;
         PRAGMA temp_store = MEMORY;
         PRAGMA mmap_size = 0;",
    )?;
    Ok(())
}

/// 执行 schema 迁移（目前仅 v0 → v1）。迁移与 `user_version` 写入在同一事务内。
pub fn migrate(conn: &Connection) -> StorageResult<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version == SCHEMA_VERSION {
        ensure_meta_schema_version(conn)?;
        return Ok(());
    }
    if version > SCHEMA_VERSION {
        return Err(StorageError::UnsupportedSchema {
            found: version,
            supported: SCHEMA_VERSION,
        });
    }
    if version == 0 {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let result = (|| -> StorageResult<()> {
            conn.execute_batch(MIGRATION_001)?;
            conn.execute(
                "INSERT INTO meta(k, v) VALUES ('schema_version', ?1)
                 ON CONFLICT(k) DO UPDATE SET v = excluded.v",
                [SCHEMA_VERSION.to_string()],
            )?;
            conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                conn.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    } else {
        Err(StorageError::UnsupportedSchema {
            found: version,
            supported: SCHEMA_VERSION,
        })
    }
}

fn ensure_meta_schema_version(conn: &Connection) -> StorageResult<()> {
    let current: Option<String> = conn
        .query_row("SELECT v FROM meta WHERE k = 'schema_version'", [], |r| {
            r.get(0)
        })
        .optional()?;
    let expected = SCHEMA_VERSION.to_string();
    if current.as_deref() != Some(expected.as_str()) {
        conn.execute(
            "INSERT INTO meta(k, v) VALUES ('schema_version', ?1)
             ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            [SCHEMA_VERSION.to_string()],
        )?;
    }
    Ok(())
}

/// `PRAGMA integrity_check`，返回 `"ok"` 表示完整。
pub fn integrity_check(conn: &Connection) -> StorageResult<String> {
    let result: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    Ok(result)
}

/// `PRAGMA wal_checkpoint(TRUNCATE)`，返回 `(busy, log_frames, checkpointed_frames)`。
///
/// 有其它连接持有读事务时可能返回 busy=1（不报错）；调用方可在下次再试。
pub fn wal_checkpoint_truncate(conn: &Connection) -> StorageResult<(i64, i64, i64)> {
    let row = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    Ok(row)
}

/// 为测试/迁移检查暴露的当前迁移 SQL（供 schema 断言使用）。
pub fn migration_001_sql() -> &'static str {
    MIGRATION_001
}
