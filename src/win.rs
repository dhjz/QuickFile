//! Win32 原生集成：全局热键、托盘、单实例唤醒、文件剪贴板、
//! ShellExecute / "打开文件位置" / 系统删除 / 层级 / 透明度 / 无边框边缘缩放 / 目录变化监听。
//! CPUI 本身不提供这些能力，这里用 windows-sys 补上；文件拖出到别的窗口用 shell 的标准拖放。

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, GetLastError,
    GlobalFree, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM,
    E_NOINTERFACE, E_POINTER, S_OK, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP,
    DRAGDROP_S_USEDEFAULTCURSORS,
};
use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
use windows_sys::core::{GUID, HRESULT};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, FILE_NOTIFY_CHANGE,
    FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_CREATION, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FindFirstChangeNotificationW, FindNextChangeNotification, GetFileAttributesW,
};
use windows_sys::Win32::System::Ole::{CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY, DROPEFFECT_MOVE, OleInitialize};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, RemoveClipboardFormatListener, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, GetCurrentProcessId, OpenEventW, SetEvent,
    WaitForMultipleObjects, WaitForSingleObject,
};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey, ReleaseCapture,
};
use windows_sys::Win32::UI::Shell::{
    DragQueryFileW, FOF_ALLOWUNDO, FO_DELETE, HDROP, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD,
    NIM_DELETE, NOTIFYICONDATAW, SHFILEINFOW, SHFileOperationW, SHFILEOPSTRUCTW, SHGFI_ICON,
    SHGFI_LARGEICON, SHGetFileInfoW, ShellExecuteW, Shell_NotifyIconW, ILFree,
    SHParseDisplayName, SHCreateShellItemArrayFromIDLists, SHDoDragDrop, BHID_DataObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    EnumWindows, FindWindowExW, FindWindowW, GetClassNameW,
    GetParent, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    GetAncestor, GA_ROOT, GetCursorPos, WindowFromPoint, LoadCursorW, SetCursor, IDC_NO,
    HWND_BOTTOM, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT,
    HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, LoadImageW, MF_GRAYED, MF_SEPARATOR, MF_STRING,
    PostMessageW, RegisterClassW, RegisterWindowMessageW, ShowWindow, SW_HIDE, SW_SHOWNA, SW_SHOWNORMAL, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SetForegroundWindow, SetLayeredWindowAttributes, SetParent, SetWindowLongPtrW,
    SetWindowPos, TrackPopupMenu, TPM_RETURNCMD, TPM_RIGHTBUTTON, GWLP_WNDPROC, WINDOWPOS,
    IMAGE_ICON, LR_DEFAULTCOLOR, LWA_ALPHA, WM_HOTKEY,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCHITTEST,
    WM_RBUTTONUP, WM_USER, WM_WINDOWPOSCHANGING, WNDCLASSW, WNDPROC, WS_EX_LAYERED,
};

use crate::config::Config;
use crate::log;

// 某些 windows-sys 版本对这些常量的定义略有差异，统一自己写死数值避免 feature 不匹配。
const FILE_NOTIFY_CHANGE_ALL: FILE_NOTIFY_CHANGE = FILE_NOTIFY_CHANGE_FILE_NAME
    | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_ATTRIBUTES | FILE_NOTIFY_CHANGE_SIZE
    | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_CREATION;

/// 托盘菜单动作。定义在 app 层（这里直接引用 app 的枚举，避免重复）。
use crate::app::TrayClick;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionPayload {
    SelfWindow,
    Files { paths: Vec<String>, from_clipboard: bool },
    Text { text: String, from_clipboard: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeEvent {
    Toggle,            // 全局热键
    ToggleQuickWindow, // 快捷窗口全局热键
    ToggleClipboardWindow, // 历史剪贴板弹窗全局热键
    Selection(SelectionPayload), // 读取选区/剪贴板工具菜单热键
    Relaunch,          // 再次双击 exe
    Tray(TrayClick),
    DirChanged,        // FS 监听命中
    BallLeftClick,
    BallRightClick(i32, i32),
    BallMoved(i32, i32),
    BallDrop(Vec<String>),
    BallDropText(String),
}

pub struct Native {
    pub events: Receiver<NativeEvent>,
    pub clipboard_rx: Receiver<String>,
    tray_hwnd: HWND,
}

const WAKE_EVENT: &str = "Local\\QuickFile.ShowPanel\0";
static TRAY_TX: OnceLock<Sender<NativeEvent>> = OnceLock::new();
static EVENT_TX: OnceLock<Sender<NativeEvent>> = OnceLock::new();
static CLIP_TX: OnceLock<Sender<String>> = OnceLock::new();
static SUPPRESS_CLIP_TEXT: Mutex<Option<String>> = Mutex::new(None);
static SUPPRESS_CLIP_ACTIVE: AtomicBool = AtomicBool::new(false);
static CLIP_LISTENING: AtomicBool = AtomicBool::new(false);
static WAKE: OnceLock<std::sync::Arc<dyn Fn() + Send + Sync>> = OnceLock::new();
static PLUGIN_MENU_LABELS: OnceLock<Vec<String>> = OnceLock::new();
static TASKBAR_CREATED_MSG: OnceLock<u32> = OnceLock::new();

pub fn set_plugin_menu_items(labels: Vec<String>) {
    let _ = PLUGIN_MENU_LABELS.set(labels);
}
/// 当前选中的文件路径，app 每帧写入；窗口子类在鼠标拖动开始时读它启动 OLE 拖放。
static DRAG_FILES: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// 文件表在窗口内的逻辑矩形 (x, y, w, h)，app 每帧写入。
static DRAG_ZONES: Mutex<Vec<(f32, f32, f32, f32)>> = Mutex::new(Vec::new());
/// 左键按下起点（客户区坐标），None 表示未按。
static DRAG_ORIGIN: Mutex<Option<(i32, i32)>> = Mutex::new(None);
/// 是否已经启动过拖放，避免一次按下触发多次；松开/再按下时复位。
static DRAG_STARTED: Mutex<bool> = Mutex::new(false);

pub fn set_waker(wake: std::sync::Arc<dyn Fn() + Send + Sync>) { let _ = WAKE.set(wake); }

/// app 每帧同步当前选中文件，供窗口子类的拖放使用。
pub fn set_drag_files(paths: Vec<String>) {
    if let Ok(mut guard) = DRAG_FILES.lock() { *guard = paths; }
}

/// app 每帧写入文件表的逻辑矩形。
pub fn set_drag_zones(zones: Vec<(f32, f32, f32, f32)>) {
    if let Ok(mut guard) = DRAG_ZONES.lock() { *guard = zones; }
}
pub fn wake_app() { if let Some(w) = WAKE.get() { w(); } }

const WM_TRAY: u32 = WM_USER + 1;
const WM_CLIPBOARDUPDATE: u32 = 0x031D;
const HOTKEY_ID: i32 = 1;
const HOTKEY_QUICK_ID: i32 = 2;
const HOTKEY_MONITOR_DESKTOP_ID: i32 = 3;
const HOTKEY_CLIPBOARD_ID: i32 = 4;
const HOTKEY_SELECTION_ID: i32 = 5;
static BALL_ENABLED: AtomicBool = AtomicBool::new(true);
/// 是否固定悬浮球位置：固定后禁用拖动，只响应点击。
static BALL_PINNED: AtomicBool = AtomicBool::new(false);
/// 是否因前台全屏（独占全屏 / 无边框全屏，含浏览器 F11）而临时隐藏悬浮球。
static BALL_FULLSCREEN_HIDDEN: AtomicBool = AtomicBool::new(false);
const CLASS: &[u16] = &[
    'F' as u16, 'i' as u16, 'l' as u16, 'e' as u16, 's' as u16, 'C' as u16, 'p' as u16,
    'u' as u16, 'i' as u16, 'N' as u16, 'a' as u16, 't' as u16, 'i' as u16, 'v' as u16, 'e' as u16, 0,
];
const TITLE: &[u16] = &[
    'F' as u16, 'i' as u16, 'l' as u16, 'e' as u16, 's' as u16, 'C' as u16, 'p' as u16,
    'u' as u16, 'I' as u16, 0,
];

/// 再双击 exe：给已有实例发事件，让它恢复上次显示状态（或只显示，按 config.relaunch）。
pub fn claim_single_instance() -> bool {
    let name: Vec<u16> = "Local\\QuickFile.SingleInstance\0".encode_utf16().collect();
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
        if handle.is_null() {
            log::error("单实例互斥体创建失败");
            return false;
        }
        let dup = GetLastError() == ERROR_ALREADY_EXISTS;
        log::info(format!("单实例检查：{}", if dup { "已有实例" } else { "首个实例" }));
        if dup {
            let event: Vec<u16> = WAKE_EVENT.encode_utf16().collect();
            let ev = OpenEventW(EVENT_MODIFY_STATE, 0, event.as_ptr());
            if ev.is_null() {
                log::warn("通知已有实例失败：事件不存在");
            } else {
                SetEvent(ev);
                CloseHandle(ev);
                log::info("已通知已有实例恢复窗口");
            }
        }
        !dup
    }
}

pub fn watch_show_event() {
    let event: Vec<u16> = WAKE_EVENT.encode_utf16().collect();
    unsafe {
        let ev = CreateEventW(std::ptr::null(), 0, 0, event.as_ptr());
        if ev.is_null() { log::error("创建唤醒事件失败"); return; }
        let ev = ev as usize;
        std::thread::spawn(move || loop {
            if WaitForSingleObject(ev as HANDLE, u32::MAX) == WAIT_OBJECT_0 {
                log::info("收到再次启动通知");
                if let Some(tx) = EVENT_TX.get() {
                    let _ = tx.send(NativeEvent::Relaunch);
                }
                wake_app();
            }
        });
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if TASKBAR_CREATED_MSG.get().is_some_and(|&m| m != 0 && msg == m) {
        install_tray(hwnd);
        return 0;
    }
    match msg {
        WM_HOTKEY if wparam as i32 == HOTKEY_ID => {
            if let Some(tx) = EVENT_TX.get() {
                let _ = tx.send(NativeEvent::Toggle);
            }
            wake_app();
        }
        WM_HOTKEY if wparam as i32 == HOTKEY_QUICK_ID => {
            if let Some(tx) = EVENT_TX.get() {
                let _ = tx.send(NativeEvent::ToggleQuickWindow);
            }
            wake_app();
        }
        WM_HOTKEY if wparam as i32 == HOTKEY_MONITOR_DESKTOP_ID => {
            crate::monitor_desktop::trigger();
        }
        WM_HOTKEY if wparam as i32 == HOTKEY_CLIPBOARD_ID => {
            if let Some(tx) = EVENT_TX.get() {
                let _ = tx.send(NativeEvent::ToggleClipboardWindow);
            }
            wake_app();
        }
        WM_HOTKEY if wparam as i32 == HOTKEY_SELECTION_ID => {
            capture_selection_async();
        }
        WM_CLIPBOARDUPDATE => {
            if CLIP_LISTENING.load(Ordering::Relaxed)
                && !SUPPRESS_CLIP_ACTIVE.load(Ordering::Relaxed)
            {
                if let Some(text) = read_clipboard_text() {
                    let suppressed = SUPPRESS_CLIP_TEXT
                        .lock()
                        .ok()
                        .and_then(|mut g| {
                            if g.as_deref() == Some(text.as_str()) {
                                g.take();
                                Some(())
                            } else {
                                None
                            }
                        })
                        .is_some();
                    if !suppressed {
                        if let Some(tx) = CLIP_TX.get() {
                            let _ = tx.send(text);
                        }
                        wake_app();
                    }
                }
            }
        }
        WM_TRAY => match lparam as u32 {
            WM_LBUTTONUP => {
                if let Some(tx) = TRAY_TX.get() {
                    let _ = tx.send(NativeEvent::Tray(TrayClick::Toggle));
                }
                wake_app();
            }
            WM_RBUTTONUP => unsafe { show_tray_menu(hwnd) },
            _ => {}
        },
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe fn show_tray_menu(hwnd: HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MF_CHECKED, MF_UNCHECKED};
    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() { return; }
    let items: &[(u32, &str)] = &[
        (1, "显示/隐藏窗口"), (2, "设置"), (3, "刷新文件"), (9, "打开程序所在目录"),
    ];
    for (id, label) in items {
        let mut text: Vec<u16> = label.encode_utf16().collect();
        text.push(0);
        unsafe { AppendMenuW(menu, MF_STRING, *id as usize, text.as_ptr()); }
    }
    let ball_flag = if BALL_ENABLED.load(Ordering::Relaxed) { MF_CHECKED } else { MF_UNCHECKED };
    let mut ball_text: Vec<u16> = "显示悬浮球".encode_utf16().collect();
    ball_text.push(0);
    unsafe { AppendMenuW(menu, MF_STRING | ball_flag, 5, ball_text.as_ptr()); }
    let auto_flag = if is_auto_start_enabled() { MF_CHECKED } else { MF_UNCHECKED };
    let mut auto_text: Vec<u16> = "开机自启".encode_utf16().collect();
    auto_text.push(0);
    unsafe { AppendMenuW(menu, MF_STRING | auto_flag, 7, auto_text.as_ptr()); }
    let pin_flag = if BALL_PINNED.load(Ordering::Relaxed) { MF_CHECKED } else { MF_UNCHECKED };
    let mut pin_text: Vec<u16> = "固定悬浮球".encode_utf16().collect();
    pin_text.push(0);
    unsafe { AppendMenuW(menu, MF_STRING | pin_flag, 8, pin_text.as_ptr()); }
    if let Some(plugins) = PLUGIN_MENU_LABELS.get() {
        if !plugins.is_empty() {
            unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null()); }
            for (idx, label) in plugins.iter().enumerate() {
                let mut text: Vec<u16> = label.encode_utf16().collect();
                text.push(0);
                unsafe { AppendMenuW(menu, MF_STRING, 100 + idx, text.as_ptr()); }
            }
            let mut pset_text: Vec<u16> = "插件设置...".encode_utf16().collect();
            pset_text.push(0);
            unsafe { AppendMenuW(menu, MF_STRING, 12, pset_text.as_ptr()); }
        }
    }
    let http_servers = crate::http_server::list();
    if !http_servers.is_empty() {
        unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null()); }
        for (idx, srv) in http_servers.iter().take(49).enumerate() {
            let mut text: Vec<u16> = format!("HTTP 服务: {}", srv.port).encode_utf16().collect();
            text.push(0);
            unsafe { AppendMenuW(menu, MF_STRING, 200 + idx, text.as_ptr()); }
        }
        let mut stop_all_text: Vec<u16> = "停止所有 HTTP 服务".encode_utf16().collect();
        stop_all_text.push(0);
        unsafe { AppendMenuW(menu, MF_STRING, 250, stop_all_text.as_ptr()); }
    }
    unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null()); }
    let mut ver_text: Vec<u16> = format!("版本号: {}", env!("CARGO_PKG_VERSION")).encode_utf16().collect();
    ver_text.push(0);
    unsafe { AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, ver_text.as_ptr()); }
    let mut upd_text: Vec<u16> = "检查更新".encode_utf16().collect();
    upd_text.push(0);
    unsafe { AppendMenuW(menu, MF_STRING, 6, upd_text.as_ptr()); }
    let mut off_text: Vec<u16> = "一键息屏".encode_utf16().collect();
    off_text.push(0);
    unsafe { AppendMenuW(menu, MF_STRING, 10, off_text.as_ptr()); }
    let mut off_lock_text: Vec<u16> = "息屏并锁屏".encode_utf16().collect();
    off_lock_text.push(0);
    unsafe { AppendMenuW(menu, MF_STRING, 11, off_lock_text.as_ptr()); }
    let mut quit_text: Vec<u16> = "退出".encode_utf16().collect();
    quit_text.push(0);
    unsafe { AppendMenuW(menu, MF_STRING, 4, quit_text.as_ptr()); }
    unsafe { SetForegroundWindow(hwnd); }
    let mut pos = POINT { x: 0, y: 0 };
    let picked = if unsafe { GetCursorPos(&mut pos) } != 0 {
        unsafe { TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pos.x, pos.y, 0, hwnd, std::ptr::null()) }
    } else { 0 };
    unsafe {
        DestroyMenu(menu);
        PostMessageW(hwnd, WM_USER + 2, 0, 0);
    }
    let action = match picked {
        1 => Some(TrayClick::Toggle),
        2 => Some(TrayClick::Settings),
        3 => Some(TrayClick::Refresh),
        4 => Some(TrayClick::Quit),
        5 => Some(TrayClick::ToggleBall),
        6 => Some(TrayClick::CheckUpdate),
        7 => Some(TrayClick::ToggleAutoStart),
        8 => Some(TrayClick::ToggleBallPinned),
        9 => Some(TrayClick::OpenProgramDir),
        10 => Some(TrayClick::TurnOffScreen),
        11 => Some(TrayClick::TurnOffScreenAndLock),
        12 => Some(TrayClick::PluginSettings),
        n if (100..200).contains(&n) => Some(TrayClick::Plugin((n - 100) as usize)),
        250 => Some(TrayClick::StopAllHttpServers),
        n if (200..250).contains(&n) => http_servers.get((n - 200) as usize).map(|s| TrayClick::HttpServer(s.port)),
        _ => None,
    };
    if let (Some(a), Some(tx)) = (action, TRAY_TX.get()) {
        let _ = tx.send(NativeEvent::Tray(a));
        wake_app();
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        unsafe {
            UnregisterHotKey(self.tray_hwnd, HOTKEY_ID);
            UnregisterHotKey(self.tray_hwnd, HOTKEY_QUICK_ID);
            UnregisterHotKey(self.tray_hwnd, HOTKEY_MONITOR_DESKTOP_ID);
            UnregisterHotKey(self.tray_hwnd, HOTKEY_CLIPBOARD_ID);
            UnregisterHotKey(self.tray_hwnd, HOTKEY_SELECTION_ID);
            if CLIP_LISTENING.swap(false, Ordering::Relaxed) {
                RemoveClipboardFormatListener(self.tray_hwnd);
            }
            crate::monitor_desktop::shutdown();
            crate::explorer_up::shutdown();
            stop_bottom_volume_bar();
            destroy_floating_ball();
            let mut data: NOTIFYICONDATAW = std::mem::zeroed();
            data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            data.hWnd = self.tray_hwnd;
            data.uID = 1;
            Shell_NotifyIconW(NIM_DELETE, &data);
            DestroyWindow(self.tray_hwnd);
        }
    }
}

