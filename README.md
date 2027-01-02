# AppTimeTracker

Windows 专属、常驻后台的**按进程口径应用使用时间统计工具**：托盘 + 主面板（进程列表）+ 桌面小组件三入口，极低资源占用、开机自启可关闭、**数据只存本机、默认不联网**、MIT / Apache-2.0 双许可开源。

> 当前版本：**v1.4.0**　平台：Windows 10 / 11（x64）　交付形态：NSIS 按用户安装包（免管理员、无 UAC）

---

## 功能概览

- **统计口径对齐任务管理器**：逐进程计时，键为进程映像名（如 `chrome.exe`），同名多 PID 归并；**运行即计入**——只要进程在运行就累计时长，不再要求它是前台进程，多个进程同时运行则各自累计（同一时段可重叠，合计可能超过实际经过时间）；Windows 系统进程（任务管理器「Windows 进程」分组）与本工具自身不计时。浏览器只按浏览器进程整体计时，**不记录网址/域名/页面标题**。
- **主面板 = 进程列表**：顶部主位置显示当前前台应用的**今日累计时长**（含实时值、按秒刷新）与**今日第一次开始使用时刻**（`HH:MM`，跨日带日期），不再展示「今日合计」；进程列表每行显示进程图标、名称/分组、今日运行时长、CPU、内存；按「应用 / 后台进程」分组（Windows 系统进程固定排除，不显示也不计时），可折叠、排序、搜索、展开同名 PID 明细；注明「运行即计入，可与其他程序重叠」；双击或右键可跳转任务管理器定位（置前 + 剪贴板 + 提示，UIA 可访问时自动选中）。
- **桌面常驻小组件**：默认沉到桌面层（嵌入桌面，失败自动降级为置顶浮窗），主位置展示当前前台应用的今日累计时长与开始时间（不再展示今日总时长），下方为 Top N 进程；可拖动空白处移动、拖四边/四角缩放、双击进程跳转任务管理器、右键菜单；支持在「总在所有程序最上面 / 沉到所有程序最下面（桌面层）」之间自由切换、隐藏后从托盘菜单/设置页恢复；位置与尺寸持久化到 `config.toml`。
- **托盘常驻**：当前前台应用的今日累计与开始时间提示；暂停/继续记录、打开面板、隐藏小组件、退出（保留自启）/ 退出并关闭自启。
- **计时规则**：1 秒采样；**空闲（无键鼠输入）仍照常计入**，空闲阈值只用于界面状态显示；媒体播放状态仅用于界面展示，不影响时长归属；锁屏、休眠、注销/关机、手动暂停期间不计时；异常间隔不把睡眠时间误记到进程上；跨日按本地日切分。
- **本地存储与导出**：SQLite（WAL）+ 日汇总；多个进程的片段可重叠存储，日汇总为各进程运行时长之和；崩溃/强杀后最多丢 1 个 flush 周期；每月自动清理一次最早一天的明细（保留日汇总）；CSV 导出（汇总/明细）；一键清空。
- **可配置**：`config.toml` 全量热更新（采样周期、空闲显示阈值、指标周期、排除进程、小组件透明度/TopN/层级/位置/尺寸、自动清理、媒体状态检测等）；设置页提供界面化开关与排除进程编辑。
- **开机自启与可关闭性**：HKCU `Run` 键 + `StartupApproved\Run` 系统禁用状态双向同步；`--autostart` 静默启动（不弹窗、不弹首次引导、仅托盘 + 小组件并立即采集）；单实例；`asInvoker` 不请求管理员权限，无服务、无驱动、不注入其它进程。
- **纯 GUI 子系统无黑窗口**：主程序 `apptime.exe` 为 Windows GUI 子系统（双击启动、快捷方式启动、开机自启均不创建控制台/终端窗口），所有日志写入 `logs\apptime.log`；命令行工具 `apptime-cli.exe` 保持控制台子系统。

## 截图

| 主面板（进程列表） | 桌面小组件（`--autostart` 静默启动后） |
|---|---|
| ![主面板](docs/screenshots/main-panel.png) | ![桌面小组件](docs/screenshots/desktop-widget.png) |

首次运行隐私说明页：

