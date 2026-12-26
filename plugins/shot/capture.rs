//! GDI 抓屏、剪贴板位图写入、WIC PNG 编码、滚轮输入与顶层窗口吸附枚举。

use std::path::{Path, PathBuf};
use std::ptr;

use windows::Win32::Foundation::{
    GENERIC_WRITE, GlobalFree, HANDLE, HWND, LPARAM, RECT, RPC_E_CHANGED_MODE,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_ContainerFormatPng,
    GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory,
    WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::StructuredStorage::{IPropertyBag2, PROPBAG2};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Controls::Dialogs::{
    GetSaveFileNameW, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetWindowLongW, GetWindowRect, IsIconic, IsWindowVisible,
    SetCursorPos, WS_EX_TOOLWINDOW,
};
use windows::core::BOOL;

use super::config::SaveFormat;
use super::ui::{Rect, pcwstr, wide};

/// 将指定屏幕物理像素矩形抓取为 top-down BGRA 字节流。
pub fn capture_rect(rect: Rect) -> Option<Vec<u8>> {
    if rect.w <= 0 || rect.h <= 0 {
        return None;
    }
    let w = rect.w as u32;
    let h = rect.h as u32;
    unsafe {
        let screen = GetDC(None);
        if screen.0.is_null() {
            return None;
        }
        let mem = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            bmiColors: [Default::default(); 1],
        };
        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let bmp = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok();
        let mut out = None;
        if let Some(bmp) = bmp {
            let old = SelectObject(mem, HGDIOBJ(bmp.0));
            let ok = BitBlt(
                mem,
                0,
                0,
                w as i32,
                h as i32,
                Some(screen),
                rect.x,
                rect.y,
                SRCCOPY | CAPTUREBLT,
            );
            if ok.is_ok() && !bits.is_null() {
                let len = (w as usize) * (h as usize) * 4;
                let mut pixels = vec![0u8; len];
                ptr::copy_nonoverlapping(bits.cast::<u8>(), pixels.as_mut_ptr(), len);
                for px in pixels.chunks_exact_mut(4) {
                    px[3] = 255;
                }
                out = Some(pixels);
            }
            SelectObject(mem, old);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
        }
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        out
    }
}

/// 从覆盖 `full` 的 top-down BGRA 缓冲区裁剪出 `r`。
pub fn crop_bgra(src: &[u8], full: Rect, r: Rect) -> Option<Vec<u8>> {
    if full.w <= 0 || full.h <= 0 {
        return None;
    }
    let fw = full.w as u32;
    let x0 = (r.x - full.x).max(0) as u32;
    let y0 = (r.y - full.y).max(0) as u32;
    let x1 = (r.x + r.w - full.x).min(full.w).max(0) as u32;
    let y1 = (r.y + r.h - full.y).min(full.h).max(0) as u32;
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let w = x1 - x0;
    let h = y1 - y0;
    let row_bytes = (w as usize) * 4;
    let f_stride = (fw as usize) * 4;
    let mut out = vec![0u8; (h as usize) * row_bytes];
    for y in 0..h as usize {
        let s = (y0 as usize + y) * f_stride + (x0 as usize) * 4;
        let d = y * row_bytes;
        out[d..d + row_bytes].copy_from_slice(&src[s..s + row_bytes]);
    }
    Some(out)
}

