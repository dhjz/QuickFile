//! 万能输入插件入口：全局热键 + IPC 消息线程 + 居中 CPUI 面板状态。

pub mod actions;
pub mod arke_build;
pub mod arke_index;
pub mod config;
pub mod indexer;
pub mod panel;
pub mod rules;
pub mod shell_icon;
pub mod theme;
pub mod tools;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE,
    MSG, PostMessageW, PostQuitMessage, RegisterClassW, TranslateMessage, WM_DESTROY, WM_HOTKEY,
    WM_USER, WNDCLASSW,
};

use crate::plugins::PluginEntry;

pub const IPC_WINDOW_CLASS: &str = "QuickFileInputIpcWindow";
pub const WM_INPUT_CONFIG_RELOAD: u32 = WM_USER + 15;
pub const WM_INPUT_REBUILD_INDEX: u32 = WM_USER + 16;
pub const WM_INPUT_CLEAR_INDEX: u32 = WM_USER + 17;
const WM_INPUT_SHUTDOWN: u32 = WM_USER + 19;
const HOTKEY_ID: i32 = 0x5149; // "QI"

pub enum InputEvent {
    Toggle,
    ReloadConfig,
    RebuildIndex,
    ClearIndex,
}

static EVENTS: Mutex<Vec<InputEvent>> = Mutex::new(Vec::new());
static IPC_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static STOPPED: AtomicBool = AtomicBool::new(false);

pub fn take_events() -> Vec<InputEvent> {
    if let Ok(mut g) = EVENTS.lock() {
        std::mem::take(&mut *g)
    } else {
        Vec::new()
    }
}

pub fn push_event(ev: InputEvent) {
    if let Ok(mut g) = EVENTS.lock() {
        g.push(ev);
    }
    crate::win::wake_app();
}

pub fn notify_ipc(msg: u32) {
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;
        let cls = wide(IPC_WINDOW_CLASS);
        let hwnd = FindWindowW(cls.as_ptr(), std::ptr::null());
        if !hwnd.is_null() {
            PostMessageW(hwnd, msg, 0, 0);
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn register_configured_hotkey(hwnd: HWND) {
    unsafe {
        let _ = UnregisterHotKey(hwnd, HOTKEY_ID);
    }
    let cfg = config::InputConfig::load();
    let hk_text = cfg.hotkey.trim();
    if !cfg.enabled || hk_text.is_empty() {
        return;
    }
    if let Some(hk) = crate::hotkey::parse_hotkey(hk_text) {
        if let Some(vk) = hk.vk() {
            let mut mods = MOD_NOREPEAT;
            if hk.alt {
                mods |= MOD_ALT;
            }
            if hk.ctrl {
                mods |= MOD_CONTROL;
            }
            if hk.shift {
                mods |= MOD_SHIFT;
            }
            if hk.win {
                mods |= MOD_WIN;
            }
            let ok = unsafe { RegisterHotKey(hwnd, HOTKEY_ID, mods, vk as u32) };
            if ok == 0 {
                crate::log::warn(format!("[input] 注册全局快捷键失败：{hk_text}"));
            } else {
                crate::log::info(format!("[input] 已注册全局快捷键：{hk_text}"));
            }
        }
    }
}

unsafe extern "system" fn ipc_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_HOTKEY => {
            if wparam as i32 == HOTKEY_ID {
                push_event(InputEvent::Toggle);
            }
            0
        }
        WM_INPUT_CONFIG_RELOAD => {
            register_configured_hotkey(hwnd);
            push_event(InputEvent::ReloadConfig);
            0
        }
        WM_INPUT_REBUILD_INDEX => {
            push_event(InputEvent::RebuildIndex);
            0
        }
        WM_INPUT_CLEAR_INDEX => {
            push_event(InputEvent::ClearIndex);
            0
        }
        WM_INPUT_SHUTDOWN => {
            unsafe {
                let _ = UnregisterHotKey(hwnd, HOTKEY_ID);
                let _ = DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn spawn_ipc_thread() {
    STOPPED.store(false, Ordering::Relaxed);
    std::thread::Builder::new()
        .name("qf-input-ipc".into())
        .spawn(|| unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let cls = wide(IPC_WINDOW_CLASS);
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(ipc_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: cls.as_ptr(),
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                0,
                cls.as_ptr(),
                cls.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                crate::log::warn("[input] 创建 IPC 消息窗口失败");
                return;
            }
            IPC_HWND.store(hwnd as isize, Ordering::Relaxed);
            register_configured_hotkey(hwnd);

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            IPC_HWND.store(0, Ordering::Relaxed);
        })
        .ok();
}

pub fn start() -> Option<PluginEntry> {
    let cfg = config::InputConfig::load();
    if !cfg.enabled {
        crate::log::info("[input] 配置 enabled=false，跳过启动");
        return None;
    }
    let hk_trim = cfg.hotkey.trim();
    let label = if hk_trim.is_empty() {
        "显示/隐藏万能输入".into()
    } else {
        format!("显示/隐藏万能输入 ({})", crate::hotkey::hint(hk_trim))
    };
    spawn_ipc_thread();
    let stopped = Arc::new(AtomicBool::new(false));
    let stopped_stop = stopped.clone();
    Some(PluginEntry {
        label,
        toggle: Box::new(move || {
            if !stopped.load(Ordering::Relaxed) {
                push_event(InputEvent::Toggle);
            }
        }),
        stop: Box::new(move || {
            stopped_stop.store(true, Ordering::Relaxed);
            STOPPED.store(true, Ordering::Relaxed);
            let raw = IPC_HWND.load(Ordering::Relaxed);
            if raw != 0 {
                unsafe {
                    PostMessageW(raw as HWND, WM_INPUT_SHUTDOWN, 0, 0);
                }
            }
        }),
    })
}
