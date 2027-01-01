//! `StorageWriter`：内存写缓冲与批量 flush 策略（方案 4.3）。
//!
//! 策略：
//! - 缓冲达到 `batch_threshold`（默认 30 条）立即提交；
//! - 距上次成功提交达到 `flush_interval_ms`（默认 60 秒）时提交已有缓冲；
//! - 关键事件片段（`idle`/`lock`/`suspend`/`pause`/`exit`）到达时立即提交；
//! - 硬上限保护：缓冲达到 `max_buffered`（默认 500 条）或最老缓冲超过 `max_buffer_age_ms`（默认 5 分钟）必须提交；
//! - 提交失败时把本批放回缓冲头部，按 `retry_backoff_ms` 限流重试，不崩溃、不丢内存缓冲。

use std::time::{Duration, Instant};

use serde::Serialize;

use crate::domain::model::{EndReason, UsageSegment};

use super::repo::Store;
use super::StorageResult;

/// 写缓冲配置。
#[derive(Debug, Clone)]
pub struct WriterConfig {
    /// 定时提交间隔（毫秒）；默认 60_000。
    pub flush_interval_ms: u64,
    /// 缓冲条数阈值；达到即提交；默认 30。
    pub batch_threshold: usize,
    /// 缓冲条数硬上限；达到即强制提交；默认 500。
    pub max_buffered: usize,
    /// 单条缓冲最长停留时间（毫秒）；默认 300_000（5 分钟）。
    pub max_buffer_age_ms: u64,
    /// 提交失败后的重试退避（毫秒）；默认 1000。
    pub retry_backoff_ms: u64,
}

impl Default for WriterConfig {
    fn default() -> Self {
        Self {
            flush_interval_ms: 60_000,
            batch_threshold: 30,
            max_buffered: 500,
            max_buffer_age_ms: 300_000,
            retry_backoff_ms: 1_000,
        }
    }
}

/// 一次 push / maybe_flush / flush 的提交结果。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct FlushOutcome {
    pub flushed: bool,
    pub segments: usize,
    /// 成功提交的批次序号（从 1 开始）；未提交时为 0。
    pub batch_index: u64,
}

/// 写缓冲累计统计。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WriterStats {
    pub pushed: u64,
    pub flushed_segments: u64,
    pub flush_batches: u64,
    pub failed_flushes: u64,
    pub max_batch_segments: usize,
    pub total_flush_us: u64,
    pub max_flush_us: u64,
    pub last_flush_us: u64,
}

impl WriterStats {
    pub fn avg_flush_us(&self) -> f64 {
        if self.flush_batches == 0 {
            0.0
        } else {
            self.total_flush_us as f64 / self.flush_batches as f64
        }
    }
}

struct BufferedSegment {
    segment: UsageSegment,
    enqueued_at: Instant,
}

/// 批量写缓冲器，拥有一个 `Store`。
pub struct StorageWriter {
    store: Store,
    config: WriterConfig,
    buffer: Vec<BufferedSegment>,
    started_at: Instant,
    last_flush_at: Option<Instant>,
    retry_after: Option<Instant>,
    stats: WriterStats,
}

impl StorageWriter {
    pub fn new(store: Store, config: WriterConfig) -> Self {
        Self {
            store,
            config,
            buffer: Vec::new(),
            started_at: Instant::now(),
            last_flush_at: None,
            retry_after: None,
            stats: WriterStats::default(),
        }
    }

    pub fn config(&self) -> &WriterConfig {
        &self.config
    }

