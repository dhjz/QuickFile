//! 纯 Rust 标准库零依赖轻量 HTTP/1.1 静态文件服务器（移植自 OneInput）。
//!
//! 特性：
//! - 监听 `0.0.0.0:<port>`（本机 + 局域网可访问），端口从 `23688` 起顺延查找第一个空闲端口；
//! - 拖入或传入文件时自动服务其所在父目录；
//! - 支持 `GET` / `HEAD`、中文/空格 URL 解码、常见 MIME 类型、`Range` 单段断点续传、防路径穿越；
//! - `AtomicBool` + 主动回连唤醒 `accept()` 实现瞬时停止。

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

pub const BASE_PORT: u16 = 23688;
const MAX_PORT_SCAN: u16 = 200;

#[derive(Debug, Clone)]
pub struct ServerInfo {
    pub port: u16,
    pub root: PathBuf,
}

impl ServerInfo {
    pub fn display_root(&self) -> String {
        strip_verbatim_prefix(&self.root)
    }
}

struct ServerEntry {
    root: PathBuf,
    stop_flag: Arc<AtomicBool>,
}

fn registry() -> &'static Mutex<BTreeMap<u16, ServerEntry>> {
    static REG: OnceLock<Mutex<BTreeMap<u16, ServerEntry>>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// 探测本机首选局域网 IPv4 地址（不实际发送数据包）。
pub fn detect_lan_ip() -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                let ip = addr.ip();
                if ip.is_ipv4() && !ip.is_loopback() && !ip.is_unspecified() {
                    return ip.to_string();
                }
            }
        }
    }
    "127.0.0.1".to_string()
}

/// 枚举本机所有可用 IPv4 地址（首选出口 IP 在前，附 `localhost`）。
pub fn detect_all_ips() -> Vec<String> {
    let primary = detect_lan_ip();
    let mut ips = Vec::new();
    if primary != "127.0.0.1" {
        ips.push(primary.clone());
    }
    #[cfg(windows)]
    {
        for ip in enumerate_ipv4_windows() {
            if !ips.contains(&ip) {
                ips.push(ip);
            }
        }
    }
    ips.push("localhost".to_string());
    ips
}

#[cfg(windows)]
fn enumerate_ipv4_windows() -> Vec<String> {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MibIpAddrRow {
        dw_addr: u32,
        dw_index: u32,
        dw_mask: u32,
        dw_bcast_addr: u32,
        dw_reasm_size: u32,
        unused1: u16,
        w_type: u16,
    }
    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn GetIpAddrTable(p_ip_addr_table: *mut u8, pdw_size: *mut u32, b_order: i32) -> u32;
    }

    let mut size: u32 = 0;
    unsafe {
        GetIpAddrTable(std::ptr::null_mut(), &mut size, 0);
    }
    if size < 4 {
        return Vec::new();
    }
    let mut buf = vec![0u8; size as usize];
    let ret = unsafe { GetIpAddrTable(buf.as_mut_ptr(), &mut size, 0) };
    if ret != 0 {
        return Vec::new();
    }
    let count = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    let row_size = std::mem::size_of::<MibIpAddrRow>();
    let mut out = Vec::new();
    for i in 0..count {
        let off = 4 + i * row_size;
        if off + row_size > buf.len() {
            break;
        }
        let row: MibIpAddrRow = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off) as *const MibIpAddrRow) };
        let b = row.dw_addr.to_ne_bytes();
        // 跳过 0.0.0.0 / 127.x.x.x / APIPA 169.254.x.x
        if b[0] == 0 || b[0] == 127 || (b[0] == 169 && b[1] == 254) {
            continue;
        }
        out.push(format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3]));
    }
    out
}

/// 规范化目标路径：若为文件则取其父目录。
pub fn resolve_serve_dir(input: &Path) -> Result<PathBuf, String> {
    if !input.exists() {
        return Err(format!("路径不存在: {}", input.display()));
    }
    let dir = if input.is_dir() {
        input.to_path_buf()
    } else {
        input
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."))
    };
    fs::canonicalize(&dir).map_err(|e| format!("无法访问目录: {e}"))
}

