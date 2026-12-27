#![allow(dead_code)]
//! 执行动作：Ping、SSH、RDP、TCP 端口探测、端口反查、打开文件/定位、打开 URL、复制文本。

use std::net::{TcpStream, ToSocketAddrs};
use std::process::Command;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HWND};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::config::{InputConfig, data_dir};
use super::rules::ActionKind;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn has_wt() -> bool {
    static HAS_WT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HAS_WT.get_or_init(|| {
        Command::new("where")
            .arg("wt.exe")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    })
}

fn launch_in_terminal(cmd_line: &str, cfg: &InputConfig) {
    let term = cfg.terminal.trim();
    if !term.is_empty() {
        let _ = Command::new(term).args(["cmd", "/k", cmd_line]).spawn();
        return;
    }
    if has_wt() {
        let _ = Command::new("wt.exe")
            .args(["cmd", "/k", cmd_line])
            .spawn();
    } else {
        let _ = Command::new("cmd.exe")
            .args(["/c", "start", "cmd", "/k", cmd_line])
            .spawn();
    }
}

pub fn shell_open(target: &str) {
    let op = wide("open");
    let file = wide(target);
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

pub fn copy_to_clipboard(hwnd: HWND, text: &str) {
    let utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = utf16.len() * 2;
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if !hmem.is_null() {
            let ptr = GlobalLock(hmem) as *mut u16;
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(utf16.as_ptr(), ptr, utf16.len());
                GlobalUnlock(hmem);
                // CF_UNICODETEXT = 13
                if SetClipboardData(13, hmem as HANDLE).is_null() {
                    GlobalFree(hmem);
                }
            } else {
                GlobalFree(hmem);
            }
        }
        CloseClipboard();
    }
}

/// 复制文件对象本身到剪贴板（CF_HDROP），可直接粘贴到资源管理器/聊天软件。
pub fn copy_file_to_clipboard(hwnd: HWND, path: &str) -> bool {
    #[repr(C)]
    struct DropFiles {
        p_files: u32,
        pt_x: i32,
        pt_y: i32,
        f_nc: i32,
        f_wide: i32,
    }

    let norm = path.replace('/', "\\");
    // UTF-16 路径 + 双 \0 结尾
    let mut utf16: Vec<u16> = norm.encode_utf16().collect();
    utf16.push(0);
    utf16.push(0);

    let hdr_bytes = std::mem::size_of::<DropFiles>();
    let total_bytes = hdr_bytes + utf16.len() * 2;
    let hdr = DropFiles {
        p_files: hdr_bytes as u32,
        pt_x: 0,
        pt_y: 0,
        f_nc: 0,
        f_wide: 1,
    };

    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return false;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, total_bytes);
        let mut ok = false;
        if !hmem.is_null() {
            let ptr = GlobalLock(hmem) as *mut u8;
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(
                    &hdr as *const DropFiles as *const u8,
                    ptr,
                    hdr_bytes,
                );
                std::ptr::copy_nonoverlapping(
                    utf16.as_ptr() as *const u8,
                    ptr.add(hdr_bytes),
                    utf16.len() * 2,
                );
                GlobalUnlock(hmem);
                // CF_HDROP = 15
                if !SetClipboardData(15, hmem as HANDLE).is_null() {
                    ok = true;
                } else {
                    GlobalFree(hmem);
                }
            } else {
                GlobalFree(hmem);
            }
        }
        CloseClipboard();
        ok
    }
}

#[cfg(windows)]
mod native_menu {
    use std::cell::RefCell;

    use windows::Win32::Foundation::{HWND as WHWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        CMF_EXPLORE, CMF_NORMAL, CMINVOKECOMMANDINFO, IContextMenu, IContextMenu2, IContextMenu3,
        IShellFolder, SHBindToParent, SHParseDisplayName,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreatePopupMenu, DestroyMenu, PostMessageW, SW_SHOWNORMAL, SetForegroundWindow,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, WM_NULL,
    };
    use windows::core::{Interface, PCSTR, PCWSTR};

