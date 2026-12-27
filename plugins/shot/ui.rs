//! 截图插件 UI 层：
//! - 框选遮罩：全屏分层 DIB（顶层窗口吸附、8 向控制点、DPI 缩放且 >= 13px 的尺寸角标与提示）。
//! - 浮动工具条、滚动控制条、Toast 提示、预览底部操作栏：全部使用 `cpui::Offscreen`
//!   渲染原生 CPUI 组件（`ui.button` / `ui.icon` / `ui.text` / 圆角卡片），通过
//!   `UpdateLayeredWindow` 零 D3D11 开销透明呈现。

use std::ptr;

use cpui::{App, Color, Context, IconName, Offscreen, Style, Theme, Ui};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BitBlt, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET,
    DEFAULT_PITCH, DEFAULT_QUALITY, DIB_RGB_COLORS, DeleteDC, DeleteObject, FillRect, GetDC,
    GetMonitorInfoW, HDC, HBITMAP, HGDIOBJ, HALFTONE, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, OUT_DEFAULT_PRECIS, RGBQUAD, ReleaseDC, SelectObject, SetBkMode,
    SetStretchBltMode, SetTextColor, SRCCOPY, StretchDIBits, TRANSPARENT, TextOutW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CS_DBLCLKS, CreatePopupMenu, CreateWindowExW, DestroyMenu, GetCursorPos,
    GWL_EXSTYLE, HWND_TOPMOST, IDC_ARROW, LoadCursorW, MF_CHECKED, MF_STRING, MF_UNCHECKED,
    RegisterClassW, SetForegroundWindow, SetWindowDisplayAffinity, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, TPM_LEFTALIGN,
    TPM_RETURNCMD, TPM_TOPALIGN, TrackPopupMenu, ULW_ALPHA, ULW_OPAQUE, UpdateLayeredWindow,
    WDA_EXCLUDEFROMCAPTURE, WNDCLASSW, WS_CAPTION, WS_CHILD, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_MAXIMIZEBOX, WS_POPUP, WS_SYSMENU,
    WS_THICKFRAME, WS_VISIBLE,
};

use super::config::SaveFormat;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn pcwstr(s: &[u16]) -> windows::core::PCWSTR {
    windows::core::PCWSTR(s.as_ptr())
}

pub fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

pub fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (b as u32) << 16 | (g as u32) << 8 | (r as u32)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub fn from_points(ax: i32, ay: i32, bx: i32, by: i32, bounds: Rect) -> Self {
        let x0 = ax.min(bx).max(bounds.x);
        let y0 = ay.min(by).max(bounds.y);
        let x1 = ax.max(bx).min(bounds.x + bounds.w);
        let y1 = ay.max(by).min(bounds.y + bounds.h);
        Self::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    pub fn clamp_into(&self, bounds: Rect) -> Rect {
        let w = self.w.min(bounds.w).max(0);
        let h = self.h.min(bounds.h).max(0);
        let x = self.x.clamp(bounds.x, bounds.x + bounds.w - w);
        let y = self.y.clamp(bounds.y, bounds.y + bounds.h - h);
        Rect::new(x, y, w, h)
    }
}

