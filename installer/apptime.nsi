; AppTimeTracker NSIS 按用户安装包脚本（方案 7.4 / 11 章 M5）
;
; 特性：
;   - 按用户安装（RequestExecutionLevel user）：默认装到 %LOCALAPPDATA%\Programs\AppTimeTracker，不写 Program Files / HKLM，不弹 UAC；
;   - 向导“选择安装位置”页：默认使用 $LOCALAPPDATA\Programs\AppTimeTracker，可直接输入或浏览自定义目录（支持中文与空格）；
;           离开页面前校验：规范化（去引号/首尾空白/尾随反斜杠）、必须为本机绝对路径、拒绝磁盘根与系统目录（Windows / Program Files /
;           Common Files）、探测目录可写（不存在时创建并用临时文件试写后删除）；失败弹提示并留在目录页；
;   - 静默安装：/S [ /AUTOSTART | /NOAUTOSTART ] [ /DESKTOPSHORTCUT ] [ /RUN ] [ /D=<安装目录> ]；/D= 复用同一目录校验，失败静默退出（退出码 2）；
;   - 写入 HKCU 卸载项（控制面板/设置 → 应用）、开始菜单文件夹（主程序快捷方式 + 卸载快捷方式）、可选桌面快捷方式；全部指向实际安装目录；
;   - 自启：交互安装默认勾选“随 Windows 启动”（写 HKCU Run + 清 StartupApproved 陈旧禁用标记 + 记录安装器偏好）；
;           静默安装默认不启用自启，可用 /AUTOSTART 覆盖；/NOAUTOSTART 强制关闭；
;   - 升级：覆盖安装保留 %LOCALAPPDATA%\AppTimeTracker 与上次安装目录（InstallDirRegKey）；若旧进程在运行，交互模式提示后自动正常退出旧进程，静默模式自动关闭；
;   - 卸载：停止进程、删 Run/StartupApproved 项、安装器偏好键、快捷方式、卸载项与程序目录；随后询问是否删除用户数据
;           （静默卸载默认保留数据，/DELETEUSERDATA 删除；/KEEPDATA 显式保留）。
;
; 编译：推荐 `scripts\build_installer.ps1`（自动读取 Cargo.toml 版本并计算 SHA-256）。
; 手动：makensis /DVERSION=1.1.0 /DNUMVERSION=1.1.0.0 /DROOT=<仓库绝对路径> /DOUTFILE=<输出 exe> installer\apptime.nsi

Unicode true
ManifestDPIAware true
ManifestSupportedOS Win10

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "Sections.nsh"

!ifndef VERSION
  !define VERSION "1.2.1"
!endif
!ifndef NUMVERSION
  !define NUMVERSION "1.2.1.0"
!endif
!ifndef ROOT
  !define ROOT ".."
!endif
!ifndef OUTFILE
  !define OUTFILE "${ROOT}\dist\AppTimeTracker-Setup-${VERSION}.exe"
!endif

!define APP_NAME "AppTimeTracker"
!define APP_PUBLISHER "AppTimeTracker contributors"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\AppTimeTracker"
!define RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"
!define APPROVED_KEY "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"
!define RUN_VALUE "AppTimeTracker"
!define PREF_KEY "Software\AppTimeTracker"
!define DATA_DIR "$LOCALAPPDATA\AppTimeTracker"

Name "${APP_NAME} ${VERSION}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\AppTimeTracker"
InstallDirRegKey HKCU "${UNINST_KEY}" "InstallLocation"
RequestExecutionLevel user
BrandingText "${APP_NAME} ${VERSION}"
ShowInstDetails show
ShowUninstDetails show
Icon "${ROOT}\assets\apptime.ico"
UninstallIcon "${ROOT}\assets\apptime.ico"

; 安装包自身版本信息（资源管理器 → 属性 → 详细信息）
VIProductVersion "${NUMVERSION}"
VIAddVersionKey /LANG=2052 "ProductName" "${APP_NAME}"
VIAddVersionKey /LANG=2052 "FileDescription" "${APP_NAME} 安装程序（按用户安装，无需管理员权限）"
VIAddVersionKey /LANG=2052 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=2052 "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=2052 "CompanyName" "${APP_PUBLISHER}"
VIAddVersionKey /LANG=2052 "LegalCopyright" "Copyright (c) 2026 AppTimeTracker contributors. Licensed under MIT OR Apache-2.0."

