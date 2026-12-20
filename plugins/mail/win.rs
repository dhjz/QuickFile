//! 邮箱验证码插件 Win32 交互式浮窗：DirectComposition + cpui::Offscreen。

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::thread::JoinHandle;

use cpui::{Context, CursorIcon, Offscreen, Theme};
use windows::Win32::Foundation::HWND as W_HWND;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_SINGLETHREADED, D3D11_SDK_VERSION,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIDevice3, IDXGIFactory2, IDXGISwapChain1,
};
use windows::core::Interface;
use windows_sys::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint, MonitorFromRect,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, ReleaseCapture,
    UnregisterHotKey,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, GetSystemMetrics,
    GetWindowRect, HWND_MESSAGE, IDC_ARROW, IDC_HAND, KillTimer, LoadCursorW, MSG, PostMessageW,
    PostQuitMessage, RegisterClassW, SC_MOVE, SM_CXSCREEN, SM_CYSCREEN, SW_SHOWNA,
    SendMessageW, SetCursor, SetTimer, ShowWindow, TranslateMessage, WM_ERASEBKGND, WM_HOTKEY,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_SETCURSOR, WM_SYSCOMMAND, WM_TIMER, WM_USER,
    WNDCLASSW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::app::MailApp;
use super::config::{MailConfig, MailState};
use crate::hotkey::parse_hotkey;
use crate::log;

const WM_APP_WAKE: u32 = WM_USER + 20;
const WM_APP_TOGGLE: u32 = WM_USER + 21;
const WM_APP_QUIT: u32 = WM_USER + 22;
const WM_APP_MOUSE: u32 = WM_USER + 23;
const TIMER_TICK: usize = 1;
const HOTKEY_MAIL_ID: i32 = 101;

const MSG_CLASS: &[u16] = &[
    'Q' as u16, 'F' as u16, 'M' as u16, 'a' as u16, 'i' as u16, 'l' as u16, 'M' as u16,
    's' as u16, 'g' as u16, 0,
];
const CARD_CLASS: &[u16] = &[
    'Q' as u16, 'F' as u16, 'M' as u16, 'a' as u16, 'i' as u16, 'l' as u16, 'C' as u16,
    'a' as u16, 'r' as u16, 'd' as u16, 0,
];
const CARD_TITLE: &[u16] = &[
    'Q' as u16, 'u' as u16, 'i' as u16, 'c' as u16, 'k' as u16, 'F' as u16, 'i' as u16,
    'l' as u16, 'e' as u16, 'M' as u16, 'a' as u16, 'i' as u16, 'l' as u16, 0,
];

thread_local! {
    static MSG_HWND_TLS: RefCell<usize> = const { RefCell::new(0) };
}

static CURSOR_HAND: AtomicBool = AtomicBool::new(false);
static PRESENT_WARNED: AtomicBool = AtomicBool::new(false);

pub struct MailController {
    msg_hwnd: usize,
    thread: Option<JoinHandle<()>>,
}

impl MailController {
    pub fn toggle(&self) {
        if self.msg_hwnd != 0 {
            unsafe { PostMessageW(self.msg_hwnd as HWND, WM_APP_TOGGLE, 0, 0) };
        }
    }

