//! 运行时核心：把采集状态机、今日实时累计与存储写入器接在一起（v1.3.0 多进程并行口径）。
//!
//! - `TodayLedger`：今日各进程已关闭片段累计与**今日首次开始使用时刻**（启动时从
//!   `daily_process_stat` / `usage_session` 载入基线，运行中叠加新关闭片段；跨日自动切换到新一天）；
//!   同一时段多个进程片段可重叠，因此账本合计可能大于实际经过时间；
//! - `TrackerCore`：接收采样（由 `WindowsCollector` + 进程快照或测试驱动），按"运行即计入"
//!   过滤系统/排除进程后，为所有正在运行的用户进程并行累计，产出片段写入 `StorageWriter`，
//!   维护 `LiveState`（当前前台应用展示、全部运行进程的实时时长列）。
//!
//! 自 1.4.0 起界面主位置展示当前前台应用的**今日累计时长**与**今日首次开始使用时刻**：
//! 切换前台只切换展示对象，不重置也不停止累计（后台运行期间今日累计继续增长）。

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

/// 今日累计账本（按进程名小写归并；同一时段可包含多个进程各自累计的时长）。
#[derive(Debug, Clone, Default)]
pub struct TodayLedger {
    pub day: String,
    pub offset_sec: i32,
    totals: HashMap<String, u32>,
    /// 今日第一次开始使用各进程的时刻（UTC 秒；取当日最早片段开始时间）。
    first_used: HashMap<String, i64>,
}

impl TodayLedger {
    /// 从数据库日汇总与当日明细载入某日基线（恢复今日已落库时长与首次开始使用时刻）。
    pub fn load(store: &Store, day: &str, offset_sec: i32) -> StorageResult<Self> {
        let mut totals: HashMap<String, u32> = HashMap::new();
        for row in store.daily_stats(day)? {
            let key = process_key(&row.process_name);
            let dur = row.duration_s.max(0).min(u32::MAX as i64) as u32;
            let entry = totals.entry(key).or_insert(0);
            *entry = entry.saturating_add(dur);
        }
        let mut first_used: HashMap<String, i64> = HashMap::new();
        for (name, started_at) in store.daily_first_started_at(day)? {
            let key = process_key(&name);
            if key.is_empty() {
                continue;
            }
            first_used
                .entry(key)
                .and_modify(|v| *v = (*v).min(started_at))
                .or_insert(started_at);
        }
        Ok(Self {
            day: day.to_string(),
            offset_sec,
            totals,
            first_used,
        })
    }

    pub fn empty(day: &str, offset_sec: i32) -> Self {
        Self {
            day: day.to_string(),
            offset_sec,
            totals: HashMap::new(),
            first_used: HashMap::new(),
        }
    }

    pub fn add(&mut self, name: &str, duration_s: u32) {
        let key = process_key(name);
        let entry = self.totals.entry(key).or_insert(0);
        *entry = entry.saturating_add(duration_s);
    }

    /// 记录某进程今日首次开始使用时刻（取当日所有片段中最早的 `started_at`，UTC 秒）。
    pub fn record_first_used(&mut self, name: &str, started_at: i64) {
        let key = process_key(name);
        if key.is_empty() {
            return;
        }
        self.first_used
            .entry(key)
            .and_modify(|v| *v = (*v).min(started_at))
            .or_insert(started_at);
    }

    /// 把一条属于当前账本日的片段计入累计并更新首次开始使用时刻。
    pub fn add_segment(&mut self, name: &str, duration_s: u32, started_at: i64) {
        self.add(name, duration_s);
        self.record_first_used(name, started_at);
    }

    pub fn get(&self, name: &str) -> u32 {
        self.totals.get(&process_key(name)).copied().unwrap_or(0)
    }

    /// 今日第一次开始使用该进程的时刻（UTC 秒）；今日尚无记录时为 None。
    pub fn first_used_for(&self, name: &str) -> Option<i64> {
        self.first_used.get(&process_key(name)).copied()
    }

    /// 今日各进程累计之和（允许重叠，可能超过实际经过时间）。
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
    /// 当前前台且参与计时的进程（仅用于展示/高亮，不再决定计时归属）。
    current_fg: Option<(u32, String)>,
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
            current_fg: None,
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

