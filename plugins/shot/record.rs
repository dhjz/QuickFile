//! 区域录屏：GDI 抓帧 + 可选 WASAPI 音频（无声/系统/麦克风）+ Media Foundation MP4(H.264/AAC)。

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BitBlt,
    CAPTUREBLT, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, HALFTONE, HBITMAP, HDC, HGDIOBJ, ReleaseDC, SRCCOPY,
    SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt,
};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE, eCapture, eConsole, eRender,
};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonQuality, CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVGOPSize,
    ICodecAPI, IMFAttributes, IMFSinkWriter, MF_MT_ALL_SAMPLES_INDEPENDENT,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE,
    MF_MT_FIXED_SIZE_SAMPLES, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SINK_WRITER_DISABLE_THROTTLING, MF_VERSION,
    MFAudioFormat_AAC, MFAudioFormat_Float, MFAudioFormat_PCM, MFCreateAttributes,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL,
    MFMediaType_Audio, MFMediaType_Video, MFSTARTUP_LITE, MFShutdown, MFStartup,
    MFVideoFormat_H264, MFVideoFormat_RGB32, MFVideoInterlace_Progressive,
    eAVEncCommonRateControlMode_Quality, eAVEncCommonRateControlMode_UnconstrainedVBR,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CURSOR_SHOWING, CURSORINFO, CreatePopupMenu, CreateWindowExW, DI_NORMAL,
    DefWindowProcW, DestroyMenu, DestroyWindow, DrawIconEx, GetCursorInfo, GetCursorPos,
    GetIconInfo, ICONINFO, MF_CHECKED, MF_DEFAULT, MF_GRAYED, MF_SEPARATOR, MF_STRING,
    MF_UNCHECKED, RegisterClassW, SW_SHOWNOACTIVATE, SetForegroundWindow, SetWindowDisplayAffinity, ShowWindow,
    TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN, TrackPopupMenu, ULW_ALPHA, UpdateLayeredWindow,
    WDA_EXCLUDEFROMCAPTURE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{GUID, Interface, PCWSTR};

use super::ui::{Rect, pcwstr, wide};

