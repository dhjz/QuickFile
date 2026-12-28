//! Windows 资源管理器（`explorer.exe`）空白处双击返回上一级模块。
//!
//! 工作机制：
//! 1. 仅在开关开启时启动轻量事件监听线程，通过 `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)`
//!    监听前台窗口切换：只有当前台窗口为 `CabinetWClass`（系统资源管理器）时才按需安装
//!    `WH_MOUSE_LL` 鼠标钩子；切到游戏（如 LOL）或其他应用时立即卸载，保持零鼠标钩子开销。
//! 2. 在钩子回调中根据系统双击时间/距离阈值识别左键双击，并异步投递给工作线程处理。
//! 3. 工作线程校验鼠标是否落在 `CabinetWClass`（不含桌面与文件对话框）的 `SHELLDLL_DefView`
//!    文件列表区域内，通过 UI Automation (`IUIAutomation::ElementFromPoint`) 确认命中空白处
//!    （`List` / `Pane`），并通过 `IShellWindows` 确认当前标签页为真实文件系统路径（`file://`），
//!    在「此电脑」等虚拟顶级页面不触发返回桌面。
//! 4. 命中后向当前前台资源管理器发送 `Alt + Up` 返回上一级目录。

#[cfg(windows)]
mod imp {
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::mpsc::{Sender, channel};
    use std::sync::{Mutex, OnceLock};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::Com::{
        CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance,
        CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetDoubleClickTime, GetKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput, VK_CONTROL, VK_MENU, VK_SHIFT, VK_UP,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, FindWindowExW, GA_ROOT, GetAncestor, GetClassNameW,
        GetForegroundWindow, GetMessageW, GetParent, GetSystemMetrics, HHOOK, IsWindowVisible,
        LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PostThreadMessageW, SM_CXDOUBLECLK, SM_CYDOUBLECLK,
        SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_MOUSE_LL, WM_LBUTTONUP,
        WM_QUIT, WindowFromPoint,
    };
    use windows_sys::core::GUID;

    const UIA_LIST_CONTROL_TYPE_ID: i32 = 50008;
    const UIA_PANE_CONTROL_TYPE_ID: i32 = 50033;

    const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
    const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
    const VT_I4: u16 = 3;

    const CLSID_CUI_AUTOMATION: GUID = GUID::from_u128(0xff48dba4_60ef_4201_aa87_54103eef594e);
    const IID_IUI_AUTOMATION: GUID = GUID::from_u128(0x30cbe57d_d9d0_452a_ab13_7ac5ac4825ee);
    const CLSID_SHELL_WINDOWS: GUID = GUID::from_u128(0x9ba05972_f6a8_11cf_a442_00a0c90a8f39);
    const IID_ISHELL_WINDOWS: GUID = GUID::from_u128(0x85cb6900_4d95_11cf_960c_0080c7f4ee85);
    const IID_IWEB_BROWSER2: GUID = GUID::from_u128(0xd30c1661_cdaf_11d0_8a3e_00c04fc9e26e);
    const IID_ISERVICE_PROVIDER: GUID = GUID::from_u128(0x6d5140c1_7436_11ce_8034_00aa006009fa);
    const SID_STOP_LEVEL_BROWSER: GUID = GUID::from_u128(0x4c96be40_915c_11cf_99d3_00aa004ae837);
    const IID_ISHELL_BROWSER: GUID = GUID::from_u128(0x000214e2_0000_0000_c000_000000000046);
    const IID_IDATA_OBJECT: GUID = GUID::from_u128(0x0000010e_0000_0000_c000_000000000046);
    const SVGIO_SELECTION: u32 = 1;
    const SWC_DESKTOP: i32 = 8;
    const SWFO_NEEDDISPATCH: i32 = 1;

    type SetThreadDpiAwarenessContextFn = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
    type WinEventProc = unsafe extern "system" fn(
        *mut c_void,
        u32,
        HWND,
        i32,
        i32,
        u32,
        u32,
    );
    type SetWinEventHookFn = unsafe extern "system" fn(
        u32,
        u32,
        *mut c_void,
        Option<WinEventProc>,
        u32,
        u32,
        u32,
    ) -> *mut c_void;
    type UnhookWinEventFn = unsafe extern "system" fn(*mut c_void) -> i32;
    type SysFreeStringFn = unsafe extern "system" fn(*mut u16);
    type SysStringLenFn = unsafe extern "system" fn(*const u16) -> u32;

    #[repr(C)]
    struct VariantI4 {
        vt: u16,
        r1: u16,
        r2: u16,
        r3: u16,
        l_val: i32,
        pad: [u8; 12],
    }

