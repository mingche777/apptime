//! 平台抽象层。项目仅支持 Windows；保留 `Collector` trait 的意义是单元测试可注入假采集器。

use crate::domain::model::Sample;

/// 采集器抽象（对应方案 3.6）：每次 `poll` 产出一帧采样。
pub trait Collector {
    fn poll(&mut self) -> Sample;
}

#[cfg(windows)]
pub mod windows;