#[derive(Debug, Clone)]
pub enum StartOutcome {
    Started(ServerInfo),
    AlreadyRunning(ServerInfo),
}

/// 启动一个 HTTP 静态服务，从 23688 起查找第一个空闲端口；相同目录只启动一个。
pub fn start(input: &Path) -> Result<StartOutcome, String> {
    let root = resolve_serve_dir(input)?;
    {
        let map = registry().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((&port, _)) = map.iter().find(|(_, e)| e.root == root) {
            return Ok(StartOutcome::AlreadyRunning(ServerInfo { port, root }));
        }
    }
    let (port, listener) = bind_next_free_port()?;
    let stop_flag = Arc::new(AtomicBool::new(false));

    {
        let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((&existing_port, _)) = map.iter().find(|(_, e)| e.root == root) {
            return Ok(StartOutcome::AlreadyRunning(ServerInfo { port: existing_port, root }));
        }
        map.insert(
            port,
            ServerEntry {
                root: root.clone(),
                stop_flag: stop_flag.clone(),
            },
        );
    }

    let thread_root = root.clone();
    let thread_stop = stop_flag;
    std::thread::Builder::new()
        .name(format!("http-{port}"))
        .spawn(move || {
            for incoming in listener.incoming() {
                if thread_stop.load(Ordering::Acquire) {
                    break;
                }
                match incoming {
                    Ok(stream) => {
                        if thread_stop.load(Ordering::Acquire) {
                            break;
                        }
                        let root_ref = thread_root.clone();
                        std::thread::spawn(move || {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                            handle_connection(stream, &root_ref);
                        });
                    }
                    Err(_) => {
                        if thread_stop.load(Ordering::Acquire) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            }
            let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
            map.remove(&port);
        })
        .map_err(|e| {
            let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
            map.remove(&port);
            format!("启动监听线程失败: {e}")
        })?;

    Ok(StartOutcome::Started(ServerInfo { port, root }))
}

/// 停止指定端口的服务。
pub fn stop(port: u16) -> bool {
    let flag = {
        let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
        map.remove(&port).map(|e| e.stop_flag)
    };
    let Some(flag) = flag else {
        return false;
    };
    flag.store(true, Ordering::Release);
    let _ = TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(120),
    );
    true
}

/// 停止所有正在运行的服务。
pub fn stop_all() -> usize {
    let entries: Vec<(u16, Arc<AtomicBool>)> = {
        let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
        let out = map.iter().map(|(p, e)| (*p, e.stop_flag.clone())).collect();
        map.clear();
        out
    };
    let count = entries.len();
    for (port, flag) in entries {
        flag.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            Duration::from_millis(80),
        );
    }
    count
}

/// 获取所有运行中的服务列表（按端口升序）。
pub fn list() -> Vec<ServerInfo> {
    let map = registry().lock().unwrap_or_else(|e| e.into_inner());
    map.iter()
        .map(|(port, entry)| ServerInfo {
            port: *port,
            root: entry.root.clone(),
        })
        .collect()
}

pub fn get(port: u16) -> Option<ServerInfo> {
    let map = registry().lock().unwrap_or_else(|e| e.into_inner());
    map.get(&port).map(|entry| ServerInfo {
        port,
        root: entry.root.clone(),
    })
}

fn bind_next_free_port() -> Result<(u16, TcpListener), String> {
    let map = registry().lock().unwrap_or_else(|e| e.into_inner());
    for offset in 0..MAX_PORT_SCAN {
        let port = BASE_PORT.saturating_add(offset);
        if map.contains_key(&port) {
            continue;
        }
        if let Ok(listener) = TcpListener::bind(("0.0.0.0", port)) {
            return Ok((port, listener));
        }
    }
    Err(format!(
        "端口 {BASE_PORT}-{} 均不可用",
        BASE_PORT.saturating_add(MAX_PORT_SCAN - 1)
    ))
}