; ---------------- Modern UI 2 ----------------
!define MUI_ICON "${ROOT}\assets\apptime.ico"
!define MUI_UNICON "${ROOT}\assets\apptime.ico"
!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TITLE "安装 ${APP_NAME} ${VERSION}"
!define MUI_WELCOMEPAGE_TEXT "将把 ${APP_NAME} 安装到当前用户目录（默认 $LOCALAPPDATA\Programs\AppTimeTracker），不需要管理员权限，也不会写入 Program Files 或 HKLM。$\r$\n$\r$\n安装内容：$\r$\n  · 主程序 apptime.exe（托盘 + 主面板 + 桌面小组件）$\r$\n  · 命令行工具 apptime-cli.exe（数据校验 / 导出）$\r$\n  · 开始菜单快捷方式与卸载入口$\r$\n$\r$\n使用记录、配置与日志单独保存在 $LOCALAPPDATA\AppTimeTracker，升级时保留，卸载时可选择保留或删除。"

!define MUI_DIRECTORYPAGE_TEXT_TOP "将把 ${APP_NAME} ${VERSION} 安装到下面的目录。默认是当前用户目录（$LOCALAPPDATA\Programs\AppTimeTracker），不需要管理员权限；也可以点击“浏览(B)...”或直接输入其它当前用户可写的目录（支持中文与空格）。$\r$\n$\r$\n安装前会检查该目录是否可写；若不可写（例如系统目录或只读位置），会留在此页并提示重新选择。"
!define MUI_DIRECTORYPAGE_TEXT_DESTINATION "安装目录（需当前用户可写）"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_COMPONENTS
; 目录页：关闭 NSIS 输入过程中的自动校验/禁用按钮，改为点击“安装/下一步”时由自定义离开函数校验
; （DirVerify leave + MUI_PAGE_CUSTOMFUNCTION_LEAVE），失败时弹详细提示并留在本页
!define MUI_DIRECTORYPAGE_VERIFYONLEAVE
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE "ValidateDirPageLeave"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES

!define MUI_FINISHPAGE_RUN "$INSTDIR\apptime.exe"
!define MUI_FINISHPAGE_RUN_TEXT "立即运行 ${APP_NAME}"
!define MUI_FINISHPAGE_TEXT "${APP_NAME} ${VERSION} 已安装完成。首次运行会显示隐私说明页。$\r$\n$\r$\n卸载入口：Windows“设置 → 应用 → 已安装的应用”，或开始菜单 → ${APP_NAME} → 卸载。卸载时会询问是否同时删除用户数据。"
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

; ---------------- 关闭正在运行的旧实例 ----------------
Function EnsureAppClosed
  nsExec::ExecToStack 'tasklist /FI "IMAGENAME eq apptime.exe" /NH /FO CSV'
  Pop $0
  Pop $1
  StrCpy $2 $1 13
  StrCmp $2 '"apptime.exe"' 0 eac_done

  ${IfNot} ${Silent}
    MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION "检测到 AppTimeTracker 正在运行。$\r$\n$\r$\n安装程序将先正常关闭正在运行的实例（会自动保存当前数据），然后继续安装。$\r$\n$\r$\n点击“确定”继续；点击“取消”退出安装。" IDOK +2
    Abort "安装已取消：请先退出 AppTimeTracker 后再重试。"
  ${EndIf}

  ; 先请求正常退出：taskkill 不带 /F 向顶层窗口发送 WM_CLOSE，本程序清理并 flush 数据后退出
  nsExec::ExecToStack 'taskkill /IM apptime.exe'
  Pop $0
  Pop $1
  StrCpy $R8 0
  eac_wait:
    Sleep 400
    nsExec::ExecToStack 'tasklist /FI "IMAGENAME eq apptime.exe" /NH /FO CSV'
    Pop $0
    Pop $1
    StrCpy $2 $1 13
    StrCmp $2 '"apptime.exe"' 0 eac_done
    IntOp $R8 $R8 + 1
    IntCmp $R8 20 eac_forcekill eac_wait eac_wait
  eac_forcekill:
    ; 正常退出超时（例如旧版本无响应）→ 强制结束；数据层有异常退出恢复兜底（最多丢 1 个 flush 周期）
    nsExec::ExecToStack 'taskkill /F /IM apptime.exe'
    Pop $0
    Pop $1
    Sleep 600
  eac_done:
FunctionEnd