const WAVE_FORMAT_PCM_TAG: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;
const HNS_PER_SEC: i64 = 10_000_000;
const HNS_PER_MS: i64 = 10_000;
const SILENCE_GAP_HNS: i64 = 1_000_000; // 100ms
const SILENCE_CHUNK_MS: u32 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordAudio {
    None,
    System,
    Mic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordQuality {
    Low,
    Medium,
    High,
}

impl RecordQuality {
    fn bitrate_factor(self) -> f64 {
        match self {
            RecordQuality::Low => 0.04,
            RecordQuality::Medium => 0.07,
            RecordQuality::High => 0.12,
        }
    }

    fn vbr_quality(self) -> u32 {
        match self {
            RecordQuality::Low => 55,
            RecordQuality::Medium => 68,
            RecordQuality::High => 80,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RecordOptions {
    pub audio: RecordAudio,
    pub quality: RecordQuality,
    pub scale_pct: u32,
    pub fps: u32,
    pub delay_secs: u32,
    pub capture_cursor: bool,
    pub show_border: bool,
    pub hide_bar: bool,
}

impl Default for RecordOptions {
    fn default() -> Self {
        Self {
            audio: RecordAudio::None,
            quality: RecordQuality::Medium,
            scale_pct: 100,
            fps: 30,
            delay_secs: 0,
            capture_cursor: true,
            show_border: false,
            hide_bar: false,
        }
    }
}

pub struct RecordStats {
    pub elapsed_ms: u64,
    pub file_bytes: u64,
    pub paused: bool,
    pub error: Option<String>,
    pub notice: Option<String>,
}

struct SharedState {
    elapsed_ms: AtomicU64,
    paused: AtomicBool,
    stop: AtomicBool,
    cancel: AtomicBool,
    error: Mutex<Option<String>>,
    notice: Mutex<Option<String>>,
}

pub struct RecordSession {
    path: PathBuf,
    shared: Arc<SharedState>,
    worker: Option<JoinHandle<()>>,
    border: Option<RecordBorder>,
}

impl RecordSession {
    pub fn start(rect: Rect, path: PathBuf, opts: RecordOptions) -> Result<Self, String> {
        let w = (rect.w & !1).max(2);
        let h = (rect.h & !1).max(2);
        let aligned = Rect::new(rect.x, rect.y, w, h);
        let fps = opts.fps.clamp(1, 60);

        let shared = Arc::new(SharedState {
            elapsed_ms: AtomicU64::new(0),
            paused: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
            error: Mutex::new(None),
            notice: Mutex::new(None),
        });

        let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let worker_shared = shared.clone();
        let worker_path = path.clone();

        let worker = thread::Builder::new()
            .name("shot-record".into())
            .spawn(move || {
                run_worker(aligned, worker_path, RecordOptions { fps, ..opts }, worker_shared, tx);
            })
            .map_err(|e| format!("启动录屏线程失败: {e}"))?;

        match rx.recv() {
            Ok(Ok(())) => Ok(Self {
                path,
                shared,
                worker: Some(worker),
                border: if opts.show_border { RecordBorder::show(aligned) } else { None },
            }),
            Ok(Err(err)) => {
                let _ = worker.join();
                let _ = std::fs::remove_file(&path);
                Err(err)
            }
            Err(_) => {
                let _ = worker.join();
                let _ = std::fs::remove_file(&path);
                Err("录屏线程意外退出".into())
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::Release);
    }

    pub fn is_paused(&self) -> bool {
        self.shared.paused.load(Ordering::Acquire)
    }

    pub fn stats(&self) -> RecordStats {
        let file_bytes = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        let error = self.shared.error.lock().ok().and_then(|g| g.clone());
        let notice = self.shared.notice.lock().ok().and_then(|mut g| g.take());
        RecordStats {
            elapsed_ms: self.shared.elapsed_ms.load(Ordering::Relaxed),
            file_bytes,
            paused: self.is_paused(),
            error,
            notice,
        }
    }

    pub fn finish(mut self) -> Result<(PathBuf, u64, u64), String> {
        self.border = None;
        self.shared.stop.store(true, Ordering::Release);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
        if let Some(err) = self.shared.error.lock().ok().and_then(|g| g.clone()) {
            return Err(err);
        }
        let elapsed_ms = self.shared.elapsed_ms.load(Ordering::Relaxed);
        let bytes = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        Ok((self.path.clone(), elapsed_ms, bytes))
    }

    pub fn cancel(mut self) {
        self.border = None;
        self.shared.cancel.store(true, Ordering::Release);
        self.shared.stop.store(true, Ordering::Release);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for RecordSession {
    fn drop(&mut self) {
        self.border = None;
        self.shared.stop.store(true, Ordering::Release);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

/// 录制区域外围的 2px 红色穿透边框（尽量设为 `WDA_EXCLUDEFROMCAPTURE` 避免被录进画面）。
struct RecordBorder(HWND);

unsafe extern "system" fn border_wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

impl RecordBorder {
    fn show(rect: Rect) -> Option<Self> {
        const BORDER: i32 = 2;
        static REG: std::sync::Once = std::sync::Once::new();
        let class_name = wide("QuickShotRecordBorder");
        unsafe {
            let hinst = HINSTANCE(GetModuleHandleW(None).ok()?.0);
            REG.call_once(|| {
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(border_wnd_proc),
                    hInstance: hinst,
                    lpszClassName: pcwstr(&class_name),
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);
            });

            let x = rect.x - BORDER;
            let y = rect.y - BORDER;
            let w = rect.w + BORDER * 2;
            let h = rect.h + BORDER * 2;
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                pcwstr(&class_name),
                PCWSTR::null(),
                WS_POPUP,
                x,
                y,
                w,
                h,
                None,
                None,
                Some(hinst),
                None,
            )
            .ok()?;

            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);

            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                bmiColors: [Default::default(); 1],
            };
            let mut bits: *mut c_void = ptr::null_mut();
            if let Ok(bmp) = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                && !bits.is_null()
            {
                let old = SelectObject(mem, HGDIOBJ(bmp.0));
                let px = std::slice::from_raw_parts_mut(bits.cast::<u8>(), (w as usize) * (h as usize) * 4);
                px.fill(0);
                // #ef4444 (premultiplied BGRA)
                for row in 0..h {
                    let row_edge = row < BORDER || row >= h - BORDER;
                    for col in 0..w {
                        if row_edge || col < BORDER || col >= w - BORDER {
                            let i = ((row * w + col) as usize) * 4;
                            px[i] = 0x44;
                            px[i + 1] = 0x44;
                            px[i + 2] = 0xef;
                            px[i + 3] = 0xff;
                        }
                    }
                }
                let pt_dst = POINT { x, y };
                let pt_src = POINT { x: 0, y: 0 };
                let size = SIZE { cx: w, cy: h };
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                let _ = UpdateLayeredWindow(
                    hwnd,
                    Some(screen),
                    Some(&pt_dst),
                    Some(&size),
                    Some(mem),
                    Some(&pt_src),
                    windows::Win32::Foundation::COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                );
                SelectObject(mem, old);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
            }
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);

            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            Some(Self(hwnd))
        }
    }
}

impl Drop for RecordBorder {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

/// 生成带时间戳的录屏输出路径（不覆盖已有文件）。
pub fn next_record_path(dir: &Path) -> PathBuf {
    let st = unsafe { GetLocalTime() };
    let stem = format!(
        "QuickShot_Rec_{:04}{:02}{:02}_{:02}{:02}{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    );
    for i in 0..100 {
        let name = if i == 0 {
            format!("{stem}.mp4")
        } else {
            format!("{stem}_{i}.mp4")
        };
        let path = dir.join(name);
        if !path.exists() {
            return path;
        }
    }
    dir.join(format!("{stem}_{}.mp4", super::ui::now_ms()))
}

pub fn format_duration(ms: u64) -> String {
    let total_secs = ms / 1000;
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// 在鼠标位置弹出录屏配置菜单；切换选项后原地重新打开，点击「开始录制」返回 `true`。
pub fn show_record_menu(owner: HWND, opts: &mut RecordOptions) -> bool {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    loop {
        let picked = unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return false;
            };
            let chk = |cond: bool| MF_STRING | if cond { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(menu, chk(opts.audio == RecordAudio::None), 1, pcwstr(&wide("声音：无声")));
            let _ = AppendMenuW(menu, chk(opts.audio == RecordAudio::System), 2, pcwstr(&wide("声音：系统声音")));
            let _ = AppendMenuW(menu, chk(opts.audio == RecordAudio::Mic), 3, pcwstr(&wide("声音：麦克风")));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, chk(opts.fps == 15), 11, pcwstr(&wide("帧率：15 fps")));
            let _ = AppendMenuW(menu, chk(opts.fps == 30), 12, pcwstr(&wide("帧率：30 fps")));
            let _ = AppendMenuW(menu, chk(opts.fps == 60), 13, pcwstr(&wide("帧率：60 fps")));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, chk(opts.quality == RecordQuality::Low), 41, pcwstr(&wide("画质：省体积")));
            let _ = AppendMenuW(menu, chk(opts.quality == RecordQuality::Medium), 42, pcwstr(&wide("画质：均衡")));
            let _ = AppendMenuW(menu, chk(opts.quality == RecordQuality::High), 43, pcwstr(&wide("画质：高清")));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, chk(opts.scale_pct == 100), 51, pcwstr(&wide("缩放：100%（原尺寸）")));
            let _ = AppendMenuW(menu, chk(opts.scale_pct == 75), 52, pcwstr(&wide("缩放：75%")));
            let _ = AppendMenuW(menu, chk(opts.scale_pct == 50), 53, pcwstr(&wide("缩放：50%")));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, chk(opts.delay_secs == 0), 21, pcwstr(&wide("延时：立即录制")));
            let _ = AppendMenuW(menu, chk(opts.delay_secs == 3), 22, pcwstr(&wide("延时：3 秒后录制")));
            let _ = AppendMenuW(menu, chk(opts.delay_secs == 5), 23, pcwstr(&wide("延时：5 秒后录制")));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, chk(opts.capture_cursor), 31, pcwstr(&wide("录制鼠标指针")));
            let _ = AppendMenuW(menu, chk(opts.show_border), 32, pcwstr(&wide("显示 2px 红色边框")));
            let _ = AppendMenuW(menu, chk(opts.hide_bar), 33, pcwstr(&wide("录制时隐藏控制条")));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING | MF_DEFAULT, 100, pcwstr(&wide("● 开始录制 (Enter 保存)")));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(
                menu,
                MF_STRING | MF_GRAYED,
                0,
                pcwstr(&wide("Space 暂停 · Esc 取消")),
            );

            let _ = SetForegroundWindow(owner);
            let res = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN,
                pt.x,
                pt.y,
                None,
                owner,
                None,
            );
            let _ = DestroyMenu(menu);
            res.0
        };
        match picked {
            1 => opts.audio = RecordAudio::None,
            2 => opts.audio = RecordAudio::System,
            3 => opts.audio = RecordAudio::Mic,
            11 => opts.fps = 15,
            12 => opts.fps = 30,
            13 => opts.fps = 60,
            21 => opts.delay_secs = 0,
            22 => opts.delay_secs = 3,
            23 => opts.delay_secs = 5,
            31 => opts.capture_cursor = !opts.capture_cursor,
            32 => opts.show_border = !opts.show_border,
            33 => opts.hide_bar = !opts.hide_bar,
            41 => opts.quality = RecordQuality::Low,
            42 => opts.quality = RecordQuality::Medium,
            43 => opts.quality = RecordQuality::High,
            51 => opts.scale_pct = 100,
            52 => opts.scale_pct = 75,
            53 => opts.scale_pct = 50,
            100 => return true,
            _ => return false,
        }
    }
}