/// 将 top-down BGRA 像素以 CF_DIB (bottom-up 32bpp) 写入剪贴板（带短暂重试）。
pub fn copy_bgra_to_clipboard(pixels: &[u8], w: u32, h: u32) -> bool {
    if w == 0 || h == 0 || pixels.len() < (w as usize) * (h as usize) * 4 {
        return false;
    }
    let row_bytes = (w as usize) * 4;
    let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
    let Some(img_bytes) = row_bytes.checked_mul(h as usize) else {
        return false;
    };
    let Some(dib_size) = header_size.checked_add(img_bytes) else {
        return false;
    };
    unsafe {
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, dib_size) else {
            return false;
        };
        let raw = GlobalLock(hmem);
        if raw.is_null() {
            let _ = GlobalFree(Some(hmem));
            return false;
        }
        let dst_ptr = raw.cast::<u8>();
        let header = BITMAPINFOHEADER {
            biSize: header_size as u32,
            biWidth: w as i32,
            biHeight: h as i32, // positive = bottom-up DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: img_bytes as u32,
            ..Default::default()
        };
        ptr::copy_nonoverlapping(&header as *const _ as *const u8, dst_ptr, header_size);
        let dst = dst_ptr.add(header_size);
        for y in 0..h as usize {
            let s = (h as usize - 1 - y) * row_bytes;
            ptr::copy_nonoverlapping(pixels.as_ptr().add(s), dst.add(y * row_bytes), row_bytes);
        }
        let _ = GlobalUnlock(hmem);

        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        if !opened {
            let _ = GlobalFree(Some(hmem));
            return false;
        }
        let ok = EmptyClipboard().is_ok() && SetClipboardData(8, Some(HANDLE(hmem.0))).is_ok();
        let _ = CloseClipboard();
        if !ok {
            let _ = GlobalFree(Some(hmem));
        }
        ok
    }
}

/// 根据目标文件扩展名选择实际编码格式（避免用户在另存为切换扩展名后格式与内容不符）。
pub fn format_for_path(path: &Path, fallback: SaveFormat) -> SaveFormat {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg") | Some("jpeg") => {
            if fallback.jpeg_quality().is_some() {
                fallback
            } else {
                SaveFormat::Jpg92
            }
        }
        Some("png") => SaveFormat::Png,
        _ => fallback,
    }
}

/// 通过 WIC 直接把 top-down BGRA 切片编码为 PNG 或 JPG（支持质量控制，零新依赖）。
pub fn save_image(
    path: &Path,
    pixels: &[u8],
    w: u32,
    h: u32,
    format: SaveFormat,
) -> Result<(), String> {
    if w == 0 || h == 0 || pixels.len() < (w as usize) * (h as usize) * 4 {
        return Err("无效图像数据".into());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
    }
    let wpath = wide(&path.to_string_lossy());
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if hr.is_err() && hr != RPC_E_CHANGED_MODE {
            return Err(format!("CoInitializeEx 失败: {hr:?}"));
        }
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WIC factory 失败: {e}"))?;
        let stream = factory.CreateStream().map_err(|e| format!("WIC stream 失败: {e}"))?;
        stream
            .InitializeFromFilename(pcwstr(&wpath), GENERIC_WRITE.0)
            .map_err(|e| format!("打开输出文件失败: {e}"))?;

        let container = match format.jpeg_quality() {
            Some(_) => &GUID_ContainerFormatJpeg,
            None => &GUID_ContainerFormatPng,
        };
        let encoder = factory
            .CreateEncoder(container, ptr::null())
            .map_err(|e| format!("WIC encoder 失败: {e}"))?;
        encoder
            .Initialize(&stream, WICBitmapEncoderNoCache)
            .map_err(|e| format!("WIC encoder 初始化失败: {e}"))?;
        let mut frame = None;
        let mut opts: Option<IPropertyBag2> = None;
        encoder
            .CreateNewFrame(&mut frame, &mut opts)
            .map_err(|e| format!("WIC 创建帧失败: {e}"))?;
        let frame = frame.ok_or("WIC frame 为空")?;

        if let (Some(quality), Some(bag)) = (format.jpeg_quality(), opts.as_ref()) {
            let mut prop_name = wide("ImageQuality");
            let pb = PROPBAG2 {
                pstrName: windows::core::PWSTR(prop_name.as_mut_ptr()),
                ..Default::default()
            };
            let var = VARIANT::from(quality);
            let _ = bag.Write(1, &pb, &var);
        }

        frame
            .Initialize(opts.as_ref())
            .map_err(|e| format!("WIC frame 初始化失败: {e}"))?;
        frame.SetSize(w, h).map_err(|e| format!("WIC SetSize 失败: {e}"))?;

        if format.jpeg_quality().is_some() {
            let mut fmt = GUID_WICPixelFormat24bppBGR;
            frame
                .SetPixelFormat(&mut fmt)
                .map_err(|e| format!("WIC SetPixelFormat 失败: {e}"))?;
            // WIC JPEG 编码器通用支持 24bpp BGR；按 256 行分块转换写入，避免长图双倍峰值内存
            let src_row = (w as usize) * 4;
            let dst_row = ((w as usize) * 3 + 3) & !3;
            const STRIP_ROWS: usize = 256;
            let h_us = h as usize;
            let mut bgr = vec![0u8; dst_row * STRIP_ROWS.min(h_us)];
            let mut y0 = 0usize;
            while y0 < h_us {
                let chunk = STRIP_ROWS.min(h_us - y0);
                for dy in 0..chunk {
                    let y = y0 + dy;
                    let srow = &pixels[y * src_row..(y + 1) * src_row];
                    let drow = &mut bgr[dy * dst_row..dy * dst_row + (w as usize) * 3];
                    for x in 0..w as usize {
                        drow[x * 3] = srow[x * 4];
                        drow[x * 3 + 1] = srow[x * 4 + 1];
                        drow[x * 3 + 2] = srow[x * 4 + 2];
                    }
                }
                frame
                    .WritePixels(chunk as u32, dst_row as u32, &bgr[..chunk * dst_row])
                    .map_err(|e| format!("WIC 写入像素失败: {e}"))?;
                y0 += chunk;
            }
        } else {
            let mut fmt = GUID_WICPixelFormat32bppBGRA;
            frame
                .SetPixelFormat(&mut fmt)
                .map_err(|e| format!("WIC SetPixelFormat 失败: {e}"))?;
            frame
                .WritePixels(h, w * 4, pixels)
                .map_err(|e| format!("WIC 写入像素失败: {e}"))?;
        }

        frame.Commit().map_err(|e| format!("WIC frame Commit 失败: {e}"))?;
        encoder.Commit().map_err(|e| format!("WIC encoder Commit 失败: {e}"))?;
        Ok(())
    }
}