![首次运行隐私说明](docs/screenshots/first-run.png)

## 计时口径（v1.3.0 起：运行即计入）

| 场景 | 是否计入 | 说明 |
|---|---|---|
| 进程在运行（前台或后台） | **计入** | 只要出现在系统进程列表中且不是系统进程/排除项，就按进程名独立累计；多个进程同时运行各自累计 |
| 同一时段多个进程 | **重叠累计** | 每进程一条独立时间片段；进程列表的「今日运行时长」为各进程自身累计，各进程之和可能大于实际经过时间（界面不再展示今日合计） |
| 无键鼠输入（空闲） | **计入** | 空闲仅让界面状态显示「空闲中（仍在计时）」，不截断、不扣除时长 |
| 系统媒体播放（含后台音乐） | **不影响计时** | 仅用于界面状态展示（可通过 `advanced.media_status_detection` 关闭检测），不再影响时长归属 |
| 锁屏 / 休眠 | 不计 | 锁屏（或断开）与休眠期间关闭所有打开片段，恢复后按当前运行进程重新开启 |
| 注销 / 关机 | 不计 | 正常退出/关机时结束全部片段并 flush；异常断电后由异常间隔兜底，不把空档算给任何进程 |
| 手动暂停 | 不计 | 托盘/右键/设置暂停后关闭全部片段，恢复后重新开启 |
| Windows 系统进程 | 不计、不显示 | 按任务管理器「Windows 进程」分组规则排除（`System`、`svchost.exe`、`csrss.exe`、`dwm.exe` 等）；主列表也不显示 |
| 本工具自身 / 排除进程 | 不计、不显示排除项 | `apptime.exe` 自身不计；`privacy.exclude_processes` 中的进程不计时且不在列表显示 |

- 计时以 1 秒采样、单调时钟差值累计；进程退出仅结束它自己的片段（`end_reason=process_exit`），其他进程继续；跨本地午夜按日拆段。
- **前台窗口**仅用于展示当前前台应用（其今日累计与首次开始使用时刻）与列表高亮，不再决定计时归属。
- 旧版 1.2.x 及更早数据保持兼容：历史片段中的 `switch` / `idle` 结束原因保留可读，新口径不再产生这两种原因。

## 界面显示口径（v1.4.0：屏幕使用时间语义）

主面板与桌面小组件移除「今日合计/总时长」这一块展示，主位置改为显示**当前前台应用**：

| 显示项 | 取值 |
|---|---|
| 应用名 | 当前前台且参与计时的进程显示名（如 `chrome.exe` → Google Chrome，系统进程/排除项/本工具自身不显示为当前应用） |
| 今日累计时长 | 该进程**今日累计**（已关闭片段账本 + 当前打开片段实时值），按秒刷新，例如 `12m 05s` / `1h 02m 03s`；与进程列表该行「今日运行时长」及库内 `daily_process_stat` 一致（实时值在 flush/退出后落库） |
| 开始时间 | 该进程**今日第一次开始使用**的时刻（当天最早片段的 `started_at`）；同日显示 `HH:MM`，跨日带日期 `YYYY-MM-DD HH:MM` |

- 沿用「运行即计入」：切到其他程序只切换显示对象，**不重置、不停止**；被切走的程序在后台继续累计，切回时显示已增长的今日累计；进程列表与小组件 Top N 的累计时长保留。
- **今日第一次开始使用时刻**：启动时由库内当日 `usage_session` 最早片段回填；运行中随新片段更新取最早；跨日时随账本切换到新一天（持续运行的应用新一天从 `00:00:00` 起算，开始时刻随之切换）。
- 锁屏 / 休眠 / 手动暂停期间：保持当前应用展示且今日累计冻结不再增长，解锁/恢复后继续累计（不改变 1.3.0 的片段关闭与不计时逻辑）。
- 打开本工具主面板时（本工具自身成为前台）视为无前台变化，保持显示原当前应用，不会把当前应用切成本工具或清空。
- 托盘提示与托盘菜单当前项同步显示「当前应用 · 今日累计 · 开始时间」；不再展示今日合计。

`config.toml` 中与计时口径相关的配置（均可热更新）：