#[inline]
fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

fn set_error(shared: &SharedState, msg: impl Into<String>) {
    if let Ok(mut g) = shared.error.lock() {
        *g = Some(msg.into());
    }
}

fn run_worker(
    rect: Rect,
    path: PathBuf,
    opts: RecordOptions,
    shared: Arc<SharedState>,
    init_tx: std::sync::mpsc::Sender<Result<(), String>>,
) {
    let co_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let co_inited = co_hr.is_ok();

    let mf_res = unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) };
    if let Err(e) = mf_res {
        let _ = init_tx.send(Err(format!("MFStartup 失败: {e}")));
        if co_inited {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
        return;
    }

    let mut audio_cap = match opts.audio {
        RecordAudio::None => None,
        RecordAudio::System => match AudioCapture::open(true) {
            Ok(a) => Some(a),
            Err(e) => {
                if let Ok(mut g) = shared.notice.lock() {
                    *g = Some(format!("系统声音不可用，已切为无声（{e}）"));
                }
                None
            }
        },
        RecordAudio::Mic => match AudioCapture::open(false) {
            Ok(a) => Some(a),
            Err(e) => {
                if let Ok(mut g) = shared.notice.lock() {
                    *g = Some(format!("麦克风不可用，已切为无声（{e}）"));
                }
                None
            }
        },
    };

    let pct = opts.scale_pct.clamp(50, 100);
    let out_w = ((((rect.w as i64) * (pct as i64)) / 100) as i32 & !1).max(2);
    let out_h = ((((rect.h as i64) * (pct as i64)) / 100) as i32 & !1).max(2);

    let (writer, video_stream, audio_stream) = match create_sink_writer(
        &path,
        out_w as u32,
        out_h as u32,
        opts.fps,
        opts.quality,
        audio_cap.as_ref(),
    ) {
            Ok(res) => res,
            Err(e) => {
                let _ = init_tx.send(Err(e));
                drop(audio_cap);
                unsafe {
                    let _ = MFShutdown();
                    if co_inited {
                        windows::Win32::System::Com::CoUninitialize();
                    }
                }
                return;
            }
        };

    let mut grabber = match GdiGrabber::new(rect, out_w, out_h) {
        Some(g) => g,
        None => {
            let _ = init_tx.send(Err("初始化 GDI 抓屏缓冲区失败".into()));
            drop(writer);
            drop(audio_cap);
            unsafe {
                let _ = MFShutdown();
                if co_inited {
                    windows::Win32::System::Com::CoUninitialize();
                }
            }
            return;
        }
    };

    if let Err(e) = unsafe { writer.BeginWriting() } {
        let _ = init_tx.send(Err(format!("BeginWriting 失败: {e}")));
        drop(grabber);
        drop(writer);
        drop(audio_cap);
        unsafe {
            let _ = MFShutdown();
            if co_inited {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
        return;
    }

    if let Some(a) = audio_cap.as_mut() {
        let _ = a.start();
    }

    let _ = init_tx.send(Ok(()));

    let frame_dur_hns = HNS_PER_SEC / (opts.fps as i64);
    let frame_dur = Duration::from_nanos(1_000_000_000 / opts.fps as u64);
    let start_instant = Instant::now();
    let mut paused_total = Duration::ZERO;
    let mut pause_started: Option<Instant> = None;
    let mut next_frame_at = start_instant;
    let mut last_video_ts: i64 = -1;
    let mut audio_cursor_hns: i64 = 0;

    while !shared.stop.load(Ordering::Acquire) {
        let now = Instant::now();
        let is_paused = shared.paused.load(Ordering::Acquire);

        if is_paused {
            if pause_started.is_none() {
                pause_started = Some(now);
            }
            if let Some(a) = audio_cap.as_mut() {
                a.discard();
            }
            thread::sleep(Duration::from_millis(20));
            continue;
        } else if let Some(ps) = pause_started.take() {
            paused_total += now.saturating_duration_since(ps);
            next_frame_at = now;
        }

        let active_dur = now.saturating_duration_since(start_instant).saturating_sub(paused_total);
        let active_hns = active_dur.as_nanos() as i64 / 100;
        shared.elapsed_ms.store(active_dur.as_millis() as u64, Ordering::Relaxed);

        if let (Some(a), Some(astream)) = (audio_cap.as_mut(), audio_stream) {
            match a.drain_pcm16() {
                Ok(samples) if !samples.is_empty() => {
                    let frames = samples.len() / (a.out_ch as usize);
                    let dur_hns = (frames as i64) * HNS_PER_SEC / (a.out_rate as i64);
                    let ts = audio_cursor_hns.max(active_hns.saturating_sub(dur_hns));
                    if let Err(e) = write_audio_sample(&writer, astream, &samples, ts, dur_hns) {
                        set_error(&shared, format!("写入音频帧失败: {e}"));
                        break;
                    }
                    audio_cursor_hns = ts + dur_hns;
                }
                Ok(_) => {
                    // WASAPI loopback 静音时不出包，超过 100ms 补一小段静音保持时间轴连续
                    if audio_cursor_hns + SILENCE_GAP_HNS < active_hns {
                        let frames = (a.out_rate * SILENCE_CHUNK_MS / 1000) as usize;
                        let dur_hns = (frames as i64) * HNS_PER_SEC / (a.out_rate as i64);
                        let silence = vec![0i16; frames * (a.out_ch as usize)];
                        let _ = write_audio_sample(&writer, astream, &silence, audio_cursor_hns, dur_hns);
                        audio_cursor_hns += dur_hns;
                    }
                }
                Err(_) => {}
            }
        }

        if now >= next_frame_at {
            if let Some(frame_bytes) = grabber.capture(opts.capture_cursor) {
                let ts = if active_hns <= last_video_ts {
                    last_video_ts + 1
                } else {
                    active_hns
                };
                if let Err(e) = write_video_sample(&writer, video_stream, frame_bytes, ts, frame_dur_hns) {
                    set_error(&shared, format!("写入视频帧失败: {e}"));
                    break;
                }
                last_video_ts = ts;
            }
            next_frame_at += frame_dur;
            if next_frame_at + frame_dur < now {
                next_frame_at = now + frame_dur;
            }
        }

        let wait = next_frame_at.saturating_duration_since(Instant::now());
        let cap = if audio_cap.is_some() {
            Duration::from_millis(12)
        } else {
            Duration::from_millis(25)
        };
        if !wait.is_zero() {
            thread::sleep(wait.min(cap));
        }
    }

    if let Some(a) = audio_cap.as_mut() {
        a.stop();
    }

    if !shared.cancel.load(Ordering::Acquire) {
        if let Err(e) = unsafe { writer.Finalize() } {
            set_error(&shared, format!("封装 MP4 失败: {e}"));
        }
    }

    drop(grabber);
    drop(writer);
    drop(audio_cap);
    unsafe {
        let _ = MFShutdown();
        if co_inited {
            windows::Win32::System::Com::CoUninitialize();
        }
    }
}

fn create_sink_writer(
    path: &Path,
    w: u32,
    h: u32,
    fps: u32,
    quality: RecordQuality,
    audio: Option<&AudioCapture>,
) -> Result<(IMFSinkWriter, u32, Option<u32>), String> {
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 2).map_err(|e| format!("MFCreateAttributes 失败: {e}"))?;
        let attrs = attrs.ok_or("MFCreateAttributes 返回空")?;
        let _ = attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
        let _ = attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1);

        let wpath = wide(&path.to_string_lossy());
        let writer = MFCreateSinkWriterFromURL(pcwstr(&wpath), None, &attrs)
            .map_err(|e| format!("创建 MP4 写入器失败: {e}"))?;

        let bitrate = (((w as f64) * (h as f64) * (fps as f64) * quality.bitrate_factor()) as u32)
            .clamp(500_000, 12_000_000);

        let out_video = MFCreateMediaType().map_err(|e| format!("MFCreateMediaType 失败: {e}"))?;
        out_video.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
        out_video.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(|e| e.to_string())?;
        out_video.SetUINT32(&MF_MT_AVG_BITRATE, bitrate).map_err(|e| e.to_string())?;
        out_video
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|e| e.to_string())?;
        out_video.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(w, h)).map_err(|e| e.to_string())?;
        out_video.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1)).map_err(|e| e.to_string())?;
        out_video
            .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))
            .map_err(|e| e.to_string())?;

        let video_stream = writer
            .AddStream(&out_video)
            .map_err(|e| format!("添加 H.264 视频流失败: {e}"))?;

        let in_video = MFCreateMediaType().map_err(|e| format!("MFCreateMediaType 失败: {e}"))?;
        in_video.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
        in_video.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).map_err(|e| e.to_string())?;
        in_video
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|e| e.to_string())?;
        in_video.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(w, h)).map_err(|e| e.to_string())?;
        in_video.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1)).map_err(|e| e.to_string())?;
        in_video
            .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))
            .map_err(|e| e.to_string())?;
        in_video.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1).map_err(|e| e.to_string())?;
        in_video.SetUINT32(&MF_MT_FIXED_SIZE_SAMPLES, 1).map_err(|e| e.to_string())?;

        writer
            .SetInputMediaType(video_stream, &in_video, None)
            .map_err(|e| format!("设置视频输入格式失败: {e}"))?;

        tune_h264_encoder(&writer, video_stream, fps, quality);

        let audio_stream = if let Some(a) = audio {
            let block_align = (a.out_ch as u32) * 2;
            let in_bps = a.out_rate * block_align;
            let aac_bps = if a.out_ch == 1 { 12_000 } else { 16_000 };

            let out_audio = MFCreateMediaType().map_err(|e| e.to_string())?;
            out_audio.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(|e| e.to_string())?;
            out_audio.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC).map_err(|e| e.to_string())?;
            out_audio.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).map_err(|e| e.to_string())?;
            out_audio.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, a.out_rate).map_err(|e| e.to_string())?;
            out_audio.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, a.out_ch as u32).map_err(|e| e.to_string())?;
            out_audio.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, aac_bps).map_err(|e| e.to_string())?;

            let stream = writer
                .AddStream(&out_audio)
                .map_err(|e| format!("添加 AAC 音频流失败: {e}"))?;

            let in_audio = MFCreateMediaType().map_err(|e| e.to_string())?;
            in_audio.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(|e| e.to_string())?;
            in_audio.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM).map_err(|e| e.to_string())?;
            in_audio.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).map_err(|e| e.to_string())?;
            in_audio.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, a.out_rate).map_err(|e| e.to_string())?;
            in_audio.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, a.out_ch as u32).map_err(|e| e.to_string())?;
            in_audio.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align).map_err(|e| e.to_string())?;
            in_audio.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, in_bps).map_err(|e| e.to_string())?;

            writer
                .SetInputMediaType(stream, &in_audio, None)
                .map_err(|e| format!("设置音频输入格式失败: {e}"))?;
            Some(stream)
        } else {
            None
        };

        Ok((writer, video_stream, audio_stream))
    }
}

