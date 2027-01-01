# 贡献指南

感谢你愿意改进 AppTimeTracker！提交 Issue 或 Pull Request 前请先阅读以下约定。

## 开发环境

- Windows 10 / 11 x64
- Rust stable（MSVC 工具链）+ Visual Studio Build Tools + Windows SDK
- 仅在构建安装包时需要 NSIS 3.x（`winget install NSIS.NSIS` 或 `choco install nsis`）

## 本地检查（提交前必须全部通过）

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

`cargo clippy -D warnings` 与 `cargo test` 也在 CI（`.github/workflows/ci.yml`）中强制执行。`src/lib.rs` 顶部显式豁免了 M0–M4 既有风格类 lint，请勿新增其它类别的警告；新代码应保持无警告。

## 隐私不变量（硬性要求）

本项目的信任基础是「只记录进程名 + 时间段，数据只存本机」。任何 PR 都不得违反：

1. **禁止**读取或落盘窗口标题、URL、域名、页面内容、文档名、键盘输入内容、鼠标轨迹、剪贴板、截屏/录屏（`GetWindowTextW` / `WM_GETTEXT` / UIA 读取文本等一律不得进入采集路径）。
2. **禁止**采集 CPU/内存指标到数据库或日志（仅用于实时进程列表展示）。
3. `process.image_path` 默认必须为 `NULL`，仅当用户显式开启 `privacy.store_process_path` 才写入；新增落库字段必须同步更新 `README.md` 的「数据边界」章节并说明用途与保留期。
4. **禁止**引入任何网络请求、遥测、崩溃上报或在线更新下载（`[update].check_on_start` 默认 `false` 且不实现联网检查）；不加载远程字体/图标/脚本。
5. 不得注入其它进程、不装内核驱动、不装系统服务、不请求管理员权限（manifest `asInvoker`）、不引入提权辅助。
6. `privacy.exclude_processes` 中的进程不得出现在进程列表、数据库、实时状态与桌面小组件中，其媒体会话也不得参与空闲豁免。
7. 新增 Win32 API 调用须在 PR 描述中列出用途；采集层（`src/platform/windows/`）与纯逻辑层（`src/domain/`、`src/storage/`）保持分层，逻辑尽量以 `FakeCollector` / 纯函数方式可测试。

## 代码与提交约定

- 语言：界面文案、日志、注释与文档使用中文（与现有代码一致）；代码标识符使用英文。
- 格式：`cargo fmt`；不引入不必要的依赖（新增依赖须为宽松许可证，并同步更新 `THIRD_PARTY_LICENSES.md`）。
- 提交信息：简洁说明「做了什么 / 为什么」，例如 `fix(storage): ...`、`feat(ui): ...`、`docs: ...`。
- PR 请说明：变更目的、验证方式（命令/实测步骤/截图）、是否影响数据边界或存储 schema、是否更新了 README/CHANGELOG。
- 安装包相关改动（`installer/apptime.nsi`、`scripts/build_installer.ps1`）请同时验证：静默安装（`/S`、`/S /AUTOSTART`）、覆盖升级保留数据、交互/静默卸载（保留数据与删除数据两种）。

## 报告问题

- 请注明 Windows 版本、AppTimeTracker 版本（安装包文件名或 `apptime.exe --version`）、复现步骤与预期/实际行为。
- **请勿**在 Issue 中附带 `data.db`、`config.toml`、日志或截图中的个人使用数据；如确需日志，请先脱敏（日志仅含进程名类事件，不含标题/网址）。
- 安全问题请通过仓库的安全公告渠道私下报告，勿直接公开利用细节。

## 许可

提交贡献即表示你同意以 **MIT OR Apache-2.0** 双许可授权你的贡献（inbound = outbound），并确认你拥有相应权利。