```toml
[general]
sample_interval_ms = 1000        # 采样周期（毫秒）
idle_threshold_s = 60            # 空闲「状态显示」阈值（秒）；仅影响界面显示“空闲中（仍在计时）”，不影响计时；0=不判定空闲

[advanced]
media_status_detection = true    # 空闲时检测系统媒体播放，仅用于界面状态展示，不影响计时（旧键 media_exempt_idle 仍可读取）
```

## 桌面小组件：形态、交互与配置

小组件有两种形态（对应 `config.toml` 的 `[ui] widget_layer`），可随时切换且保留位置/尺寸：

| 形态 | `widget_layer` | 说明 |
|---|---|---|
| 沉到所有程序最下面（桌面层，默认） | `"bottom"` | 作为桌面宿主窗口（`Progman` 或承载 `SHELLDLL_DefView` 的 `WorkerW`）的子窗口并置于桌面图标层之上，窗口在桌面层、低于所有普通应用窗口，点击桌面/显示桌面后仍可见；若嵌入失败自动降级为置顶浮窗（日志 `status=fallback:topmost:*`） |
| 总在所有程序最上面（置顶浮窗） | `"topmost"` | 顶层 `WS_EX_TOPMOST` 浮窗，始终位于所有应用窗口之上；`--widget-fallback` 可在默认 `bottom` 配置下强制走置顶浮窗降级路径（用于验证降级形态） |

交互（两种形态一致，真实鼠标操作）：

- **拖动**：在空白处按住左键拖动即可移动窗口；松开后位置写入 `config.toml` 的 `ui.widget_x` / `ui.widget_y`，日志记录 `widget moved to (x,y)`。
- **缩放**：拖动窗口四边或四角（边缘 6px 逻辑热区，光标随边/角变化）；松开后尺寸写入 `ui.widget_w` / `ui.widget_h`（像素；缺省表示按 `widget_show_top_n` 自动计算默认高度），日志记录 `widget resized to WxH`；右键菜单“重置为默认大小”可清空自定义尺寸。
- **双击进程**：双击当前进程区或 Top N 列表行跳转任务管理器定位该进程；双击空白处打开主面板。
- **右键菜单**：暂停/继续记录、打开主面板、在任务管理器中查看当前进程、隐藏小组件、**总在所有程序最上面 / 沉到所有程序最下面（嵌入桌面层）**（随当前形态切换文案）、重置为默认大小。
- **隐藏与恢复**：右键菜单“隐藏小组件”把 `ui.widget_enabled` 置为 `false` 并销毁窗口（日志 `widget hidden`）；恢复入口为托盘图标右键菜单“显示桌面小组件”，或主面板“设置 → 显示桌面小组件”开关；恢复后沿用上次位置、尺寸与层级。

`config.toml` 中与小组件相关的 `[ui]` 字段（均可手改，保存后约 1 秒内热生效；`widget_layer` 变化会重建窗口）：

```toml
[ui]
widget_enabled = true          # 是否显示桌面小组件（右键“隐藏小组件”/托盘/设置页同步维护）
widget_opacity = 0.85          # 不透明度 0.2–1.0
widget_show_top_n = 5          # Top N 进程行数（0–20；0=只显示当前前台应用与状态）
widget_layer = "bottom"        # "bottom"=沉到所有程序最下面（桌面层）；"topmost"=总在所有程序最上面（置顶浮窗）
widget_x = 1660                # 左上角屏幕坐标（拖动后保存）
widget_y = 195
widget_w = 540                 # 自定义宽高（拖动边框缩放后保存；删除或省略则按 TopN 计算默认尺寸）
widget_h = 516
```

托盘菜单还提供“桌面小组件：总在最上面 / 沉到最下面（桌面层）”快捷切换项；切换、隐藏、恢复、拖动与缩放都会写入 `logs\apptime.log` 便于排查。小组件底部提示为“拖动空白处移动 · 拖边缘缩放 · 双击进程跳转任务管理器 · 右键菜单”。

## 数据边界（记什么 / 不记什么）

> 这是本项目的核心承诺：**数据只存本机、默认零网络请求、不采集内容**。源码公开便于独立审计；欢迎安全社区审查。