impl Native {
    pub fn setup(cfg: &Config, quick_hotkey: &str, clipboard_hotkey: &str, clipboard_enabled: bool) -> Option<Self> {
        let (tx, events) = channel();
        let (clip_tx, clipboard_rx) = channel();
        if EVENT_TX.set(tx.clone()).is_err() || TRAY_TX.set(tx).is_err() || CLIP_TX.set(clip_tx).is_err() {
            log::warn("事件通道已初始化过");
            return None;
        }
        unsafe {
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(wndproc),
                hInstance: GetModuleHandleW(std::ptr::null()),
                lpszClassName: CLASS.as_ptr(),
                cbClsExtra: 0, cbWndExtra: 0, hIcon: std::ptr::null_mut(), hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(), lpszMenuName: std::ptr::null(),
            };
            RegisterClassW(&wc);
            let tc = wide("TaskbarCreated");
            let _ = TASKBAR_CREATED_MSG.set(RegisterWindowMessageW(tc.as_ptr()));
            // Must be a hidden top-level window (not HWND_MESSAGE) to receive TaskbarCreated broadcasts.
            let hwnd = CreateWindowExW(0, CLASS.as_ptr(), TITLE.as_ptr(), 0, 0, 0, 0, 0,
                std::ptr::null_mut(), std::ptr::null_mut(), GetModuleHandleW(std::ptr::null()), std::ptr::null());
            if hwnd.is_null() { log::error("消息窗口创建失败"); return None; }
            install_tray(hwnd);
            // 注册配置里写的全局组合键（如 alt+q）和快捷窗口热键（默认 alt+1）。
            register_hotkey_id(hwnd, HOTKEY_ID, &cfg.hotkey_toggle);
            register_hotkey_id(hwnd, HOTKEY_QUICK_ID, quick_hotkey);
            if clipboard_enabled {
                register_hotkey_id(hwnd, HOTKEY_CLIPBOARD_ID, clipboard_hotkey);
                if AddClipboardFormatListener(hwnd) != 0 {
                    CLIP_LISTENING.store(true, Ordering::Relaxed);
                }
            }
            watch_show_event();
            if cfg.bottom_volume_bar > 0 {
                start_bottom_volume_bar(cfg.bottom_volume_bar);
            }
            log::info("原生层就绪：托盘 + 全局热键 + 目录监听");
            Some(Self { events, clipboard_rx, tray_hwnd: hwnd })
        }
    }

    pub fn update_quick_hotkey(&self, spec: &str) {
        unsafe { UnregisterHotKey(self.tray_hwnd, HOTKEY_QUICK_ID); }
        register_hotkey_id(self.tray_hwnd, HOTKEY_QUICK_ID, spec);
    }

    pub fn update_monitor_desktop_hotkey(&self, spec: &str) {
        unsafe { UnregisterHotKey(self.tray_hwnd, HOTKEY_MONITOR_DESKTOP_ID); }
        if !spec.trim().is_empty() {
            register_hotkey_id(self.tray_hwnd, HOTKEY_MONITOR_DESKTOP_ID, spec);
        }
    }

    pub fn update_clipboard_hotkey(&self, spec: &str, enabled: bool) {
        unsafe { UnregisterHotKey(self.tray_hwnd, HOTKEY_CLIPBOARD_ID); }
        if enabled && !spec.trim().is_empty() {
            register_hotkey_id(self.tray_hwnd, HOTKEY_CLIPBOARD_ID, spec);
        }
    }

    pub fn update_selection_hotkey(&self, spec: &str) {
        unsafe { UnregisterHotKey(self.tray_hwnd, HOTKEY_SELECTION_ID); }
        if !spec.trim().is_empty() {
            register_hotkey_id(self.tray_hwnd, HOTKEY_SELECTION_ID, spec);
        }
    }

    pub fn set_clipboard_listener(&self, enabled: bool) {
        let was = CLIP_LISTENING.load(Ordering::Relaxed);
        if enabled == was {
            return;
        }
        unsafe {
            if enabled {
                if AddClipboardFormatListener(self.tray_hwnd) != 0 {
                    CLIP_LISTENING.store(true, Ordering::Relaxed);
                }
            } else {
                RemoveClipboardFormatListener(self.tray_hwnd);
                CLIP_LISTENING.store(false, Ordering::Relaxed);
            }
        }
    }
}

fn read_clipboard_text() -> Option<String> {
    use windows_sys::Win32::System::Memory::GlobalSize;
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT as u32) == 0 {
            return None;
        }
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !opened {
            return None;
        }
        let h = GetClipboardData(CF_UNICODETEXT as u32);
        if h.is_null() {
            CloseClipboard();
            return None;
        }
        let size = GlobalSize(h) / 2;
        let ptr = GlobalLock(h) as *const u16;
        if ptr.is_null() || size == 0 {
            if !ptr.is_null() {
                GlobalUnlock(h);
            }
            CloseClipboard();
            return None;
        }
        let slice = std::slice::from_raw_parts(ptr, size);
        let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        let text = String::from_utf16_lossy(&slice[..end]);
        GlobalUnlock(h);
        CloseClipboard();
        Some(text)
    }
}

pub fn set_clipboard_text(text: &str) -> bool {
    if let Ok(mut g) = SUPPRESS_CLIP_TEXT.lock() {
        *g = Some(text.to_string());
    }
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !opened {
            if let Ok(mut g) = SUPPRESS_CLIP_TEXT.lock() {
                g.take();
            }
            return false;
        }
        EmptyClipboard();
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if h.is_null() {
            CloseClipboard();
            return false;
        }
        let ptr = GlobalLock(h) as *mut u16;
        if ptr.is_null() {
            GlobalFree(h);
            CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        GlobalUnlock(h);
        let ok = !SetClipboardData(CF_UNICODETEXT as u32, h).is_null();
        if !ok {
            GlobalFree(h);
        }
        CloseClipboard();
        ok
    }
}

/// 将 RGBA 像素写入系统剪贴板（top-down 32 位 BGRA `CF_DIB`）。
pub fn set_clipboard_rgba(w: u32, h: u32, rgba: &[u8]) -> bool {
    use windows_sys::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
    const CF_DIB: u32 = 8;
    let pixel_bytes = (w as usize) * (h as usize) * 4;
    if rgba.len() < pixel_bytes || w == 0 || h == 0 {
        return false;
    }
    let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
    let total_bytes = header_size + pixel_bytes;
    let mut bih: BITMAPINFOHEADER = unsafe { std::mem::zeroed() };
    bih.biSize = header_size as u32;
    bih.biWidth = w as i32;
    bih.biHeight = -(h as i32); // top-down
    bih.biPlanes = 1;
    bih.biBitCount = 32;
    bih.biCompression = BI_RGB;

    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !opened {
            return false;
        }
        EmptyClipboard();
        let handle = GlobalAlloc(GMEM_MOVEABLE, total_bytes);
        if handle.is_null() {
            CloseClipboard();
            return false;
        }
        let dst = GlobalLock(handle) as *mut u8;
        if dst.is_null() {
            GlobalFree(handle);
            CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(&bih as *const _ as *const u8, dst, header_size);
        let px_dst = dst.add(header_size);
        for i in 0..(w as usize * h as usize) {
            let s = i * 4;
            *px_dst.add(s) = rgba[s + 2];     // B
            *px_dst.add(s + 1) = rgba[s + 1]; // G
            *px_dst.add(s + 2) = rgba[s];     // R
            *px_dst.add(s + 3) = rgba[s + 3]; // A
        }
        GlobalUnlock(handle);
        let ok = !SetClipboardData(CF_DIB, handle).is_null();
        if !ok {
            GlobalFree(handle);
        }
        CloseClipboard();
        ok
    }
}

/// 将 Unix 秒时间戳转为 Windows 本地时区 `yyyy-MM-dd HH:mm:ss`。
pub fn unix_secs_to_local_datetime(secs: u64) -> Option<String> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ticks = secs.checked_add(11_644_473_600)?.checked_mul(10_000_000)?;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    unsafe {
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        let mut local: SYSTEMTIME = std::mem::zeroed();
        if FileTimeToSystemTime(&ft, &mut utc) == 0 {
            return None;
        }
        if SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0 {
            return None;
        }
        Some(format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute, local.wSecond
        ))
    }
}

/// 发送系统媒体键（如 `VK_VOLUME_UP` / `VK_VOLUME_DOWN` / `VK_VOLUME_MUTE`）。
pub fn send_media_key(vk: u16) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    };
    let make = |flags: u32| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [make(0), make(KEYEVENTF_KEYUP)];
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}

/// 累积滚轮 delta（120/格）并发送音量增减媒体键，单次最多 5 格。
fn adjust_volume_by_wheel(delta: i32) {
    use std::sync::atomic::AtomicI32;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_VOLUME_DOWN, VK_VOLUME_UP};
    static WHEEL_ACCUM: AtomicI32 = AtomicI32::new(0);
    let total = WHEEL_ACCUM.fetch_add(delta, Ordering::Relaxed) + delta;
    let steps = total / 120;
    if steps != 0 {
        WHEEL_ACCUM.fetch_sub(steps * 120, Ordering::Relaxed);
        let vk = if steps > 0 { VK_VOLUME_UP } else { VK_VOLUME_DOWN };
        for _ in 0..steps.abs().min(5) {
            send_media_key(vk);
        }
    }
}

const WM_BOTTOM_VOL_WHEEL: u32 = 0x8000 + 20;
const BOTTOM_VOL_GAME_EXES: &[&str] = &[
    "league of legends.exe",
    "cs2.exe",
    "dota2.exe",
    "valorant-win64-shipping.exe",
    "overwatch.exe",
    "tslgame.exe",
    "genshinimpact.exe",
    "yuanshen.exe",
];
static BOTTOM_VOL_HEIGHT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static BOTTOM_VOL_THREAD_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static BOTTOM_VOL_HANDLE: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);

fn start_bottom_volume_bar(height: u32) {
    let mut guard = match BOTTOM_VOL_HANDLE.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if guard.is_some() {
        return;
    }
    BOTTOM_VOL_HEIGHT.store(height as i32, Ordering::Relaxed);
    let handle = std::thread::Builder::new()
        .name("qf-bottom-vol".into())
        .spawn(|| {
            use windows_sys::Win32::System::Threading::GetCurrentThreadId;
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                DispatchMessageW, GetMessageW, MSG, SetWindowsHookExW, TranslateMessage,
                UnhookWindowsHookEx, WH_MOUSE_LL,
            };
            unsafe {
                BOTTOM_VOL_THREAD_ID.store(GetCurrentThreadId(), Ordering::SeqCst);
                let hmod = GetModuleHandleW(std::ptr::null());
                let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(bottom_volume_hook_proc), hmod, 0);
                if hook.is_null() {
                    BOTTOM_VOL_THREAD_ID.store(0, Ordering::SeqCst);
                    log::warn("底部音量条：挂载鼠标钩子失败");
                    return;
                }
                log::info(format!(
                    "底部音量条：已启用（底部 {}px）",
                    BOTTOM_VOL_HEIGHT.load(Ordering::Relaxed)
                ));
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    if msg.message == WM_BOTTOM_VOL_WHEEL {
                        adjust_volume_by_wheel(msg.wParam as i32);
                        continue;
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = UnhookWindowsHookEx(hook);
                BOTTOM_VOL_THREAD_ID.store(0, Ordering::SeqCst);
            }
        })
        .ok();
    *guard = handle;
}

fn stop_bottom_volume_bar() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
    let tid = BOTTOM_VOL_THREAD_ID.load(Ordering::SeqCst);
    if tid != 0 {
        unsafe { PostThreadMessageW(tid, WM_QUIT, 0, 0) };
    }
    if let Ok(mut guard) = BOTTOM_VOL_HANDLE.lock() {
        if let Some(handle) = guard.take() {
            let _ = handle.join();
        }
    }
}

unsafe fn is_bottom_bar_blocked() -> bool {
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    use windows_sys::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    unsafe {
        let mut state = 0;
        if SHQueryUserNotificationState(&mut state) == S_OK
            && state == QUNS_RUNNING_D3D_FULL_SCREEN
        {
            return true;
        }
        let fg = GetForegroundWindow();
        if fg.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, &mut pid);
        if pid == 0 {
            return false;
        }
        let proc_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc_handle.is_null() {
            return false;
        }
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(proc_handle, 0, buf.as_mut_ptr(), &mut len);
        let _ = CloseHandle(proc_handle);
        if ok == 0 || len == 0 {
            return false;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let exe = path.rsplit('\\').next().unwrap_or(&path).to_ascii_lowercase();
        BOTTOM_VOL_GAME_EXES.contains(&exe.as_str())
    }
}

unsafe extern "system" fn bottom_volume_hook_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, LLMHF_INJECTED, MSLLHOOKSTRUCT, PostThreadMessageW, WM_MOUSEWHEEL,
    };
    unsafe {
        if code >= 0 && wparam as u32 == WM_MOUSEWHEEL {
            let height = BOTTOM_VOL_HEIGHT.load(Ordering::Relaxed);
            if height > 0 {
                let ms = &*(lparam as *const MSLLHOOKSTRUCT);
                if (ms.flags & LLMHF_INJECTED) == 0 {
                    let mon = MonitorFromPoint(ms.pt, MONITOR_DEFAULTTONEAREST);
                    if !mon.is_null() {
                        let mut mi: MONITORINFO = std::mem::zeroed();
                        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                        if GetMonitorInfoW(mon, &mut mi) != 0
                            && ms.pt.y >= mi.rcMonitor.bottom - height
                            && ms.pt.y < mi.rcMonitor.bottom
                            && !is_bottom_bar_blocked()
                        {
                            let delta = ((ms.mouseData >> 16) as u16) as i16 as i32;
                            let tid = BOTTOM_VOL_THREAD_ID.load(Ordering::Relaxed);
                            if tid != 0 {
                                let _ = PostThreadMessageW(
                                    tid,
                                    WM_BOTTOM_VOL_WHEEL,
                                    delta as isize as usize,
                                    0,
                                );
                            }
                            return 1;
                        }
                    }
                }
            }
        }
        CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
    }
}

/// 把热键字符串解析成 RegisterHotKey 的修饰键 + VK 并注册到消息窗口。
fn register_hotkey_id(hwnd: HWND, id: i32, spec: &str) {
    use crate::hotkey::parse_hotkey;
    let Some(hk) = parse_hotkey(spec) else { return };
    let Some(vk) = hk.vk() else { return };
    let mut mods = 0u32;
    if hk.alt { mods |= MOD_ALT; }
    if hk.ctrl { mods |= MOD_CONTROL; }
    if hk.shift { mods |= MOD_SHIFT; }
    if hk.win { mods |= MOD_WIN; }
    let ok = unsafe { RegisterHotKey(hwnd, id, mods, vk as u32) };
    log::info(format!("全局热键 {}：{}", spec, if ok != 0 { "已注册" } else { "注册失败（可能被占用）" }));
}

/// 同步悬浮球固定状态，供托盘菜单勾选与悬浮球过程拦截拖动使用。
pub fn set_ball_pinned(pinned: bool) {
    BALL_PINNED.store(pinned, Ordering::Relaxed);
}

/// 读取悬浮球当前所在的屏幕坐标（物理像素），窗口尚未创建时返回 None。
pub fn floating_ball_pos() -> Option<(i32, i32)> {
    let hwnd = BALL_HWND.load(Ordering::Relaxed) as HWND;
    if hwnd.is_null() {
        return None;
    }
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return None;
    }
    Some((rect.left, rect.top))
}

fn install_tray(hwnd: HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging::IDI_APPLICATION;
    unsafe {
        let resource = 1usize as *const u16; // MAKEINTRESOURCE(1)
        let icon = LoadImageW(GetModuleHandleW(std::ptr::null()), resource, IMAGE_ICON, 16, 16, LR_DEFAULTCOLOR);
        let icon = if icon.is_null() {
            LoadImageW(std::ptr::null_mut(), IDI_APPLICATION, IMAGE_ICON, 16, 16, LR_DEFAULTCOLOR)
        } else { icon };
        let mut data: NOTIFYICONDATAW = std::mem::zeroed();
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = 1;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = icon as windows_sys::Win32::UI::WindowsAndMessaging::HICON;
        let tip: Vec<u16> = "QuickFile\0".encode_utf16().collect();
        for (i, c) in tip.iter().take(data.szTip.len()).enumerate() { data.szTip[i] = *c; }
        let ok = Shell_NotifyIconW(NIM_ADD, &data);
        log::info(format!("托盘安装：{}", ok != 0));
    }
}

// ---------------- 文件操作 ----------------

pub fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// ShellExecute 打开（目录会用资源管理器打开，文件走系统默认关联）。
/// ShellExecute 会等待 shell 扩展 / 资源管理器响应，慢时可卡数秒；放到后台线程，
/// 免得把 CPUI 的 UI 事件循环整个堵住（点「在资源管理器中打开」导致程序假死）。
pub fn shell_open(path: &str) -> bool {
    let path = path.to_string();
    std::thread::spawn(move || unsafe {
        let p = wide(&path);
        let verb = wide("open");
        ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), p.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL);
    });
    true
}

/// 用指定程序和参数执行命令，异步避免阻塞 UI。
pub fn open_with_args(app_path: &str, args: &str) -> bool {
    let app_path = app_path.trim().replace('/', "\\");
    if app_path.is_empty() { return false; }
    let args = args.to_string();
    std::thread::spawn(move || unsafe {
        let app = wide(&app_path);
        let verb = wide("open");
        let params = wide(&args);
        ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), app.as_ptr(), params.as_ptr(), std::ptr::null(), SW_SHOWNORMAL);
    });
    true
}

/// 用指定程序打开文件（参数自动加双引号），异步避免阻塞 UI。
pub fn open_with_app(app_path: &str, file_path: &str) -> bool {
    let arg = format!("\"{}\"", file_path.replace('/', "\\"));
    open_with_args(app_path, &arg)
}

/// 用 Windows 画图打开图片编辑，异步避免阻塞 UI。
pub fn edit_in_paint(path: &str) -> bool {
    open_with_app("mspaint.exe", path)
}

/// 在指定目录打开系统 PowerShell，异步避免阻塞 UI。
pub fn open_powershell(dir: &str) -> bool {
    let dir = dir.replace('/', "\\");
    std::thread::spawn(move || unsafe {
        let app = wide("powershell.exe");
        let verb = wide("open");
        let cwd = wide(&dir);
        ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), app.as_ptr(), std::ptr::null(), cwd.as_ptr(), SW_SHOWNORMAL);
    });
    true
}

/// 在资源管理器中打开当前程序所在目录。
pub fn open_program_dir() -> bool {
    let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) else {
        return false;
    };
    shell_open(&dir.to_string_lossy())
}

/// 延迟 1 秒后关闭显示器；`lock` 为 true 时先锁屏再息屏。
pub fn turn_off_screen(lock: bool) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(1));
        if lock {
            unsafe extern "system" {
                fn LockWorkStation() -> i32;
            }
            unsafe {
                LockWorkStation();
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        const HWND_BROADCAST: HWND = 0xffff as HWND;
        const WM_SYSCOMMAND: u32 = 0x0112;
        const SC_MONITORPOWER: usize = 0xf170;
        unsafe {
            PostMessageW(HWND_BROADCAST, WM_SYSCOMMAND, SC_MONITORPOWER, 2);
        }
    });
}

