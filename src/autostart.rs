//! 开机自启（对应方案 7.1–7.3 / M4）。
//!
//! - 自启项写入 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`，值名默认 `AppTimeTracker`，
//!   命令为 `"<exe>" --autostart`（自定义数据目录时追加 `--data-dir "<目录>"`）；
//! - 与系统“启动应用”禁用状态双向同步：读取 `Explorer\StartupApproved\Run` 同名二进制值
//!   （首字节 0x02 启用 / 0x03 禁用），避免系统禁用后仍显示已启用；
//! - 关闭/卸载清理：同时删除 Run 值与 StartupApproved 相关值，不留计划任务/服务；
//! - 仅默认数据目录管理系统自启项（避免临时/测试目录污染真实注册表）；
//!   测试可通过环境变量 `APPTIME_AUTOSTART_VALUE` 指定独立值名并在临时目录验证完整注册表链路。

use std::ffi::c_void;
use std::path::Path;
use std::ptr;

use crate::config::default_data_dir;

pub const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const APPROVED_RUN_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
pub const DEFAULT_VALUE_NAME: &str = "AppTimeTracker";
pub const ENV_VALUE_NAME: &str = "APPTIME_AUTOSTART_VALUE";
/// 安装器写入的用户级首选项键：`HKCU\Software\AppTimeTracker`（卸载时删除）。
pub const INSTALL_KEY: &str = r"Software\AppTimeTracker";
/// 安装器写入的“随 Windows 启动”选择（REG_DWORD：1 启用 / 0 不启用）。
pub const INSTALL_START_ON_LOGIN_VALUE: &str = "StartOnLogin";

/// StartupApproved 二进制值（12 字节）：首字节 0x02 表示启用。
pub const APPROVED_ENABLED: [u8; 12] = [0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

type HKEY = *mut c_void;
const HKEY_CURRENT_USER: HKEY = 0x8000_0001u32 as usize as HKEY;
const KEY_QUERY_VALUE: u32 = 0x0001;
const KEY_SET_VALUE: u32 = 0x0002;
const REG_SZ: u32 = 1;
const REG_BINARY: u32 = 3;
const REG_DWORD: u32 = 4;
const ERROR_SUCCESS: i32 = 0;
const ERROR_FILE_NOT_FOUND: i32 = 2;

#[link(name = "advapi32")]
extern "system" {
    fn RegCreateKeyExW(
        hkey: HKEY,
        lpSubKey: *const u16,
        Reserved: u32,
        lpClass: *mut u16,
        dwOptions: u32,
        samDesired: u32,
        lpSecurityAttributes: *mut c_void,
        phkResult: *mut HKEY,
        lpdwDisposition: *mut u32,
    ) -> i32;
    fn RegOpenKeyExW(
        hkey: HKEY,
        lpSubKey: *const u16,
        ulOptions: u32,
        samDesired: u32,
        phkResult: *mut HKEY,
    ) -> i32;
    fn RegCloseKey(hkey: HKEY) -> i32;
    fn RegQueryValueExW(
        hkey: HKEY,
        lpValueName: *const u16,
        lpReserved: *mut u32,
        lpType: *mut u32,
        lpData: *mut u8,
        lpcbData: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        hkey: HKEY,
        lpValueName: *const u16,
        Reserved: u32,
        dwType: u32,
        lpData: *const u8,
        cbData: u32,
    ) -> i32;
    fn RegDeleteKeyValueW(hkey: HKEY, lpSubKey: *const u16, lpValueName: *const u16) -> i32;
    #[allow(dead_code)]
    fn RegDeleteTreeW(hkey: HKEY, lpSubKey: *const u16) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 打开/创建注册表键并执行 `f`，随后关闭句柄。
fn with_key<T>(
    subkey: &str,
    access: u32,
    create: bool,
    f: impl FnOnce(HKEY) -> Result<T, String>,
) -> Result<Option<T>, String> {
    let sub_w = wide(subkey);
    let mut hkey: HKEY = ptr::null_mut();
    let rc = if create {
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                sub_w.as_ptr(),
                0,
                ptr::null_mut(),
                0,
                access,
                ptr::null_mut(),
                &mut hkey,
                ptr::null_mut(),
            )
        }
    } else {
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, sub_w.as_ptr(), 0, access, &mut hkey) }
    };
    if rc == ERROR_FILE_NOT_FOUND && !create {
        return Ok(None);
    }
    if rc != ERROR_SUCCESS {
        return Err(format!("打开注册表项 HKCU\\{subkey} 失败：错误码 {rc}"));
    }
    let out = f(hkey);
    unsafe {
        RegCloseKey(hkey);
    }
    out.map(Some)
}