; ---------------- 安装目录规范化与安装前校验 ----------------
; 判断 $R0 是否等于 $R1 或位于 $R1 之下（不区分大小写）；结果写入 $R2（1=是，0=否）
Function IsSameOrUnder
  StrLen $R3 $R1
  StrCpy $R4 $R0 $R3
  StrCmp $R4 $R1 0 isu_no
  StrLen $R5 $R0
  StrCmp $R5 $R3 isu_yes
  StrCpy $R4 $R0 1 $R3
  StrCmp $R4 "\" isu_yes
  Goto isu_no
isu_yes:
  StrCpy $R2 1
  Return
isu_no:
  StrCpy $R2 0
FunctionEnd

; 规范化 $INSTDIR → $R0：去首尾空白、成对/单侧引号、尾随反斜杠（保留 X:\ 根形式）
Function NormalizeInstallDir
  StrCpy $R0 $INSTDIR
  nid_lead:
    StrCpy $R1 $R0 1
    StrCmp $R1 " " 0 nid_lead_done
    StrCpy $R0 $R0 "" 1
    Goto nid_lead
  nid_lead_done:
  StrCpy $R1 $R0 1
  StrCmp $R1 '"' 0 nid_trail
    StrCpy $R0 $R0 "" 1
  nid_trail:
    StrLen $R2 $R0
    StrCmp $R2 0 nid_done
    IntOp $R3 $R2 - 1
    StrCpy $R1 $R0 1 $R3
    StrCmp $R1 " " 0 nid_chk_quote
    StrCpy $R0 $R0 $R3
    Goto nid_trail
  nid_chk_quote:
    StrCmp $R1 '"' 0 nid_chk_bs
    StrCpy $R0 $R0 $R3
    Goto nid_trail
  nid_chk_bs:
    StrCmp $R1 "\" 0 nid_done
    StrCmp $R2 3 0 nid_cut_bs
    Goto nid_done
  nid_cut_bs:
    StrCpy $R0 $R0 $R3
    Goto nid_trail
  nid_done:
FunctionEnd

; 校验并规范化 $INSTDIR；失败时 $R6 = 错误提示（非空），成功时 $R6 = "" 且 $INSTDIR 已规范化
Function ValidateInstallDir
  StrCpy $R6 ""
  Call NormalizeInstallDir
  StrLen $R7 $R0
  StrCmp $R7 0 vid_empty
  ; 必须为本机绝对路径 X:\...；仅盘符（C: 或 C:\）按磁盘根目录拒绝
  StrCpy $R1 $R0 1 1
  StrCmp $R1 ":" 0 vid_not_abs
  StrCmp $R7 2 vid_root
  StrCpy $R2 $R0 1 2
  StrCmp $R2 "\" 0 vid_not_abs
  StrCmp $R7 3 vid_root
  ; 拒绝系统 / 受限目录（保证按用户安装，任何权限下都不写入系统位置）
  StrCpy $R1 "$WINDIR"
  Call IsSameOrUnder
  StrCmp $R2 1 vid_system
  StrCpy $R1 "$PROGRAMFILES"
  Call IsSameOrUnder
  StrCmp $R2 1 vid_system
  StrCpy $R1 "$PROGRAMFILES32"
  Call IsSameOrUnder
  StrCmp $R2 1 vid_system
  StrCpy $R1 "$PROGRAMFILES64"
  Call IsSameOrUnder
  StrCmp $R2 1 vid_system
  StrCpy $R1 "$COMMONFILES"
  Call IsSameOrUnder
  StrCmp $R2 1 vid_system
  StrCpy $R1 "$COMMONFILES32"
  Call IsSameOrUnder
  StrCmp $R2 1 vid_system
  StrCpy $R1 "$COMMONFILES64"
  Call IsSameOrUnder
  StrCmp $R2 1 vid_system
  ; 目标已存在且是文件（不是目录）→ 拒绝
  IfFileExists "$R0" vid_exists
  Goto vid_create
  vid_exists:
    IfFileExists "$R0\*.*" vid_probe
    StrCpy $R6 "目标路径已存在同名文件，无法作为安装目录：$\r$\n$R0$\r$\n$\r$\n请选择其它目录。"
    Return
  vid_create:
    CreateDirectory "$R0"
  vid_probe:
    ClearErrors
    FileOpen $R3 "$R0\.apptime_write_probe.tmp" w
    IfErrors vid_not_writable
    FileWrite $R3 "ok"
    FileClose $R3
    Delete "$R0\.apptime_write_probe.tmp"
    StrCpy $INSTDIR $R0
    Return
  vid_empty:
    StrCpy $R6 "请输入安装目录。"
    Return
  vid_not_abs:
    StrCpy $R6 "安装目录必须是本机绝对路径（例如：$LOCALAPPDATA\Programs\AppTimeTracker）。$\r$\n$\r$\n请重新输入或点击“浏览(B)...”选择文件夹。"
    Return
  vid_root:
    StrCpy $R6 "不能直接安装到磁盘根目录（如 C:\）。$\r$\n$\r$\n请在磁盘下选择一个子目录，例如：$LOCALAPPDATA\Programs\AppTimeTracker。"
    Return
  vid_system:
    StrCpy $R6 "为保证按用户安装且无需管理员权限，请不要安装到 Windows、Program Files 或 Common Files 等系统目录。$\r$\n$\r$\n请选择当前用户可写的目录（默认：$LOCALAPPDATA\Programs\AppTimeTracker）。"
    Return
  vid_not_writable:
    StrCpy $R6 "无法写入所选安装目录：$\r$\n$R0$\r$\n$\r$\n请选择当前用户有写入权限的目录（默认：$LOCALAPPDATA\Programs\AppTimeTracker）。"
    Return
