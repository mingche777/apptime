//! 配置与数据目录（对应方案 4.4 / 7.1）。
//!
//! - 数据目录默认 `%LOCALAPPDATA%\AppTimeTracker\`，可用 `--data-dir` 覆盖；
//! - `config.toml` 人类可读、缺失字段取默认值；保存时整体写回；
//! - M3 用到采样/空闲显示阈值、媒体状态检测、排除列表、自动清理、桌面小组件与主列表排序等设置；
//!   开机自启（Run 键读写）按方案属于 M4，本模块只保存 `start_on_login` 字段。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::domain::session_state::TimingConfig;
use crate::storage::RetentionConfig;
use crate::storage::WriterConfig;

pub const APP_DIR_NAME: &str = "AppTimeTracker";

/// 解析后的数据目录与文件路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub log_path: PathBuf,
    pub config_path: PathBuf,
}

impl AppPaths {
    pub fn resolve(override_dir: Option<&Path>) -> Self {
        let data_dir = match override_dir {
            Some(p) => p.to_path_buf(),
            None => default_data_dir(),
        };
        Self {
            db_path: data_dir.join("data.db"),
            log_path: data_dir.join("logs").join("apptime.log"),
            config_path: data_dir.join("config.toml"),
            data_dir,
        }
    }

    pub fn ensure_dirs(&self) -> io::Result<()> {
        fs::create_dir_all(&self.data_dir)?;
        if let Some(parent) = self.log_path.parent() {
            fs::create_dir_all(parent)?;
        }
        Ok(())
    }
}