    #[repr(C)]
    struct IUnknownVtbl {
        query_interface:
            unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    #[repr(C)]
    struct IUIAutomationVtbl {
        base: IUnknownVtbl,
        compare_elements: *const c_void,
        compare_runtime_ids: *const c_void,
        get_root_element: *const c_void,
        element_from_handle: *const c_void,
        element_from_point:
            unsafe extern "system" fn(*mut c_void, POINT, *mut *mut c_void) -> i32,
    }

    #[repr(C)]
    struct IUIAutomationElementVtbl {
        base: IUnknownVtbl,
        set_focus: *const c_void,
        get_runtime_id: *const c_void,
        find_first: *const c_void,
        find_all: *const c_void,
        find_first_build_cache: *const c_void,
        find_all_build_cache: *const c_void,
        build_updated_cache: *const c_void,
        get_current_property_value: *const c_void,
        get_current_property_value_ex: *const c_void,
        get_cached_property_value: *const c_void,
        get_cached_property_value_ex: *const c_void,
        get_current_pattern_as: *const c_void,
        get_cached_pattern_as: *const c_void,
        get_current_pattern: *const c_void,
        get_cached_pattern: *const c_void,
        get_cached_parent: *const c_void,
        get_cached_children: *const c_void,
        get_current_process_id: *const c_void,
        get_current_control_type: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32,
    }

    #[repr(C)]
    struct IShellWindowsVtbl {
        base: IUnknownVtbl,
        get_type_info_count: *const c_void,
        get_type_info: *const c_void,
        get_ids_of_names: *const c_void,
        invoke: *const c_void,
        get_count: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32,
        item: unsafe extern "system" fn(*mut c_void, VariantI4, *mut *mut c_void) -> i32,
        new_enum: *const c_void,
        register: *const c_void,
        register_pending: *const c_void,
        revoke: *const c_void,
        on_navigate: *const c_void,
        on_activated: *const c_void,
        find_window_sw: unsafe extern "system" fn(
            *mut c_void,
            *const VariantI4,
            *const VariantI4,
            i32,
            *mut i32,
            i32,
            *mut *mut c_void,
        ) -> i32,
    }

    #[repr(C)]
    struct IWebBrowser2Vtbl {
        base: IUnknownVtbl,
        get_type_info_count: *const c_void,
        get_type_info: *const c_void,
        get_ids_of_names: *const c_void,
        invoke: *const c_void,
        go_back: *const c_void,
        go_forward: *const c_void,
        go_home: *const c_void,
        go_search: *const c_void,
        navigate: *const c_void,
        refresh: *const c_void,
        refresh2: *const c_void,
        stop: *const c_void,
        get_application: *const c_void,
        get_parent: *const c_void,
        get_container: *const c_void,
        get_document: *const c_void,
        get_top_level_container: *const c_void,
        get_type: *const c_void,
        get_left: *const c_void,
        put_left: *const c_void,
        get_top: *const c_void,
        put_top: *const c_void,
        get_width: *const c_void,
        put_width: *const c_void,
        get_height: *const c_void,
        put_height: *const c_void,
        get_location_name: *const c_void,
        get_location_url: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32,
    }

    #[repr(C)]
    struct IServiceProviderVtbl {
        base: IUnknownVtbl,
        query_service: unsafe extern "system" fn(
            *mut c_void,
            *const GUID,
            *const GUID,
            *mut *mut c_void,
        ) -> i32,
    }

    #[repr(C)]
    struct IShellBrowserVtbl {
        base: IUnknownVtbl,
        get_window: *const c_void,
        context_sensitive_help: *const c_void,
        insert_menus_sb: *const c_void,
        set_menu_sb: *const c_void,
        remove_menus_sb: *const c_void,
        set_status_text_sb: *const c_void,
        enable_modeless_sb: *const c_void,
        translate_accelerator_sb: *const c_void,
        browse_object: *const c_void,
        get_view_state_stream: *const c_void,
        get_control_window: *const c_void,
        send_control_msg: *const c_void,
        query_active_shell_view:
            unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32,
    }

    #[repr(C)]
    struct IShellViewVtbl {
        base: IUnknownVtbl,
        get_window: unsafe extern "system" fn(*mut c_void, *mut HWND) -> i32,
        context_sensitive_help: *const c_void,
        translate_accelerator: *const c_void,
        enable_modeless: *const c_void,
        ui_activate: *const c_void,
        refresh: *const c_void,
        create_view_window: *const c_void,
        destroy_view_window: *const c_void,
        get_current_info: *const c_void,
        add_property_sheet_pages: *const c_void,
        save_view_state: *const c_void,
        select_item: *const c_void,
        get_item_object: unsafe extern "system" fn(
            *mut c_void,
            u32,
            *const GUID,
            *mut *mut c_void,
        ) -> i32,
    }