/// 尝试通过 `ICodecAPI` 将 H.264 编码器调为质量优先 VBR 并拉长关键帧间隔（失败自动忽略，兼容各硬件编码器）。
fn tune_h264_encoder(writer: &IMFSinkWriter, stream: u32, fps: u32, quality: RecordQuality) {
    unsafe {
        let mut raw: *mut c_void = ptr::null_mut();
        if writer
            .GetServiceForStream(stream, &GUID::zeroed(), &ICodecAPI::IID, &mut raw)
            .is_err()
            || raw.is_null()
        {
            return;
        }
        let codec = ICodecAPI::from_raw(raw);
        let q_mode = VARIANT::from(eAVEncCommonRateControlMode_Quality.0 as u32);
        if codec.SetValue(&CODECAPI_AVEncCommonRateControlMode, &q_mode).is_err() {
            let vbr_mode = VARIANT::from(eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32);
            let _ = codec.SetValue(&CODECAPI_AVEncCommonRateControlMode, &vbr_mode);
        }
        let q_val = VARIANT::from(quality.vbr_quality());
        let _ = codec.SetValue(&CODECAPI_AVEncCommonQuality, &q_val);
        let gop = VARIANT::from(fps.saturating_mul(3).max(30));
        let _ = codec.SetValue(&CODECAPI_AVEncMPVGOPSize, &gop);
    }
}