    pub fn shutdown(&mut self) {
        if self.msg_hwnd != 0 {
            unsafe { PostMessageW(self.msg_hwnd as HWND, WM_APP_QUIT, 0, 0) };
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn spawn(cfg: MailConfig) -> Option<MailController> {
    let (tx, rx) = channel::<Result<usize, String>>();
    let thread = std::thread::spawn(move || {
        let _ = run_thread(cfg, tx);
    });
    match rx.recv() {
        Ok(Ok(msg_hwnd)) => Some(MailController {
            msg_hwnd,
            thread: Some(thread),
        }),
        Ok(Err(e)) => {
            log::error(format!("[mail] 启动失败：{e}"));
            let _ = thread.join();
            None
        }
        Err(_) => {
            let _ = thread.join();
            None
        }
    }
}

struct DcompSurface {
    _device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    _dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    dxgi3: Option<IDXGIDevice3>,
    w: u32,
    h: u32,
}

impl DcompSurface {
    fn new(hwnd: HWND, w: u32, h: u32) -> Result<Self, String> {
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut ctx: Option<ID3D11DeviceContext> = None;
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_SINGLETHREADED;
            let mut res = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            );
            if res.is_err() {
                res = D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    Default::default(),
                    flags,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut ctx),
                );
            }
            res.map_err(|e| format!("D3D11CreateDevice 失败：{e}"))?;
            let device = device.ok_or("D3D11Device 为空")?;
            let ctx = ctx.ok_or("D3D11DeviceContext 为空")?;

            let dxgi_device: IDXGIDevice =
                device.cast().map_err(|e| format!("cast IDXGIDevice：{e}"))?;
            let dxgi3 = dxgi_device.cast::<IDXGIDevice3>().ok();
            let adapter = dxgi_device
                .GetAdapter()
                .map_err(|e| format!("GetAdapter：{e}"))?;
            let factory: IDXGIFactory2 = adapter
                .GetParent()
                .map_err(|e| format!("GetParent IDXGIFactory2：{e}"))?;

            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            let swap_chain = factory
                .CreateSwapChainForComposition(&device, &desc, None)
                .map_err(|e| format!("CreateSwapChainForComposition：{e}"))?;

            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)
                .map_err(|e| format!("DCompositionCreateDevice：{e}"))?;
            let target = dcomp
                .CreateTargetForHwnd(W_HWND(hwnd as _), true)
                .map_err(|e| format!("CreateTargetForHwnd：{e}"))?;
            let visual = dcomp
                .CreateVisual()
                .map_err(|e| format!("CreateVisual：{e}"))?;
            visual
                .SetContent(&swap_chain)
                .map_err(|e| format!("SetContent：{e}"))?;
            target
                .SetRoot(&visual)
                .map_err(|e| format!("SetRoot：{e}"))?;
            dcomp.Commit().map_err(|e| format!("Commit：{e}"))?;

            Ok(Self {
                _device: device,
                ctx,
                swap_chain,
                _dcomp: dcomp,
                _target: target,
                _visual: visual,
                dxgi3,
                w,
                h,
            })
        }
    }

    fn trim_memory(&self) {
        if let Some(d) = &self.dxgi3 {
            unsafe { d.Trim() };
        }
        unsafe {
            SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }

    fn present(&self, offscreen: &Offscreen) {
        let snap = offscreen.snapshot();
        if snap.width != self.w
            || snap.height != self.h
            || snap.pixels.len() != (self.w * self.h) as usize
        {
            if !PRESENT_WARNED.swap(true, Ordering::Relaxed) {
                log::warn(format!(
                    "[mail] present 尺寸不匹配：snapshot={}x{} swapchain={}x{}",
                    snap.width, snap.height, self.w, self.h
                ));
            }
            return;
        }
        unsafe {
            match self.swap_chain.GetBuffer::<ID3D11Texture2D>(0) {
                Ok(back) => {
                    self.ctx.UpdateSubresource(
                        &back,
                        0,
                        None,
                        snap.pixels.as_ptr() as *const _,
                        self.w * 4,
                        0,
                    );
                }
                Err(e) => {
                    if !PRESENT_WARNED.swap(true, Ordering::Relaxed) {
                        log::warn(format!("[mail] GetBuffer 失败：{e}"));
                    }
                }
            }
            let hr = self.swap_chain.Present(0, DXGI_PRESENT(0));
            if hr.0 < 0 && !PRESENT_WARNED.swap(true, Ordering::Relaxed) {
                log::warn(format!("[mail] Present 失败：0x{:08X}", hr.0));
            }
        }
    }
}

unsafe extern "system" fn msg_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn card_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_SETCURSOR => {
            if (lparam as u32 & 0xFFFF) == 1 {
                let id = if CURSOR_HAND.load(Ordering::Relaxed) {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), id)) };
                return 1;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {
            let kind = match msg {
                WM_LBUTTONDOWN => 1usize,
                WM_LBUTTONUP => 2usize,
                _ => 0usize,
            };
            MSG_HWND_TLS.with(|cell| {
                let target = *cell.borrow();
                if target != 0 {
                    unsafe { PostMessageW(target as HWND, WM_APP_MOUSE, kind, lparam) };
                }
            });
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn monitor_work_area(hmon: windows_sys::Win32::Graphics::Gdi::HMONITOR) -> Option<RECT> {
    if hmon.is_null() {
        return None;
    }
    unsafe {
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut info) != 0 {
            Some(info.rcWork)
        } else {
            None
        }
    }
}

