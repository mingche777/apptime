#![allow(dead_code)]

use std::path::{Path, PathBuf};

use apptime::domain::model::{EndReason, UsageSegment};
use apptime::storage::{StorageConfig, Store};

pub fn seg(name: &str, start: i64, dur: u32, day: &str, end_reason: EndReason) -> UsageSegment {
    UsageSegment {
        process_name: name.to_string(),
        started_at: start,
        ended_at: start + dur as i64,
        duration_s: dur,
        day: day.to_string(),
        end_reason,
    }
}

pub fn seg_switch(name: &str, start: i64, dur: u32, day: &str) -> UsageSegment {
    seg(name, start, dur, day, EndReason::Switch)
}

pub fn cfg(store_process_path: bool, log_path: Option<PathBuf>) -> StorageConfig {
    StorageConfig {
        store_process_path,
        log_path,
        ..Default::default()
    }
}

pub fn open(db: &Path, cfg: &StorageConfig) -> Store {
    Store::open(db, cfg).expect("open store")
}

pub fn open_existing(db: &Path) -> Store {
    Store::open_existing(db, &StorageConfig::default()).expect("open existing store")
}