pub fn monitor_of(x: i32, y: i32) -> Rect {
    unsafe {
        let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut info).as_bool() {
            let r = info.rcMonitor;
            Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
        } else {
            Rect::new(0, 0, 1920, 1080)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    Move,
    NW,
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnotTool {
    None,
    Rect,
    Arrow,
    Mosaic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnotKind {
    Rect,
    Arrow,
    Mosaic,
}

#[derive(Clone, Copy, Debug)]
pub struct Annotation {
    pub kind: AnnotKind,
    /// 屏幕物理坐标
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarAction {
    AnnotRect,
    AnnotArrow,
    AnnotMosaic,
    Undo,
    AutoScroll,
    ManualScroll,
    Record,
    DelayShot,
    ScanQr,
    Ocr,
    PickFormat,
    Save,
    SaveAs,
    Copy,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollBarAction {
    TogglePause,
    Finish,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewBarAction {
    ZoomOut,
    ZoomReset,
    ZoomIn,
    ScanQr,
    Ocr,
    PickFormat,
    Copy,
    Save,
    SaveAs,
    Cancel,
}

// 逻辑尺寸（实际物理尺寸会乘以显示器 DPI scale）
pub const TOOLBAR_LOG_W: f32 = 596.0;
pub const TOOLBAR_OCR_LOG_W: f32 = 644.0;
pub const TOOLBAR_LOG_H: f32 = 44.0;
pub const SCROLL_BAR_LOG_W: f32 = 520.0;
pub const SCROLL_BAR_LOG_H: f32 = 54.0;
pub const TOAST_LOG_W: f32 = 420.0;
pub const TOAST_LOG_H: f32 = 68.0;
pub const PREVIEW_BAR_LOG_H: f32 = 48.0;

pub fn toolbar_log_w(ocr_enabled: bool) -> f32 {
    if ocr_enabled { TOOLBAR_OCR_LOG_W } else { TOOLBAR_LOG_W }
}

/// 计算浮动工具条在屏幕物理坐标系中的位置。
pub fn toolbar_rect_screen(sel: Rect, full: Rect, scale: f32, ocr_enabled: bool) -> Rect {
    let w = (toolbar_log_w(ocr_enabled) * scale) as i32;
    let h = (TOOLBAR_LOG_H * scale) as i32;
    let pad = (8.0 * scale) as i32;
    let x = (sel.x + sel.w - w).clamp(full.x + pad, (full.x + full.w - w - pad).max(full.x + pad));
    let y = if sel.y + sel.h + pad + h <= full.y + full.h {
        sel.y + sel.h + pad
    } else if sel.y >= full.y + h + pad {
        sel.y - h - pad
    } else {
        (sel.y + sel.h - h - pad).max(full.y + pad)
    };
    Rect::new(x, y, w, h)
}

/// 命中测试选区 8 向控制点或内部移动区域（输入为屏幕物理坐标）。
pub fn hit_selection(sel: Rect, sx: i32, sy: i32) -> Option<Handle> {
    let pad = 8;
    let mid_x = sel.x + sel.w / 2;
    let mid_y = sel.y + sel.h / 2;
    let points = [
        (Handle::NW, sel.x, sel.y),
        (Handle::N, mid_x, sel.y),
        (Handle::NE, sel.x + sel.w, sel.y),
        (Handle::E, sel.x + sel.w, mid_y),
        (Handle::SE, sel.x + sel.w, sel.y + sel.h),
        (Handle::S, mid_x, sel.y + sel.h),
        (Handle::SW, sel.x, sel.y + sel.h),
        (Handle::W, sel.x, mid_y),
    ];
    for (h, px, py) in points {
        if (sx - px).abs() <= pad && (sy - py).abs() <= pad {
            return Some(h);
        }
    }
    if (sy - sel.y).abs() <= 5 && sx >= sel.x && sx <= sel.x + sel.w {
        return Some(Handle::N);
    }
    if (sy - (sel.y + sel.h)).abs() <= 5 && sx >= sel.x && sx <= sel.x + sel.w {
        return Some(Handle::S);
    }
    if (sx - sel.x).abs() <= 5 && sy >= sel.y && sy <= sel.y + sel.h {
        return Some(Handle::W);
    }
    if (sx - (sel.x + sel.w)).abs() <= 5 && sy >= sel.y && sy <= sel.y + sel.h {
        return Some(Handle::E);
    }
    if sel.contains(sx, sy) {
        return Some(Handle::Move);
    }
    None
}

/// 顶层 32 位 BGRA DIB 缓冲。
pub struct Dib {
    pub w: u32,
    pub h: u32,
    pub pixels: Vec<u8>,
    bits: *mut u8,
    hdc: HDC,
    hbm: HBITMAP,
    old: HGDIOBJ,
}

impl Dib {
    pub fn new(w: u32, h: u32) -> Option<Self> {
        let w = w.max(1);
        let h = h.max(1);
        unsafe {
            let hdc = CreateCompatibleDC(None);
            if hdc.0.is_null() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: h as i32, // bottom-up for UpdateLayeredWindow
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                bmiColors: [RGBQUAD::default(); 1],
            };
            let mut bits: *mut core::ffi::c_void = ptr::null_mut();
            let hbm = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let old = SelectObject(hdc, HGDIOBJ(hbm.0));
            let len = (w as usize) * (h as usize) * 4;
            let pixels = vec![0u8; len];
            Some(Self { w, h, pixels, bits: bits.cast::<u8>(), hdc, hbm, old })
        }
    }

    pub fn upload(&self) {
        if self.pixels.is_empty() || self.bits.is_null() {
            return;
        }
        let row = (self.w as usize) * 4;
        unsafe {
            for y in 0..self.h as usize {
                let s = y * row;
                let d = (self.h as usize - 1 - y) * row;
                ptr::copy_nonoverlapping(self.pixels.as_ptr().add(s), self.bits.add(d), row);
            }
        }
    }

    /// 将 `cpui::Offscreen` 的预乘 BGRA 像素快照直接上传到底向上 DIB（无多余堆拷贝）。
    pub fn upload_bgra_u32(&self, src: &[u32], sw: u32, sh: u32) {
        let w = self.w.min(sw) as usize;
        let h = self.h.min(sh) as usize;
        if self.bits.is_null() || src.len() < (sw as usize) * (sh as usize) {
            return;
        }
        let dst_row = (self.w as usize) * 4;
        let copy_bytes = w * 4;
        unsafe {
            for y in 0..h {
                let s = src.as_ptr().add(y * sw as usize) as *const u8;
                let d = self.bits.add((self.h as usize - 1 - y) * dst_row);
                ptr::copy_nonoverlapping(s, d, copy_bytes);
            }
        }
    }

    pub fn present_uploaded(&self, hwnd: HWND, opaque: bool) {
        let size = SIZE { cx: self.w as i32, cy: self.h as i32 };
        let pt = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: 0,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: 1,
        };
        unsafe {
            let _ = UpdateLayeredWindow(
                hwnd,
                None,
                None,
                Some(&size),
                Some(self.hdc),
                Some(&pt),
                COLORREF(0),
                Some(&blend),
                if opaque { ULW_OPAQUE } else { ULW_ALPHA },
            );
        }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.hdc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.hbm.0));
            let _ = DeleteDC(self.hdc);
        }
    }
}

fn shot_cpui_theme() -> Theme {
    // 统一使用 >= 13px 字号，与 QuickFile 主题风格一致
    Theme::dark().with_font_size(14)
}

/// 封装 `cpui::Offscreen` 的轻量 UI 面板（零 D3D11 开销）。
/// - 顶层弹层 (`layered = true`) 使用 `UpdateLayeredWindow` 透明呈现；
/// - 子窗口 (`layered = false`) 使用 `BitBlt` 呈现，避免 `WS_EX_LAYERED | WS_CHILD` 在无 Win8+ manifest 时创建失败。
pub struct CpuiPanel {
    pub hwnd: HWND,
    pub offscreen: Offscreen,
    pub ctx: Context,
    dib: Dib,
    pub scale: f32,
    pub log_w: f32,
    pub log_h: f32,
    pub layered: bool,
}

impl CpuiPanel {
    pub fn new(hwnd: HWND, log_w: f32, log_h: f32, scale: f32, layered: bool) -> Option<Self> {
        let scale = scale.max(1.0);
        let phys_w = (log_w * scale) as u32;
        let phys_h = (log_h * scale) as u32;
        let offscreen = Offscreen::new_transparent(log_w, log_h, scale).ok()?;
        let dib = Dib::new(phys_w, phys_h)?;
        let ctx = Context::new(shot_cpui_theme());
        Some(Self { hwnd, offscreen, ctx, dib, scale, log_w, log_h, layered })
    }

    pub fn phys_size(&self) -> (i32, i32) {
        (self.dib.w as i32, self.dib.h as i32)
    }

    fn flush(&self) {
        if self.layered {
            self.dib.present_uploaded(self.hwnd, false);
        } else {
            unsafe {
                let hdc = GetDC(Some(self.hwnd));
                if !hdc.0.is_null() {
                    self.blit_to(hdc);
                    ReleaseDC(Some(self.hwnd), hdc);
                }
            }
        }
    }

    pub fn blit_to(&self, hdc: HDC) {
        unsafe {
            let _ = BitBlt(
                hdc,
                0,
                0,
                self.dib.w as i32,
                self.dib.h as i32,
                Some(self.dib.hdc),
                0,
                0,
                SRCCOPY,
            );
        }
    }

    pub fn render<A: App>(&mut self, app: &mut A) {
        let out = self.ctx.frame(&mut self.offscreen, app);
        if out.drawn {
            let snap = self.offscreen.snapshot();
            self.dib.upload_bgra_u32(&snap.pixels, snap.width, snap.height);
            self.flush();
        }
    }

    pub fn present_force<A: App>(&mut self, app: &mut A) {
        let _ = self.ctx.frame(&mut self.offscreen, app);
        let snap = self.offscreen.snapshot();
        self.dib.upload_bgra_u32(&snap.pixels, snap.width, snap.height);
        self.flush();
    }

    pub fn pointer_move<A: App>(&mut self, phys_x: i32, phys_y: i32, app: &mut A) {
        self.ctx.input.pointer = Some((phys_x as f32 / self.scale, phys_y as f32 / self.scale));
        self.render(app);
    }

    pub fn pointer_down<A: App>(&mut self, phys_x: i32, phys_y: i32, app: &mut A) {
        self.ctx.input.pointer = Some((phys_x as f32 / self.scale, phys_y as f32 / self.scale));
        self.ctx.input.pressed = true;
        self.ctx.input.down = true;
        self.render(app);
    }

    pub fn pointer_up<A: App>(&mut self, phys_x: i32, phys_y: i32, app: &mut A) {
        self.ctx.input.pointer = Some((phys_x as f32 / self.scale, phys_y as f32 / self.scale));
        self.ctx.input.released = true;
        self.ctx.input.down = false;
        self.render(app);
    }
}

// ---------- 四个 CPUI Offscreen App 定义 ----------

pub struct ToolbarApp {
    pub active_tool: AnnotTool,
    pub can_undo: bool,
    pub format: SaveFormat,
    pub ocr_enabled: bool,
    pub clicked: Option<ToolbarAction>,
}

impl App for ToolbarApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        let bg = Color::hex(0x1f242e);
        let border = Color::hex(0x3a4252);
        let fmt_label = format!("{} ▾", self.format.label());
        ui.container(Style::column().w_fill().h_fill().p(3))
            .children(|ui| {
                ui.container(
                    Style::row()
                        .w_fill()
                        .h_fill()
                        .bg(bg)
                        .border(1.0, border)
                        .rounded(9)
                        .px(6)
                        .gap(3)
                        .items_center(),
                )
                .children(|ui| {
                    let b_rect = ui.button("").icon(IconName::WindowMaximize).icon_only().small().tooltip("矩形标注");
                    let b_rect = if self.active_tool == AnnotTool::Rect { b_rect.primary() } else { b_rect };
                    if b_rect.clicked() {
                        self.clicked = Some(ToolbarAction::AnnotRect);
                    }
                    let b_arrow = ui.button("").icon(IconName::ArrowUpRight).icon_only().small().tooltip("箭头标注");
                    let b_arrow = if self.active_tool == AnnotTool::Arrow { b_arrow.primary() } else { b_arrow };
                    if b_arrow.clicked() {
                        self.clicked = Some(ToolbarAction::AnnotArrow);
                    }
                    let b_mosaic = ui.button("").icon(IconName::Modules).icon_only().small().tooltip("马赛克打码");
                    let b_mosaic = if self.active_tool == AnnotTool::Mosaic { b_mosaic.primary() } else { b_mosaic };
                    if b_mosaic.clicked() {
                        self.clicked = Some(ToolbarAction::AnnotMosaic);
                    }
                    if ui.button("").icon(IconName::Undo).icon_only().small().tooltip("撤销 (Ctrl+Z)").disabled(!self.can_undo).clicked() {
                        self.clicked = Some(ToolbarAction::Undo);
                    }
                    ui.container(Style::row().w(1.0).h(18.0).bg(border).mx(2));
                    if ui.button("自动").icon(IconName::Play).small().tooltip("自动滚动长截图 (S)").clicked() {
                        self.clicked = Some(ToolbarAction::AutoScroll);
                    }
                    if ui.button("手动").icon(IconName::ChevronDown).small().tooltip("手动滚动长截图 (M)").clicked() {
                        self.clicked = Some(ToolbarAction::ManualScroll);
                    }
                    if ui.button("录屏").small().tooltip("区域录屏 (MP4)").clicked() {
                        self.clicked = Some(ToolbarAction::Record);
                    }
                    if ui.button("").icon(IconName::Timer).icon_only().small().tooltip("延时截图 (3s/5s)").clicked() {
                        self.clicked = Some(ToolbarAction::DelayShot);
                    }
                    if ui.button("QR").small().tooltip("识别二维码 (Q)").clicked() {
                        self.clicked = Some(ToolbarAction::ScanQr);
                    }
                    if self.ocr_enabled && ui.button("OCR").small().tooltip("文字识别 (O)").clicked() {
                        self.clicked = Some(ToolbarAction::Ocr);
                    }
                    ui.container(Style::row().w(1.0).h(18.0).bg(border).mx(2));
                    if ui.button(fmt_label).small().tooltip("切换保存格式").clicked() {
                        self.clicked = Some(ToolbarAction::PickFormat);
                    }
                    if ui.button("").icon(IconName::Save).icon_only().small().tooltip("保存 (Ctrl+S)").clicked() {
                        self.clicked = Some(ToolbarAction::Save);
                    }
                    if ui.button("").icon(IconName::FolderOpen).icon_only().small().tooltip("另存为").clicked() {
                        self.clicked = Some(ToolbarAction::SaveAs);
                    }
                    if ui.button("复制").icon(IconName::Copy).primary().small().tooltip("复制 (Enter / Ctrl+C)").clicked() {
                        self.clicked = Some(ToolbarAction::Copy);
                    }
                    if ui.button("").icon(IconName::Close).icon_only().danger().small().tooltip("取消 (Esc)").clicked() {
                        self.clicked = Some(ToolbarAction::Cancel);
                    }
                });
            });
    }
}