/// 生成带时间戳的保存文件名（不带目录）。
pub fn default_filename(scroll: bool, format: SaveFormat) -> String {
    let st = unsafe { GetLocalTime() };
    let prefix = if scroll { "QuickShot_Long" } else { "QuickShot" };
    format!(
        "{prefix}_{:04}{:02}{:02}_{:02}{:02}{:02}.{}",
        st.wYear,
        st.wMonth,
        st.wDay,
        st.wHour,
        st.wMinute,
        st.wSecond,
        format.ext()
    )
}

/// 生成带时间戳的保存路径（不覆盖已有文件）。
pub fn next_save_path(dir: &Path, scroll: bool, format: SaveFormat) -> PathBuf {
    let st = unsafe { GetLocalTime() };
    let prefix = if scroll { "QuickShot_Long" } else { "QuickShot" };
    let stem = format!(
        "{prefix}_{:04}{:02}{:02}_{:02}{:02}{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    );
    let ext = format.ext();
    for i in 0..100 {
        let name = if i == 0 {
            format!("{stem}.{ext}")
        } else {
            format!("{stem}_{i}.{ext}")
        };
        let path = dir.join(name);
        if !path.exists() {
            return path;
        }
    }
    dir.join(format!("{stem}_{}.{ext}", super::ui::now_ms()))
}

/// 弹出系统「另存为」对话框，返回用户选择的完整路径。
pub fn pick_save_as_path(
    owner: HWND,
    initial_dir: &Path,
    scroll: bool,
    format: SaveFormat,
) -> Option<PathBuf> {
    let mut buf = vec![0u16; 1024];
    let fname = default_filename(scroll, format);
    let fname_w: Vec<u16> = fname.encode_utf16().collect();
    let n = fname_w.len().min(buf.len() - 1);
    buf[..n].copy_from_slice(&fname_w[..n]);

    let init_dir_w = wide(&initial_dir.to_string_lossy());
    let (filter_str, def_ext_str) = match format {
        SaveFormat::Png => ("PNG 图像 (*.png)\0*.png\0JPEG 图像 (*.jpg)\0*.jpg\0\0", "png"),
        _ => ("JPEG 图像 (*.jpg)\0*.jpg\0PNG 图像 (*.png)\0*.png\0\0", "jpg"),
    };
    let filter_w: Vec<u16> = filter_str.encode_utf16().collect();
    let def_ext_w = wide(def_ext_str);
    let title_w = wide("另存为");

    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: windows::core::PCWSTR(filter_w.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: windows::core::PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrInitialDir: pcwstr(&init_dir_w),
        lpstrTitle: pcwstr(&title_w),
        lpstrDefExt: pcwstr(&def_ext_w),
        Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };

    let ok = unsafe { GetSaveFileNameW(&mut ofn).as_bool() };
    if !ok {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..end]);
    let path = PathBuf::from(s);
    if path.as_os_str().is_empty() { None } else { Some(path) }
}

