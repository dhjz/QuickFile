//! 截图插件独立线程与自适应滚动状态机（支持自动/手动双模式与 CPUI Offscreen 面板）。

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::thread::JoinHandle;

use cpui::Color;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, ReleaseCapture, SetCapture,
    UnregisterHotKey, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT,
    VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetCursorPos, GetMessageW, HHOOK, IDC_ARROW, IDC_CROSS, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS,
    IDC_SIZENWSE, IDC_SIZEWE, KillTimer, LLMHF_INJECTED, LoadCursorW, MSLLHOOKSTRUCT, PostMessageW,
    RegisterClassW, SetCursor, SetCursorPos, SetForegroundWindow, SetTimer, SetWindowsHookExW, ShowWindow,
    SW_HIDE, SW_SHOW, TranslateMessage, UnhookWindowsHookEx, WH_MOUSE_LL, WM_APP, WM_CLOSE,
    WM_DESTROY, WM_ERASEBKGND, WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN, WM_SETCURSOR, WM_SIZE,
    WM_TIMER, WNDCLASSW, WS_POPUP,
};

use super::capture;
use super::config::{self, SaveFormat, ShotConfig};
use super::ocr;
use super::record::{self, RecordOptions, RecordSession};
use super::stitch::{self, StitchResult, Stitcher};
use super::ui::{
    self, AnnotKind, AnnotTool, Annotation, CpuiPanel, Handle, PREVIEW_BAR_LOG_H, PreviewBarAction,
    PreviewBarApp, PreviewCache, Rect, SCROLL_BAR_LOG_H, SCROLL_BAR_LOG_W, ScrollBarAction,
    ScrollBarApp, TOAST_LOG_H, TOAST_LOG_W, ToastApp, ToolbarAction, ToolbarApp, UiWindows, now_ms,
    pcwstr, wide,
};
use crate::hotkey::parse_hotkey;
use crate::log;

const WM_APP_TOGGLE: u32 = WM_APP + 10;
const WM_APP_QUIT: u32 = WM_APP + 11;
const WM_APP_MANUAL_WHEEL: u32 = WM_APP + 12;

const HOTKEY_ID: i32 = 201;
const HOTKEY_SCROLL_PAUSE: i32 = 202;
const HOTKEY_SCROLL_FINISH: i32 = 203;
const HOTKEY_SCROLL_CANCEL: i32 = 204;
const TIMER_SCROLL: usize = 1;
const TIMER_TOAST: usize = 2;
const TIMER_FOLLOW_MONITOR: usize = 3;
const TIMER_DELAY: usize = 4;
const TIMER_RECORD: usize = 5;

const SCROLL_TICK_MS: u32 = 40;
const RECORD_TICK_MS: u32 = 200;
const FOLLOW_MONITOR_MS: u32 = 60;
/// 发送滚轮后等待画面开始变化的最大超时（毫秒）——兼容高延迟远程桌面。
const WAIT_CHANGE_TIMEOUT_MS: u64 = 1000;
/// 画面变化后需稳定多长时间再拼接（毫秒）——兼容 H.264/RDP 分块刷新与平滑滚动动画。
const SETTLE_MS: u64 = 180;
/// 两次自动滚轮之间的最小呼吸间隔（毫秒），让滚动视觉平滑且远端渲染稳定。
const AUTO_WHEEL_GAP_MS: u64 = 160;
/// 最长连续等待稳定时间，避免网页带 GIF/光标动画时无限卡在 Settling。
const MAX_SETTLE_TOTAL_MS: u64 = 750;
/// 自动滚轮在已有滚动历史后连续无变化多少次判定触底。
const MAX_IDLE_WHEELS_BOTTOM: u32 = 4;
/// 自动滚轮在首帧完全没动时连续多少次无变化即回退为手动模式。
const MAX_IDLE_WHEELS_FALLBACK: u32 = 3;

/// 根据选区高度自适应计算单次滚轮格数（每格在 Windows 浏览器中通常约 100px），
/// 保证相邻两帧始终保留 >= 55% 的重叠区域，避免小框选区直接跳出视口导致零重叠。
fn adaptive_wheel_step(region_h: i32, cfg_step: u32) -> i32 {
    let target_px = (region_h as f32 * 0.42).max(100.0);
    let est = (target_px / 100.0).floor() as u32;
    est.clamp(1, cfg_step.max(1)) as i32
}

thread_local! {
    static APP: RefCell<Option<ShotApp>> = const { RefCell::new(None) };
    static HOOK_HOST: RefCell<usize> = const { RefCell::new(0) };
}

pub struct ShotController {
    host: usize,
    thread: Option<JoinHandle<()>>,
}

impl ShotController {
    pub fn toggle(&self) {
        if self.host != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(self.host as *mut _)), WM_APP_TOGGLE, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn shutdown(&mut self) {
        if self.host != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(self.host as *mut _)), WM_APP_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn spawn(cfg: ShotConfig) -> Option<ShotController> {
    let (tx, rx) = channel::<Result<usize, String>>();
    let thread = std::thread::spawn(move || {
        run_thread(cfg, tx);
    });
    match rx.recv() {
        Ok(Ok(host)) => Some(ShotController { host, thread: Some(thread) }),
        Ok(Err(e)) => {
            log::error(format!("[shot] 启动失败：{e}"));
            let _ = thread.join();
            None
        }
        Err(_) => {
            let _ = thread.join();
            None
        }
    }
}

fn run_thread(cfg: ShotConfig, tx: std::sync::mpsc::Sender<Result<usize, String>>) {
    unsafe {
        let Ok(hmod) = GetModuleHandleW(None) else {
            let _ = tx.send(Err("GetModuleHandleW 失败".into()));
            return;
        };
        let hinst = HINSTANCE(hmod.0);
        let cls = wide("QFShotHost");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            lpszClassName: pcwstr(&cls),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let host = match CreateWindowExW(
            Default::default(),
            pcwstr(&cls),
            None,
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                let _ = tx.send(Err(format!("创建宿主消息窗失败: {e}")));
                return;
            }
        };

        let Some(ui) = UiWindows::create(wnd_proc) else {
            let _ = DestroyWindow(host);
            let _ = tx.send(Err("创建截图界面窗口失败".into()));
            return;
        };

        let hotkey_ok = register_hotkey(host, &cfg.hotkey);
        if !cfg.hotkey.trim().is_empty() && !hotkey_ok {
            log::warn(format!("[shot] 热键注册失败（可能被占用）：{}", cfg.hotkey));
        }

        let app = ShotApp {
            cfg,
            host,
            ui,
            full: Rect::new(0, 0, 1920, 1080),
            scale: 1.0,
            mode: Mode::Idle,
            toolbar_panel: None,
            scroll_panel: None,
            toast_panel: None,
            preview_bar_panel: None,
            preview_cache: None,
            mouse_hook: None,
            hotkey_registered: hotkey_ok,
            last_selection: None,
            toast_path: None,
            delay_left: 0,
            pending_record: None,
            record_opts: RecordOptions::default(),
            cursor_handle: None,
        };
        APP.with(|cell| *cell.borrow_mut() = Some(app));
        HOOK_HOST.with(|c| *c.borrow_mut() = host.0 as usize);

        let _ = tx.send(Ok(host.0 as usize));

        let mut msg = std::mem::zeroed();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        APP.with(|cell| {
            if let Some(mut app) = cell.borrow_mut().take() {
                app.cleanup();
            }
        });
        HOOK_HOST.with(|c| *c.borrow_mut() = 0);
    }
}

fn register_hotkey(host: HWND, spec: &str) -> bool {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Some(hk) = parse_hotkey(trimmed) else {
        log::warn(format!("[shot] 无效热键配置：{trimmed}"));
        return false;
    };
    let Some(vk) = hk.vk() else {
        log::warn(format!("[shot] 不支持的热键：{trimmed}"));
        return false;
    };
    let mods = HOT_KEY_MODIFIERS(hk.modifiers() | MOD_NOREPEAT.0);
    unsafe { RegisterHotKey(Some(host), HOTKEY_ID, mods, vk as u32).is_ok() }
}

unsafe extern "system" fn mouse_hook_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 && wp.0 as u32 == WM_MOUSEWHEEL {
        let info = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
        if (info.flags & LLMHF_INJECTED) == 0 {
            HOOK_HOST.with(|c| {
                let h = *c.borrow();
                if h != 0 {
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(h as *mut _)),
                            WM_APP_MANUAL_WHEEL,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            });
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let mut handled = false;
    let mut quit_loop = false;
    APP.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            if let Some(app) = guard.as_mut() {
                if msg == WM_APP_QUIT {
                    app.cleanup();
                    quit_loop = true;
                    handled = true;
                } else {
                    handled = app.handle(hwnd, msg, wp, lp);
                }
            }
        }
    });
    if quit_loop {
        unsafe { windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0) };
        return LRESULT(0);
    }
    if handled {
        LRESULT(0)
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }
}

