//! 运行时核心：把采集状态机、今日实时累计与存储写入器接在一起（M3）。
//!
//! - `TodayLedger`：今日各进程已关闭片段累计（启动时从 `daily_process_stat` 载入基线，
//!   运行中叠加新关闭片段；跨日自动切换到新一天）；
//! - `TrackerCore`：接收采样（由 `WindowsCollector` 或测试 `FakeCollector` 驱动），产出片段写入
//!   `StorageWriter`，维护 `LiveState`（当前前台进程、今日总时长、进程列表时长列）。
//!
//! 本模块不直接调用 Win32（除类型定义外），可用假采样序列做确定性测试。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::domain::model::{
    process_key, EndReason, Foreground, MonoTime, PidMetrics, ProcessLiveRow, Sample, SessionState,
    UsageSegment,
};
use crate::domain::process_resolver::ProcessResolver;
use crate::domain::session_state::{local_day_string, SessionStateMachine, TimingConfig};
use crate::export::{export_csv_files, ExportOptions, ExportResult};
use crate::live::{CurrentProcessInfo, LiveHandle, LiveState};
use crate::storage::{
    FlushOutcome, ProcessInput, StorageError, StorageResult, StorageWriter, Store,
};

/// 今日累计账本（按进程名小写归并）。
#[derive(Debug, Clone, Default)]
pub struct TodayLedger {
    pub day: String,
    pub offset_sec: i32,
    totals: HashMap<String, u32>,
}

impl TodayLedger {
    /// 从数据库日汇总载入某日基线（用于启动时恢复今日已落库时长）。
    pub fn load(store: &Store, day: &str, offset_sec: i32) -> StorageResult<Self> {
        let mut totals: HashMap<String, u32> = HashMap::new();
        for row in store.daily_stats(day)? {
            let key = process_key(&row.process_name);
            let dur = row.duration_s.max(0).min(u32::MAX as i64) as u32;
            let entry = totals.entry(key).or_insert(0);
            *entry = entry.saturating_add(dur);
        }
        Ok(Self {
            day: day.to_string(),
            offset_sec,
            totals,
        })
    }

    pub fn empty(day: &str, offset_sec: i32) -> Self {
        Self {
            day: day.to_string(),
            offset_sec,
            totals: HashMap::new(),
        }
    }

    pub fn add(&mut self, name: &str, duration_s: u32) {
        let key = process_key(name);
        let entry = self.totals.entry(key).or_insert(0);
        *entry = entry.saturating_add(duration_s);
    }

    pub fn get(&self, name: &str) -> u32 {
        self.totals.get(&process_key(name)).copied().unwrap_or(0)
    }

    pub fn total(&self) -> u32 {
        self.totals
            .values()
            .fold(0u32, |acc, v| acc.saturating_add(*v))
    }

    pub fn process_count(&self) -> usize {
        self.totals.len()
    }

    /// 跨日：载入新一天在库中的基线（通常为空）。
    pub fn roll_to(&mut self, store: &Store, new_day: &str) -> StorageResult<()> {
        let offset = self.offset_sec;
        *self = Self::load(store, new_day, offset)?;
        Ok(())
    }
}

/// 采集/状态机/存储/实时状态的衔接核心。
pub struct TrackerCore {
    machine: SessionStateMachine,
    writer: StorageWriter,
    resolver: ProcessResolver,
    ledger: TodayLedger,
    live: LiveHandle,
    rows: Vec<ProcessLiveRow>,
    last_fg: Option<(u32, String)>,
    last_switch_wall_ms: i64,
    metrics_updated_wall_ms: i64,
    process_snapshot_ms: f64,
    process_count: usize,
    recovery_notice: Option<String>,
    synced_meta: HashSet<String>,
    last_offset_sec: i32,
}