fn handle_connection(mut stream: TcpStream, root: &Path) {
    let cloned = match stream.try_clone() {
        Ok(c) => c,
        Err(_) => return,
    };
    let mut reader = BufReader::new(cloned);

    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = request_line.trim_end_matches(&['\r', '\n'][..]).split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("/");

    if method != "GET" && method != "HEAD" {
        let _ = send_text(&mut stream, "405 Method Not Allowed", "Method Not Allowed", method == "HEAD");
        return;
    }
    let is_head = method == "HEAD";

    let mut range_header: Option<String> = None;
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
                if trimmed.is_empty() {
                    break;
                }
                if let Some((k, v)) = trimmed.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("range") {
                        range_header = Some(v.trim().to_string());
                    }
                }
            }
        }
    }

    let path_only = raw_target
        .split('?')
        .next()
        .unwrap_or("/")
        .split('#')
        .next()
        .unwrap_or("/");
    let decoded = match percent_decode(path_only) {
        Some(s) => s,
        None => {
            let _ = send_text(&mut stream, "400 Bad Request", "Bad Request", is_head);
            return;
        }
    };

    if decoded.contains('\0') {
        let _ = send_text(&mut stream, "400 Bad Request", "Bad Request", is_head);
        return;
    }
    let mut rel = PathBuf::new();
    for comp in Path::new(decoded.trim_start_matches('/')).components() {
        match comp {
            Component::Normal(seg) => rel.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                let _ = send_text(&mut stream, "403 Forbidden", "Forbidden", is_head);
                return;
            }
        }
    }

    let candidate = root.join(&rel);
    let canon = match fs::canonicalize(&candidate) {
        Ok(p) => p,
        Err(_) => {
            let _ = send_text(&mut stream, "404 Not Found", "Not Found", is_head);
            return;
        }
    };
    if !canon.starts_with(root) {
        let _ = send_text(&mut stream, "403 Forbidden", "Forbidden", is_head);
        return;
    }

    if canon.is_dir() {
        let req_path = if decoded.starts_with('/') {
            decoded
        } else {
            format!("/{decoded}")
        };
        if !req_path.ends_with('/') {
            let redir = format!("{}/", percent_encode_path(&req_path));
            let resp = format!(
                "HTTP/1.1 301 Moved Permanently\r\nLocation: {redir}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(resp.as_bytes());
            return;
        }
        let html = render_dir_listing(&canon, &req_path);
        let bytes = html.as_bytes();
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
            bytes.len()
        );
        let _ = stream.write_all(header.as_bytes());
        if !is_head {
            let _ = stream.write_all(bytes);
        }
        return;
    }

    serve_file(&mut stream, &canon, range_header.as_deref(), is_head);
}

fn serve_file(stream: &mut TcpStream, path: &Path, range_header: Option<&str>, is_head: bool) {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(_) => {
            let _ = send_text(stream, "404 Not Found", "Not Found", is_head);
            return;
        }
    };
    let meta = match file.metadata() {
        Ok(m) => m,
        Err(_) => {
            let _ = send_text(stream, "500 Internal Server Error", "Internal Server Error", is_head);
            return;
        }
    };
    let total = meta.len();
    let mime = guess_mime(path);

    if let Some(rh) = range_header {
        if let Some((start, end)) = parse_byte_range(rh, total) {
            let len = end - start + 1;
            let header = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Type: {mime}\r\nContent-Length: {len}\r\nContent-Range: bytes {start}-{end}/{total}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
            );
            if stream.write_all(header.as_bytes()).is_err() || is_head {
                return;
            }
            if file.seek(SeekFrom::Start(start)).is_ok() {
                copy_limited(&mut file, stream, len);
            }
            return;
        } else if total > 0 {
            let header = format!(
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(header.as_bytes());
            return;
        }
    }

    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {total}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(header.as_bytes()).is_err() || is_head {
        return;
    }
    copy_limited(&mut file, stream, total);
}