fn read_string(subkey: &str, value: &str) -> Result<Option<String>, String> {
    let value_w = wide(value);
    with_key(subkey, KEY_QUERY_VALUE, false, |hkey| {
        let mut ty = 0u32;
        let mut size = 0u32;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                value_w.as_ptr(),
                ptr::null_mut(),
                &mut ty,
                ptr::null_mut(),
                &mut size,
            )
        };
        if rc == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if rc != ERROR_SUCCESS {
            return Err(format!("读取注册表值 {value} 失败：错误码 {rc}"));
        }
        if ty != REG_SZ {
            return Err(format!("注册表值 {value} 类型不是 REG_SZ（{ty}）"));
        }
        let mut buf = vec![0u8; size.max(2) as usize];
        let mut size2 = size;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                value_w.as_ptr(),
                ptr::null_mut(),
                &mut ty,
                buf.as_mut_ptr(),
                &mut size2,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(format!("读取注册表值 {value} 失败：错误码 {rc}"));
        }
        let units: Vec<u16> = buf[..(size2 as usize).min(buf.len())]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let text = String::from_utf16_lossy(&units);
        Ok(Some(text.trim_end_matches('\0').to_string()))
    })
    .map(|v| v.flatten())
}

fn read_binary(subkey: &str, value: &str) -> Result<Option<Vec<u8>>, String> {
    let value_w = wide(value);
    with_key(subkey, KEY_QUERY_VALUE, false, |hkey| {
        let mut ty = 0u32;
        let mut size = 0u32;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                value_w.as_ptr(),
                ptr::null_mut(),
                &mut ty,
                ptr::null_mut(),
                &mut size,
            )
        };
        if rc == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if rc != ERROR_SUCCESS {
            return Err(format!("读取注册表值 {value} 失败：错误码 {rc}"));
        }
        if ty != REG_BINARY {
            return Err(format!("注册表值 {value} 类型不是 REG_BINARY（{ty}）"));
        }
        let mut buf = vec![0u8; size as usize];
        let mut size2 = size;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                value_w.as_ptr(),
                ptr::null_mut(),
                &mut ty,
                buf.as_mut_ptr(),
                &mut size2,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(format!("读取注册表值 {value} 失败：错误码 {rc}"));
        }
        buf.truncate(size2 as usize);
        Ok(Some(buf))
    })
    .map(|v| v.flatten())
}

fn write_raw(subkey: &str, value: &str, ty: u32, data: &[u8]) -> Result<(), String> {
    let value_w = wide(value);
    with_key(subkey, KEY_SET_VALUE | KEY_QUERY_VALUE, true, |hkey| {
        let rc = unsafe {
            RegSetValueExW(
                hkey,
                value_w.as_ptr(),
                0,
                ty,
                data.as_ptr(),
                data.len() as u32,
            )
        };
        if rc == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("写入注册表值 {value} 失败：错误码 {rc}"))
        }
    })
    .map(|_| ())
}

fn write_string(subkey: &str, value: &str, text: &str) -> Result<(), String> {
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes: Vec<u8> = units.iter().flat_map(|u| u.to_le_bytes()).collect();
    write_raw(subkey, value, REG_SZ, &bytes)
}

fn write_binary(subkey: &str, value: &str, data: &[u8]) -> Result<(), String> {
    write_raw(subkey, value, REG_BINARY, data)
}

fn delete_value(subkey: &str, value: &str) -> Result<(), String> {
    let sub_w = wide(subkey);
    let val_w = wide(value);
    let rc = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, sub_w.as_ptr(), val_w.as_ptr()) };
    if rc == ERROR_SUCCESS || rc == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(format!("删除注册表值 {subkey}\\{value} 失败：错误码 {rc}"))
    }
}

