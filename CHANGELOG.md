# 更新日志

本文件记录 AppTimeTracker 的主要版本变更；格式参考 Keep a Changelog，版本号遵循语义化版本。

## [1.0.0] - 2027-01-01

首个开源发布候选（v1.0.0）。包含 M0–M5 全部里程碑能力与按用户 NSIS 安装包。

### 新增（功能）

- **逐进程口径统计**：1 秒采样；前台窗口 → PID → 进程名（同名多 PID 归并）；UWP 窗口映射（如 `SystemSettings.exe`）；任务管理器式分组（应用 / 后台进程 / Windows 进程，规则见 `assets/rules/process_groups.toml`）。
- **计时规则**：60 秒空闲阈值（可调）；系统级媒体播放豁免（GSMTC + WASAPI，含后台音乐，可关闭）；锁屏 / 休眠 / 暂停不计时；单调时钟防漂移；异常间隔与跨日切分；排除进程不产生片段且不参与媒体豁免；自身 PID 不计时。
- **主面板（进程列表）**：今日使用时长 / CPU / 内存列，按任务管理器 2 秒口径刷新；分组折叠、列排序、搜索、展开同名 PID 明细、当前前台高亮；双击/右键跳转任务管理器（置前 + 剪贴板 + 提示，UIA 可访问时自动选中）。
- **历史面板**：日/周/月汇总、日历热力图、单进程趋势、单日时间线（纯自绘，无图表重依赖）；CSV 导出（汇总/明细，默认不含完整路径）。
- **桌面常驻小组件**：优先嵌入桌面层（`WorkerW`/`Progman`），失败降级置顶浮窗；当前进程 + 本次/今日时长 + 今日总时长 + Top N（可选 CPU/内存）；右键菜单、双击跳转、拖动持久化、透明度/TopN 配置。
- **托盘**：提示当前前台进程与时长；暂停/继续、打开面板、隐藏小组件、退出（保留自启）/ 退出并关闭自启。
- **设置页**：采样周期、空闲阈值、指标周期、媒体豁免、自启开关（读注册表回显，支持被系统禁用后“重新启用”）、排除进程界面化增删、自动清理、导出、清空、小组件与分组显示。
- **首次运行隐私说明页**：展示“统计什么 / 不统计什么”，确认后才开始计时（`--autostart` 静默启动除外）。

### 新增（存储、自启与稳定性）

- SQLite（WAL）存储：`process` / `usage_session` / `daily_process_stat` / `meta`；批量写缓冲（≥30 条或 60 秒提交）；`run_marker` 异常退出恢复（最多丢 1 个 flush 周期）；日汇总校验；每月自动清理最早一天明细（保留日汇总）；一键清空。
- 开机自启（M4）：HKCU `Run` 键读写、`StartupApproved\Run` 系统禁用状态双向同步；`--autostart` 静默模式；单实例（重复普通启动唤起已有面板、重复 `--autostart` 静默退出）；启动时对账（注册/修复/清理残留/保留系统禁用）。
- `config.toml` 全量加载与热更新：外部编辑后自动生效并写日志；解析失败保留当前配置并提示；`privacy.exclude_processes` 热更新立即截断正在计时的片段。
- 资源打磨：日志 5 MB × 3 轮转；进程元数据缓存 2048 上限；图标异步加载缓存 256 上限；GDI 画刷/画笔线程本地缓存；进程快照缓冲 2 MB 复用。

### 新增（发布工程，M5）

- **NSIS 按用户安装包**（`installer/apptime.nsi`）：`RequestExecutionLevel user`（无需管理员、不弹 UAC），默认安装到 `%LOCALAPPDATA%\Programs\AppTimeTracker`；写入 HKCU 卸载项（控制面板 / 设置 → 应用）、开始菜单快捷方式（主程序 + 卸载入口）、可选桌面快捷方式；默认勾选“随 Windows 启动”。
- **静默参数**：安装 `/S`、`/AUTOSTART`、`/NOAUTOSTART`、`/DESKTOPSHORTCUT`、`/RUN`、`/D=<目录>`；卸载 `/S`（默认保留数据）、`/DELETEUSERDATA`、`/KEEPDATA`。
- **升级**：覆盖安装保留 `%LOCALAPPDATA%\AppTimeTracker`；旧进程运行中时提示并自动正常关闭（`WM_CLOSE` → flush 数据）后再替换文件。
- **卸载**：停止进程、删除 Run/StartupApproved 自启项、安装器偏好键、快捷方式、卸载项与安装目录；最后询问是否删除用户数据（保留 / 删除两种选择）。
- **版本信息与图标**：`build.rs` 通过 Windows SDK `rc.exe` 为 `apptime.exe` / `apptime-cli.exe` 嵌入图标、版本信息资源与 `asInvoker` manifest；安装包具备图标与版本信息。
- **构建与校验**：`scripts/build_installer.ps1` 自动读取版本、校验体积预算（exe ≤ 10 MB、安装包 ≤ 15 MB）、生成 `SHA256SUMS.txt`，并提供可选的 `signtool` 代码签名钩子（默认留空，未配置时构建未签名包）。
- **开源工程**：MIT / Apache-2.0 双许可（`LICENSE-MIT` + `LICENSE-APACHE`）、`README.md`（数据边界 / 安装 / 卸载 / 构建 / 已知限制）、`CONTRIBUTING.md`、`THIRD_PARTY_LICENSES.md`、`CHANGELOG.md`、截图、`.github/workflows/ci.yml`（fmt / clippy -D warnings / test / release / NSIS / 校验和 / artifact 上传）。
- 应用新增 `--version` 输出；启动时读取并消费安装器写入的 `HKCU\Software\AppTimeTracker\StartOnLogin` 首选项（应用到 `config.toml` 后删除该值），保证安装/升级时勾选或取消自启不会被旧配置覆盖。

### 已知问题

- 默认配置（桌面小组件开启）稳态 CPU 均值约 0.77%、5 s 窗口 P95 约 1.54%，高于方案目标（均值 ≤ 0.5%、P95 ≤ 1.0%）；关闭小组件时约 0.46%。RSS（约 8.8 MB）、私有工作集、句柄、进程快照耗时均达标。
- 未签名安装包可能触发 SmartScreen“未知发布者”提示；请以 `SHA256SUMS.txt` 为准。
- 仅支持 Windows 10 / 11 x64；仅安装包交付（无便携版）。