pub struct ScrollBarApp {
    pub status_text: String,
    pub dot_color: Color,
    pub detail_text: String,
    pub paused: bool,
    pub manual_only: bool,
    pub clicked: Option<ScrollBarAction>,
}

impl App for ScrollBarApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        let bg = Color::hex(0x1f242e);
        let border = Color::hex(0x3a4252);
        let fg = Color::hex(0xf1f5f9);
        let muted = Color::hex(0x94a3b8);

        ui.container(Style::column().w_fill().h_fill().p(3))
            .children(|ui| {
                ui.container(
                    Style::row()
                        .w_fill()
                        .h_fill()
                        .bg(bg)
                        .border(1.0, border)
                        .rounded(9)
                        .px(10)
                        .gap(6)
                        .items_center(),
                )
                .children(|ui| {
                    ui.container(Style::row().w(8.0).h(8.0).rounded(999).bg(self.dot_color));
                    ui.container(Style::column().gap(1)).children(|ui| {
                        ui.text(&self.status_text).text_size(13.0).text_color(fg);
                        ui.text(&self.detail_text)
                            .text_size(12.5)
                            .text_color(muted);
                    });
                    ui.spacer();
                    if self.manual_only {
                        if ui.button("切自动").icon(IconName::Play).small().clicked() {
                            self.clicked = Some(ScrollBarAction::TogglePause);
                        }
                    } else if self.paused {
                        if ui.button("继续").icon(IconName::Play).small().clicked() {
                            self.clicked = Some(ScrollBarAction::TogglePause);
                        }
                    } else {
                        if ui.button("暂停").icon(IconName::Pause).small().clicked() {
                            self.clicked = Some(ScrollBarAction::TogglePause);
                        }
                    }
                    if ui.button("完成").icon(IconName::Stop).primary().small().clicked() {
                        self.clicked = Some(ScrollBarAction::Finish);
                    }
                    if ui.button("").icon(IconName::Close).icon_only().danger().small().tooltip("取消 (Esc)").clicked() {
                        self.clicked = Some(ScrollBarAction::Cancel);
                    }
                });
            });
    }
}

pub struct ToastApp {
    pub title: String,
    pub detail: String,
    pub ok: bool,
    pub clickable: bool,
}

impl App for ToastApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        let bg = Color::hex(0x1f242e);
        let border = if self.clickable { Color::hex(0x4b6a9b) } else { Color::hex(0x3a4252) };
        let accent = if self.ok { Color::hex(0x22c55e) } else { Color::hex(0xef4444) };
        let fg = Color::hex(0xf8fafc);
        let muted = Color::hex(0xa8b3c4);

        ui.container(Style::column().w_fill().h_fill().p(3))
            .children(|ui| {
                ui.container(
                    Style::row()
                        .w_fill()
                        .h_fill()
                        .bg(bg)
                        .border(1.0, border)
                        .rounded(10)
                        .px(12)
                        .gap(10)
                        .items_center(),
                )
                .children(|ui| {
                    ui.icon(if self.ok { IconName::ShieldCheck } else { IconName::Warning })
                        .size(20)
                        .text_color(accent);
                    ui.container(Style::column().gap(2)).children(|ui| {
                        ui.text(&self.title).text_size(14.0).text_color(fg);
                        ui.text(&self.detail).text_size(13.0).text_color(muted);
                    });
                    if self.clickable {
                        ui.spacer();
                        ui.icon(IconName::FolderOpen).size(16).text_color(muted);
                    }
                });
            });
    }
}

pub struct PreviewBarApp {
    pub img_w: u32,
    pub img_h: u32,
    pub zoom_pct: u32, // 0 = 适应宽度
    pub format: SaveFormat,
    pub ocr_enabled: bool,
    pub clicked: Option<PreviewBarAction>,
}