/// 打开文件所在目录并选中（资源管理器风格）。同样异步，避免卡 UI。
pub fn open_location(path: &str) -> bool {
    let path = path.replace('/', "\\");
    std::thread::spawn(move || unsafe {
        let explorer = wide("explorer.exe");
        let verb = wide("open");
        let sel = format!("/select,\"{}\"", path);
        let params = wide(&sel);
        ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), explorer.as_ptr(), params.as_ptr(), std::ptr::null(), SW_SHOWNORMAL);
    });
    true
}

fn delete_impl(paths: &[String], allow_undo: bool) -> bool {
    if paths.is_empty() { return false; }
    let mut buf: Vec<u16> = Vec::new();
    for p in paths { buf.extend(wide(&p.replace('/', "\\"))); } // 每个路径后已有 \0
    buf.push(0); // 双 \0 结尾
    unsafe {
        let mut op: SHFILEOPSTRUCTW = std::mem::zeroed();
        op.hwnd = std::ptr::null_mut();
        op.wFunc = FO_DELETE;
        op.pFrom = buf.as_ptr();
        op.fFlags = if allow_undo { FOF_ALLOWUNDO as u16 } else { 0 };
        SHFileOperationW(&mut op) == 0 && op.fAnyOperationsAborted == 0
    }
}

/// 删除到回收站（FOF_ALLOWUNDO），支持多选。
pub fn recycle(paths: &[String]) -> bool {
    delete_impl(paths, true)
}

/// 彻底删除（不进回收站），保留系统自带删除确认弹窗。
pub fn delete_permanently(paths: &[String]) -> bool {
    delete_impl(paths, false)
}

fn set_files_clipboard(paths: &[String], cut: bool) -> bool {
    if paths.is_empty() { return false; }
    unsafe {
        // DROPFILES: pFiles(4) + POINT{x,y}(8) + fNC(4) + fWide(4) = 20 字节。
        let header = std::mem::size_of::<windows_sys::Win32::UI::Shell::DROPFILES>();
        let wide_bytes: Vec<u16> = paths.iter().flat_map(|p| wide(&p.replace('/', "\\"))).collect();
        let mut bytes: Vec<u8> = Vec::with_capacity(header + wide_bytes.len() * 2 + 2);
        bytes.extend_from_slice(&(header as u32).to_le_bytes()); // pFiles
        bytes.extend_from_slice(&0u32.to_le_bytes());            // pt.x
        bytes.extend_from_slice(&0u32.to_le_bytes());            // pt.y
        bytes.extend_from_slice(&0u32.to_le_bytes());            // fNC
        bytes.extend_from_slice(&1u32.to_le_bytes());            // fWide = TRUE
        for &w in &wide_bytes {
            bytes.extend_from_slice(&w.to_le_bytes());
        }
        bytes.extend_from_slice(&[0, 0]); // 双 \0 结尾

        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if h.is_null() { return false; }
        let ptr = GlobalLock(h) as *mut u8;
        if ptr.is_null() {
            GlobalFree(h);
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        GlobalUnlock(h);

        // Preferred DropEffect 告诉资源管理器/本程序这是复制还是剪切（粘贴时移动）。
        let effect_fmt = RegisterClipboardFormatW(wide("Preferred DropEffect").as_ptr());
        let effect_h = if effect_fmt != 0 { GlobalAlloc(GMEM_MOVEABLE, 4) } else { std::ptr::null_mut() };
        if effect_h.is_null() {
            GlobalFree(h);
            return false;
        }
        let effect_ptr = GlobalLock(effect_h) as *mut u32;
        if effect_ptr.is_null() {
            GlobalFree(h);
            GlobalFree(effect_h);
            return false;
        }
        *effect_ptr = if cut { DROPEFFECT_MOVE } else { DROPEFFECT_COPY };
        GlobalUnlock(effect_h);

        if OpenClipboard(std::ptr::null_mut()) == 0 {
            GlobalFree(h);
            GlobalFree(effect_h);
            return false;
        }
        EmptyClipboard();
        let ret_files = SetClipboardData(CF_HDROP as u32, h);
        let ret_effect = SetClipboardData(effect_fmt, effect_h);
        CloseClipboard();
        if ret_files.is_null() { GlobalFree(h); }
        if ret_effect.is_null() { GlobalFree(effect_h); }
        !ret_files.is_null() && !ret_effect.is_null()
    }
}

/// 把文件路径列表写到剪贴板为 CF_HDROP（资源管理器 Ctrl+C 的格式，可以粘贴到别处）。
pub fn copy_files(paths: &[String]) -> bool {
    set_files_clipboard(paths, false)
}

/// 剪切文件到剪贴板：CF_HDROP + Preferred DropEffect=MOVE。
pub fn cut_files(paths: &[String]) -> bool {
    set_files_clipboard(paths, true)
}

/// 清空剪贴板（剪切粘贴移动完成后与资源管理器一致）。
pub fn clear_clipboard() {
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) != 0 {
            EmptyClipboard();
            CloseClipboard();
        }
    }
}

/// 打开剪贴板（远程桌面/UU远程等工具可能短暂占用剪贴板，简单重试几次避免瞬时失败）。
fn open_clipboard_retry(hwnd: HWND) -> bool {
    for i in 0..5 {
        if unsafe { OpenClipboard(hwnd) } != 0 {
            return true;
        }
        if i < 4 {
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    }
    false
}

/// 从剪贴板读取 CF_HDROP 文件列表及是否为剪切（资源管理器 Ctrl+C/X 后可在面板里 Ctrl+V 粘贴）。
pub fn clipboard_files() -> (Vec<String>, bool) {
    let mut out = Vec::new();
    let mut cut = false;
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP as u32) == 0 {
            return (out, cut);
        }
        if !open_clipboard_retry(std::ptr::null_mut()) {
            return (out, cut);
        }
        let effect_fmt = RegisterClipboardFormatW(wide("Preferred DropEffect").as_ptr());
        if effect_fmt != 0 && IsClipboardFormatAvailable(effect_fmt) != 0 {
            let h = GetClipboardData(effect_fmt);
            if !h.is_null() {
                let ptr = GlobalLock(h) as *const u8;
                let size = windows_sys::Win32::System::Memory::GlobalSize(h);
                if !ptr.is_null() && size >= 4 {
                    let effect = u32::from_le_bytes(std::slice::from_raw_parts(ptr, 4).try_into().unwrap_or([0; 4]));
                    cut = effect & DROPEFFECT_MOVE != 0;
                }
                if !ptr.is_null() {
                    GlobalUnlock(h);
                }
            }
        }
        let hdrop = GetClipboardData(CF_HDROP as u32) as HDROP;
        if !hdrop.is_null() {
            let count = DragQueryFileW(hdrop, u32::MAX, std::ptr::null_mut(), 0);
            for idx in 0..count {
                let len = DragQueryFileW(hdrop, idx, std::ptr::null_mut(), 0);
                if len == 0 { continue; }
                let mut buf = vec![0u16; (len as usize) + 1];
                let got = DragQueryFileW(hdrop, idx, buf.as_mut_ptr(), buf.len() as u32);
                if got > 0 {
                    out.push(String::from_utf16_lossy(&buf[..got as usize]));
                }
            }
        }
        CloseClipboard();
    }
    (out, cut)
}

/// 远程桌面（RDP）/ UU远程 / 压缩包等通过 FileGroupDescriptorW + FileContents 提供的虚拟文件描述。
#[derive(Debug, Clone)]
pub struct VirtualFileDesc {
    pub index: i32,
    pub rel_path: std::path::PathBuf,
    pub is_dir: bool,
    pub size: Option<u64>,
}

const FD_ATTRIBUTES: u32 = 0x0000_0004;
const FD_FILESIZE: u32 = 0x0000_0040;
const FILE_ATTRIBUTE_DIRECTORY_FLAG: u32 = 0x0000_0010;
const DVASPECT_CONTENT: u32 = 1;
const TYMED_HGLOBAL: u32 = 1;
const TYMED_ISTREAM: u32 = 4;
const S_FALSE_HR: HRESULT = 1;

#[repr(C)]
struct FormatEtc {
    cf_format: u16,
    ptd: *mut core::ffi::c_void,
    dw_aspect: u32,
    lindex: i32,
    tymed: u32,
}

#[repr(C)]
struct StgMedium {
    tymed: u32,
    u: *mut core::ffi::c_void,
    punk_for_release: *mut core::ffi::c_void,
}

#[repr(C)]
struct FileDescriptorW {
    dw_flags: u32,
    clsid: GUID,
    sizel: [i32; 2],
    pointl: [i32; 2],
    dw_file_attributes: u32,
    ft_creation_time: [u32; 2],
    ft_last_access_time: [u32; 2],
    ft_last_write_time: [u32; 2],
    n_file_size_high: u32,
    n_file_size_low: u32,
    c_file_name: [u16; 260],
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn OleGetClipboard(pp_data_obj: *mut *mut core::ffi::c_void) -> HRESULT;
    fn ReleaseStgMedium(pmedium: *mut StgMedium);
    fn OleUninitialize();
}

struct OleGuard(bool);
impl OleGuard {
    fn init() -> Self {
        let hr = unsafe { OleInitialize(std::ptr::null()) };
        Self(hr == S_OK || hr == S_FALSE_HR)
    }
}
impl Drop for OleGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { OleUninitialize(); }
        }
    }
}

fn sanitize_virtual_rel_path(raw: &str) -> Option<std::path::PathBuf> {
    let mut clean = std::path::PathBuf::new();
    for part in raw.split(['\\', '/']) {
        if part.is_empty() || part == "." || part == ".." {
            continue;
        }
        // 跳过带盘符前缀的异常片段（如 "C:"）
        if part.len() == 2 && part.as_bytes()[1] == b':' && part.as_bytes()[0].is_ascii_alphabetic() {
            continue;
        }
        clean.push(part);
    }
    if clean.as_os_str().is_empty() { None } else { Some(clean) }
}

unsafe fn ole_get_clipboard_retry() -> Result<*mut core::ffi::c_void, HRESULT> {
    let mut last_hr = -1i32;
    for i in 0..3 {
        let mut obj: *mut core::ffi::c_void = std::ptr::null_mut();
        let hr = unsafe { OleGetClipboard(&mut obj) };
        if hr == S_OK && !obj.is_null() {
            return Ok(obj);
        }
        last_hr = hr;
        if i < 2 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    Err(last_hr)
}

unsafe fn ole_get_data(
    data_obj: *mut core::ffi::c_void,
    cf_format: u32,
    lindex: i32,
    tymed: u32,
) -> Result<StgMedium, HRESULT> {
    type GetDataFn = unsafe extern "system" fn(
        *mut core::ffi::c_void,
        *const FormatEtc,
        *mut StgMedium,
    ) -> HRESULT;
    unsafe {
        let vtbl = *(data_obj as *const *const *const core::ffi::c_void);
        let get_data: GetDataFn = std::mem::transmute(*vtbl.add(3));
        let fmt = FormatEtc {
            cf_format: cf_format as u16,
            ptd: std::ptr::null_mut(),
            dw_aspect: DVASPECT_CONTENT,
            lindex,
            tymed,
        };
        let mut medium = StgMedium {
            tymed: 0,
            u: std::ptr::null_mut(),
            punk_for_release: std::ptr::null_mut(),
        };
        let hr = get_data(data_obj, &fmt, &mut medium);
        if hr == S_OK { Ok(medium) } else { Err(hr) }
    }
}

unsafe fn read_file_group_descriptor_w(
    data_obj: *mut core::ffi::c_void,
    fmt_fgdw: u32,
) -> Result<Vec<VirtualFileDesc>, String> {
    unsafe {
        let mut medium = ole_get_data(data_obj, fmt_fgdw, -1, TYMED_HGLOBAL)
            .map_err(|hr| format!("读取虚拟文件列表失败: 0x{:08x}", hr as u32))?;
        if medium.tymed != TYMED_HGLOBAL || medium.u.is_null() {
            ReleaseStgMedium(&mut medium);
            return Err("虚拟文件列表格式不受支持".into());
        }
        let ptr = GlobalLock(medium.u) as *const u8;
        let total_size = windows_sys::Win32::System::Memory::GlobalSize(medium.u);
        let mut out = Vec::new();
        if !ptr.is_null() && total_size >= 4 {
            let count = u32::from_le_bytes(std::slice::from_raw_parts(ptr, 4).try_into().unwrap_or([0; 4])) as usize;
            let stride = std::mem::size_of::<FileDescriptorW>();
            let max_items = (total_size - 4) / stride;
            let n = count.min(max_items);
            out.reserve(n);
            for i in 0..n {
                let fd: FileDescriptorW = std::ptr::read_unaligned(ptr.add(4 + i * stride) as *const FileDescriptorW);
                let name_len = fd.c_file_name.iter().position(|&c| c == 0).unwrap_or(fd.c_file_name.len());
                let raw_name = String::from_utf16_lossy(&fd.c_file_name[..name_len]);
                let Some(rel_path) = sanitize_virtual_rel_path(&raw_name) else {
                    continue;
                };
                let is_dir = (fd.dw_flags & FD_ATTRIBUTES != 0)
                    && (fd.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY_FLAG != 0);
                let size = (fd.dw_flags & FD_FILESIZE != 0)
                    .then(|| ((fd.n_file_size_high as u64) << 32) | (fd.n_file_size_low as u64));
                out.push(VirtualFileDesc { index: i as i32, rel_path, is_dir, size });
            }
        }
        if !ptr.is_null() {
            GlobalUnlock(medium.u);
        }
        ReleaseStgMedium(&mut medium);
        Ok(out)
    }
}

/// 读取剪贴板中的虚拟文件元数据（FileGroupDescriptorW），不立即拉取文件内容。
pub fn clipboard_virtual_files() -> Result<Option<Vec<VirtualFileDesc>>, String> {
    unsafe {
        let fmt_fgdw = RegisterClipboardFormatW(wide("FileGroupDescriptorW").as_ptr());
        if fmt_fgdw == 0 || IsClipboardFormatAvailable(fmt_fgdw) == 0 {
            return Ok(None);
        }
        let _ole = OleGuard::init();
        let data_obj = ole_get_clipboard_retry()
            .map_err(|hr| format!("访问剪贴板失败: 0x{:08x}", hr as u32))?;
        let res = read_file_group_descriptor_w(data_obj, fmt_fgdw);
        release_com(data_obj);
        match res {
            Ok(list) if list.is_empty() => Ok(None),
            Ok(list) => Ok(Some(list)),
            Err(e) => Err(e),
        }
    }
}

fn unique_virtual_top_name(into: &Path, name: &std::ffi::OsStr, is_dir: bool) -> std::ffi::OsString {
    if !into.join(name).exists() {
        return name.to_os_string();
    }
    let p = Path::new(name);
    let (stem, ext) = if is_dir {
        (p.to_string_lossy().into_owned(), String::new())
    } else {
        (
            p.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
            p.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default(),
        )
    };
    let mut i = 2usize;
    loop {
        let candidate = if ext.is_empty() {
            format!("{stem} ({i})")
        } else {
            format!("{stem} ({i}).{ext}")
        };
        if !into.join(&candidate).exists() {
            return candidate.into();
        }
        i += 1;
    }
}

/// 在独立 STA 线程中调用：通过 OleGetClipboard + FileContents 流式写出远程/虚拟文件并回调实时速度。
pub fn paste_virtual_files_from_clipboard(
    descs: &[VirtualFileDesc],
    into: &Path,
    overwrite: bool,
    mut on_progress: impl FnMut(&str, u64, u64, u64),
) -> Result<(usize, u64, f64), String> {
    use std::collections::{HashMap, HashSet};
    use std::io::Write;
    use std::time::Instant;

    let _ole = OleGuard::init();
    let data_obj = unsafe { ole_get_clipboard_retry() }
        .map_err(|hr| format!("访问剪贴板失败: 0x{:08x}", hr as u32))?;
    let fmt_fgdw = unsafe { RegisterClipboardFormatW(wide("FileGroupDescriptorW").as_ptr()) };
    let fmt_contents = unsafe { RegisterClipboardFormatW(wide("FileContents").as_ptr()) };
    if fmt_contents == 0 {
        unsafe { release_com(data_obj); }
        return Err("无法注册 FileContents 格式".into());
    }
    // 触发延迟渲染提供方初始化当前 IDataObject 的虚拟文件快照。
    if fmt_fgdw != 0 {
        if let Ok(mut m) = unsafe { ole_get_data(data_obj, fmt_fgdw, -1, TYMED_HGLOBAL) } {
            unsafe { ReleaseStgMedium(&mut m); }
        }
    }

    let total_bytes = if descs.iter().filter(|d| !d.is_dir).all(|d| d.size.is_some()) {
        descs.iter().filter(|d| !d.is_dir).filter_map(|d| d.size).sum()
    } else {
        0
    };

    let mut top_is_dir: HashMap<std::ffi::OsString, bool> = HashMap::new();
    for d in descs {
        let mut comps = d.rel_path.components();
        if let Some(first) = comps.next() {
            let is_top_dir = d.is_dir || comps.next().is_some();
            let entry = top_is_dir.entry(first.as_os_str().to_os_string()).or_insert(false);
            *entry |= is_top_dir;
        }
    }
    let mut top_map: HashMap<std::ffi::OsString, std::ffi::OsString> = HashMap::new();
    for (top, is_dir) in top_is_dir {
        let mapped = if overwrite {
            top.clone()
        } else {
            unique_virtual_top_name(into, &top, is_dir)
        };
        top_map.insert(top, mapped);
    }

    let started = Instant::now();
    let mut last_tick = started;
    let mut last_bytes = 0u64;
    let mut done_bytes = 0u64;
    let mut speed_bps = 0u64;
    let mut ok_tops: HashSet<std::ffi::OsString> = HashSet::new();
    let mut last_err: Option<String> = None;
    let mut buf = vec![0u8; 128 * 1024];

    for desc in descs {
        let mut comps = desc.rel_path.components();
        let Some(first) = comps.next() else { continue };
        let top_orig = first.as_os_str().to_os_string();
        let mapped_top = top_map.get(&top_orig).cloned().unwrap_or_else(|| top_orig.clone());
        let mut dest = into.join(&mapped_top);
        for c in comps {
            dest.push(c.as_os_str());
        }

        if desc.is_dir {
            match std::fs::create_dir_all(&dest) {
                Ok(()) => { ok_tops.insert(top_orig); }
                Err(e) => { last_err = Some(e.to_string()); }
            }
            continue;
        }

        let display_name = dest.file_name().unwrap_or_default().to_string_lossy().into_owned();
        on_progress(&display_name, done_bytes, total_bytes, speed_bps);

        if let Some(parent) = dest.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                last_err = Some(e.to_string());
                continue;
            }
        }

        let write_res: Result<(), String> = (|| {
            // 优先 TYMED_ISTREAM，流式读取大文件避免整文件占内存；不支持时回退 TYMED_HGLOBAL。
            let stream_res = unsafe { ole_get_data(data_obj, fmt_contents, desc.index, TYMED_ISTREAM) };
            match stream_res {
                Ok(mut medium) if medium.tymed == TYMED_ISTREAM && !medium.u.is_null() => {
                    let res = (|| {
                        let mut file = std::fs::File::create(&dest).map_err(|e| e.to_string())?;
                        type ReadFn = unsafe extern "system" fn(
                            *mut core::ffi::c_void,
                            *mut core::ffi::c_void,
                            u32,
                            *mut u32,
                        ) -> HRESULT;
                        let vtbl = unsafe { *(medium.u as *const *const *const core::ffi::c_void) };
                        let read_fn: ReadFn = unsafe { std::mem::transmute(*vtbl.add(3)) };
                        loop {
                            let mut got: u32 = 0;
                            let hr = unsafe { read_fn(medium.u, buf.as_mut_ptr() as *mut core::ffi::c_void, buf.len() as u32, &mut got) };
                            if hr < 0 {
                                return Err(format!("读取远程文件失败: 0x{:08x}", hr as u32));
                            }
                            if got > 0 {
                                file.write_all(&buf[..got as usize]).map_err(|e| e.to_string())?;
                                done_bytes += got as u64;
                                let dt = last_tick.elapsed().as_secs_f64();
                                if dt >= 0.18 {
                                    speed_bps = ((done_bytes - last_bytes) as f64 / dt) as u64;
                                    last_tick = Instant::now();
                                    last_bytes = done_bytes;
                                    on_progress(&display_name, done_bytes, total_bytes, speed_bps);
                                }
                            }
                            if hr == S_FALSE_HR || got == 0 {
                                break;
                            }
                        }
                        Ok(())
                    })();
                    unsafe { ReleaseStgMedium(&mut medium); }
                    return res;
                }
                Ok(mut medium) => {
                    unsafe { ReleaseStgMedium(&mut medium); }
                }
                Err(_) => {}
            }

            let mut medium = unsafe { ole_get_data(data_obj, fmt_contents, desc.index, TYMED_HGLOBAL) }
                .map_err(|hr| format!("获取远程文件内容失败: 0x{:08x}", hr as u32))?;
            if medium.tymed != TYMED_HGLOBAL || medium.u.is_null() {
                unsafe { ReleaseStgMedium(&mut medium); }
                return Err("远程文件内容格式不受支持".into());
            }
            let res = (|| {
                let mut file = std::fs::File::create(&dest).map_err(|e| e.to_string())?;
                let ptr = unsafe { GlobalLock(medium.u) } as *const u8;
                let gsize = unsafe { windows_sys::Win32::System::Memory::GlobalSize(medium.u) };
                if !ptr.is_null() {
                    let len = desc
                        .size
                        .filter(|&s| s <= gsize as u64)
                        .map(|s| s as usize)
                        .unwrap_or(gsize);
                    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
                    for chunk in slice.chunks(128 * 1024) {
                        file.write_all(chunk).map_err(|e| e.to_string())?;
                        done_bytes += chunk.len() as u64;
                        let dt = last_tick.elapsed().as_secs_f64();
                        if dt >= 0.18 {
                            speed_bps = ((done_bytes - last_bytes) as f64 / dt) as u64;
                            last_tick = Instant::now();
                            last_bytes = done_bytes;
                            on_progress(&display_name, done_bytes, total_bytes, speed_bps);
                        }
                    }
                    unsafe { GlobalUnlock(medium.u); }
                }
                Ok(())
            })();
            unsafe { ReleaseStgMedium(&mut medium); }
            res
        })();

        match write_res {
            Ok(()) => { ok_tops.insert(top_orig); }
            Err(e) => {
                let _ = std::fs::remove_file(&dest);
                last_err = Some(e);
            }
        }
    }

    unsafe { release_com(data_obj); }
    let elapsed = started.elapsed().as_secs_f64();
    if ok_tops.is_empty() {
        return Err(last_err.unwrap_or_else(|| "未能粘贴任何远程文件".into()));
    }
    Ok((ok_tops.len(), done_bytes, elapsed))
}

