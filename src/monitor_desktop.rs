//! 独立的单屏「显示桌面 / 还原窗口」模块。
//!
//! 仅依赖 Rust 标准库与 `windows-sys`，不依赖项目内其他业务模块，便于直接移植到其他 Windows Rust 项目。
//!
//! 工作方式：
//! 1. 由外部快捷键（如 `RegisterHotKey` 注册的 `alt+d`）调用 [`trigger`] 异步触发。
//! 2. 按 `GetCursorPos` + `MonitorFromPoint` 定位鼠标所在屏幕，按 `HMONITOR` 独立维护已收起窗口栈：
//!    - 该屏存在未最小化的普通应用窗口时：仅最小化该屏窗口并保存句柄列表；
//!    - 该屏已清空且存在历史记录时：仅还原该屏上次被最小化的窗口，并尽量保持原 Z-order 与最大化状态。

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::sync::mpsc::{Sender, channel};
    use std::sync::{Mutex, OnceLock};

    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromPoint, MonitorFromWindow,
    };
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::System::Threading::{
        AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, FLASHW_STOP, FLASHWINFO, FindWindowW, FlashWindowEx, GWL_EXSTYLE, GWL_STYLE,
        GetClassNameW, GetCursorPos, GetForegroundWindow, GetShellWindow, GetWindowLongPtrW,
        GetWindowPlacement, GetWindowRect, GetWindowThreadProcessId, HWND_TOP, IsIconic, IsWindow,
        IsWindowVisible, SW_MINIMIZE, SW_SHOWMAXIMIZED, SW_SHOWNOACTIVATE, SWP_ASYNCWINDOWPOS,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetForegroundWindow, SetWindowPos, ShowWindowAsync,
        WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED, WS_CHILD, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };

    const DWMWA_CLOAKED: u32 = 14;

    static WORKER_TX: OnceLock<Sender<()>> = OnceLock::new();
    static SAVED_BY_MONITOR: OnceLock<Mutex<HashMap<isize, Vec<isize>>>> = OnceLock::new();
    static LOGGER: OnceLock<fn(&str)> = OnceLock::new();

    type DwmGetWindowAttributeFn =
        unsafe extern "system" fn(HWND, u32, *mut c_void, u32) -> i32;
    type SetThreadDpiAwarenessContextFn = unsafe extern "system" fn(*mut c_void) -> *mut c_void;

    /// 可选注册日志回调（不依赖外部日志库，方便移植）。
    pub fn set_logger(logger: fn(&str)) {
        let _ = LOGGER.set(logger);
    }

    fn log_msg(msg: impl AsRef<str>) {
        if let Some(f) = LOGGER.get() {
            f(msg.as_ref());
        }
    }

    fn saved_map() -> &'static Mutex<HashMap<isize, Vec<isize>>> {
        SAVED_BY_MONITOR.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn worker_sender() -> &'static Sender<()> {
        WORKER_TX.get_or_init(|| {
            let (tx, rx) = channel::<()>();
            std::thread::Builder::new()
                .name("monitor-desktop-worker".into())
                .spawn(move || {
                    ensure_per_monitor_dpi_aware();
                    while rx.recv().is_ok() {
                        // 若短时间内连击多次，合并排队信号，避免重复抖动。
                        while rx.try_recv().is_ok() {}
                        toggle_cursor_monitor_desktop();
                    }
                })
                .expect("failed to spawn monitor-desktop worker thread");
            tx
        })
    }

    /// 异步触发一次“鼠标所在屏幕收起/还原”切换。
    pub fn trigger() {
        let _ = worker_sender().send(());
    }

    /// 退出清理占位（保留接口以便统一生命周期调用）。
    pub fn shutdown() {}

    /// 同步执行一次“鼠标所在屏幕收起/还原”。
    pub fn toggle_cursor_monitor_desktop() {
        ensure_per_monitor_dpi_aware();
        let mut pt = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut pt) } == 0 {
            return;
        }
        let target_mon: HMONITOR = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
        if target_mon.is_null() {
            return;
        }
        let target_windows = collect_visible_windows_on_monitor(target_mon);
        let mon_key = target_mon as isize;

        if !target_windows.is_empty() {
            // 先把前台焦点切回桌面宿主（Progman），防止被最小化的窗口让 Windows 自动把焦点跳到另一块屏幕。
            focus_desktop();
            for &raw_hwnd in &target_windows {
                unsafe {
                    ShowWindowAsync(raw_hwnd as HWND, SW_MINIMIZE);
                }
            }
            let count = target_windows.len();
            if let Ok(mut map) = saved_map().lock() {
                map.insert(mon_key, target_windows);
            }
            log_msg(format!(
                "单屏桌面：收起 cursor=({},{}) mon=0x{:x} count={}",
                pt.x, pt.y, mon_key as usize, count
            ));
            return;
        }

        let prev = saved_map()
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&mon_key));
        if let Some(list) = prev {
            let mut restored_items: Vec<(HWND, bool)> = Vec::new();
            // 第一步：统一用 SW_SHOWNOACTIVATE 退出最小化，避免后台窗口在未获前台授权时触发任务栏红色闪烁。
            for &raw_hwnd in list.iter().rev() {
                let hwnd = raw_hwnd as HWND;
                unsafe {
                    if IsWindow(hwnd) != 0 && IsIconic(hwnd) != 0 {
                        let was_max = will_restore_maximized(hwnd);
                        ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE);
                        restored_items.push((hwnd, was_max));
                    }
                }
            }
            if !restored_items.is_empty() {
                let hwnds: Vec<HWND> = restored_items.iter().map(|&(h, _)| h).collect();
                wait_until_restored(&hwnds, std::time::Duration::from_millis(120));

                // 第二步：恢复原本最大化的窗口（先授前台焦点再最大化，避免被前台锁定拦截）。
                for &(hwnd, was_max) in &restored_items {
                    if was_max && unsafe { IsWindow(hwnd) != 0 } {
                        focus_window(hwnd);
                        unsafe {
                            ShowWindowAsync(hwnd, SW_SHOWMAXIMIZED);
                        }
                    }
                }

                // 第三步：按原 Z-order 从底到顶重新对齐，并把焦点还给最顶层窗口。
                for &(hwnd, _) in &restored_items {
                    unsafe {
                        if IsWindow(hwnd) != 0 {
                            SetWindowPos(
                                hwnd,
                                HWND_TOP,
                                0,
                                0,
                                0,
                                0,
                                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
                            );
                            stop_taskbar_flash(hwnd);
                        }
                    }
                }
                if let Some(&(top, _)) = restored_items.last() {
                    focus_window(top);
                    stop_taskbar_flash(top);
                }
            }
            log_msg(format!(
                "单屏桌面：还原 cursor=({},{}) mon=0x{:x} restored={}",
                pt.x,
                pt.y,
                mon_key as usize,
                restored_items.len()
            ));
        } else {
            log_msg(format!(
                "单屏桌面：无可收起/还原窗口 cursor=({},{}) mon=0x{:x}",
                pt.x, pt.y, mon_key as usize
            ));
        }
    }

    fn will_restore_maximized(hwnd: HWND) -> bool {
        unsafe {
            let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
            wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
            GetWindowPlacement(hwnd, &mut wp) != 0 && (wp.flags & WPF_RESTORETOMAXIMIZED) != 0
        }
    }

    fn stop_taskbar_flash(hwnd: HWND) {
        unsafe {
            let mut info = FLASHWINFO {
                cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
                hwnd,
                dwFlags: FLASHW_STOP,
                uCount: 0,
                dwTimeout: 0,
            };
            let _ = FlashWindowEx(&mut info);
        }
    }

    fn wait_until_restored(hwnds: &[HWND], max_wait: std::time::Duration) {
        let start = std::time::Instant::now();
        while start.elapsed() < max_wait {
            let any_iconic = hwnds
                .iter()
                .any(|&h| unsafe { IsWindow(h) != 0 && IsIconic(h) != 0 });
            if !any_iconic {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// 把前台焦点平滑切回桌面（Progman），避免最小化当前屏全部窗口后焦点自动跳往副屏。
    fn focus_desktop() {
        unsafe {
            let mut shell = GetShellWindow();
            if shell.is_null() {
                let cls: Vec<u16> = "Progman\0".encode_utf16().collect();
                shell = FindWindowW(cls.as_ptr(), std::ptr::null());
            }
            if !shell.is_null() {
                focus_window(shell);
            }
        }
    }

    fn focus_window(target: HWND) {
        unsafe {
            if target.is_null() || IsWindow(target) == 0 {
                return;
            }
            let fg = GetForegroundWindow();
            if fg == target {
                return;
            }
            let cur_tid = GetCurrentThreadId();
            let fg_tid = if !fg.is_null() {
                GetWindowThreadProcessId(fg, std::ptr::null_mut())
            } else {
                0
            };
            let attached =
                fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, 1) != 0;
            let _ = SetForegroundWindow(target);
            if attached {
                let _ = AttachThreadInput(cur_tid, fg_tid, 0);
            }
        }
    }

    fn ensure_per_monitor_dpi_aware() {
        static FN: OnceLock<Option<SetThreadDpiAwarenessContextFn>> = OnceLock::new();
        let set_ctx = *FN.get_or_init(|| unsafe {
            let dll: Vec<u16> = "user32.dll\0".encode_utf16().collect();
            let hmod = GetModuleHandleW(dll.as_ptr());
            if hmod.is_null() {
                return None;
            }
            let proc = GetProcAddress(hmod, b"SetThreadDpiAwarenessContext\0".as_ptr());
            proc.map(|p| std::mem::transmute::<_, SetThreadDpiAwarenessContextFn>(p))
        });
        if let Some(f) = set_ctx {
            // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = (DPI_AWARENESS_CONTEXT)-4
            unsafe {
                let _ = f((-4isize) as *mut c_void);
            }
        }
    }

    fn collect_visible_windows_on_monitor(target_mon: HMONITOR) -> Vec<isize> {
        struct EnumCtx {
            target_mon: HMONITOR,
            self_pid: u32,
            shell_hwnd: HWND,
            dwm_get_attr: Option<DwmGetWindowAttributeFn>,
            result: Vec<isize>,
        }

        unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = unsafe { &mut *(lparam as *mut EnumCtx) };
            if hwnd.is_null() || hwnd == ctx.shell_hwnd {
                return 1;
            }
            if unsafe { IsWindowVisible(hwnd) } == 0 || unsafe { IsIconic(hwnd) } != 0 {
                return 1;
            }

            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
            if pid == 0 || pid == ctx.self_pid {
                return 1;
            }

            let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
            let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
            if !is_eligible_styles(style, ex_style) {
                return 1;
            }

            let class_name = window_class_name(hwnd);
            if is_excluded_class(&class_name) {
                return 1;
            }

            if let Some(dwm_fn) = ctx.dwm_get_attr {
                let mut cloaked: u32 = 0;
                let hr = unsafe {
                    dwm_fn(
                        hwnd,
                        DWMWA_CLOAKED,
                        (&mut cloaked as *mut u32).cast::<c_void>(),
                        std::mem::size_of::<u32>() as u32,
                    )
                };
                if hr >= 0 && cloaked != 0 {
                    return 1;
                }
            }

            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if unsafe { GetWindowRect(hwnd, &mut rect) } == 0
                || rect.right <= rect.left
                || rect.bottom <= rect.top
            {
                return 1;
            }

            let win_mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            if win_mon == ctx.target_mon {
                ctx.result.push(hwnd as isize);
            }
            1
        }

        let mut ctx = EnumCtx {
            target_mon,
            self_pid: unsafe { GetCurrentProcessId() },
            shell_hwnd: unsafe { GetShellWindow() },
            dwm_get_attr: load_dwm_get_window_attribute(),
            result: Vec::new(),
        };
        unsafe {
            EnumWindows(Some(enum_cb), (&mut ctx as *mut EnumCtx) as LPARAM);
        }
        ctx.result
    }

    #[inline]
    pub(super) fn is_eligible_styles(style: u32, ex_style: u32) -> bool {
        if (style & WS_CHILD) != 0 {
            return false;
        }
        // 跳过置顶悬浮窗（画中画、悬浮球、桌面小组件等）。
        if (ex_style & WS_EX_TOPMOST) != 0 {
            return false;
        }
        // 跳过工具窗与不激活浮层（除非显式声明 WS_EX_APPWINDOW）。
        let is_app = (ex_style & WS_EX_APPWINDOW) != 0;
        if !is_app && ((ex_style & WS_EX_TOOLWINDOW) != 0 || (ex_style & WS_EX_NOACTIVATE) != 0) {
            return false;
        }
        true
    }

    #[inline]
    pub(super) fn is_excluded_class(class_name: &str) -> bool {
        matches!(
            class_name,
            "Progman"
                | "WorkerW"
                | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "Windows.UI.Core.CoreWindow"
                | "NotifyIconOverflowWindow"
        )
    }

    fn window_class_name(hwnd: HWND) -> String {
        let mut buf = [0u16; 128];
        let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            return String::new();
        }
        let n = (len as usize).min(buf.len());
        String::from_utf16_lossy(&buf[..n])
    }

    fn load_dwm_get_window_attribute() -> Option<DwmGetWindowAttributeFn> {
        static FN: OnceLock<Option<DwmGetWindowAttributeFn>> = OnceLock::new();
        *FN.get_or_init(|| unsafe {
            let dll: Vec<u16> = "dwmapi.dll\0".encode_utf16().collect();
            let mut hmod = GetModuleHandleW(dll.as_ptr());
            if hmod.is_null() {
                hmod = LoadLibraryW(dll.as_ptr());
            }
            if hmod.is_null() {
                return None;
            }
            let proc = GetProcAddress(hmod, b"DwmGetWindowAttribute\0".as_ptr());
            proc.map(|p| std::mem::transmute::<_, DwmGetWindowAttributeFn>(p))
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn style_filters_exclude_tool_topmost_and_child_windows() {
            assert!(is_eligible_styles(0, 0));
            assert!(is_eligible_styles(0, WS_EX_APPWINDOW | WS_EX_TOOLWINDOW));
            assert!(!is_eligible_styles(WS_CHILD, 0));
            assert!(!is_eligible_styles(0, WS_EX_TOPMOST));
            assert!(!is_eligible_styles(0, WS_EX_TOOLWINDOW));
            assert!(!is_eligible_styles(0, WS_EX_NOACTIVATE));
        }

        #[test]
        fn class_filter_excludes_shell_and_desktop_hosts() {
            assert!(is_excluded_class("Progman"));
            assert!(is_excluded_class("WorkerW"));
            assert!(is_excluded_class("Shell_TrayWnd"));
            assert!(is_excluded_class("Shell_SecondaryTrayWnd"));
            assert!(is_excluded_class("Windows.UI.Core.CoreWindow"));
            assert!(!is_excluded_class("ApplicationFrameWindow"));
            assert!(!is_excluded_class("Chrome_WidgetWin_1"));
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn set_logger(_logger: fn(&str)) {}
    pub fn trigger() {}
    pub fn shutdown() {}
}

pub use imp::{set_logger, shutdown, trigger};
