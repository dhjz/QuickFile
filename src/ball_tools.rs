//! 悬浮球拖入文件实用工具（纯 Rust + 系统自带 Win32 API，零额外依赖）。
//!
//! - MD5（RFC 1321，移植自 OneInput）
//! - 占用进程查询（rstrtmgr.dll Restart Manager API）与结束进程
//! - 程序端口查询（CreateToolhelp32Snapshot + GetExtendedTcpTable / GetExtendedUdpTable）
//! - 图片二维码识别（仅 `plugin-shot` 特性下启用，复用 windows WIC + rqrr）

use std::fs::File;
use std::io::Read;
use std::path::Path;

#[cfg(all(windows, feature = "plugin-shot"))]
pub fn is_image_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" | "tif" | "tiff" | "ico"
    )
}

pub fn is_exe_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
}

// ── 1. MD5 (RFC 1321, 纯 Rust 零依赖) ───────────────────────────────────────

pub fn md5_file(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let mut h = Md5::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize_hex())
}

struct Md5 {
    state: [u32; 4],
    count: u64,
    buf: [u8; 64],
    buf_len: usize,
}

impl Md5 {
    fn new() -> Self {
        Self {
            state: [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476],
            count: 0,
            buf: [0; 64],
            buf_len: 0,
        }
    }

    fn update(&mut self, mut input: &[u8]) {
        self.count += (input.len() as u64) * 8;
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            if input.len() < need {
                self.buf[self.buf_len..self.buf_len + input.len()].copy_from_slice(input);
                self.buf_len += input.len();
                return;
            }
            self.buf[self.buf_len..64].copy_from_slice(&input[..need]);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
            input = &input[need..];
        }
        while input.len() >= 64 {
            let block: [u8; 64] = input[..64].try_into().unwrap();
            self.compress(&block);
            input = &input[64..];
        }
        if !input.is_empty() {
            self.buf[..input.len()].copy_from_slice(input);
            self.buf_len = input.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bits = self.count;
        let mut pad = [0u8; 64];
        pad[0] = 0x80;
        let pad_len = if self.buf_len < 56 { 56 - self.buf_len } else { 120 - self.buf_len };
        let mut tail = Vec::with_capacity(pad_len + 8);
        tail.extend_from_slice(&pad[..pad_len]);
        tail.extend_from_slice(&bits.to_le_bytes());
        let mut rem = tail.as_slice();
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            self.buf[self.buf_len..64].copy_from_slice(&rem[..need]);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
            rem = &rem[need..];
        }
        while rem.len() >= 64 {
            let block: [u8; 64] = rem[..64].try_into().unwrap();
            self.compress(&block);
            rem = &rem[64..];
        }
        let mut out = String::with_capacity(32);
        for w in self.state {
            for b in w.to_le_bytes() {
                out.push_str(&format!("{b:02x}"));
            }
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        const S: [u32; 64] = [
            7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
            5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
            4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
            6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
        ];
        const K: [u32; 64] = [
            0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
            0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
            0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
            0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
            0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
            0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
            0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
            0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
        ];
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (self.state[0], self.state[1], self.state[2], self.state[3]);
        for i in 0..64 {
            let (f, g) = if i < 16 {
                ((b & c) | ((!b) & d), i)
            } else if i < 32 {
                ((d & b) | ((!d) & c), (5 * i + 1) % 16)
            } else if i < 48 {
                (b ^ c ^ d, (3 * i + 5) % 16)
            } else {
                (c ^ (b | (!d)), (7 * i) % 16)
            };
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]).rotate_left(S[i]));
            a = temp;
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
    }
}

// ── 2. 占用进程查询（rstrtmgr.dll Restart Manager API）─────────────────────

#[derive(Debug, Clone)]
pub struct LockInfo {
    pub pid: u32,
    pub name: String,
    pub exe_path: Option<String>,
}

#[cfg(windows)]
fn query_pid_exe_path(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0;
        CloseHandle(h);
        if ok && len > 0 {
            Some(String::from_utf16_lossy(&buf[..len as usize]))
        } else {
            None
        }
    }
}