/// 生成不重名的截图文件名（`截图_YYYYMMDD_HHMMSS.png`，同秒冲突时追加 `_1`、`_2`...）。
fn next_clipboard_image_name(dir: &Path) -> (String, std::path::PathBuf) {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut st) };
    let stem = format!(
        "截图_{:04}{:02}{:02}_{:02}{:02}{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    );
    let mut idx = 0u32;
    loop {
        let name = if idx == 0 { format!("{stem}.png") } else { format!("{stem}_{idx}.png") };
        let path = dir.join(&name);
        if !path.exists() {
            return (name, path);
        }
        idx += 1;
    }
}

/// 读取剪贴板指定格式的原始字节（拷贝到 Vec 后立即解锁并关闭剪贴板）。
fn read_clipboard_bytes(fmt: u32) -> Option<Vec<u8>> {
    unsafe {
        if IsClipboardFormatAvailable(fmt) == 0 {
            return None;
        }
        if !open_clipboard_retry(std::ptr::null_mut()) {
            return None;
        }
        let mut out = None;
        let h = GetClipboardData(fmt);
        if !h.is_null() {
            let ptr = GlobalLock(h) as *const u8;
            let size = windows_sys::Win32::System::Memory::GlobalSize(h);
            if !ptr.is_null() && size > 0 {
                out = Some(std::slice::from_raw_parts(ptr, size).to_vec());
            }
            if !ptr.is_null() {
                GlobalUnlock(h);
            }
        }
        CloseClipboard();
        out
    }
}

/// 将 top-down 32bpp BGRA 像素缓冲区通过系统自带 `gdiplus.dll` 保存为压缩 PNG。
fn save_bgra_png_gdiplus(w: u32, h: u32, bgra: &[u8], dest: &Path) -> Result<(), String> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    #[repr(C)]
    struct GdiplusStartupInput {
        version: u32,
        debug_event_callback: *const c_void,
        suppress_background_thread: i32,
        suppress_external_codecs: i32,
    }

    type FnStartup = unsafe extern "system" fn(*mut usize, *const GdiplusStartupInput, *mut c_void) -> i32;
    type FnShutdown = unsafe extern "system" fn(usize);
    type FnCreateBitmap = unsafe extern "system" fn(i32, i32, i32, i32, *const u8, *mut *mut c_void) -> i32;
    type FnSaveFile = unsafe extern "system" fn(*mut c_void, *const u16, *const GUID, *const c_void) -> i32;
    type FnDispose = unsafe extern "system" fn(*mut c_void) -> i32;

    const PIXEL_FORMAT_32BPP_ARGB: i32 = 0x26200A;
    const PNG_CLSID: GUID = GUID {
        data1: 0x557cf406,
        data2: 0x1a04,
        data3: 0x11d3,
        data4: [0x9a, 0x73, 0x00, 0x00, 0xf8, 0x1e, 0xf3, 0x2e],
    };

    unsafe {
        let dll = LoadLibraryW(wide("gdiplus.dll").as_ptr());
        if dll.is_null() {
            return Err("无法加载 gdiplus.dll".into());
        }
        let load_fn = |name: &[u8]| -> Option<*const c_void> {
            let p = GetProcAddress(dll, name.as_ptr());
            p.map(|f| f as *const c_void)
        };
        let (Some(p_start), Some(p_stop), Some(p_create), Some(p_save), Some(p_dispose)) = (
            load_fn(b"GdiplusStartup\0"),
            load_fn(b"GdiplusShutdown\0"),
            load_fn(b"GdipCreateBitmapFromScan0\0"),
            load_fn(b"GdipSaveImageToFile\0"),
            load_fn(b"GdipDisposeImage\0"),
        ) else {
            FreeLibrary(dll);
            return Err("gdiplus.dll 缺少导出函数".into());
        };

        let startup: FnStartup = std::mem::transmute(p_start);
        let shutdown: FnShutdown = std::mem::transmute(p_stop);
        let create_bitmap: FnCreateBitmap = std::mem::transmute(p_create);
        let save_file: FnSaveFile = std::mem::transmute(p_save);
        let dispose: FnDispose = std::mem::transmute(p_dispose);

        let mut token = 0usize;
        let input = GdiplusStartupInput {
            version: 1,
            debug_event_callback: std::ptr::null(),
            suppress_background_thread: 0,
            suppress_external_codecs: 0,
        };
        if startup(&mut token, &input, std::ptr::null_mut()) != 0 {
            FreeLibrary(dll);
            return Err("GdiplusStartup 失败".into());
        }

        let mut bmp: *mut c_void = std::ptr::null_mut();
        let stride = (w * 4) as i32;
        let st1 = create_bitmap(w as i32, h as i32, stride, PIXEL_FORMAT_32BPP_ARGB, bgra.as_ptr(), &mut bmp);
        let res = if st1 == 0 && !bmp.is_null() {
            let wpath = wide(&dest.to_string_lossy());
            let st2 = save_file(bmp, wpath.as_ptr(), &PNG_CLSID, std::ptr::null());
            dispose(bmp);
            if st2 == 0 { Ok(()) } else { Err(format!("GdipSaveImageToFile 失败 ({st2})")) }
        } else {
            Err(format!("GdipCreateBitmapFromScan0 失败 ({st1})"))
        };

        shutdown(token);
        FreeLibrary(dll);
        res
    }
}

/// 把剪贴板里的 DIB/DIBV5 字节解码为 top-down 32bpp BGRA 像素缓冲区。
fn decode_dib_to_bgra(dib: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    use windows_sys::Win32::Graphics::Gdi::{
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CBM_INIT, CreateDIBitmap, DIB_RGB_COLORS,
        DeleteObject, GetDC, GetDIBits, ReleaseDC,
    };
    const BI_BITFIELDS: u32 = 3;

    if dib.len() < std::mem::size_of::<BITMAPINFOHEADER>() {
        return None;
    }
    let bi_size = u32::from_le_bytes(dib[0..4].try_into().ok()?) as usize;
    if bi_size < 40 || bi_size > dib.len() {
        return None;
    }
    let width = i32::from_le_bytes(dib[4..8].try_into().ok()?);
    let height = i32::from_le_bytes(dib[8..12].try_into().ok()?);
    let bit_count = u16::from_le_bytes(dib[14..16].try_into().ok()?);
    let compression = u32::from_le_bytes(dib[16..20].try_into().ok()?);
    let clr_used = u32::from_le_bytes(dib[32..36].try_into().ok()?) as usize;

    let w = width.unsigned_abs();
    let h = height.unsigned_abs();
    if w == 0 || h == 0 || w > 16384 || h > 16384 {
        return None;
    }

    let palette_bytes = if clr_used > 0 {
        clr_used * 4
    } else if bit_count <= 8 {
        (1usize << bit_count) * 4
    } else if bi_size == 40 && compression == BI_BITFIELDS {
        12
    } else {
        0
    };
    let bits_offset = bi_size.checked_add(palette_bytes)?;
    if bits_offset >= dib.len() {
        return None;
    }

    let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
    unsafe {
        let hdc = GetDC(std::ptr::null_mut());
        if hdc.is_null() {
            return None;
        }
        let hbmp = CreateDIBitmap(
            hdc,
            dib.as_ptr() as *const BITMAPINFOHEADER,
            CBM_INIT as u32,
            dib.as_ptr().add(bits_offset) as *const _,
            dib.as_ptr() as *const BITMAPINFO,
            DIB_RGB_COLORS,
        );
        let ok = if !hbmp.is_null() {
            let mut dst_bmi: BITMAPINFO = std::mem::zeroed();
            dst_bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            dst_bmi.bmiHeader.biWidth = w as i32;
            dst_bmi.bmiHeader.biHeight = -(h as i32); // negative = top-down
            dst_bmi.bmiHeader.biPlanes = 1;
            dst_bmi.bmiHeader.biBitCount = 32;
            dst_bmi.bmiHeader.biCompression = BI_RGB;
            let got = GetDIBits(
                hdc,
                hbmp,
                0,
                h,
                out.as_mut_ptr() as *mut _,
                &mut dst_bmi,
                DIB_RGB_COLORS,
            );
            DeleteObject(hbmp);
            got != 0
        } else {
            false
        };
        ReleaseDC(std::ptr::null_mut(), hdc);
        if !ok {
            return None;
        }
    }

    // 24 位图或某些浏览器写入的 32 位图 alpha 全为 0，若直接按 ARGB 保存会变成全透明。
    if bit_count < 32 || out.chunks_exact(4).all(|px| px[3] == 0) {
        for px in out.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
    Some((w, h, out))
}

/// 从剪贴板读取截图软件/浏览器复制的图片并保存为 PNG 到指定目录。
/// 优先使用原生 `"PNG"` 格式（保留透明通道与无损原图），其次回退到 `CF_DIBV5` / `CF_DIB`。
pub fn clipboard_save_image(dir: &Path) -> Result<Option<String>, String> {
    use windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW;
    const CF_DIB: u32 = 8;
    const CF_DIBV5: u32 = 17;

    let (name, dest) = next_clipboard_image_name(dir);

    let fmt_png = unsafe { RegisterClipboardFormatW(wide("PNG").as_ptr()) };
    if fmt_png != 0 {
        if let Some(png_bytes) = read_clipboard_bytes(fmt_png) {
            if png_bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                std::fs::write(&dest, &png_bytes).map_err(|e| e.to_string())?;
                return Ok(Some(name));
            }
        }
    }

    let dib = read_clipboard_bytes(CF_DIBV5)
        .or_else(|| read_clipboard_bytes(CF_DIB));
    let Some(dib_bytes) = dib else {
        return Ok(None);
    };
    let Some((w, h, bgra)) = decode_dib_to_bgra(&dib_bytes) else {
        return Err("无法解析剪贴板图片格式".into());
    };
    save_bgra_png_gdiplus(w, h, &bgra, &dest)?;
    Ok(Some(name))
}

/// 使用系统自带 `bcrypt.dll`（硬件加速 SHA-NI）流式计算文件 SHA256，返回 64 位小写十六进制字符串。
pub fn file_sha256(path: &Path) -> Result<String, String> {
    use std::ffi::c_void;
    use std::io::Read;
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    type FnOpenAlg = unsafe extern "system" fn(*mut *mut c_void, *const u16, *const u16, u32) -> i32;
    type FnCloseAlg = unsafe extern "system" fn(*mut c_void, u32) -> i32;
    type FnGetProp = unsafe extern "system" fn(*mut c_void, *const u16, *mut u8, u32, *mut u32, u32) -> i32;
    type FnCreateHash = unsafe extern "system" fn(*mut c_void, *mut *mut c_void, *mut u8, u32, *mut u8, u32, u32) -> i32;
    type FnHashData = unsafe extern "system" fn(*mut c_void, *const u8, u32, u32) -> i32;
    type FnFinishHash = unsafe extern "system" fn(*mut c_void, *mut u8, u32, u32) -> i32;
    type FnDestroyHash = unsafe extern "system" fn(*mut c_void) -> i32;

    let mut file = std::fs::File::open(path).map_err(|e| format!("打开文件失败: {e}"))?;

    unsafe {
        let dll = LoadLibraryW(wide("bcrypt.dll").as_ptr());
        if dll.is_null() {
            return Err("无法加载 bcrypt.dll".into());
        }
        let load_fn = |name: &[u8]| -> Option<*const c_void> {
            GetProcAddress(dll, name.as_ptr()).map(|f| f as *const c_void)
        };
        let (
            Some(p_open),
            Some(p_close),
            Some(p_prop),
            Some(p_create),
            Some(p_data),
            Some(p_finish),
            Some(p_destroy),
        ) = (
            load_fn(b"BCryptOpenAlgorithmProvider\0"),
            load_fn(b"BCryptCloseAlgorithmProvider\0"),
            load_fn(b"BCryptGetProperty\0"),
            load_fn(b"BCryptCreateHash\0"),
            load_fn(b"BCryptHashData\0"),
            load_fn(b"BCryptFinishHash\0"),
            load_fn(b"BCryptDestroyHash\0"),
        ) else {
            FreeLibrary(dll);
            return Err("bcrypt.dll 缺少导出函数".into());
        };

        let open_alg: FnOpenAlg = std::mem::transmute(p_open);
        let close_alg: FnCloseAlg = std::mem::transmute(p_close);
        let get_prop: FnGetProp = std::mem::transmute(p_prop);
        let create_hash: FnCreateHash = std::mem::transmute(p_create);
        let hash_data: FnHashData = std::mem::transmute(p_data);
        let finish_hash: FnFinishHash = std::mem::transmute(p_finish);
        let destroy_hash: FnDestroyHash = std::mem::transmute(p_destroy);

        let mut alg: *mut c_void = std::ptr::null_mut();
        let st = open_alg(&mut alg, wide("SHA256").as_ptr(), std::ptr::null(), 0);
        if st != 0 || alg.is_null() {
            FreeLibrary(dll);
            return Err(format!("初始化 SHA256 算法失败 (0x{st:08x})"));
        }

        let mut obj_len: u32 = 0;
        let mut got: u32 = 0;
        let st_prop = get_prop(
            alg,
            wide("ObjectLength").as_ptr(),
            (&mut obj_len as *mut u32) as *mut u8,
            4,
            &mut got,
            0,
        );
        if st_prop != 0 || obj_len == 0 {
            close_alg(alg, 0);
            FreeLibrary(dll);
            return Err(format!("获取哈希对象长度失败 (0x{st_prop:08x})"));
        }

        let mut hash_obj = vec![0u8; obj_len as usize];
        let mut hhash: *mut c_void = std::ptr::null_mut();
        let st_create = create_hash(
            alg,
            &mut hhash,
            hash_obj.as_mut_ptr(),
            obj_len,
            std::ptr::null_mut(),
            0,
            0,
        );
        if st_create != 0 || hhash.is_null() {
            close_alg(alg, 0);
            FreeLibrary(dll);
            return Err(format!("创建哈希句柄失败 (0x{st_create:08x})"));
        }

        let mut buf = vec![0u8; 1024 * 1024];
        let mut io_err: Option<String> = None;
        loop {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let st_d = hash_data(hhash, buf.as_ptr(), n as u32, 0);
                    if st_d != 0 {
                        io_err = Some(format!("计算哈希失败 (0x{st_d:08x})"));
                        break;
                    }
                }
                Err(e) => {
                    io_err = Some(format!("读取文件失败: {e}"));
                    break;
                }
            }
        }

        let mut digest = [0u8; 32];
        let res = if let Some(err) = io_err {
            Err(err)
        } else {
            let st_f = finish_hash(hhash, digest.as_mut_ptr(), 32, 0);
            if st_f == 0 {
                let mut hex = String::with_capacity(64);
                for b in digest {
                    use std::fmt::Write;
                    let _ = write!(&mut hex, "{b:02x}");
                }
                Ok(hex)
            } else {
                Err(format!("完成哈希失败 (0x{st_f:08x})"))
            }
        };

        destroy_hash(hhash);
        close_alg(alg, 0);
        FreeLibrary(dll);
        res
    }
}