impl TrackerCore {
    /// 创建核心：从库中加载今日基线，并记录异常退出提示（如有）。
    pub fn new(
        writer: StorageWriter,
        resolver: ProcessResolver,
        timing: TimingConfig,
        offset_sec: i32,
        now_unix_sec: i64,
        live: LiveHandle,
        recovery_notice: Option<String>,
    ) -> StorageResult<Self> {
        let machine = SessionStateMachine::new(timing)
            .map_err(|e| StorageError::InvalidData(e.to_string()))?;
        let day = local_day_string(now_unix_sec, offset_sec);
        let ledger = TodayLedger::load(writer.store(), &day, offset_sec)?;
        Ok(Self {
            machine,
            writer,
            resolver,
            ledger,
            live,
            rows: Vec::new(),
            last_fg: None,
            last_switch_wall_ms: 0,
            metrics_updated_wall_ms: 0,
            process_snapshot_ms: 0.0,
            process_count: 0,
            recovery_notice,
            synced_meta: HashSet::new(),
            last_offset_sec: offset_sec,
        })
    }

    pub fn state(&self) -> SessionState {
        self.machine.state()
    }

    pub fn today_day(&self) -> &str {
        &self.ledger.day
    }

    pub fn today_total_s(&self) -> u32 {
        self.ledger.total()
    }

    pub fn current_process(&self) -> Option<&str> {
        self.machine.current_process()
    }

    pub fn today_duration_for(&self, name: &str) -> u32 {
        self.ledger.get(name)
    }

    pub fn store(&self) -> &Store {
        self.writer.store()
    }

    pub fn writer_stats(&self) -> &crate::storage::WriterStats {
        self.writer.stats()
    }

    pub fn pending_segments(&self) -> usize {
        self.writer.pending_len()
    }

    /// 热更新运行配置：计时参数（采样/空闲/媒体豁免）、排除进程列表、写缓冲 flush 间隔。
    pub fn apply_config(&mut self, cfg: &crate::config::Config) -> Result<(), String> {
        self.machine
            .update_timing(cfg.timing_config())
            .map_err(|e| e.to_string())?;
        self.resolver
            .set_excluded(cfg.privacy.exclude_processes.iter().cloned());
        self.writer
            .set_flush_interval_ms(cfg.writer_config().flush_interval_ms);
        Ok(())
    }

    /// 按当前（可热更新的）排除列表与规则归并进程指标行。
    pub fn merge_rows(
        &self,
        metrics: &[crate::domain::model::ProcessMetricInput],
        visible_pids: &HashSet<u32>,
        foreground_pid: Option<u32>,
        foreground_name: Option<&str>,
    ) -> Vec<ProcessLiveRow> {
        self.resolver
            .merge_rows(metrics, visible_pids, foreground_pid, foreground_name)
    }