#[cfg(windows)]
pub fn file_lockers(path: &Path) -> Result<Vec<LockInfo>, String> {
    use windows_sys::Win32::Foundation::FILETIME;

    #[repr(C)]
    struct RmUniqueProcess {
        dw_process_id: u32,
        process_start_time: FILETIME,
    }
    #[repr(C)]
    struct RmProcessInfo {
        process: RmUniqueProcess,
        str_app_name: [u16; 256],
        str_service_short_name: [u16; 64],
        application_type: u32,
        app_status: u32,
        ts_session_id: u32,
        b_restartable: i32,
    }
    type RmStartSessionFn = unsafe extern "system" fn(*mut u32, u32, *mut u16) -> u32;
    type RmRegisterResourcesFn = unsafe extern "system" fn(
        u32, u32, *const *const u16, u32, *const RmUniqueProcess, u32, *const *const u16,
    ) -> u32;
    type RmGetListFn = unsafe extern "system" fn(u32, *mut u32, *mut u32, *mut RmProcessInfo, *mut u32) -> u32;
    type RmEndSessionFn = unsafe extern "system" fn(u32) -> u32;

    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
    let lib = unsafe { LoadLibraryA(b"rstrtmgr.dll\0".as_ptr()) };
    if lib.is_null() {
        return Err("无法加载 rstrtmgr.dll".to_string());
    }
    let (Some(p_start), Some(p_reg), Some(p_list), Some(p_end)) = (
        unsafe { GetProcAddress(lib, b"RmStartSession\0".as_ptr()) },
        unsafe { GetProcAddress(lib, b"RmRegisterResources\0".as_ptr()) },
        unsafe { GetProcAddress(lib, b"RmGetList\0".as_ptr()) },
        unsafe { GetProcAddress(lib, b"RmEndSession\0".as_ptr()) },
    ) else {
        unsafe { FreeLibrary(lib) };
        return Err("rstrtmgr.dll 缺少必需接口".to_string());
    };
    let rm_start: RmStartSessionFn = unsafe { std::mem::transmute(p_start) };
    let rm_reg: RmRegisterResourcesFn = unsafe { std::mem::transmute(p_reg) };
    let rm_list: RmGetListFn = unsafe { std::mem::transmute(p_list) };
    let rm_end: RmEndSessionFn = unsafe { std::mem::transmute(p_end) };

    const ERROR_MORE_DATA: u32 = 234;

    // 目录取其下前 64 个直属文件注册查询（Restart Manager 仅接受文件路径）
    let mut wide_files: Vec<Vec<u16>> = Vec::new();
    if path.is_dir() {
        if let Ok(rd) = std::fs::read_dir(path) {
            for item in rd.flatten().take(64) {
                let p = item.path();
                if p.is_file() {
                    let mut w: Vec<u16> = p.to_string_lossy().encode_utf16().collect();
                    w.push(0);
                    wide_files.push(w);
                }
            }
        }
        if wide_files.is_empty() {
            unsafe { FreeLibrary(lib) };
            return Ok(Vec::new());
        }
    } else {
        let mut w: Vec<u16> = path.to_string_lossy().encode_utf16().collect();
        w.push(0);
        wide_files.push(w);
    }

    let mut session: u32 = 0;
    let mut key = [0u16; 33];
    let rc = unsafe { rm_start(&mut session, 0, key.as_mut_ptr()) };
    if rc != 0 {
        unsafe { FreeLibrary(lib) };
        return Err(format!("RmStartSession 失败 (错误码 {rc})"));
    }

    let ptrs: Vec<*const u16> = wide_files.iter().map(|w| w.as_ptr()).collect();
    let reg_rc = unsafe {
        rm_reg(
            session,
            ptrs.len() as u32,
            ptrs.as_ptr(),
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
        )
    };
    if reg_rc != 0 {
        unsafe {
            rm_end(session);
            FreeLibrary(lib);
        }
        return Err(format!("RmRegisterResources 失败 (错误码 {reg_rc})"));
    }

    let mut needed: u32 = 0;
    let mut count: u32 = 0;
    let mut reasons: u32 = 0;
    let rc = unsafe { rm_list(session, &mut needed, &mut count, std::ptr::null_mut(), &mut reasons) };
    let mut result = Vec::new();
    if rc == ERROR_MORE_DATA && needed > 0 {
        let mut infos: Vec<RmProcessInfo> = Vec::with_capacity(needed as usize);
        count = needed;
        let rc2 = unsafe { rm_list(session, &mut needed, &mut count, infos.as_mut_ptr(), &mut reasons) };
        if rc2 == 0 {
            unsafe { infos.set_len(count as usize) };
            for info in infos {
                let end = info.str_app_name.iter().position(|&c| c == 0).unwrap_or(info.str_app_name.len());
                let name = String::from_utf16_lossy(&info.str_app_name[..end]);
                result.push(LockInfo {
                    pid: info.process.dw_process_id,
                    name: if name.is_empty() { format!("PID {}", info.process.dw_process_id) } else { name },
                    exe_path: query_pid_exe_path(info.process.dw_process_id),
                });
            }
        }
    } else if rc != 0 {
        unsafe {
            rm_end(session);
            FreeLibrary(lib);
        }
        return Err(format!("RmGetList 失败 (错误码 {rc})"));
    }
    unsafe {
        rm_end(session);
        FreeLibrary(lib);
    }
    Ok(result)
}