| 数据 | 是否采集 | 是否落盘 | 说明 |
|---|---|---|---|
| 进程名（映像名，如 `chrome.exe`） | 是 | 是 | 统计主键；同名进程归并 |
| 进程分组 / 显示名（任务管理器口径） | 是 | 是 | 应用分组、后台进程；Windows 系统进程不计时、不在列表显示（保留在规则表中仅用于排除） |
| 完整可执行路径 | 是（仅前台 PID，内存中） | **默认否** | 仅用于图标提取与任务管理器定位；只有用户显式开启 `privacy.store_process_path` 才写入 `process.image_path` |
| 进程 CPU / 内存（每 PID 当前值与同名合计） | 是（进程快照） | 否 | 仅用于实时进程列表展示，不写历史库、不写日志 |
| 进程 PID / 窗口句柄 | 是 | 否 | 仅内存 |
| 窗口标题 / 网址 / 页面内容 | **否** | **否** | 代码中不调用 `GetWindowTextW` 等读取标题的 API；不读 URL/域名；无浏览器扩展、无站点级统计 |
| 浏览器使用时长 | 是 | 是 | 仅计入浏览器进程（`chrome.exe` / `msedge.exe` / `firefox.exe` 等）的秒数 |
| 系统媒体播放状态（是否有媒体在播） | 是（仅空闲边界/空闲态低频按需查询） | 否 | 通过 GSMTC + WASAPI 判断布尔值，仅用于界面状态展示；不读取媒体内容、文件名、进度；不影响计时 |
| 键盘输入内容 / 按键、鼠标轨迹 | **否** | **否** | 仅用 `GetLastInputInfo` 的最后输入时间判断界面空闲状态；空闲仍照常计时 |
| 截屏 / 录屏 / 剪贴板 / 文件路径与文档名 | **否** | **否** | 明确不做（跳转任务管理器时仅在用户操作后把进程名写入剪贴板） |
| 网络访问 | **无** | — | 无任何网络请求代码、无遥测/崩溃上报；`[update].check_on_start` 默认 `false` |
| 崩溃上报 | 否 | — | 仅本地日志（5 MB × 3 轮转），用户可自行导出 |

**本地数据位置**（默认）：`%LOCALAPPDATA%\AppTimeTracker\`

| 文件 / 目录 | 内容 |
|---|---|
| `data.db`（含 `-wal` / `-shm`） | SQLite：`process`、`usage_session`（时间段明细）、`daily_process_stat`（日汇总）与少量 `meta`（如 schema 版本、安装 ID、清理月份） |
| `config.toml` | 用户配置（可手动编辑并热生效） |
| `logs\apptime.log`（及 `.1`..`.3`） | 本地运行日志（不含窗口标题、不含 CPU/内存指标） |
| `exports\` | 用户主动导出的 CSV |

- 首次运行必须阅读并确认隐私说明页后才开始计时；`--autostart` 静默启动（登录自启）除外。
- 权限最小化：主程序 manifest 为 `asInvoker`、安装包 `RequestExecutionLevel user`；安装到 `%LOCALAPPDATA%\Programs\AppTimeTracker`，不写 `Program Files`、不写 `HKLM`；无系统服务、无驱动。
- 卸载时**必须询问**是否删除用户数据；静默卸载默认保留、删除必须显式传 `/DELETEUSERDATA`。

## 安装

### 下载与校验

发布产物：`AppTimeTracker-Setup-1.4.0.exe` 与 `SHA256SUMS.txt`（同目录）。

```powershell
# 校验 SHA-256（应与 SHA256SUMS.txt / 发布说明一致）
Get-FileHash .\AppTimeTracker-Setup-1.4.0.exe -Algorithm SHA256
Get-Content .\SHA256SUMS.txt
```

> 未配置代码签名证书时，Windows SmartScreen 可能提示“未知发布者”；请以 SHA-256 校验值为准。代码签名是可选发布步骤（见「构建 → 可选代码签名」），仓库不包含任何证书或密码。

### 交互安装

双击 `AppTimeTracker-Setup-1.4.0.exe`：

1. **选择安装位置**：默认 `%LOCALAPPDATA%\Programs\AppTimeTracker`（默认值由 `$LOCALAPPDATA` 变量在运行时展开，按用户安装、**不需要管理员权限、不弹 UAC**）。可直接在输入框输入或点击「浏览(B)...」选择其它当前用户可写目录，支持含**中文与空格**的路径。离开该页前会进行安装前校验：规范化路径（去首尾空白、引号与尾随反斜杠）、要求本机绝对路径、拒绝磁盘根目录与 Windows / Program Files / Common Files 等系统目录、实际创建并试写-删除临时探测文件验证**可写性**；失败时弹出具体原因并留在本页，不会复制文件中途才失败；
2. 组件页：
   - **AppTimeTracker 主程序（必需）**：`apptime.exe`、`apptime-cli.exe`、许可证、README 与卸载程序；同时创建开始菜单文件夹 `AppTimeTracker`（主程序快捷方式 + “卸载 AppTimeTracker”快捷方式）并写入当前用户的卸载项；
   - **随 Windows 启动（推荐）**：交互安装**默认勾选**，写 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\AppTimeTracker = "<安装目录>\apptime.exe" --autostart`，并清除可能残留的 `StartupApproved` 禁用标记；
   - **创建桌面快捷方式**：默认不勾选；