/// 系统总 CPU 占用率与内存占用率采样器（基于 `GetSystemTimes` 与 `GlobalMemoryStatusEx`）。
pub struct SysStatsSampler {
    prev_idle: u64,
    prev_kernel: u64,
    prev_user: u64,
    last_cpu: u8,
}

impl SysStatsSampler {
    pub fn new() -> Self {
        let (idle, kernel, user) = Self::read_times();
        Self {
            prev_idle: idle,
            prev_kernel: kernel,
            prev_user: user,
            last_cpu: 0,
        }
    }

    fn read_times() -> (u64, u64, u64) {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::GetSystemTimes;
        let to_u64 = |ft: FILETIME| ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
        let mut idle = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let mut kernel = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let mut user = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        unsafe {
            if GetSystemTimes(&mut idle, &mut kernel, &mut user) != 0 {
                return (to_u64(idle), to_u64(kernel), to_u64(user));
            }
        }
        (0, 0, 0)
    }

    pub fn sample(&mut self) -> (u8, u8) {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

        let (idle, kernel, user) = Self::read_times();
        let d_idle = idle.saturating_sub(self.prev_idle);
        let d_kernel = kernel.saturating_sub(self.prev_kernel);
        let d_user = user.saturating_sub(self.prev_user);
        let total = d_kernel.saturating_add(d_user);
        if total > 0 {
            let busy = total.saturating_sub(d_idle);
            self.last_cpu = ((busy * 100) / total).min(100) as u8;
            self.prev_idle = idle;
            self.prev_kernel = kernel;
            self.prev_user = user;
        }

        let mut mem: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        mem.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        let mem_pct = unsafe {
            if GlobalMemoryStatusEx(&mut mem) != 0 {
                mem.dwMemoryLoad.min(100) as u8
            } else {
                0
            }
        };
        (self.last_cpu, mem_pct)
    }
}

/// 全局共享的系统 CPU 与内存采样缓存（2 秒内复用同一次采样结果，保证各处显示一致且只采样一次）。
pub fn shared_sys_stats() -> (u8, u8) {
    use std::time::{Duration, Instant};
    static CACHE: OnceLock<Mutex<(SysStatsSampler, (u8, u8), Instant)>> = OnceLock::new();
    let lock = CACHE.get_or_init(|| {
        let mut sampler = SysStatsSampler::new();
        let stats = sampler.sample();
        Mutex::new((sampler, stats, Instant::now()))
    });
    let Ok(mut guard) = lock.lock() else {
        return (0, 0);
    };
    if guard.2.elapsed() >= Duration::from_secs(2) {
        let stats = guard.0.sample();
        guard.1 = stats;
        guard.2 = Instant::now();
    }
    guard.1
}

/// 复制文本路径（Ctrl+Shift+C），每行一个。


/// 从 Windows Shell 获取文件/文件夹在资源管理器中的图标（32×32 RGBA 字节）。
pub fn shell_icon_rgba(path: &str) -> Option<(u32, u32, Vec<u8>)> {
    use windows_sys::Win32::Graphics::Gdi::{
        BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, DeleteObject, GetDC,
        GetDIBits, GetObjectW, ReleaseDC,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO};

    let wp = wide(&path.replace('/', "\\"));
    unsafe {
        let _ = OleInitialize(std::ptr::null());
        let mut sfi: SHFILEINFOW = std::mem::zeroed();
        let ok = SHGetFileInfoW(
            wp.as_ptr(),
            0,
            &mut sfi,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if ok == 0 || sfi.hIcon.is_null() {
            return None;
        }
        let mut ii: ICONINFO = std::mem::zeroed();
        if GetIconInfo(sfi.hIcon, &mut ii) == 0 {
            DestroyIcon(sfi.hIcon);
            return None;
        }
        let mut bm: BITMAP = std::mem::zeroed();
        let got_bm = if !ii.hbmColor.is_null() {
            GetObjectW(
                ii.hbmColor as _,
                std::mem::size_of::<BITMAP>() as i32,
                &mut bm as *mut _ as *mut _,
            ) != 0
        } else {
            false
        };
        let result = if got_bm && bm.bmWidth > 0 && bm.bmHeight > 0 {
            let w = bm.bmWidth as u32;
            let h = bm.bmHeight as u32;
            let hdc = GetDC(std::ptr::null_mut());
            let mut bi: BITMAPINFO = std::mem::zeroed();
            bi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let mut buf = vec![0u8; (w * h * 4) as usize];
            let lines = GetDIBits(
                hdc,
                ii.hbmColor,
                0,
                h,
                buf.as_mut_ptr() as *mut _,
                &mut bi,
                DIB_RGB_COLORS,
            );
            let mut has_alpha = false;
            if lines > 0 {
                for px in buf.chunks_exact_mut(4) {
                    px.swap(0, 2); // BGRA -> RGBA
                    if px[3] != 0 {
                        has_alpha = true;
                    }
                }
                if !has_alpha && !ii.hbmMask.is_null() {
                    let mut mask = vec![0u8; (w * h * 4) as usize];
                    if GetDIBits(
                        hdc,
                        ii.hbmMask,
                        0,
                        h,
                        mask.as_mut_ptr() as *mut _,
                        &mut bi,
                        DIB_RGB_COLORS,
                    ) > 0
                    {
                        for (px, m) in buf.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
                            px[3] = if m[0] == 0 { 255 } else { 0 };
                        }
                    } else {
                        for px in buf.chunks_exact_mut(4) {
                            px[3] = 255;
                        }
                    }
                }
                ReleaseDC(std::ptr::null_mut(), hdc);
                Some((w, h, buf))
            } else {
                ReleaseDC(std::ptr::null_mut(), hdc);
                None
            }
        } else {
            None
        };
        if !ii.hbmColor.is_null() { DeleteObject(ii.hbmColor as _); }
        if !ii.hbmMask.is_null() { DeleteObject(ii.hbmMask as _); }
        DestroyIcon(sfi.hIcon);
        result
    }
}

/// 检测隐藏 / 系统属性。std 的 metadata 不暴露这些位，用 GetFileAttributesW 补。
pub fn hidden_flags(path: &Path) -> (bool, bool) {
    let p: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let a = unsafe { GetFileAttributesW(p.as_ptr()) };
    if a == u32::MAX { return (false, false); }
    (a & FILE_ATTRIBUTE_HIDDEN != 0, a & FILE_ATTRIBUTE_SYSTEM != 0)
}

// ---------------- 文件拖出：交给 shell 的标准拖放（参考 Winc windows/drag.rs） ----------------

// 关键点：SHDoDragDrop 必须在按住鼠标左键的同一线程同步调用，且 IDataObject 必须由 shell
// 造出来（带 CF_HDROP）。之前放在独立线程用 DoDragDrop + SHCreateDataObject，鼠标捕获和 COM
// 套间都不对，拖放根本起不来。这里改成 Winc 的做法：IShellItemArray.BindToHandler(BHID_DataObject)
// 拿标准数据对象，再 SHDoDragDrop；浏览器上传框、资源管理器等外部程序都能识别。

#[repr(C)]
struct DropSource {
    vtbl: *const IDropSourceVtbl,
    refs: std::sync::atomic::AtomicI32,
}
#[repr(C)]
struct IDropSourceVtbl {
    query_interface: unsafe extern "system" fn(*mut DropSource, *const GUID, *mut *mut core::ffi::c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut DropSource) -> u32,
    release: unsafe extern "system" fn(*mut DropSource) -> u32,
    query_continue_drag: unsafe extern "system" fn(*mut DropSource, i32, u32) -> HRESULT,
    give_feedback: unsafe extern "system" fn(*mut DropSource, i32, u32) -> HRESULT,
}

const MK_LBUTTON_U32: u32 = 0x0001;
const MK_LBUTTON: usize = 0x0001;
const IID_IUNKNOWN: GUID = GUID::from_u128(0x0000_0000_0000_0000_C000_000000000046);
const IID_IDROPSOURCE: GUID = GUID::from_u128(0x0000_0121_0000_0000_C000_000000000046);
const IID_IDATAOBJECT: GUID = GUID::from_u128(0x0000_010E_0000_0000_C000_000000000046);

fn guid_eq(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

unsafe extern "system" fn ds_query_interface(
    me: *mut DropSource, riid: *const GUID, out: *mut *mut core::ffi::c_void,
) -> HRESULT {
    unsafe {
        if riid.is_null() || out.is_null() { return E_POINTER; }
        let id = *riid;
        if guid_eq(&id, &IID_IUNKNOWN) || guid_eq(&id, &IID_IDROPSOURCE) {
            ds_add_ref(me);
            *out = me as *mut core::ffi::c_void;
            S_OK
        } else {
            *out = std::ptr::null_mut();
            E_NOINTERFACE
        }
    }
}
unsafe extern "system" fn ds_add_ref(me: *mut DropSource) -> u32 {
    unsafe { ((*me).refs.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1) as u32 }
}
unsafe extern "system" fn ds_release(me: *mut DropSource) -> u32 {
    unsafe { ((*me).refs.fetch_sub(1, std::sync::atomic::Ordering::Relaxed) - 1) as u32 }
}

/// 松开鼠标时若还在自家窗口上则取消（避免自己拖自己），否则放下。
unsafe extern "system" fn ds_query_continue_drag(
    _me: *mut DropSource, escape_pressed: i32, key_state: u32,
) -> HRESULT {
    if escape_pressed != 0 { return DRAGDROP_S_CANCEL; }
    if key_state & MK_LBUTTON_U32 == 0 {
        if over_own_window() { return DRAGDROP_S_CANCEL; }
        return DRAGDROP_S_DROP;
    }
    S_OK
}

unsafe extern "system" fn ds_give_feedback(
    _me: *mut DropSource, _effect: i32, _state: u32,
) -> HRESULT {
    if !over_own_window() {
        return DRAGDROP_S_USEDEFAULTCURSORS;
    }
    // IDC_NO 是系统预置光标，不需要模块句柄也不用释放。
    unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_NO)); }
    S_OK
}

static DS_VTBL: IDropSourceVtbl = IDropSourceVtbl {
    query_interface: ds_query_interface,
    add_ref: ds_add_ref,
    release: ds_release,
    query_continue_drag: ds_query_continue_drag,
    give_feedback: ds_give_feedback,
};

// ---------------- 悬浮球 OLE 拖入：同时接收文件/文件夹 (CF_HDROP) 与文本 (CF_UNICODETEXT) ----------------

#[repr(C)]
struct BallDropTarget {
    vtbl: *const IDropTargetVtbl,
    refs: std::sync::atomic::AtomicI32,
    accepted_effect: u32,
}

#[repr(C)]
struct IDropTargetVtbl {
    query_interface: unsafe extern "system" fn(*mut BallDropTarget, *const GUID, *mut *mut core::ffi::c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut BallDropTarget) -> u32,
    release: unsafe extern "system" fn(*mut BallDropTarget) -> u32,
    drag_enter: unsafe extern "system" fn(*mut BallDropTarget, *mut core::ffi::c_void, u32, POINT, *mut u32) -> HRESULT,
    drag_over: unsafe extern "system" fn(*mut BallDropTarget, u32, POINT, *mut u32) -> HRESULT,
    drag_leave: unsafe extern "system" fn(*mut BallDropTarget) -> HRESULT,
    drop: unsafe extern "system" fn(*mut BallDropTarget, *mut core::ffi::c_void, u32, POINT, *mut u32) -> HRESULT,
}

const IID_IDROPTARGET: GUID = GUID::from_u128(0x0000_0122_0000_0000_C000_000000000046);

fn fmt_etc(cf: u16) -> windows_sys::Win32::System::Com::FORMATETC {
    windows_sys::Win32::System::Com::FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: windows_sys::Win32::System::Com::DVASPECT_CONTENT,
        lindex: -1,
        tymed: windows_sys::Win32::System::Com::TYMED_HGLOBAL as u32,
    }
}

unsafe fn data_obj_query(data_obj: *mut core::ffi::c_void, cf: u16) -> bool {
    if data_obj.is_null() {
        return false;
    }
    type QueryGetDataFn = unsafe extern "system" fn(
        *mut core::ffi::c_void,
        *const windows_sys::Win32::System::Com::FORMATETC,
    ) -> HRESULT;
    unsafe {
        let vtbl = *(data_obj as *const *const *const core::ffi::c_void);
        let qgd: QueryGetDataFn = std::mem::transmute(*vtbl.add(5));
        let fe = fmt_etc(cf);
        qgd(data_obj, &fe) == S_OK
    }
}

unsafe fn data_obj_get_hglobal(
    data_obj: *mut core::ffi::c_void,
    cf: u16,
) -> Option<windows_sys::Win32::System::Com::STGMEDIUM> {
    if data_obj.is_null() {
        return None;
    }
    type GetDataFn = unsafe extern "system" fn(
        *mut core::ffi::c_void,
        *const windows_sys::Win32::System::Com::FORMATETC,
        *mut windows_sys::Win32::System::Com::STGMEDIUM,
    ) -> HRESULT;
    unsafe {
        let vtbl = *(data_obj as *const *const *const core::ffi::c_void);
        let get_data: GetDataFn = std::mem::transmute(*vtbl.add(3));
        let fe = fmt_etc(cf);
        let mut med: windows_sys::Win32::System::Com::STGMEDIUM = std::mem::zeroed();
        if get_data(data_obj, &fe, &mut med) == S_OK
            && med.tymed == windows_sys::Win32::System::Com::TYMED_HGLOBAL as u32
            && !med.u.hGlobal.is_null()
        {
            Some(med)
        } else {
            if med.tymed != 0 {
                windows_sys::Win32::System::Ole::ReleaseStgMedium(&mut med);
            }
            None
        }
    }
}

/// 读取系统剪贴板文本或文件作为回退内容。
pub fn read_clipboard_payload() -> Option<SelectionPayload> {
    let (files, _) = clipboard_files();
    if !files.is_empty() {
        return Some(SelectionPayload::Files { paths: files, from_clipboard: true });
    }
    if let Some(text) = read_clipboard_text() {
        if !text.trim().is_empty() {
            return Some(SelectionPayload::Text { text, from_clipboard: true });
        }
    }
    None
}

fn send_selection_event(payload: SelectionPayload) {
    if let Some(tx) = EVENT_TX.get() {
        let _ = tx.send(NativeEvent::Selection(payload));
        wake_app();
    }
}

fn capture_selection_async() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
        VK_CONTROL, VK_LMENU, VK_LSHIFT, VK_MENU, VK_RMENU, VK_RSHIFT, VK_SHIFT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    std::thread::spawn(move || {
        let fg = unsafe { GetForegroundWindow() };
        if !fg.is_null() {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(fg, &mut pid) };
            if pid == unsafe { GetCurrentProcessId() } {
                send_selection_event(SelectionPayload::SelfWindow);
                return;
            }
            if crate::explorer_up::is_explorer_or_desktop(fg) {
                let files = crate::explorer_up::foreground_selected_files(fg);
                if !files.is_empty() {
                    send_selection_event(SelectionPayload::Files { paths: files, from_clipboard: false });
                    return;
                }
                if let Some(fallback) = read_clipboard_payload() {
                    send_selection_event(fallback);
                }
                return;
            }
        }

        // 其他应用：先备份当前剪贴板并屏蔽历史记录，释放修饰键后发送 Ctrl+C。
        let (backup_files, backup_cut) = clipboard_files();
        let backup_text = if backup_files.is_empty() { read_clipboard_text() } else { None };
        let seq_before = unsafe { GetClipboardSequenceNumber() };

        SUPPRESS_CLIP_ACTIVE.store(true, Ordering::Relaxed);

        let key = |vk: u16, flags: u32| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 },
            },
        };

        // 最多等 150ms 让用户松开 Alt，避免目标程序收到 Ctrl+Alt+C。
        for _ in 0..10 {
            let alt_down = unsafe {
                GetAsyncKeyState(VK_MENU as i32) < 0
                    || GetAsyncKeyState(VK_LMENU as i32) < 0
                    || GetAsyncKeyState(VK_RMENU as i32) < 0
            };
            if !alt_down {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }

        let mut inputs = Vec::with_capacity(8);
        unsafe {
            if GetAsyncKeyState(VK_MENU as i32) < 0 { inputs.push(key(VK_MENU, KEYEVENTF_KEYUP)); }
            if GetAsyncKeyState(VK_LMENU as i32) < 0 { inputs.push(key(VK_LMENU, KEYEVENTF_KEYUP)); }
            if GetAsyncKeyState(VK_RMENU as i32) < 0 { inputs.push(key(VK_RMENU, KEYEVENTF_KEYUP)); }
            if GetAsyncKeyState(VK_SHIFT as i32) < 0 { inputs.push(key(VK_SHIFT, KEYEVENTF_KEYUP)); }
            if GetAsyncKeyState(VK_LSHIFT as i32) < 0 { inputs.push(key(VK_LSHIFT, KEYEVENTF_KEYUP)); }
            if GetAsyncKeyState(VK_RSHIFT as i32) < 0 { inputs.push(key(VK_RSHIFT, KEYEVENTF_KEYUP)); }
        }
        inputs.push(key(VK_CONTROL, 0));
        inputs.push(key(b'C' as u16, 0));
        inputs.push(key(b'C' as u16, KEYEVENTF_KEYUP));
        inputs.push(key(VK_CONTROL, KEYEVENTF_KEYUP));
        unsafe {
            SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32);
        }

        let mut changed = false;
        for _ in 0..15 {
            std::thread::sleep(std::time::Duration::from_millis(15));
            if unsafe { GetClipboardSequenceNumber() } != seq_before {
                changed = true;
                break;
            }
        }

        let result = if changed {
            let (new_files, _) = clipboard_files();
            let got = if !new_files.is_empty() {
                Some(SelectionPayload::Files { paths: new_files, from_clipboard: false })
            } else {
                read_clipboard_text()
                    .filter(|t| !t.trim().is_empty())
                    .map(|text| SelectionPayload::Text { text, from_clipboard: false })
            };
            // 恢复原剪贴板内容（仍在抑制历史记录期间）。
            if !backup_files.is_empty() {
                let _ = set_files_clipboard(&backup_files, backup_cut);
            } else if let Some(prev) = backup_text {
                let _ = set_clipboard_text(&prev);
            }
            // 给延迟投递的 WM_CLIPBOARDUPDATE 留出短暂缓冲再解除抑制。
            std::thread::sleep(std::time::Duration::from_millis(40));
            got
        } else {
            None
        };
        SUPPRESS_CLIP_ACTIVE.store(false, Ordering::Relaxed);

        if let Some(payload) = result {
            send_selection_event(payload);
        } else if let Some(fallback) = read_clipboard_payload() {
            send_selection_event(fallback);
        }
    });
}