impl App for PreviewBarApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        let bg = Color::hex(0x1f242e);
        let border = Color::hex(0x3a4252);
        let muted = Color::hex(0xb0bccf);
        let fmt_label = format!("{} ▾", self.format.label());
        let zoom_label = if self.zoom_pct == 0 {
            "适应".to_string()
        } else {
            format!("{}%", self.zoom_pct)
        };

        ui.container(Style::column().w_fill().h_fill().bg(bg)).children(|ui| {
            ui.container(Style::row().w_fill().h(1.0).bg(border));
            ui.container(Style::row().w_fill().h_fill().px(10).gap(4).items_center())
                .children(|ui| {
                    ui.text(format!("{}×{}", self.img_w, self.img_h))
                        .text_size(13.0)
                        .text_color(muted);
                    ui.spacer();
                    if ui.button("").icon(IconName::ZoomOut).icon_only().small().tooltip("缩小 (Ctrl+-)").clicked() {
                        self.clicked = Some(PreviewBarAction::ZoomOut);
                    }
                    if ui.button(zoom_label).small().tooltip("切换适应/100% (0 / 1)").clicked() {
                        self.clicked = Some(PreviewBarAction::ZoomReset);
                    }
                    if ui.button("").icon(IconName::ZoomIn).icon_only().small().tooltip("放大 (Ctrl++)").clicked() {
                        self.clicked = Some(PreviewBarAction::ZoomIn);
                    }
                    ui.container(Style::row().w(1.0).h(16.0).bg(border).mx(2));
                    if ui.button("QR").small().tooltip("识别二维码 (Q)").clicked() {
                        self.clicked = Some(PreviewBarAction::ScanQr);
                    }
                    if self.ocr_enabled && ui.button("OCR").small().tooltip("文字识别 (O)").clicked() {
                        self.clicked = Some(PreviewBarAction::Ocr);
                    }
                    if ui.button(fmt_label).small().tooltip("切换保存格式").clicked() {
                        self.clicked = Some(PreviewBarAction::PickFormat);
                    }
                    if ui.button("").icon(IconName::Save).icon_only().small().tooltip("保存 (Ctrl+S)").clicked() {
                        self.clicked = Some(PreviewBarAction::Save);
                    }
                    if ui.button("").icon(IconName::FolderOpen).icon_only().small().tooltip("另存为").clicked() {
                        self.clicked = Some(PreviewBarAction::SaveAs);
                    }
                    if ui.button("复制").icon(IconName::Copy).primary().small().tooltip("复制 (Enter / Ctrl+C)").clicked() {
                        self.clicked = Some(PreviewBarAction::Copy);
                    }
                    if ui.button("").icon(IconName::Close).icon_only().danger().small().tooltip("关闭 (Esc)").clicked() {
                        self.clicked = Some(PreviewBarAction::Cancel);
                    }
                });
        });
    }
}

/// 在鼠标位置弹出延时截图菜单，返回延时秒数（3 或 5）。
pub fn show_delay_menu(owner: HWND) -> Option<u32> {
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        let _ = AppendMenuW(menu, MF_STRING, 3, pcwstr(&wide("延时 3 秒")));
        let _ = AppendMenuW(menu, MF_STRING, 5, pcwstr(&wide("延时 5 秒")));
        let _ = SetForegroundWindow(owner);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let picked = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN,
            pt.x,
            pt.y,
            None,
            owner,
            None,
        );
        let _ = DestroyMenu(menu);
        match picked.0 {
            3 => Some(3),
            5 => Some(5),
            _ => None,
        }
    }
}

/// 在鼠标位置弹出原生格式选择下拉菜单（不会被 52px 工具条裁切）。
pub fn show_format_menu(owner: HWND, current: SaveFormat) -> Option<SaveFormat> {
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for (idx, fmt) in SaveFormat::ALL.iter().enumerate() {
            let flags = MF_STRING | if *fmt == current { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(menu, flags, idx + 1, pcwstr(&wide(fmt.label())));
        }
        let _ = SetForegroundWindow(owner);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let picked = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN,
            pt.x,
            pt.y,
            None,
            owner,
            None,
        );
        let _ = DestroyMenu(menu);
        let idx = picked.0 as usize;
        if idx >= 1 && idx <= SaveFormat::ALL.len() {
            Some(SaveFormat::ALL[idx - 1])
        } else {
            None
        }
    }
}

pub struct UiWindows {
    pub overlay: HWND,
    pub toolbar: HWND,
    pub scroll_bar: HWND,
    pub preview: HWND,
    pub preview_bar: HWND,
    pub toast: HWND,
    pub dib: Option<Dib>,
}

impl UiWindows {
    pub fn create(proc_fn: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT) -> Option<Self> {
        unsafe {
            let hinst = HINSTANCE(GetModuleHandleW(None).ok()?.0);
            let cursor = LoadCursorW(None, IDC_ARROW).ok().unwrap_or_default();

            let classes = [
                wide("QFShotOverlay"),
                wide("QFShotToolbar"),
                wide("QFShotScrollBar"),
                wide("QFShotPreview"),
                wide("QFShotPreviewBar"),
                wide("QFShotToast"),
            ];
            for cls in &classes {
                let wc = WNDCLASSW {
                    style: CS_DBLCLKS,
                    lpfnWndProc: Some(proc_fn),
                    hInstance: hinst,
                    hCursor: cursor,
                    lpszClassName: pcwstr(cls),
                    ..Default::default()
                };
                RegisterClassW(&wc);
            }

            let overlay = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                pcwstr(&classes[0]),
                None,
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(hinst),
                None,
            )
            .ok()?;

            let toolbar = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                pcwstr(&classes[1]),
                None,
                WS_POPUP,
                0,
                0,
                TOOLBAR_LOG_W as i32,
                TOOLBAR_LOG_H as i32,
                None,
                None,
                Some(hinst),
                None,
            )
            .ok()?;