    thread_local! {
        static ACTIVE_CM2: RefCell<Option<IContextMenu2>> = const { RefCell::new(None) };
        static ACTIVE_CM3: RefCell<Option<IContextMenu3>> = const { RefCell::new(None) };
    }

    /// 供 WndProc 转发 WM_INITMENUPOPUP / WM_DRAWITEM / WM_MEASUREITEM / WM_MENUCHAR。
    pub fn handle_msg(msg: u32, wparam: usize, lparam: isize) -> Option<isize> {
        let mut handled: Option<isize> = None;
        ACTIVE_CM3.with(|cell| {
            if let Ok(g) = cell.try_borrow() {
                if let Some(ref cm3) = *g {
                    let mut lres = LRESULT(0);
                    unsafe {
                        if cm3
                            .HandleMenuMsg2(msg, WPARAM(wparam), LPARAM(lparam), Some(&mut lres))
                            .is_ok()
                        {
                            handled = Some(lres.0);
                        }
                    }
                }
            }
        });
        if handled.is_some() {
            return handled;
        }
        ACTIVE_CM2.with(|cell| {
            if let Ok(g) = cell.try_borrow() {
                if let Some(ref cm2) = *g {
                    unsafe {
                        if cm2
                            .HandleMenuMsg(msg, WPARAM(wparam), LPARAM(lparam))
                            .is_ok()
                        {
                            handled = Some(0);
                        }
                    }
                }
            }
        });
        handled
    }

    pub fn show(hwnd_raw: *mut core::ffi::c_void, path: &str, screen_x: i32, screen_y: i32) -> bool {
        let norm = path.replace('/', "\\");
        let wpath: Vec<u16> = norm.encode_utf16().chain(std::iter::once(0)).collect();
        let hwnd = WHWND(hwnd_raw);

        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            if SHParseDisplayName(PCWSTR(wpath.as_ptr()), None, &mut pidl, 0, None).is_err()
                || pidl.is_null()
            {
                return false;
            }

            let mut child_pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            let folder_res: windows::core::Result<IShellFolder> =
                SHBindToParent(pidl, Some(&mut child_pidl));
            let Ok(folder) = folder_res else {
                CoTaskMemFree(Some(pidl as *const _));
                return false;
            };
            if child_pidl.is_null() {
                CoTaskMemFree(Some(pidl as *const _));
                return false;
            }

            let items = [child_pidl as *const ITEMIDLIST];
            let cm_res: windows::core::Result<IContextMenu> =
                folder.GetUIObjectOf(hwnd, &items, None);
            let Ok(cm) = cm_res else {
                CoTaskMemFree(Some(pidl as *const _));
                return false;
            };

            let Ok(hmenu) = CreatePopupMenu() else {
                CoTaskMemFree(Some(pidl as *const _));
                return false;
            };

            let q_flags = CMF_NORMAL | CMF_EXPLORE;
            let hr = cm.QueryContextMenu(hmenu, 0, 1, 0x7FFF, q_flags);
            if hr.is_err() {
                let _ = DestroyMenu(hmenu);
                CoTaskMemFree(Some(pidl as *const _));
                return false;
            }

            let cm2 = cm.cast::<IContextMenu2>().ok();
            let cm3 = cm.cast::<IContextMenu3>().ok();
            ACTIVE_CM2.with(|c| *c.borrow_mut() = cm2);
            ACTIVE_CM3.with(|c| *c.borrow_mut() = cm3);

            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenuEx(
                hmenu,
                (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
                screen_x,
                screen_y,
                hwnd,
                None,
            );
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));

            ACTIVE_CM3.with(|c| *c.borrow_mut() = None);
            ACTIVE_CM2.with(|c| *c.borrow_mut() = None);