#[derive(Clone, Copy)]
enum DragKind {
    Create { ax: i32, ay: i32 },
    Adjust { handle: Handle, orig: Rect, ax: i32, ay: i32 },
    Draw { kind: AnnotKind, ax: i32, ay: i32 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScrollPhase {
    Prime { ready_at_ms: u64 },
    SendingWheel,
    WaitingChange { sent_at_ms: u64 },
    Settling { entered_at_ms: u64, last_change_ms: u64 },
    ManualWait { settling_since_ms: Option<u64>, last_change_ms: u64 },
}

struct ScrollState {
    region: Rect,
    stitcher: Stitcher,
    frames: u32,
    auto_mode: bool,
    paused: bool,
    manual_only: bool,
    idle_wheels: u32,
    current_step: i32,
    next_wheel_at_ms: u64,
    last_manual_try_ms: u64,
    manual_low_matches: u32,
    phase: ScrollPhase,
    baseline_frame: Vec<u8>,
    candidate_frame: Vec<u8>,
    status_text: String,
    dot_color: Color,
}

struct RecordState {
    session: RecordSession,
    status_text: String,
    dot_color: Color,
}

enum Mode {
    Idle,
    Select {
        frozen: Vec<u8>,
        snap_rects: Vec<Rect>,
        snap_rect: Option<Rect>,
        selection: Option<Rect>,
        drag: Option<DragKind>,
        hover_pt: Option<(i32, i32)>,
        tool: AnnotTool,
        annotations: Vec<Annotation>,
        active_annot: Option<Annotation>,
    },
    Scroll(ScrollState),
    Record(RecordState),
    Preview {
        pixels: Vec<u8>,
        w: u32,
        h: u32,
        scroll_x: i32,
        scroll_y: i32,
        zoom: Option<f32>,
        dragging_sb: bool,
    },
}

struct ShotApp {
    cfg: ShotConfig,
    host: HWND,
    ui: UiWindows,
    full: Rect,
    scale: f32,
    mode: Mode,
    toolbar_panel: Option<CpuiPanel>,
    scroll_panel: Option<CpuiPanel>,
    toast_panel: Option<CpuiPanel>,
    preview_bar_panel: Option<CpuiPanel>,
    preview_cache: Option<PreviewCache>,
    mouse_hook: Option<HHOOK>,
    hotkey_registered: bool,
    last_selection: Option<Rect>,
    toast_path: Option<PathBuf>,
    delay_left: u32,
    pending_record: Option<Rect>,
    record_opts: RecordOptions,
    cursor_handle: Option<Handle>,
}

impl ShotApp {
    fn handle(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
        match msg {
            WM_APP_TOGGLE => {
                self.on_toggle_hotkey();
                true
            }
            WM_HOTKEY => {
                match wp.0 as i32 {
                    HOTKEY_ID => self.on_toggle_hotkey(),
                    HOTKEY_SCROLL_PAUSE if matches!(self.mode, Mode::Scroll(_)) => {
                        self.toggle_scroll_pause();
                    }
                    HOTKEY_SCROLL_PAUSE if matches!(self.mode, Mode::Record(_)) => {
                        self.toggle_record_pause();
                    }
                    HOTKEY_SCROLL_FINISH if matches!(self.mode, Mode::Scroll(_)) => {
                        self.finish_scroll_to_preview();
                    }
                    HOTKEY_SCROLL_FINISH if matches!(self.mode, Mode::Record(_)) => {
                        self.finish_record();
                    }
                    HOTKEY_SCROLL_CANCEL if matches!(self.mode, Mode::Scroll(_) | Mode::Record(_)) => {
                        self.cancel_all();
                    }
                    _ => {}
                }
                true
            }
            WM_APP_MANUAL_WHEEL => {
                self.on_user_manual_wheel();
                true
            }
            WM_TIMER => {
                if wp.0 == TIMER_SCROLL {
                    self.tick_scroll();
                    true
                } else if wp.0 == TIMER_RECORD {
                    self.tick_record();
                    true
                } else if wp.0 == TIMER_FOLLOW_MONITOR {
                    self.poll_follow_monitor();
                    true
                } else if wp.0 == TIMER_DELAY {
                    self.tick_delay();
                    true
                } else if wp.0 == TIMER_TOAST {
                    unsafe {
                        let _ = KillTimer(Some(self.host), TIMER_TOAST);
                    }
                    UiWindows::hide(self.ui.toast);
                    self.toast_panel = None;
                    self.toast_path = None;
                    trim_working_set();
                    true
                } else {
                    false
                }
            }
            WM_KEYDOWN => {
                self.on_key(hwnd, wp.0 as u32);
                true
            }
            WM_SETCURSOR if hwnd == self.ui.overlay => {
                self.apply_overlay_cursor();
                true
            }
            WM_LBUTTONDOWN if hwnd == self.ui.toast => {
                if let Some(p) = self.toast_path.take() {
                    unsafe {
                        let _ = KillTimer(Some(self.host), TIMER_TOAST);
                    }
                    UiWindows::hide(self.ui.toast);
                    self.toast_panel = None;
                    crate::win::open_location(&p.to_string_lossy());
                }
                true
            }
            // ---- Overlay ----
            WM_LBUTTONDOWN if hwnd == self.ui.overlay => {
                let (lx, ly) = unpack_lp(lp);
                self.on_overlay_lbutton_down(lx, ly);
                true
            }
            WM_LBUTTONDBLCLK if hwnd == self.ui.overlay => {
                let (lx, ly) = unpack_lp(lp);
                let sx = self.full.x + lx;
                let sy = self.full.y + ly;
                if let Mode::Select { selection: Some(sel), tool: AnnotTool::None, .. } = &self.mode {
                    if sel.contains(sx, sy) {
                        self.copy_selection_and_close(*sel);
                    }
                }
                true
            }
            WM_MOUSEMOVE if hwnd == self.ui.overlay => {
                let (lx, ly) = unpack_lp(lp);
                self.on_overlay_mouse_move(lx, ly);
                true
            }
            WM_LBUTTONUP if hwnd == self.ui.overlay => {
                let (lx, ly) = unpack_lp(lp);
                self.on_overlay_lbutton_up(lx, ly);
                true
            }
            WM_RBUTTONDOWN if hwnd == self.ui.overlay => {
                self.cancel_all();
                true
            }
            // ---- CPUI Toolbar ----
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP if hwnd == self.ui.toolbar => {
                let (x, y) = unpack_lp(lp);
                self.on_toolbar_mouse(msg, x, y);
                true
            }
            // ---- CPUI Scroll Bar ----
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP if hwnd == self.ui.scroll_bar => {
                let (x, y) = unpack_lp(lp);
                self.on_scroll_bar_mouse(msg, x, y);
                true
            }
            // ---- Preview Window + CPUI Bottom Bar ----
            WM_ERASEBKGND if hwnd == self.ui.preview || hwnd == self.ui.preview_bar => true,
            WM_SIZE if hwnd == self.ui.preview => {
                self.layout_preview();
                true
            }
            WM_PAINT if hwnd == self.ui.preview => {
                self.paint_preview();
                true
            }
            WM_PAINT if hwnd == self.ui.preview_bar => {
                unsafe {
                    let mut ps = std::mem::zeroed();
                    let hdc = BeginPaint(self.ui.preview_bar, &mut ps);
                    if let Some(panel) = self.preview_bar_panel.as_ref() {
                        panel.blit_to(hdc);
                    }
                    let _ = EndPaint(self.ui.preview_bar, &ps);
                }
                true
            }
            WM_MOUSEWHEEL if hwnd == self.ui.preview => {
                let delta = ((wp.0 >> 16) as u16 as i16) as i32;
                let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
                let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
                if ctrl {
                    self.step_preview_zoom(if delta > 0 { 1.2 } else { 1.0 / 1.2 });
                } else if shift {
                    self.scroll_preview_xy(-delta / 2, 0);
                } else {
                    self.scroll_preview_xy(0, -delta / 2);
                }
                true
            }
            WM_LBUTTONDOWN if hwnd == self.ui.preview => {
                let (x, y) = unpack_lp(lp);
                let (_cw, ch) = client_size(self.ui.preview);
                let bar_h = (PREVIEW_BAR_LOG_H * self.scale) as i32;
                let view_h = (ch - bar_h).max(1);
                if let Some(cache) = self.preview_cache.as_ref() {
                    if cache.hit_scrollbar(x, y, view_h) {
                        let next_y = cache.scroll_from_y(y, view_h);
                        if let Mode::Preview { scroll_y, dragging_sb, .. } = &mut self.mode {
                            *dragging_sb = true;
                            *scroll_y = next_y;
                        }
                        unsafe {
                            SetCapture(self.ui.preview);
                            let _ = InvalidateRect(Some(self.ui.preview), None, false);
                        }
                    }
                }
                true
            }
            WM_MOUSEMOVE if hwnd == self.ui.preview => {
                let (_x, y) = unpack_lp(lp);
                let is_drag = matches!(&self.mode, Mode::Preview { dragging_sb: true, .. });
                if is_drag {
                    let (_cw, ch) = client_size(self.ui.preview);
                    let bar_h = (PREVIEW_BAR_LOG_H * self.scale) as i32;
                    let view_h = (ch - bar_h).max(1);
                    if let Some(cache) = self.preview_cache.as_ref() {
                        let next_y = cache.scroll_from_y(y, view_h);
                        if let Mode::Preview { scroll_y, .. } = &mut self.mode {
                            if *scroll_y != next_y {
                                *scroll_y = next_y;
                                unsafe {
                                    let _ = InvalidateRect(Some(self.ui.preview), None, false);
                                }
                            }
                        }
                    }
                }
                true
            }
            WM_LBUTTONUP if hwnd == self.ui.preview => {
                if let Mode::Preview { dragging_sb, .. } = &mut self.mode {
                    if *dragging_sb {
                        *dragging_sb = false;
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                    }
                }
                true
            }
            WM_LBUTTONDBLCLK if hwnd == self.ui.preview => {
                self.preview_copy();
                true
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP if hwnd == self.ui.preview_bar => {
                let (x, y) = unpack_lp(lp);
                self.on_preview_bar_mouse(msg, x, y);
                true
            }
            WM_CLOSE if hwnd == self.ui.preview => {
                self.cancel_all();
                true
            }
            WM_DESTROY if hwnd == self.host => {
                self.cleanup();
                true
            }
            _ => false,
        }
    }

    fn all_own_hwnds(&self) -> [HWND; 7] {
        [
            self.host,
            self.ui.overlay,
            self.ui.toolbar,
            self.ui.scroll_bar,
            self.ui.preview,
            self.ui.preview_bar,
            self.ui.toast,
        ]
    }

    fn ensure_panel(
        slot: &mut Option<CpuiPanel>,
        hwnd: HWND,
        log_w: f32,
        log_h: f32,
        scale: f32,
        layered: bool,
    ) -> Option<&mut CpuiPanel> {
        let need_new = slot.as_ref().is_none_or(|p| {
            p.layered != layered
                || (p.scale - scale).abs() > 0.01
                || (p.log_w - log_w).abs() > 0.5
                || (p.log_h - log_h).abs() > 0.5
        });
        if need_new {
            *slot = CpuiPanel::new(hwnd, log_w, log_h, scale, layered);
        }
        slot.as_mut()
    }

    fn on_toggle_hotkey(&mut self) {
        if self.delay_left > 0 {
            unsafe {
                let _ = KillTimer(Some(self.host), TIMER_DELAY);
            }
            let was_record = self.pending_record.take().is_some();
            self.delay_left = 0;
            self.show_toast(if was_record { "已取消延时录屏" } else { "已取消延时截图" }, "", false);
            return;
        }
        match &self.mode {
            Mode::Select { .. } => self.cancel_all(),
            Mode::Scroll(_) => {
                self.show_toast("正在滚动长截图", "请先完成或取消当前截图", false);
            }
            Mode::Record(_) => {
                self.show_toast("正在录屏", "请先完成或取消当前录制", false);
            }
            Mode::Preview { .. } => {
                unsafe {
                    let _ = SetForegroundWindow(self.ui.preview);
                }
                self.show_toast("预览窗口已打开", "请先保存或关闭当前长截图", false);
            }
            Mode::Idle => self.start_select(),
        }
    }

    fn start_delay_shot(&mut self, secs: u32) {
        self.cancel_all();
        self.pending_record = None;
        self.delay_left = secs.max(1);
        self.show_toast_raw("延时截图中", &format!("{} 秒后进入框选（再按热键取消）", self.delay_left), true, false, 1500);
        unsafe {
            SetTimer(Some(self.host), TIMER_DELAY, 1000, None);
        }
    }

    fn start_delay_record(&mut self, region: Rect, secs: u32) {
        self.cancel_all();
        self.pending_record = Some(region);
        self.delay_left = secs.max(1);
        self.show_toast_raw("延时录屏中", &format!("{} 秒后开始录制（再按热键取消）", self.delay_left), true, false, 1500);
        unsafe {
            SetTimer(Some(self.host), TIMER_DELAY, 1000, None);
        }
    }

    fn tick_delay(&mut self) {
        if self.delay_left <= 1 {
            self.delay_left = 0;
            unsafe {
                let _ = KillTimer(Some(self.host), TIMER_DELAY);
                let _ = KillTimer(Some(self.host), TIMER_TOAST);
            }
            UiWindows::hide(self.ui.toast);
            self.toast_panel = None;
            if let Some(region) = self.pending_record.take() {
                self.start_record(region);
            } else {
                self.start_select();
            }
        } else {
            self.delay_left -= 1;
            let (title, hint) = if self.pending_record.is_some() {
                ("延时录屏中", format!("{} 秒后开始录制（再按热键取消）", self.delay_left))
            } else {
                ("延时截图中", format!("{} 秒后进入框选（再按热键取消）", self.delay_left))
            };
            self.show_toast_raw(title, &hint, true, false, 1500);
        }
    }

    fn apply_overlay_cursor(&self) {
        let id = match &self.mode {
            Mode::Select { selection: Some(_), tool, .. } if *tool != AnnotTool::None => IDC_CROSS,
            Mode::Select { selection: Some(_), .. } => match self.cursor_handle {
                Some(Handle::Move) => IDC_SIZEALL,
                Some(Handle::NW | Handle::SE) => IDC_SIZENWSE,
                Some(Handle::NE | Handle::SW) => IDC_SIZENESW,
                Some(Handle::N | Handle::S) => IDC_SIZENS,
                Some(Handle::E | Handle::W) => IDC_SIZEWE,
                None => IDC_CROSS,
            },
            _ => IDC_CROSS,
        };
        unsafe {
            if let Ok(cur) = LoadCursorW(None, id) {
                SetCursor(Some(cur));
            } else if let Ok(cur) = LoadCursorW(None, IDC_ARROW) {
                SetCursor(Some(cur));
            }
        }
    }

    fn start_select(&mut self) {
        self.cancel_all();
        unsafe {
            let _ = KillTimer(Some(self.host), TIMER_TOAST);
        }
        UiWindows::hide(self.ui.toast);
        self.toast_path = None;
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        self.full = ui::monitor_of(pt.x, pt.y);
        self.scale = capture::monitor_dpi(pt.x, pt.y) as f32 / 96.0;
        let Some(frozen) = capture::capture_rect(self.full) else {
            self.show_toast("截图失败", "无法读取屏幕画面", false);
            return;
        };
        let ignore = self.all_own_hwnds();
        let snap_rects = capture::enum_snap_rects(self.full, &ignore);
        let snap_rect = find_snap(&snap_rects, pt.x, pt.y);

        self.cursor_handle = None;
        self.mode = Mode::Select {
            frozen,
            snap_rects,
            snap_rect,
            selection: None,
            drag: None,
            hover_pt: Some((pt.x, pt.y)),
            tool: AnnotTool::None,
            annotations: Vec::new(),
            active_annot: None,
        };
        self.ui.pass_through(false);
        UiWindows::show_at(self.ui.overlay, self.full);
        unsafe {
            let _ = SetForegroundWindow(self.ui.overlay);
            SetTimer(Some(self.host), TIMER_FOLLOW_MONITOR, FOLLOW_MONITOR_MS, None);
        }
        self.redraw_select();
    }

    /// 双屏框选前：鼠标移动到另一块显示器时，自动将遮罩与吸附列表切到该屏幕。
    fn poll_follow_monitor(&mut self) {
        let can_switch = matches!(
            &self.mode,
            Mode::Select { selection: None, drag: None, .. }
        );
        if !can_switch {
            return;
        }
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        let mon = ui::monitor_of(pt.x, pt.y);
        if mon == self.full {
            return;
        }
        self.full = mon;
        self.scale = capture::monitor_dpi(pt.x, pt.y) as f32 / 96.0;
        UiWindows::hide(self.ui.overlay);
        let Some(frozen) = capture::capture_rect(mon) else {
            UiWindows::show_at(self.ui.overlay, mon);
            return;
        };
        let ignore = self.all_own_hwnds();
        let snap_rects = capture::enum_snap_rects(mon, &ignore);
        let snap_rect = find_snap(&snap_rects, pt.x, pt.y);
        self.mode = Mode::Select {
            frozen,
            snap_rects,
            snap_rect,
            selection: None,
            drag: None,
            hover_pt: Some((pt.x, pt.y)),
            tool: AnnotTool::None,
            annotations: Vec::new(),
            active_annot: None,
        };
        UiWindows::show_at(self.ui.overlay, mon);
        unsafe {
            let _ = SetForegroundWindow(self.ui.overlay);
        }
        self.redraw_select();
    }

    fn on_overlay_lbutton_down(&mut self, lx: i32, ly: i32) {
        let sx = self.full.x + lx;
        let sy = self.full.y + ly;

        if let Mode::Select { selection, drag, tool, annotations, active_annot, .. } = &mut self.mode {
            if let Some(sel) = *selection {
                if *tool != AnnotTool::None && sel.contains(sx, sy) {
                    let kind = match *tool {
                        AnnotTool::Rect => AnnotKind::Rect,
                        AnnotTool::Arrow => AnnotKind::Arrow,
                        AnnotTool::Mosaic => AnnotKind::Mosaic,
                        AnnotTool::None => unreachable!(),
                    };
                    *drag = Some(DragKind::Draw { kind, ax: sx, ay: sy });
                    *active_annot = Some(Annotation { kind, x0: sx, y0: sy, x1: sx, y1: sy });
                } else if let Some(handle) = ui::hit_selection(sel, sx, sy) {
                    *drag = Some(DragKind::Adjust { handle, orig: sel, ax: sx, ay: sy });
                } else {
                    annotations.clear();
                    *active_annot = None;
                    *tool = AnnotTool::None;
                    *selection = None;
                    *drag = Some(DragKind::Create { ax: sx, ay: sy });
                }
            } else {
                *drag = Some(DragKind::Create { ax: sx, ay: sy });
            }
            unsafe {
                SetCapture(self.ui.overlay);
            }
            self.redraw_select();
        }
    }

    fn on_overlay_mouse_move(&mut self, lx: i32, ly: i32) {
        let sx = self.full.x + lx;
        let sy = self.full.y + ly;
        let full = self.full;
        let mut dirty = false;
        let mut next_cursor: Option<Handle> = None;

        if let Mode::Select { snap_rects, snap_rect, selection, drag, hover_pt, active_annot, .. } =
            &mut self.mode
        {
            let prev_pt = *hover_pt;
            *hover_pt = Some((sx, sy));
            match *drag {
                Some(DragKind::Create { ax, ay }) => {
                    let r = Rect::from_points(ax, ay, sx, sy, full);
                    if r.w >= 4 && r.h >= 4 {
                        *selection = Some(r);
                    }
                    dirty = true;
                }
                Some(DragKind::Adjust { handle, orig, ax, ay }) => {
                    let dx = sx - ax;
                    let dy = sy - ay;
                    *selection = Some(apply_drag(orig, handle, dx, dy, full));
                    next_cursor = Some(handle);
                    dirty = true;
                }
                Some(DragKind::Draw { kind, ax, ay }) => {
                    if let Some(sel) = *selection {
                        let cx = sx.clamp(sel.x, sel.x + sel.w - 1);
                        let cy = sy.clamp(sel.y, sel.y + sel.h - 1);
                        *active_annot = Some(Annotation { kind, x0: ax, y0: ay, x1: cx, y1: cy });
                        dirty = true;
                    }
                }
                None => {
                    if let Some(sel) = *selection {
                        next_cursor = ui::hit_selection(sel, sx, sy);
                    } else {
                        let new_snap = find_snap(snap_rects, sx, sy);
                        if new_snap != *snap_rect || prev_pt != *hover_pt {
                            *snap_rect = new_snap;
                            dirty = true;
                        }
                    }
                }
            }
        }
        if next_cursor != self.cursor_handle {
            self.cursor_handle = next_cursor;
            self.apply_overlay_cursor();
        }

        if dirty {
            self.redraw_select();
        }
    }

    fn on_overlay_lbutton_up(&mut self, lx: i32, ly: i32) {
        unsafe {
            let _ = ReleaseCapture();
        }
        let sx = self.full.x + lx;
        let sy = self.full.y + ly;
        let full = self.full;
        let mut remembered: Option<Rect> = None;

        if let Mode::Select { snap_rect, selection, drag, annotations, active_annot, .. } =
            &mut self.mode
        {
            if let Some(kind) = drag.take() {
                match kind {
                    DragKind::Create { ax, ay } => {
                        let dist = (sx - ax).abs().max((sy - ay).abs());
                        if dist < 6 {
                            if let Some(sr) = *snap_rect {
                                *selection = Some(sr);
                            }
                        } else {
                            let r = Rect::from_points(ax, ay, sx, sy, full);
                            if r.w >= 8 && r.h >= 8 {
                                *selection = Some(r);
                            }
                        }
                    }
                    DragKind::Draw { .. } => {
                        if let Some(ann) = active_annot.take() {
                            if (ann.x1 - ann.x0).abs().max((ann.y1 - ann.y0).abs()) >= 4 {
                                annotations.push(ann);
                            }
                        }
                    }
                    DragKind::Adjust { .. } => {}
                }
            }
            remembered = *selection;
        }
        if let Some(r) = remembered {
            self.last_selection = Some(r);
        }
        self.redraw_select();
    }

    fn redraw_select(&mut self) {
        let full = self.full;
        let scale = self.scale;
        let (toolbar_sel, active_tool, can_undo) = match &self.mode {
            Mode::Select {
                frozen,
                snap_rect,
                selection,
                drag,
                hover_pt,
                tool,
                annotations,
                active_annot,
                ..
            } => {
                let mut draw_list: Vec<Annotation> = Vec::with_capacity(annotations.len() + 1);
                draw_list.extend_from_slice(annotations);
                if let Some(cur) = active_annot {
                    draw_list.push(*cur);
                }
                self.ui.render_select(
                    full,
                    frozen,
                    *selection,
                    *snap_rect,
                    if selection.is_none() { *hover_pt } else { None },
                    &draw_list,
                    scale,
                );
                let show_tb = if drag.is_none() { *selection } else { None };
                (show_tb, *tool, !annotations.is_empty())
            }
            _ => (None, AnnotTool::None, false),
        };
        if let Some(sel) = toolbar_sel {
            let ocr_enabled = self.cfg.ocr_enabled();
            let r = ui::toolbar_rect_screen(sel, full, scale, ocr_enabled);
            if let Some(panel) = Self::ensure_panel(
                &mut self.toolbar_panel,
                self.ui.toolbar,
                ui::toolbar_log_w(ocr_enabled),
                ui::TOOLBAR_LOG_H,
                scale,
                true,
            ) {
                let mut app = ToolbarApp {
                    active_tool,
                    can_undo,
                    format: self.cfg.save_format,
                    ocr_enabled,
                    clicked: None,
                };
                panel.present_force(&mut app);
            }
            UiWindows::show_at(self.ui.toolbar, r);
        } else {
            UiWindows::hide(self.ui.toolbar);
        }
    }

    fn set_save_format(&mut self, fmt: SaveFormat) {
        if fmt == self.cfg.save_format {
            return;
        }
        self.cfg.save_format = fmt;
        config::persist_shot_string("save_format", fmt.as_str());
    }

    fn remember_save_as_dir(&mut self, path: &std::path::Path) {
        if let Some(parent) = path.parent() {
            let s = parent.to_string_lossy().into_owned();
            if !s.is_empty() && s != self.cfg.save_as_dir {
                self.cfg.save_as_dir = s.clone();
                config::persist_shot_string("save_as_dir", &s);
            }
        }
    }

    fn on_toolbar_mouse(&mut self, msg: u32, x: i32, y: i32) {
        let mut action = None;
        let fmt = self.cfg.save_format;
        let (active_tool, can_undo) = match &self.mode {
            Mode::Select { tool, annotations, .. } => (*tool, !annotations.is_empty()),
            _ => return,
        };
        let ocr_enabled = self.cfg.ocr_enabled();
        if let Some(panel) = self.toolbar_panel.as_mut() {
            let mut app = ToolbarApp { active_tool, can_undo, format: fmt, ocr_enabled, clicked: None };
            match msg {
                WM_MOUSEMOVE => panel.pointer_move(x, y, &mut app),
                WM_LBUTTONDOWN => panel.pointer_down(x, y, &mut app),
                WM_LBUTTONUP => panel.pointer_up(x, y, &mut app),
                _ => {}
            }
            action = app.clicked;
        }
        if let Some(act) = action {
            let sel = match &self.mode {
                Mode::Select { selection: Some(s), .. } => *s,
                _ => return,
            };
            let toggle_tool = |cur: AnnotTool, target: AnnotTool| {
                if cur == target { AnnotTool::None } else { target }
            };
            match act {
                ToolbarAction::AnnotRect => {
                    if let Mode::Select { tool, .. } = &mut self.mode {
                        *tool = toggle_tool(*tool, AnnotTool::Rect);
                    }
                    self.redraw_select();
                }
                ToolbarAction::AnnotArrow => {
                    if let Mode::Select { tool, .. } = &mut self.mode {
                        *tool = toggle_tool(*tool, AnnotTool::Arrow);
                    }
                    self.redraw_select();
                }
                ToolbarAction::AnnotMosaic => {
                    if let Mode::Select { tool, .. } = &mut self.mode {
                        *tool = toggle_tool(*tool, AnnotTool::Mosaic);
                    }
                    self.redraw_select();
                }
                ToolbarAction::Undo => {
                    if let Mode::Select { annotations, .. } = &mut self.mode {
                        annotations.pop();
                    }
                    self.redraw_select();
                }
                ToolbarAction::AutoScroll => {
                    self.last_selection = Some(sel);
                    self.start_scroll(sel, true);
                }
                ToolbarAction::ManualScroll => {
                    self.last_selection = Some(sel);
                    self.start_scroll(sel, false);
                }
                ToolbarAction::Record => {
                    if record::show_record_menu(self.ui.toolbar, &mut self.record_opts) {
                        self.last_selection = Some(sel);
                        let delay = self.record_opts.delay_secs;
                        if delay > 0 {
                            self.start_delay_record(sel, delay);
                        } else {
                            self.start_record(sel);
                        }
                    } else {
                        unsafe {
                            let _ = SetForegroundWindow(self.ui.overlay);
                        }
                        self.redraw_select();
                    }
                }
                ToolbarAction::DelayShot => {
                    let picked = ui::show_delay_menu(self.ui.toolbar);
                    if let Some(secs) = picked {
                        self.start_delay_shot(secs);
                    } else {
                        unsafe {
                            let _ = SetForegroundWindow(self.ui.overlay);
                        }
                        let r = ui::toolbar_rect_screen(sel, self.full, self.scale, self.cfg.ocr_enabled());
                        UiWindows::show_at(self.ui.toolbar, r);
                    }
                }
                ToolbarAction::ScanQr => self.scan_qr_and_close(sel),
                ToolbarAction::Ocr => self.ocr_and_close(sel),
                ToolbarAction::PickFormat => {
                    if let Some(picked) = ui::show_format_menu(self.ui.toolbar, self.cfg.save_format) {
                        self.set_save_format(picked);
                    }
                    unsafe {
                        let _ = SetForegroundWindow(self.ui.overlay);
                    }
                    // SetForegroundWindow(overlay) 会把 overlay 提到 toolbar 之上，必须重新置顶 toolbar
                    self.redraw_select();
                }
                ToolbarAction::Save => self.save_selection_and_close(sel),
                ToolbarAction::SaveAs => self.save_as_selection_and_close(sel),
                ToolbarAction::Copy => self.copy_selection_and_close(sel),
                ToolbarAction::Cancel => self.cancel_all(),
            }
        }
    }

    fn on_key(&mut self, hwnd: HWND, vk: u32) {
        const VK_S: u32 = b'S' as u32;
        const VK_M: u32 = b'M' as u32;
        const VK_C: u32 = b'C' as u32;
        const VK_Z: u32 = b'Z' as u32;
        const VK_Q: u32 = b'Q' as u32;
        const VK_O: u32 = b'O' as u32;
        const VK_A: u32 = b'A' as u32;
        const VK_R: u32 = b'R' as u32;
        const VK_0: u32 = b'0' as u32;
        const VK_1: u32 = b'1' as u32;
        const VK_OEM_PLUS: u32 = 0xBB;
        const VK_OEM_MINUS: u32 = 0xBD;
        let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };

        match &self.mode {
            Mode::Select { selection, .. } => {
                let sel = *selection;
                if vk == VK_ESCAPE.0 as u32 {
                    self.cancel_all();
                } else if vk == VK_RETURN.0 as u32 || (ctrl && vk == VK_C) {
                    if let Some(r) = sel {
                        self.copy_selection_and_close(r);
                    }
                } else if ctrl && vk == VK_S {
                    if let Some(r) = sel {
                        self.save_selection_and_close(r);
                    }
                } else if ctrl && vk == VK_Z {
                    if let Mode::Select { annotations, .. } = &mut self.mode {
                        if annotations.pop().is_some() {
                            self.redraw_select();
                        }
                    }
                } else if !ctrl && vk == VK_C && sel.is_none() {
                    self.copy_color_under_cursor();
                } else if !ctrl && vk == VK_A {
                    let full = self.full;
                    if let Mode::Select { selection, .. } = &mut self.mode {
                        *selection = Some(full);
                    }
                    self.last_selection = Some(full);
                    self.redraw_select();
                } else if !ctrl && vk == VK_R {
                    if let Some(last) = self.last_selection {
                        let clamped = last.clamp_into(self.full);
                        if clamped.w >= 8 && clamped.h >= 8 {
                            if let Mode::Select { selection, .. } = &mut self.mode {
                                *selection = Some(clamped);
                            }
                            self.redraw_select();
                        }
                    }
                } else if !ctrl && vk == VK_Q {
                    if let Some(r) = sel {
                        self.scan_qr_and_close(r);
                    }
                } else if !ctrl && vk == VK_O && self.cfg.ocr_enabled() {
                    if let Some(r) = sel {
                        self.ocr_and_close(r);
                    }
                } else if !ctrl && vk == VK_S {
                    if let Some(r) = sel {
                        self.last_selection = Some(r);
                        self.start_scroll(r, true);
                    }
                } else if !ctrl && vk == VK_M {
                    if let Some(r) = sel {
                        self.last_selection = Some(r);
                        self.start_scroll(r, false);
                    }
                } else {
                    let step = if shift { 10 } else { 1 };
                    let (dx, dy) = match vk {
                        v if v == VK_LEFT.0 as u32 => (-step, 0),
                        v if v == VK_RIGHT.0 as u32 => (step, 0),
                        v if v == VK_UP.0 as u32 => (0, -step),
                        v if v == VK_DOWN.0 as u32 => (0, step),
                        _ => (0, 0),
                    };
                    if dx != 0 || dy != 0 {
                        if let Some(r) = sel {
                            let next = if ctrl {
                                Rect::new(
                                    r.x,
                                    r.y,
                                    (r.w + dx).clamp(16, (self.full.x + self.full.w - r.x).max(16)),
                                    (r.h + dy).clamp(16, (self.full.y + self.full.h - r.y).max(16)),
                                )
                            } else {
                                Rect::new(r.x + dx, r.y + dy, r.w, r.h).clamp_into(self.full)
                            };
                            if let Mode::Select { selection, .. } = &mut self.mode {
                                *selection = Some(next);
                            }
                            self.last_selection = Some(next);
                            self.redraw_select();
                        } else {
                            let full = self.full;
                            let moved = if let Mode::Select {
                                snap_rects,
                                snap_rect,
                                drag: None,
                                hover_pt,
                                ..
                            } = &mut self.mode
                            {
                                let (hx, hy) = hover_pt.unwrap_or((full.x, full.y));
                                let nx = (hx + dx).clamp(full.x, full.x + full.w.max(1) - 1);
                                let ny = (hy + dy).clamp(full.y, full.y + full.h.max(1) - 1);
                                *hover_pt = Some((nx, ny));
                                *snap_rect = find_snap(snap_rects, nx, ny);
                                Some((nx, ny))
                            } else {
                                None
                            };
                            if let Some((nx, ny)) = moved {
                                unsafe {
                                    let _ = SetCursorPos(nx, ny);
                                }
                                self.redraw_select();
                            }
                        }
                    }
                }
            }
            Mode::Scroll(_) => {
                if vk == VK_ESCAPE.0 as u32 {
                    self.cancel_all();
                } else if vk == VK_RETURN.0 as u32 {
                    self.finish_scroll_to_preview();
                }
            }
            Mode::Preview { .. } if hwnd == self.ui.preview => {
                if vk == VK_ESCAPE.0 as u32 {
                    self.cancel_all();
                } else if vk == VK_RETURN.0 as u32 || (ctrl && vk == VK_C) {
                    self.preview_copy();
                } else if ctrl && vk == VK_S {
                    self.preview_save();
                } else if vk == VK_HOME.0 as u32 {
                    self.scroll_preview_to(0);
                } else if vk == VK_END.0 as u32 {
                    self.scroll_preview_to(i32::MAX);
                } else if vk == VK_PRIOR.0 as u32 {
                    self.scroll_preview_xy(0, -480);
                } else if vk == VK_NEXT.0 as u32 {
                    self.scroll_preview_xy(0, 480);
                } else if vk == VK_UP.0 as u32 {
                    self.scroll_preview_xy(0, -80);
                } else if vk == VK_DOWN.0 as u32 {
                    self.scroll_preview_xy(0, 80);
                } else if vk == VK_Q && !ctrl {
                    self.preview_scan_qr();
                } else if vk == VK_O && !ctrl && self.cfg.ocr_enabled() {
                    self.preview_ocr();
                } else if vk == VK_0 {
                    self.set_preview_zoom(None);
                } else if vk == VK_1 && !ctrl {
                    self.set_preview_zoom(Some(1.0));
                } else if ctrl && vk == VK_OEM_PLUS {
                    self.step_preview_zoom(1.25);
                } else if ctrl && vk == VK_OEM_MINUS {
                    self.step_preview_zoom(1.0 / 1.25);
                }
            }
            _ => {}
        }
    }

    fn copy_color_under_cursor(&mut self) {
        let sampled = match &self.mode {
            Mode::Select { frozen, hover_pt: Some((hx, hy)), .. } => {
                let w = self.full.w.max(1) as usize;
                let h = self.full.h.max(1) as usize;
                let lx = (*hx - self.full.x).clamp(0, w as i32 - 1) as usize;
                let ly = (*hy - self.full.y).clamp(0, h as i32 - 1) as usize;
                let idx = (ly * w + lx) * 4;
                if idx + 2 < frozen.len() {
                    Some((frozen[idx + 2], frozen[idx + 1], frozen[idx]))
                } else {
                    None
                }
            }
            _ => None,
        };
        let Some((r, g, b)) = sampled else {
            return;
        };
        let hex = format!("#{:02X}{:02X}{:02X}", r, g, b);
        self.cancel_all();
        if crate::win::set_clipboard_text(&hex) {
            self.show_toast("已复制颜色值", &format!("{hex}  RGB({r}, {g}, {b})"), true);
        } else {
            self.show_toast("复制失败", "剪贴板写入失败", false);
        }
    }

    fn crop_selection_with_annotations(&self, sel: Rect) -> Option<Vec<u8>> {
        let (frozen, annotations) = match &self.mode {
            Mode::Select { frozen, annotations, .. } => (frozen, annotations),
            _ => return None,
        };
        let mut pixels = capture::crop_bgra(frozen, self.full, sel)?;
        if !annotations.is_empty() {
            ui::draw_annotations_bgra(&mut pixels, sel, None, annotations, self.scale);
        }
        Some(pixels)
    }

    fn scan_qr_and_close(&mut self, sel: Rect) {
        let pixels = match &self.mode {
            Mode::Select { frozen, .. } => capture::crop_bgra(frozen, self.full, sel),
            _ => None,
        };
        let Some(pixels) = pixels else {
            self.cancel_all();
            return;
        };
        let results = capture::decode_qr_bgra(&pixels, sel.w as u32, sel.h as u32);
        self.cancel_all();
        if results.is_empty() {
            self.show_toast("未识别到二维码", "请确认选区包含清晰的二维码", false);
            return;
        }
        let joined = results.join("\n");
        if crate::win::set_clipboard_text(&joined) {
            let title = if results.len() == 1 {
                "已识别二维码并复制".to_string()
            } else {
                format!("已识别 {} 个二维码并复制", results.len())
            };
            let first = &results[0];
            let preview: String = if first.chars().count() > 28 {
                format!("{}...", first.chars().take(28).collect::<String>())
            } else {
                first.clone()
            };
            self.show_toast(&title, &preview, true);
        } else {
            self.show_toast("复制失败", "剪贴板写入失败", false);
        }
    }

    fn ocr_and_close(&mut self, sel: Rect) {
        if !self.cfg.ocr_enabled() {
            return;
        }
        let pixels = match &self.mode {
            Mode::Select { frozen, .. } => capture::crop_bgra(frozen, self.full, sel),
            _ => None,
        };
        let Some(pixels) = pixels else {
            self.cancel_all();
            return;
        };
        let ak = self.cfg.ocr_api_key_bd.trim().to_string();
        let sk = self.cfg.ocr_secret_key_bd.trim().to_string();
        self.cancel_all();
        ocr::start(ak, sk, pixels, sel.w as u32, sel.h as u32);
    }

    fn copy_selection_and_close(&mut self, sel: Rect) {
        let Some(pixels) = self.crop_selection_with_annotations(sel) else {
            self.cancel_all();
            return;
        };
        self.last_selection = Some(sel);
        let ok = capture::copy_bgra_to_clipboard(&pixels, sel.w as u32, sel.h as u32);
        self.cancel_all();
        if ok {
            self.show_toast("已复制到剪贴板", &format!("{} × {} px", sel.w, sel.h), true);
        } else {
            self.show_toast("复制失败", "剪贴板写入失败", false);
        }
    }

    fn save_selection_and_close(&mut self, sel: Rect) {
        let Some(pixels) = self.crop_selection_with_annotations(sel) else {
            self.cancel_all();
            return;
        };
        self.last_selection = Some(sel);
        let fmt = self.cfg.save_format;
        let dir = self.cfg.save_dir_resolved();
        let path = capture::next_save_path(&dir, false, fmt);
        let res = capture::save_image(&path, &pixels, sel.w as u32, sel.h as u32, fmt);
        self.cancel_all();
        match res {
            Ok(()) => self.show_save_toast(
                &format!("已保存 ({})", fmt.label()),
                &save_toast_detail(sel.w as u32, sel.h as u32, &path),
                &path,
            ),
            Err(e) => self.show_toast("保存失败", &e, false),
        }
    }

    fn save_as_selection_and_close(&mut self, sel: Rect) {
        let Some(pixels) = self.crop_selection_with_annotations(sel) else {
            self.cancel_all();
            return;
        };
        let init_dir = self.cfg.save_as_dir_resolved();
        let Some(path) = capture::pick_save_as_path(self.ui.overlay, &init_dir, false, self.cfg.save_format) else {
            unsafe {
                let _ = SetForegroundWindow(self.ui.overlay);
            }
            self.redraw_select();
            return;
        };
        self.last_selection = Some(sel);
        let fmt = capture::format_for_path(&path, self.cfg.save_format);
        self.remember_save_as_dir(&path);
        let res = capture::save_image(&path, &pixels, sel.w as u32, sel.h as u32, fmt);
        self.cancel_all();
        match res {
            Ok(()) => self.show_save_toast(
                &format!("已另存为 ({})", fmt.label()),
                &save_toast_detail(sel.w as u32, sel.h as u32, &path),
                &path,
            ),
            Err(e) => self.show_toast("保存失败", &e, false),
        }
    }

    fn start_scroll(&mut self, region: Rect, request_auto: bool) {
        self.ui.pass_through(true);
        UiWindows::hide(self.ui.toolbar);
        UiWindows::hide(self.ui.overlay);

        // 先检测目标窗口权限：如果是管理员窗口（如任务管理器），直接诚实切到手动模式并说明原因
        let elevated_block = request_auto && capture::target_needs_elevation(region);
        let auto_mode = request_auto && !elevated_block;

        let (status_text, dot_color) = if elevated_block {
            ("管理员窗口需手动滚".into(), Color::hex(0xf59e0b))
        } else if auto_mode {
            ("准备自动滚动…".into(), Color::hex(0x22c55e))
        } else {
            ("手动滚动中，滚完点完成".into(), Color::hex(0x3b82f6))
        };

        let initial_step = adaptive_wheel_step(region.h, self.cfg.auto_scroll_step);
        log::info(format!(
            "[shot] start_scroll region={}x{} auto={} elevated_block={} step={} (cfg={})",
            region.w, region.h, auto_mode, elevated_block, initial_step, self.cfg.auto_scroll_step
        ));
        let state = ScrollState {
            region,
            stitcher: Stitcher::new(self.cfg.max_height),
            frames: 0,
            auto_mode,
            paused: false,
            manual_only: !auto_mode,
            idle_wheels: 0,
            current_step: initial_step,
            next_wheel_at_ms: 0,
            last_manual_try_ms: 0,
            manual_low_matches: 0,
            phase: ScrollPhase::Prime { ready_at_ms: now_ms() + 140 },
            baseline_frame: Vec::new(),
            candidate_frame: Vec::new(),
            status_text,
            dot_color,
        };
        self.mode = Mode::Scroll(state);
        self.register_scroll_hotkeys();
        if auto_mode {
            self.install_mouse_hook();
        }

        let scale = self.scale;
        let bar_w = (SCROLL_BAR_LOG_W * scale) as i32;
        let bar_h = (SCROLL_BAR_LOG_H * scale) as i32;
        let sx = (region.x + (region.w - bar_w) / 2)
            .clamp(self.full.x + 8, (self.full.x + self.full.w - bar_w - 8).max(self.full.x + 8));
        let sy = if region.y + region.h + 10 + bar_h <= self.full.y + self.full.h {
            region.y + region.h + 10
        } else if region.y >= self.full.y + bar_h + 10 {
            region.y - bar_h - 10
        } else {
            self.full.y + self.full.h - bar_h - 16
        };
        let _ = Self::ensure_panel(
            &mut self.scroll_panel,
            self.ui.scroll_bar,
            SCROLL_BAR_LOG_W,
            SCROLL_BAR_LOG_H,
            scale,
            true,
        );
        self.render_scroll_bar(true);
        UiWindows::show_at(self.ui.scroll_bar, Rect::new(sx, sy, bar_w, bar_h));

        unsafe {
            SetTimer(Some(self.host), TIMER_SCROLL, SCROLL_TICK_MS, None);
        }
    }

    fn on_user_manual_wheel(&mut self) {
        let switched = if let Mode::Scroll(st) = &mut self.mode {
            if st.auto_mode && !st.paused {
                st.auto_mode = false;
                st.manual_only = true;
                st.paused = false;
                st.idle_wheels = 0;
                st.phase = ScrollPhase::ManualWait { settling_since_ms: None, last_change_ms: now_ms() };
                st.status_text = "已切手动滚动".into();
                st.dot_color = Color::hex(0x3b82f6);
                true
            } else {
                false
            }
        } else {
            false
        };
        if switched {
            // 手动模式下不再需要全局鼠标钩子，避免拼接计算阻塞鼠标消息链
            self.remove_mouse_hook();
            self.render_scroll_bar(false);
        }
    }

    fn on_scroll_bar_mouse(&mut self, msg: u32, x: i32, y: i32) {
        let mut action = None;
        let is_record = matches!(self.mode, Mode::Record(_));
        if let Some(panel) = self.scroll_panel.as_mut() {
            let mut app = match &self.mode {
                Mode::Scroll(st) => ScrollBarApp {
                    status_text: st.status_text.clone(),
                    dot_color: st.dot_color,
                    detail_text: format!("{} px · {} 帧", st.stitcher.height(), st.frames),
                    paused: st.paused,
                    manual_only: st.manual_only,
                    clicked: None,
                },
                Mode::Record(st) => {
                    let s = st.session.stats();
                    ScrollBarApp {
                        status_text: st.status_text.clone(),
                        dot_color: st.dot_color,
                        detail_text: format!(
                            "{} · {}",
                            record::format_duration(s.elapsed_ms),
                            record::format_bytes(s.file_bytes)
                        ),
                        paused: s.paused,
                        manual_only: false,
                        clicked: None,
                    }
                }
                _ => return,
            };
            match msg {
                WM_MOUSEMOVE => panel.pointer_move(x, y, &mut app),
                WM_LBUTTONDOWN => panel.pointer_down(x, y, &mut app),
                WM_LBUTTONUP => panel.pointer_up(x, y, &mut app),
                _ => {}
            }
            action = app.clicked;
        }
        if let Some(act) = action {
            if is_record {
                match act {
                    ScrollBarAction::TogglePause => self.toggle_record_pause(),
                    ScrollBarAction::Finish => self.finish_record(),
                    ScrollBarAction::Cancel => self.cancel_all(),
                }
            } else {
                match act {
                    ScrollBarAction::TogglePause => self.toggle_scroll_pause(),
                    ScrollBarAction::Finish => self.finish_scroll_to_preview(),
                    ScrollBarAction::Cancel => self.cancel_all(),
                }
            }
        }
    }

    fn toggle_scroll_pause(&mut self) {
        let mut need_hook: Option<bool> = None;
        if let Mode::Scroll(st) = &mut self.mode {
            if st.manual_only || st.paused {
                if capture::target_needs_elevation(st.region) {
                    st.status_text = "管理员窗口需手动滚".into();
                    st.dot_color = Color::hex(0xf59e0b);
                } else {
                    st.paused = false;
                    st.manual_only = false;
                    st.auto_mode = true;
                    st.idle_wheels = 0;
                    st.phase = ScrollPhase::SendingWheel;
                    st.status_text = "自动滚动中…".into();
                    st.dot_color = Color::hex(0x22c55e);
                    need_hook = Some(true);
                }
            } else {
                st.paused = true;
                st.auto_mode = false;
                st.phase = ScrollPhase::ManualWait { settling_since_ms: None, last_change_ms: now_ms() };
                st.status_text = "已暂停（可手动滚）".into();
                st.dot_color = Color::hex(0xf59e0b);
                need_hook = Some(false);
            }
        }
        match need_hook {
            Some(true) => self.install_mouse_hook(),
            Some(false) => self.remove_mouse_hook(),
            None => {}
        }
        self.render_scroll_bar(false);
    }

    fn tick_scroll(&mut self) {
        let mut finish = false;
        let max_step = adaptive_wheel_step(
            match &self.mode {
                Mode::Scroll(st) => st.region.h,
                _ => 600,
            },
            self.cfg.auto_scroll_step,
        );
        let now = now_ms();
        let own_hwnds = self.all_own_hwnds();

        if let Mode::Scroll(st) = &mut self.mode {
            match st.phase {
                ScrollPhase::Prime { ready_at_ms } => {
                    if now < ready_at_ms {
                        return;
                    }
                    let Some(first) = capture::capture_rect(st.region) else {
                        self.finish_scroll_to_preview();
                        return;
                    };
                    let _ = st.stitcher.push(&first, st.region.w as u32, st.region.h as u32);
                    st.frames = 1;
                    st.baseline_frame = first.clone();
                    st.candidate_frame = first;

                    if st.auto_mode {
                        capture::activate_target_window(st.region, &own_hwnds);
                        let mut pt = POINT::default();
                        unsafe {
                            let _ = GetCursorPos(&mut pt);
                        }
                        capture::place_cursor_for_scroll(st.region, (pt.x, pt.y));
                        st.phase = ScrollPhase::SendingWheel;
                        st.status_text = "自动滚动中…".into();
                        st.dot_color = Color::hex(0x22c55e);
                    } else {
                        st.phase = ScrollPhase::ManualWait {
                            settling_since_ms: None,
                            last_change_ms: now,
                        };
                    }
                }
                ScrollPhase::SendingWheel => {
                    if st.paused || !st.auto_mode {
                        st.phase = ScrollPhase::ManualWait {
                            settling_since_ms: None,
                            last_change_ms: now,
                        };
                        return;
                    }
                    if now < st.next_wheel_at_ms {
                        return;
                    }
                    capture::activate_target_window(st.region, &own_hwnds);
                    let mut pt = POINT::default();
                    unsafe {
                        let _ = GetCursorPos(&mut pt);
                    }
                    capture::place_cursor_for_scroll(st.region, (pt.x, pt.y));
                    capture::send_wheel(-st.current_step);
                    st.phase = ScrollPhase::WaitingChange { sent_at_ms: now };
                    st.status_text = if st.idle_wheels > 0 {
                        format!("等待画面 ({}/{MAX_IDLE_WHEELS_BOTTOM})", st.idle_wheels)
                    } else {
                        "自动滚动中…".into()
                    };
                    st.dot_color = Color::hex(0x22c55e);
                }
                ScrollPhase::WaitingChange { sent_at_ms } => {
                    let Some(frame) = capture::capture_rect(st.region) else {
                        return;
                    };
                    let diff = stitch::frame_diff_stats(
                        &st.baseline_frame,
                        &frame,
                        st.region.w as u32,
                        st.region.h as u32,
                    );
                    if diff.changed_ratio > 0.035 || diff.mad > 4.5 {
                        st.candidate_frame = frame;
                        st.phase = ScrollPhase::Settling {
                            entered_at_ms: now,
                            last_change_ms: now,
                        };
                        st.status_text = "等待画面稳定…".into();
                        st.dot_color = Color::hex(0xf59e0b);
                    } else if now.saturating_sub(sent_at_ms) >= WAIT_CHANGE_TIMEOUT_MS {
                        st.idle_wheels += 1;
                        if st.frames <= 1 && st.idle_wheels >= MAX_IDLE_WHEELS_FALLBACK {
                            // 首帧就没动过：不要直接关掉预览，友好切为手动模式
                            st.auto_mode = false;
                            st.manual_only = true;
                            st.idle_wheels = 0;
                            st.phase = ScrollPhase::ManualWait {
                                settling_since_ms: None,
                                last_change_ms: now,
                            };
                            st.status_text = "未响应，请手动滚动".into();
                            st.dot_color = Color::hex(0xf59e0b);
                        } else if st.frames > 1 && st.idle_wheels >= MAX_IDLE_WHEELS_BOTTOM {
                            st.status_text = "已到底部".into();
                            finish = true;
                        } else {
                            st.phase = ScrollPhase::SendingWheel;
                            st.status_text = format!("等待远程画面 ({})", st.idle_wheels);
                            st.dot_color = Color::hex(0xf59e0b);
                        }
                    }
                }
                ScrollPhase::Settling { entered_at_ms, last_change_ms } => {
                    let Some(frame) = capture::capture_rect(st.region) else {
                        return;
                    };
                    let diff = stitch::frame_diff_stats(
                        &st.candidate_frame,
                        &frame,
                        st.region.w as u32,
                        st.region.h as u32,
                    );
                    let mut last_chg = last_change_ms;
                    if diff.changed_ratio > 0.015 || diff.mad > 3.0 {
                        st.candidate_frame = frame;
                        last_chg = now;
                        st.phase = ScrollPhase::Settling {
                            entered_at_ms,
                            last_change_ms: now,
                        };
                    }
                    let settled = now.saturating_sub(last_chg) >= SETTLE_MS;
                    let timed_out = now.saturating_sub(entered_at_ms) >= MAX_SETTLE_TOTAL_MS;
                    if settled || timed_out {
                        let res = st.stitcher.push(
                            &st.candidate_frame,
                            st.region.w as u32,
                            st.region.h as u32,
                        );
                        st.frames += 1;
                        match res {
                            StitchResult::Appended(_) | StitchResult::Prepended(_) => {
                                st.idle_wheels = 0;
                                st.current_step = max_step;
                                st.baseline_frame.copy_from_slice(&st.candidate_frame);
                                st.next_wheel_at_ms = now + AUTO_WHEEL_GAP_MS;
                                st.phase = ScrollPhase::SendingWheel;
                                st.status_text = "自动滚动中…".into();
                                st.dot_color = Color::hex(0x22c55e);
                            }
                            StitchResult::Unchanged => {
                                st.idle_wheels += 1;
                                st.baseline_frame.copy_from_slice(&st.candidate_frame);
                                if st.idle_wheels >= MAX_IDLE_WHEELS_BOTTOM {
                                    finish = true;
                                } else {
                                    st.next_wheel_at_ms = now + AUTO_WHEEL_GAP_MS;
                                    st.phase = ScrollPhase::SendingWheel;
                                }
                            }
                            StitchResult::LowMatch => {
                                st.idle_wheels += 1;
                                // 降档到最小步长 1 格重试，防止继续跳出视口
                                st.current_step = 1;
                                log::warn(format!(
                                    "[shot] auto LowMatch ({}/{MAX_IDLE_WHEELS_BOTTOM}) h={} frames={} step={}",
                                    st.idle_wheels,
                                    st.stitcher.height(),
                                    st.frames,
                                    st.current_step
                                ));
                                if st.idle_wheels >= MAX_IDLE_WHEELS_BOTTOM + 2 {
                                    st.status_text = "拼接不稳定，已停止".into();
                                    finish = true;
                                } else {
                                    st.status_text = "重对齐中…".into();
                                    st.dot_color = Color::hex(0xf59e0b);
                                    st.next_wheel_at_ms = now + AUTO_WHEEL_GAP_MS;
                                    st.phase = ScrollPhase::SendingWheel;
                                }
                            }
                            StitchResult::LimitReached => {
                                st.status_text = "已达最大高度".into();
                                finish = true;
                            }
                            StitchResult::Initial => {
                                st.baseline_frame.copy_from_slice(&st.candidate_frame);
                                st.phase = ScrollPhase::SendingWheel;
                            }
                        }
                    }
                }
                ScrollPhase::ManualWait { settling_since_ms, last_change_ms } => {
                    // 手动模式已卸载 WH_MOUSE_LL，可安全做带节流的中间帧捕获：
                    // 当用户连续滚了多格尚未停稳、且距上次尝试 >= 150ms 时先抓一帧，
                    // 避免攒到停稳后单次跨度超过一屏导致死锁。
                    let Some(frame) = capture::capture_rect(st.region) else {
                        return;
                    };
                    let base_diff = stitch::frame_diff_stats(
                        &st.baseline_frame,
                        &frame,
                        st.region.w as u32,
                        st.region.h as u32,
                    );
                    if base_diff.changed_ratio > 0.22
                        && now.saturating_sub(st.last_manual_try_ms) >= 150
                    {
                        st.last_manual_try_ms = now;
                        let res = st.stitcher.push(&frame, st.region.w as u32, st.region.h as u32);
                        if matches!(res, StitchResult::Appended(_) | StitchResult::Prepended(_)) {
                            st.frames += 1;
                            st.manual_low_matches = 0;
                            st.baseline_frame.copy_from_slice(&frame);
                            st.candidate_frame = frame;
                            st.status_text = "手动滚动中，滚完点完成".into();
                            st.dot_color = Color::hex(0x3b82f6);
                            st.phase = ScrollPhase::ManualWait {
                                settling_since_ms: None,
                                last_change_ms: now,
                            };
                            self.render_scroll_bar(false);
                            return;
                        } else if res == StitchResult::LimitReached {
                            finish = true;
                        }
                    }

                    match settling_since_ms {
                        None => {
                            if base_diff.changed_ratio > 0.03 || base_diff.mad > 4.0 {
                                st.candidate_frame = frame;
                                st.phase = ScrollPhase::ManualWait {
                                    settling_since_ms: Some(now),
                                    last_change_ms: now,
                                };
                            }
                        }
                        Some(entered) => {
                            let diff = stitch::frame_diff_stats(
                                &st.candidate_frame,
                                &frame,
                                st.region.w as u32,
                                st.region.h as u32,
                            );
                            let mut lchg = last_change_ms;
                            if diff.changed_ratio > 0.015 || diff.mad > 3.0 {
                                st.candidate_frame = frame;
                                lchg = now;
                                st.phase = ScrollPhase::ManualWait {
                                    settling_since_ms: Some(entered),
                                    last_change_ms: now,
                                };
                            }
                            if now.saturating_sub(lchg) >= SETTLE_MS
                                || now.saturating_sub(entered) >= MAX_SETTLE_TOTAL_MS
                            {
                                st.last_manual_try_ms = now;
                                let res = st.stitcher.push(
                                    &st.candidate_frame,
                                    st.region.w as u32,
                                    st.region.h as u32,
                                );
                                st.frames += 1;
                                if res == StitchResult::LowMatch {
                                    let limit = self.cfg.manual_low_match_limit.max(1);
                                    st.manual_low_matches += 1;
                                    if st.manual_low_matches > limit {
                                        // 连续超过 limit 次未对齐：自动重设锚点接续到底部
                                        let gap_res = st.stitcher.append_gap(
                                            &st.candidate_frame,
                                            st.region.w as u32,
                                            st.region.h as u32,
                                        );
                                        st.manual_low_matches = 0;
                                        if gap_res == StitchResult::LimitReached {
                                            finish = true;
                                        } else {
                                            log::warn(format!(
                                                "[shot] manual auto-reanchor h={} frames={}",
                                                st.stitcher.height(),
                                                st.frames
                                            ));
                                            st.status_text = "已自动接续，请继续滚动".into();
                                            st.dot_color = Color::hex(0xf59e0b);
                                        }
                                    } else {
                                        log::warn(format!(
                                            "[shot] manual LowMatch ({}/{limit}) h={} frames={} cost={:.1} sticky={:?}",
                                            st.manual_low_matches,
                                            st.stitcher.height(),
                                            st.frames,
                                            st.stitcher.last_best_cost,
                                            st.stitcher.last_sticky,
                                        ));
                                        st.status_text = format!(
                                            "未对齐({}/{limit})，稍回滚可重接",
                                            st.manual_low_matches
                                        );
                                        st.dot_color = Color::hex(0xf59e0b);
                                    }
                                } else {
                                    st.manual_low_matches = 0;
                                    st.status_text = "手动滚动中，滚完点完成".into();
                                    st.dot_color = Color::hex(0x3b82f6);
                                }
                                st.baseline_frame.copy_from_slice(&st.candidate_frame);
                                st.phase = ScrollPhase::ManualWait {
                                    settling_since_ms: None,
                                    last_change_ms: now,
                                };
                                if res == StitchResult::LimitReached {
                                    finish = true;
                                }
                            }
                        }
                    }
                }
            }
        }

        self.render_scroll_bar(false);
        if finish {
            self.finish_scroll_to_preview();
        }
    }

    fn render_scroll_bar(&mut self, force: bool) {
        if let (Some(panel), Mode::Scroll(st)) = (self.scroll_panel.as_mut(), &self.mode) {
            let mut app = ScrollBarApp {
                status_text: st.status_text.clone(),
                dot_color: st.dot_color,
                detail_text: format!("{} px · {} 帧", st.stitcher.height(), st.frames),
                paused: st.paused,
                manual_only: st.manual_only,
                clicked: None,
            };
            if force {
                panel.present_force(&mut app);
            } else {
                panel.render(&mut app);
            }
        }
    }

    fn start_record(&mut self, region: Rect) {
        self.ui.pass_through(true);
        UiWindows::hide(self.ui.toolbar);
        UiWindows::hide(self.ui.overlay);
        unsafe {
            let _ = KillTimer(Some(self.host), TIMER_TOAST);
        }
        UiWindows::hide(self.ui.toast);
        self.toast_path = None;

        let dir = self.cfg.save_dir_resolved();
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.cancel_all();
            self.show_toast("录屏启动失败", &format!("创建保存目录失败: {e}"), false);
            return;
        }
        let path = record::next_record_path(&dir);
        let opts = self.record_opts;
        let session = match RecordSession::start(region, path, opts) {
            Ok(s) => s,
            Err(e) => {
                self.cancel_all();
                self.show_toast("录屏启动失败", &e, false);
                return;
            }
        };
        log::info(format!(
            "[shot] start_record region={}x{} fps={} audio={:?} cursor={} path={}",
            region.w,
            region.h,
            opts.fps,
            opts.audio,
            opts.capture_cursor,
            session.path().display()
        ));
        self.mode = Mode::Record(RecordState {
            session,
            status_text: "录制中".into(),
            dot_color: Color::hex(0xef4444),
        });
        self.register_scroll_hotkeys();

        if opts.hide_bar {
            self.scroll_panel = None;
            UiWindows::hide(self.ui.scroll_bar);
        } else {
            let scale = self.scale;
            let bar_w = (SCROLL_BAR_LOG_W * scale) as i32;
            let bar_h = (SCROLL_BAR_LOG_H * scale) as i32;
            let sx = (region.x + (region.w - bar_w) / 2)
                .clamp(self.full.x + 8, (self.full.x + self.full.w - bar_w - 8).max(self.full.x + 8));
            let sy = if region.y + region.h + 10 + bar_h <= self.full.y + self.full.h {
                region.y + region.h + 10
            } else if region.y >= self.full.y + bar_h + 10 {
                region.y - bar_h - 10
            } else {
                self.full.y + self.full.h - bar_h - 16
            };
            let _ = Self::ensure_panel(
                &mut self.scroll_panel,
                self.ui.scroll_bar,
                SCROLL_BAR_LOG_W,
                SCROLL_BAR_LOG_H,
                scale,
                true,
            );
            self.render_record_bar(true);
            UiWindows::show_at(self.ui.scroll_bar, Rect::new(sx, sy, bar_w, bar_h));
        }
        unsafe {
            SetTimer(Some(self.host), TIMER_RECORD, RECORD_TICK_MS, None);
        }
    }

    fn tick_record(&mut self) {
        let mut notice = None;
        let mut fatal = None;
        if let Mode::Record(st) = &mut self.mode {
            let s = st.session.stats();
            if let Some(n) = s.notice {
                notice = Some(n);
            }
            if let Some(err) = s.error {
                fatal = Some(err);
            }
        } else {
            return;
        }
        if let Some(n) = notice {
            log::warn(format!("[shot] record notice: {n}"));
            self.show_toast("音频提示", &n, false);
        }
        if let Some(err) = fatal {
            self.stop_record_infra();
            self.mode = Mode::Idle;
            trim_working_set();
            self.show_toast("录屏异常中断", &err, false);
            return;
        }
        self.render_record_bar(false);
    }

    fn toggle_record_pause(&mut self) {
        if let Mode::Record(st) = &mut self.mode {
            let next = !st.session.is_paused();
            st.session.set_paused(next);
            if next {
                st.status_text = "已暂停".into();
                st.dot_color = Color::hex(0xf59e0b);
            } else {
                st.status_text = "录制中".into();
                st.dot_color = Color::hex(0xef4444);
            }
        }
        self.render_record_bar(false);
    }

    fn render_record_bar(&mut self, force: bool) {
        if let (Some(panel), Mode::Record(st)) = (self.scroll_panel.as_mut(), &self.mode) {
            let s = st.session.stats();
            let mut app = ScrollBarApp {
                status_text: st.status_text.clone(),
                dot_color: st.dot_color,
                detail_text: format!(
                    "{} · {}",
                    record::format_duration(s.elapsed_ms),
                    record::format_bytes(s.file_bytes)
                ),
                paused: s.paused,
                manual_only: false,
                clicked: None,
            };
            if force {
                panel.present_force(&mut app);
            } else {
                panel.render(&mut app);
            }
        }
    }

    fn finish_record(&mut self) {
        self.stop_record_infra();
        let Mode::Record(st) = std::mem::replace(&mut self.mode, Mode::Idle) else {
            return;
        };
        let res = st.session.finish();
        self.scroll_panel = None;
        self.ui.dib = None;
        self.toolbar_panel = None;
        trim_working_set();
        match res {
            Ok((path, ms, bytes)) => {
                let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("recording.mp4");
                self.show_save_toast(
                    "录屏已保存",
                    &format!("{} · {} · {name}", record::format_duration(ms), record::format_bytes(bytes)),
                    &path,
                );
            }
            Err(e) => {
                self.show_toast("录屏保存失败", &e, false);
            }
        }
    }

    fn stop_record_infra(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.host), TIMER_RECORD);
        }
        self.unregister_scroll_hotkeys();
        UiWindows::hide(self.ui.scroll_bar);
    }

    fn finish_scroll_to_preview(&mut self) {
        self.stop_scroll_infra();
        let mode = std::mem::replace(&mut self.mode, Mode::Idle);
        let Mode::Scroll(st) = mode else {
            return;
        };
        if st.stitcher.is_empty() {
            self.show_toast("未捕获到内容", "请重试滚动长截图", false);
            return;
        }
        // 直接移交画布所有权，避免进入预览时双倍峰值内存
        let (pixels, w, h) = st.stitcher.into_canvas();

        let scale = self.scale;
        let bar_h = (PREVIEW_BAR_LOG_H * scale) as i32;
        let win_w = (w as i32 + 28).clamp((620.0 * scale) as i32, (self.full.w - 100).max(620));
        let win_h = (h as i32 + bar_h + 44).clamp((360.0 * scale) as i32, (self.full.h - 90).max(360));
        let wx = self.full.x + (self.full.w - win_w) / 2;
        let wy = self.full.y + (self.full.h - win_h) / 2;

        UiWindows::show_at(self.ui.preview, Rect::new(wx, wy, win_w, win_h));
        let (cw, ch) = client_size(self.ui.preview);
        self.preview_cache = PreviewCache::build(&pixels, w, h, cw, None);
        self.mode = Mode::Preview {
            pixels,
            w,
            h,
            scroll_x: 0,
            scroll_y: 0,
            zoom: None,
            dragging_sb: false,
        };
        self.layout_preview_bar(cw, ch, bar_h, true);
        unsafe {
            let _ = ShowWindow(self.ui.preview, SW_SHOW);
            let _ = SetForegroundWindow(self.ui.preview);
            let _ = InvalidateRect(Some(self.ui.preview), None, false);
        }
    }

    fn layout_preview(&mut self) {
        if !matches!(&self.mode, Mode::Preview { .. }) {
            return;
        }
        let (cw, ch) = client_size(self.ui.preview);
        let bar_h = (PREVIEW_BAR_LOG_H * self.scale) as i32;
        if let Mode::Preview { pixels, w, h, scroll_x, scroll_y, zoom, .. } = &mut self.mode {
            if let Some(cache) = self.preview_cache.as_mut() {
                cache.sync(pixels, *w, *h, cw, *zoom);
                *scroll_x = (*scroll_x).clamp(0, cache.max_scroll_x(cw));
                *scroll_y = (*scroll_y).clamp(0, cache.max_scroll(ch, bar_h));
            }
        }
        self.layout_preview_bar(cw, ch, bar_h, true);
        unsafe {
            let _ = InvalidateRect(Some(self.ui.preview), None, false);
        }
    }

    fn layout_preview_bar(&mut self, cw: i32, ch: i32, bar_h: i32, force: bool) {
        let (w, h, zoom) = match &self.mode {
            Mode::Preview { w, h, zoom, .. } => (*w, *h, *zoom),
            _ => return,
        };
        let scale = self.scale;
        let log_w = (cw as f32 / scale).max(1.0);
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::MoveWindow(
                self.ui.preview_bar,
                0,
                (ch - bar_h).max(0),
                cw,
                bar_h,
                true,
            );
        }
        if let Some(panel) = Self::ensure_panel(
            &mut self.preview_bar_panel,
            self.ui.preview_bar,
            log_w,
            PREVIEW_BAR_LOG_H,
            scale,
            false,
        ) {
            let mut app = PreviewBarApp {
                img_w: w,
                img_h: h,
                zoom_pct: zoom.map(|z| (z * 100.0).round() as u32).unwrap_or(0),
                format: self.cfg.save_format,
                ocr_enabled: self.cfg.ocr_enabled(),
                clicked: None,
            };
            if force {
                panel.present_force(&mut app);
            } else {
                panel.render(&mut app);
            }
        }
    }

    fn set_preview_zoom(&mut self, next_zoom: Option<f32>) {
        let (cw, ch) = client_size(self.ui.preview);
        let bar_h = (PREVIEW_BAR_LOG_H * self.scale) as i32;
        let clamped = next_zoom.map(|z| z.clamp(0.25, 4.0));
        if let Mode::Preview { pixels, w, h, scroll_x, scroll_y, zoom, .. } = &mut self.mode {
            let old_scale = self.preview_cache.as_ref().map(|c| c.scale_factor).unwrap_or(1.0).max(0.01);
            let view_h = (ch - bar_h).max(1);
            let center_src_y = (*scroll_y as f64 + view_h as f64 * 0.5) / old_scale;
            *zoom = clamped;
            if let Some(cache) = self.preview_cache.as_mut() {
                cache.sync(pixels, *w, *h, cw, *zoom);
                let new_scale = cache.scale_factor;
                *scroll_y = ((center_src_y * new_scale) - view_h as f64 * 0.5)
                    .round()
                    .clamp(0.0, cache.max_scroll(ch, bar_h) as f64) as i32;
                *scroll_x = (*scroll_x).clamp(0, cache.max_scroll_x(cw));
            }
        }
        self.layout_preview_bar(cw, ch, bar_h, true);
        unsafe {
            let _ = InvalidateRect(Some(self.ui.preview), None, false);
        }
    }

    fn step_preview_zoom(&mut self, factor: f32) {
        let cur = self.preview_cache.as_ref().map(|c| c.scale_factor as f32).unwrap_or(1.0);
        self.set_preview_zoom(Some((cur * factor).clamp(0.25, 4.0)));
    }

    fn preview_scan_qr(&mut self) {
        let results = match &self.mode {
            Mode::Preview { pixels, w, h, .. } => capture::decode_qr_bgra(pixels, *w, *h),
            _ => return,
        };
        if results.is_empty() {
            self.show_toast("未识别到二维码", "当前长图中未找到二维码", false);
            return;
        }
        let joined = results.join("\n");
        if crate::win::set_clipboard_text(&joined) {
            let title = if results.len() == 1 {
                "已识别二维码并复制".to_string()
            } else {
                format!("已识别 {} 个二维码并复制", results.len())
            };
            let first = &results[0];
            let preview: String = if first.chars().count() > 28 {
                format!("{}...", first.chars().take(28).collect::<String>())
            } else {
                first.clone()
            };
            self.show_toast(&title, &preview, true);
        } else {
            self.show_toast("复制失败", "剪贴板写入失败", false);
        }
    }

    fn preview_ocr(&mut self) {
        if !self.cfg.ocr_enabled() {
            return;
        }
        let (pixels, w, h) = match &self.mode {
            Mode::Preview { pixels, w, h, .. } => (pixels.clone(), *w, *h),
            _ => return,
        };
        let ak = self.cfg.ocr_api_key_bd.trim().to_string();
        let sk = self.cfg.ocr_secret_key_bd.trim().to_string();
        self.cancel_all();
        ocr::start(ak, sk, pixels, w, h);
    }

    fn on_preview_bar_mouse(&mut self, msg: u32, x: i32, y: i32) {
        let mut action = None;
        let (w, h, zoom) = match &self.mode {
            Mode::Preview { w, h, zoom, .. } => (*w, *h, *zoom),
            _ => return,
        };
        let fmt = self.cfg.save_format;
        let zoom_pct = zoom.map(|z| (z * 100.0).round() as u32).unwrap_or(0);
        if let Some(panel) = self.preview_bar_panel.as_mut() {
            let mut app = PreviewBarApp {
                img_w: w,
                img_h: h,
                zoom_pct,
                format: fmt,
                ocr_enabled: self.cfg.ocr_enabled(),
                clicked: None,
            };
            match msg {
                WM_MOUSEMOVE => panel.pointer_move(x, y, &mut app),
                WM_LBUTTONDOWN => panel.pointer_down(x, y, &mut app),
                WM_LBUTTONUP => panel.pointer_up(x, y, &mut app),
                _ => {}
            }
            action = app.clicked;
        }
        if let Some(act) = action {
            match act {
                PreviewBarAction::ZoomOut => self.step_preview_zoom(1.0 / 1.25),
                PreviewBarAction::ZoomIn => self.step_preview_zoom(1.25),
                PreviewBarAction::ZoomReset => {
                    if zoom.is_none() {
                        self.set_preview_zoom(Some(1.0));
                    } else {
                        self.set_preview_zoom(None);
                    }
                }
                PreviewBarAction::ScanQr => self.preview_scan_qr(),
                PreviewBarAction::Ocr => self.preview_ocr(),
                PreviewBarAction::PickFormat => {
                    if let Some(picked) = ui::show_format_menu(self.ui.preview, self.cfg.save_format) {
                        self.set_save_format(picked);
                        let (cw, ch) = client_size(self.ui.preview);
                        let bar_h = (PREVIEW_BAR_LOG_H * self.scale) as i32;
                        self.layout_preview_bar(cw, ch, bar_h, true);
                    }
                }
                PreviewBarAction::Copy => self.preview_copy(),
                PreviewBarAction::Save => self.preview_save(),
                PreviewBarAction::SaveAs => self.preview_save_as(),
                PreviewBarAction::Cancel => self.cancel_all(),
            }
        }
    }

    fn scroll_preview_xy(&mut self, dx: i32, dy: i32) {
        let (cw, ch) = client_size(self.ui.preview);
        let bar_h = (PREVIEW_BAR_LOG_H * self.scale) as i32;
        let (max_x, max_y) = self
            .preview_cache
            .as_ref()
            .map(|c| (c.max_scroll_x(cw), c.max_scroll(ch, bar_h)))
            .unwrap_or((0, 0));
        if let Mode::Preview { scroll_x, scroll_y, .. } = &mut self.mode {
            let nx = (*scroll_x + dx).clamp(0, max_x);
            let ny = (*scroll_y + dy).clamp(0, max_y);
            if nx != *scroll_x || ny != *scroll_y {
                *scroll_x = nx;
                *scroll_y = ny;
                unsafe {
                    let _ = InvalidateRect(Some(self.ui.preview), None, false);
                }
            }
        }
    }

    fn scroll_preview_to(&mut self, target_y: i32) {
        let (_cw, ch) = client_size(self.ui.preview);
        let bar_h = (PREVIEW_BAR_LOG_H * self.scale) as i32;
        let max_s = self
            .preview_cache
            .as_ref()
            .map(|c| c.max_scroll(ch, bar_h))
            .unwrap_or(0);
        if let Mode::Preview { scroll_y, .. } = &mut self.mode {
            let next = target_y.clamp(0, max_s);
            if next != *scroll_y {
                *scroll_y = next;
                unsafe {
                    let _ = InvalidateRect(Some(self.ui.preview), None, false);
                }
            }
        }
    }

    fn preview_copy(&mut self) {
        let res = match &self.mode {
            Mode::Preview { pixels, w, h, .. } => {
                Some((*w, *h, capture::copy_bgra_to_clipboard(pixels, *w, *h)))
            }
            _ => None,
        };
        if let Some((w, h, ok)) = res {
            self.cancel_all();
            if ok {
                self.show_toast("长截图已复制", &format!("{w} × {h} px"), true);
            } else {
                self.show_toast("复制失败", "剪贴板写入失败", false);
            }
        }
    }

    fn preview_save(&mut self) {
        let fmt = self.cfg.save_format;
        let res = match &self.mode {
            Mode::Preview { pixels, w, h, .. } => {
                let dir = self.cfg.save_dir_resolved();
                let path = capture::next_save_path(&dir, true, fmt);
                let saved = capture::save_image(&path, pixels, *w, *h, fmt);
                Some((*w, *h, path, saved))
            }
            _ => None,
        };
        if let Some((w, h, path, saved)) = res {
            self.cancel_all();
            match saved {
                Ok(()) => self.show_save_toast(
                    &format!("长截图已保存 ({})", fmt.label()),
                    &save_toast_detail(w, h, &path),
                    &path,
                ),
                Err(e) => self.show_toast("保存失败", &e, false),
            }
        }
    }

    fn preview_save_as(&mut self) {
        let init_dir = self.cfg.save_as_dir_resolved();
        let Some(path) = capture::pick_save_as_path(self.ui.preview, &init_dir, true, self.cfg.save_format) else {
            return;
        };
        let fmt = capture::format_for_path(&path, self.cfg.save_format);
        self.remember_save_as_dir(&path);
        let res = match &self.mode {
            Mode::Preview { pixels, w, h, .. } => {
                Some((*w, *h, capture::save_image(&path, pixels, *w, *h, fmt)))
            }
            _ => None,
        };
        if let Some((w, h, saved)) = res {
            self.cancel_all();
            match saved {
                Ok(()) => self.show_save_toast(
                    &format!("长截图已另存为 ({})", fmt.label()),
                    &save_toast_detail(w, h, &path),
                    &path,
                ),
                Err(e) => self.show_toast("保存失败", &e, false),
            }
        }
    }

    fn paint_preview(&mut self) {
        let (cw, ch) = client_size(self.ui.preview);
        let bar_h = (PREVIEW_BAR_LOG_H * self.scale) as i32;
        unsafe {
            let mut ps = std::mem::zeroed();
            let hdc = BeginPaint(self.ui.preview, &mut ps);
            if let Mode::Preview { pixels, w, h, scroll_x, scroll_y, .. } = &self.mode {
                if let Some(cache) = self.preview_cache.as_mut() {
                    cache.paint(hdc, pixels, *w, *h, cw, ch, bar_h, *scroll_x, *scroll_y);
                }
            }
            let _ = EndPaint(self.ui.preview, &ps);
        }
    }

    fn show_toast(&mut self, title: &str, detail: &str, ok: bool) {
        self.toast_path = None;
        self.show_toast_raw(title, detail, ok, false, 2000);
    }

    fn show_save_toast(&mut self, title: &str, detail: &str, path: &std::path::Path) {
        self.toast_path = Some(path.to_path_buf());
        self.show_toast_raw(title, detail, true, true, 3500);
    }

    fn show_toast_raw(&mut self, title: &str, detail: &str, ok: bool, clickable: bool, ms: u32) {
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        let mon = ui::monitor_of(pt.x, pt.y);
        let scale = capture::monitor_dpi(pt.x, pt.y) as f32 / 96.0;
        let Some(panel) = Self::ensure_panel(
            &mut self.toast_panel,
            self.ui.toast,
            TOAST_LOG_W,
            TOAST_LOG_H,
            scale,
            true,
        ) else {
            return;
        };
        let mut app = ToastApp {
            title: title.into(),
            detail: detail.into(),
            ok,
            clickable,
        };
        panel.present_force(&mut app);
        let (tw, th) = panel.phys_size();
        let r = Rect::new(mon.x + mon.w - tw - 20, mon.y + mon.h - th - 52, tw, th);
        UiWindows::show_at(self.ui.toast, r);
        unsafe {
            SetTimer(Some(self.host), TIMER_TOAST, ms, None);
        }
    }

    fn install_mouse_hook(&mut self) {
        if self.mouse_hook.is_some() {
            return;
        }
        unsafe {
            if let Ok(hook) = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), None, 0) {
                self.mouse_hook = Some(hook);
            }
        }
    }

    fn remove_mouse_hook(&mut self) {
        if let Some(hook) = self.mouse_hook.take() {
            unsafe {
                let _ = UnhookWindowsHookEx(hook);
            }
        }
    }

    fn register_scroll_hotkeys(&self) {
        unsafe {
            let _ = RegisterHotKey(Some(self.host), HOTKEY_SCROLL_PAUSE, MOD_NOREPEAT, 0x20); // Space
            let _ = RegisterHotKey(Some(self.host), HOTKEY_SCROLL_FINISH, MOD_NOREPEAT, VK_RETURN.0 as u32);
            let _ = RegisterHotKey(Some(self.host), HOTKEY_SCROLL_CANCEL, MOD_NOREPEAT, VK_ESCAPE.0 as u32);
        }
    }

    fn unregister_scroll_hotkeys(&self) {
        unsafe {
            let _ = UnregisterHotKey(Some(self.host), HOTKEY_SCROLL_PAUSE);
            let _ = UnregisterHotKey(Some(self.host), HOTKEY_SCROLL_FINISH);
            let _ = UnregisterHotKey(Some(self.host), HOTKEY_SCROLL_CANCEL);
        }
    }

    fn stop_scroll_infra(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.host), TIMER_SCROLL);
        }
        self.unregister_scroll_hotkeys();
        self.remove_mouse_hook();
        UiWindows::hide(self.ui.scroll_bar);
    }

    fn cancel_all(&mut self) {
        self.stop_scroll_infra();
        self.stop_record_infra();
        if let Mode::Record(st) = std::mem::replace(&mut self.mode, Mode::Idle) {
            st.session.cancel();
        }
        unsafe {
            let _ = KillTimer(Some(self.host), TIMER_FOLLOW_MONITOR);
            let _ = ReleaseCapture();
        }
        self.ui.pass_through(true);
        UiWindows::hide(self.ui.toolbar);
        UiWindows::hide(self.ui.overlay);
        unsafe {
            let _ = ShowWindow(self.ui.preview, SW_HIDE);
        }
        // 截图结束后彻底释放全屏 DIB、预缩放缓存与所有 Offscreen 面板，并收缩工作集
        self.ui.dib = None;
        self.toolbar_panel = None;
        self.scroll_panel = None;
        self.preview_bar_panel = None;
        self.preview_cache = None;
        self.cursor_handle = None;
        self.mode = Mode::Idle;
        trim_working_set();
    }

    fn cleanup(&mut self) {
        self.cancel_all();
        unsafe {
            let _ = KillTimer(Some(self.host), TIMER_TOAST);
            let _ = KillTimer(Some(self.host), TIMER_DELAY);
        }
        self.delay_left = 0;
        self.pending_record = None;
        self.toast_path = None;
        UiWindows::hide(self.ui.toast);
        if self.hotkey_registered {
            unsafe {
                let _ = UnregisterHotKey(Some(self.host), HOTKEY_ID);
            }
            self.hotkey_registered = false;
        }
        // 先释放所有 Offscreen / DIB 资源再销毁窗口
        self.toolbar_panel = None;
        self.scroll_panel = None;
        self.toast_panel = None;
        self.preview_bar_panel = None;
        unsafe {
            let _ = DestroyWindow(self.ui.toolbar);
            let _ = DestroyWindow(self.ui.overlay);
            let _ = DestroyWindow(self.ui.scroll_bar);
            let _ = DestroyWindow(self.ui.preview);
            let _ = DestroyWindow(self.ui.toast);
            let _ = DestroyWindow(self.host);
        }
    }
}