fn read_dword(subkey: &str, value: &str) -> Result<Option<u32>, String> {
    let value_w = wide(value);
    with_key(subkey, KEY_QUERY_VALUE, false, |hkey| {
        let mut ty = 0u32;
        let mut size = 0u32;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                value_w.as_ptr(),
                ptr::null_mut(),
                &mut ty,
                ptr::null_mut(),
                &mut size,
            )
        };
        if rc == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if rc != ERROR_SUCCESS {
            return Err(format!("读取注册表值 {value} 失败：错误码 {rc}"));
        }
        if ty != REG_DWORD || size < 4 {
            return Ok(None);
        }
        let mut data = [0u8; 4];
        let mut size2 = 4u32;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                value_w.as_ptr(),
                ptr::null_mut(),
                &mut ty,
                data.as_mut_ptr(),
                &mut size2,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(format!("读取注册表值 {value} 失败：错误码 {rc}"));
        }
        Ok(Some(u32::from_le_bytes(data)))
    })
    .map(|v| v.flatten())
}

/// 读取并消费安装器写入的“随 Windows 启动”首选项（M5：安装/升级时写入，启动时生效一次后清除）。
/// 返回 `None` 表示没有待应用的首选项（如直接运行 exe 或已被消费），沿用 config.toml 当前值。
pub fn consume_install_start_on_login_pref() -> Option<bool> {
    consume_install_pref_at(INSTALL_KEY, INSTALL_START_ON_LOGIN_VALUE)
}

fn consume_install_pref_at(subkey: &str, value: &str) -> Option<bool> {
    let pref = read_install_pref_at(subkey, value)?;
    // 消费后清除，避免下次启动覆盖用户在设置页里的手动开关；删除失败不影响本次应用（下次重复应用同值，幂等）
    let _ = delete_value(subkey, value);
    Some(pref)
}

fn read_install_pref_at(subkey: &str, value: &str) -> Option<bool> {
    read_dword(subkey, value).ok().flatten().map(|v| v != 0)
}

/// 未公开测试用：删除整个测试子键树。
#[cfg(test)]
fn delete_tree(subkey: &str) {
    let sub_w = wide(subkey);
    unsafe {
        RegDeleteTreeW(HKEY_CURRENT_USER, sub_w.as_ptr());
    }
}

/// 开机自启使用的注册表位置与值名。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartKeys {
    pub run_subkey: String,
    pub approved_subkey: String,
    pub value_name: String,
}

impl AutostartKeys {
    /// 默认值名 `AppTimeTracker`；测试/隔离场景可用 `APPTIME_AUTOSTART_VALUE` 覆盖。
    pub fn default_keys() -> Self {
        let value_name = std::env::var(ENV_VALUE_NAME)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_VALUE_NAME.to_string());
        Self {
            run_subkey: RUN_SUBKEY.to_string(),
            approved_subkey: APPROVED_RUN_SUBKEY.to_string(),
            value_name,
        }
    }
}

/// 开机自启实际状态（读注册表回显，不只看配置）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AutostartState {
    pub available: bool,
    pub unavailable_reason: Option<String>,
    pub value_name: String,
    pub registered: bool,
    pub command: Option<String>,
    pub command_matches: bool,
    pub approved_raw: Option<Vec<u8>>,
    pub disabled_by_system: bool,
    /// Run 值存在、指向当前程序且未被系统禁用。
    pub effective_enabled: bool,
}

impl AutostartState {
    /// 日志用单行摘要。
    pub fn summary(&self) -> String {
        format!(
            "available={} registered={} matches={} disabled_by_system={} effective={} value={} command={:?}",
            self.available,
            self.registered,
            self.command_matches,
            self.disabled_by_system,
            self.effective_enabled,
            self.value_name,
            self.command
                .as_deref()
                .unwrap_or("")
        )
    }
}

/// StartupApproved 二进制值是否表示“已被系统禁用”：首字节最低位为 1（0x03 等）。
pub fn is_approved_disabled(data: &[u8]) -> bool {
    data.first().map(|b| (b & 1) == 1).unwrap_or(false)
}

/// 路径比较（不区分大小写、忽略末尾分隔符与斜杠方向）。
pub fn same_path_ci(a: &Path, b: &Path) -> bool {
    fn norm(p: &Path) -> String {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    }
    norm(a) == norm(b)
}