    /// 热更新定时提交间隔（毫秒）。
    pub fn set_flush_interval_ms(&mut self, ms: u64) {
        self.config.flush_interval_ms = ms.max(1000);
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn store_mut(&mut self) -> &mut Store {
        &mut self.store
    }

    pub fn stats(&self) -> &WriterStats {
        &self.stats
    }

    pub fn pending_len(&self) -> usize {
        self.buffer.len()
    }

    /// 丢弃尚未提交的缓冲（用于"清空全部数据"时一并丢弃待写片段）。
    pub fn discard_buffer(&mut self) -> usize {
        let n = self.buffer.len();
        self.buffer.clear();
        self.retry_after = None;
        n
    }

    /// 追加片段，使用当前时刻并返回本次是否触发提交。
    pub fn push(&mut self, segment: UsageSegment) -> StorageResult<FlushOutcome> {
        self.push_at(segment, Instant::now())
    }

    /// 追加片段（显式时刻，便于确定性测试）。
    pub fn push_at(&mut self, segment: UsageSegment, now: Instant) -> StorageResult<FlushOutcome> {
        let critical = is_critical_reason(segment.end_reason);
        let enqueued_at = now;
        self.buffer.push(BufferedSegment {
            segment,
            enqueued_at,
        });
        self.stats.pushed += 1;

        let batch_threshold = self.config.batch_threshold.max(1);
        let max_buffered = self.config.max_buffered.max(1);
        let oldest_age_due = self.buffer.first().is_some_and(|b| {
            now.saturating_duration_since(b.enqueued_at)
                >= Duration::from_millis(self.config.max_buffer_age_ms)
        });
        let due = critical
            || self.buffer.len() >= batch_threshold
            || self.buffer.len() >= max_buffered
            || oldest_age_due;
        if due && (critical || self.can_attempt(now)) {
            self.flush_at(now)
        } else {
            Ok(FlushOutcome::default())
        }
    }

    /// 按时间/上限检查是否需要提交（不添加新片段）。
    pub fn maybe_flush(&mut self) -> StorageResult<FlushOutcome> {
        self.maybe_flush_at(Instant::now())
    }

    pub fn maybe_flush_at(&mut self, now: Instant) -> StorageResult<FlushOutcome> {
        if self.buffer.is_empty() || !self.can_attempt(now) {
            return Ok(FlushOutcome::default());
        }
        let base = self.last_flush_at.unwrap_or(self.started_at);
        let time_due = now.saturating_duration_since(base)
            >= Duration::from_millis(self.config.flush_interval_ms);
        let cap_due = self.buffer.len() >= self.config.max_buffered.max(1);
        let age_due = self.buffer.first().is_some_and(|b| {
            now.saturating_duration_since(b.enqueued_at)
                >= Duration::from_millis(self.config.max_buffer_age_ms)
        });
        if time_due || cap_due || age_due {
            self.flush_at(now)
        } else {
            Ok(FlushOutcome::default())
        }
    }

    /// 立即提交当前缓冲（关键事件/退出时调用）；缓冲为空时为空操作。
    pub fn flush(&mut self) -> StorageResult<FlushOutcome> {
        self.flush_at(Instant::now())
    }

    pub fn flush_at(&mut self, now: Instant) -> StorageResult<FlushOutcome> {
        if self.buffer.is_empty() {
            return Ok(FlushOutcome::default());
        }
        let batch = std::mem::take(&mut self.buffer);
        let segments: Vec<UsageSegment> = batch.iter().map(|b| b.segment.clone()).collect();
        let batch_len = segments.len();
        let started = Instant::now();
        match self.store.append_segments(&segments) {
            Ok(_) => {
                let elapsed_us = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
                self.last_flush_at = Some(now);
                self.retry_after = None;
                self.stats.flushed_segments += batch_len as u64;
                self.stats.flush_batches += 1;
                self.stats.max_batch_segments = self.stats.max_batch_segments.max(batch_len);
                self.stats.total_flush_us += elapsed_us;
                self.stats.max_flush_us = self.stats.max_flush_us.max(elapsed_us);
                self.stats.last_flush_us = elapsed_us;
                Ok(FlushOutcome {
                    flushed: true,
                    segments: batch_len,
                    batch_index: self.stats.flush_batches,
                })
            }
            Err(e) => {
                // 放回缓冲头部以保持顺序，等待退避后重试。
                let mut restored = batch;
                restored.append(&mut self.buffer);
                self.buffer = restored;
                self.stats.failed_flushes += 1;
                self.retry_after = Some(now + Duration::from_millis(self.config.retry_backoff_ms));
                Err(e)
            }
        }
    }

    /// 正常关闭：先提交剩余缓冲，再清除 `run_marker`；若提交失败则不标记正常退出。
    pub fn shutdown(&mut self) -> StorageResult<FlushOutcome> {
        self.shutdown_at(Instant::now())
    }

    pub fn shutdown_at(&mut self, now: Instant) -> StorageResult<FlushOutcome> {
        let outcome = self.flush_at(now)?;
        self.store.end_run()?;
        Ok(outcome)
    }

    fn can_attempt(&self, now: Instant) -> bool {
        match self.retry_after {
            Some(t) => now >= t,
            None => true,
        }
    }
}

/// 关键事件：到达即立刻提交，缩短崩溃丢失窗口。
pub fn is_critical_reason(reason: EndReason) -> bool {
    matches!(
        reason,
        EndReason::Idle | EndReason::Lock | EndReason::Suspend | EndReason::Pause | EndReason::Exit
    )
}