fn write_video_sample(
    writer: &IMFSinkWriter,
    stream: u32,
    bytes: &[u8],
    ts_hns: i64,
    dur_hns: i64,
) -> Result<(), String> {
    unsafe {
        let buf = MFCreateMemoryBuffer(bytes.len() as u32).map_err(|e| e.to_string())?;
        let mut dst: *mut u8 = ptr::null_mut();
        buf.Lock(&mut dst, None, None).map_err(|e| e.to_string())?;
        ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        let _ = buf.Unlock();
        buf.SetCurrentLength(bytes.len() as u32).map_err(|e| e.to_string())?;

        let sample = MFCreateSample().map_err(|e| e.to_string())?;
        sample.AddBuffer(&buf).map_err(|e| e.to_string())?;
        sample.SetSampleTime(ts_hns).map_err(|e| e.to_string())?;
        sample.SetSampleDuration(dur_hns.max(HNS_PER_MS)).map_err(|e| e.to_string())?;
        writer.WriteSample(stream, &sample).map_err(|e| e.to_string())
    }
}

fn write_audio_sample(
    writer: &IMFSinkWriter,
    stream: u32,
    samples: &[i16],
    ts_hns: i64,
    dur_hns: i64,
) -> Result<(), String> {
    let byte_len = samples.len() * 2;
    unsafe {
        let buf = MFCreateMemoryBuffer(byte_len as u32).map_err(|e| e.to_string())?;
        let mut dst: *mut u8 = ptr::null_mut();
        buf.Lock(&mut dst, None, None).map_err(|e| e.to_string())?;
        ptr::copy_nonoverlapping(samples.as_ptr().cast::<u8>(), dst, byte_len);
        let _ = buf.Unlock();
        buf.SetCurrentLength(byte_len as u32).map_err(|e| e.to_string())?;

        let sample = MFCreateSample().map_err(|e| e.to_string())?;
        sample.AddBuffer(&buf).map_err(|e| e.to_string())?;
        sample.SetSampleTime(ts_hns).map_err(|e| e.to_string())?;
        sample.SetSampleDuration(dur_hns.max(1)).map_err(|e| e.to_string())?;
        writer.WriteSample(stream, &sample).map_err(|e| e.to_string())
    }
}