/// 获取包含（或最接近）指定窗口矩形的显示器工作区。
fn work_area_for_rect(x: i32, y: i32, w: i32, h: i32) -> Option<RECT> {
    let rc = RECT {
        left: x,
        top: y,
        right: x.saturating_add(w),
        bottom: y.saturating_add(h),
    };
    unsafe { monitor_work_area(MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST)) }
}

fn primary_work_area() -> RECT {
    let hmon = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    monitor_work_area(hmon).unwrap_or_else(|| {
        let w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        }
    })
}

/// 将窗口左上角限制在可见工作区内（考虑多显示器负坐标与任务栏）。
fn clamp_window_pos(x: i32, y: i32, w: i32, h: i32, margin: i32) -> (i32, i32) {
    let work = work_area_for_rect(x, y, w, h).unwrap_or_else(primary_work_area);
    let margin = margin.max(0);
    let min_x = work.left.saturating_add(margin);
    let min_y = work.top.saturating_add(margin);
    let max_x = work.right.saturating_sub(margin).saturating_sub(w);
    let max_y = work.bottom.saturating_sub(margin).saturating_sub(h);
    let cx = if max_x < min_x {
        work.left
    } else {
        x.clamp(min_x, max_x)
    };
    let cy = if max_y < min_y {
        work.top
    } else {
        y.clamp(min_y, max_y)
    };
    (cx, cy)
}

/// 浮窗相关的渲染资源。只有浮窗真正需要显示时才创建，隐藏/关闭后整体释放，
/// 后台轮询线程不依赖这些资源。
struct MailView {
    card_hwnd: HWND,
    offscreen: Offscreen,
    ctx: Context,
    dcomp: DcompSurface,
    scale: f32,
    log_w: f32,
}

fn create_view(hinst: HMODULE, cfg: &MailConfig) -> Result<MailView, String> {
    let dpi = unsafe { GetDpiForSystem() }.max(96);
    let scale = dpi as f32 / 96.0;
    let (log_w, log_h) = MailApp::card_size(cfg);
    // 与 cpui Offscreen 内部 `(logical * scale) as u32` 的取整方式保持一致，
    // 否则 125%/175% 等缩放下会出现 1px 高度差，导致 present 永远跳过、浮窗不可见。
    let phys_w = (log_w * scale) as i32;
    let phys_h = (log_h * scale) as i32;

    let saved_pos = MailState::load().window_pos;
    let (phys_x, phys_y) = if let Some((x, y)) = saved_pos {
        // 已有坐标按原样使用，不做屏幕范围裁剪，避免手动修改的坐标被判定逻辑覆盖
        (x, y)
    } else {
        let work = primary_work_area();
        let margin = (cfg.margin * scale).round() as i32;
        let x = work.right - phys_w - margin;
        let y = work.bottom - phys_h - margin - (48.0 * scale).round() as i32;
        clamp_window_pos(x, y, phys_w, phys_h, margin)
    };

    let offscreen = Offscreen::new_transparent(log_w, log_h, scale)
        .map_err(|e| format!("Offscreen 创建失败：{e}"))?;
    let theme = if cfg.theme.eq_ignore_ascii_case("dark") {
        Theme::dark()
    } else {
        Theme::light()
    };
    let ctx = Context::new(theme);

    let card_hwnd = unsafe {
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(card_wndproc),
            hInstance: hinst,
            lpszClassName: CARD_CLASS.as_ptr(),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
        };
        RegisterClassW(&wc);
        let mut ex_style = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW;
        if cfg.topmost {
            ex_style |= WS_EX_TOPMOST;
        }
        CreateWindowExW(
            ex_style,
            CARD_CLASS.as_ptr(),
            CARD_TITLE.as_ptr(),
            WS_POPUP,
            phys_x,
            phys_y,
            phys_w,
            phys_h,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        )
    };
    if card_hwnd.is_null() {
        return Err("浮窗创建失败".into());
    }

    let dcomp = match DcompSurface::new(card_hwnd, phys_w as u32, phys_h as u32) {
        Ok(d) => d,
        Err(e) => {
            unsafe { DestroyWindow(card_hwnd) };
            return Err(e);
        }
    };

    Ok(MailView {
        card_hwnd,
        offscreen,
        ctx,
        dcomp,
        scale,
        log_w,
    })
}