    /// 今日已关闭片段累计（不含当前打开片段的实时值；实时合计见 `LiveState.today_total_s`）。
    pub fn today_total_s(&self) -> u32 {
        self.ledger.total()
    }

    /// 当前前台且参与计时的进程名（无则为 None）。
    pub fn current_process(&self) -> Option<&str> {
        self.current_fg.as_ref().map(|(_, name)| name.as_str())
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

    /// 热更新运行配置：计时参数（采样/空闲显示阈值/媒体状态检测）、排除进程列表、写缓冲 flush 间隔。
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

    /// 过滤当前运行进程名：去重、去空白，并剔除排除项、UWP 隐藏宿主与"Windows 进程"分组。
    fn filtered_running_names(&self, names: &[String]) -> Vec<String> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut out = Vec::new();
        for raw in names {
            let name = raw.trim();
            if name.is_empty() {
                continue;
            }
            let key = process_key(name);
            if key.is_empty() || !seen.insert(key) {
                continue;
            }
            if self.resolver.is_timed_name(name) {
                out.push(name.to_string());
            }
        }
        out
    }

    /// 处理一帧采样：跨日切分、状态机观察、多进程片段入账并推入写缓冲、元数据同步、按需 flush。
    pub fn observe(&mut self, sample: &Sample) -> StorageResult<()> {
        let mut first_err: Option<StorageError> = None;
        self.last_offset_sec = sample.local_offset_sec;
        let sample_day =
            local_day_string(sample.wall_utc_ms.div_euclid(1000), sample.local_offset_sec);
        let running = self.filtered_running_names(&sample.running_processes);

        // 跨本地日：先处理异常间隔并结束所有打开片段（按午夜拆段），切换账本到新一天，
        // 再按本次采样重新开启当前运行进程的片段。
        if sample_day != self.ledger.day {
            let old_day = self.ledger.day.clone();
            let mut closed = self.machine.close_abnormal_gap(sample);
            closed.extend(self.machine.finish(sample.at, EndReason::DayBoundary));

            // 跨日切片中属于新一天的时长先记下，待新账本载入后补入（写缓冲尚未落库）
            let mut new_day_adds: Vec<(String, u32, i64)> = Vec::new();
            for seg in closed {
                if seg.day == old_day {
                    self.ledger.add(&seg.process_name, seg.duration_s);
                } else if seg.day == sample_day {
                    new_day_adds.push((seg.process_name.clone(), seg.duration_s, seg.started_at));
                }
                if let Err(e) = self.writer.push(seg) {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }

            match TodayLedger::load(self.writer.store(), &sample_day, self.ledger.offset_sec) {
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
            for (name, dur, started_at) in new_day_adds {
                self.ledger.add_segment(&name, dur, started_at);
            }

            let segs = self.machine.observe_running(sample, &running);
            self.apply_segments(segs, &mut first_err);
        } else {
            let segs = self.machine.observe_running(sample, &running);
            self.apply_segments(segs, &mut first_err);
        }

        self.update_foreground(sample);

        // 为所有正在计时的进程同步元数据（首次出现时写入 process 表）
        let open_names: Vec<String> = self
            .machine
            .open_process_names()
            .into_iter()
            .map(str::to_string)
            .collect();
        for name in open_names {
            self.sync_process_meta(&name, sample.wall_utc_ms.div_euclid(1000));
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

    /// 更新当前前台且参与计时的进程（用于界面展示与高亮；系统进程/排除项不展示为当前）。
    ///
    /// 锁屏 / 休眠 / 手动暂停期间保持当前前台应用显示不变（其今日累计在暂停计时期间不增长）；
    /// `Foreground::Unknown` 视为噪声沿用上一个当前应用（本工具自身面板被前置时由采集器映射为
    /// `Unknown`，避免打开本工具面板时把当前应用切成本工具或清空）。
    fn update_foreground(&mut self, sample: &Sample) {
        if sample.locked || sample.suspended || self.machine.state() == SessionState::Paused {
            return;
        }
        let next = match &sample.foreground {
            Foreground::Process { pid, name } if self.resolver.is_timed_name(name) => {
                Some((*pid, name.clone()))
            }
            Foreground::Unknown => return,
            _ => None,
        };
        let prev_key = self.current_fg.as_ref().map(|(_, n)| process_key(n));
        let next_key = next.as_ref().map(|(_, n)| process_key(n));
        if next_key != prev_key {
            self.last_switch_wall_ms = sample.wall_utc_ms;
        }
        self.current_fg = next;
    }

    fn apply_segments(&mut self, segs: Vec<UsageSegment>, first_err: &mut Option<StorageError>) {
        for seg in segs {
            if seg.day == self.ledger.day {
                self.ledger
                    .add_segment(&seg.process_name, seg.duration_s, seg.started_at);
            }
            if let Err(e) = self.writer.push(seg) {
                if first_err.is_none() {
                    *first_err = Some(e);
                }
            }
        }
    }

    /// 首次成为计时进程时把精确分类写入 `process` 元数据表。
    fn sync_process_meta(&mut self, name: &str, seen_at: i64) {
        let key = process_key(name);
        if key.is_empty() || self.synced_meta.contains(&key) {
            return;
        }
        // 进程名缓存上限（方案 6.2 #9：缓存条目上限 512–2048），超出后清空重建
        if self.synced_meta.len() >= 2048 {
            self.synced_meta.clear();
        }
        let has_visible = self
            .current_fg
            .as_ref()
            .is_some_and(|(_, fg_name)| process_key(fg_name) == key);
        let c = self.resolver.classify(name, has_visible);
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

    /// 暂停记录（立即以 `pause` 结束所有打开片段；关键事件会立即 flush）。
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

    /// 正常退出：结束所有打开片段、flush 剩余缓冲、清除 run_marker（标记正常退出）。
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
        self.current_fg = None;
        self.last_switch_wall_ms = 0;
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
    ///
    /// 所有打开中的进程片段都按 `now_mono` 叠加实时秒数（同一时段可同时增长）；
    /// `current` 提供当前前台应用的今日累计（含实时值）与今日首次开始使用时刻。
    pub fn publish_live(&mut self, now_mono: MonoTime, now_wall_ms: i64) -> Arc<LiveState> {
        let state = self.machine.state();
        let media_playing = self.machine.media_confirmed();
        let open_elapsed = self.machine.open_elapsed_s_map(now_mono);

        let current_info: Option<CurrentProcessInfo> =
            self.current_fg.as_ref().map(|(pid, name)| {
                let key = process_key(name);
                let active = open_elapsed.get(&key).copied().unwrap_or(0);
                let c = self.resolver.classify(name, true);
                let today = self.ledger.get(name).saturating_add(active);
                let first_used_utc_ms = self
                    .ledger
                    .first_used_for(name)
                    .map(|s| s.saturating_mul(1000))
                    .or_else(|| self.machine.started_wall_utc_ms_for(name))
                    .unwrap_or(now_wall_ms);
                CurrentProcessInfo {
                    name: name.clone(),
                    pid: *pid,
                    display_name: c.display_name,
                    group_kind: c.group_kind,
                    group_label: c.group_label,
                    today_duration_s: today,
                    today_first_used_utc_ms: first_used_utc_ms,
                }
            });
        let current_key = current_info.as_ref().map(|c| process_key(&c.name));

        for row in &mut self.rows {
            let key = process_key(&row.process_name);
            let is_fg = current_key.as_deref() == Some(key.as_str());
            row.is_foreground = is_fg;
            let active = open_elapsed.get(&key).copied().unwrap_or(0);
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
        if let Some(info) = &current_info {
            let key = process_key(&info.name);
            if !self
                .rows
                .iter()
                .any(|r| process_key(&r.process_name) == key)
            {
                self.rows.push(synthetic_row(info));
            }
        }

        let open_total = open_elapsed
            .values()
            .fold(0u32, |acc, v| acc.saturating_add(*v));
        let live_state = LiveState {
            version: 0,
            state,
            media_playing,
            current: current_info,
            today_day: self.ledger.day.clone(),
            local_offset_sec: self.last_offset_sec,
            today_total_s: self.ledger.total().saturating_add(open_total),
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