            let mut invoked = false;
            if cmd.0 > 0 {
                let id_offset = (cmd.0 - 1) as usize;
                let ici = CMINVOKECOMMANDINFO {
                    cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                    fMask: 0,
                    hwnd,
                    lpVerb: PCSTR(id_offset as *const u8),
                    lpParameters: PCSTR::null(),
                    lpDirectory: PCSTR::null(),
                    nShow: SW_SHOWNORMAL.0,
                    dwHotKey: 0,
                    hIcon: Default::default(),
                };
                invoked = cm.InvokeCommand(&ici).is_ok();
            }

            let _ = DestroyMenu(hmenu);
            CoTaskMemFree(Some(pidl as *const _));
            invoked
        }
    }
}

pub fn handle_native_context_menu_msg(msg: u32, wparam: usize, lparam: isize) -> Option<isize> {
    #[cfg(windows)]
    {
        native_menu::handle_msg(msg, wparam, lparam)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn show_native_context_menu(hwnd: HWND, path: &str, screen_x: i32, screen_y: i32) -> bool {
    #[cfg(windows)]
    {
        native_menu::show(hwnd as *mut core::ffi::c_void, path, screen_x, screen_y)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub enum ClipboardImage {
    Encoded(Vec<u8>),
    Dib(Vec<u8>),
}

/// 读取剪贴板中的文件列表（CF_HDROP）。
pub fn read_clipboard_files(hwnd: HWND) -> Vec<String> {
    use windows_sys::Win32::UI::Shell::{DragQueryFileW, HDROP};
    const CF_HDROP: u32 = 15;
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        let handle = GetClipboardData(CF_HDROP);
        if !handle.is_null() {
            let hdrop = handle as HDROP;
            let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, std::ptr::null_mut(), 0);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, std::ptr::null_mut(), 0) as usize;
                if len == 0 {
                    continue;
                }
                let mut buf = vec![0u16; len + 1];
                DragQueryFileW(hdrop, i, buf.as_mut_ptr(), buf.len() as u32);
                buf.truncate(len);
                out.push(String::from_utf16_lossy(&buf));
            }
        }
        CloseClipboard();
        out
    }
}

/// 读取剪贴板中的图片数据（优先 PNG 格式，其次 CF_DIBV5 / CF_DIB），全程内存读取不落盘。
pub fn read_clipboard_image(hwnd: HWND) -> Option<ClipboardImage> {
    use windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW;
    use windows_sys::Win32::System::Memory::GlobalSize;
    const CF_DIB: u32 = 8;
    const CF_DIBV5: u32 = 17;
    const MAX_IMG_BYTES: usize = 32 * 1024 * 1024;

    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return None;
        }
        let png_fmt = RegisterClipboardFormatW(wide("PNG").as_ptr());
        let candidates = [(png_fmt, true), (CF_DIBV5, false), (CF_DIB, false)];
        let mut out = None;
        for (fmt, is_encoded) in candidates {
            if fmt == 0 {
                continue;
            }
            let handle = GetClipboardData(fmt);
            if handle.is_null() {
                continue;
            }
            let size = GlobalSize(handle);
            if size == 0 || size > MAX_IMG_BYTES {
                continue;
            }
            let ptr = GlobalLock(handle) as *const u8;
            if !ptr.is_null() {
                let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
                GlobalUnlock(handle);
                out = Some(if is_encoded {
                    ClipboardImage::Encoded(bytes)
                } else {
                    ClipboardImage::Dib(bytes)
                });
                break;
            }
        }
        CloseClipboard();
        out
    }
}

pub fn read_clipboard_text(hwnd: HWND) -> Option<String> {
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return None;
        }
        let handle = GetClipboardData(13); // CF_UNICODETEXT
        let out = if !handle.is_null() {
            let ptr = GlobalLock(handle) as *const u16;
            if !ptr.is_null() {
                let mut len = 0usize;
                while *ptr.add(len) != 0 && len < 2048 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                let s = String::from_utf16_lossy(slice);
                GlobalUnlock(handle);
                Some(s.replace(['\r', '\n'], " ").trim().to_string())
            } else {
                None
            }
        } else {
            None
        };
        CloseClipboard();
        out.filter(|s| !s.is_empty())
    }
}

