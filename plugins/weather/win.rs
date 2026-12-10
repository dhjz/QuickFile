//! 天气插件 Win32 桌面底层窗口：独立线程运行 DirectComposition + DXGI SwapChain，
//! 兼容 Win10（WorkerW#2）与 Win11 24H2+（Progman），并免疫 Win+D。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::thread::JoinHandle;

use cpui::{Context, Offscreen, Theme};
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
use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::SetWindowRgn;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, FindWindowExW,
    FindWindowW, GetClassNameW, GetMessageW, GetParent, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GW_HWNDNEXT, GWL_STYLE, HWND_BOTTOM, HWND_MESSAGE, IsWindowVisible, KillTimer,
    MSG, PostMessageW, PostQuitMessage, RegisterClassW, SMTO_NORMAL, SW_HIDE, SW_SHOWNA,
    SWP_FRAMECHANGED, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageTimeoutW, SetParent, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, TranslateMessage, WINDOWPOS, WM_ERASEBKGND, WM_NCHITTEST,
    WM_SYSCOMMAND, WM_TIMER, WM_USER, WM_WINDOWPOSCHANGING, WNDCLASSW, WS_CHILD, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};

use super::app::{WeatherApp, screen_position};
use super::config::WeatherConfig;
use crate::log;

const WM_APP_WAKE: u32 = WM_USER + 10;
const WM_APP_TOGGLE: u32 = WM_USER + 12;
const WM_APP_QUIT: u32 = WM_USER + 13;
const TIMER_REDRAW: usize = 1;
const TIMER_LAYER: usize = 2;

const MSG_CLASS: &[u16] = &[
    'Q' as u16, 'F' as u16, 'W' as u16, 'e' as u16, 'a' as u16, 't' as u16, 'h' as u16,
    'e' as u16, 'r' as u16, 'M' as u16, 's' as u16, 'g' as u16, 0,
];
const CARD_CLASS: &[u16] = &[
    'Q' as u16, 'F' as u16, 'W' as u16, 'e' as u16, 'a' as u16, 't' as u16, 'h' as u16,
    'e' as u16, 'r' as u16, 'C' as u16, 'a' as u16, 'r' as u16, 'd' as u16, 0,
];
const CARD_TITLE: &[u16] = &[
    'Q' as u16, 'u' as u16, 'i' as u16, 'c' as u16, 'k' as u16, 'F' as u16, 'i' as u16,
    'l' as u16, 'e' as u16, 'W' as u16, 'e' as u16, 'a' as u16, 't' as u16, 'h' as u16,
    'e' as u16, 'r' as u16, 0,
];

static ALLOW_HIDE: AtomicBool = AtomicBool::new(false);

pub struct WeatherController {
    msg_hwnd: usize,
    thread: Option<JoinHandle<()>>,
}

impl WeatherController {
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

pub fn spawn(cfg: WeatherConfig) -> Option<WeatherController> {
    let (tx, rx) = channel::<Result<usize, String>>();
    let thread = std::thread::spawn(move || {
        let _ = run_thread(cfg, tx);
    });
    match rx.recv() {
        Ok(Ok(msg_hwnd)) => Some(WeatherController {
            msg_hwnd,
            thread: Some(thread),
        }),
        Ok(Err(e)) => {
            log::error(format!("[weather] 启动失败：{e}"));
            let _ = thread.join();
            None
        }
        Err(_) => {
            let _ = thread.join();
            None
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) } as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

unsafe fn find_def_host() -> (HWND, HWND, bool) {
    unsafe {
        let progman = FindWindowW(wide("Progman").as_ptr(), std::ptr::null());
        if !progman.is_null() {
            for (w, l) in [(0usize, 0isize), (0xD, 0), (0xD, 1)] {
                let mut res = 0usize;
                SendMessageTimeoutW(progman, 0x052C, w, l, SMTO_NORMAL, 500, &mut res);
            }
        }
        struct Ctx {
            host: HWND,
            def: HWND,
        }
        unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = unsafe { &mut *(lparam as *mut Ctx) };
            let cls = wide("SHELLDLL_DefView");
            let def = unsafe {
                FindWindowExW(hwnd, std::ptr::null_mut(), cls.as_ptr(), std::ptr::null())
            };
            if !def.is_null() {
                ctx.host = hwnd;
                ctx.def = def;
                return 0;
            }
            1
        }
        let mut ctx = Ctx {
            host: std::ptr::null_mut(),
            def: std::ptr::null_mut(),
        };
        EnumWindows(Some(cb), &mut ctx as *mut _ as isize);
        if ctx.host.is_null() {
            let cls = wide("SHELLDLL_DefView");
            let def = FindWindowExW(progman, std::ptr::null_mut(), cls.as_ptr(), std::ptr::null());
            ctx = Ctx { host: progman, def };
        }
        if !ctx.host.is_null() && class_name(ctx.host) != "Progman" {
            let wcls = wide("WorkerW");
            let worker =
                FindWindowExW(std::ptr::null_mut(), ctx.host, wcls.as_ptr(), std::ptr::null());
            if !worker.is_null() {
                return (worker, ctx.def, true);
            }
        }
        (ctx.host, ctx.def, false)
    }
}

struct DcompSurface {
    _device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    dxgi3: Option<IDXGIDevice3>,
    _dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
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