pub(crate) unsafe fn read_drop_paths(data_obj: *mut core::ffi::c_void) -> Vec<String> {
    let mut paths = Vec::new();
    unsafe {
        let Some(mut med) = data_obj_get_hglobal(data_obj, CF_HDROP) else {
            return paths;
        };
        let hdrop = med.u.hGlobal as HDROP;
        let count = DragQueryFileW(hdrop, u32::MAX, std::ptr::null_mut(), 0);
        for idx in 0..count {
            let len = DragQueryFileW(hdrop, idx, std::ptr::null_mut(), 0);
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            let got = DragQueryFileW(hdrop, idx, buf.as_mut_ptr(), buf.len() as u32);
            if got > 0 {
                paths.push(String::from_utf16_lossy(&buf[..got as usize]));
            }
        }
        windows_sys::Win32::System::Ole::ReleaseStgMedium(&mut med);
    }
    paths
}

unsafe fn read_drop_text(data_obj: *mut core::ffi::c_void) -> Option<String> {
    use windows_sys::Win32::System::Memory::GlobalSize;
    unsafe {
        let mut med = data_obj_get_hglobal(data_obj, CF_UNICODETEXT)?;
        let h = med.u.hGlobal;
        let cap = GlobalSize(h) / 2;
        let ptr = GlobalLock(h) as *const u16;
        let text = if !ptr.is_null() && cap > 0 {
            let slice = std::slice::from_raw_parts(ptr, cap);
            let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
            let s = String::from_utf16_lossy(&slice[..len]);
            GlobalUnlock(h);
            Some(s)
        } else {
            if !ptr.is_null() {
                GlobalUnlock(h);
            }
            None
        };
        windows_sys::Win32::System::Ole::ReleaseStgMedium(&mut med);
        text.filter(|s| !s.trim().is_empty())
    }
}

unsafe extern "system" fn dt_query_interface(
    me: *mut BallDropTarget,
    riid: *const GUID,
    out: *mut *mut core::ffi::c_void,
) -> HRESULT {
    unsafe {
        if riid.is_null() || out.is_null() {
            return E_POINTER;
        }
        let id = *riid;
        if guid_eq(&id, &IID_IUNKNOWN) || guid_eq(&id, &IID_IDROPTARGET) {
            dt_add_ref(me);
            *out = me as *mut core::ffi::c_void;
            S_OK
        } else {
            *out = std::ptr::null_mut();
            E_NOINTERFACE
        }
    }
}

unsafe extern "system" fn dt_add_ref(me: *mut BallDropTarget) -> u32 {
    unsafe { ((*me).refs.fetch_add(1, Ordering::Relaxed) + 1) as u32 }
}

unsafe extern "system" fn dt_release(me: *mut BallDropTarget) -> u32 {
    unsafe {
        let prev = (*me).refs.fetch_sub(1, Ordering::Relaxed);
        if prev <= 1 {
            drop(Box::from_raw(me));
            0
        } else {
            (prev - 1) as u32
        }
    }
}

unsafe extern "system" fn dt_drag_enter(
    me: *mut BallDropTarget,
    data_obj: *mut core::ffi::c_void,
    _key_state: u32,
    _pt: POINT,
    effect: *mut u32,
) -> HRESULT {
    use windows_sys::Win32::System::Ole::DROPEFFECT_NONE;
    unsafe {
        let ok = data_obj_query(data_obj, CF_HDROP) || data_obj_query(data_obj, CF_UNICODETEXT);
        let allowed = if effect.is_null() { 0 } else { *effect };
        let eff = if ok && (allowed == 0 || allowed & DROPEFFECT_COPY != 0) {
            DROPEFFECT_COPY
        } else {
            DROPEFFECT_NONE
        };
        (*me).accepted_effect = eff;
        if !effect.is_null() {
            *effect = eff;
        }
    }
    S_OK
}

unsafe extern "system" fn dt_drag_over(
    me: *mut BallDropTarget,
    _key_state: u32,
    _pt: POINT,
    effect: *mut u32,
) -> HRESULT {
    unsafe {
        if !effect.is_null() {
            *effect = (*me).accepted_effect;
        }
    }
    S_OK
}

unsafe extern "system" fn dt_drag_leave(_me: *mut BallDropTarget) -> HRESULT {
    S_OK
}

unsafe extern "system" fn dt_drop(
    me: *mut BallDropTarget,
    data_obj: *mut core::ffi::c_void,
    _key_state: u32,
    _pt: POINT,
    effect: *mut u32,
) -> HRESULT {
    use windows_sys::Win32::System::Ole::DROPEFFECT_NONE;
    unsafe {
        let mut handled = false;
        let paths = read_drop_paths(data_obj);
        if !paths.is_empty() {
            if let Some(tx) = EVENT_TX.get() {
                let _ = tx.send(NativeEvent::BallDrop(paths));
            }
            wake_app();
            handled = true;
        } else if let Some(text) = read_drop_text(data_obj) {
            if let Some(tx) = EVENT_TX.get() {
                let _ = tx.send(NativeEvent::BallDropText(text));
            }
            wake_app();
            handled = true;
        }
        (*me).accepted_effect = DROPEFFECT_NONE;
        if !effect.is_null() {
            *effect = if handled { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
        }
    }
    S_OK
}

static DT_VTBL: IDropTargetVtbl = IDropTargetVtbl {
    query_interface: dt_query_interface,
    add_ref: dt_add_ref,
    release: dt_release,
    drag_enter: dt_drag_enter,
    drag_over: dt_drag_over,
    drag_leave: dt_drag_leave,
    drop: dt_drop,
};

unsafe fn register_ball_drop_target(hwnd: HWND) -> HRESULT {
    unsafe {
        let _ = OleInitialize(std::ptr::null());
        let dt = Box::into_raw(Box::new(BallDropTarget {
            vtbl: &DT_VTBL,
            refs: std::sync::atomic::AtomicI32::new(1),
            accepted_effect: 0,
        }));
        let hr = windows_sys::Win32::System::Ole::RegisterDragDrop(hwnd, dt as *mut core::ffi::c_void);
        dt_release(dt);
        hr
    }
}

/// 鼠标是否在本进程某个窗口上；按顶层窗口判断，嵌在窗口里的其他进程子窗口也算。
fn over_own_window() -> bool {
    let mut point = POINT { x: 0, y: 0 };
    unsafe {
        if GetCursorPos(&mut point) == 0 { return false; }
        let mut pid = 0u32;
        GetWindowThreadProcessId(GetAncestor(WindowFromPoint(point), GA_ROOT), &mut pid);
        pid == GetCurrentProcessId()
    }
}

/// 通过 IUnknown vtable 调 Release（windows-sys 只有裸接口，没有 helper）。
unsafe fn release_com(ptr: *mut core::ffi::c_void) {
    unsafe {
        type ReleaseFn = unsafe extern "system" fn(*mut core::ffi::c_void) -> u32;
        let vtbl = *(ptr as *const *const *const core::ffi::c_void);
        let release: ReleaseFn = std::mem::transmute(*vtbl.add(2));
        release(ptr);
    }
}

/// 让 shell 造一个标准 IDataObject（含 CF_HDROP）：路径 → PIDL → IShellItemArray →
/// BindToHandler(BHID_DataObject)。失败返回 None。
unsafe fn shell_data_object(paths: &[String]) -> Option<*mut core::ffi::c_void> {
    unsafe {
        let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(paths.len());
        for p in paths {
            let norm_p = p.replace('/', "\\");
            let wp = wide(&norm_p);
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            let hr = SHParseDisplayName(wp.as_ptr(), std::ptr::null_mut(), &mut pidl, 0, std::ptr::null_mut());
            if hr == S_OK && !pidl.is_null() {
                pidls.push(pidl);
            } else {
                log::warn(format!("SHParseDisplayName 失败: hr=0x{:08x} path={}", hr as u32, norm_p));
                for item in pidls.drain(..) { ILFree(item); }
                return None;
            }
        }
        if pidls.is_empty() { return None; }
        let mut array: *mut core::ffi::c_void = std::ptr::null_mut();
        let hr = SHCreateShellItemArrayFromIDLists(
            pidls.len() as u32,
            pidls.as_ptr() as *const *const ITEMIDLIST,
            &mut array,
        );
        for item in pidls { ILFree(item); }
        if hr != S_OK || array.is_null() {
            log::warn(format!("SHCreateShellItemArrayFromIDLists 失败: hr=0x{:08x}", hr as u32));
            return None;
        }

        // IShellItemArray::BindToHandler 是 IUnknown 之后的第一个方法（vtable 索引 3）。
        type BindFn = unsafe extern "system" fn(
            *mut core::ffi::c_void, *mut core::ffi::c_void, *const GUID, *const GUID,
            *mut *mut core::ffi::c_void,
        ) -> HRESULT;
        let vtbl = *(array as *const *const *const core::ffi::c_void);
        let bind: BindFn = std::mem::transmute(*vtbl.add(3));
        let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
        let hr = bind(array, std::ptr::null_mut(), &BHID_DataObject, &IID_IDATAOBJECT, &mut data);
        release_com(array);
        if hr != S_OK || data.is_null() {
            log::warn(format!("BindToHandler(BHID_DataObject) 失败: hr=0x{:08x}", hr as u32));
            return None;
        }
        Some(data)
    }
}

/// 把选中路径交给 shell 的标准拖放；必须在按住鼠标左键的同一线程同步调用。
/// 拖放期间系统接管鼠标，返回后才有其它窗口消息；不要放到独立线程。
pub fn drag_files(hwnd: HWND, paths: &[String]) -> bool {
    if paths.is_empty() { return false; }
    unsafe {
        let _ = OleInitialize(std::ptr::null());
        let Some(data) = shell_data_object(paths) else {
            log::warn("拖放启动失败：无法构造 shell 数据对象");
            return false;
        };
        let mut source = DropSource { vtbl: &DS_VTBL, refs: std::sync::atomic::AtomicI32::new(1) };
        let mut effect: u32 = DROPEFFECT_COPY;
        log::info(format!("启动文件拖出（SHDoDragDrop）：{} 项", paths.len()));
        let hr = SHDoDragDrop(
            hwnd,
            data,
            &mut source as *mut _ as *mut core::ffi::c_void,
            DROPEFFECT_COPY,
            &mut effect,
        );
        log::info(format!("文件拖出结束：hr=0x{:08x} effect={}", hr as u32, effect));
        release_com(data);
        true
    }
}

// ---------------- 窗口层级 / 透明度 / 边距缩放 ----------------

/// 桌面底层：挂到拥有 SHELLDLL_DefView 的那一层，排在桌面图标之后。
/// 参考 weather-cpui 的做法（explorer 形态多，WorkerW 不可靠，直接认 DefView 宿主）。
pub fn attach_to_desktop(title: &str) -> bool {
    let hwnd = find_window_by_title(title);
    if hwnd.is_null() { return false; }
    unsafe {
        struct Ctx { host: HWND, def: HWND }
        unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> windows_sys::Win32::Foundation::BOOL {
            let ctx = unsafe { &mut *(lparam as *mut Ctx) };
            let cls = wide("SHELLDLL_DefView");
            let def = unsafe { FindWindowExW(hwnd, std::ptr::null_mut(), cls.as_ptr(), std::ptr::null()) };
            if !def.is_null() { ctx.host = hwnd; ctx.def = def; return 0; }
            1
        }
        let mut ctx = Ctx { host: std::ptr::null_mut(), def: std::ptr::null_mut() };
        EnumWindows(Some(cb), &mut ctx as *mut _ as isize);
        if ctx.host.is_null() {
            let progman = FindWindowW(wide("Progman").as_ptr(), std::ptr::null());
            let cls = wide("SHELLDLL_DefView");
            let def = FindWindowExW(progman, std::ptr::null_mut(), cls.as_ptr(), std::ptr::null());
            ctx = Ctx { host: progman, def };
        }
        if ctx.host.is_null() { log::warn("没找到 SHELLDLL_DefView 宿主"); return false; }

        // 去标题/边框、设成 toolwindow + noactivate，保留透明/分层标志。
        let style = GetWindowLongPtrW(hwnd, -16); // GWL_STYLE
        const WS_CAPTION: isize = 0x00C0_0000;
        const WS_THICKFRAME: isize = 0x0004_0000;
        const WS_SYSMENU: isize = 0x0008_0000;
        const WS_BORDER: isize = 0x0080_0000;
        const WS_DLGFRAME: isize = 0x0040_0000;
        let remove = WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_BORDER | WS_DLGFRAME;
        let new_style = style & !remove;
        if new_style != style { SetWindowLongPtrW(hwnd, -16, new_style); }
        let ex = GetWindowLongPtrW(hwnd, -20); // GWL_EXSTYLE
        const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
        const WS_EX_NOACTIVATE: isize = 0x0800_0000;
        const WS_EX_APPWINDOW: isize = 0x0004_0000;
        const WS_EX_TOPMOST: isize = 0x0000_0008;
        let new_ex = (ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) & !(WS_EX_APPWINDOW | WS_EX_TOPMOST);
        if new_ex != ex { SetWindowLongPtrW(hwnd, -20, new_ex); }

        if GetParent(hwnd) != ctx.host { SetParent(hwnd, ctx.host); }
        SetWindowPos(hwnd, ctx.def, 0, 0, 0, 0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
        SetWindowPos(hwnd, HWND_BOTTOM, 0, 0, 0, 0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
        log::info("已挂到桌面图标层下层");
        true
    }
}

fn class_name_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) } as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

fn window_text_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) } as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

fn norm(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace())
        .flat_map(|c| c.to_lowercase()).collect()
}

/// 本进程顶层窗口里按标题找主窗口（排除托盘消息窗口）。
pub fn find_window_by_title(title: &str) -> HWND {
    struct Ctx { pid: u32, tray_class: String, target: String, exact: Vec<HWND>, any: Vec<HWND> }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> windows_sys::Win32::Foundation::BOOL {
        let ctx = unsafe { &mut *(lparam as *mut Ctx) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid != ctx.pid { return 1; }
        let cls = class_name_of(hwnd);
        let text = window_text_of(hwnd);
        // 排除托盘消息窗；保留不可见窗口，静默启动时主窗口尚未显示。
        if cls == ctx.tray_class || text.is_empty() { return 1; }
        ctx.any.push(hwnd);
        if !ctx.target.is_empty() && norm(&text).contains(&ctx.target) {
            ctx.exact.push(hwnd);
        }
        1
    }
    let tray_class: String = CLASS[..CLASS.len()-1]
        .iter().map(|&u| char::from_u32(u as u32).unwrap_or('?')).collect();
    let mut ctx = Ctx {
        pid: unsafe { GetCurrentProcessId() },
        tray_class,
        target: norm(title),
        exact: Vec::new(),
        any: Vec::new(),
    };
    unsafe { EnumWindows(Some(cb), &mut ctx as *mut _ as isize) };
    // 标题精确匹配优先；拿不到就退回任意可见顶层窗口（winit 标题可能是英文名或空）。
    let hwnd = ctx.exact.first().or_else(|| ctx.any.first())
        .copied().unwrap_or(std::ptr::null_mut());
    log::info(format!("找主窗口：{}", if hwnd.is_null() { "未找到".into() } else { format!("hwnd={}", hwnd as usize) }));
    hwnd
}

#[allow(dead_code)]
pub fn is_window_visible(hwnd: HWND) -> bool {
    if hwnd.is_null() { return false; }
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd) != 0 }
}