/// 将光标放到选区内部安全位置（远离滚动条和边框），以便远程桌面/浏览器准确接收滚轮。
pub fn place_cursor_for_scroll(region: Rect, current: (i32, i32)) {
    let safe_x_min = region.x + 12;
    let safe_x_max = (region.x + region.w - 40).max(safe_x_min);
    let safe_y_min = region.y + 40;
    let safe_y_max = (region.y + region.h - 40).max(safe_y_min);
    let inside = current.0 >= safe_x_min
        && current.0 <= safe_x_max
        && current.1 >= safe_y_min
        && current.1 <= safe_y_max;
    if !inside {
        let tx = region.x + (region.w.saturating_sub(24) / 2);
        let ty = region.y + region.h / 2;
        unsafe {
            let _ = SetCursorPos(tx, ty);
        }
    }
}

/// 通过 `SendInput` 向当前光标所在窗口发送垂直滚轮事件。`notches < 0` 向下滚。
pub fn send_wheel(notches: i32) {
    let delta = notches.saturating_mul(120);
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: delta as u32,
                dwFlags: MOUSEEVENTF_WHEEL,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe {
        let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}

/// 获取指定物理点所在显示器的真实 DPI（用于高分屏缩放文字与组件）。
pub fn monitor_dpi(x: i32, y: i32) -> u32 {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForSystem, MDT_EFFECTIVE_DPI};
    unsafe {
        let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut dx = 96u32;
        let mut dy = 96u32;
        if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx >= 96 {
            return dx;
        }
        GetDpiForSystem().max(96)
    }
}

/// 将选区中心点下的目标窗口前置激活（避开自身窗口），确保滚轮事件能准确送达。
pub fn activate_target_window(region: Rect, ignore: &[HWND]) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, SetForegroundWindow, WindowFromPoint};
    let pt = POINT { x: region.x + region.w / 2, y: region.y + region.h / 2 };
    unsafe {
        let hit = WindowFromPoint(pt);
        if hit.0.is_null() {
            return;
        }
        let root = GetAncestor(hit, GA_ROOT);
        let target = if !root.0.is_null() { root } else { hit };
        let t_raw = target.0 as isize;
        if ignore.iter().any(|h| h.0 as isize == t_raw) {
            return;
        }
        let _ = SetForegroundWindow(target);
    }
}

/// 检测选区中心点目标窗口是否运行在管理员权限下而当前进程未提权（UIPI 会拦截非提权 SendInput）。
/// 仅做只读检测用于提示用户并自动切换为手动滚动，不试图绕过任何权限控制。
pub fn target_needs_elevation(region: Rect) -> bool {
    use windows::Win32::Foundation::{CloseHandle, POINT};
    use windows::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, WindowFromPoint};

    unsafe fn is_process_elevated(proc_handle: HANDLE) -> Option<bool> {
        let mut token = HANDLE::default();
        if unsafe { OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token) }.is_err() {
            return None;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                Some(&mut elev as *mut _ as *mut _),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret_len,
            )
            .is_ok()
        };
        unsafe {
            let _ = CloseHandle(token);
        }
        ok.then_some(elev.TokenIsElevated != 0)
    }

    let pt = POINT { x: region.x + region.w / 2, y: region.y + region.h / 2 };
    unsafe {
        let self_elevated = is_process_elevated(GetCurrentProcess()).unwrap_or(false);
        if self_elevated {
            return false;
        }
        let hit = WindowFromPoint(pt);
        if hit.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hit, Some(&mut pid));
        if pid == 0 {
            return false;
        }
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(hproc) => {
                let target_elevated = is_process_elevated(hproc).unwrap_or(true);
                let _ = CloseHandle(hproc);
                target_elevated
            }
            // 无权查询高完整性进程本身即说明对方权限高于当前进程
            Err(_) => true,
        }
    }
}