            let scroll_bar = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                pcwstr(&classes[2]),
                None,
                WS_POPUP,
                0,
                0,
                SCROLL_BAR_LOG_W as i32,
                SCROLL_BAR_LOG_H as i32,
                None,
                None,
                Some(hinst),
                None,
            )
            .ok()?;
            let _ = SetWindowDisplayAffinity(scroll_bar, WDA_EXCLUDEFROMCAPTURE);

            let preview_title = wide("长截图预览");
            let preview = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                pcwstr(&classes[3]),
                pcwstr(&preview_title),
                WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_MAXIMIZEBOX,
                0,
                0,
                640,
                520,
                None,
                None,
                Some(hinst),
                None,
            )
            .ok()?;

            let preview_bar = CreateWindowExW(
                Default::default(),
                pcwstr(&classes[4]),
                None,
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                640,
                PREVIEW_BAR_LOG_H as i32,
                Some(preview),
                None,
                Some(hinst),
                None,
            )
            .ok()?;

            let toast = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                pcwstr(&classes[5]),
                None,
                WS_POPUP,
                0,
                0,
                TOAST_LOG_W as i32,
                TOAST_LOG_H as i32,
                None,
                None,
                Some(hinst),
                None,
            )
            .ok()?;

            Some(Self { overlay, toolbar, scroll_bar, preview, preview_bar, toast, dib: None })
        }
    }

    pub fn ensure_dib(&mut self, w: u32, h: u32) {
        if self.dib.as_ref().is_some_and(|d| d.w == w && d.h == h) {
            return;
        }
        self.dib = Dib::new(w, h);
    }

    pub fn pass_through(&self, yes: bool) {
        let mut ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        if yes {
            ex |= WS_EX_TRANSPARENT | WS_EX_NOACTIVATE;
        }
        unsafe {
            let _ = SetWindowLongPtrW(self.overlay, GWL_EXSTYLE, ex.0 as isize);
        }
    }

    pub fn show_at(hwnd: HWND, r: Rect) {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                r.x,
                r.y,
                r.w,
                r.h,
                SWP_SHOWWINDOW | SWP_NOACTIVATE,
            );
        }
    }

    pub fn hide(hwnd: HWND) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }

    /// 渲染框选遮罩（DPI 缩放且 >= 13px 的尺寸角标、取色条、标注与顶部提示）。
    pub fn render_select(
        &mut self,
        full: Rect,
        frozen: &[u8],
        selection: Option<Rect>,
        snap_rect: Option<Rect>,
        hover_pt: Option<(i32, i32)>,
        annotations: &[Annotation],
        scale: f32,
    ) {
        let w = full.w.max(1) as u32;
        let h = full.h.max(1) as u32;
        self.ensure_dib(w, h);
        let Some(dib) = self.dib.as_mut() else {
            return;
        };
        let len = (w as usize) * (h as usize) * 4;
        if frozen.len() >= len {
            dib.pixels.copy_from_slice(&frozen[..len]);
        } else {
            dib.pixels.fill(0);
        }

        // 在暗化遮罩之前绘制选区标注（并裁剪到选区内部）
        if let Some(sel) = selection {
            if !annotations.is_empty() {
                draw_annotations_bgra(&mut dib.pixels, full, Some(sel), annotations, scale);
            }
        }

        let font_px = ((14.0 * scale).round() as i32).max(13);
        let active = selection.or(snap_rect);
        let is_snap_only = selection.is_none() && snap_rect.is_some();

        let mut badge_info: Option<(String, i32, i32)> = None;
        let mut color_lines: Vec<(String, i32, i32, u32)> = Vec::new();

        if let Some(sel) = active.filter(|s| s.w >= 2 && s.h >= 2) {
            let local = Rect::new(sel.x - full.x, sel.y - full.y, sel.w, sel.h);
            darken(&mut dib.pixels, w, h, Rect::new(0, 0, w as i32, local.y), 0.48);
            darken(
                &mut dib.pixels,
                w,
                h,
                Rect::new(0, local.y + local.h, w as i32, h as i32 - local.y - local.h),
                0.48,
            );
            darken(&mut dib.pixels, w, h, Rect::new(0, local.y, local.x, local.h), 0.48);
            darken(
                &mut dib.pixels,
                w,
                h,
                Rect::new(local.x + local.w, local.y, w as i32 - local.x - local.w, local.h),
                0.48,
            );

            let border = if is_snap_only {
                [0xf6, 0x82, 0x3b, 255]
            } else {
                [0xeb, 0x77, 0x24, 255]
            };
            let thickness = (2.0 * scale).round().max(2.0) as i32;
            stroke_rect(&mut dib.pixels, w, h, local, thickness, border);

            if !is_snap_only && sel.w >= 16 && sel.h >= 16 {
                let hs = (7.0 * scale).round().max(6.0) as i32;
                let half = hs / 2;
                let mx = local.x + local.w / 2;
                let my = local.y + local.h / 2;
                let handles = [
                    (local.x, local.y),
                    (mx, local.y),
                    (local.x + local.w, local.y),
                    (local.x + local.w, my),
                    (local.x + local.w, local.y + local.h),
                    (mx, local.y + local.h),
                    (local.x, local.y + local.h),
                    (local.x, my),
                ];
                for (px, py) in handles {
                    let hr = Rect::new(px - half, py - half, hs, hs);
                    fill_solid(&mut dib.pixels, w, h, hr, 0xff, 0xff, 0xff, 255);
                    stroke_rect(&mut dib.pixels, w, h, hr, 1, border);
                }
            }

            // DPI 缩放的尺寸角标（字号 >= 13）
            let badge = format!("{} × {}", sel.w, sel.h);
            let pad_x = (10.0 * scale).round() as i32;
            let pad_y = (5.0 * scale).round() as i32;
            let bw = est_text_width(&badge, font_px) + pad_x * 2;
            let bh = font_px + pad_y * 2;
            let gap = (6.0 * scale).round() as i32;
            let bx = local.x.clamp(4, (w as i32 - bw - 4).max(4));
            let by = if local.y >= bh + gap { local.y - bh - gap } else { local.y + gap };
            fill_solid(&mut dib.pixels, w, h, Rect::new(bx, by, bw, bh), 0x29, 0x20, 0x1a, 255);
            stroke_rect(&mut dib.pixels, w, h, Rect::new(bx, by, bw, bh), 1, [0x50, 0x44, 0x3b, 255]);
            badge_info = Some((badge, bx + pad_x, by + pad_y - 1));
        } else {
            darken(&mut dib.pixels, w, h, Rect::new(0, 0, w as i32, h as i32), 0.54);
        }

        // 框选前的取色放大镜面板（含像素网格、十字准星、HEX / RGB / 坐标）
        if selection.is_none() {
            if let Some((hx, hy)) = hover_pt {
                let lx = (hx - full.x).clamp(0, w as i32 - 1);
                let ly = (hy - full.y).clamp(0, h as i32 - 1);
                let idx = ((ly as usize) * (w as usize) + (lx as usize)) * 4;
                if idx + 2 < frozen.len() {
                    let b = frozen[idx];
                    let g = frozen[idx + 1];
                    let r = frozen[idx + 2];
                    let label1 = format!("#{:02X}{:02X}{:02X} · C复制", r, g, b);
                    let label2 = format!("RGB({r}, {g}, {b})");
                    let label3 = format!("POS({hx}, {hy})");
                    let sample = 15i32;
                    let half = sample / 2;
                    let cell = (10.0 * scale).round().max(8.0) as i32;
                    let mag_size = sample * cell;
                    let pad_x = (8.0 * scale).round() as i32;
                    let pad_y = (6.0 * scale).round() as i32;
                    let row_gap = (4.0 * scale).round() as i32;
                    let line_h = font_px + (2.0 * scale).round() as i32;
                    let sw = (font_px - 1).max(12);
                    let sw_gap = (6.0 * scale).round() as i32;
                    let row1_w = sw + sw_gap + est_text_width(&label1, font_px);
                    let inner_w = mag_size
                        .max(row1_w)
                        .max(est_text_width(&label2, font_px))
                        .max(est_text_width(&label3, font_px));
                    let cw = pad_x * 2 + inner_w;
                    let ch = pad_y * 2 + mag_size + row_gap * 3 + line_h * 3;
                    let off = (18.0 * scale).round() as i32;
                    let cx = if lx + off + cw <= w as i32 - 4 { lx + off } else { (lx - off - cw).max(4) };
                    let cy = if ly + off + ch <= h as i32 - 4 { ly + off } else { (ly - off - ch).max(4) };
                    fill_solid(&mut dib.pixels, w, h, Rect::new(cx, cy, cw, ch), 0x29, 0x20, 0x1a, 255);
                    stroke_rect(&mut dib.pixels, w, h, Rect::new(cx, cy, cw, ch), 1, [0x50, 0x44, 0x3b, 255]);

                    // 放大镜采样区（从原始未暗化 frozen 缓冲做最近邻放大）
                    let mx = cx + (cw - mag_size) / 2;
                    let my = cy + pad_y;
                    for dy in 0..sample {
                        let sy = ly + dy - half;
                        for dx in 0..sample {
                            let sx = lx + dx - half;
                            let (pb, pg, pr) = if sx >= 0 && sx < w as i32 && sy >= 0 && sy < h as i32 {
                                let sidx = ((sy as usize) * (w as usize) + (sx as usize)) * 4;
                                if sidx + 2 < frozen.len() {
                                    (frozen[sidx], frozen[sidx + 1], frozen[sidx + 2])
                                } else {
                                    (0x14, 0x14, 0x14)
                                }
                            } else {
                                (0x14, 0x14, 0x14)
                            };
                            fill_solid(
                                &mut dib.pixels,
                                w,
                                h,
                                Rect::new(mx + dx * cell, my + dy * cell, cell, cell),
                                pb,
                                pg,
                                pr,
                                255,
                            );
                        }
                    }

                    // 自适应像素网格线（亮处微暗、暗处微亮，避免在中灰底上消失）
                    let nudge_px = |px: &mut [u8]| {
                        let luma = (px[2] as u16 * 3 + px[1] as u16 * 6 + px[0] as u16) / 10;
                        let delta: i16 = if luma > 128 { -32 } else { 32 };
                        px[0] = (px[0] as i16 + delta).clamp(0, 255) as u8;
                        px[1] = (px[1] as i16 + delta).clamp(0, 255) as u8;
                        px[2] = (px[2] as i16 + delta).clamp(0, 255) as u8;
                    };
                    for i in 1..sample {
                        let gx = mx + i * cell;
                        if gx >= 0 && gx < w as i32 {
                            for py in my.max(0)..(my + mag_size).min(h as i32) {
                                let p = ((py as u32 * w + gx as u32) as usize) * 4;
                                nudge_px(&mut dib.pixels[p..p + 4]);
                            }
                        }
                        let gy = my + i * cell;
                        if gy >= 0 && gy < h as i32 {
                            for px in mx.max(0)..(mx + mag_size).min(w as i32) {
                                let p = ((gy as u32 * w + px as u32) as usize) * 4;
                                nudge_px(&mut dib.pixels[p..p + 4]);
                            }
                        }
                    }

                    // 十字准星与中心像素双色框
                    let mid_x = mx + half * cell;
                    let mid_y = my + half * cell;
                    stroke_rect(&mut dib.pixels, w, h, Rect::new(mx, mid_y, mag_size, cell), 1, [0xf6, 0x82, 0x3b, 255]);
                    stroke_rect(&mut dib.pixels, w, h, Rect::new(mid_x, my, cell, mag_size), 1, [0xf6, 0x82, 0x3b, 255]);
                    stroke_rect(&mut dib.pixels, w, h, Rect::new(mid_x - 1, mid_y - 1, cell + 2, cell + 2), 1, [0x00, 0x00, 0x00, 255]);
                    stroke_rect(&mut dib.pixels, w, h, Rect::new(mid_x, mid_y, cell, cell), 1, [0xff, 0xff, 0xff, 255]);
                    stroke_rect(&mut dib.pixels, w, h, Rect::new(mx, my, mag_size, mag_size), 1, [0x50, 0x44, 0x3b, 255]);

                    let y1 = my + mag_size + row_gap;
                    let sy = y1 + (line_h - sw) / 2;
                    fill_solid(&mut dib.pixels, w, h, Rect::new(cx + pad_x, sy, sw, sw), b, g, r, 255);
                    stroke_rect(&mut dib.pixels, w, h, Rect::new(cx + pad_x, sy, sw, sw), 1, [0xcc, 0xcc, 0xcc, 255]);
                    color_lines.push((label1, cx + pad_x + sw + sw_gap, y1, rgb(245, 247, 250)));
                    color_lines.push((label2, cx + pad_x, y1 + line_h + row_gap, rgb(195, 203, 214)));
                    color_lines.push((label3, cx + pad_x, y1 + (line_h + row_gap) * 2, rgb(175, 185, 198)));
                }
            }
        }

        let hint_info = if selection.is_none() {
            let hint = "单击选窗口 · 拖动框选 · R上次 · A全屏 · C取色 · Esc取消";
            let pad_x = (16.0 * scale).round() as i32;
            let pad_y = (8.0 * scale).round() as i32;
            let hw = est_text_width(hint, font_px) + pad_x * 2;
            let hh = font_px + pad_y * 2;
            let hx = (w as i32 - hw) / 2;
            let hy = (18.0 * scale).round() as i32;
            fill_solid(&mut dib.pixels, w, h, Rect::new(hx, hy, hw, hh), 0x29, 0x20, 0x1a, 255);
            stroke_rect(&mut dib.pixels, w, h, Rect::new(hx, hy, hw, hh), 1, [0x50, 0x44, 0x3b, 255]);
            Some((hint, hx + pad_x, hy + pad_y - 1))
        } else {
            None
        };

        dib.upload();
        if let Some((txt, tx, ty)) = badge_info {
            draw_text_px(dib.hdc, tx, ty, &txt, font_px, rgb(255, 255, 255), true);
        }
        for (txt, tx, ty, col) in color_lines {
            draw_text_px(dib.hdc, tx, ty, &txt, font_px, col, false);
        }
        if let Some((hint, hx, hy)) = hint_info {
            draw_text_px(dib.hdc, hx, hy, hint, font_px, rgb(240, 244, 250), false);
        }
        dib.present_uploaded(self.overlay, true);
    }
}