pub fn apply_layer(hwnd: HWND, opacity: f32, bottom: bool) {
    if hwnd.is_null() { return; }
    unsafe {
        const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
        const WS_EX_APPWINDOW: isize = 0x0004_0000;
        let alpha = (opacity.clamp(0.05, 1.0) * 255.0) as u8;
        let ex = GetWindowLongPtrW(hwnd, -20); // GWL_EXSTYLE
        let was_tool = (ex & WS_EX_TOOLWINDOW) != 0 && (ex & WS_EX_APPWINDOW) == 0;
        let new_ex = (ex | (WS_EX_LAYERED as isize) | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW;
        if new_ex != ex {
            SetWindowLongPtrW(hwnd, -20, new_ex);
        }
        SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
        if !was_tool {
            // 隐藏并重新显示一次（不抢焦点），通知任务栏立即移除按钮；已隐藏时不要显示出来。
            if windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd) != 0 {
                ShowWindow(hwnd, SW_HIDE);
                ShowWindow(hwnd, SW_SHOWNA);
            }
            SetWindowPos(
                hwnd, std::ptr::null_mut(), 0, 0, 0, 0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
        if bottom {
            SetWindowPos(
                hwnd, HWND_BOTTOM, 0, 0, 0, 0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

/// 无边框窗口边缘调整大小：给 CPUI 的窗口挂一个子类过程，拦截 WM_NCHITTEST，
/// 指针落在窗口边缘的 6px 内时返回 HTLEFT/HTTOPRIGHT 等，让系统接管拖动改尺寸。
/// CPUI 自己用 WM_NCHITTEST 做鼠标穿透/拖动，这里只在配置了 resize_edges 时启用。
pub fn install_resize_subclass(hwnd: HWND, resize_edges: bool) {
    if hwnd.is_null() { return; }
    RESIZE_EDGES.store(resize_edges, std::sync::atomic::Ordering::Relaxed);
    unsafe {
        let old = GetWindowLongPtrW(hwnd, GWLP_WNDPROC);
        if old == 0 { return; }
        let _ = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, resize_subclass as *const () as usize as isize);
        OLD_PROC.store(old as usize, std::sync::atomic::Ordering::Relaxed);
    }
}

static RESIZE_EDGES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static SUPPRESS_NEXT_ACTIVATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 标记下一次显示窗口时附带 SWP_NOACTIVATE，避免从其他应用热键唤起时抢走输入焦点。
pub fn suppress_next_activate() {
    SUPPRESS_NEXT_ACTIVATE.store(true, std::sync::atomic::Ordering::Relaxed);
}

static OLD_PROC: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const EDGE: i32 = 6;

unsafe extern "system" fn resize_subclass(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    const WM_SHOWWINDOW: u32 = 0x0018;
    const WM_STYLECHANGING: u32 = 0x007C;
    const WM_SYSCOMMAND: u32 = 0x0112;
    const SC_KEYMENU: usize = 0xF100;
    const WS_EX_TOOLWINDOW_U32: u32 = 0x0000_0080;
    const WS_EX_APPWINDOW_U32: u32 = 0x0004_0000;
    match msg {
        // 无边框窗口按 Alt 不进入系统菜单循环，避免吞掉第二次 Alt 或抢焦点。
        WM_SYSCOMMAND if (wparam & 0xFFF0) == SC_KEYMENU && lparam == 0 => {
            return 0;
        }
        WM_STYLECHANGING if wparam == (-20isize) as usize && lparam != 0 => {
            #[repr(C)]
            struct StyleStruct { _style_old: u32, style_new: u32 }
            let ss = unsafe { &mut *(lparam as *mut StyleStruct) };
            ss.style_new = (ss.style_new | WS_EX_TOOLWINDOW_U32) & !WS_EX_APPWINDOW_U32;
        }
        WM_SHOWWINDOW if wparam != 0 => {
            unsafe {
                let ex = GetWindowLongPtrW(hwnd, -20);
                let want = (ex | (WS_EX_TOOLWINDOW_U32 as isize)) & !(WS_EX_APPWINDOW_U32 as isize);
                if want != ex {
                    SetWindowLongPtrW(hwnd, -20, want);
                }
            }
        }
        WM_WINDOWPOSCHANGING if lparam != 0 => {
            let wp = unsafe { &mut *(lparam as *mut WINDOWPOS) };
            if (wp.flags & SWP_SHOWWINDOW) != 0
                && SUPPRESS_NEXT_ACTIVATE.swap(false, std::sync::atomic::Ordering::Relaxed)
            {
                wp.flags |= SWP_NOACTIVATE;
            }
        }
        WM_NCHITTEST if RESIZE_EDGES.load(std::sync::atomic::Ordering::Relaxed) => {
            let x = (lparam as i16) as i32;
            let y = ((lparam >> 16) as i16) as i32;
            let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            if unsafe { GetWindowRect(hwnd, &mut rect) } != 0 {
                let hit = hit_edge(x, y, &rect);
                if hit != 0 { return hit as LRESULT; }
            }
        }
        WM_LBUTTONDOWN => {
            // 记录客户区起点；是否真的拖放要等移动超过阈值再判断。
            let x = (lparam as i16) as i32;
            let y = ((lparam >> 16) as i16) as i32;
            if point_in_drag_zone(hwnd, x, y) {
                *DRAG_ORIGIN.lock().unwrap() = Some((x, y));
                *DRAG_STARTED.lock().unwrap() = false;
            }
        }
        WM_MOUSEMOVE => {
            if wparam & MK_LBUTTON != 0 && !*DRAG_STARTED.lock().unwrap() {
                let origin = *DRAG_ORIGIN.lock().unwrap();
                if let Some((ox, oy)) = origin {
                    let x = (lparam as i16) as i32;
                    let y = ((lparam >> 16) as i16) as i32;
                    if (x - ox).abs() >= 5 || (y - oy).abs() >= 5 {
                        // 有选中文件才启动拖放，否则视为普通选择/滚动。
                        let paths = DRAG_FILES.lock().map(|g| g.clone()).unwrap_or_default();
                        if !paths.is_empty() {
                            *DRAG_STARTED.lock().unwrap() = true;
                            *DRAG_ORIGIN.lock().unwrap() = None;
                            // 释放 winit 的鼠标捕获；随后在同线程同步调用 SHDoDragDrop，
                            // 由 shell 接管鼠标，winit 的其它事件在返回后才派发。
                            unsafe { ReleaseCapture(); };
                            drag_files(hwnd, &paths);
                            return 0;
                        }
                    }
                }
            }
        }
        WM_LBUTTONUP => {
            *DRAG_ORIGIN.lock().unwrap() = None;
            *DRAG_STARTED.lock().unwrap() = false;
        }
        _ => {}
    }
    let old = OLD_PROC.load(std::sync::atomic::Ordering::Relaxed);
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::CallWindowProcW(
            std::mem::transmute::<usize, WNDPROC>(old),
            hwnd, msg, wparam, lparam,
        )
    }
}

/// 判断客户区物理像素点是否可发起文件拖出。
/// 之前要求精确落在 UI 逻辑矩形内，逻辑坐标与物理像素的换算（DPI / CPUI zoom）稍有偏差
/// 就完全不触发，这是「拖不出去」的主因。改为：有选中文件时，工具栏以下的整个文件区都可拖，
/// 只对顶部工具栏（标题/刷新/设置/关闭那一行）留白，避免和窗口拖动冲突。
fn point_in_drag_zone(hwnd: HWND, _x: i32, y: i32) -> bool {
    let dpi = unsafe { GetDpiForWindow(hwnd) } as f32;
    let scale = (dpi / 96.0).max(1.0);
    let zones = DRAG_ZONES.lock().map(|g| g.clone()).unwrap_or_default();
    // 文件区最上方的 y（逻辑像素），往上留一点余量覆盖表头/卡片内边距。
    let top = zones.iter().map(|&(_, zy, _, _)| zy).fold(f32::INFINITY, f32::min);
    let top_logical = if top.is_finite() { (top - 24.0).max(0.0) } else { 60.0 };
    y as f32 >= top_logical * scale
}

fn hit_edge(x: i32, y: i32, r: &RECT) -> u32 {
    let (l, t, rr, b) = (r.left, r.top, r.right, r.bottom);
    let in_x = x >= l - EDGE && x <= rr + EDGE;
    let in_y = y >= t - EDGE && y <= b + EDGE;
    if !in_x || !in_y { return 0; }
    let left = (x - l).abs() <= EDGE;
    let right = (x - rr).abs() <= EDGE;
    let top = (y - t).abs() <= EDGE;
    let bottom = (y - b).abs() <= EDGE;
    match (left, right, top, bottom) {
        (true, _, true, _) => HTTOPLEFT,
        (_, true, true, _) => HTTOPRIGHT,
        (true, _, _, true) => HTBOTTOMLEFT,
        (_, true, _, true) => HTBOTTOMRIGHT,
        (true, _, _, _) => HTLEFT,
        (_, true, _, _) => HTRIGHT,
        (_, _, true, _) => HTTOP,
        (_, _, _, true) => HTBOTTOM,
        _ => 0,
    }
}

// ---------------- 目录变化监听 ----------------

pub struct DirWatcher {
    pub rx: Receiver<NativeEvent>,
    stop_event: HANDLE,
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        if !self.stop_event.is_null() {
            unsafe {
                SetEvent(self.stop_event);
                CloseHandle(self.stop_event);
            }
        }
    }
}

/// 为每个启用文件夹开一个监听线程；任一变化往 channel 送一个事件（合并风暴）。
pub fn watch_dirs(paths: Vec<String>) -> DirWatcher {
    let (tx, rx) = channel();
    let stop_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    let stop_raw = stop_event as usize;
    for path in paths {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let p = wide(&path);
            let handle = unsafe {
                FindFirstChangeNotificationW(p.as_ptr(), 0, FILE_NOTIFY_CHANGE_ALL)
            };
            if handle.is_null() || handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
                log::warn(format!("监听目录失败：{path}"));
                return;
            }
            let stop = stop_raw as HANDLE;
            loop {
                if stop.is_null() {
                    if unsafe { WaitForSingleObject(handle, u32::MAX) } != WAIT_OBJECT_0 { break; }
                } else {
                    let handles = [handle, stop];
                    let res = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, u32::MAX) };
                    if res != WAIT_OBJECT_0 { break; }
                }
                let _ = tx.send(NativeEvent::DirChanged);
                wake_app();
                if unsafe { FindNextChangeNotification(handle) } == 0 { break; }
            }
            unsafe { CloseHandle(handle); }
        });
    }
    DirWatcher { rx, stop_event }
}

/// 把当前屏幕鼠标坐标转换为指定窗口客户区的逻辑像素坐标（外部拖放时 winit 不一定会先发 CursorMoved）。
pub fn cursor_client_logical(hwnd_raw: usize) -> Option<(f32, f32)> {
    if hwnd_raw == 0 {
        return None;
    }
    let hwnd = hwnd_raw as HWND;
    let mut pt = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut pt) } == 0 {
        return None;
    }
    if unsafe { ScreenToClient(hwnd, &mut pt) } == 0 {
        return None;
    }
    let dpi = unsafe { GetDpiForWindow(hwnd) } as f32;
    let scale = if dpi > 0.0 { (dpi / 96.0).max(1.0) } else { 1.0 };
    Some((pt.x as f32 / scale, pt.y as f32 / scale))
}

const AUTO_START_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const AUTO_START_VALUE_NAME: &str = "QuickFile";

fn extract_command_path(cmd: &str) -> &str {
    let trimmed = cmd.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or("")
    } else {
        trimmed.split_whitespace().next().unwrap_or("")
    }
}

/// 查询当前 exe 是否已写入当前用户的 Windows 开机自启项（HKCU\...\Run）。
pub fn is_auto_start_enabled() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe_str = exe.to_string_lossy();
    let subkey = wide(AUTO_START_SUBKEY);
    let name = wide(AUTO_START_VALUE_NAME);
    unsafe {
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_QUERY_VALUE, &mut hkey) != ERROR_SUCCESS {
            return false;
        }
        let mut reg_type: u32 = 0;
        let mut cb_data: u32 = 0;
        let status = RegQueryValueExW(
            hkey,
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut reg_type,
            std::ptr::null_mut(),
            &mut cb_data,
        );
        if status != ERROR_SUCCESS || reg_type != REG_SZ || cb_data < 2 {
            RegCloseKey(hkey);
            return false;
        }
        let mut buf = vec![0u16; (cb_data as usize + 1) / 2];
        let status = RegQueryValueExW(
            hkey,
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut reg_type,
            buf.as_mut_ptr() as *mut u8,
            &mut cb_data,
        );
        RegCloseKey(hkey);
        if status != ERROR_SUCCESS {
            return false;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let val = String::from_utf16_lossy(&buf[..len]);
        extract_command_path(&val).eq_ignore_ascii_case(&exe_str)
    }
}

/// 开启或关闭当前用户的 Windows 开机自启（写/删 HKCU\...\Run\QuickFile）。
pub fn set_auto_start(enabled: bool) -> bool {
    let subkey = wide(AUTO_START_SUBKEY);
    let name = wide(AUTO_START_VALUE_NAME);
    unsafe {
        let mut hkey: HKEY = std::ptr::null_mut();
        if enabled {
            let Ok(exe) = std::env::current_exe() else {
                return false;
            };
            let cmd = format!("\"{}\"", exe.to_string_lossy());
            let val = wide(&cmd);
            if RegCreateKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                std::ptr::null(),
                &mut hkey,
                std::ptr::null_mut(),
            ) != ERROR_SUCCESS
            {
                return false;
            }
            let bytes = (val.len() * std::mem::size_of::<u16>()) as u32;
            let status = RegSetValueExW(
                hkey,
                name.as_ptr(),
                0,
                REG_SZ,
                val.as_ptr() as *const u8,
                bytes,
            );
            RegCloseKey(hkey);
            status == ERROR_SUCCESS
        } else {
            let status = RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_SET_VALUE, &mut hkey);
            if status == ERROR_FILE_NOT_FOUND {
                return true;
            }
            if status != ERROR_SUCCESS {
                return false;
            }
            let status = RegDeleteValueW(hkey, name.as_ptr());
            RegCloseKey(hkey);
            status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND
        }
    }
}

static BALL_HWND: AtomicUsize = AtomicUsize::new(0);
static BALL_CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct BallDragState {
    dragging: bool,
    start_cursor: (i32, i32),
    start_win: (i32, i32),
    size: i32,
}

static BALL_STATE: Mutex<BallDragState> = Mutex::new(BallDragState {
    dragging: false,
    start_cursor: (0, 0),
    start_win: (0, 0),
    size: 44,
});

const BALL_TIMER_ID: usize = 1;
const BALL_Z_RECHECK_TIMER_ID: usize = 2;
const BALL_TIMER_FALLBACK_MS: u32 = 500;
const BALL_Z_RECHECK_DELAY_MS: u32 = 120;
const BALL_Z_RECHECK_TICKS: u8 = 3;
const WM_BALL_SYNC_STATE: u32 = WM_USER + 20;

type BallWinEventProc = Option<
    unsafe extern "system" fn(
        h_win_event_hook: isize,
        event: u32,
        hwnd: HWND,
        id_object: i32,
        id_child: i32,
        id_event_thread: u32,
        dwms_event_time: u32,
    ),
>;

#[link(name = "user32")]
unsafe extern "system" {
    fn SetWinEventHook(
        event_min: u32,
        event_max: u32,
        hmod_win_event_proc: isize,
        pfn_win_event_proc: BallWinEventProc,
        id_process: u32,
        id_thread: u32,
        dw_flags: u32,
    ) -> isize;
    fn UnhookWinEvent(h_win_event_hook: isize) -> i32;
}

const BALL_EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const BALL_EVENT_SYSTEM_CAPTURESTART: u32 = 0x0008;
const BALL_EVENT_SYSTEM_CAPTUREEND: u32 = 0x0009;
const BALL_EVENT_SYSTEM_MINIMIZESTART: u32 = 0x0016;
const BALL_EVENT_SYSTEM_MINIMIZEEND: u32 = 0x0017;
const BALL_WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
const BALL_WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;

thread_local! {
    static BALL_HOOK_HANDLES: std::cell::Cell<[isize; 3]> = const { std::cell::Cell::new([0; 3]) };
    static BALL_SYNC_PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static BALL_Z_RECHECK_LEFT: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

unsafe extern "system" fn ball_win_event_proc(
    _hook: isize,
    _event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    let already_pending = BALL_SYNC_PENDING.with(|c| {
        let p = c.get();
        if !p {
            c.set(true);
        }
        p
    });
    if already_pending {
        return;
    }
    let ball_raw = BALL_HWND.load(Ordering::Relaxed);
    if ball_raw != 0 {
        let ok = unsafe { PostMessageW(ball_raw as HWND, WM_BALL_SYNC_STATE, 0, 0) };
        if ok == 0 {
            BALL_SYNC_PENDING.with(|c| c.set(false));
        }
    } else {
        BALL_SYNC_PENDING.with(|c| c.set(false));
    }
}

fn install_ball_win_event_hooks() {
    let flags = BALL_WINEVENT_OUTOFCONTEXT | BALL_WINEVENT_SKIPOWNPROCESS;
    unsafe {
        let h1 = SetWinEventHook(
            BALL_EVENT_SYSTEM_FOREGROUND,
            BALL_EVENT_SYSTEM_FOREGROUND,
            0,
            Some(ball_win_event_proc),
            0,
            0,
            flags,
        );
        let h2 = SetWinEventHook(
            BALL_EVENT_SYSTEM_MINIMIZESTART,
            BALL_EVENT_SYSTEM_MINIMIZEEND,
            0,
            Some(ball_win_event_proc),
            0,
            0,
            flags,
        );
        let h3 = SetWinEventHook(
            BALL_EVENT_SYSTEM_CAPTURESTART,
            BALL_EVENT_SYSTEM_CAPTUREEND,
            0,
            Some(ball_win_event_proc),
            0,
            0,
            flags,
        );
        BALL_HOOK_HANDLES.with(|c| c.set([h1, h2, h3]));
    }
}

fn remove_ball_win_event_hooks() {
    let handles = BALL_HOOK_HANDLES.with(|c| c.replace([0; 3]));
    BALL_SYNC_PENDING.with(|c| c.set(false));
    for h in handles {
        if h != 0 {
            unsafe {
                UnhookWinEvent(h);
            }
        }
    }
}

fn ball_wide_eq_ascii(buf: &[u16], s: &str) -> bool {
    buf.len() == s.len() && buf.iter().zip(s.bytes()).all(|(&w, b)| w == b as u16)
}

fn is_desktop_or_taskbar_class_wide(buf: &[u16]) -> bool {
    ball_wide_eq_ascii(buf, "Progman")
        || ball_wide_eq_ascii(buf, "WorkerW")
        || ball_wide_eq_ascii(buf, "Shell_TrayWnd")
        || ball_wide_eq_ascii(buf, "Shell_SecondaryTrayWnd")
        || ball_wide_eq_ascii(buf, "Windows.UI.Core.CoreWindow")
        || ball_wide_eq_ascii(buf, "TopLevelWindowForOverflowXamlIsland")
        || ball_wide_eq_ascii(buf, "NotifyIconOverflowWindow")
        || ball_wide_eq_ascii(buf, "Xaml_WindowedPopupClass")
}

unsafe fn sync_ball_visibility_and_zorder(hwnd: HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{HWND_TOPMOST, IsWindowVisible};
    if !BALL_ENABLED.load(Ordering::Relaxed) {
        BALL_FULLSCREEN_HIDDEN.store(false, Ordering::Relaxed);
        return;
    }
    let fullscreen = unsafe { is_foreground_fullscreen(hwnd) };
    let was_fullscreen = BALL_FULLSCREEN_HIDDEN.swap(fullscreen, Ordering::Relaxed);
    if fullscreen {
        if !was_fullscreen {
            unsafe { ShowWindow(hwnd, SW_HIDE) };
            log::info("检测到全屏窗口，隐藏悬浮球并暂停置顶");
        }
        return;
    }
    if was_fullscreen {
        unsafe {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            ShowWindow(hwnd, SW_SHOWNA);
        }
        log::info("退出全屏，恢复显示悬浮球");
        return;
    }
    // 无条件重新置顶并确保可见：Win11 开始菜单关闭后 is_ball_above_taskbar 可能误判，
    // 已通过 500ms 降频 + 移除 EVENT_OBJECT_LOCATIONCHANGE 控制开销。
    unsafe {
        if IsWindowVisible(hwnd) == 0 {
            ShowWindow(hwnd, SW_SHOWNA);
        }
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

const BALL_CLASS: &[u16] = &[
    'Q' as u16, 'u' as u16, 'i' as u16, 'c' as u16, 'k' as u16, 'F' as u16, 'i' as u16, 'l' as u16,
    'e' as u16, 'B' as u16, 'a' as u16, 'l' as u16, 'l' as u16, 0,
];

fn virtual_screen_bounds() -> (i32, i32, i32, i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        (vx, vy, vx + vw, vy + vh)
    }
}

fn clamp_ball_pos(x: i32, y: i32, size: i32) -> (i32, i32) {
    let (left, top, right, bottom) = virtual_screen_bounds();
    let max_x = (right - size).max(left);
    let max_y = (bottom - size).max(top);
    (x.clamp(left, max_x), y.clamp(top, max_y))
}

fn default_ball_pos(size: i32) -> (i32, i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETWORKAREA, SystemParametersInfoW};
    let mut work = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
    unsafe {
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut _ as *mut _, 0);
    }
    let margin = 24;
    clamp_ball_pos(work.right - size - margin, work.bottom - size - margin, size)
}

#[cfg(test)]
fn is_desktop_or_taskbar_class(name: &str) -> bool {
    matches!(
        name,
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    )
}

fn window_covers_monitor(win: RECT, mon: RECT) -> bool {
    win.left <= mon.left
        && win.top <= mon.top
        && win.right >= mon.right
        && win.bottom >= mon.bottom
}

/// 判断悬浮球所在显示器上是否存在全屏前台窗口（其他显示器全屏不影响本屏悬浮球）：
/// 独占全屏用 `SHQueryUserNotificationState`，无边框全屏（含浏览器 F11）用前台窗口矩形覆盖 `rcMonitor` 判定。
unsafe fn is_foreground_fullscreen(ball_hwnd: HWND) -> bool {
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows_sys::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowRect, IsWindowVisible,
    };

    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() || hwnd == ball_hwnd || IsWindowVisible(hwnd) == 0 {
            return false;
        }

        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let ball_mon = MonitorFromWindow(ball_hwnd, MONITOR_DEFAULTTONEAREST);
        if monitor.is_null() || ball_mon.is_null() || monitor != ball_mon {
            return false;
        }

        let mut state = 0;
        if SHQueryUserNotificationState(&mut state) == S_OK
            && state == QUNS_RUNNING_D3D_FULL_SCREEN
        {
            return true;
        }

        let mut class_buf = [0u16; 64];
        let len = GetClassNameW(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32);
        if len > 0 && is_desktop_or_taskbar_class_wide(&class_buf[..len as usize]) {
            return false;
        }

        let mut win_rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if GetWindowRect(hwnd, &mut win_rect) == 0 {
            return false;
        }

        let mut mon_info: MONITORINFO = std::mem::zeroed();
        mon_info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut mon_info) == 0 {
            return false;
        }
        window_covers_monitor(win_rect, mon_info.rcMonitor)
    }
}