/// `%LOCALAPPDATA%\AppTimeTracker`（环境变量缺失时回退到当前目录）。
pub fn default_data_dir() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(v) if !v.is_empty() => PathBuf::from(v).join(APP_DIR_NAME),
        _ => PathBuf::from(APP_DIR_NAME),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub general: GeneralConfig,
    pub metrics: MetricsConfig,
    pub privacy: PrivacyConfig,
    pub retention: RetentionConfigFile,
    pub storage: StorageFileConfig,
    pub ui: UiConfig,
    pub update: UpdateConfig,
    pub advanced: AdvancedConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            general: GeneralConfig::default(),
            metrics: MetricsConfig::default(),
            privacy: PrivacyConfig::default(),
            retention: RetentionConfigFile::default(),
            storage: StorageFileConfig::default(),
            ui: UiConfig::default(),
            update: UpdateConfig::default(),
            advanced: AdvancedConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct GeneralConfig {
    pub sample_interval_ms: u64,
    pub idle_threshold_s: u64,
    pub start_on_login: bool,
    pub start_minimized: bool,
    pub language: String,
    pub theme: String,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            sample_interval_ms: 1000,
            idle_threshold_s: 60,
            start_on_login: true,
            start_minimized: true,
            language: "zh-CN".to_string(),
            theme: "system".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct MetricsConfig {
    pub interval_ms: u64,
    /// 主列表是否显示"后台进程"分组；"Windows 进程"分组自 1.3.0 起固定排除（不计时也不显示）。
    pub show_background_processes: bool,
}

impl Default for MetricsConfig {
    fn default() -> Self {
        Self {
            interval_ms: 2000,
            show_background_processes: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PrivacyConfig {
    pub exclude_processes: Vec<String>,
    pub store_process_path: bool,
}

impl Default for PrivacyConfig {
    fn default() -> Self {
        Self {
            exclude_processes: vec!["1Password.exe".to_string(), "KeePassXC.exe".to_string()],
            store_process_path: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RetentionConfigFile {
    pub auto_cleanup: bool,
    pub schedule: String,
    pub delete_detail_days_per_run: u32,
    pub keep_daily_stat: bool,
}

impl Default for RetentionConfigFile {
    fn default() -> Self {
        Self {
            auto_cleanup: true,
            schedule: "monthly".to_string(),
            delete_detail_days_per_run: 1,
            keep_daily_stat: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct StorageFileConfig {
    pub flush_interval_s: u64,
    pub wal_checkpoint_interval_s: u64,
}

impl Default for StorageFileConfig {
    fn default() -> Self {
        Self {
            flush_interval_s: 60,
            wal_checkpoint_interval_s: 300,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct UiConfig {
    pub widget_enabled: bool,
    pub widget_opacity: f64,
    pub widget_show_top_n: u32,
    pub process_list_sort: String,
    pub hotkey_toggle_pause: String,
    pub hotkey_show_panel: String,
    /// 桌面小组件层级："bottom"（沉到所有程序最下面/桌面层，默认）或 "topmost"（总在所有程序最上面）。
    pub widget_layer: String,
    /// 桌面小组件左上角屏幕坐标（None 表示首次使用默认位置：主屏工作区右上角）。
    pub widget_x: Option<i32>,
    pub widget_y: Option<i32>,
    /// 桌面小组件自定义尺寸（像素；None 表示按 Top N 自动计算默认大小）。
    pub widget_w: Option<i32>,
    pub widget_h: Option<i32>,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            widget_enabled: true,
            widget_opacity: 0.85,
            widget_show_top_n: 5,
            process_list_sort: "duration".to_string(),
            hotkey_toggle_pause: "Ctrl+Alt+P".to_string(),
            hotkey_show_panel: "Ctrl+Alt+T".to_string(),
            widget_layer: "bottom".to_string(),
            widget_x: None,
            widget_y: None,
            widget_w: None,
            widget_h: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct UpdateConfig {
    pub check_on_start: bool,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            check_on_start: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AdvancedConfig {
    /// 空闲时检测系统媒体播放（GSMTC/WASAPI，含后台音乐）仅用于界面状态展示；
    /// 自 1.3.0 起不影响时长归属。兼容读取旧配置键 `media_exempt_idle`。
    #[serde(alias = "media_exempt_idle")]
    pub media_status_detection: bool,
    pub backtrack_idle: bool,
}

impl Default for AdvancedConfig {
    fn default() -> Self {
        Self {
            media_status_detection: true,
            backtrack_idle: false,
        }
    }
}

/// 配置加载结果。
#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub config: Config,
    /// 配置文件在加载前是否已存在（用于首次运行隐私说明页）。
    pub existed: bool,
    /// 解析失败时的错误文本（此时回退默认值）。
    pub parse_error: Option<String>,
}

impl Config {
    /// 从配置文件加载；缺失字段取默认值。永不因缺失/损坏而失败。
    pub fn load(path: &Path) -> LoadedConfig {
        match fs::read_to_string(path) {
            Ok(text) => match toml::from_str::<Config>(&text) {
                Ok(mut cfg) => {
                    cfg.sanitize();
                    LoadedConfig {
                        config: cfg,
                        existed: true,
                        parse_error: None,
                    }
                }
                Err(e) => LoadedConfig {
                    config: Config::default(),
                    existed: true,
                    parse_error: Some(e.to_string()),
                },
            },
            Err(_) => LoadedConfig {
                config: Config::default(),
                existed: false,
                parse_error: None,
            },
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let text = toml::to_string_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        fs::write(path, text)
    }

    /// 把配置值收敛到合法范围（对应方案 4.4 的取值约束）。
    pub fn sanitize(&mut self) {
        self.general.sample_interval_ms = self.general.sample_interval_ms.clamp(500, 5000);
        // 采样周期取整到 100ms，避免奇怪值
        self.general.sample_interval_ms = (self.general.sample_interval_ms / 100) * 100;
        if self.general.sample_interval_ms < 500 {
            self.general.sample_interval_ms = 500;
        }
        self.general.idle_threshold_s = self.general.idle_threshold_s.min(24 * 3600);

        self.metrics.interval_ms = self.metrics.interval_ms.clamp(500, 60_000);
        // 指标刷新须为采样周期的整数倍（向上取整）
        let sample = self.general.sample_interval_ms;
        let ticks = self.metrics.interval_ms.div_ceil(sample).max(1);
        self.metrics.interval_ms = ticks * sample;

        // 排除进程：去空白、去重（不区分大小写，保留首次出现写法）
        let mut seen = std::collections::HashSet::new();
        let mut cleaned = Vec::new();
        for name in &self.privacy.exclude_processes {
            let t = name.trim();
            if t.is_empty() {
                continue;
            }
            let key = t.to_lowercase();
            if seen.insert(key) {
                cleaned.push(t.to_string());
            }
        }
        self.privacy.exclude_processes = cleaned;

        self.storage.flush_interval_s = self.storage.flush_interval_s.clamp(1, 3600);
        self.ui.widget_opacity = self.ui.widget_opacity.clamp(0.2, 1.0);
        self.ui.widget_show_top_n = self.ui.widget_show_top_n.min(20);
        if !matches!(self.ui.widget_layer.as_str(), "bottom" | "topmost") {
            self.ui.widget_layer = "bottom".to_string();
        }
        self.ui.widget_w = self.ui.widget_w.map(|v| v.clamp(200, 900));
        self.ui.widget_h = self.ui.widget_h.map(|v| v.clamp(140, 1000));
        if !matches!(
            self.ui.process_list_sort.as_str(),
            "duration" | "cpu" | "memory" | "name"
        ) {
            self.ui.process_list_sort = "duration".to_string();
        }
    }

    /// 状态机计时配置（v1.3.0：运行即计入，空闲仅用于界面状态显示）。
    pub fn timing_config(&self) -> TimingConfig {
        TimingConfig {
            sample_interval_ms: self.general.sample_interval_ms as i64,
            idle_threshold_ms: self.general.idle_threshold_s.saturating_mul(1000) as i64,
            media_status_detection: self.advanced.media_status_detection,
            gap_factor: 5,
        }
    }

    pub fn writer_config(&self) -> WriterConfig {
        WriterConfig {
            flush_interval_ms: self.storage.flush_interval_s.saturating_mul(1000),
            ..WriterConfig::default()
        }
    }

    pub fn retention_config(&self) -> RetentionConfig {
        RetentionConfig {
            auto_cleanup: self.retention.auto_cleanup,
        }
    }

    pub fn widget_opacity_byte(&self) -> u8 {
        ((self.ui.widget_opacity.clamp(0.0, 1.0) * 255.0).round() as u32).min(255) as u8
    }

    /// 对比两份配置，返回发生变化的配置节名（用于热更新日志）。
    pub fn changed_sections(old: &Config, new: &Config) -> Vec<&'static str> {
        let mut out = Vec::new();
        if old.general != new.general {
            out.push("general");
        }
        if old.metrics != new.metrics {
            out.push("metrics");
        }
        if old.privacy != new.privacy {
            out.push("privacy");
        }
        if old.retention != new.retention {
            out.push("retention");
        }
        if old.storage != new.storage {
            out.push("storage");
        }
        if old.ui != new.ui {
            out.push("ui");
        }
        if old.update != new.update {
            out.push("update");
        }
        if old.advanced != new.advanced {
            out.push("advanced");
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_plan() {
        let c = Config::default();
        assert_eq!(c.general.sample_interval_ms, 1000);
        assert_eq!(c.general.idle_threshold_s, 60);
        assert_eq!(c.metrics.interval_ms, 2000);
        assert!(c.advanced.media_status_detection);
        assert!(c.ui.widget_enabled);
        assert!((c.ui.widget_opacity - 0.85).abs() < 1e-9);
        assert_eq!(c.ui.widget_show_top_n, 5);
        assert_eq!(c.ui.process_list_sort, "duration");
        assert_eq!(c.ui.widget_layer, "bottom");
        assert_eq!(c.ui.widget_w, None);
        assert_eq!(c.ui.widget_h, None);
    }

    #[test]
    fn sanitize_clamps_and_snaps() {
        let mut c = Config::default();
        c.general.sample_interval_ms = 1500;
        c.metrics.interval_ms = 2000;
        c.sanitize();
        // 2000 不是 1500 的整数倍 → 向上取整 3000
        assert_eq!(c.metrics.interval_ms, 3000);

        let mut c = Config::default();
        c.general.sample_interval_ms = 1;
        c.general.idle_threshold_s = u64::MAX;
        c.ui.widget_opacity = 5.0;
        c.ui.widget_show_top_n = 999;
        c.ui.widget_layer = "bogus".into();
        c.ui.widget_w = Some(10);
        c.ui.widget_h = Some(99999);
        c.ui.process_list_sort = "bogus".into();
        c.privacy.exclude_processes = vec!["A.exe".into(), " a.exe ".into(), "".into()];
        c.sanitize();
        assert_eq!(c.general.sample_interval_ms, 500);
        assert!(c.general.idle_threshold_s <= 24 * 3600);
        assert!(c.ui.widget_opacity <= 1.0);
        assert_eq!(c.ui.widget_show_top_n, 20);
        assert_eq!(c.ui.widget_layer, "bottom");
        assert_eq!(c.ui.widget_w, Some(200));
        assert_eq!(c.ui.widget_h, Some(1000));
        assert_eq!(c.ui.process_list_sort, "duration");
        assert_eq!(c.privacy.exclude_processes, vec!["A.exe".to_string()]);
    }

    #[test]
    fn load_missing_and_partial_and_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let l = Config::load(&path);
        assert!(!l.existed);
        assert!(l.parse_error.is_none());
        assert_eq!(l.config, Config::default());

        // 部分字段
        fs::write(&path, "[general]\nidle_threshold_s = 10\n").unwrap();
        let l = Config::load(&path);
        assert!(l.existed);
        assert_eq!(l.config.general.idle_threshold_s, 10);
        assert_eq!(l.config.general.sample_interval_ms, 1000);

        // 损坏文本 → 默认值 + 错误
        fs::write(&path, "not = [valid").unwrap();
        let l = Config::load(&path);
        assert!(l.parse_error.is_some());
        assert_eq!(l.config, Config::default());
    }

    #[test]
    fn save_and_reload_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("config.toml");
        let mut c = Config::default();
        c.ui.widget_x = Some(120);
        c.ui.widget_y = Some(80);
        c.ui.widget_opacity = 0.6;
        c.ui.widget_layer = "topmost".to_string();
        c.ui.widget_w = Some(360);
        c.ui.widget_h = Some(420);
        c.privacy.exclude_processes = vec!["Keepass.exe".into()];
        c.general.idle_threshold_s = 15;
        c.save(&path).unwrap();
        let l = Config::load(&path);
        assert!(l.existed);
        assert!(l.parse_error.is_none());
        assert_eq!(l.config, c);
        assert_eq!(l.config.widget_opacity_byte(), 153);
        assert_eq!(l.config.ui.widget_layer, "topmost");
        assert_eq!(l.config.ui.widget_w, Some(360));
        assert_eq!(l.config.ui.widget_h, Some(420));
    }

    #[test]
    fn paths_resolve_override_and_default() {
        let base = tempfile::tempdir().unwrap();
        let p = AppPaths::resolve(Some(base.path()));
        assert_eq!(p.db_path, base.path().join("data.db"));
        assert_eq!(p.log_path, base.path().join("logs").join("apptime.log"));
        assert_eq!(p.config_path, base.path().join("config.toml"));
        p.ensure_dirs().unwrap();
        assert!(p.log_path.parent().unwrap().is_dir());

        let def = default_data_dir();
        assert!(def.ends_with(APP_DIR_NAME));
    }

    #[test]
    fn full_config_toml_loads_every_section() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let text = r#"
[general]
sample_interval_ms = 1500
idle_threshold_s = 20
start_on_login = false
start_minimized = false
language = "zh-CN"
theme = "dark"

[metrics]
interval_ms = 3000
show_background_processes = false
show_windows_processes = false

[privacy]
exclude_processes = ["notepad.exe", "Bank.exe"]
store_process_path = true

[retention]
auto_cleanup = false
schedule = "monthly"
delete_detail_days_per_run = 2
keep_daily_stat = true

[storage]
flush_interval_s = 15
wal_checkpoint_interval_s = 120

[ui]
widget_enabled = false
widget_opacity = 0.7
widget_show_top_n = 3
process_list_sort = "cpu"
hotkey_toggle_pause = "Ctrl+Alt+P"
hotkey_show_panel = "Ctrl+Alt+T"
widget_layer = "topmost"
widget_x = 100
widget_y = 200
widget_w = 340
widget_h = 380

[update]
check_on_start = false

[advanced]
media_exempt_idle = false
backtrack_idle = true
"#;
        fs::write(&path, text).unwrap();
        let l = Config::load(&path);
        assert!(l.existed);
        assert!(l.parse_error.is_none());
        let c = l.config;
        // sample=1500，metrics=3000 是其整数倍
        assert_eq!(c.general.sample_interval_ms, 1500);
        assert_eq!(c.general.idle_threshold_s, 20);
        assert!(!c.general.start_on_login);
        assert!(!c.general.start_minimized);
        assert_eq!(c.general.theme, "dark");
        assert_eq!(c.metrics.interval_ms, 3000);
        assert!(!c.metrics.show_background_processes);
        assert_eq!(c.privacy.exclude_processes, vec!["notepad.exe", "Bank.exe"]);
        assert!(c.privacy.store_process_path);
        assert!(!c.retention.auto_cleanup);
        assert_eq!(c.retention.delete_detail_days_per_run, 2);
        assert_eq!(c.storage.flush_interval_s, 15);
        assert_eq!(c.storage.wal_checkpoint_interval_s, 120);
        assert!(!c.ui.widget_enabled);
        assert!((c.ui.widget_opacity - 0.7).abs() < 1e-9);
        assert_eq!(c.ui.widget_show_top_n, 3);
        assert_eq!(c.ui.process_list_sort, "cpu");
        assert_eq!(c.ui.widget_x, Some(100));
        assert_eq!(c.ui.widget_y, Some(200));
        assert_eq!(c.ui.widget_layer, "topmost");
        assert_eq!(c.ui.widget_w, Some(340));
        assert_eq!(c.ui.widget_h, Some(380));
        assert!(!c.update.check_on_start);
        assert!(!c.advanced.media_status_detection);
        assert!(c.advanced.backtrack_idle);
        // 保存时写新键名，不再写旧键 media_exempt_idle / 已移除的 show_windows_processes
        let saved = toml::to_string_pretty(&c).unwrap();
        assert!(saved.contains("media_status_detection = false"));
        assert!(!saved.contains("media_exempt_idle"));
        assert!(!saved.contains("show_windows_processes"));
    }

    #[test]
    fn changed_sections_reports_differences() {
        let old = Config::default();
        let mut new = old.clone();
        assert!(Config::changed_sections(&old, &new).is_empty());
        new.privacy.exclude_processes.push("notepad.exe".into());
        new.ui.widget_opacity = 0.5;
        new.general.idle_threshold_s = 30;
        let diff = Config::changed_sections(&old, &new);
        assert_eq!(diff, vec!["general", "privacy", "ui"]);
    }

    #[test]
    fn timing_writer_retention_configs() {
        let mut c = Config::default();
        c.storage.flush_interval_s = 5;
        c.retention.auto_cleanup = false;
        c.general.idle_threshold_s = 12;
        c.advanced.media_status_detection = false;
        let t = c.timing_config();
        assert_eq!(t.sample_interval_ms, 1000);
        assert_eq!(t.idle_threshold_ms, 12_000);
        assert!(!t.media_status_detection);
        assert_eq!(c.writer_config().flush_interval_ms, 5000);
        assert!(!c.retention_config().auto_cleanup);
    }
}