/// 是否允许管理本机系统启动项：默认数据目录，或测试显式指定了独立值名。
pub fn availability(data_dir: &Path) -> (bool, Option<String>) {
    let env_override = std::env::var(ENV_VALUE_NAME)
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    if env_override {
        return (true, None);
    }
    if same_path_ci(data_dir, &default_data_dir()) {
        (true, None)
    } else {
        (
            false,
            Some("当前使用自定义数据目录（仅默认数据目录管理开机自启）".to_string()),
        )
    }
}

/// 生成的 Run 命令：`"<exe>" --autostart`；非默认数据目录追加 `--data-dir "<目录>"`。
pub fn expected_command(exe: &Path, data_dir: &Path, default_dir: &Path) -> String {
    let mut cmd = format!("\"{}\" --autostart", exe.display());
    if !same_path_ci(data_dir, default_dir) {
        cmd.push_str(&format!(" --data-dir \"{}\"", data_dir.display()));
    }
    cmd
}

/// 读取当前实际状态（Run 值 + StartupApproved 状态 + 是否指向当前命令）。
pub fn read_state(
    keys: &AutostartKeys,
    expected_command: &str,
    available: bool,
    unavailable_reason: Option<String>,
) -> AutostartState {
    let mut st = AutostartState {
        available,
        unavailable_reason,
        value_name: keys.value_name.clone(),
        ..Default::default()
    };
    if !available {
        return st;
    }
    match read_string(&keys.run_subkey, &keys.value_name) {
        Ok(Some(cmd)) => {
            st.registered = true;
            st.command_matches = cmd.trim() == expected_command.trim();
            st.command = Some(cmd);
        }
        Ok(None) => {}
        Err(e) => {
            st.available = false;
            st.unavailable_reason = Some(e);
            return st;
        }
    }
    match read_binary(&keys.approved_subkey, &keys.value_name) {
        Ok(approved) => {
            st.disabled_by_system = approved
                .as_deref()
                .map(is_approved_disabled)
                .unwrap_or(false);
            st.approved_raw = approved;
        }
        Err(e) => {
            // 读不到禁用状态时按未禁用处理，但保留原因便于排查
            st.unavailable_reason = Some(e);
        }
    }
    st.effective_enabled = st.registered && st.command_matches && !st.disabled_by_system;
    st
}

/// 写入 Run 值并把 StartupApproved 状态置为“启用”（清除系统禁用记录）。
pub fn enable(keys: &AutostartKeys, command: &str) -> Result<(), String> {
    write_string(&keys.run_subkey, &keys.value_name, command)?;
    write_binary(&keys.approved_subkey, &keys.value_name, &APPROVED_ENABLED)?;
    Ok(())
}

/// 删除 Run 值与 StartupApproved 相关值（关闭自启/卸载清理）。
pub fn disable(keys: &AutostartKeys) -> Result<(), String> {
    delete_value(&keys.run_subkey, &keys.value_name)?;
    delete_value(&keys.approved_subkey, &keys.value_name)?;
    Ok(())
}

/// 启动时对齐配置与系统项：
/// - 配置开：Run 缺失则写入（清理残留禁用标记）；路径不一致则修复；已一致则不动（保留系统禁用状态，由 UI 提示重新启用）；
/// - 配置关：清理残留的 Run/StartupApproved 值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupAction {
    Registered,
    Repaired,
    RemovedStale,
    Unchanged,
    Unavailable,
}

impl StartupAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Registered => "registered",
            Self::Repaired => "repaired",
            Self::RemovedStale => "removed_stale",
            Self::Unchanged => "unchanged",
            Self::Unavailable => "unavailable",
        }
    }
}