3. 安装完成页可勾选「立即运行 AppTimeTracker」（首次正常运行会显示隐私说明页）。

安装器同时写入 `HKCU\Software\AppTimeTracker\StartOnLogin`（DWORD 1/0，作为待应用的首选项）：程序每次启动时若检测到该值，会先把它应用到 `config.toml` 的 `general.start_on_login` 并**消费（删除）该值**，随后按 `config.toml` 与 Run 键对账保持一致。这样安装/升级时的勾选（含取消勾选、重装）不会被旧配置覆盖，也不会影响安装后在设置页里的手动开关；卸载时删除整个 `HKCU\Software\AppTimeTracker` 键。

### 静默安装（脚本批量部署）

```powershell
# 静默安装，不启用自启（静默模式默认不勾选自启）
.\AppTimeTracker-Setup-1.4.0.exe /S

# 静默安装并启用开机自启
.\AppTimeTracker-Setup-1.4.0.exe /S /AUTOSTART

# 静默安装到自定义目录 + 自启 + 桌面快捷方式 + 安装后运行
.\AppTimeTracker-Setup-1.4.0.exe /S /AUTOSTART /DESKTOPSHORTCUT /D=D:\Tools\AppTimeTracker
```

| 参数 | 适用 | 说明 |
|---|---|---|
| `/S` | 安装 / 卸载 | 静默模式（无界面）。安装模式下自启默认**不启用**；卸载模式下默认**保留**用户数据 |
| `/D=<目录>` | 安装 | NSIS 原生参数：自定义安装目录，**必须放在命令行最后且路径不加引号**；与交互向导复用同一安装前校验（非法或不可写时静默退出，退出码 `2`） |
| `/AUTOSTART` | 安装 | 静默安装时启用“随 Windows 启动”（交互安装本就默认勾选） |
| `/NOAUTOSTART` | 安装 | 强制不启用自启（交互/静默均生效），并清理已有的 Run/StartupApproved 项 |
| `/DESKTOPSHORTCUT` | 安装 | 创建桌面快捷方式（静默模式默认不创建） |
| `/RUN` | 安装 | 静默安装完成后启动程序（首次运行会显示隐私说明页） |
| `/DELETEUSERDATA` | 卸载 | 静默卸载时一并删除 `%LOCALAPPDATA%\AppTimeTracker` |
| `/KEEPDATA` | 卸载 | 显式保留用户数据（默认行为） |

### 升级

直接运行新版安装包覆盖安装即可：

- 保留 `%LOCALAPPDATA%\AppTimeTracker` 下的全部用户数据与配置（升级不触碰该目录）；
- 若旧版本正在运行：交互安装会提示并**自动正常退出旧进程**（`WM_CLOSE` → 采集线程结束当前片段、flush 数据后退出；超时才强制结束，异常退出恢复兜底最多丢 1 个 flush 周期），再替换程序文件；静默安装自动完成同样流程；
- 安装目录默认沿用上次的 `InstallLocation`（读取卸载注册表项，自定义安装目录同样沿用；向导目录页会预填该路径），卸载项版本号与文件一并更新。

### 卸载