FunctionEnd

; “选择安装位置”页离开时校验；失败提示并留在本页
Function ValidateDirPageLeave
  Call ValidateInstallDir
  StrCmp $R6 "" vdl_ok
  MessageBox MB_OK|MB_ICONEXCLAMATION "$R6"
  Abort
vdl_ok:
FunctionEnd

!macro AddInstalledFileSize FILE
  ${If} ${FileExists} "${FILE}"
    FileOpen $2 "${FILE}" r
    FileSeek $2 0 END $3
    FileClose $2
    IntOp $0 $0 + $3
  ${EndIf}
!macroend

Function ComputeInstalledSize
  StrCpy $0 0
  !insertmacro AddInstalledFileSize "$INSTDIR\apptime.exe"
  !insertmacro AddInstalledFileSize "$INSTDIR\apptime-cli.exe"
  !insertmacro AddInstalledFileSize "$INSTDIR\LICENSE-MIT"
  !insertmacro AddInstalledFileSize "$INSTDIR\LICENSE-APACHE"
  !insertmacro AddInstalledFileSize "$INSTDIR\README.md"
  !insertmacro AddInstalledFileSize "$INSTDIR\THIRD_PARTY_LICENSES.md"
  !insertmacro AddInstalledFileSize "$INSTDIR\uninstall.exe"
  IntOp $0 $0 / 1024
FunctionEnd

; ---------------- 安装段 ----------------
Section "AppTimeTracker 主程序（必需）" SEC_MAIN
  SectionIn RO
  SetShellVarContext current

  ; 若旧实例（或用户手动启动的实例）正在运行，先提示并自动退出后再替换文件
  Call EnsureAppClosed

  SetOutPath "$INSTDIR"
  File "${ROOT}\target\release\apptime.exe"
  File "${ROOT}\target\release\apptime-cli.exe"
  File "${ROOT}\LICENSE-MIT"
  File "${ROOT}\LICENSE-APACHE"
  File "${ROOT}\README.md"
  File "${ROOT}\THIRD_PARTY_LICENSES.md"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  ; 开始菜单：主程序快捷方式 + 卸载快捷方式（当前用户）
  CreateDirectory "$SMPROGRAMS\AppTimeTracker"
  CreateShortCut "$SMPROGRAMS\AppTimeTracker\AppTimeTracker.lnk" "$INSTDIR\apptime.exe" "" "$INSTDIR\apptime.exe" 0 SW_SHOWNORMAL "" "应用使用时间统计（按进程口径）"
  CreateShortCut "$SMPROGRAMS\AppTimeTracker\卸载 AppTimeTracker.lnk" "$INSTDIR\uninstall.exe" "" "$INSTDIR\uninstall.exe" 0

  ; 控制面板 / 设置 → 应用 卸载项（HKCU，无需管理员）
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "${APP_PUBLISHER}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\apptime.exe,0"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegStr HKCU "${UNINST_KEY}" "Comments" "Windows 按进程口径的应用使用时间统计工具（本地数据、默认不联网）"
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
  Call ComputeInstalledSize
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" $0
SectionEnd