    /// 处理一帧采样：跨日切分、状态机观察、片段入账并推入写缓冲、元数据同步、按需 flush。
    pub fn observe(&mut self, sample: &Sample) -> StorageResult<()> {
        let mut first_err: Option<StorageError> = None;
        self.last_offset_sec = sample.local_offset_sec;
        let sample_day =
            local_day_string(sample.wall_utc_ms.div_euclid(1000), sample.local_offset_sec);

        // 跨本地日：先结束当前片段（按午夜拆段），切换账本到新一天，再按本次采样重新开启片段。
        if sample_day != self.ledger.day {
            let segs = self.machine.finish(sample.at, EndReason::DayBoundary);
            let offset = self.ledger.offset_sec;
            match TodayLedger::load(self.writer.store(), &sample_day, offset) {
                Ok(mut new_ledger) => {
                    new_ledger.offset_sec = sample.local_offset_sec;
                    self.ledger = new_ledger;
                }
                Err(e) => {
                    // 读库失败时至少把内存账本切到新的一天，避免把新一天时长记到旧日期。
                    self.ledger = TodayLedger::empty(&sample_day, sample.local_offset_sec);
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
            self.apply_segments(segs, &mut first_err);
        }

        let prev_open = self.machine.current_process().map(str::to_string);
        let segs = self.machine.observe(sample);
        self.apply_segments(segs, &mut first_err);
        let cur_open = self.machine.current_process().map(str::to_string);

        if let Foreground::Process { pid, name } = &sample.foreground {
            if cur_open.is_some() {
                self.last_fg = Some((*pid, name.clone()));
            }
        }
        if cur_open.is_some() && prev_open.as_deref() != cur_open.as_deref() {
            self.last_switch_wall_ms = sample.wall_utc_ms;
        }
        if cur_open != prev_open {
            if let Some(name) = cur_open.as_deref() {
                self.sync_process_meta(name, sample.wall_utc_ms.div_euclid(1000));
            }
        }

        if let Err(e) = self.writer.maybe_flush() {
            if first_err.is_none() {
                first_err = Some(e);
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn apply_segments(&mut self, segs: Vec<UsageSegment>, first_err: &mut Option<StorageError>) {
        for seg in segs {
            if seg.day == self.ledger.day {
                self.ledger.add(&seg.process_name, seg.duration_s);
            }
            if let Err(e) = self.writer.push(seg) {
                if first_err.is_none() {
                    *first_err = Some(e);
                }
            }
        }
    }

    /// 首次成为前台时把精确分类（含可见窗口 → 应用分组/显示名）写入 `process` 元数据表。
    fn sync_process_meta(&mut self, name: &str, seen_at: i64) {
        let key = process_key(name);
        if key.is_empty() || self.synced_meta.contains(&key) {
            return;
        }
        // 进程名缓存上限（方案 6.2 #9：缓存条目上限 512–2048），超出后清空重建
        if self.synced_meta.len() >= 2048 {
            self.synced_meta.clear();
        }
        let c = self.resolver.classify(name, true);
        let input = ProcessInput {
            name: name.trim().to_string(),
            group_kind: c.group_kind,
            group_label: c.group_label,
            display_name: c.display_name,
            image_path: None,
            icon_path: None,
            hidden: c.hidden,
            seen_at,
        };
        if self.writer.store().upsert_process(&input).is_ok() {
            self.synced_meta.insert(key);
        }
    }

    /// 暂停记录（立即以 `pause` 结束当前片段；关键事件会立即 flush）。
    pub fn pause(&mut self, now: MonoTime) -> StorageResult<()> {
        let segs = self.machine.pause(now);
        let mut first_err = None;
        self.apply_segments(segs, &mut first_err);
        if let Err(e) = self.writer.flush() {
            if first_err.is_none() {
                first_err = Some(e);
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// 从暂停恢复。
    pub fn resume(&mut self) {
        self.machine.resume();
    }

    /// 正常退出：结束当前片段、flush 剩余缓冲、清除 run_marker（标记正常退出）。
    pub fn shutdown(&mut self, now: MonoTime) -> StorageResult<()> {
        let segs = self.machine.finish(now, EndReason::Exit);
        let mut first_err = None;
        self.apply_segments(segs, &mut first_err);
        if let Err(e) = self.writer.shutdown() {
            if first_err.is_none() {
                first_err = Some(e);
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// 立即提交写缓冲。
    pub fn flush(&mut self) -> StorageResult<FlushOutcome> {
        self.writer.flush()
    }

    /// 导出 CSV（先 flush，保证刚结束的片段也包含在导出中）。
    pub fn export_csv(&mut self, out_dir: &std::path::Path) -> Result<ExportResult, String> {
        self.writer.flush().map_err(|e| e.to_string())?;
        export_csv_files(self.writer.store(), out_dir, &ExportOptions::default())
            .map_err(|e| e.to_string())
    }

    /// 清空全部数据：结束并丢弃当前活动片段、丢弃写缓冲、删库重建、重置今日账本。
    /// 若此前处于暂停状态则保持暂停，否则恢复计时。
    pub fn clear_all(&mut self, now: MonoTime, now_unix_sec: i64) -> StorageResult<()> {
        let _discarded = self.machine.finish(now, EndReason::Exit);
        self.writer.discard_buffer();
        self.writer.store_mut().clear_all()?;
        let day = local_day_string(now_unix_sec, self.last_offset_sec);
        self.ledger = TodayLedger::empty(&day, self.last_offset_sec);
        self.rows.clear();
        // finish 不改变状态（Paused 保持 Paused；其余恢复 Active 后下一帧按实际状态重新判定）
        self.machine.resume();
        // 让下一次采样重新写入进程元数据
        self.synced_meta.clear();
        Ok(())
    }

    /// 更新全量进程指标行（每 2 秒一次），后续每次发布实时状态时叠加实时时长。
    pub fn set_metrics_rows(
        &mut self,
        rows: Vec<ProcessLiveRow>,
        snapshot_ms: f64,
        process_count: usize,
        now_wall_ms: i64,
    ) {
        self.rows = rows;
        self.process_snapshot_ms = snapshot_ms;
        self.process_count = process_count;
        self.metrics_updated_wall_ms = now_wall_ms;
    }

    /// 构建并发布一份实时状态快照（供 UI 读取）。
    pub fn publish_live(&mut self, now_mono: MonoTime, now_wall_ms: i64) -> Arc<LiveState> {
        let state = self.machine.state();
        let media_playing = self.machine.media_confirmed();
        let current_name = self.machine.current_process().map(str::to_string);
        let elapsed_ms = self
            .machine
            .current_elapsed_ms(now_mono)
            .unwrap_or(0)
            .max(0);
        let elapsed_s = (elapsed_ms / 1000) as u32;
        let current_key = current_name.as_deref().map(process_key);

        let mut current_info: Option<CurrentProcessInfo> = None;
        if let Some(name) = current_name.as_deref() {
            let pid = self
                .last_fg
                .as_ref()
                .filter(|(_, n)| process_key(n) == process_key(name))
                .map(|(pid, _)| *pid)
                .unwrap_or(0);
            let c = self.resolver.classify(name, true);
            let today = self.ledger.get(name).saturating_add(elapsed_s);
            current_info = Some(CurrentProcessInfo {
                name: name.to_string(),
                pid,
                display_name: c.display_name,
                group_kind: c.group_kind,
                group_label: c.group_label,
                started_wall_utc_ms: self
                    .machine
                    .current_started_wall_utc_ms()
                    .unwrap_or(now_wall_ms),
                elapsed_s,
                today_duration_s: today,
            });
        }

        for row in &mut self.rows {
            let key = process_key(&row.process_name);
            let is_fg = current_key.as_deref() == Some(key.as_str());
            row.is_foreground = is_fg;
            let active = if is_fg { elapsed_s } else { 0 };
            row.today_duration_s = self.ledger.get(&row.process_name).saturating_add(active);
            let fg_pid = if is_fg {
                current_info.as_ref().map(|c| c.pid)
            } else {
                None
            };
            for p in &mut row.pids {
                p.is_foreground = fg_pid == Some(p.pid);
            }
        }

        // 启动首帧（指标尚未刷新）或新进程首次成为前台时，补一条合成行保证主列表立刻可见。
        if let (Some(cur), Some(info)) = (&current_name, &current_info) {
            let key = process_key(cur);
            if !self
                .rows
                .iter()
                .any(|r| process_key(&r.process_name) == key)
            {
                self.rows.push(synthetic_row(info));
            }
        }

        let active_total = if current_info.is_some() { elapsed_s } else { 0 };
        let live_state = LiveState {
            version: 0,
            state,
            media_playing,
            current: current_info,
            today_day: self.ledger.day.clone(),
            today_total_s: self.ledger.total().saturating_add(active_total),
            processes: self.rows.clone(),
            metrics_updated_wall_ms: self.metrics_updated_wall_ms,
            last_switch_wall_ms: self.last_switch_wall_ms,
            process_snapshot_ms: self.process_snapshot_ms,
            process_count: self.process_count,
            recovery_notice: self.recovery_notice.clone(),
        };
        self.live.publish(live_state)
    }
}

fn synthetic_row(info: &CurrentProcessInfo) -> ProcessLiveRow {
    ProcessLiveRow {
        process_name: info.name.clone(),
        display_name: info.display_name.clone(),
        group_kind: info.group_kind,
        group_label: info.group_label.clone(),
        pids: vec![PidMetrics {
            pid: info.pid,
            is_foreground: true,
            cpu_pct: 0.0,
            mem_bytes: 0,
        }],
        cpu_pct: 0.0,
        mem_bytes: 0,
        today_duration_s: info.today_duration_s,
        is_foreground: true,
    }
}