/// 长截图预览的双缓冲视图：
/// - 适应宽度且尺寸适中时预缩放一次到 `scaled` DIB，滚动全程 `BitBlt` 零卡顿；
/// - 放大（zoom > 1.0）或超长时直接按可视视口 `StretchDIBits`，零巨型 DIB 内存开销。
pub struct PreviewCache {
    scaled: Option<Dib>,
    frame: Option<Dib>,
    pub draw_w: i32,
    pub draw_h: i32,
    pub scale_factor: f64,
    cached_key: (i32, u32), // (client_w, zoom_pct)
    pub track_x: i32,
    pub thumb_y: i32,
    pub thumb_h: i32,
}

impl PreviewCache {
    pub fn build(pixels: &[u8], img_w: u32, img_h: u32, client_w: i32, zoom: Option<f32>) -> Option<Self> {
        let mut s = Self {
            scaled: None,
            frame: None,
            draw_w: 1,
            draw_h: 1,
            scale_factor: 1.0,
            cached_key: (0, u32::MAX),
            track_x: 0,
            thumb_y: 0,
            thumb_h: 0,
        };
        s.sync(pixels, img_w, img_h, client_w, zoom);
        Some(s)
    }

    pub fn sync(&mut self, pixels: &[u8], img_w: u32, img_h: u32, client_w: i32, zoom: Option<f32>) {
        let zoom_pct = zoom.map(|z| (z * 100.0).round() as u32).unwrap_or(0);
        if self.cached_key == (client_w, zoom_pct) {
            return;
        }
        self.cached_key = (client_w, zoom_pct);
        if img_w == 0 || img_h == 0 || pixels.len() < (img_w as usize) * (img_h as usize) * 4 {
            self.scaled = None;
            return;
        }
        let sb_w = 10;
        let avail_w = (client_w - sb_w - 8).max(1);
        let scale = match zoom {
            Some(z) => (z as f64).clamp(0.2, 4.0),
            None => (avail_w as f64 / img_w as f64).min(1.0),
        };
        self.scale_factor = scale;
        self.draw_w = ((img_w as f64 * scale).round() as i32).max(1);
        self.draw_h = ((img_h as f64 * scale).round() as i32).max(1);

        // 仅在适中尺寸时建立整图预缩放缓存（<= 16000px 高且 <= 40M 字节），放大或超长直接走视口裁剪绘制
        let cache_ok = scale <= 1.0
            && self.draw_h <= 16000
            && (self.draw_w as usize).saturating_mul(self.draw_h as usize) <= 10_000_000;
        if !cache_ok {
            self.scaled = None;
            return;
        }
        let Some(scaled) = Dib::new(self.draw_w as u32, self.draw_h as u32) else {
            self.scaled = None;
            return;
        };
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: img_w as i32,
                biHeight: -(img_h as i32), // top-down source
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            bmiColors: [RGBQUAD::default(); 1],
        };
        unsafe {
            let _ = SetStretchBltMode(scaled.hdc, HALFTONE);
            StretchDIBits(
                scaled.hdc,
                0,
                0,
                self.draw_w,
                self.draw_h,
                0,
                0,
                img_w as i32,
                img_h as i32,
                Some(pixels.as_ptr().cast()),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
        }
        self.scaled = Some(scaled);
    }

    pub fn max_scroll(&self, client_h: i32, bar_h: i32) -> i32 {
        let view_h = (client_h - bar_h).max(1);
        (self.draw_h - view_h).max(0)
    }