#[cfg(not(windows))]
pub fn file_lockers(_path: &Path) -> Result<Vec<LockInfo>, String> {
    Ok(Vec::new())
}

#[cfg(windows)]
pub fn kill_pid(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if h.is_null() {
            return false;
        }
        let ok = TerminateProcess(h, 1) != 0;
        CloseHandle(h);
        ok
    }
}

#[cfg(not(windows))]
pub fn kill_pid(_pid: u32) -> bool {
    false
}

// ── 3. 程序端口查询（Toolhelp32 + GetExtendedTcpTable / UdpTable）───────────

#[derive(Debug, Clone)]
pub struct PortEntry {
    pub proto: &'static str,
    pub local: String,
    pub state: &'static str,
    pub pid: u32,
}

#[cfg(windows)]
pub fn exe_ports(exe_path: &Path) -> Result<Vec<PortEntry>, String> {
    use std::collections::HashSet;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> windows_sys::Win32::Foundation::HANDLE;
        fn Process32FirstW(h_snapshot: windows_sys::Win32::Foundation::HANDLE, lppe: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(h_snapshot: windows_sys::Win32::Foundation::HANDLE, lppe: *mut ProcessEntry32W) -> i32;
    }

    let target_norm = exe_path
        .canonicalize()
        .unwrap_or_else(|_| exe_path.to_path_buf())
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_ascii_lowercase();
    let target_name = exe_path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase());

    let mut pids = HashSet::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return Err("无法枚举系统进程".to_string());
        }
        let mut pe: ProcessEntry32W = std::mem::zeroed();
        pe.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
        if Process32FirstW(snap, &mut pe) != 0 {
            loop {
                let end = pe.sz_exe_file.iter().position(|&c| c == 0).unwrap_or(pe.sz_exe_file.len());
                let exe_name = String::from_utf16_lossy(&pe.sz_exe_file[..end]).to_ascii_lowercase();
                if target_name.as_deref() == Some(exe_name.as_str()) {
                    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pe.th32_process_id);
                    let mut matched = false;
                    if !h.is_null() {
                        let mut buf = [0u16; 1024];
                        let mut len = buf.len() as u32;
                        if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0 {
                            let full = String::from_utf16_lossy(&buf[..len as usize]).to_ascii_lowercase();
                            if full == target_norm {
                                matched = true;
                            }
                        }
                        CloseHandle(h);
                    } else {
                        // 权限受限无法读完整路径时按进程名兜底匹配
                        matched = true;
                    }
                    if matched {
                        pids.insert(pe.th32_process_id);
                    }
                }
                if Process32NextW(snap, &mut pe) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }

    if pids.is_empty() {
        return Ok(Vec::new());
    }

    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn GetExtendedTcpTable(
            p_tcp_table: *mut u8,
            pdw_size: *mut u32,
            b_order: i32,
            ul_af: u32,
            table_class: i32,
            reserved: u32,
        ) -> u32;
        fn GetExtendedUdpTable(
            p_udp_table: *mut u8,
            pdw_size: *mut u32,
            b_order: i32,
            ul_af: u32,
            table_class: i32,
            reserved: u32,
        ) -> u32;
    }

    const AF_INET: u32 = 2;
    const TCP_TABLE_OWNER_PID_ALL: i32 = 5;
    const UDP_TABLE_OWNER_PID: i32 = 1;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct TcpRow {
        dw_state: u32,
        dw_local_addr: u32,
        dw_local_port: u32,
        dw_remote_addr: u32,
        dw_remote_port: u32,
        dw_owning_pid: u32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct UdpRow {
        dw_local_addr: u32,
        dw_local_port: u32,
        dw_owning_pid: u32,
    }

    let fmt_addr_port = |addr: u32, port_raw: u32| -> String {
        let b = addr.to_ne_bytes();
        let port = u16::from_be(port_raw as u16);
        format!("{}.{}.{}.{}:{port}", b[0], b[1], b[2], b[3])
    };
    let tcp_state = |s: u32| -> &'static str {
        match s {
            2 => "LISTEN",
            5 => "ESTAB",
            6 => "FIN_WAIT1",
            7 => "FIN_WAIT2",
            8 => "CLOSE_WAIT",
            11 => "TIME_WAIT",
            _ => "OTHER",
        }
    };

    let mut out = Vec::new();
    let mut size: u32 = 0;
    unsafe { GetExtendedTcpTable(std::ptr::null_mut(), &mut size, 1, AF_INET, TCP_TABLE_OWNER_PID_ALL, 0) };
    if size >= 4 {
        let mut buf = vec![0u8; size as usize];
        if unsafe { GetExtendedTcpTable(buf.as_mut_ptr(), &mut size, 1, AF_INET, TCP_TABLE_OWNER_PID_ALL, 0) } == 0 {
            let n = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
            let rs = std::mem::size_of::<TcpRow>();
            for i in 0..n {
                let off = 4 + i * rs;
                if off + rs > buf.len() { break; }
                let row: TcpRow = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off) as *const TcpRow) };
                if pids.contains(&row.dw_owning_pid) && row.dw_state != 1 {
                    out.push(PortEntry {
                        proto: "TCP",
                        local: fmt_addr_port(row.dw_local_addr, row.dw_local_port),
                        state: tcp_state(row.dw_state),
                        pid: row.dw_owning_pid,
                    });
                }
            }
        }
    }

    size = 0;
    unsafe { GetExtendedUdpTable(std::ptr::null_mut(), &mut size, 1, AF_INET, UDP_TABLE_OWNER_PID, 0) };
    if size >= 4 {
        let mut buf = vec![0u8; size as usize];
        if unsafe { GetExtendedUdpTable(buf.as_mut_ptr(), &mut size, 1, AF_INET, UDP_TABLE_OWNER_PID, 0) } == 0 {
            let n = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
            let rs = std::mem::size_of::<UdpRow>();
            for i in 0..n {
                let off = 4 + i * rs;
                if off + rs > buf.len() { break; }
                let row: UdpRow = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off) as *const UdpRow) };
                if pids.contains(&row.dw_owning_pid) {
                    out.push(PortEntry {
                        proto: "UDP",
                        local: fmt_addr_port(row.dw_local_addr, row.dw_local_port),
                        state: "-",
                        pid: row.dw_owning_pid,
                    });
                }
            }
        }
    }

    out.sort_by(|a, b| (a.state != "LISTEN").cmp(&(b.state != "LISTEN")).then_with(|| a.proto.cmp(b.proto)).then_with(|| a.local.cmp(&b.local)));
    Ok(out)
}

