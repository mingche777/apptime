//! 进程口径纯逻辑：进程名归一化、任务管理器三类分组、同名 PID 归并、排除列表、前台去抖动。
//!
//! 平台相关的"前台窗口 → PID → 映像名 / UWP 子窗口映射 / 可见窗口枚举"在
//! `platform::windows::process` 中完成；本模块只依赖规则与纯数据，便于单元测试。

use std::collections::{BTreeMap, HashSet};

use crate::domain::model::{
    process_key, Foreground, PidMetrics, ProcessGroupKind, ProcessIdentity, ProcessLiveRow,
    ProcessMetricInput,
};
use crate::domain::rules::ProcessRules;

/// 分类结果（含"是否应在列表中隐藏"）。`hidden` 目前只用于"仅作为 UWP 宿主、自身无可见窗口"的进程。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classified {
    pub display_name: String,
    pub group_kind: ProcessGroupKind,
    pub group_label: Option<String>,
    pub hidden: bool,
}

/// 进程解析器：规则 + 排除列表 + 自身 PID / 进程名（同名多实例也不计时、不显示）。
#[derive(Debug, Clone)]
pub struct ProcessResolver {
    rules: ProcessRules,
    excluded: HashSet<String>,
    self_pid: Option<u32>,
    self_name: Option<String>,
}

impl ProcessResolver {
    pub fn new<I, S>(rules: ProcessRules, excluded: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let excluded = excluded
            .into_iter()
            .map(|s| process_key(s.as_ref()))
            .filter(|s| !s.is_empty())
            .collect();
        Self {
            rules,
            excluded,
            self_pid: None,
            self_name: None,
        }
    }

    pub fn with_self_pid(mut self, self_pid: u32) -> Self {
        self.self_pid = Some(self_pid);
        self
    }

    /// 设置本工具进程映像名（如 `apptime.exe`）：所有同名实例均不计时、不显示。
    pub fn with_self_name(mut self, name: &str) -> Self {
        let key = process_key(name);
        self.self_name = if key.is_empty() { None } else { Some(key) };
        self
    }

    fn is_self_name(&self, name: &str) -> bool {
        self.self_name
            .as_deref()
            .is_some_and(|s| s == process_key(name))
    }

    pub fn set_self_pid(&mut self, self_pid: u32) {
        self.self_pid = Some(self_pid);
    }

    pub fn self_pid(&self) -> Option<u32> {
        self.self_pid
    }

    pub fn rules(&self) -> &ProcessRules {
        &self.rules
    }

    /// 热更新排除列表（不计时、不显示；媒体状态检测同样跳过这些进程）。
    pub fn set_excluded<I, S>(&mut self, excluded: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.excluded = excluded
            .into_iter()
            .map(|s| process_key(s.as_ref()))
            .filter(|s| !s.is_empty())
            .collect();
    }

    /// 排除列表（不计时、不在列表中显示；其媒体会话也不参与媒体状态检测）。不区分大小写。
    pub fn is_excluded(&self, name: &str) -> bool {
        self.excluded.contains(&process_key(name))
    }

