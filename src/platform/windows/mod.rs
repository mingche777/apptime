//! Windows 平台实现（仅 Windows）。

pub mod ffi;
pub mod process;

#[cfg(windows)]
pub mod collector;
#[cfg(windows)]
pub mod media;
#[cfg(windows)]
pub mod process_metrics;
#[cfg(windows)]
pub mod taskmgr_jump;

#[cfg(windows)]
pub use collector::WindowsCollector;
#[cfg(windows)]
pub use media::MediaDetector;
#[cfg(windows)]
pub use process_metrics::{
    CpuDiffer, CpuFrame, ProcessMetricsSampler, ProcessSnapshotSample, RawEntry,
};