    #[derive(Clone, Copy)]
    struct ClickRecord {
        time_ms: u32,
        x: i32,
        y: i32,
    }

    thread_local! {
        // 仅在 hook 线程创建/读取/销毁，确保按需挂钩无锁、无竞态。
        static THREAD_MOUSE_HOOK: Cell<HHOOK> = const { Cell::new(std::ptr::null_mut()) };
    }

    static ENABLED: AtomicBool = AtomicBool::new(false);
    static HOOK_THREAD_ID: AtomicU32 = AtomicU32::new(0);
    static WORKER_TX: OnceLock<Sender<POINT>> = OnceLock::new();
    static LAST_CLICK: Mutex<Option<ClickRecord>> = Mutex::new(None);
    static HOOK_LIFECYCLE: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
    static LOGGER: OnceLock<fn(&str)> = OnceLock::new();

    /// 注册日志回调。
    pub fn set_logger(logger: fn(&str)) {
        let _ = LOGGER.set(logger);
    }

    fn log_msg(msg: impl AsRef<str>) {
        if let Some(f) = LOGGER.get() {
            f(msg.as_ref());
        }
    }

    fn worker_sender() -> &'static Sender<POINT> {
        WORKER_TX.get_or_init(|| {
            let (tx, rx) = channel::<POINT>();
            std::thread::Builder::new()
                .name("explorer-up-worker".into())
                .spawn(move || {
                    ensure_per_monitor_dpi_aware();
                    let hr =
                        unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
                    let uia = create_uia();
                    while let Ok(pt) = rx.recv() {
                        let mut latest = pt;
                        while let Ok(next) = rx.try_recv() {
                            latest = next;
                        }
                        handle_double_click(uia, latest);
                    }
                    if !uia.is_null() {
                        unsafe { release_com(uia) };
                    }
                    if hr >= 0 {
                        unsafe { CoUninitialize() };
                    }
                })
                .expect("failed to spawn explorer-up worker thread");
            tx
        })
    }

    /// 启用或禁用“资源管理器空白处双击返回上一级”。
    pub fn set_enabled(enabled: bool) {
        let prev = ENABLED.swap(enabled, Ordering::SeqCst);
        if prev == enabled {
            return;
        }
        if enabled {
            let _ = worker_sender();
            start_hook_thread();
        } else {
            stop_hook_thread();
        }
    }

    /// 退出时卸载钩子线程。
    pub fn shutdown() {
        ENABLED.store(false, Ordering::SeqCst);
        stop_hook_thread();
    }

