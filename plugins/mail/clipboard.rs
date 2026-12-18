//! Windows 剪贴板写入（带短重试，避免其他进程短暂占用剪贴板导致复制失败）。

use std::thread;
use std::time::Duration;

use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
};
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

pub fn copy_text_with_retry(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    for attempt in 0..5 {
        unsafe {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                let h = GlobalAlloc(GMEM_MOVEABLE, byte_len);
                if h.is_null() {
                    CloseClipboard();
                    return false;
                }
                let ptr = GlobalLock(h) as *mut u16;
                if ptr.is_null() {
                    CloseClipboard();
                    return false;
                }
                std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                GlobalUnlock(h);

                EmptyClipboard();
                let ok = !SetClipboardData(CF_UNICODETEXT as u32, h).is_null();
                CloseClipboard();
                return ok;
            }
        }
        if attempt < 4 {
            thread::sleep(Duration::from_millis(20));
        }
    }
    false
}