fn copy_limited(file: &mut File, stream: &mut TcpStream, mut remaining: u64) {
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let to_read = (remaining as usize).min(buf.len());
        match file.read(&mut buf[..to_read]) {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&buf[..n]).is_err() {
                    break;
                }
                remaining -= n as u64;
            }
            Err(_) => break,
        }
    }
}

fn parse_byte_range(header: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = header.trim().strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (s_str, e_str) = first.split_once('-')?;
    let s_str = s_str.trim();
    let e_str = e_str.trim();
    if s_str.is_empty() {
        let suffix: u64 = e_str.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        Some((start, total - 1))
    } else if e_str.is_empty() {
        let start: u64 = s_str.parse().ok()?;
        if start >= total {
            return None;
        }
        Some((start, total - 1))
    } else {
        let start: u64 = s_str.parse().ok()?;
        let end: u64 = e_str.parse().ok()?;
        if start > end || start >= total {
            return None;
        }
        Some((start, end.min(total - 1)))
    }
}

fn render_dir_listing(dir: &Path, req_path: &str) -> String {
    let mut entries: Vec<(bool, String, u64, u64, String)> = Vec::new();
    let (mut dir_count, mut file_count) = (0usize, 0usize);
    if let Ok(rd) = fs::read_dir(dir) {
        for item in rd.flatten() {
            let name = item.file_name().to_string_lossy().to_string();
            let meta = item.metadata().ok();
            let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
            let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let secs = meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let mtime = if secs > 0 {
                format_utc_datetime(secs)
            } else {
                "-".to_string()
            };
            if is_dir {
                dir_count += 1;
            } else {
                file_count += 1;
            }
            entries.push((is_dir, name, size, secs, mtime));
        }
    }
    entries.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });

    let title = html_escape(req_path);
    let breadcrumb = render_breadcrumb(req_path);
    let mut rows = String::new();
    if req_path != "/" {
        rows.push_str(
            r#"<tr class="up" data-up="1"><td class="name"><a class="item" href="../" title="返回上级目录"><svg class="ico up" viewBox="0 0 24 24"><path d="M15 18l-6-6 6-6"/></svg><span class="label">返回上级</span></a></td><td class="size">-</td><td class="time">-</td></tr>"#,
        );
    }
    for (is_dir, name, size, secs, mtime) in &entries {
        let href = if *is_dir {
            format!("{}/", percent_encode_segment(name))
        } else {
            percent_encode_segment(name)
        };
        let display_name = html_escape(name);
        let (ico_cls, ico_svg) = if *is_dir {
            ("dir", r#"<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>"#)
        } else {
            file_icon_svg(name)
        };
        let size_text = if *is_dir { "-".to_string() } else { format_size(*size) };
        let target_attr = if *is_dir { "" } else { r#" target="_blank" rel="noopener""# };
        let tip = if *is_dir {
            format!("{display_name}&#10;类型: 文件夹&#10;修改: {mtime} UTC")
        } else {
            format!("{display_name}&#10;大小: {size_text}&#10;修改: {mtime} UTC")
        };
        let media_html = if ico_cls == "img" {
            format!(
                r#"<img class="thumb" data-src="{href}" alt="" loading="lazy" onerror="this.remove()"><svg class="ico {ico_cls}" viewBox="0 0 24 24">{ico_svg}</svg>"#
            )
        } else {
            format!(r#"<svg class="ico {ico_cls}" viewBox="0 0 24 24">{ico_svg}</svg>"#)
        };
        let cls = if *is_dir { "dir" } else { "file" };
        let data_dir = if *is_dir { 1 } else { 0 };
        let data_name = html_escape(&name.to_lowercase());
        rows.push_str(&format!(
            r#"<tr class="{cls}" data-dir="{data_dir}" data-name="{data_name}" data-size="{size}" data-time="{secs}"><td class="name"><a class="item" href="{href}"{target_attr} title="{tip}">{media_html}<span class="label">{display_name}</span></a></td><td class="size">{size_text}</td><td class="time">{mtime}</td></tr>"#
        ));
    }
    if rows.is_empty() {
        rows.push_str(r#"<tr class="empty-row"><td class="empty" colspan="3">此目录为空</td></tr>"#);
    }

    format!(
        r#"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title}</title>
<style>
:root {{ color-scheme: light dark; --bg: #f3f5f9; --card: #fff; --head: #fafbfd; --text: #181a1f; --muted: #667085; --border: #e5e7eb; --hover: #f2f6ff; --link: #1d4ed8; --pill: #eef2f6; --shadow: 0 10px 30px rgba(15,23,42,.06); }}
@media (prefers-color-scheme: dark) {{ :root {{ --bg: #0f1115; --card: #171a21; --head: #1c2029; --text: #edf0f5; --muted: #98a2b3; --border: #262b36; --hover: #1f2633; --link: #7ab0ff; --pill: #232834; --shadow: 0 12px 32px rgba(0,0,0,.35); }} }}
* {{ box-sizing: border-box; }}
body {{ margin: 0; padding: 24px 16px 36px; font: 13.5px/1.4 -apple-system, BlinkMacSystemFont, "Segoe UI", "Microsoft YaHei", sans-serif; background: var(--bg); color: var(--text); }}
.wrap {{ max-width: 1020px; margin: 0 auto; background: var(--card); border: 1px solid var(--border); border-radius: 14px; overflow: hidden; box-shadow: var(--shadow); }}
header {{ padding: 12px 18px; background: var(--head); border-bottom: 1px solid var(--border); display: flex; justify-content: space-between; align-items: center; gap: 10px; flex-wrap: wrap; }}
.crumb {{ display: flex; align-items: center; flex-wrap: wrap; gap: 3px; font-size: 14.5px; font-weight: 600; word-break: break-all; }}
.crumb a {{ color: var(--link); text-decoration: none; padding: 2px 6px; border-radius: 6px; }}
.crumb a:hover {{ background: var(--pill); }}
.crumb .sep {{ color: var(--muted); font-weight: 400; }}
.crumb .cur {{ padding: 2px 6px; }}
.bar {{ display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }}
.search {{ border: 1px solid var(--border); background: var(--card); color: var(--text); font: inherit; font-size: 12px; padding: 4px 9px; border-radius: 7px; width: 170px; outline: none; transition: border-color .12s ease; }}
.search:focus {{ border-color: var(--link); }}
.search::placeholder {{ color: var(--muted); }}
.meta {{ font-size: 12px; color: var(--muted); background: var(--pill); padding: 4px 10px; border-radius: 999px; white-space: nowrap; font-variant-numeric: tabular-nums; }}
.btn {{ appearance: none; border: 1px solid var(--border); background: var(--card); color: var(--muted); font: inherit; font-size: 12px; padding: 3px 9px; border-radius: 7px; cursor: pointer; display: inline-flex; align-items: center; gap: 4px; transition: all .12s ease; }}
.btn:hover {{ color: var(--text); border-color: var(--link); }}
.btn.active {{ color: var(--link); border-color: var(--link); background: var(--hover); font-weight: 600; }}
table {{ width: 100%; border-collapse: collapse; }}
thead th {{ padding: 7px 18px; font-size: 12px; font-weight: 600; color: var(--muted); border-bottom: 1px solid var(--border); background: var(--head); text-align: left; user-select: none; }}
thead th[data-sort] {{ cursor: pointer; }}
thead th[data-sort]:hover {{ color: var(--text); }}
thead th.active {{ color: var(--link); }}
thead th .arr {{ margin-left: 3px; font-size: 11px; }}
tbody tr {{ transition: background .12s ease; }}
tbody tr:hover {{ background: var(--hover); }}
td {{ padding: 0 18px; border-bottom: 1px solid var(--border); }}
tr:last-child td {{ border-bottom: none; }}
.name {{ padding: 0; }}
.item {{ display: flex; align-items: center; gap: 9px; padding: 5px 18px; color: var(--text); text-decoration: none; word-break: break-all; }}
tr.dir .item {{ font-weight: 600; }}
tr.up .item {{ color: var(--muted); }}
.item:hover .label {{ color: var(--link); }}
.ico {{ width: 17px; height: 17px; flex: 0 0 17px; fill: none; stroke: currentColor; stroke-width: 1.75; stroke-linecap: round; stroke-linejoin: round; }}
.ico.dir {{ fill: #f59e0b; stroke: #d97706; fill-opacity: .22; }}
.ico.img {{ stroke: #8b5cf6; }}
.ico.media {{ stroke: #06b6d4; }}
.ico.code {{ stroke: #3b82f6; }}
.ico.html {{ fill: #e34f26; stroke: #dc2626; fill-opacity: .14; }}
.ico.arch {{ stroke: #f97316; }}
.ico.doc {{ stroke: var(--muted); }}
.ico.up {{ stroke: var(--muted); }}
.size, th.size {{ text-align: right; white-space: nowrap; width: 100px; color: var(--muted); font-size: 12px; font-variant-numeric: tabular-nums; }}
.time, th.time {{ text-align: right; white-space: nowrap; width: 156px; color: var(--muted); font-size: 12px; font-variant-numeric: tabular-nums; }}
.empty {{ text-align: center; color: var(--muted); padding: 40px 20px; }}
footer {{ padding: 8px 18px; font-size: 11.5px; color: var(--muted); background: var(--head); border-top: 1px solid var(--border); text-align: right; }}
body.grid thead {{ display: none; }}
body.grid table, body.grid tbody {{ display: block; }}
body.grid tbody {{ display: grid; grid-template-columns: repeat(auto-fill, minmax(116px, 1fr)); gap: 7px; padding: 10px 10px; }}
body.grid tbody tr {{ display: block; border: 1px solid transparent; border-radius: 10px; }}
body.grid tbody tr:hover {{ border-color: var(--border); background: var(--hover); }}
body.grid tbody tr.empty-row {{ grid-column: 1 / -1; }}
body.grid td {{ display: block; padding: 0; border: none; }}
body.grid td.size, body.grid td.time {{ display: none; }}
body.grid .item {{ flex-direction: column; justify-content: flex-start; text-align: center; gap: 5px; padding: 5px 5px; }}
.thumb {{ display: none; }}
body.grid .thumb {{ display: block; width: 100%; height: 76px; object-fit: contain; border-radius: 6px; }}
body.grid .thumb + .ico.img {{ display: none; }}
body.grid .ico {{ width: 38px; height: 38px; flex: 0 0 38px; stroke-width: 1.5; }}
body.grid .label {{ font-size: 13px; line-height: 1.35; display: -webkit-box; -webkit-line-clamp: 2; -webkit-box-orient: vertical; overflow: hidden; word-break: break-word; max-width: 100%; }}
@media (max-width: 640px) {{ body {{ padding: 10px 8px; }} .search {{ width: 130px; }} .time, th.time {{ display: none; }} .size, th.size {{ width: 82px; padding: 0 12px; }} .item {{ padding: 6px 12px; }} header, thead th {{ padding-left: 12px; padding-right: 12px; }} body.grid tbody {{ grid-template-columns: repeat(auto-fill, minmax(92px, 1fr)); gap: 7px; padding: 10px 10px; }} }}
</style>
</head>
<body>
<div class="wrap">
  <header>
    <nav class="crumb">{breadcrumb}</nav>
    <div class="bar">
      <input class="search" id="search" type="search" placeholder="筛选文件/文件夹..." autocomplete="off">
      <button class="btn" data-sort="name">名称</button>
      <button class="btn" data-sort="size">大小</button>
      <button class="btn" data-sort="time">时间</button>
      <button class="btn" id="viewBtn" title="切换列表 / 图标视图">图标</button>
      <span class="meta" id="meta">{dir_count} 文件夹 · {file_count} 文件</span>
    </div>
  </header>
  <table>
    <thead><tr><th data-sort="name">名称<span class="arr"></span></th><th class="size" data-sort="size">大小<span class="arr"></span></th><th class="time" data-sort="time">修改时间 (UTC)<span class="arr"></span></th></tr></thead>
    <tbody id="list">{rows}</tbody>
  </table>
  <footer>QuickFile HTTP</footer>
</div>
<script>
(() => {{
  const VK = 'quickfile_http_view', SK = 'quickfile_http_sort', DK = 'quickfile_http_dir';
  const body = document.body, tbody = document.getElementById('list'), viewBtn = document.getElementById('viewBtn'), search = document.getElementById('search'), meta = document.getElementById('meta');
  const get = (k, d) => {{ try {{ return localStorage.getItem(k) || d; }} catch {{ return d; }} }};
  const set = (k, v) => {{ try {{ localStorage.setItem(k, v); }} catch {{}} }};
  let view = get(VK, 'list'), sortKey = get(SK, 'name'), sortDir = get(DK, 'asc');
  const applyView = () => {{
    body.classList.toggle('grid', view === 'grid');
    viewBtn.textContent = view === 'grid' ? '列表' : '图标';
    viewBtn.classList.toggle('active', view === 'grid');
    if (view === 'grid') tbody.querySelectorAll('img.thumb[data-src]').forEach(im => {{ im.src = im.dataset.src; im.removeAttribute('data-src'); }});
  }};
  const applyFilter = () => {{
    const q = search.value.trim().toLowerCase();
    let dc = 0, fc = 0;
    tbody.querySelectorAll('tr[data-dir]').forEach(r => {{
      const show = !q || r.dataset.name.includes(q);
      r.style.display = show ? '' : 'none';
      if (show) {{ if (+r.dataset.dir) dc++; else fc++; }}
    }});
    meta.textContent = `${{dc}} 文件夹 · ${{fc}} 文件`;
  }};
  const applySort = () => {{
    const up = tbody.querySelector('tr[data-up]');
    const items = Array.from(tbody.querySelectorAll('tr[data-dir]'));
    const mul = sortDir === 'asc' ? 1 : -1;
    items.sort((a, b) => {{
      const da = +a.dataset.dir, db = +b.dataset.dir;
      if (da !== db) return db - da;
      if (sortKey === 'size') return ((+a.dataset.size) - (+b.dataset.size)) * mul || a.dataset.name.localeCompare(b.dataset.name);
      if (sortKey === 'time') return ((+a.dataset.time) - (+b.dataset.time)) * mul || a.dataset.name.localeCompare(b.dataset.name);
      return a.dataset.name.localeCompare(b.dataset.name, undefined, {{ numeric: true }}) * mul;
    }});
    if (up) tbody.appendChild(up);
    items.forEach(r => tbody.appendChild(r));
    document.querySelectorAll('[data-sort]').forEach(el => {{
      const on = el.dataset.sort === sortKey;
      el.classList.toggle('active', on);
      const arr = el.querySelector('.arr');
      if (arr) arr.textContent = on ? (sortDir === 'asc' ? '↑' : '↓') : '';
    }});
  }};
  const toggleSort = k => {{
    if (sortKey === k) sortDir = sortDir === 'asc' ? 'desc' : 'asc';
    else {{ sortKey = k; sortDir = k === 'name' ? 'asc' : 'desc'; }}
    set(SK, sortKey); set(DK, sortDir); applySort();
  }};
  viewBtn.addEventListener('click', () => {{ view = view === 'grid' ? 'list' : 'grid'; set(VK, view); applyView(); }});
  search.addEventListener('input', applyFilter);
  search.addEventListener('keydown', e => {{ if (e.key === 'Escape') {{ search.value = ''; applyFilter(); }} }});
  document.querySelectorAll('[data-sort]').forEach(el => el.addEventListener('click', () => toggleSort(el.dataset.sort)));
  applyView(); applySort();
}})();
</script>
</body>
</html>"#
    )
}

fn render_breadcrumb(req_path: &str) -> String {
    let segs: Vec<&str> = req_path.split('/').filter(|s| !s.is_empty()).collect();
    if segs.is_empty() {
        return r#"<span class="cur">/</span>"#.to_string();
    }
    let mut out = String::from(r#"<a href="/">/</a>"#);
    let mut acc = String::new();
    for (i, seg) in segs.iter().enumerate() {
        acc.push('/');
        acc.push_str(&percent_encode_segment(seg));
        if i > 0 {
            out.push_str(r#"<span class="sep">/</span>"#);
        }
        let label = html_escape(seg);
        if i + 1 == segs.len() {
            out.push_str(&format!(r#"<span class="cur">{label}</span>"#));
        } else {
            out.push_str(&format!(r#"<a href="{acc}/">{label}</a>"#));
        }
    }
    out
}

fn file_icon_svg(name: &str) -> (&'static str, &'static str) {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" | "avif") => (
            "img",
            r#"<rect x="3" y="4" width="18" height="16" rx="2"/><circle cx="9" cy="10" r="1.5"/><path d="M21 16l-5-5-6 6-2-2-5 5"/>"#,
        ),
        Some("mp4" | "webm" | "mov" | "mkv" | "avi" | "mp3" | "wav" | "ogg" | "flac") => (
            "media",
            r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M10 9l5 3-5 3z"/>"#,
        ),
        Some("html" | "htm") => (
            "html",
            r#"<path d="M4 3h16l-1.5 15L12 21l-6.5-3z"/><path d="M9.5 10L7.5 12l2 2M14.5 10l2 2-2 2M12.7 9.5l-1.4 5"/>"#,
        ),
        Some(
            "rs" | "py" | "js" | "mjs" | "ts" | "tsx" | "jsx" | "css" | "json" | "toml" | "yaml"
            | "yml" | "xml" | "c" | "cpp" | "h" | "go" | "java" | "sh" | "ps1" | "bat" | "sql",
        ) => (
            "code",
            r#"<path d="M8 8l-4 4 4 4M16 8l4 4-4 4M13 6l-2 12"/>"#,
        ),
        Some("zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz") => (
            "arch",
            r#"<path d="M21 8v10a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8"/><path d="M3 8l2-4h14l2 4z"/><path d="M10 12h4"/>"#,
        ),
        _ => (
            "doc",
            r#"<path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5M9 13h6M9 17h4"/>"#,
        ),
    }
}

fn send_text(stream: &mut TcpStream, status: &str, body: &str, is_head: bool) -> std::io::Result<()> {
    let bytes = body.as_bytes();
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    stream.write_all(header.as_bytes())?;
    if !is_head {
        stream.write_all(bytes)?;
    }
    Ok(())
}

fn strip_verbatim_prefix(path: &Path) -> String {
    let s = path.to_string_lossy().to_string();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s
    }
}

fn guess_mime(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("xml") => "application/xml; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("bmp") => "image/bmp",
        Some("avif") => "image/avif",
        Some("txt" | "log" | "md" | "csv" | "toml" | "yaml" | "yml" | "ini" | "rs" | "py" | "ts" | "tsx" | "jsx" | "c" | "cpp" | "h" | "go" | "java") => {
            "text/plain; charset=utf-8"
        }
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        Some("gz" | "tgz") => "application/gzip",
        Some("7z") => "application/x-7z-compressed",
        Some("tar") => "application/x-tar",
        Some("wasm") => "application/wasm",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("ogg") => "audio/ogg",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        _ => "application/octet-stream",
    }
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = from_hex(bytes[i + 1])?;
            let lo = from_hex(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_encode_path(s: &str) -> String {
    s.split('/').map(percent_encode_segment).collect::<Vec<_>>().join("/")
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn format_utc_datetime(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02} {hour:02}:{min:02}")
}