unsafe extern "system" fn ball_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetCapture, SetCapture};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HTCLIENT, HWND_TOPMOST, KillTimer, MA_NOACTIVATE, SetTimer, WM_DROPFILES, WM_MBUTTONUP,
        WM_MOUSEACTIVATE, WM_MOUSEWHEEL, WM_TIMER,
    };
    const WM_CAPTURECHANGED: u32 = 0x0215;

    match msg {
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_NCHITTEST => return HTCLIENT as LRESULT,
        WM_WINDOWPOSCHANGING => {
            let wp = unsafe { &mut *(lparam as *mut WINDOWPOS) };
            if (wp.flags & SWP_NOZORDER) == 0 {
                wp.hwndInsertAfter = HWND_TOPMOST;
            }
        }
        WM_BALL_SYNC_STATE => unsafe {
            BALL_SYNC_PENDING.with(|c| c.set(false));
            sync_ball_visibility_and_zorder(hwnd);
            // Win11 开始菜单/任务栏关闭动画约 200~300ms，挂有限次短定时器（120ms x 3）覆盖过渡期后销毁。
            BALL_Z_RECHECK_LEFT.with(|c| c.set(BALL_Z_RECHECK_TICKS));
            SetTimer(hwnd, BALL_Z_RECHECK_TIMER_ID, BALL_Z_RECHECK_DELAY_MS, None);
            return 0;
        },
        WM_TIMER if wparam == BALL_Z_RECHECK_TIMER_ID => unsafe {
            let left = BALL_Z_RECHECK_LEFT.with(|c| {
                let v = c.get().saturating_sub(1);
                c.set(v);
                v
            });
            if left == 0 {
                let _ = KillTimer(hwnd, BALL_Z_RECHECK_TIMER_ID);
            }
            sync_ball_visibility_and_zorder(hwnd);
            return 0;
        },
        WM_TIMER if wparam == BALL_TIMER_ID => unsafe {
            sync_ball_visibility_and_zorder(hwnd);
            return 0;
        },
        WM_LBUTTONDOWN => unsafe {
            SetCapture(hwnd);
            let mut cur = POINT { x: 0, y: 0 };
            let _ = GetCursorPos(&mut cur);
            let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            let _ = GetWindowRect(hwnd, &mut rect);
            if let Ok(mut st) = BALL_STATE.lock() {
                st.dragging = false;
                st.start_cursor = (cur.x, cur.y);
                st.start_win = (rect.left, rect.top);
            }
            return 0;
        },
        WM_MOUSEMOVE => unsafe {
            // 固定位置后忽略移动，只保留点击行为。
            if BALL_PINNED.load(Ordering::Relaxed) {
                return 0;
            }
            if GetCapture() == hwnd {
                let mut cur = POINT { x: 0, y: 0 };
                if GetCursorPos(&mut cur) != 0 {
                    let move_to = if let Ok(mut st) = BALL_STATE.lock() {
                        let dx = cur.x - st.start_cursor.0;
                        let dy = cur.y - st.start_cursor.1;
                        if !st.dragging && (dx.abs() > 4 || dy.abs() > 4) {
                            st.dragging = true;
                        }
                        if st.dragging {
                            Some(clamp_ball_pos(st.start_win.0 + dx, st.start_win.1 + dy, st.size))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some((nx, ny)) = move_to {
                        SetWindowPos(
                            hwnd,
                            HWND_TOPMOST,
                            nx,
                            ny,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                    }
                }
            }
            return 0;
        },
        WM_LBUTTONUP => unsafe {
            if GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
            let pinned = BALL_PINNED.load(Ordering::Relaxed);
            let was_dragging = BALL_STATE.lock().map(|mut st| {
                let d = if pinned { false } else { st.dragging };
                st.dragging = false;
                d
            }).unwrap_or(false);
            if was_dragging {
                let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                if GetWindowRect(hwnd, &mut rect) != 0 {
                    if let Some(tx) = EVENT_TX.get() {
                        let _ = tx.send(NativeEvent::BallMoved(rect.left, rect.top));
                    }
                    wake_app();
                }
            } else {
                if let Some(tx) = EVENT_TX.get() {
                    let _ = tx.send(NativeEvent::BallLeftClick);
                }
                wake_app();
            }
            return 0;
        },
        WM_CAPTURECHANGED => {
            if let Ok(mut st) = BALL_STATE.lock() {
                st.dragging = false;
            }
        }
        WM_RBUTTONUP => unsafe {
            let mut cur = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut cur) != 0 {
                if let Some(tx) = EVENT_TX.get() {
                    let _ = tx.send(NativeEvent::BallRightClick(cur.x, cur.y));
                }
                wake_app();
            }
            return 0;
        },
        WM_MBUTTONUP => {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_VOLUME_MUTE;
            send_media_key(VK_VOLUME_MUTE);
            return 0;
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) as u16) as i16 as i32;
            adjust_volume_by_wheel(delta);
            return 0;
        }
        WM_DROPFILES => {
            use windows_sys::Win32::UI::Shell::{DragFinish, HDROP};
            let hdrop = wparam as HDROP;
            let mut paths = Vec::new();
            unsafe {
                let count = DragQueryFileW(hdrop, u32::MAX, std::ptr::null_mut(), 0);
                for idx in 0..count {
                    let len = DragQueryFileW(hdrop, idx, std::ptr::null_mut(), 0);
                    if len == 0 {
                        continue;
                    }
                    let mut buf = vec![0u16; (len + 1) as usize];
                    let got = DragQueryFileW(hdrop, idx, buf.as_mut_ptr(), buf.len() as u32);
                    if got > 0 {
                        paths.push(String::from_utf16_lossy(&buf[..got as usize]));
                    }
                }
                DragFinish(hdrop);
            }
            if !paths.is_empty() {
                if let Some(tx) = EVENT_TX.get() {
                    let _ = tx.send(NativeEvent::BallDrop(paths));
                }
                wake_app();
            }
            return 0;
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn ensure_ball_window() -> HWND {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IDC_ARROW, SetTimer, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };
    let existing = BALL_HWND.load(Ordering::Relaxed);
    if existing != 0 {
        return existing as HWND;
    }
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        if !BALL_CLASS_REGISTERED.swap(true, Ordering::Relaxed) {
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(ball_wndproc),
                hInstance: hinst,
                lpszClassName: BALL_CLASS.as_ptr(),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hIcon: std::ptr::null_mut(),
                hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
            };
            RegisterClassW(&wc);
        }
        let ex_style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let hwnd = CreateWindowExW(
            ex_style,
            BALL_CLASS.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            44,
            44,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if !hwnd.is_null() {
            if register_ball_drop_target(hwnd) != S_OK {
                use windows_sys::Win32::UI::Shell::DragAcceptFiles;
                DragAcceptFiles(hwnd, 1);
            }
            BALL_HWND.store(hwnd as usize, Ordering::Relaxed);
            install_ball_win_event_hooks();
            SetTimer(hwnd, BALL_TIMER_ID, BALL_TIMER_FALLBACK_MS, None);
        }
        hwnd
    }
}

unsafe fn destroy_floating_ball() {
    use windows_sys::Win32::UI::WindowsAndMessaging::KillTimer;
    let hwnd = BALL_HWND.swap(0, Ordering::Relaxed) as HWND;
    if !hwnd.is_null() {
        unsafe {
            let _ = KillTimer(hwnd, BALL_TIMER_ID);
            let _ = KillTimer(hwnd, BALL_Z_RECHECK_TIMER_ID);
            remove_ball_win_event_hooks();
            let _ = windows_sys::Win32::System::Ole::RevokeDragDrop(hwnd);
            DestroyWindow(hwnd);
        }
    }
}

fn render_ball_layered(hwnd: HWND, size: i32, color: (u8, u8, u8), opacity: f32) {
    use windows_sys::Win32::Foundation::SIZE;
    use windows_sys::Win32::Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
        CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC,
        ReleaseDC, SelectObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{ULW_ALPHA, UpdateLayeredWindow};

    unsafe {
        let screen_dc = GetDC(std::ptr::null_mut());
        let mem_dc = CreateCompatibleDC(screen_dc);
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = size;
        bmi.bmiHeader.biHeight = -size; // top-down DIB
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbm = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if !hbm.is_null() && !bits.is_null() {
            let old = SelectObject(mem_dc, hbm);
            let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (size * size) as usize);
            let cx = (size as f32 - 1.0) * 0.5;
            let cy = cx;
            let r = (size as f32) * 0.5 - 1.0;
            let op = opacity.clamp(0.1, 1.0);
            let (cr, cg, cb) = (color.0 as f32, color.1 as f32, color.2 as f32);

            for y in 0..size {
                for x in 0..size {
                    let dx = x as f32 - cx;
                    let dy = y as f32 - cy;
                    let dist = (dx * dx + dy * dy).sqrt();
                    let edge = (r + 0.5 - dist).clamp(0.0, 1.0);
                    let a = (edge * op * 255.0).round().clamp(0.0, 255.0) as u32;
                    let idx = (y * size + x) as usize;
                    if a == 0 {
                        pixels[idx] = 0;
                    } else {
                        let factor = a as f32 / 255.0;
                        let pr = (cr * factor).round().clamp(0.0, 255.0) as u32;
                        let pg = (cg * factor).round().clamp(0.0, 255.0) as u32;
                        let pb = (cb * factor).round().clamp(0.0, 255.0) as u32;
                        pixels[idx] = (a << 24) | (pr << 16) | (pg << 8) | pb;
                    }
                }
            }

            let wnd_size = SIZE { cx: size, cy: size };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            UpdateLayeredWindow(
                hwnd,
                screen_dc,
                std::ptr::null(),
                &wnd_size,
                mem_dc,
                &pt_src,
                0,
                &blend,
                ULW_ALPHA,
            );
            SelectObject(mem_dc, old);
            DeleteObject(hbm);
        }
        DeleteDC(mem_dc);
        ReleaseDC(std::ptr::null_mut(), screen_dc);
    }
}

pub fn sync_floating_ball(
    enabled: bool,
    diameter: f32,
    color: (u8, u8, u8),
    opacity: f32,
    pos: Option<(i32, i32)>,
) -> Option<(i32, i32)> {
    use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
    use windows_sys::Win32::UI::WindowsAndMessaging::HWND_TOPMOST;

    BALL_ENABLED.store(enabled, Ordering::Relaxed);
    if !enabled {
        BALL_FULLSCREEN_HIDDEN.store(false, Ordering::Relaxed);
        let hwnd = BALL_HWND.load(Ordering::Relaxed) as HWND;
        if !hwnd.is_null() {
            unsafe { ShowWindow(hwnd, SW_HIDE); }
        }
        return None;
    }

    let hwnd = ensure_ball_window();
    if hwnd.is_null() {
        return None;
    }

    let scale = unsafe { (GetDpiForSystem() as f32 / 96.0).max(1.0) };
    let size = (diameter * scale).round().clamp(14.0, 240.0) as i32;
    if let Ok(mut st) = BALL_STATE.lock() {
        st.size = size;
    }

    let (x, y) = match pos {
        Some((px, py)) => clamp_ball_pos(px, py, size),
        None => default_ball_pos(size),
    };

    render_ball_layered(hwnd, size, color, opacity);
    let fullscreen = unsafe { is_foreground_fullscreen(hwnd) };
    let was_fullscreen = BALL_FULLSCREEN_HIDDEN.swap(fullscreen, Ordering::Relaxed);
    if fullscreen && !was_fullscreen {
        log::info("检测到全屏窗口，隐藏悬浮球并暂停置顶");
    } else if !fullscreen && was_fullscreen {
        log::info("退出全屏，恢复显示悬浮球");
    }
    unsafe {
        if fullscreen {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                x,
                y,
                size,
                size,
                SWP_NOACTIVATE,
            );
            ShowWindow(hwnd, SW_HIDE);
        } else {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                x,
                y,
                size,
                size,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            ShowWindow(hwnd, SW_SHOWNA);
        }
    }
    Some((x, y))
}

/// 返回 (cursor_x, cursor_y, work_left, work_top, work_right, work_bottom)（逻辑像素）。
pub fn cursor_and_work_area(at_cursor: Option<(i32, i32)>) -> (f32, f32, f32, f32, f32, f32) {
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    };
    use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;

    let pt = match at_cursor {
        Some((x, y)) => POINT { x, y },
        None => {
            let mut p = POINT { x: 0, y: 0 };
            unsafe { let _ = GetCursorPos(&mut p); }
            p
        }
    };
    let mut mi: MONITORINFO = unsafe { std::mem::zeroed() };
    mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    let work = unsafe {
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        if !mon.is_null() && GetMonitorInfoW(mon, &mut mi) != 0 {
            mi.rcWork
        } else {
            RECT { left: 0, top: 0, right: 1920, bottom: 1080 }
        }
    };
    let scale = unsafe { (GetDpiForSystem() as f32 / 96.0).max(1.0) };
    (
        pt.x as f32 / scale,
        pt.y as f32 / scale,
        work.left as f32 / scale,
        work.top as f32 / scale,
        work.right as f32 / scale,
        work.bottom as f32 / scale,
    )
}

pub(crate) fn dwm_disable_transitions(hwnd: HWND) {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    type DwmSetWindowAttributeFn = unsafe extern "system" fn(
        HWND,
        u32,
        *const std::ffi::c_void,
        u32,
    ) -> i32;
    const DWMWA_TRANSITIONS_FORCEDISABLED: u32 = 3;

    unsafe {
        let dll = wide("dwmapi.dll");
        let module = LoadLibraryW(dll.as_ptr());
        if module.is_null() {
            return;
        }
        if let Some(proc_addr) = GetProcAddress(module, b"DwmSetWindowAttribute\0".as_ptr()) {
            let func: DwmSetWindowAttributeFn = std::mem::transmute(proc_addr);
            let disable: i32 = 1;
            let _ = func(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED,
                &disable as *const i32 as *const std::ffi::c_void,
                std::mem::size_of::<i32>() as u32,
            );
        }
    }
}

fn find_exact_window_by_title(title: &str) -> HWND {
    struct Ctx {
        pid: u32,
        target: String,
        found: HWND,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> i32 {
        let ctx = unsafe { &mut *(lp as *mut Ctx) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid != ctx.pid { return 1; }
        let text = window_text_of(hwnd);
        if text == ctx.target {
            ctx.found = hwnd;
            return 0;
        }
        1
    }
    let mut ctx = Ctx {
        pid: unsafe { GetCurrentProcessId() },
        target: title.to_string(),
        found: std::ptr::null_mut(),
    };
    unsafe { EnumWindows(Some(cb), &mut ctx as *mut _ as isize) };
    ctx.found
}

/// 为独立快捷窗口去掉任务栏图标、禁用 DWM 开关动画并强制置顶。
pub fn apply_quick_window_style(title: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, HWND_TOPMOST};
    const WS_EX_APPWINDOW_ISIZE: isize = 0x0004_0000;
    const WS_EX_TOOLWINDOW_ISIZE: isize = 0x0000_0080;

    let hwnd = find_exact_window_by_title(title);
    if hwnd.is_null() {
        return false;
    }
    dwm_disable_transitions(hwnd);
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let new_ex = (ex | WS_EX_TOOLWINDOW_ISIZE) & !WS_EX_APPWINDOW_ISIZE;
        if new_ex != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex);
        }
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED | SWP_NOACTIVATE,
        );
    }
    true
}

/// 复用已创建的快捷窗口：调整位置/大小并无动画置顶显示。
pub fn show_quick_window(title: &str, x: f32, y: f32, width: f32, height: f32) -> bool {
    use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
    use windows_sys::Win32::UI::WindowsAndMessaging::HWND_TOPMOST;
    const SW_SHOW: i32 = 5;

    let hwnd = find_exact_window_by_title(title);
    if hwnd.is_null() {
        return false;
    }
    let scale = unsafe { (GetDpiForSystem() as f32 / 96.0).max(1.0) };
    let px = (x * scale).round() as i32;
    let py = (y * scale).round() as i32;
    let pw = (width * scale).round() as i32;
    let ph = (height * scale).round() as i32;
    unsafe {
        SetWindowPos(hwnd, HWND_TOPMOST, px, py, pw, ph, SWP_NOACTIVATE);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_hit_corners() {
        let r = RECT { left: 10, top: 10, right: 100, bottom: 100 };
        assert_eq!(hit_edge(10, 10, &r), HTTOPLEFT);
        assert_eq!(hit_edge(100, 100, &r), HTBOTTOMRIGHT);
        assert_eq!(hit_edge(55, 10, &r), HTTOP);
        assert_eq!(hit_edge(10, 55, &r), HTLEFT);
        assert_eq!(hit_edge(55, 55, &r), 0);
        assert_eq!(hit_edge(-100, -100, &r), 0);
    }

    #[test]
    fn dropfiles_layout() {
        // DROPFILES 头是 20 字节；fWide 在偏移 16（fNC 之后）。
        assert_eq!(std::mem::size_of::<windows_sys::Win32::UI::Shell::DROPFILES>(), 20);
    }

    #[test]
    fn fullscreen_monitor_rect_detection() {
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        // 无边框全屏（含浏览器 F11）正好覆盖显示器。
        assert!(window_covers_monitor(
            RECT { left: 0, top: 0, right: 1920, bottom: 1080 },
            mon
        ));
        // 窗口略微超出显示器边界时仍按覆盖处理。
        assert!(window_covers_monitor(
            RECT { left: -8, top: -8, right: 1928, bottom: 1088 },
            mon
        ));
        // 普通最大化给任务栏留空间，不判定为全屏。
        assert!(!window_covers_monitor(
            RECT { left: 0, top: 0, right: 1920, bottom: 1040 },
            mon
        ));
        // 副屏坐标独立比较。
        let mon2 = RECT { left: 1920, top: 0, right: 3840, bottom: 1080 };
        assert!(window_covers_monitor(
            RECT { left: 1920, top: 0, right: 3840, bottom: 1080 },
            mon2
        ));
        assert!(!window_covers_monitor(
            RECT { left: 0, top: 0, right: 1920, bottom: 1080 },
            mon2
        ));
    }

    #[test]
    fn desktop_and_taskbar_classes_are_excluded() {
        for name in ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"] {
            assert!(is_desktop_or_taskbar_class(name));
        }
        assert!(!is_desktop_or_taskbar_class("Chrome_WidgetWin_1"));
        assert!(!is_desktop_or_taskbar_class("UnityWndClass"));
    }
}
