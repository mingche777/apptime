//! M3 任务管理器跳转探针：启动 notepad 作为目标，调用跳转基线并输出结果（含剪贴板回读与 UIA 结果）。
//! 运行：cargo run --release --example m3_jump_probe

use std::time::Duration;

use apptime::platform::windows::taskmgr_jump::{
    find_taskmgr_window, jump_to_taskmgr, read_clipboard_text, spawn_uia_select, JumpRequest,
};

fn main() {
    let mut notepad = std::process::Command::new("notepad.exe")
        .spawn()
        .expect("spawn notepad");
    let pid = notepad.id();
    std::thread::sleep(Duration::from_millis(800));
    println!("notepad pid={pid}");

    let was_running = find_taskmgr_window().is_some();
    println!("taskmgr_was_running={was_running}");

    let outcome = jump_to_taskmgr(&JumpRequest {
        process_name: "notepad.exe".to_string(),
        pid: Some(pid),
        display_name: Some("Notepad".to_string()),
        owner_hwnd: 0,
    });
    println!(
        "baseline: taskmgr_was_running={} launched={} hwnd={:?} clipboard_ok={} copied={:?} pid_exited={} baseline_ms={:.2} message={:?}",
        outcome.taskmgr_was_running,
        outcome.launched,
        outcome.taskmgr_hwnd,
        outcome.clipboard_ok,
        outcome.copied_text,
        outcome.pid_exited,
        outcome.baseline_ms,
        outcome.message
    );
    let clip = read_clipboard_text();
    println!("clipboard_readback={clip:?}");
    assert_eq!(clip.as_deref(), Some("notepad.exe"));
    assert!(outcome.clipboard_ok);

    if !outcome.pid_exited {
        let rx = spawn_uia_select(
            outcome.taskmgr_hwnd,
            "notepad.exe".to_string(),
            Some("Notepad".to_string()),
        );
        match rx.recv_timeout(Duration::from_millis(2500)) {
            Ok(u) => println!("uia: {} success={}", u.summary(), u.is_success()),
            Err(e) => println!("uia: recv error {e}"),
        }
    }

    // 目标进程退出后再调用：应提示已退出且仍复制进程名
    let _ = notepad.kill();
    let _ = notepad.wait();
    std::thread::sleep(Duration::from_millis(300));
    let exited = jump_to_taskmgr(&JumpRequest {
        process_name: "notepad.exe".to_string(),
        pid: Some(pid),
        display_name: Some("Notepad".to_string()),
        owner_hwnd: 0,
    });
    println!(
        "exited_case: pid_exited={} clipboard_ok={} message={:?}",
        exited.pid_exited, exited.clipboard_ok, exited.message
    );
    assert!(exited.pid_exited);

    // 关闭本轮由探针打开的任务管理器（若此前未运行）
    if !was_running {
        if let Some(h) = find_taskmgr_window() {
            #[link(name = "user32")]
            extern "system" {
                fn PostMessageW(hwnd: *mut core::ffi::c_void, msg: u32, w: usize, l: isize) -> i32;
            }
            unsafe {
                PostMessageW(
                    h as *mut core::ffi::c_void,
                    0x0010, /* WM_CLOSE */
                    0,
                    0,
                );
            }
        }
    }
    println!("probe done");
}