入口：Windows「设置 → 应用 → 已安装的应用 → AppTimeTracker → 卸载」，或开始菜单 `AppTimeTracker` 文件夹中的「卸载 AppTimeTracker」。

卸载流程：

1. 若程序正在运行，先提示并正常关闭（静默卸载自动关闭）；
2. 删除 `HKCU\...\Run\AppTimeTracker` 与 `StartupApproved\Run\AppTimeTracker`；
3. 删除 `HKCU\Software\AppTimeTracker` 安装器偏好键；
4. 删除开始菜单快捷方式与文件夹、桌面快捷方式（若曾创建）；
5. 删除 `HKCU\...\Uninstall\AppTimeTracker` 卸载项；
6. 删除安装目录内的已知程序文件与 `uninstall.exe`，并移除空的安装目录（不递归删除自定义目录中不属于本程序的其它文件）；
7. **最后询问是否同时删除用户数据**（`%LOCALAPPDATA%\AppTimeTracker`，含数据库、配置、日志、导出）：
   - 选择「是」：彻底删除该目录；
   - 选择「否」：保留数据，重新安装后可继续使用历史记录。

静默卸载：`uninstall.exe /S` 默认保留用户数据（不静默删除）；需要连数据一起删除时使用 `uninstall.exe /S /DELETEUSERDATA`。

## 构建

环境要求：

- Windows 10 / 11 x64；
- Rust stable（MSVC 工具链，开发环境 Rust 1.101）+ Visual Studio Build Tools 与 Windows SDK（`rc.exe` 用于嵌入图标/版本信息/manifest，未找到时构建脚本仅警告并跳过资源）；
- NSIS 3.x（开发与 CI 使用 3.13；`winget install NSIS.NSIS` 或 `choco install nsis`）。

```powershell
cd apptime

cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release

# 生成 NSIS 按用户安装包 + SHA-256（dist\AppTimeTracker-Setup-<version>.exe、dist\SHA256SUMS.txt）
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\build_installer.ps1
# 指定 makensis 位置：... -File scripts\build_installer.ps1 -Makensis "C:\Program Files (x86)\NSIS\makensis.exe"
```

构建脚本默认从 `Cargo.toml` 读取版本号（例如 `1.4.0` → 文件名 `AppTimeTracker-Setup-1.4.0.exe`、数值版本 `1.4.0.0`），可用 `-Version` 覆盖；脚本会校验可执行文件 ≤ 10 MB、安装包 ≤ 15 MB，并写出 `SHA256SUMS.txt`。

### 可选代码签名（默认留空）

仓库不包含证书；未配置时构建**未签名**安装包并在输出中注明 `Code signing not configured (optional, left empty)`。配置后脚本会先签 `apptime.exe` / `apptime-cli.exe`，打包后再签安装包（SHA-256 + RFC3161 时间戳）：

```powershell
# 本地
powershell -File scripts\build_installer.ps1 -SignPfx .\cert.pfx -SignPassword '<password>'
# 或环境变量 APPTIME_SIGN_PFX / APPTIME_SIGN_PFX_PASSWORD
```

CI 中对应仓库 Secrets `SIGN_PFX_BASE64`（PFX 文件的 Base64）与 `SIGN_PFX_PASSWORD`；未配置这两个 secret 时自动构建未签名安装包。

### CI

`.github/workflows/ci.yml`（GitHub Actions `windows-latest`）在 push / PR / tag / 手动触发时执行：

1. `cargo fmt --check`
2. `cargo clippy --all-targets --locked -- -D warnings`
3. `cargo test --locked`
4. `cargo build --release --locked`
5. `choco install nsis -y` 后运行 `scripts/build_installer.ps1`（生成安装包与 `SHA256SUMS.txt`，如配置了签名 secret 则自动签名）
6. 上传 `AppTimeTracker-Setup-*.exe` 与 `SHA256SUMS.txt` 为构建 artifact（保留 14 天）

## 项目结构