Section "随 Windows 启动（推荐）" SEC_AUTOSTART
  ; 安装器偏好（程序首次运行且无 config.toml 时读取）与 HKCU Run 自启项
  WriteRegDWORD HKCU "${PREF_KEY}" "StartOnLogin" 1
  WriteRegStr HKCU "${RUN_KEY}" "${RUN_VALUE}" '"$INSTDIR\apptime.exe" --autostart'
  ; 清除任务管理器/启动应用可能遗留的“已禁用”记录，保证安装后立即生效
  DeleteRegValue HKCU "${APPROVED_KEY}" "${RUN_VALUE}"
SectionEnd

; 隐藏段：未勾选自启时写入偏好 0 并清理 Run/StartupApproved（升级时取消勾选也生效）
Section "-AutostartOff"
  SectionGetFlags ${SEC_AUTOSTART} $0
  IntOp $0 $0 & ${SF_SELECTED}
  ${If} $0 == 0
    WriteRegDWORD HKCU "${PREF_KEY}" "StartOnLogin" 0
    DeleteRegValue HKCU "${RUN_KEY}" "${RUN_VALUE}"
    DeleteRegValue HKCU "${APPROVED_KEY}" "${RUN_VALUE}"
  ${EndIf}
SectionEnd

Section /o "创建桌面快捷方式" SEC_DESKTOP
  SetShellVarContext current
  CreateShortCut "$DESKTOP\AppTimeTracker.lnk" "$INSTDIR\apptime.exe" "" "$INSTDIR\apptime.exe" 0 SW_SHOWNORMAL "" "应用使用时间统计（按进程口径）"
SectionEnd

; 隐藏段：静默安装 /RUN 时启动程序（交互安装由完成页“立即运行”复选框负责）
Section "-PostInstall"
  ${If} ${Silent}
    ${GetParameters} $R0
    ClearErrors
    ${GetOptions} $R0 "/RUN" $R1
    ${IfNot} ${Errors}
      Exec '"$INSTDIR\apptime.exe"'
    ${EndIf}
  ${EndIf}
SectionEnd

; ---------------- 卸载 ----------------
Function un.EnsureAppClosed
  nsExec::ExecToStack 'tasklist /FI "IMAGENAME eq apptime.exe" /NH /FO CSV'
  Pop $0
  Pop $1
  StrCpy $2 $1 13
  StrCmp $2 '"apptime.exe"' 0 un_eac_done

  IfSilent un_eac_close
  MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION "检测到 AppTimeTracker 正在运行。$\r$\n$\r$\n卸载程序将先正常关闭正在运行的实例（会自动保存当前数据），然后继续卸载。$\r$\n$\r$\n点击“确定”继续；点击“取消”退出卸载。" IDOK un_eac_close
  Abort "卸载已取消：请先退出 AppTimeTracker 后再重试。"

  un_eac_close:
  nsExec::ExecToStack 'taskkill /IM apptime.exe'
  Pop $0
  Pop $1
  StrCpy $R8 0
  un_eac_wait:
    Sleep 400
    nsExec::ExecToStack 'tasklist /FI "IMAGENAME eq apptime.exe" /NH /FO CSV'
    Pop $0
    Pop $1
    StrCpy $2 $1 13
    StrCmp $2 '"apptime.exe"' 0 un_eac_done
    IntOp $R8 $R8 + 1
    IntCmp $R8 20 un_eac_forcekill un_eac_wait un_eac_wait
  un_eac_forcekill:
    nsExec::ExecToStack 'taskkill /F /IM apptime.exe'
    Pop $0
    Pop $1
    Sleep 600
  un_eac_done:
FunctionEnd