    fn start_hook_thread() {
        let Ok(mut guard) = HOOK_LIFECYCLE.lock() else { return };
        if guard.is_some() {
            return;
        }
        let handle = std::thread::Builder::new()
            .name("explorer-up-hook".into())
            .spawn(|| {
                ensure_per_monitor_dpi_aware();
                let tid = unsafe { GetCurrentThreadId() };
                HOOK_THREAD_ID.store(tid, Ordering::SeqCst);

                let win_event_hook = install_foreground_event_hook();
                if win_event_hook.is_null() {
                    // 退化兜底：若事件钩子安装失败，仍直接安装鼠标钩子。
                    ensure_mouse_hook(true);
                } else {
                    sync_mouse_hook_for_foreground();
                }

                log_msg("资源管理器空白双击：已启用（按需挂钩）");
                let mut msg: MSG = unsafe { std::mem::zeroed() };
                while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
                    unsafe {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                ensure_mouse_hook(false);
                if !win_event_hook.is_null() {
                    unhook_win_event(win_event_hook);
                }
                HOOK_THREAD_ID.store(0, Ordering::SeqCst);
                log_msg("资源管理器空白双击：已停用");
            })
            .ok();
        *guard = handle;
    }

    fn stop_hook_thread() {
        let tid = HOOK_THREAD_ID.load(Ordering::SeqCst);
        if tid != 0 {
            unsafe { PostThreadMessageW(tid, WM_QUIT, 0, 0) };
        }
        if let Ok(mut guard) = HOOK_LIFECYCLE.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
        if let Ok(mut last) = LAST_CLICK.lock() {
            *last = None;
        }
    }

    unsafe extern "system" fn win_event_proc(
        _hook: *mut c_void,
        _event: u32,
        _hwnd: HWND,
        _id_object: i32,
        _id_child: i32,
        _event_thread: u32,
        _event_time: u32,
    ) {
        if ENABLED.load(Ordering::Relaxed) {
            sync_mouse_hook_for_foreground();
        }
    }

    fn sync_mouse_hook_for_foreground() {
        let fg = unsafe { GetForegroundWindow() };
        let is_explorer = !fg.is_null() && class_name(fg) == "CabinetWClass";
        ensure_mouse_hook(is_explorer);
    }

    fn ensure_mouse_hook(want: bool) {
        THREAD_MOUSE_HOOK.with(|cell| {
            let cur = cell.get();
            if want && cur.is_null() {
                let hmod = unsafe { GetModuleHandleW(std::ptr::null()) };
                let hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_ll_proc), hmod, 0) };
                if !hook.is_null() {
                    cell.set(hook);
                    log_msg("资源管理器空白双击：切入资源管理器，已挂载鼠标监听");
                } else {
                    log_msg("资源管理器空白双击：挂载鼠标监听失败");
                }
            } else if !want && !cur.is_null() {
                unsafe { UnhookWindowsHookEx(cur) };
                cell.set(std::ptr::null_mut());
                if let Ok(mut last) = LAST_CLICK.try_lock() {
                    *last = None;
                }
                log_msg("资源管理器空白双击：离开资源管理器，已卸载鼠标监听");
            }
        });
    }

    unsafe extern "system" fn mouse_ll_proc(
        code: i32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if code >= 0 && ENABLED.load(Ordering::Relaxed) && wparam as u32 == WM_LBUTTONUP {
            let ms = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
            if (ms.flags & LLMHF_INJECTED) == 0 && !any_modifier_down() {
                let max_dt = unsafe { GetDoubleClickTime() };
                let max_dx = (unsafe { GetSystemMetrics(SM_CXDOUBLECLK) } / 2).max(2);
                let max_dy = (unsafe { GetSystemMetrics(SM_CYDOUBLECLK) } / 2).max(2);
                let cur = ClickRecord {
                    time_ms: ms.time,
                    x: ms.pt.x,
                    y: ms.pt.y,
                };
                let mut triggered = false;
                if let Ok(mut guard) = LAST_CLICK.try_lock() {
                    if let Some(prev) = *guard {
                        if is_double_click(prev, cur, max_dt, max_dx, max_dy) {
                            *guard = None;
                            triggered = true;
                        } else {
                            *guard = Some(cur);
                        }
                    } else {
                        *guard = Some(cur);
                    }
                }
                if triggered {
                    let _ = worker_sender().send(ms.pt);
                }
            }
        }
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
    }

    fn is_double_click(
        prev: ClickRecord,
        cur: ClickRecord,
        max_dt_ms: u32,
        max_dx: i32,
        max_dy: i32,
    ) -> bool {
        let dt = cur.time_ms.wrapping_sub(prev.time_ms);
        dt <= max_dt_ms
            && (cur.x - prev.x).abs() <= max_dx
            && (cur.y - prev.y).abs() <= max_dy
    }

    fn any_modifier_down() -> bool {
        unsafe {
            GetKeyState(VK_CONTROL as i32) < 0
                || GetKeyState(VK_SHIFT as i32) < 0
                || GetKeyState(VK_MENU as i32) < 0
        }
    }

    fn handle_double_click(uia: *mut c_void, pt: POINT) {
        if !ENABLED.load(Ordering::Relaxed) {
            return;
        }
        let hwnd = unsafe { WindowFromPoint(pt) };
        if hwnd.is_null() {
            return;
        }
        let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
        if root.is_null() {
            return;
        }
        if class_name(root) != "CabinetWClass" {
            return;
        }
        let fg = unsafe { GetForegroundWindow() };
        if fg.is_null() || unsafe { GetAncestor(fg, GA_ROOT) } != root {
            return;
        }
        let Some(def_view) = find_explorer_def_view(hwnd, root) else {
            return;
        };
        if !is_blank_point_via_uia(uia, pt) {
            return;
        }
        if !is_filesystem_location(def_view) {
            return;
        }
        send_alt_up();
    }

    /// 确认鼠标下的控件位于 `SHELLDLL_DefView` 文件视图内，并返回该 `SHELLDLL_DefView` 句柄。
    fn find_explorer_def_view(hwnd: HWND, root: HWND) -> Option<HWND> {
        let leaf_class = class_name(hwnd);
        if !matches!(leaf_class.as_str(), "DirectUIHWND" | "SysListView32") {
            return None;
        }
        let mut cur = unsafe { GetParent(hwnd) };
        while !cur.is_null() && cur != root {
            if class_name(cur) == "SHELLDLL_DefView" {
                return Some(cur);
            }
            cur = unsafe { GetParent(cur) };
        }
        None
    }

    fn is_blank_point_via_uia(uia: *mut c_void, pt: POINT) -> bool {
        if uia.is_null() {
            return false;
        }
        let vtbl = unsafe { &*(*(uia as *const *const IUIAutomationVtbl)) };
        let mut elem: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { (vtbl.element_from_point)(uia, pt, &mut elem) };
        if hr < 0 || elem.is_null() {
            return false;
        }
        let elem_vtbl = unsafe { &*(*(elem as *const *const IUIAutomationElementVtbl)) };
        let mut control_type: i32 = 0;
        let hr_ct = unsafe { (elem_vtbl.get_current_control_type)(elem, &mut control_type) };
        unsafe { release_com(elem) };
        if hr_ct < 0 {
            return false;
        }
        matches!(control_type, UIA_LIST_CONTROL_TYPE_ID | UIA_PANE_CONTROL_TYPE_ID)
    }

    /// 通过 `IShellWindows` 匹配当前 `SHELLDLL_DefView` 所属标签页，
    /// 仅当 `LocationURL` 为 `file://`（真实文件夹/盘符/压缩包/网络共享）时返回 `true`；
    /// 在「此电脑」「主页」「桌面」「回收站」等虚拟顶级页返回 `false`，避免上跳到桌面。
    fn is_filesystem_location(def_view: HWND) -> bool {
        let mut sw: *mut c_void = std::ptr::null_mut();
        let hr = unsafe {
            CoCreateInstance(
                &CLSID_SHELL_WINDOWS,
                std::ptr::null_mut(),
                CLSCTX_ALL,
                &IID_ISHELL_WINDOWS,
                &mut sw,
            )
        };
        if hr < 0 || sw.is_null() {
            return false;
        }

        let sw_vtbl = unsafe { &*(*(sw as *const *const IShellWindowsVtbl)) };
        let mut count: i32 = 0;
        let mut matched_is_fs = false;
        if unsafe { (sw_vtbl.get_count)(sw, &mut count) } >= 0 && count > 0 {
            for idx in 0..count {
                let var = VariantI4 {
                    vt: VT_I4,
                    r1: 0,
                    r2: 0,
                    r3: 0,
                    l_val: idx,
                    pad: [0; 12],
                };
                let mut disp: *mut c_void = std::ptr::null_mut();
                if unsafe { (sw_vtbl.item)(sw, var, &mut disp) } < 0 || disp.is_null() {
                    continue;
                }
                let matched = match_tab_and_check_fs(disp, def_view);
                unsafe { release_com(disp) };
                if let Some(is_fs) = matched {
                    matched_is_fs = is_fs;
                    break;
                }
            }
        }
        unsafe { release_com(sw) };
        matched_is_fs
    }

    fn match_tab_and_check_fs(disp: *mut c_void, def_view: HWND) -> Option<bool> {
        let unk_vtbl = unsafe { &*(*(disp as *const *const IUnknownVtbl)) };

        // 1. 检查该 ShellWindow 当前激活视图是否为目标 SHELLDLL_DefView。
        let mut sp: *mut c_void = std::ptr::null_mut();
        if unsafe { (unk_vtbl.query_interface)(disp, &IID_ISERVICE_PROVIDER, &mut sp) } < 0
            || sp.is_null()
        {
            return None;
        }
        let sp_vtbl = unsafe { &*(*(sp as *const *const IServiceProviderVtbl)) };
        let mut sb: *mut c_void = std::ptr::null_mut();
        let hr_sb = unsafe {
            (sp_vtbl.query_service)(sp, &SID_STOP_LEVEL_BROWSER, &IID_ISHELL_BROWSER, &mut sb)
        };
        unsafe { release_com(sp) };
        if hr_sb < 0 || sb.is_null() {
            return None;
        }

        let sb_vtbl = unsafe { &*(*(sb as *const *const IShellBrowserVtbl)) };
        let mut sv: *mut c_void = std::ptr::null_mut();
        let hr_sv = unsafe { (sb_vtbl.query_active_shell_view)(sb, &mut sv) };
        unsafe { release_com(sb) };
        if hr_sv < 0 || sv.is_null() {
            return None;
        }

        let sv_vtbl = unsafe { &*(*(sv as *const *const IShellViewVtbl)) };
        let mut view_hwnd: HWND = std::ptr::null_mut();
        let hr_hwnd = unsafe { (sv_vtbl.get_window)(sv, &mut view_hwnd) };
        unsafe { release_com(sv) };
        if hr_hwnd < 0 || view_hwnd != def_view {
            return None;
        }

        // 2. 读取当前标签页的 LocationURL。
        let mut wb: *mut c_void = std::ptr::null_mut();
        if unsafe { (unk_vtbl.query_interface)(disp, &IID_IWEB_BROWSER2, &mut wb) } < 0
            || wb.is_null()
        {
            return Some(false);
        }
        let wb_vtbl = unsafe { &*(*(wb as *const *const IWebBrowser2Vtbl)) };
        let mut bstr: *mut u16 = std::ptr::null_mut();
        let hr_url = unsafe { (wb_vtbl.get_location_url)(wb, &mut bstr) };
        unsafe { release_com(wb) };
        if hr_url < 0 || bstr.is_null() {
            return Some(false);
        }
        let url = bstr_to_string_and_free(bstr);
        Some(is_filesystem_url(&url))
    }

    fn is_filesystem_url(url: &str) -> bool {
        url.get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"))
    }

    fn bstr_to_string_and_free(bstr: *mut u16) -> String {
        if bstr.is_null() {
            return String::new();
        }
        let mut out = String::new();
        if let Ok(oleaut) = load_dll("oleaut32.dll\0") {
            let len_fn = unsafe { GetProcAddress(oleaut, b"SysStringLen\0".as_ptr()) };
            let free_fn = unsafe { GetProcAddress(oleaut, b"SysFreeString\0".as_ptr()) };
            if let Some(f) = len_fn {
                let sys_len: SysStringLenFn = unsafe { std::mem::transmute(f) };
                let len = unsafe { sys_len(bstr) } as usize;
                if len > 0 {
                    let slice = unsafe { std::slice::from_raw_parts(bstr, len) };
                    out = String::from_utf16_lossy(slice);
                }
            }
            if let Some(f) = free_fn {
                let sys_free: SysFreeStringFn = unsafe { std::mem::transmute(f) };
                unsafe { sys_free(bstr) };
            }
        }
        out
    }

    fn send_alt_up() {
        let inputs = [
            key_input(VK_MENU, 0),
            key_input(VK_UP, KEYEVENTF_EXTENDEDKEY),
            key_input(VK_UP, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
            key_input(VK_MENU, KEYEVENTF_KEYUP),
        ];
        unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                size_of::<INPUT>() as i32,
            );
        }
    }

    fn key_input(vk: u16, flags: u32) -> INPUT {
        INPUT {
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
        }
    }

    fn create_uia() -> *mut c_void {
        let mut uia: *mut c_void = std::ptr::null_mut();
        let hr = unsafe {
            CoCreateInstance(
                &CLSID_CUI_AUTOMATION,
                std::ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_IUI_AUTOMATION,
                &mut uia,
            )
        };
        if hr < 0 {
            log_msg(format!(
                "资源管理器空白双击：初始化 UIAutomation 失败 (0x{:08x})",
                hr as u32
            ));
            return std::ptr::null_mut();
        }
        uia
    }

    unsafe fn release_com(obj: *mut c_void) {
        if obj.is_null() {
            return;
        }
        let vtbl = unsafe { &*(*(obj as *const *const IUnknownVtbl)) };
        unsafe { (vtbl.release)(obj) };
    }

    fn class_name(hwnd: HWND) -> String {
        let mut buf = [0u16; 128];
        let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..len as usize])
    }

    fn install_foreground_event_hook() -> *mut c_void {
        let Ok(user32) = load_dll("user32.dll\0") else {
            return std::ptr::null_mut();
        };
        let proc = unsafe { GetProcAddress(user32, b"SetWinEventHook\0".as_ptr()) };
        let Some(f) = proc else {
            return std::ptr::null_mut();
        };
        let func: SetWinEventHookFn = unsafe { std::mem::transmute(f) };
        unsafe {
            func(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                std::ptr::null_mut(),
                Some(win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        }
    }

    fn unhook_win_event(hook: *mut c_void) {
        let Ok(user32) = load_dll("user32.dll\0") else { return };
        let proc = unsafe { GetProcAddress(user32, b"UnhookWinEvent\0".as_ptr()) };
        if let Some(f) = proc {
            let func: UnhookWinEventFn = unsafe { std::mem::transmute(f) };
            unsafe {
                let _ = func(hook);
            }
        }
    }

    /// 判断窗口是否为资源管理器或桌面。
    pub fn is_explorer_or_desktop(hwnd: HWND) -> bool {
        if hwnd.is_null() {
            return false;
        }
        let mut buf = [0u16; 64];
        let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            return false;
        }
        let cls = String::from_utf16_lossy(&buf[..len as usize]);
        matches!(cls.as_str(), "CabinetWClass" | "ExploreWClass" | "Progman" | "WorkerW")
    }

    fn find_active_def_view(fg: HWND) -> HWND {
        let tab_cls: Vec<u16> = "ShellTabWindowClass\0".encode_utf16().collect();
        let def_cls: Vec<u16> = "SHELLDLL_DefView\0".encode_utf16().collect();
        unsafe {
            let mut tab = FindWindowExW(fg, std::ptr::null_mut(), tab_cls.as_ptr(), std::ptr::null());
            while !tab.is_null() {
                if IsWindowVisible(tab) != 0 {
                    let dv = FindWindowExW(tab, std::ptr::null_mut(), def_cls.as_ptr(), std::ptr::null());
                    if !dv.is_null() {
                        return dv;
                    }
                }
                tab = FindWindowExW(fg, tab, tab_cls.as_ptr(), std::ptr::null());
            }
            FindWindowExW(fg, std::ptr::null_mut(), def_cls.as_ptr(), std::ptr::null())
        }
    }

    unsafe fn read_selection_from_disp(disp: *mut c_void, match_view: Option<HWND>) -> Option<Vec<String>> {
        let unk_vtbl = unsafe { &*(*(disp as *const *const IUnknownVtbl)) };
        let mut sp: *mut c_void = std::ptr::null_mut();
        if unsafe { (unk_vtbl.query_interface)(disp, &IID_ISERVICE_PROVIDER, &mut sp) } < 0 || sp.is_null() {
            return None;
        }
        let sp_vtbl = unsafe { &*(*(sp as *const *const IServiceProviderVtbl)) };
        let mut sb: *mut c_void = std::ptr::null_mut();
        let hr_sb = unsafe { (sp_vtbl.query_service)(sp, &SID_STOP_LEVEL_BROWSER, &IID_ISHELL_BROWSER, &mut sb) };
        unsafe { release_com(sp) };
        if hr_sb < 0 || sb.is_null() {
            return None;
        }
        let sb_vtbl = unsafe { &*(*(sb as *const *const IShellBrowserVtbl)) };
        let mut sv: *mut c_void = std::ptr::null_mut();
        let hr_sv = unsafe { (sb_vtbl.query_active_shell_view)(sb, &mut sv) };
        unsafe { release_com(sb) };
        if hr_sv < 0 || sv.is_null() {
            return None;
        }
        let sv_vtbl = unsafe { &*(*(sv as *const *const IShellViewVtbl)) };
        if let Some(target_view) = match_view {
            let mut view_hwnd: HWND = std::ptr::null_mut();
            let hr_hwnd = unsafe { (sv_vtbl.get_window)(sv, &mut view_hwnd) };
            if hr_hwnd < 0 || view_hwnd != target_view {
                unsafe { release_com(sv) };
                return None;
            }
        }
        let mut data_obj: *mut c_void = std::ptr::null_mut();
        let hr_obj = unsafe { (sv_vtbl.get_item_object)(sv, SVGIO_SELECTION, &IID_IDATA_OBJECT, &mut data_obj) };
        unsafe { release_com(sv) };
        if hr_obj < 0 || data_obj.is_null() {
            return Some(Vec::new());
        }
        let paths = unsafe { crate::win::read_drop_paths(data_obj) };
        unsafe { release_com(data_obj) };
        Some(paths)
    }

    /// 静默读取当前资源管理器标签页或桌面选中的文件路径列表（不触碰剪贴板）。
    pub fn foreground_selected_files(fg: HWND) -> Vec<String> {
        if fg.is_null() {
            return Vec::new();
        }
        let mut buf = [0u16; 64];
        let len = unsafe { GetClassNameW(fg, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            return Vec::new();
        }
        let cls = String::from_utf16_lossy(&buf[..len as usize]);
        let is_desktop = matches!(cls.as_str(), "Progman" | "WorkerW");
        let is_explorer = matches!(cls.as_str(), "CabinetWClass" | "ExploreWClass");
        if !is_desktop && !is_explorer {
            return Vec::new();
        }

        let hr_init = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
        let mut out = Vec::new();
        let mut sw: *mut c_void = std::ptr::null_mut();
        let hr = unsafe {
            CoCreateInstance(
                &CLSID_SHELL_WINDOWS,
                std::ptr::null_mut(),
                CLSCTX_ALL,
                &IID_ISHELL_WINDOWS,
                &mut sw,
            )
        };
        if hr >= 0 && !sw.is_null() {
            let sw_vtbl = unsafe { &*(*(sw as *const *const IShellWindowsVtbl)) };
            if is_desktop {
                let loc = VariantI4 { vt: VT_I4, r1: 0, r2: 0, r3: 0, l_val: 0, pad: [0; 12] };
                let empty = VariantI4 { vt: 0, r1: 0, r2: 0, r3: 0, l_val: 0, pad: [0; 12] };
                let mut desk_hwnd: i32 = 0;
                let mut disp: *mut c_void = std::ptr::null_mut();
                if unsafe {
                    (sw_vtbl.find_window_sw)(
                        sw,
                        &loc,
                        &empty,
                        SWC_DESKTOP,
                        &mut desk_hwnd,
                        SWFO_NEEDDISPATCH,
                        &mut disp,
                    )
                } >= 0
                    && !disp.is_null()
                {
                    if let Some(paths) = unsafe { read_selection_from_disp(disp, None) } {
                        out = paths;
                    }
                    unsafe { release_com(disp) };
                }
            } else {
                let def_view = find_active_def_view(fg);
                if !def_view.is_null() {
                    let mut count: i32 = 0;
                    if unsafe { (sw_vtbl.get_count)(sw, &mut count) } >= 0 && count > 0 {
                        for idx in 0..count {
                            let var = VariantI4 { vt: VT_I4, r1: 0, r2: 0, r3: 0, l_val: idx, pad: [0; 12] };
                            let mut disp: *mut c_void = std::ptr::null_mut();
                            if unsafe { (sw_vtbl.item)(sw, var, &mut disp) } < 0 || disp.is_null() {
                                continue;
                            }
                            let matched = unsafe { read_selection_from_disp(disp, Some(def_view)) };
                            unsafe { release_com(disp) };
                            if let Some(paths) = matched {
                                out = paths;
                                break;
                            }
                        }
                    }
                }
            }
            unsafe { release_com(sw) };
        }
        if hr_init == 0 || hr_init == 1 {
            unsafe { CoUninitialize() };
        }
        out
    }

    fn ensure_per_monitor_dpi_aware() {
        let Ok(user32) = load_dll("user32.dll\0") else { return };
        let proc = unsafe { GetProcAddress(user32, b"SetThreadDpiAwarenessContext\0".as_ptr()) };
        if let Some(f) = proc {
            let func: SetThreadDpiAwarenessContextFn = unsafe { std::mem::transmute(f) };
            unsafe {
                let _ = func((-4isize) as *mut c_void);
            }
        }
    }

    fn load_dll(ascii_nul: &str) -> Result<*mut c_void, ()> {
        let wide: Vec<u16> = ascii_nul.encode_utf16().collect();
        let h = unsafe { LoadLibraryW(wide.as_ptr()) };
        if h.is_null() { Err(()) } else { Ok(h) }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn double_click_threshold_checks_time_and_distance() {
            let p1 = ClickRecord { time_ms: 1000, x: 500, y: 400 };
            let p2_ok = ClickRecord { time_ms: 1250, x: 502, y: 399 };
            let p2_slow = ClickRecord { time_ms: 1600, x: 500, y: 400 };
            let p2_far = ClickRecord { time_ms: 1100, x: 520, y: 400 };
            assert!(is_double_click(p1, p2_ok, 500, 4, 4));
            assert!(!is_double_click(p1, p2_slow, 500, 4, 4));
            assert!(!is_double_click(p1, p2_far, 500, 4, 4));
        }

        #[test]
        fn double_click_handles_tick_wraparound() {
            let p1 = ClickRecord { time_ms: u32::MAX - 50, x: 100, y: 100 };
            let p2 = ClickRecord { time_ms: 100, x: 101, y: 100 };
            assert!(is_double_click(p1, p2, 500, 4, 4));
        }

        #[test]
        fn filesystem_url_accepts_file_and_rejects_virtual_roots() {
            assert!(is_filesystem_url("file:///C:/"));
            assert!(is_filesystem_url("FILE:///D:/rust/workspace"));
            assert!(is_filesystem_url("file://server/share/dir"));
            assert!(!is_filesystem_url(""));
            assert!(!is_filesystem_url("shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"));
        }
    }
}

#[cfg(windows)]
pub use imp::{foreground_selected_files, is_explorer_or_desktop, set_enabled, set_logger, shutdown};

#[cfg(not(windows))]
pub fn set_logger(_logger: fn(&str)) {}

#[cfg(not(windows))]
pub fn set_enabled(_enabled: bool) {}

#[cfg(not(windows))]
pub fn shutdown() {}