    pub fn max_scroll_x(&self, client_w: i32) -> i32 {
        let sb_w = 10;
        let avail = (client_w - sb_w - 8).max(1);
        (self.draw_w - avail).max(0)
    }

    pub fn hit_scrollbar(&self, x: i32, y: i32, view_h: i32) -> bool {
        self.draw_h > view_h && x >= self.track_x - 3 && y >= 0 && y < view_h
    }

    pub fn scroll_from_y(&self, y: i32, view_h: i32) -> i32 {
        let max_s = (self.draw_h - view_h).max(0);
        if max_s == 0 {
            return 0;
        }
        let travel = (view_h - self.thumb_h).max(1);
        let ratio = ((y - self.thumb_h / 2) as f64 / travel as f64).clamp(0.0, 1.0);
        (ratio * max_s as f64).round() as i32
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &mut self,
        dst: HDC,
        pixels: &[u8],
        img_w: u32,
        img_h: u32,
        client_w: i32,
        client_h: i32,
        bar_h: i32,
        scroll_x: i32,
        scroll_y: i32,
    ) {
        let view_h = (client_h - bar_h).max(1);
        let cw = client_w.max(1) as u32;
        let vh = view_h as u32;
        if self.frame.as_ref().is_none_or(|f| f.w != cw || f.h != vh) {
            self.frame = Dib::new(cw, vh);
        }
        let Some(frame) = self.frame.as_ref() else {
            return;
        };

        let fdc = frame.hdc;
        paint_fill(fdc, Rect::new(0, 0, client_w, view_h), rgb(24, 26, 32));

        let sb_w = 10;
        let avail_w = (client_w - sb_w - 8).max(1);
        let sx = scroll_x.clamp(0, (self.draw_w - avail_w).max(0));
        let dx = if self.draw_w <= avail_w {
            ((client_w - sb_w - self.draw_w) / 2).max(4)
        } else {
            4
        };
        let draw_part_w = self.draw_w.min(avail_w);
        let (dy, sy, draw_part_h) = if self.draw_h <= view_h {
            ((view_h - self.draw_h) / 2, 0, self.draw_h)
        } else {
            (0, scroll_y.clamp(0, (self.draw_h - view_h).max(0)), view_h)
        };

        if let Some(scaled) = self.scaled.as_ref() {
            unsafe {
                let _ = BitBlt(
                    fdc,
                    dx,
                    dy,
                    draw_part_w,
                    draw_part_h,
                    Some(scaled.hdc),
                    sx,
                    sy,
                    SRCCOPY,
                );
            }
        } else if img_w > 0 && img_h > 0 && pixels.len() >= (img_w as usize) * (img_h as usize) * 4 {
            // 仅将可视区域对应的源图像子块缩放到帧缓冲
            let src_x = ((sx as f64 / self.scale_factor).floor() as i32).clamp(0, img_w as i32 - 1);
            let src_y = ((sy as f64 / self.scale_factor).floor() as i32).clamp(0, img_h as i32 - 1);
            let src_w = ((draw_part_w as f64 / self.scale_factor).ceil() as i32).clamp(1, img_w as i32 - src_x);
            let src_h = ((draw_part_h as f64 / self.scale_factor).ceil() as i32).clamp(1, img_h as i32 - src_y);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: img_w as i32,
                    biHeight: -(img_h as i32), // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                bmiColors: [RGBQUAD::default(); 1],
            };
            unsafe {
                let _ = SetStretchBltMode(fdc, HALFTONE);
                StretchDIBits(
                    fdc,
                    dx,
                    dy,
                    draw_part_w,
                    draw_part_h,
                    src_x,
                    src_y,
                    src_w,
                    src_h,
                    Some(pixels.as_ptr().cast()),
                    &bmi,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
            }
        }

        if self.draw_h > view_h {
            let track_x = client_w - sb_w + 1;
            paint_fill(fdc, Rect::new(track_x, 0, sb_w - 2, view_h), rgb(34, 37, 45));
            let thumb_h = ((view_h as f64 * view_h as f64) / self.draw_h as f64).max(24.0) as i32;
            let max_scroll = (self.draw_h - view_h).max(1);
            let thumb_y = ((sy as f64 / max_scroll as f64) * (view_h - thumb_h) as f64) as i32;
            paint_fill(fdc, Rect::new(track_x, thumb_y, sb_w - 2, thumb_h), rgb(100, 112, 134));
            self.track_x = track_x;
            self.thumb_y = thumb_y;
            self.thumb_h = thumb_h;
        } else {
            self.track_x = client_w;
            self.thumb_y = 0;
            self.thumb_h = 0;
        }

        // 一次原子 BitBlt 上屏，零闪屏
        unsafe {
            let _ = BitBlt(dst, 0, 0, client_w, view_h, Some(fdc), 0, 0, SRCCOPY);
        }
    }
}

/// 在覆盖 `origin` 的 top-down BGRA 缓冲区上绘制标注（矩形 / 箭头 / 马赛克），可选裁剪到 `clip`。
pub fn draw_annotations_bgra(
    pixels: &mut [u8],
    origin: Rect,
    clip: Option<Rect>,
    annotations: &[Annotation],
    scale: f32,
) {
    let w = origin.w.max(0) as usize;
    let h = origin.h.max(0) as usize;
    if w == 0 || h == 0 || pixels.len() < w * h * 4 {
        return;
    }
    let bounds = clip.unwrap_or(origin);
    let min_x = (bounds.x - origin.x).clamp(0, w as i32);
    let min_y = (bounds.y - origin.y).clamp(0, h as i32);
    let max_x = (bounds.x + bounds.w - origin.x).clamp(0, w as i32);
    let max_y = (bounds.y + bounds.h - origin.y).clamp(0, h as i32);
    if min_x >= max_x || min_y >= max_y {
        return;
    }
    let color = [0x44u8, 0x44u8, 0xefu8, 255u8]; // #ef4444 (BGRA)
    let thick = (3.0 * scale).round().max(2.0) as i32;
    let block = (10.0 * scale).round().max(8.0) as i32;

    let set_px = |buf: &mut [u8], x: i32, y: i32, c: [u8; 4]| {
        if x >= min_x && x < max_x && y >= min_y && y < max_y {
            let p = (y as usize * w + x as usize) * 4;
            buf[p..p + 4].copy_from_slice(&c);
        }
    };
    let draw_line = |buf: &mut [u8], x0: i32, y0: i32, x1: i32, y1: i32, t: i32, c: [u8; 4]| {
        let dx = (x1 - x0) as f32;
        let dy = (y1 - y0) as f32;
        let steps = dx.abs().max(dy.abs()).ceil() as i32;
        let r = t / 2;
        if steps <= 0 {
            for oy in -r..=r {
                for ox in -r..=r {
                    set_px(buf, x0 + ox, y0 + oy, c);
                }
            }
            return;
        }
        for i in 0..=steps {
            let frac = i as f32 / steps as f32;
            let cx = (x0 as f32 + dx * frac).round() as i32;
            let cy = (y0 as f32 + dy * frac).round() as i32;
            for oy in -r..=r {
                for ox in -r..=r {
                    set_px(buf, cx + ox, cy + oy, c);
                }
            }
        }
    };

    for ann in annotations {
        let lx0 = ann.x0 - origin.x;
        let ly0 = ann.y0 - origin.y;
        let lx1 = ann.x1 - origin.x;
        let ly1 = ann.y1 - origin.y;
        match ann.kind {
            AnnotKind::Rect => {
                let rx0 = lx0.min(lx1);
                let ry0 = ly0.min(ly1);
                let rx1 = lx0.max(lx1);
                let ry1 = ly0.max(ly1);
                draw_line(pixels, rx0, ry0, rx1, ry0, thick, color);
                draw_line(pixels, rx0, ry1, rx1, ry1, thick, color);
                draw_line(pixels, rx0, ry0, rx0, ry1, thick, color);
                draw_line(pixels, rx1, ry0, rx1, ry1, thick, color);
            }
            AnnotKind::Arrow => {
                draw_line(pixels, lx0, ly0, lx1, ly1, thick, color);
                let vx = (lx1 - lx0) as f32;
                let vy = (ly1 - ly0) as f32;
                let len = (vx * vx + vy * vy).sqrt();
                if len >= 4.0 {
                    let head_len = (14.0 * scale).max(10.0).min(len * 0.6);
                    let angle = vy.atan2(vx);
                    let a1 = angle + std::f32::consts::PI * 0.82;
                    let a2 = angle - std::f32::consts::PI * 0.82;
                    let p1x = (lx1 as f32 + head_len * a1.cos()).round() as i32;
                    let p1y = (ly1 as f32 + head_len * a1.sin()).round() as i32;
                    let p2x = (lx1 as f32 + head_len * a2.cos()).round() as i32;
                    let p2y = (ly1 as f32 + head_len * a2.sin()).round() as i32;
                    draw_line(pixels, lx1, ly1, p1x, p1y, thick, color);
                    draw_line(pixels, lx1, ly1, p2x, p2y, thick, color);
                }
            }
            AnnotKind::Mosaic => {
                let rx0 = lx0.min(lx1).max(min_x);
                let ry0 = ly0.min(ly1).max(min_y);
                let rx1 = lx0.max(lx1).min(max_x);
                let ry1 = ly0.max(ly1).min(max_y);
                let mut by = ry0;
                while by < ry1 {
                    let by1 = (by + block).min(ry1);
                    let mut bx = rx0;
                    while bx < rx1 {
                        let bx1 = (bx + block).min(rx1);
                        let mut sb = 0u64;
                        let mut sg = 0u64;
                        let mut sr = 0u64;
                        let mut cnt = 0u64;
                        for y in by..by1 {
                            let row = y as usize * w * 4;
                            for x in bx..bx1 {
                                let p = row + x as usize * 4;
                                sb += pixels[p] as u64;
                                sg += pixels[p + 1] as u64;
                                sr += pixels[p + 2] as u64;
                                cnt += 1;
                            }
                        }
                        if cnt > 0 {
                            let avg = [(sb / cnt) as u8, (sg / cnt) as u8, (sr / cnt) as u8, 255];
                            for y in by..by1 {
                                let row = y as usize * w * 4;
                                for x in bx..bx1 {
                                    let p = row + x as usize * 4;
                                    pixels[p..p + 4].copy_from_slice(&avg);
                                }
                            }
                        }
                        bx += block;
                    }
                    by += block;
                }
            }
        }
    }
}