Section "Uninstall"
  SetShellVarContext current
  Call un.EnsureAppClosed

  ; 1) 自启项（HKCU Run + StartupApproved）与安装器偏好键
  DeleteRegValue HKCU "${RUN_KEY}" "${RUN_VALUE}"
  DeleteRegValue HKCU "${APPROVED_KEY}" "${RUN_VALUE}"
  DeleteRegKey HKCU "${PREF_KEY}"

  ; 2) 开始菜单与桌面快捷方式
  Delete "$SMPROGRAMS\AppTimeTracker\AppTimeTracker.lnk"
  Delete "$SMPROGRAMS\AppTimeTracker\卸载 AppTimeTracker.lnk"
  RMDir "$SMPROGRAMS\AppTimeTracker"
  Delete "$DESKTOP\AppTimeTracker.lnk"

  ; 3) 控制面板 / 设置 卸载项
  DeleteRegKey HKCU "${UNINST_KEY}"

  ; 4) 程序文件与安装目录（只删已知文件；RMDir 仅在目录为空时移除，避免误删自定义目录中的其它文件）
  Delete "$INSTDIR\apptime.exe"
  Delete "$INSTDIR\apptime-cli.exe"
  Delete "$INSTDIR\LICENSE-MIT"
  Delete "$INSTDIR\LICENSE-APACHE"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\THIRD_PARTY_LICENSES.md"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  ; 5) 用户数据：交互卸载必须询问；静默卸载默认保留，/DELETEUSERDATA 删除
  IfSilent un_data_silent

  MessageBox MB_YESNO|MB_ICONQUESTION "是否同时删除用户数据？$\r$\n$\r$\n位置：${DATA_DIR}$\r$\n内容：使用记录数据库（data.db）、配置（config.toml）、日志（logs）与导出文件。$\r$\n$\r$\n选择“是”：永久删除上述用户数据。$\r$\n选择“否”：保留用户数据，以后重新安装可继续使用历史记录。" IDYES un_data_delete IDNO un_data_keep

  un_data_silent:
    ${un.GetParameters} $R0
    ClearErrors
    ${un.GetOptions} $R0 "/DELETEUSERDATA" $R1
    IfErrors un_data_done
  un_data_delete:
    RMDir /r "${DATA_DIR}"
    Goto un_data_done
  un_data_keep:
  un_data_done:
SectionEnd

; ---------------- 组件页说明 ----------------
!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_MAIN} "主程序、命令行工具、许可证与卸载程序（必需）。安装到当前用户目录，无需管理员权限。"
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_AUTOSTART} "写入当前用户注册表 Run 键（HKCU），登录后静默启动并开始统计。可随时在程序“设置”中关闭。静默安装（/S）默认不启用，可用 /AUTOSTART 覆盖。"
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_DESKTOP} "在当前用户桌面创建 AppTimeTracker 快捷方式。"
!insertmacro MUI_FUNCTION_DESCRIPTION_END

; ---------------- 安装器初始化：静默参数（置于段定义之后，以便引用段索引） ----------------
Function .onInit
  ; 防御：InstallDirRegKey 读到的上次安装目录若已不可用（如历史失败/系统目录/只读位置），
  ; 回退到默认用户目录 $LOCALAPPDATA\Programs\AppTimeTracker；/D= 显式指定时不走此分支。
  ReadRegStr $R1 HKCU "${UNINST_KEY}" "InstallLocation"
  StrCmp $R1 "" init_dir_reg_done
  StrCmp $INSTDIR $R1 0 init_dir_reg_done
  Call ValidateInstallDir
  StrCmp $R6 "" init_dir_reg_done
    StrCpy $INSTDIR "$LOCALAPPDATA\Programs\AppTimeTracker"
  init_dir_reg_done:

  ; 静默安装：在安装前校验并规范化安装目录（/D= 已由 NSIS 应用到 $INSTDIR）；失败静默退出（退出码 2）
  ${If} ${Silent}
    Call ValidateInstallDir
    StrCmp $R6 "" init_dir_ok
    SetErrorLevel 2
    Quit
  init_dir_ok:
  ${EndIf}

  ; 注意：上面的目录校验会占用 $R0..$R7，因此命令行参数必须在目录校验之后再读取
  ${GetParameters} $R0

  ; 自启选项：交互安装默认勾选；静默安装默认不勾选（/AUTOSTART 覆盖）；/NOAUTOSTART 强制关闭
  ClearErrors
  ${GetOptions} $R0 "/NOAUTOSTART" $R1
  ${IfNot} ${Errors}
    SectionSetFlags ${SEC_AUTOSTART} 0
  ${Else}
    ${If} ${Silent}
      ClearErrors
      ${GetOptions} $R0 "/AUTOSTART" $R1
      ${If} ${Errors}
        SectionSetFlags ${SEC_AUTOSTART} 0
      ${EndIf}
    ${EndIf}
  ${EndIf}

  ; 桌面快捷方式：默认不勾选；/DESKTOPSHORTCUT 选中
  ClearErrors
  ${GetOptions} $R0 "/DESKTOPSHORTCUT" $R1
  ${IfNot} ${Errors}
    SectionSetFlags ${SEC_DESKTOP} ${SF_SELECTED}
  ${EndIf}
FunctionEnd
