//! 规则文件加载：`process_groups.toml` 与 `media_apps.toml`。
//!
//! 默认规则通过 `include_str!` 编译进程序；同时提供从字符串/文件加载的入口，便于测试与后续热加载。

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;

use serde::Deserialize;

use crate::domain::model::ProcessGroupKind;

const DEFAULT_PROCESS_GROUPS_TOML: &str = include_str!("../../assets/rules/process_groups.toml");
const DEFAULT_MEDIA_APPS_TOML: &str = include_str!("../../assets/rules/media_apps.toml");

/// 规则文件解析/读取错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RulesError {
    pub message: String,
}

impl RulesError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for RulesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "rules error: {}", self.message)
    }
}

impl std::error::Error for RulesError {}

impl From<toml::de::Error> for RulesError {
    fn from(e: toml::de::Error) -> Self {
        RulesError::new(e.to_string())
    }
}

impl From<std::io::Error> for RulesError {
    fn from(e: std::io::Error) -> Self {
        RulesError::new(e.to_string())
    }
}

#[derive(Debug, Deserialize)]
struct ProcessRulesRaw {
    #[serde(default)]
    apps: HashMap<String, AppRuleRaw>,
    #[serde(default)]
    windows_processes: NameListRaw,
    #[serde(default)]
    background_processes: NameListRaw,
    #[serde(default)]
    uwp: UwpRaw,
}

#[derive(Debug, Deserialize)]
struct AppRuleRaw {
    display_name: String,
    #[serde(default)]
    group_label: Option<String>,
    #[serde(default)]
    kind: Option<ProcessGroupKind>,
}

#[derive(Debug, Deserialize, Default)]
struct NameListRaw {
    #[serde(default)]
    names: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
struct UwpRaw {
    #[serde(default)]
    hosts: Vec<String>,
}

/// 单个"应用"分组规则。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppRule {
    pub display_name: String,
    /// 任务管理器应用分组名；未配置时回退 `display_name`。
    pub group_label: Option<String>,
    pub kind: ProcessGroupKind,
}

/// 归一化后的进程规则（所有键均为小写）。
#[derive(Debug, Clone, Default)]
pub struct ProcessRules {
    apps: HashMap<String, AppRule>,
    windows_processes: HashSet<String>,
    background_processes: HashSet<String>,
    uwp_hosts: HashSet<String>,
}

impl ProcessRules {
    pub fn app_rule(&self, name: &str) -> Option<&AppRule> {
        self.apps.get(&normalize_rule_key(name))
    }

    pub fn is_windows_process(&self, name: &str) -> bool {
        self.windows_processes.contains(&normalize_rule_key(name))
    }

    pub fn is_background_process(&self, name: &str) -> bool {
        self.background_processes
            .contains(&normalize_rule_key(name))
    }

    pub fn is_uwp_host(&self, name: &str) -> bool {
        self.uwp_hosts.contains(&normalize_rule_key(name))
    }

    pub fn app_count(&self) -> usize {
        self.apps.len()
    }

    pub fn windows_process_count(&self) -> usize {
        self.windows_processes.len()
    }
}

fn normalize_rule_key(name: &str) -> String {
    name.trim().to_lowercase()
}

/// 解析 `process_groups.toml` 文本。
pub fn load_process_rules_from_str(text: &str) -> Result<ProcessRules, RulesError> {
    let raw: ProcessRulesRaw = toml::from_str(text)?;
    let mut rules = ProcessRules::default();
    for (name, app) in raw.apps {
        let key = normalize_rule_key(&name);
        if key.is_empty() {
            return Err(RulesError::new("apps 中存在空的进程名键"));
        }
        if app.display_name.trim().is_empty() {
            return Err(RulesError::new(format!(
                "apps.\"{}\" 缺少 display_name",
                name
            )));
        }
        rules.apps.insert(
            key,
            AppRule {
                display_name: app.display_name,
                group_label: app.group_label,
                kind: app.kind.unwrap_or(ProcessGroupKind::App),
            },
        );
    }
    rules.windows_processes = raw
        .windows_processes
        .names
        .into_iter()
        .map(|n| normalize_rule_key(&n))
        .filter(|n| !n.is_empty())
        .collect();
    rules.background_processes = raw
        .background_processes
        .names
        .into_iter()
        .map(|n| normalize_rule_key(&n))
        .filter(|n| !n.is_empty())
        .collect();
    rules.uwp_hosts = raw
        .uwp
        .hosts
        .into_iter()
        .map(|n| normalize_rule_key(&n))
        .filter(|n| !n.is_empty())
        .collect();
    Ok(rules)
}

/// 从文件读取 `process_groups.toml`。
pub fn load_process_rules_file(path: &Path) -> Result<ProcessRules, RulesError> {
    let text = std::fs::read_to_string(path)?;
    load_process_rules_from_str(&text)
}

/// 编译进程序的默认进程规则。
pub fn default_process_rules() -> ProcessRules {
    load_process_rules_from_str(DEFAULT_PROCESS_GROUPS_TOML)
        .expect("内置 assets/rules/process_groups.toml 必须可解析")
}

#[derive(Debug, Deserialize)]
struct MediaRulesRaw {
    #[serde(default)]
    media: MediaSectionRaw,
}

#[derive(Debug, Deserialize, Default)]
struct MediaSectionRaw {
    #[serde(default)]
    apps: Vec<String>,
}

/// 解析 `media_apps.toml` 文本，返回小写进程名白名单。
pub fn load_media_whitelist_from_str(text: &str) -> Result<Vec<String>, RulesError> {
    let raw: MediaRulesRaw = toml::from_str(text)?;
    let mut out = Vec::new();
    for app in raw.media.apps {
        let key = normalize_rule_key(&app);
        if !key.is_empty() && !out.contains(&key) {
            out.push(key);
        }
    }
    Ok(out)
}

/// 从文件读取 `media_apps.toml`。
pub fn load_media_whitelist_file(path: &Path) -> Result<Vec<String>, RulesError> {
    let text = std::fs::read_to_string(path)?;
    load_media_whitelist_from_str(&text)
}

/// 编译进程序的默认全屏媒体兜底白名单。
pub fn default_media_whitelist() -> Vec<String> {
    load_media_whitelist_from_str(DEFAULT_MEDIA_APPS_TOML)
        .expect("内置 assets/rules/media_apps.toml 必须可解析")
}
