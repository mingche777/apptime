# 更新日志

本文件记录 AppTimeTracker 的主要版本变更；格式参考 Keep a Changelog，版本号遵循语义化版本。

## [1.2.1] - 2027-01-01

修复主程序被编译为控制台子系统导致启动时出现空白终端窗口的问题。

### 修复

- **启动出现标题为 “AppTimeTracker” 的空白 Windows Terminal / 控制台黑窗口**：主程序 `apptime.exe` 之前使用默认控制台子系统（PE `Subsystem = 3 / IMAGE_SUBSYSTEM_WINDOWS_CUI`），双击启动、开始菜单启动或开机自启时系统会附带创建控制台窗口。现主程序源码声明 `#![windows_subsystem = "windows"]`（PE `Subsystem = 2 / IMAGE_SUBSYSTEM_WINDOWS_GUI`），不再创建任何控制台窗口；运行日志仍全部写入数据目录 `logs\apptime.log`。
- `apptime-cli.exe` 保持控制台子系统（`Subsystem = 3`），命令行查询/导入/导出/校验等输出不变。

## [1.2.0] - 2027-01-01

桌面小组件交互修复（嵌入桌面层形态下拖动/双击/右键失效）与新增置顶/置底切换、缩放置顶持久化、隐藏与恢复入口。

### 修复（桌面小组件交互）

- **嵌入桌面层时鼠标消息被桌面图标层拦截**：小组件原先挂到壁纸层 `WorkerW`（位于 `SHELLDLL_DefView` 之下且常带 `WS_EX_TRANSPARENT`），桌面图标列表控件覆盖全屏，导致拖动、双击、右键全部无响应。现改为挂到直接承载 `SHELLDLL_DefView` 的桌面宿主窗口（Win11 通常为 `Progman`，经典结构为含 `SHELLDLL_DefView` 的 `WorkerW`），并置于该宿主子窗口 Z 序顶层（高于桌面图标层，`HWND_TOP`），同时在每次 UI 定时器中保持该 Z 序，确保“显示桌面”/Explorer 刷新后仍能接收鼠标消息。
- **置顶浮窗形态与降级形态**：`widget_layer = "topmost"` 或 `--widget-fallback`（以及嵌入失败自动降级）时使用 `WS_EX_TOPMOST` 浮窗，同样支持拖动、双击、右键、缩放、隐藏与恢复。

### 新增（桌面小组件）

- **层级自由切换（总在最上面 / 沉到最下面）**：新增配置项 `ui.widget_layer`（`"bottom"` 默认：沉到所有程序最下面/嵌入桌面层；`"topmost"`：总在所有程序最上面/置顶浮窗）；可在小组件右键菜单、托盘菜单或设置页切换，热更新外部编辑亦可触发重建；切换保留位置与尺寸。
- **窗口缩放与尺寸持久化**：拖动小组件四边/四角即可缩放（边缘 6px 热区，光标随边/角变化，带最小/最大尺寸限制；内容行随高度自适应裁剪）；松开后写入 `config.toml` 的 `ui.widget_w` / `ui.widget_h`（`None` 表示按 Top N 自动计算默认大小），重启/重新显示后恢复；右键菜单新增“重置为默认大小”。
- **隐藏与恢复**：右键菜单“隐藏小组件”写入 `ui.widget_enabled = false` 并记录日志；托盘菜单“显示桌面小组件”或设置页“显示桌面小组件”开关可恢复显示（保留上次位置、尺寸与层级）。
- 底部提示更新为“拖动空白处移动 · 拖边缘缩放 · 双击进程跳转任务管理器 · 右键菜单”；拖动/缩放/右键菜单/双击/层级切换/隐藏/恢复均写入运行日志。

### 文档与配置

- `config.toml` 的 `[ui]` 新增 `widget_layer`（默认 `"bottom"`）、`widget_w`、`widget_h`（默认不写入，首次拖动缩放后保存），旧配置文件缺省字段自动使用默认值；README 与方案文档同步更新小组件交互、层级切换、缩放与隐藏恢复说明。

## [1.1.0] - 2027-01-01

安装向导自定义安装目录与安装前目录校验。

### 新增（安装向导）

- **“选择安装位置”页支持自定义目录**：默认目录仍为 `%LOCALAPPDATA%\Programs\AppTimeTracker`（默认值使用 `$LOCALAPPDATA` 变量，运行时按当前用户展开）；可直接在输入框输入或点击「浏览(B)...」选择其它当前用户可写目录，完整支持含**中文与空格**的路径。升级时默认沿用上次 `InstallLocation`（含自定义安装目录）。
- **默认目录回退保护**：启动时若注册表 `InstallLocation` 指向已不可用目录（被删除、只读或 Windows / Program Files / Common Files 等系统目录），自动忽略该残留值并回退到 `%LOCALAPPDATA%\Programs\AppTimeTracker`，避免向导默认值落在无写入权限的位置；合法自定义目录的升级沿用不受影响。
- **安装前目录校验**（交互安装离开目录页时执行，静默安装 `.onInit` 复用同一校验）：
  - 规范化输入：去除首尾空白、首尾双引号与尾随反斜杠（保留 `C:\` 盘符根形式）；
  - 必须为本机绝对路径（`X:\...`），拒绝相对路径、空路径与磁盘根目录；
  - 拒绝 Windows、Program Files / Program Files (x86)、Common Files 等系统/受限目录（保持按用户安装、无需管理员权限）；
  - 拒绝目标位置已存在的同名文件；
  - 实际创建目录（如不存在）并写入后再删除临时探测文件验证**可写性**；
  - 交互模式校验失败弹出具体原因并**留在目录页**（不会等到复制文件中途才失败）；静默模式（`/S`，含 `/D=`）校验失败静默退出，退出码 `2`。
- 自定义目录下安装、升级、卸载全链路：卸载项 `InstallLocation` / `UninstallString` / `QuietUninstallString` / `DisplayIcon`、开始菜单与桌面快捷方式、HKCU `Run` 自启命令均指向实际安装目录；卸载仅删除程序已知文件并仅在目录为空时移除目录（不递归删除自定义目录中的其它文件）。

### 变更

- 静默安装 `/D=<目录>` 的行为与参数约定保持不变（须位于命令行末尾且路径不加引号），新增复用上述安装前校验。
- 安装向导目录页文案更新：说明默认目录、支持自定义中文/空格路径以及安装前可写性检查。

### 修复

- 静默安装 `/S /D=<目录>` 时，目录校验不再覆盖命令行参数寄存器，`/AUTOSTART`、`/NOAUTOSTART`、`/DESKTOPSHORTCUT` 在含自定义目录（含中文与空格）时仍被正确识别。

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