struct EnumCtx {
    monitor: Rect,
    ignore: Vec<isize>,
    rects: Vec<Rect>,
}

/// 枚举当前显示器上按 Z 序排列的可见顶层窗口边界（供悬停自动吸附）。
pub fn enum_snap_rects(monitor: Rect, ignore: &[HWND]) -> Vec<Rect> {
    let mut ctx = EnumCtx {
        monitor,
        ignore: ignore.iter().map(|h| h.0 as isize).collect(),
        rects: Vec::with_capacity(48),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.rects
}

unsafe extern "system" fn enum_cb(hwnd: HWND, lp: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lp.0 as *mut EnumCtx) };
    let h_raw = hwnd.0 as isize;
    if ctx.ignore.contains(&h_raw) {
        return BOOL(1);
    }
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex & WS_EX_TOOLWINDOW.0) != 0 {
            return BOOL(1);
        }
        let mut cloaked: u32 = 0;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut _,
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return BOOL(1);
        }
        let mut rc = RECT::default();
        let got = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut _ as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok();
        if !got && GetWindowRect(hwnd, &mut rc).is_err() {
            return BOOL(1);
        }
        let x0 = rc.left.max(ctx.monitor.x);
        let y0 = rc.top.max(ctx.monitor.y);
        let x1 = rc.right.min(ctx.monitor.x + ctx.monitor.w);
        let y1 = rc.bottom.min(ctx.monitor.y + ctx.monitor.h);
        let w = x1 - x0;
        let h = y1 - y0;
        if w >= 24 && h >= 24 {
            ctx.rects.push(Rect::new(x0, y0, w, h));
        }
    }
    BOOL(1)
}

/// 在 top-down 不透明 BGRA 像素缓冲区中识别所有二维码（全程内存运算，支持同时识别多个）。
pub fn decode_qr_bgra(pixels: &[u8], w: u32, h: u32) -> Vec<String> {
    let w_us = w as usize;
    let h_us = h as usize;
    if w_us == 0 || h_us == 0 || pixels.len() < w_us * h_us * 4 {
        return Vec::new();
    }
    let mut gray = Vec::with_capacity(w_us * h_us);
    for px in pixels.chunks_exact(4).take(w_us * h_us) {
        let luma = ((77 * px[2] as u32 + 150 * px[1] as u32 + 29 * px[0] as u32) >> 8) as u8;
        gray.push(luma);
    }
    let mut img = rqrr::PreparedImage::prepare_from_greyscale(w_us, h_us, |x, y| gray[y * w_us + x]);
    let mut results = Vec::new();
    for grid in img.detect_grids() {
        if let Ok((_meta, content)) = grid.decode()
            && !content.is_empty()
        {
            results.push(content);
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_for_path_matches_extension() {
        assert_eq!(format_for_path(Path::new("a.jpg"), SaveFormat::Png), SaveFormat::Jpg92);
        assert_eq!(format_for_path(Path::new("a.JPEG"), SaveFormat::Jpg80), SaveFormat::Jpg80);
        assert_eq!(format_for_path(Path::new("a.png"), SaveFormat::Jpg85), SaveFormat::Png);
        assert_eq!(format_for_path(Path::new("a.bin"), SaveFormat::Jpg75), SaveFormat::Jpg75);
    }
}