/// 快速 TCP 端口探测（用于输入框右侧/下拉列表内联延迟反馈）。
pub fn tcp_probe(host: &str, port: u16, timeout_ms: u64) -> Result<u64, ()> {
    let start = Instant::now();
    let addr = format!("{host}:{port}")
        .to_socket_addrs()
        .map_err(|_| ())?
        .next()
        .ok_or(())?;
    TcpStream::connect_timeout(&addr, Duration::from_millis(timeout_ms)).map_err(|_| ())?;
    Ok(start.elapsed().as_millis() as u64)
}

fn resolve_putty_exe(raw: &str) -> Option<std::path::PathBuf> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let p = std::path::PathBuf::from(s);
    if p.is_file() {
        return Some(p);
    }
    if p.is_dir() {
        let exe = p.join("putty.exe");
        if exe.is_file() {
            return Some(exe);
        }
    }
    None
}

pub fn execute_action(action: &ActionKind, cfg: &InputConfig, hwnd: HWND) -> Option<String> {
    match action {
        ActionKind::Ping { host } => {
            launch_in_terminal(&format!("ping -t {host}"), cfg);
            None
        }
        ActionKind::Ssh { user, host, port } => {
            let target = match user {
                Some(u) if !u.is_empty() => format!("{u}@{host}"),
                _ => host.clone(),
            };
            if let Some(putty_exe) = resolve_putty_exe(&cfg.putty_path) {
                let mut cmd = Command::new(putty_exe);
                cmd.arg("-ssh");
                if let Some(p) = port {
                    cmd.arg("-P").arg(p.to_string());
                }
                cmd.arg(target);
                let _ = cmd.spawn();
                return None;
            }
            let cmd = match port {
                Some(p) => format!("ssh -p {p} {target}"),
                None => format!("ssh {target}"),
            };
            launch_in_terminal(&cmd, cfg);
            None
        }
        ActionKind::Rdp { host, port } => {
            let addr = match port {
                Some(p) => format!("{host}:{p}"),
                None => host.clone(),
            };
            let _ = Command::new("mstsc").arg(format!("/v:{addr}")).spawn();
            None
        }
        ActionKind::TcpProbe { host, port } => match tcp_probe(host, *port, 1200) {
            Ok(ms) => Some(format!("{host}:{port} 可达 · {ms}ms")),
            Err(_) => Some(format!("{host}:{port} 不可达 / 超时")),
        },
        ActionKind::PortLookup { port } => {
            let ps = format!(
                "powershell -NoExit -Command \"$c = Get-NetTCPConnection -LocalPort {port} -ErrorAction SilentlyContinue; if ($c) {{ $c | Select-Object LocalAddress,LocalPort,State,OwningProcess,@{{n='Process';e={{(Get-Process -Id $_.OwningProcess -EA SilentlyContinue).ProcessName}}}} | Format-Table -AutoSize }} else {{ Write-Host '未找到占用端口 {port} 的进程' }}\""
            );
            launch_in_terminal(&ps, cfg);
            None
        }
        ActionKind::Exec { command } => {
            launch_in_terminal(command, cfg);
            None
        }
        ActionKind::Url { url } => {
            shell_open(url);
            None
        }
        ActionKind::Copy { text } => {
            copy_to_clipboard(hwnd, text);
            Some(format!("已复制: {text}"))
        }
        ActionKind::CopyFile { path } => {
            copy_file_to_clipboard(hwnd, path);
            None
        }
        ActionKind::ShowQr { text } => {
            super::tools::show_qr_popup(text.clone());
            None
        }
        ActionKind::OpenFile { path } => {
            shell_open(path);
            None
        }
        ActionKind::RevealFile { path } => {
            let _ = Command::new("explorer.exe")
                .arg(format!("/select,{path}"))
                .spawn();
            None
        }
        ActionKind::OpenConfig => {
            let dir = data_dir();
            shell_open(&dir.to_string_lossy());
            None
        }
        ActionKind::RebuildIndex => None,
    }
}