            let dxgi3 = dxgi_device.cast::<IDXGIDevice3>().ok();
            Ok(Self {
                _device: device,
                ctx,
                swap_chain,
                dxgi3,
                _dcomp: dcomp,
                _target: target,
                _visual: visual,
                w,
                h,
            })
        }
    }

    fn present(&self, offscreen: &Offscreen) {
        let snap = offscreen.snapshot();
        if snap.width != self.w
            || snap.height != self.h
            || snap.pixels.len() != (self.w * self.h) as usize
        {
            return;
        }
        unsafe {
            if let Ok(back) = self.swap_chain.GetBuffer::<ID3D11Texture2D>(0) {
                self.ctx.UpdateSubresource(
                    &back,
                    0,
                    None,
                    snap.pixels.as_ptr() as *const _,
                    self.w * 4,
                    0,
                );
                let _ = self.swap_chain.Present(0, DXGI_PRESENT(0)).ok();
            }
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
}

unsafe extern "system" fn card_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => -1,
        WM_ERASEBKGND => 1,
        WM_SYSCOMMAND if (wparam & 0xFFF0) == 0xF020 => 0,
        WM_WINDOWPOSCHANGING => {
            if !ALLOW_HIDE.load(Ordering::Relaxed) && lparam != 0 {
                let wp = unsafe { &mut *(lparam as *mut WINDOWPOS) };
                wp.flags &= !SWP_HIDEWINDOW;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn attach_and_place(
    card_hwnd: HWND,
    def_host: HWND,
    def: HWND,
    is_worker_host: bool,
    phys_x: i32,
    phys_y: i32,
    phys_w: i32,
    phys_h: i32,
) {
    unsafe {
        let style = GetWindowLongPtrW(card_hwnd, GWL_STYLE);
        let new_style = (style & !(WS_POPUP as isize)) | (WS_CHILD as isize);
        if new_style != style {
            SetWindowLongPtrW(card_hwnd, GWL_STYLE, new_style);
        }
        if GetParent(card_hwnd) != def_host {
            SetParent(card_hwnd, def_host);
        }
        SetWindowRgn(card_hwnd, std::ptr::null_mut(), 1);
        SetWindowPos(
            card_hwnd,
            std::ptr::null_mut(),
            phys_x,
            phys_y,
            phys_w,
            phys_h,
            SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_NOZORDER | SWP_SHOWWINDOW,
        );
        ShowWindow(card_hwnd, SW_SHOWNA);
        let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if GetWindowRect(card_hwnd, &mut rc) != 0 && (rc.left != phys_x || rc.top != phys_y) {
            let dx = phys_x - rc.left;
            let dy = phys_y - rc.top;
            SetWindowPos(
                card_hwnd,
                std::ptr::null_mut(),
                phys_x + dx,
                phys_y + dy,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
        let after = if is_worker_host || def.is_null() { HWND_BOTTOM } else { def };
        SetWindowPos(
            card_hwnd,
            after,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
        );
    }
}

fn run_thread(cfg: WeatherConfig, ready: std::sync::mpsc::Sender<Result<usize, String>>) -> Result<(), String> {
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let msg_hwnd = unsafe {
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(DefWindowProcW),
            hInstance: hinst,
            lpszClassName: MSG_CLASS.as_ptr(),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
        };
        RegisterClassW(&wc);
        CreateWindowExW(
            0,
            MSG_CLASS.as_ptr(),
            CARD_TITLE.as_ptr(),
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
        let _ = ready.send(Err("创建消息窗口失败".into()));
        return Err("创建消息窗口失败".into());
    }
    let msg_hwnd_id = msg_hwnd as usize;

    let (log_w, log_h) = WeatherApp::card_size(&cfg);
    let (log_x, log_y) = screen_position(cfg.card_width, log_h, cfg.margin);
    let scale = unsafe { GetDpiForSystem().max(96) as f32 / 96.0 };
    let phys_x = (log_x * scale).round() as i32;
    let phys_y = (log_y * scale).round() as i32;
    let phys_w = (log_w * scale).round() as i32;
    let phys_h = (log_h * scale).round() as i32;

    let mut offscreen = match Offscreen::new_transparent(log_w, log_h, scale) {
        Ok(o) => o,
        Err(e) => {
            let msg = format!("Offscreen 创建失败：{e}");
            let _ = ready.send(Err(msg.clone()));
            unsafe { DestroyWindow(msg_hwnd) };
            return Err(msg);
        }
    };
    let mut ctx = Context::new(Theme::light());
    let show_clock = cfg.show_clock;
    let mut app = WeatherApp::new(cfg);
    app.set_wake_fn(move || unsafe {
        PostMessageW(msg_hwnd_id as HWND, WM_APP_WAKE, 0, 0);
    });

    let card_hwnd = unsafe {
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(card_wndproc),
            hInstance: hinst,
            lpszClassName: CARD_CLASS.as_ptr(),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
        };
        RegisterClassW(&wc);
        let ex_style =
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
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
        let _ = ready.send(Err("卡片窗口创建失败".into()));
        unsafe { DestroyWindow(msg_hwnd) };
        return Err("卡片窗口创建失败".into());
    }

    let dcomp = match DcompSurface::new(card_hwnd, phys_w as u32, phys_h as u32) {
        Ok(d) => d,
        Err(e) => {
            let _ = ready.send(Err(e.clone()));
            unsafe {
                DestroyWindow(card_hwnd);
                DestroyWindow(msg_hwnd);
            }
            return Err(e);
        }
    };

    let (def_host, def, is_worker) = unsafe { find_def_host() };
    unsafe {
        if !def_host.is_null() {
            attach_and_place(card_hwnd, def_host, def, is_worker, phys_x, phys_y, phys_w, phys_h);
            log::info(format!(
                "[weather] 已挂到桌面层：host={} worker_mode={}",
                def_host as usize, is_worker
            ));
        } else {
            ShowWindow(card_hwnd, SW_SHOWNA);
        }
    }

    let _ = ctx.frame(&mut offscreen, &mut app);
    dcomp.present(&offscreen);
    dcomp.trim_memory();

    let _ = ready.send(Ok(msg_hwnd_id));

    let redraw_ms = if show_clock { 1000 } else { 60_000 };
    unsafe {
        SetTimer(msg_hwnd, TIMER_REDRAW, redraw_ms, None);
        SetTimer(msg_hwnd, TIMER_LAYER, 2000, None);
    }

    let mut card_visible = true;
    let mut redraw_ticks: u32 = 0;
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if msg.hwnd == msg_hwnd {
            match msg.message {
                WM_APP_QUIT => break,
                WM_APP_TOGGLE => {
                    card_visible = !card_visible;
                    ALLOW_HIDE.store(!card_visible, Ordering::Relaxed);
                    unsafe {
                        ShowWindow(card_hwnd, if card_visible { SW_SHOWNA } else { SW_HIDE });
                    }
                    if card_visible {
                        let (host, defview, wkr) = unsafe { find_def_host() };
                        if !host.is_null() {
                            unsafe {
                                attach_and_place(
                                    card_hwnd, host, defview, wkr, phys_x, phys_y, phys_w, phys_h,
                                )
                            };
                        }
                        let _ = ctx.frame(&mut offscreen, &mut app);
                        dcomp.present(&offscreen);
                    }
                    dcomp.trim_memory();
                }
                WM_APP_WAKE => {
                    if card_visible {
                        let out = ctx.frame(&mut offscreen, &mut app);
                        if out.damaged > 0.0 {
                            dcomp.present(&offscreen);
                        }
                    }
                }
                WM_TIMER if msg.wParam == TIMER_REDRAW => {
                    if card_visible {
                        let out = ctx.frame(&mut offscreen, &mut app);
                        if out.damaged > 0.0 {
                            dcomp.present(&offscreen);
                        }
                        redraw_ticks = redraw_ticks.wrapping_add(1);
                        if redraw_ticks % 60 == 0 {
                            dcomp.trim_memory();
                        }
                    }
                }
                WM_TIMER if msg.wParam == TIMER_LAYER => unsafe {
                    if !card_visible {
                        continue;
                    }
                    let (host, defview, wkr) = find_def_host();
                    if !host.is_null() && !defview.is_null() {
                        let need_reparent = GetParent(card_hwnd) != host;
                        let need_z = !wkr
                            && (need_reparent || GetWindow(defview, GW_HWNDNEXT) != card_hwnd);
                        let need_show = IsWindowVisible(card_hwnd) == 0;
                        if need_reparent {
                            attach_and_place(
                                card_hwnd, host, defview, wkr, phys_x, phys_y, phys_w, phys_h,
                            );
                            dcomp.present(&offscreen);
                        } else if need_z || need_show {
                            let after = if wkr { HWND_BOTTOM } else { defview };
                            let flags = SWP_NOSIZE
                                | SWP_NOMOVE
                                | SWP_NOACTIVATE
                                | SWP_NOOWNERZORDER
                                | if need_show { SWP_SHOWWINDOW } else { 0 };
                            SetWindowPos(card_hwnd, after, 0, 0, 0, 0, flags);
                            if need_show {
                                dcomp.present(&offscreen);
                            }
                        }
                    }
                },
                _ => {}
            }
        }
    }

    unsafe {
        KillTimer(msg_hwnd, TIMER_REDRAW);
        KillTimer(msg_hwnd, TIMER_LAYER);
        DestroyWindow(card_hwnd);
        DestroyWindow(msg_hwnd);
        PostQuitMessage(0);
    }
    Ok(())
}