```
apptime/
├── Cargo.toml / Cargo.lock
├── build.rs                    # 嵌入图标、版本信息资源与 asInvoker manifest（rc.exe）
├── assets/
│   ├── apptime.ico             # 应用/安装包图标（多尺寸 32bpp，由 scripts/gen_icon.ps1 生成）
│   ├── apptime.manifest        # asInvoker + 系统 DPI 感知
│   └── rules/                  # 进程分组规则、媒体应用白名单
├── src/
│   ├── main.rs                 # GUI 主程序：托盘 + 主面板 + 桌面小组件 + 采集接线
│   ├── bin/apptime-cli.rs      # 命令行：存储校验/导入/查询/导出/清理/恢复
│   ├── autostart.rs            # HKCU Run / StartupApproved 读写、对账、安装器偏好读取
│   ├── config.rs               # 数据目录与 config.toml（默认值/校验/差异）
│   ├── domain/                 # 平台无关：计时状态机、进程解析/分组/归并、媒体纯逻辑
│   ├── platform/windows/       # Win32 采集：前台窗口、空闲、媒体(GSMTC/WASAPI)、进程快照、跳转任务管理器
│   ├── storage/                # SQLite schema/迁移、批量写缓冲、恢复、日汇总、月度清理
│   ├── export.rs / live.rs / runtime.rs
│   └── ui/                     # Win32/GDI 自绘：托盘、主面板、历史、设置、首次隐私页、小组件、图标异步加载
├── installer/apptime.nsi       # NSIS 按用户安装包脚本（含卸载与数据保留询问）
├── scripts/build_installer.ps1 # 打包 + 体积校验 + 可选签名 + SHA-256
├── scripts/gen_icon.ps1        # 重新生成 assets/apptime.ico
├── tests/                      # 单元/集成测试（状态机、存储、恢复、保留、CLI、导出、解析等）
├── docs/screenshots/           # README 截图
├── .github/workflows/ci.yml    # CI：fmt / clippy / test / release / NSIS / 校验和 / artifact
├── LICENSE-MIT / LICENSE-APACHE
├── THIRD_PARTY_LICENSES.md     # 依赖与许可证清单（由 cargo metadata 生成）
├── CONTRIBUTING.md / CHANGELOG.md / README.md
```

## 已知限制

- **CPU 占用**：v1.2.1 及之前基线（桌面小组件开启、进程快照每 2 秒一次）稳态 CPU 均值约 **0.77%**（5 s 窗口 P95 约 1.54%），高于方案 6.1 设定的 0.5% / 1.0% 目标；无小组件时均值约 0.46%，RSS（约 8.8 MB）、私有工作集、句柄数、进程快照耗时（P95 约 9.2 ms）均达标。v1.3.0/v1.4.0 为支撑「运行即计入」改为每秒一次全量进程快照（CPU/内存指标行仍每 2 秒刷新），快照频率提高后 CPU 占用可能高于上述基线，尚未重新做长时基准；该项已作为已知问题记录，不影响功能与正确性。
- 仅支持 Windows 10 / 11 x64；不提供 macOS / Linux，也不提供便携版（仅安装包交付）。
- 不做浏览器站点/页面级统计，不做应用分类/效率评分，不做云同步/账号/多设备聚合，不做员工监控。
- 未签名安装包在 SmartScreen 下可能显示“未知发布者”；请核对 SHA-256。
- 跳转任务管理器在管理员权限的任务管理器上仅执行基线（置前 + 复制进程名 + 提示），不请求提权。

## 贡献与安全审计

- 贡献指南见 [CONTRIBUTING.md](CONTRIBUTING.md)（包含必须遵守的隐私不变量：不读取窗口标题/URL/键盘内容/剪贴板/截屏，不新增网络请求，落库字段变更必须同步 README 数据边界）。
- 依赖与许可证见 [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)。
- 审计入口：`src/platform/windows/`（Win32 API 调用集中在 `ffi.rs`、`collector.rs`、`process.rs`、`process_metrics.rs`、`media.rs`、`taskmgr_jump.rs`）；`src/storage/migrations/001_init.sql`（落库字段）。

## 许可证

本项目采用 **MIT OR Apache-2.0** 双许可，使用者可任选其一：

- [LICENSE-MIT](LICENSE-MIT)
- [LICENSE-APACHE](LICENSE-APACHE)

除非你明确另行声明，你向本项目提交的任何贡献（Pull Request / Patch）都将按上述双许可授权。
