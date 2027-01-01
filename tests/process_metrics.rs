//! 真实系统上的进程快照集成测试（Windows），以及快照解析/CPU 差分的纯逻辑测试由库内单元测试覆盖。

#![cfg(windows)]

use std::thread;
use std::time::Duration;

use apptime::platform::windows::process_metrics::{
    read_system_times, ProcessMetricsSampler, DEFAULT_INITIAL_BUFFER_BYTES, MAX_BUFFER_BYTES,
};

#[test]
fn real_snapshot_initial_and_second_sample() {
    let mut sampler = ProcessMetricsSampler::with_default_buffer();
    assert_eq!(sampler.capacity(), DEFAULT_INITIAL_BUFFER_BYTES);

    let first = sampler.sample().expect("首次全量进程快照应成功");
    assert!(first.process_count > 20, "进程数应远大于 20");
    assert_eq!(first.entries.len(), first.process_count);
    assert_eq!(first.capacity, DEFAULT_INITIAL_BUFFER_BYTES);
    assert!(first.used_bytes > 0 && first.used_bytes <= first.capacity);
    assert!(
        first.sample_ms < 200.0,
        "首次采样不应卡顿：{}ms",
        first.sample_ms
    );

    // PID 0 映射为 System Idle Process；不存在空进程名
    let idle = first
        .entries
        .iter()
        .find(|e| e.pid == 0)
        .expect("应包含 PID 0");
    assert_eq!(idle.name, "System Idle Process");
    assert!(first.entries.iter().all(|e| !e.name.is_empty()));

    // 首次快照只建立基线：CPU% 全为 0，系统占比为 0
    assert_eq!(first.cpu.total_delta_100ns, 0);
    assert_eq!(first.cpu.per_entry.len(), first.entries.len());
    assert!(first.cpu.per_entry.iter().all(|&p| p == 0.0));
    assert_eq!(first.cpu.system_busy_pct, 0.0);

    // 2 MB 初始缓冲在当前进程数下无需扩容
    assert_eq!(first.grow_count, 0);
    assert!(first.used_bytes < DEFAULT_INITIAL_BUFFER_BYTES);

    thread::sleep(Duration::from_millis(600));
    let second = sampler.sample().expect("第二次全量进程快照应成功");
    assert!(second.process_count > 20);
    assert!(second.cpu.total_delta_100ns > 0);
    assert_eq!(second.cpu.per_entry.len(), second.entries.len());
    assert!(second
        .cpu
        .per_entry
        .iter()
        .all(|p| p.is_finite() && *p >= 0.0));
    assert!(
        second.cpu.system_busy_pct >= 0.0 && second.cpu.system_busy_pct <= 100.0,
        "busy={}",
        second.cpu.system_busy_pct
    );
    assert!(second.cpu.system_idle_pct >= 0.0 && second.cpu.system_idle_pct <= 100.0);
    assert!(((second.cpu.system_busy_pct + second.cpu.system_idle_pct) - 100.0).abs() < 0.5);
    assert!(second.cpu.sum_excl_idle_pct >= 0.0);
    // 复用缓冲：两次容量一致、无额外扩容
    assert_eq!(second.capacity, first.capacity);
    assert_eq!(second.grow_count, first.grow_count);
    assert_eq!(sampler.grow_count(), 0);
}

#[test]
fn real_snapshot_grows_from_small_buffer() {
    let mut sampler = ProcessMetricsSampler::new(64 * 1024);
    assert_eq!(sampler.capacity(), 64 * 1024);
    let sample = sampler.sample().expect("小缓冲应自动扩容后成功");
    assert!(sample.grow_count >= 1);
    assert!(sample.capacity > 64 * 1024);
    assert!(sample.capacity <= MAX_BUFFER_BYTES);
    assert!(sample.used_bytes <= sample.capacity);
    assert!(sample.process_count > 20);
    assert!(sampler.grow_count() >= 1);

    // 后续采样复用已扩容缓冲，不再扩容
    let grow_before = sampler.grow_count();
    let sample2 = sampler.sample().expect("再次采样应成功");
    assert_eq!(sampler.grow_count(), grow_before);
    assert_eq!(sample2.capacity, sample.capacity);
}

#[test]
fn real_cpu_caliber_matches_system_busy_within_tolerance() {
    let mut sampler = ProcessMetricsSampler::with_default_buffer();
    let _ = sampler.sample().expect("基线快照");
    thread::sleep(Duration::from_millis(1000));
    let sample = sampler.sample().expect("第二次快照");
    let diff = (sample.cpu.sum_excl_idle_pct - sample.cpu.system_busy_pct).abs();
    assert!(
        diff <= 3.0,
        "非 idle 进程 CPU 之和 {:.2}% 与系统忙碌 {:.2}% 偏差过大（{:.2}pp）",
        sample.cpu.sum_excl_idle_pct,
        sample.cpu.system_busy_pct,
        diff
    );
    // 非 idle 进程之和不应显著超过 100% 逻辑容量
    assert!(
        sample.cpu.sum_excl_idle_pct <= 110.0,
        "sum={}",
        sample.cpu.sum_excl_idle_pct
    );
}

#[test]
fn real_system_times_progress() {
    let t1 = read_system_times().expect("GetSystemTimes 第一次");
    thread::sleep(Duration::from_millis(150));
    let t2 = read_system_times().expect("GetSystemTimes 第二次");
    assert!(t2.total() >= t1.total());
    assert!(t2.idle >= t1.idle);
    assert!(t2.idle <= t2.total());
}

#[test]
fn real_snapshot_entries_are_well_formed() {
    let mut sampler = ProcessMetricsSampler::with_default_buffer();
    let sample = sampler.sample().expect("快照");
    // 至少存在一个非 PID 0 进程拥有正的私有工作集
    assert!(sample
        .entries
        .iter()
        .any(|e| e.pid != 0 && e.ws_private > 0));
    // 所有 PID 都应出现在进程列表中（含本进程）
    let me = std::process::id();
    let mine = sample
        .entries
        .iter()
        .find(|e| e.pid == me)
        .expect("快照应包含当前测试进程");
    assert!(
        mine.name.to_lowercase().contains("process_metrics"),
        "name={}",
        mine.name
    );
    assert!(mine.ws_private > 0);
    assert!(mine.threads >= 1);
    assert!(mine.handles > 0);
}