/// 复用 DC 与 bottom-up DIBSection 的轻量 GDI 抓帧器（直接匹配 `MFVideoFormat_RGB32`，支持 `HALFTONE` 缩放）。
struct GdiGrabber {
    rect: Rect,
    out_w: i32,
    out_h: i32,
    screen: HDC,
    mem: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    src_buf: Option<(HDC, HBITMAP, HGDIOBJ)>,
    bits: *mut u8,
    byte_len: usize,
}

impl GdiGrabber {
    fn new(rect: Rect, out_w: i32, out_h: i32) -> Option<Self> {
        unsafe {
            let screen = GetDC(None);
            if screen.0.is_null() {
                return None;
            }
            let mem = CreateCompatibleDC(Some(screen));
            if mem.0.is_null() {
                ReleaseDC(None, screen);
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: out_w,
                    biHeight: out_h, // bottom-up，直接匹配 MFVideoFormat_RGB32 默认方向
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                bmiColors: [Default::default(); 1],
            };
            let mut bits: *mut c_void = ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(mem);
                ReleaseDC(None, screen);
                return None;
            };
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(mem);
                ReleaseDC(None, screen);
                return None;
            }
            let old = SelectObject(mem, HGDIOBJ(bmp.0));

            let src_buf = if out_w != rect.w || out_h != rect.h {
                let _ = SetStretchBltMode(mem, HALFTONE);
                let _ = SetBrushOrgEx(mem, 0, 0, None);
                let smem = CreateCompatibleDC(Some(screen));
                let sbmp = if !smem.0.is_null() {
                    CreateCompatibleBitmap(screen, rect.w, rect.h)
                } else {
                    HBITMAP(ptr::null_mut())
                };
                if !smem.0.is_null() && !sbmp.0.is_null() {
                    let sold = SelectObject(smem, HGDIOBJ(sbmp.0));
                    Some((smem, sbmp, sold))
                } else {
                    if !smem.0.is_null() {
                        let _ = DeleteDC(smem);
                    }
                    SelectObject(mem, old);
                    let _ = DeleteObject(HGDIOBJ(bmp.0));
                    let _ = DeleteDC(mem);
                    ReleaseDC(None, screen);
                    return None;
                }
            } else {
                None
            };

