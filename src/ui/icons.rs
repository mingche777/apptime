//! 进程图标异步加载与缓存（对应方案 6.2 #9：图标异步加载、缓存上限 256 条）。
//!
//! 工作线程按需对可见行的首个 PID 执行 `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`
//! + `QueryFullProcessImageNameW` + `ExtractIconExW`；UI 线程只做非阻塞入队与收取结果，
//! 不阻塞消息循环；失败进程记入 failed 集合避免每帧重复尝试。

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::ptr;
use std::sync::mpsc::{self, Receiver, Sender};

use super::win32::{DestroyIcon, BOOL, HICON};

type HANDLE = *mut c_void;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: BOOL, dwProcessId: u32) -> HANDLE;
    fn CloseHandle(hObject: HANDLE) -> i32;
    fn QueryFullProcessImageNameW(
        hProcess: HANDLE,
        dwFlags: u32,
        lpExeName: *mut u16,
        lpdwSize: *mut u32,
    ) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn ExtractIconExW(
        lpszFile: *const u16,
        nIconIndex: i32,
        phiconLarge: *mut HICON,
        phiconSmall: *mut HICON,
        nIcons: u32,
    ) -> u32;
}

/// 图标缓存与失败缓存上限（方案 6.2 #9 建议 512–2048 条目中的轻量档）。
pub const MAX_ICONS: usize = 256;

pub struct IconLoader {
    tx: Sender<(String, u32)>,
    /// HICON 以 isize 跨线程传递（进程级 USER 句柄，仅 UI 线程使用与销毁）。
    rx: Receiver<(String, isize)>,
    icons: HashMap<String, HICON>,
    order: VecDeque<String>,
    pending: HashSet<String>,
    failed: HashSet<String>,
    max_icons: usize,
}

impl IconLoader {
    pub fn spawn() -> Self {
        let (req_tx, req_rx) = mpsc::channel::<(String, u32)>();
        let (res_tx, res_rx) = mpsc::channel::<(String, isize)>();
        let _ = std::thread::Builder::new()
            .name("apptime-icon-loader".to_string())
            .spawn(move || {
                while let Ok((key, pid)) = req_rx.recv() {
                    let icon = extract_process_icon(pid);
                    if res_tx.send((key, icon as isize)).is_err() {
                        break;
                    }
                }
            });
        Self {
            tx: req_tx,
            rx: res_rx,
            icons: HashMap::new(),
            order: VecDeque::new(),
            pending: HashSet::new(),
            failed: HashSet::new(),
            max_icons: MAX_ICONS,
        }
    }

    /// 非阻塞请求加载某进程名的图标（同一进程名只请求一次）。
    pub fn request(&mut self, process_name: &str, pid: u32) {
        let key = crate::domain::model::process_key(process_name);
        if key.is_empty()
            || self.icons.contains_key(&key)
            || self.pending.contains(&key)
            || self.failed.contains(&key)
        {
            return;
        }
        if self.icons.len() + self.pending.len() >= self.max_icons
            || self.failed.len() >= self.max_icons
        {
            return;
        }
        if self.tx.send((key.clone(), pid)).is_ok() {
            self.pending.insert(key);
        } else if self.failed.len() < self.max_icons {
            self.failed.insert(key);
        }
    }

    /// 收取工作线程结果；有新图标进入缓存时返回 true。
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok((key, icon_raw)) = self.rx.try_recv() {
            let icon = icon_raw as HICON;
            self.pending.remove(&key);
            if icon.is_null() {
                if self.failed.len() < self.max_icons {
                    self.failed.insert(key);
                }
                continue;
            }
            if self.icons.contains_key(&key) {
                unsafe {
                    DestroyIcon(icon);
                }
                continue;
            }
            while self.icons.len() >= self.max_icons {
                let Some(old) = self.order.pop_front() else {
                    break;
                };
                if let Some(old_icon) = self.icons.remove(&old) {
                    unsafe {
                        DestroyIcon(old_icon);
                    }
                }
            }
            self.icons.insert(key.clone(), icon);
            self.order.push_back(key);
            changed = true;
        }
        changed
    }

    pub fn get(&self, process_name: &str) -> Option<HICON> {
        let key = crate::domain::model::process_key(process_name);
        self.icons.get(&key).copied()
    }

    pub fn loaded_count(&self) -> usize {
        self.icons.len()
    }

    pub fn destroy_all(&mut self) {
        for (_, icon) in self.icons.drain() {
            unsafe {
                DestroyIcon(icon);
            }
        }
        self.order.clear();
        self.pending.clear();
        self.failed.clear();
    }
}

fn extract_process_icon(pid: u32) -> HICON {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return ptr::null_mut();
        }
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        if ok == 0 || len == 0 {
            return ptr::null_mut();
        }
        buf.truncate(len as usize);
        buf.push(0);
        let mut small: HICON = ptr::null_mut();
        let mut large: HICON = ptr::null_mut();
        let count = ExtractIconExW(buf.as_ptr(), 0, &mut large, &mut small, 1);
        if !large.is_null() {
            DestroyIcon(large);
        }
        if count > 0 && !small.is_null() {
            small
        } else {
            ptr::null_mut()
        }
    }
}