fn show_view(
    view: &mut Option<MailView>,
    visible: &mut bool,
    cfg: &MailConfig,
    app: &mut MailApp,
    hinst: HMODULE,
    msg_hwnd: HWND,
    trigger_wait: bool,
) {
    if *visible {
        return;
    }
    if view.is_none() {
        match create_view(hinst, cfg) {
            Ok(v) => *view = Some(v),
            Err(e) => {
                log::error(format!("[mail] 浮窗创建失败：{e}"));
                return;
            }
        }
    }
    if trigger_wait && cfg.hotkey_auto_wait {
        app.trigger_wait_from_hotkey();
    }
    if let Some(v) = view.as_mut() {
        let out = v.ctx.frame(&mut v.offscreen, app);
        if out.drawn {
            v.dcomp.present(&v.offscreen);
        }
        unsafe {
            ShowWindow(v.card_hwnd, SW_SHOWNA);
            SetTimer(msg_hwnd, TIMER_TICK, 500, None);
        }
        *visible = true;
    }
}

fn hide_view(view: &mut Option<MailView>, visible: &mut bool, msg_hwnd: HWND) {
    *visible = false;
    unsafe { KillTimer(msg_hwnd, TIMER_TICK) };
    if let Some(v) = view.take() {
        let hwnd = v.card_hwnd;
        // 先释放 D3D11 / DirectComposition / Offscreen 渲染资源，再销毁窗口。
        v.dcomp.trim_memory();
        drop(v);
        unsafe {
            DestroyWindow(hwnd);
            // 释放渲染资源后收缩进程工作集，避免已加载的 D3D/驱动页面继续占用内存。
            SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }
}

fn run_thread(
    cfg: MailConfig,
    ready: std::sync::mpsc::Sender<Result<usize, String>>,
) -> Result<(), String> {
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let msg_hwnd = unsafe {
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(msg_wndproc),
            hInstance: hinst,
            lpszClassName: MSG_CLASS.as_ptr(),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
        };
        RegisterClassW(&wc);
        CreateWindowExW(
            0,
            MSG_CLASS.as_ptr(),
            MSG_CLASS.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        )
    };
    if msg_hwnd.is_null() {
        let _ = ready.send(Err("消息窗口创建失败".into()));
        return Err("消息窗口创建失败".into());
    }
    let msg_hwnd_id = msg_hwnd as usize;
    MSG_HWND_TLS.with(|c| *c.borrow_mut() = msg_hwnd_id);

    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || unsafe {
        PostMessageW(msg_hwnd_id as HWND, WM_APP_WAKE, 0, 0);
    });
    let mut app = MailApp::new(cfg.clone(), wake);

    // 消息窗口和后台轮询就绪即可返回，浮窗渲染资源延迟到首次显示时再创建。
    let _ = ready.send(Ok(msg_hwnd_id));
    let hotkey_registered = register_mail_hotkey(msg_hwnd, &cfg.hotkey);
    log::info("[mail] 后台轮询已启动，浮窗按需创建");

    let mut visible = false;
    let mut view: Option<MailView> = None;
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
        match msg.message {
            WM_APP_QUIT => {
                app.shutdown();
                // 退出时不主动写回位置，避免覆盖运行期间对 mail-state.json 的手动修改；
                // 拖拽结束后已单独保存位置。
                if let Some(v) = view.take() {
                    let hwnd = v.card_hwnd;
                    drop(v);
                    unsafe { DestroyWindow(hwnd) };
                }
                unsafe {
                    if hotkey_registered {
                        UnregisterHotKey(msg_hwnd, HOTKEY_MAIL_ID);
                    }
                    KillTimer(msg_hwnd, TIMER_TICK);
                    DestroyWindow(msg_hwnd);
                    PostQuitMessage(0);
                }
                break;
            }
            WM_HOTKEY if msg.wParam as i32 == HOTKEY_MAIL_ID => {
                if visible {
                    hide_view(&mut view, &mut visible, msg_hwnd);
                } else {
                    show_view(
                        &mut view,
                        &mut visible,
                        &cfg,
                        &mut app,
                        hinst,
                        msg_hwnd,
                        cfg.hotkey_auto_wait,
                    );
                }
            }
            WM_APP_TOGGLE => {
                if visible {
                    hide_view(&mut view, &mut visible, msg_hwnd);
                } else {
                    show_view(
                        &mut view,
                        &mut visible,
                        &cfg,
                        &mut app,
                        hinst,
                        msg_hwnd,
                        false,
                    );
                }
            }
            WM_APP_MOUSE => {
                let mut start_drag = false;
                let mut hide_requested = false;
                if let Some(v) = view.as_mut() {
                    let px = (msg.lParam as i32 & 0xFFFF) as i16 as f32 / v.scale;
                    let py = ((msg.lParam as i32 >> 16) & 0xFFFF) as i16 as f32 / v.scale;
                    v.ctx.input.pointer = Some((px, py));
                    match msg.wParam {
                        1 => {
                            // 顶部标题栏区域（避开右上角关闭按钮）支持直接按住拖拽移动窗口
                            if py < 44.0 && px < (v.log_w - 44.0) {
                                app.drag_requested = true;
                            } else {
                                v.ctx.input.pressed = true;
                                v.ctx.input.down = true;
                            }
                        }
                        2 => {
                            v.ctx.input.released = true;
                            v.ctx.input.down = false;
                        }
                        _ => {}
                    }
                    let out = v.ctx.frame(&mut v.offscreen, &mut app);
                    update_cursor(out.cursor);
                    if out.drawn {
                        v.dcomp.present(&v.offscreen);
                    }
                    if app.drag_requested {
                        app.drag_requested = false;
                        start_drag = true;
                    }
                    if app.hide_requested {
                        app.hide_requested = false;
                        hide_requested = true;
                    }
                }
                if start_drag {
                    if let Some(v) = view.as_ref() {
                        unsafe {
                            ReleaseCapture();
                            SendMessageW(v.card_hwnd, WM_SYSCOMMAND, (SC_MOVE + 2) as WPARAM, 0);
                        }
                        save_window_pos(v.card_hwnd);
                    }
                }
                if hide_requested {
                    hide_view(&mut view, &mut visible, msg_hwnd);
                }
            }
            WM_APP_WAKE | WM_TIMER => {
                // 后台轮询事件在浮窗隐藏时也要消费，才能及时更新状态并响应自动弹出。
                app.drain_events();
                let mut just_shown = false;
                if app.show_requested {
                    app.show_requested = false;
                    if !visible {
                        show_view(
                            &mut view,
                            &mut visible,
                            &cfg,
                            &mut app,
                            hinst,
                            msg_hwnd,
                            false,
                        );
                        just_shown = true;
                    }
                }
                if app.hide_requested {
                    app.hide_requested = false;
                    if visible {
                        hide_view(&mut view, &mut visible, msg_hwnd);
                    }
                }
                if visible && !just_shown {
                    if let Some(v) = view.as_mut() {
                        let out = v.ctx.frame(&mut v.offscreen, &mut app);
                        if out.drawn {
                            v.dcomp.present(&v.offscreen);
                        }
                    }
                }
            }
            _ => unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
    }
    Ok(())
}

fn update_cursor(cursor: CursorIcon) {
    let hand = matches!(cursor, CursorIcon::Pointer);
    let prev = CURSOR_HAND.swap(hand, Ordering::Relaxed);
    if prev != hand {
        let id = if hand { IDC_HAND } else { IDC_ARROW };
        unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), id)) };
    }
}

fn register_mail_hotkey(hwnd: HWND, spec: &str) -> bool {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Some(hk) = parse_hotkey(trimmed) else {
        log::warn(format!("[mail] 无效快捷键配置：{trimmed}"));
        return false;
    };
    let Some(vk) = hk.vk() else {
        return false;
    };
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
    let ok = unsafe { RegisterHotKey(hwnd, HOTKEY_MAIL_ID, mods, vk as u32) } != 0;
    log::info(format!(
        "[mail] 全局热键 {trimmed}：{}",
        if ok { "已注册" } else { "注册失败（可能被占用）" }
    ));
    ok
}

fn save_window_pos(hwnd: HWND) {
    let mut rc: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetWindowRect(hwnd, &mut rc) } != 0 {
        let mut st = MailState::load();
        st.window_pos = Some((rc.left, rc.top));
        st.save();
    }
}