            let byte_len = (out_w as usize) * (out_h as usize) * 4;
            Some(Self {
                rect,
                out_w,
                out_h,
                screen,
                mem,
                bmp,
                old,
                src_buf,
                bits: bits.cast::<u8>(),
                byte_len,
            })
        }
    }

    fn capture(&mut self, draw_cursor: bool) -> Option<&[u8]> {
        unsafe {
            let draw_dc = self.src_buf.map(|(dc, _, _)| dc).unwrap_or(self.mem);
            BitBlt(
                draw_dc,
                0,
                0,
                self.rect.w,
                self.rect.h,
                Some(self.screen),
                self.rect.x,
                self.rect.y,
                SRCCOPY | CAPTUREBLT,
            )
            .ok()?;

            if draw_cursor {
                let mut ci = CURSORINFO {
                    cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                    ..Default::default()
                };
                if GetCursorInfo(&mut ci).is_ok()
                    && ci.flags == CURSOR_SHOWING
                    && !ci.hCursor.0.is_null()
                {
                    let mut ii = ICONINFO::default();
                    let (hx, hy) = if GetIconInfo(ci.hCursor.into(), &mut ii).is_ok() {
                        if !ii.hbmMask.0.is_null() {
                            let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
                        }
                        if !ii.hbmColor.0.is_null() {
                            let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
                        }
                        (ii.xHotspot as i32, ii.yHotspot as i32)
                    } else {
                        (0, 0)
                    };
                    let cx = ci.ptScreenPos.x - self.rect.x - hx;
                    let cy = ci.ptScreenPos.y - self.rect.y - hy;
                    let _ = DrawIconEx(draw_dc, cx, cy, ci.hCursor.into(), 0, 0, 0, None, DI_NORMAL);
                }
            }

            if let Some((smem, _, _)) = self.src_buf {
                if !StretchBlt(
                    self.mem,
                    0,
                    0,
                    self.out_w,
                    self.out_h,
                    Some(smem),
                    0,
                    0,
                    self.rect.w,
                    self.rect.h,
                    SRCCOPY,
                )
                .as_bool()
                {
                    return None;
                }
            }

            Some(std::slice::from_raw_parts(self.bits, self.byte_len))
        }
    }
}

impl Drop for GdiGrabber {
    fn drop(&mut self) {
        unsafe {
            if let Some((smem, sbmp, sold)) = self.src_buf.take() {
                SelectObject(smem, sold);
                let _ = DeleteObject(HGDIOBJ(sbmp.0));
                let _ = DeleteDC(smem);
            }
            SelectObject(self.mem, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            let _ = DeleteDC(self.mem);
            ReleaseDC(None, self.screen);
        }
    }
}

/// WASAPI 音频采集（系统声音 Loopback 或默认麦克风），统一转成 16-bit PCM 喂给 AAC 编码器。
struct AudioCapture {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    src_rate: u32,
    src_ch: u16,
    src_bits: u16,
    src_is_float: bool,
    out_rate: u32,
    out_ch: u16,
    resample_frac: f64,
    prev_frame: [f32; 2],
    has_prev: bool,
}

impl AudioCapture {
    fn open(loopback: bool) -> Result<Self, String> {
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|e| format!("枚举音频设备失败: {e}"))?;
            let flow = if loopback { eRender } else { eCapture };
            let device = enumerator
                .GetDefaultAudioEndpoint(flow, eConsole)
                .map_err(|e| format!("无可用音频设备: {e}"))?;
            let client: IAudioClient = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| format!("激活音频设备失败: {e}"))?;

            let pwfx: *mut WAVEFORMATEX = client
                .GetMixFormat()
                .map_err(|e| format!("获取音频格式失败: {e}"))?;
            if pwfx.is_null() {
                return Err("音频格式为空".into());
            }
            let fmt = *pwfx;
            let is_float = match fmt.wFormatTag {
                WAVE_FORMAT_IEEE_FLOAT_TAG => true,
                WAVE_FORMAT_PCM_TAG => false,
                WAVE_FORMAT_EXTENSIBLE_TAG => {
                    let ext = *(pwfx.cast::<WAVEFORMATEXTENSIBLE>());
                    let sub = ext.SubFormat;
                    sub == MFAudioFormat_Float
                }
                _ => false,
            };

