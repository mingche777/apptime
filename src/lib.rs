//! apptime 核心库。
//!
//! - `domain`：平台无关逻辑（数据模型、状态机与计时、进程解析/分组/归并、规则与媒体纯逻辑）。
//! - `platform`：平台抽象（`Collector`）与 Windows 实现（进程快照/指标、前台解析、媒体检测）。
//! - `storage`：SQLite（WAL）存储层、批量写缓冲、异常退出恢复、日汇总校验、月度清理（M2）。
//! - `export`：CSV 导出（汇总/明细，默认不含完整路径）。
//! - `config`：数据目录与 `config.toml`（M3）。
//! - `live`：采集线程发布的实时状态 `LiveState` 与进程列表过滤/排序纯逻辑（M3）。
//! - `runtime`：`TrackerCore` 把状态机、今日累计账本与 `StorageWriter` 接起来（M3）。

// M0–M4 既有代码风格类 lint 的显式豁免（Win32 结构体逐字段赋值、FFI 类型名、较多参数的绘制函数等）；
// CI 以 `cargo clippy --all-targets -- -D warnings` 强制其余全部 lint。
#![allow(
    clippy::field_reassign_with_default,
    clippy::upper_case_acronyms,
    clippy::too_many_arguments,
    clippy::derivable_impls,
    clippy::large_enum_variant,
    clippy::chunks_exact_to_as_chunks,
    clippy::missing_safety_doc,
    clippy::unnecessary_cast,
    clippy::unnecessary_sort_by,
    clippy::unnecessary_mut_passed,
    clippy::explicit_auto_deref,
    clippy::manual_pattern_char_comparison,
    clippy::if_same_then_else,
    clippy::doc_lazy_continuation
)]

#[cfg(windows)]
pub mod autostart;
pub mod config;
pub mod domain;
pub mod export;
pub mod live;
pub mod platform;
pub mod runtime;
pub mod storage;
#[cfg(windows)]
pub mod ui;