    /// 归一化后的排除进程名列表（供媒体检测器匹配）。
    pub fn excluded_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.excluded.iter().cloned().collect();
        names.sort();
        names
    }

    /// 是否为本工具自身进程（自身 PID 或当前可执行文件名）。
    ///
    /// 采集器用它把本工具自己的面板/窗口视为"无前台变化"（映射为 `Foreground::Unknown`），
    /// 这样打开本工具面板时当前应用显示不会被切换成工具自身或清空。
    pub fn is_own_process(&self, pid: u32, name: &str) -> bool {
        self.self_pid == Some(pid) || self.is_self_name(name)
    }

    /// 平台层的"强制排除"：本工具自身 PID / 进程名，或命中排除列表的进程名。
    pub fn is_suppressed(&self, pid: u32, name: &str) -> bool {
        self.self_pid == Some(pid) || self.is_self_name(name) || self.is_excluded(name)
    }

    /// 该进程名是否应参与"运行即计入"的时长累计（v1.3.0 口径）。
    ///
    /// 排除：空名、用户排除列表、UWP 宿主隐藏项，以及按规则归入"Windows 进程"分组的系统进程
    ///（System / svchost.exe / csrss.exe / dwm.exe 等）。此处仅按进程名与规则分类，
    /// 无法判断可见窗口的进程按无可见窗口处理（规则表内的应用仍优先归入"应用"）。
    pub fn is_timed_name(&self, name: &str) -> bool {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return false;
        }
        let key = process_key(trimmed);
        if key.is_empty() || self.is_excluded(&key) || self.is_self_name(trimmed) {
            return false;
        }
        let c = self.classify(trimmed, false);
        !c.hidden && c.group_kind != ProcessGroupKind::Windows
    }

    /// 按规则与"是否有可见顶层窗口"分类一个进程名。
    ///
    /// 判定顺序：
    /// 1. UWP 宿主且没有自己的可见窗口 → 隐藏（不单独成行、不计时）；
    /// 2. 命中 `[apps]` 规则 → 按规则给出分组与显示名；
    /// 3. 有可见顶层窗口 → "应用"，显示名/分组名回退为进程映像名；
    /// 4. 命中 `[windows_processes]` → "Windows 进程"；
    /// 5. 命中 `[background_processes]` 或其余 → "后台进程"。
    pub fn classify(&self, name: &str, has_visible_window: bool) -> Classified {
        let key = process_key(name);
        let has_window = has_visible_window && key != "system idle process";
        if self.rules.is_uwp_host(&key) && !has_window {
            return Classified {
                display_name: name.trim().to_string(),
                group_kind: ProcessGroupKind::Background,
                group_label: None,
                hidden: true,
            };
        }
        if let Some(app) = self.rules.app_rule(&key) {
            let group_label = if app.kind == ProcessGroupKind::App {
                Some(
                    app.group_label
                        .clone()
                        .unwrap_or_else(|| app.display_name.clone()),
                )
            } else {
                app.group_label.clone()
            };
            return Classified {
                display_name: app.display_name.clone(),
                group_kind: app.kind,
                group_label,
                hidden: false,
            };
        }
        if has_window {
            return Classified {
                display_name: name.trim().to_string(),
                group_kind: ProcessGroupKind::App,
                group_label: Some(name.trim().to_string()),
                hidden: false,
            };
        }
        if self.rules.is_windows_process(&key) {
            return Classified {
                display_name: name.trim().to_string(),
                group_kind: ProcessGroupKind::Windows,
                group_label: None,
                hidden: false,
            };
        }
        Classified {
            display_name: name.trim().to_string(),
            group_kind: ProcessGroupKind::Background,
            group_label: None,
            hidden: false,
        }
    }

    /// 生成进程身份（用于前台计时与展示）。空进程名回退为 `[pid N]`。
    pub fn identity_for(&self, pid: u32, name: &str, has_visible_window: bool) -> ProcessIdentity {
        let safe_name = safe_process_name(pid, name);
        let c = self.classify(&safe_name, has_visible_window);
        ProcessIdentity {
            pid,
            name: safe_name,
            display_name: c.display_name,
            group_kind: c.group_kind,
            group_label: c.group_label,
        }
    }

    /// 同名进程归并 + 分组 + 过滤（自身 PID / 排除项 / 隐藏的 UWP 宿主 / "Windows 进程"分组）。
    ///
    /// 排除列表变更后由 `set_excluded` 热更新，下一次 `merge_rows` / `is_suppressed` 即生效。
    /// 自 1.3.0 起系统进程（"Windows 进程"分组）既不计时也不在主列表显示，因此统一在此过滤。
    ///
    /// - 统计键 = 进程名（不区分大小写），同行内多个 PID 的 CPU%/内存累加；
    /// - `visible_pids` 为拥有可见顶层窗口的 PID 集合（含 UWP 映射后的真实进程 PID）；
    /// - `foreground_pid` / `foreground_name` 用于高亮当前前台行与展开明细中的前台 PID。
    pub fn merge_rows(
        &self,
        metrics: &[ProcessMetricInput],
        visible_pids: &HashSet<u32>,
        foreground_pid: Option<u32>,
        foreground_name: Option<&str>,
    ) -> Vec<ProcessLiveRow> {
        struct Acc {
            name: String,
            pids: Vec<PidMetrics>,
            cpu_pct: f32,
            mem_bytes: u64,
            has_visible: bool,
        }

        let mut acc: BTreeMap<String, Acc> = BTreeMap::new();
        for m in metrics {
            if self.self_pid == Some(m.pid) {
                continue;
            }
            let name = safe_process_name(m.pid, &m.name);
            let key = process_key(&name);
            if self.is_excluded(&key) || self.is_self_name(&name) {
                continue;
            }
            let is_fg = foreground_pid == Some(m.pid);
            let entry = acc.entry(key).or_insert_with(|| Acc {
                name,
                pids: Vec::new(),
                cpu_pct: 0.0,
                mem_bytes: 0,
                has_visible: false,
            });
            entry.pids.push(PidMetrics {
                pid: m.pid,
                is_foreground: is_fg,
                cpu_pct: m.cpu_pct,
                mem_bytes: m.mem_bytes,
            });
            entry.cpu_pct += m.cpu_pct;
            entry.mem_bytes = entry.mem_bytes.saturating_add(m.mem_bytes);
            if visible_pids.contains(&m.pid) {
                entry.has_visible = true;
            }
        }

        let fg_key = foreground_name.map(process_key);
        let mut rows = Vec::with_capacity(acc.len());
        for (key, mut a) in acc {
            let c = self.classify(&a.name, a.has_visible);
            if c.hidden || c.group_kind == ProcessGroupKind::Windows {
                continue;
            }
            a.pids.sort_by_key(|p| p.pid);
            let is_foreground =
                a.pids.iter().any(|p| p.is_foreground) || fg_key.as_deref() == Some(key.as_str());
            rows.push(ProcessLiveRow {
                process_name: a.name,
                display_name: c.display_name,
                group_kind: c.group_kind,
                group_label: c.group_label,
                pids: a.pids,
                cpu_pct: a.cpu_pct,
                mem_bytes: a.mem_bytes,
                today_duration_s: 0,
                is_foreground,
            });
        }
        rows.sort_by(|a, b| {
            process_key(&a.process_name)
                .cmp(&process_key(&b.process_name))
                .then_with(|| a.process_name.cmp(&b.process_name))
        });
        rows
    }
}