#[cfg(not(windows))]
pub fn exe_ports(_exe_path: &Path) -> Result<Vec<PortEntry>, String> {
    Ok(Vec::new())
}

// ── 4. 图片二维码识别（复用插件版 windows WIC + rqrr）─────────────────────

#[cfg(all(windows, feature = "plugin-shot"))]
pub fn load_image_bgra(path: &Path) -> Result<(Vec<u8>, u32, u32), String> {
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory,
        WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::core::PCWSTR;

    let wpath: Vec<u16> = path.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("初始化 WIC 失败: {e}"))?;
        let decoder = factory
            .CreateDecoderFromFilename(PCWSTR(wpath.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnLoad)
            .map_err(|e| format!("读取图片失败: {e}"))?;
        let frame = decoder.GetFrame(0).map_err(|e| format!("读取图片帧失败: {e}"))?;
        let converter = factory.CreateFormatConverter().map_err(|e| format!("创建转换器失败: {e}"))?;
        converter
            .Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
            .map_err(|e| format!("转换像素格式失败: {e}"))?;
        let (mut w, mut h) = (0u32, 0u32);
        converter.GetSize(&mut w, &mut h).map_err(|e| format!("获取尺寸失败: {e}"))?;
        if w == 0 || h == 0 || w > 8192 || h > 8192 {
            return Err("图片尺寸无效或过大".to_string());
        }
        let stride = w * 4;
        let mut bgra = vec![0u8; (stride * h) as usize];
        converter.CopyPixels(std::ptr::null(), stride, &mut bgra).map_err(|e| format!("读取像素失败: {e}"))?;
        Ok((bgra, w, h))
    }
}

#[cfg(all(windows, feature = "plugin-shot"))]
pub fn decode_qr_file(path: &Path) -> Result<Vec<String>, String> {
    let (bgra, w, h) = load_image_bgra(path)?;
    let (w_us, h_us) = (w as usize, h as usize);
    let mut gray = Vec::with_capacity(w_us * h_us);
    for px in bgra.chunks_exact(4).take(w_us * h_us) {
        gray.push(((77 * px[2] as u32 + 150 * px[1] as u32 + 29 * px[0] as u32) >> 8) as u8);
    }
    let mut img = rqrr::PreparedImage::prepare_from_greyscale(w_us, h_us, |x, y| gray[y * w_us + x]);
    let mut results = Vec::new();
    for grid in img.detect_grids() {
        if let Ok((_meta, content)) = grid.decode() {
            if !content.is_empty() {
                results.push(content);
            }
        }
    }
    Ok(results)
}