fn fill_solid(pixels: &mut [u8], w: u32, h: u32, r: Rect, b: u8, g: u8, rr: u8, a: u8) {
    let x0 = r.x.max(0) as u32;
    let y0 = r.y.max(0) as u32;
    let x1 = (r.x + r.w).min(w as i32).max(0) as u32;
    let y1 = (r.y + r.h).min(h as i32).max(0) as u32;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    for y in y0..y1 {
        let start = ((y * w + x0) as usize) * 4;
        for px in pixels[start..start + ((x1 - x0) as usize) * 4].chunks_exact_mut(4) {
            px[0] = b;
            px[1] = g;
            px[2] = rr;
            px[3] = a;
        }
    }
}

fn darken(pixels: &mut [u8], w: u32, h: u32, r: Rect, factor: f32) {
    let x0 = r.x.max(0) as u32;
    let y0 = r.y.max(0) as u32;
    let x1 = (r.x + r.w).min(w as i32).max(0) as u32;
    let y1 = (r.y + r.h).min(h as i32).max(0) as u32;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let k = (factor.clamp(0.0, 1.0) * 256.0).round() as u32;
    for y in y0..y1 {
        let start = ((y * w + x0) as usize) * 4;
        for px in pixels[start..start + ((x1 - x0) as usize) * 4].chunks_exact_mut(4) {
            px[0] = ((px[0] as u32 * k) >> 8) as u8;
            px[1] = ((px[1] as u32 * k) >> 8) as u8;
            px[2] = ((px[2] as u32 * k) >> 8) as u8;
            px[3] = 255;
        }
    }
}

fn stroke_rect(pixels: &mut [u8], w: u32, h: u32, r: Rect, t: i32, c: [u8; 4]) {
    let [b, g, rr, a] = c;
    fill_solid(pixels, w, h, Rect::new(r.x, r.y, r.w, t), b, g, rr, a);
    fill_solid(pixels, w, h, Rect::new(r.x, r.y + r.h - t, r.w, t), b, g, rr, a);
    fill_solid(pixels, w, h, Rect::new(r.x, r.y, t, r.h), b, g, rr, a);
    fill_solid(pixels, w, h, Rect::new(r.x + r.w - t, r.y, t, r.h), b, g, rr, a);
}

fn paint_fill(hdc: HDC, r: Rect, color: u32) {
    unsafe {
        let brush = CreateSolidBrush(COLORREF(color));
        let rc = RECT { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h };
        FillRect(hdc, &rc, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

/// 使用负 height 创建字体（准确对应物理像素高度，避免 GDI 正数 cell height 偏小）。
fn draw_text_px(hdc: HDC, x: i32, y: i32, text: &str, px: i32, color: u32, bold: bool) {
    unsafe {
        let font = CreateFontW(
            -px.max(13),
            0,
            0,
            0,
            if bold { 700 } else { 400 },
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            DEFAULT_QUALITY,
            DEFAULT_PITCH.0 as u32,
            pcwstr(&wide("Microsoft YaHei UI")),
        );
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(color));
        let t = wide(text);
        let _ = TextOutW(hdc, x, y, &t);
        SelectObject(hdc, old);
        let _ = DeleteObject(HGDIOBJ(font.0));
    }
}

fn est_text_width(text: &str, px: i32) -> i32 {
    text.chars()
        .map(|c| if c.is_ascii() { (px * 58) / 100 } else { (px * 105) / 100 })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotations_rect_and_mosaic_modify_expected_pixels() {
        let origin = Rect::new(0, 0, 40, 40);
        let mut buf = vec![0u8; 40 * 40 * 4];
        // 给左上马赛克区域填黑白棋盘格
        for y in 0..20usize {
            for x in 0..20usize {
                let p = (y * 40 + x) * 4;
                let v = if (x + y) % 2 == 0 { 200u8 } else { 100u8 };
                buf[p..p + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let anns = [
            Annotation { kind: AnnotKind::Rect, x0: 25, y0: 25, x1: 35, y1: 35 },
            Annotation { kind: AnnotKind::Mosaic, x0: 0, y0: 0, x1: 20, y1: 20 },
        ];
        draw_annotations_bgra(&mut buf, origin, None, &anns, 1.0);
        // 矩形边线像素应变为 #ef4444 (BGRA: 0x44, 0x44, 0xef, 0xff)
        let edge = (25 * 40 + 30) * 4;
        assert_eq!(&buf[edge..edge + 4], &[0x44, 0x44, 0xef, 0xff]);
        // 马赛克区域应被平均为中间灰度（约 150）
        let mp = (4 * 40 + 4) * 4;
        assert!((buf[mp] as i32 - 150).abs() <= 2);
    }

    #[test]
    fn darken_uses_fixed_point_scaling() {
        let mut buf = vec![200u8, 100, 50, 255];
        darken(&mut buf, 1, 1, Rect::new(0, 0, 1, 1), 0.5);
        assert_eq!(buf, vec![100, 50, 25, 255]);
    }
}