fn safe_process_name(pid: u32, name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        format!("[pid {}]", pid)
    } else {
        trimmed.to_string()
    }
}

/// 前台进程去抖动（对应方案 3.2 第 4 条）：
///
/// - `Unknown`（`GetForegroundWindow` 返回空等）：视为噪声，返回上一次稳定值；
/// - 首次有效采样立即接受（避免启动丢首秒）；
/// - 切换到不同进程名：需连续 2 个有效采样一致才生效（单帧切走又切回不切分片段）；
/// - 同名不同 PID（如 Chrome 多窗口）：不视为切换，仅刷新 PID。
#[derive(Debug, Clone, Default)]
pub struct ForegroundDebouncer {
    stable: Option<Foreground>,
    candidate: Option<Foreground>,
    streak: u8,
}

impl ForegroundDebouncer {
    pub const REQUIRED_STREAK: u8 = 2;

    pub fn new() -> Self {
        Self::default()
    }

    pub fn stable(&self) -> Option<&Foreground> {
        self.stable.as_ref()
    }

    pub fn reset(&mut self) {
        self.stable = None;
        self.candidate = None;
        self.streak = 0;
    }

    pub fn observe(&mut self, raw: Foreground) -> Foreground {
        if matches!(raw, Foreground::Unknown) {
            return self.stable.clone().unwrap_or(Foreground::Unknown);
        }
        let raw_key = raw.switch_key();
        if let Some(stable) = &self.stable {
            if stable.switch_key() == raw_key {
                // 同一进程名（可能换了 PID / 大小写）：刷新 PID，不触发切换
                self.stable = Some(raw.clone());
                self.candidate = None;
                self.streak = 0;
                return raw;
            }
            match &self.candidate {
                Some(cand) if cand.switch_key() == raw_key => {
                    self.streak = self.streak.saturating_add(1);
                }
                _ => {
                    self.candidate = Some(raw.clone());
                    self.streak = 1;
                }
            }
            if self.streak >= Self::REQUIRED_STREAK {
                self.stable = Some(raw.clone());
                self.candidate = None;
                self.streak = 0;
                return raw;
            }
            return self.stable.clone().unwrap_or(Foreground::Unknown);
        }
        // 首次有效采样：直接接受
        self.stable = Some(raw.clone());
        self.candidate = None;
        self.streak = 0;
        raw
    }
}