fn trim_working_set() {
    use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

fn unpack_lp(lp: LPARAM) -> (i32, i32) {
    let raw = lp.0 as u32;
    let x = (raw & 0xffff) as i16 as i32;
    let y = ((raw >> 16) & 0xffff) as i16 as i32;
    (x, y)
}

fn format_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn save_toast_detail(w: u32, h: u32, path: &std::path::Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    match std::fs::metadata(path).map(|m| format_file_size(m.len())) {
        Ok(sz) => format!("{w} × {h} px · {sz} · {name}"),
        Err(_) => format!("{w} × {h} px · {name}"),
    }
}

fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    ((rc.right - rc.left).max(1), (rc.bottom - rc.top).max(1))
}

fn find_snap(rects: &[Rect], x: i32, y: i32) -> Option<Rect> {
    rects.iter().copied().find(|r| r.contains(x, y))
}

fn apply_drag(orig: Rect, handle: Handle, dx: i32, dy: i32, bounds: Rect) -> Rect {
    const MIN_SZ: i32 = 16;
    if handle == Handle::Move {
        return Rect::new(orig.x + dx, orig.y + dy, orig.w, orig.h).clamp_into(bounds);
    }
    let mut x0 = orig.x;
    let mut y0 = orig.y;
    let mut x1 = orig.x + orig.w;
    let mut y1 = orig.y + orig.h;

    if matches!(handle, Handle::NW | Handle::W | Handle::SW) {
        x0 = (x0 + dx).clamp(bounds.x, x1 - MIN_SZ);
    }
    if matches!(handle, Handle::NE | Handle::E | Handle::SE) {
        x1 = (x1 + dx).clamp(x0 + MIN_SZ, bounds.x + bounds.w);
    }
    if matches!(handle, Handle::NW | Handle::N | Handle::NE) {
        y0 = (y0 + dy).clamp(bounds.y, y1 - MIN_SZ);
    }
    if matches!(handle, Handle::SW | Handle::S | Handle::SE) {
        y1 = (y1 + dy).clamp(y0 + MIN_SZ, bounds.y + bounds.h);
    }
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}