pub fn reconcile_on_start(
    keys: &AutostartKeys,
    start_on_login: bool,
    expected_command: &str,
    available: bool,
) -> Result<StartupAction, String> {
    if !available {
        return Ok(StartupAction::Unavailable);
    }
    let run = read_string(&keys.run_subkey, &keys.value_name)?;
    let approved = read_binary(&keys.approved_subkey, &keys.value_name)?;
    if start_on_login {
        match run {
            Some(cmd) if cmd.trim() == expected_command.trim() => Ok(StartupAction::Unchanged),
            Some(_) => {
                write_string(&keys.run_subkey, &keys.value_name, expected_command)?;
                Ok(StartupAction::Repaired)
            }
            None => {
                if approved.is_some() {
                    delete_value(&keys.approved_subkey, &keys.value_name)?;
                }
                write_string(&keys.run_subkey, &keys.value_name, expected_command)?;
                Ok(StartupAction::Registered)
            }
        }
    } else if run.is_some() || approved.is_some() {
        disable(keys)?;
        Ok(StartupAction::RemovedStale)
    } else {
        Ok(StartupAction::Unchanged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestKey {
        keys: AutostartKeys,
        parent: String,
    }

    impl TestKey {
        fn new(tag: &str) -> Self {
            let parent = format!(
                r"Software\AppTimeTrackerUnitTest_{}_{}",
                std::process::id(),
                tag
            );
            let keys = AutostartKeys {
                run_subkey: format!(r"{parent}\Run"),
                approved_subkey: format!(r"{parent}\StartupApproved\Run"),
                value_name: "AppTimeTrackerTest".to_string(),
            };
            delete_tree(&parent);
            Self { keys, parent }
        }
    }

    impl Drop for TestKey {
        fn drop(&mut self) {
            delete_tree(&self.parent);
        }
    }

    #[test]
    fn approved_disabled_parsing() {
        assert!(!is_approved_disabled(&[]));
        assert!(!is_approved_disabled(&[
            0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
        assert!(is_approved_disabled(&[
            0x03, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8
        ]));
        assert!(is_approved_disabled(&[0x01]));
        assert!(!is_approved_disabled(&[0x06]));
    }

    #[test]
    fn expected_command_formats_and_quotes() {
        let exe = Path::new(r"C:\Tools\App Time\apptime.exe");
        let def = Path::new(r"C:\Users\HHR\AppData\Local\AppTimeTracker");
        let custom = Path::new(r"D:\data\apptime");

        let c1 = expected_command(exe, def, def);
        assert_eq!(c1, "\"C:\\Tools\\App Time\\apptime.exe\" --autostart");

        let c2 = expected_command(exe, custom, def);
        assert_eq!(
            c2,
            "\"C:\\Tools\\App Time\\apptime.exe\" --autostart --data-dir \"D:\\data\\apptime\""
        );

        // 大小写/末尾反斜杠差异视为同一默认目录
        let def_variant = Path::new(r"c:\users\hhr\appdata\local\apptimetracker\");
        assert_eq!(expected_command(exe, def_variant, def), c1);
    }

    #[test]
    fn enable_disable_and_state_roundtrip() {
        let tk = TestKey::new("roundtrip");
        let expected = r#""C:\x\apptime.exe" --autostart"#;

        let st = read_state(&tk.keys, expected, true, None);
        assert!(!st.registered);
        assert!(!st.effective_enabled);
        assert!(!st.disabled_by_system);

        enable(&tk.keys, expected).unwrap();
        let st = read_state(&tk.keys, expected, true, None);
        assert!(st.registered);
        assert!(st.command_matches);
        assert!(st.effective_enabled);
        assert!(!st.disabled_by_system);
        assert_eq!(
            st.command.as_deref(),
            Some(r#""C:\x\apptime.exe" --autostart"#)
        );
        // enable 同时写入显式“启用”标记
        assert_eq!(st.approved_raw.as_deref(), Some(&APPROVED_ENABLED[..]));

        // 模拟任务管理器“启动应用”禁用：首字节 0x03 + FILETIME
        write_binary(
            &tk.keys.approved_subkey,
            &tk.keys.value_name,
            &[
                0x03, 0, 0, 0, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88,
            ],
        )
        .unwrap();
        let st = read_state(&tk.keys, expected, true, None);
        assert!(st.registered);
        assert!(st.disabled_by_system);
        assert!(!st.effective_enabled);

        // 重新启用 → 清除禁用标记
        enable(&tk.keys, expected).unwrap();
        let st = read_state(&tk.keys, expected, true, None);
        assert!(st.effective_enabled);
        assert!(!st.disabled_by_system);

        // 路径不一致回显
        let other = r#""C:\old\apptime.exe" --autostart"#;
        let st = read_state(&tk.keys, other, true, None);
        assert!(st.registered);
        assert!(!st.command_matches);
        assert!(!st.effective_enabled);

        disable(&tk.keys).unwrap();
        let st = read_state(&tk.keys, expected, true, None);
        assert!(!st.registered);
        assert!(st.command.is_none());
        assert!(!st.disabled_by_system);
        assert!(!st.effective_enabled);
        // 重复删除幂等
        disable(&tk.keys).unwrap();
    }

    #[test]
    fn reconcile_on_start_actions() {
        let tk = TestKey::new("reconcile");
        let expected = r#""C:\x\apptime.exe" --autostart"#;

        assert_eq!(
            reconcile_on_start(&tk.keys, false, expected, false).unwrap(),
            StartupAction::Unavailable
        );
        assert!(!read_state(&tk.keys, expected, true, None).registered);

        // 配置关且无残留：不动
        assert_eq!(
            reconcile_on_start(&tk.keys, false, expected, true).unwrap(),
            StartupAction::Unchanged
        );
        // 配置开且缺失：注册
        assert_eq!(
            reconcile_on_start(&tk.keys, true, expected, true).unwrap(),
            StartupAction::Registered
        );
        let st = read_state(&tk.keys, expected, true, None);
        assert!(st.effective_enabled);
        // 已一致：不动
        assert_eq!(
            reconcile_on_start(&tk.keys, true, expected, true).unwrap(),
            StartupAction::Unchanged
        );
        // 路径变化：修复
        let moved = r#""C:\new\apptime.exe" --autostart"#;
        assert_eq!(
            reconcile_on_start(&tk.keys, true, moved, true).unwrap(),
            StartupAction::Repaired
        );
        let st = read_state(&tk.keys, moved, true, None);
        assert!(st.command_matches);
        assert!(st.effective_enabled);

        // 系统禁用后启动：不覆盖系统禁用状态
        write_binary(
            &tk.keys.approved_subkey,
            &tk.keys.value_name,
            &[0x03, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8],
        )
        .unwrap();
        assert_eq!(
            reconcile_on_start(&tk.keys, true, moved, true).unwrap(),
            StartupAction::Unchanged
        );
        let st = read_state(&tk.keys, moved, true, None);
        assert!(st.disabled_by_system);
        assert!(!st.effective_enabled);

        // 配置关：清理 Run 与 StartupApproved
        assert_eq!(
            reconcile_on_start(&tk.keys, false, moved, true).unwrap(),
            StartupAction::RemovedStale
        );
        let st = read_state(&tk.keys, moved, true, None);
        assert!(!st.registered);
        assert!(!st.disabled_by_system);
        assert!(st.approved_raw.is_none());
    }

    #[test]
    fn reconcile_registers_clearing_stale_disabled_marker() {
        let tk = TestKey::new("stale");
        let expected = r#""C:\x\apptime.exe" --autostart"#;
        // 只有残留的禁用标记、没有 Run 值
        write_binary(
            &tk.keys.approved_subkey,
            &tk.keys.value_name,
            &[0x03, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8],
        )
        .unwrap();
        assert_eq!(
            reconcile_on_start(&tk.keys, true, expected, true).unwrap(),
            StartupAction::Registered
        );
        let st = read_state(&tk.keys, expected, true, None);
        assert!(st.registered);
        assert!(!st.disabled_by_system);
        assert!(st.effective_enabled);
    }

    #[test]
    fn installer_start_on_login_preference_is_consumed_once() {
        let tk = TestKey::new("installpref");
        let sub = format!(r"{}\InstallPref", tk.parent);
        let val = "StartOnLogin";
        // 未写入 → None（沿用 config.toml 当前值）
        assert_eq!(consume_install_pref_at(&sub, val), None);
        // 安装器取消勾选 → Some(false)，且值被消费清除
        write_raw(&sub, val, REG_DWORD, &0u32.to_le_bytes()).unwrap();
        assert_eq!(consume_install_pref_at(&sub, val), Some(false));
        assert_eq!(read_install_pref_at(&sub, val), None);
        assert_eq!(consume_install_pref_at(&sub, val), None);
        // 安装器/升级勾选 → Some(true)，同样只生效一次
        write_raw(&sub, val, REG_DWORD, &1u32.to_le_bytes()).unwrap();
        assert_eq!(consume_install_pref_at(&sub, val), Some(true));
        assert_eq!(read_install_pref_at(&sub, val), None);
        // 类型不符（字符串）→ 视为未写入
        write_string(&sub, val, "1").unwrap();
        assert_eq!(consume_install_pref_at(&sub, val), None);
    }
}