            let flags = if loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };
            let init_res = client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 5_000_000, 0, pwfx, None);
            CoTaskMemFree(Some(pwfx.cast::<c_void>()));
            init_res.map_err(|e| format!("初始化音频流失败: {e}"))?;

            let capture: IAudioCaptureClient = client
                .GetService()
                .map_err(|e| format!("获取采集接口失败: {e}"))?;

            let out_rate = if fmt.nSamplesPerSec == 44100 { 44100 } else { 48000 };
            let out_ch = if fmt.nChannels == 1 { 1 } else { 2 };

            Ok(Self {
                client,
                capture,
                src_rate: fmt.nSamplesPerSec,
                src_ch: fmt.nChannels.max(1),
                src_bits: fmt.wBitsPerSample,
                src_is_float: is_float,
                out_rate,
                out_ch,
                resample_frac: 0.0,
                prev_frame: [0.0; 2],
                has_prev: false,
            })
        }
    }

    fn start(&mut self) -> Result<(), String> {
        unsafe { self.client.Start().map_err(|e| e.to_string()) }
    }

    fn stop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }

    fn discard(&mut self) {
        unsafe {
            while let Ok(pkt) = self.capture.GetNextPacketSize() {
                if pkt == 0 {
                    break;
                }
                let mut data = ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                if self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None).is_err() {
                    break;
                }
                let _ = self.capture.ReleaseBuffer(frames);
            }
        }
    }

    fn drain_pcm16(&mut self) -> Result<Vec<i16>, String> {
        let mut out = Vec::new();
        let src_ch = self.src_ch as usize;
        let out_ch = self.out_ch as usize;
        let step = (self.src_rate as f64) / (self.out_rate as f64);

        unsafe {
            loop {
                let pkt = self.capture.GetNextPacketSize().map_err(|e| e.to_string())?;
                if pkt == 0 {
                    break;
                }
                let mut data = ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .map_err(|e| e.to_string())?;

                let silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data.is_null();
                let frame_count = frames as usize;

                if (step - 1.0).abs() < 1e-6 {
                    out.reserve(frame_count * out_ch);
                    for i in 0..frame_count {
                        let pair = if silent {
                            [0.0f32; 2]
                        } else {
                            read_stereo_frame(data, i, src_ch, self.src_bits, self.src_is_float)
                        };
                        push_out_sample(&mut out, pair, out_ch);
                    }
                } else {
                    for i in 0..frame_count {
                        let cur = if silent {
                            [0.0f32; 2]
                        } else {
                            read_stereo_frame(data, i, src_ch, self.src_bits, self.src_is_float)
                        };
                        if !self.has_prev {
                            self.prev_frame = cur;
                            self.has_prev = true;
                        }
                        while self.resample_frac < 1.0 {
                            let t = self.resample_frac as f32;
                            let pair = [
                                self.prev_frame[0] + (cur[0] - self.prev_frame[0]) * t,
                                self.prev_frame[1] + (cur[1] - self.prev_frame[1]) * t,
                            ];
                            push_out_sample(&mut out, pair, out_ch);
                            self.resample_frac += step;
                        }
                        self.resample_frac -= 1.0;
                        self.prev_frame = cur;
                    }
                }

                self.capture.ReleaseBuffer(frames).map_err(|e| e.to_string())?;
            }
        }
        Ok(out)
    }
}

#[inline]
unsafe fn read_stereo_frame(
    data: *const u8,
    frame_idx: usize,
    channels: usize,
    bits: u16,
    is_float: bool,
) -> [f32; 2] {
    let bytes_per_sample = (bits / 8) as usize;
    let base = unsafe { data.add(frame_idx * channels * bytes_per_sample) };
    let read_ch = |ch: usize| -> f32 {
        let p = unsafe { base.add(ch * bytes_per_sample) };
        if is_float && bits == 32 {
            let mut b = [0u8; 4];
            unsafe { ptr::copy_nonoverlapping(p, b.as_mut_ptr(), 4) };
            f32::from_le_bytes(b)
        } else if !is_float && bits == 16 {
            let mut b = [0u8; 2];
            unsafe { ptr::copy_nonoverlapping(p, b.as_mut_ptr(), 2) };
            i16::from_le_bytes(b) as f32 / 32768.0
        } else if !is_float && bits == 24 {
            let b0 = unsafe { *p } as i32;
            let b1 = unsafe { *p.add(1) } as i32;
            let b2 = unsafe { *p.add(2) } as i32;
            let v = ((b2 << 24) | (b1 << 16) | (b0 << 8)) >> 8;
            v as f32 / 8_388_608.0
        } else if !is_float && bits == 32 {
            let mut b = [0u8; 4];
            unsafe { ptr::copy_nonoverlapping(p, b.as_mut_ptr(), 4) };
            i32::from_le_bytes(b) as f32 / 2_147_483_648.0
        } else {
            0.0
        }
    };
    if channels == 1 {
        let m = read_ch(0);
        [m, m]
    } else {
        [read_ch(0), read_ch(1)]
    }
}

#[inline]
fn push_out_sample(out: &mut Vec<i16>, pair: [f32; 2], out_ch: usize) {
    let to_i16 = |v: f32| -> i16 { (v.clamp(-1.0, 1.0) * 32767.0) as i16 };
    if out_ch == 1 {
        out.push(to_i16((pair[0] + pair[1]) * 0.5));
    } else {
        out.push(to_i16(pair[0]));
        out.push(to_i16(pair[1]));
    }
}
