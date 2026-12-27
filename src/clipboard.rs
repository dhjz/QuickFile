//! 历史剪贴板：仅记录纯文本，支持置顶与 flate2 Deflate 压缩持久化到 data\clipboard.bin。

use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;

use crate::config::data_dir;

pub const MAX_CLIPBOARD_COUNT: usize = 500;
pub const MAX_ITEM_BYTES: usize = 512 * 1024;
pub const PAGE_SIZE: usize = 30;
const SAVE_DEBOUNCE: Duration = Duration::from_secs(1);

const MAGIC: &[u8; 4] = b"QFCB";
const VERSION: u8 = 1;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ClipboardEntry {
    pub text: String,
    #[serde(default)]
    pub pinned: bool,
}

pub struct ClipboardHistory {
    pub items: Vec<ClipboardEntry>,
    pub disk_bytes: u64,
    dirty: bool,
    dirty_since: Option<Instant>,
}

impl Default for ClipboardHistory {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            disk_bytes: 0,
            dirty: false,
            dirty_since: None,
        }
    }
}

impl ClipboardHistory {
    pub fn path() -> PathBuf {
        data_dir().join("clipboard.bin")
    }

    pub fn load(max_count: usize) -> Self {
        if max_count == 0 {
            return Self::default();
        }
        let Ok(raw) = fs::read(Self::path()) else {
            return Self::default();
        };
        if raw.len() < 5 || &raw[0..4] != MAGIC || raw[4] != VERSION {
            return Self::default();
        }
        let mut decoder = DeflateDecoder::new(&raw[5..]);
        let mut json = Vec::new();
        if decoder.read_to_end(&mut json).is_err() {
            return Self::default();
        }
        let mut items: Vec<ClipboardEntry> = serde_json::from_slice(&json).unwrap_or_default();
        items.retain(|e| !e.text.trim().is_empty());
        let disk_bytes = raw.len() as u64;
        let mut hist = Self {
            items,
            disk_bytes,
            dirty: false,
            dirty_since: None,
        };
        hist.resort();
        if hist.enforce_limit(max_count) {
            hist.mark_dirty();
        }
        hist
    }

    /// 记录一条剪贴板文本；返回列表是否发生变更。
    pub fn record(&mut self, mut text: String, max_count: usize) -> bool {
        if max_count == 0 || text.trim().is_empty() {
            return false;
        }
        truncate_utf8(&mut text, MAX_ITEM_BYTES);
        let was_pinned = if let Some(pos) = self.items.iter().position(|e| e.text == text) {
            let entry = self.items.remove(pos);
            entry.pinned
        } else {
            false
        };
        let insert_at = if was_pinned {
            0
        } else {
            self.pinned_count()
        };
        self.items.insert(insert_at, ClipboardEntry { text, pinned: was_pinned });
        self.enforce_limit(max_count);
        self.mark_dirty();
        true
    }

    pub fn toggle_pin(&mut self, index: usize) -> bool {
        let Some(entry) = self.items.get_mut(index) else {
            return false;
        };
        entry.pinned = !entry.pinned;
        let moved = self.items.remove(index);
        let insert_at = if moved.pinned { 0 } else { self.pinned_count() };
        self.items.insert(insert_at, moved);
        self.mark_dirty();
        true
    }

    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.items.len() {
            return false;
        }
        self.items.remove(index);
        self.mark_dirty();
        true
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.disk_bytes = 0;
        self.dirty = false;
        self.dirty_since = None;
        let _ = fs::remove_file(Self::path());
    }

    pub fn set_max_count(&mut self, max_count: usize) {
        if max_count == 0 {
            self.clear();
            return;
        }
        if self.enforce_limit(max_count) {
            self.save_now();
        }
    }

    pub fn flush_if_due(&mut self) {
        if self.dirty {
            if let Some(since) = self.dirty_since {
                if since.elapsed() >= SAVE_DEBOUNCE {
                    self.save_now();
                }
            }
        }
    }

    pub fn flush_now(&mut self) {
        if self.dirty {
            self.save_now();
        }
    }

    fn save_now(&mut self) {
        self.dirty = false;
        self.dirty_since = None;
        let path = Self::path();
        if self.items.is_empty() {
            self.disk_bytes = 0;
            let _ = fs::remove_file(&path);
            return;
        }
        let Ok(json) = serde_json::to_vec(&self.items) else {
            return;
        };
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        if encoder.write_all(&json).is_err() {
            return;
        }
        let Ok(compressed) = encoder.finish() else {
            return;
        };
        let mut out = Vec::with_capacity(5 + compressed.len());
        out.extend_from_slice(MAGIC);
        out.push(VERSION);
        out.extend_from_slice(&compressed);
        let len = out.len() as u64;
        let tmp = path.with_extension("bin.tmp");
        if fs::write(&tmp, out).is_ok() && fs::rename(&tmp, &path).is_ok() {
            self.disk_bytes = len;
        }
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
        if self.dirty_since.is_none() {
            self.dirty_since = Some(Instant::now());
        }
    }

    fn pinned_count(&self) -> usize {
        self.items.iter().take_while(|e| e.pinned).count()
    }

    fn resort(&mut self) {
        let mut pinned = Vec::new();
        let mut unpinned = Vec::new();
        for e in self.items.drain(..) {
            if e.pinned {
                pinned.push(e);
            } else {
                unpinned.push(e);
            }
        }
        pinned.extend(unpinned);
        self.items = pinned;
    }

    fn enforce_limit(&mut self, max_count: usize) -> bool {
        if self.items.len() <= max_count {
            return false;
        }
        self.items.truncate(max_count);
        true
    }
}

fn truncate_utf8(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
}

/// 格式化磁盘占用字节数。
pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// 列表预览摘要：折叠多余空白并限制长度，配合 UI line_clamp(2) 最多显示 2 行。
pub fn preview_text(text: &str) -> String {
    const MAX_CHARS: usize = 200;
    let mut out = String::with_capacity(MAX_CHARS.min(text.len()));
    let mut prev_space = false;
    let mut count = 0usize;
    for ch in text.trim().chars() {
        if count >= MAX_CHARS {
            out.push('…');
            break;
        }
        if ch == '\r' || ch == '\n' || ch == '\t' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
                count += 1;
            }
        } else {
            out.push(ch);
            prev_space = false;
            count += 1;
        }
    }
    out
}

fn est_char_width(ch: char, font_size: f32) -> f32 {
    if ch.is_ascii() {
        match ch {
            'i' | 'l' | 'I' | '!' | '.' | ',' | ':' | ';' | '|' | '\'' | '`' => font_size * 0.34,
            'r' | 't' | 'f' | 'j' | '(' | ')' | '[' | ']' | '{' | '}' | '\\' | '/' | '-' | ' ' => {
                font_size * 0.42
            }
            'm' | 'M' | 'w' | 'W' => font_size * 0.90,
            _ if ch.is_ascii_uppercase() => font_size * 0.70,
            _ => font_size * 0.58,
        }
    } else if ch as u32 >= 0x2E80 {
        font_size * 1.02
    } else {
        font_size * 0.68
    }
}

/// 将单行预览摘要按估算宽度硬断为最多 2 行，避免路径等无空格长串在 `:` 后折行导致第一行只剩 `D:`。
/// 仅影响列表展示，不修改真实剪贴板内容 `entry.text`。
pub fn hard_wrap_two_lines(summary: &str, max_width_px: f32, font_size: f32) -> String {
    let limit = (max_width_px - 14.0).max(font_size * 4.0);
    let mut w = 0.0_f32;
    let mut split_at = None;
    for (idx, ch) in summary.char_indices() {
        let cw = est_char_width(ch, font_size);
        if w + cw > limit && idx > 0 {
            split_at = Some(idx);
            break;
        }
        w += cw;
    }
    let Some(split) = split_at else {
        return summary.to_string();
    };
    let line1 = summary[..split].trim_end();
    let line2 = summary[split..].trim_start();
    if line2.is_empty() {
        return line1.to_string();
    }
    format!("{line1}\n{line2}")
}

/// 按估算宽度为无空格长串（URL/Token/Base64）自动软折行，保留原有换行，仅用于展示。
pub fn wrap_for_width(text: &str, max_width_px: f32, font_size: f32) -> String {
    let limit = (max_width_px - 10.0).max(font_size * 4.0);
    let mut out = String::with_capacity(text.len() + text.len() / 32);
    for (li, line) in text.split('\n').enumerate() {
        if li > 0 {
            out.push('\n');
        }
        let mut w = 0.0_f32;
        for ch in line.chars() {
            let cw = est_char_width(ch, font_size);
            if w + cw > limit && w > 0.0 {
                out.push('\n');
                w = 0.0;
            }
            out.push(ch);
            w += cw;
        }
    }
    out
}

/// 解析纯数字 10 位秒 / 13 位毫秒 Unix 时间戳，按系统本地时区格式化为 `yyyy-MM-dd HH:mm:ss`。
pub fn parse_timestamp_local(text: &str) -> Option<String> {
    let s = text.trim();
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let secs: u64 = match s.len() {
        10 => s.parse().ok()?,
        13 => s.parse::<u64>().ok()? / 1000,
        _ => return None,
    };
    if secs > 253_402_300_799 {
        return None;
    }
    #[cfg(windows)]
    {
        crate::win::unix_secs_to_local_datetime(secs)
    }
    #[cfg(not(windows))]
    {
        Some(unix_secs_to_utc_datetime(secs))
    }
}

#[cfg(not(windows))]
fn unix_secs_to_utc_datetime(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let tod = secs % 86_400;
    let h = tod / 3600;
    let m = (tod % 3600) / 60;
    let sec = tod % 60;
    // Howard Hinnant civil_from_days
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(mo <= 2);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}:{sec:02}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorValue {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl ColorValue {
    pub fn hex(self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        }
    }

    pub fn rgb_str(self) -> String {
        format!("rgb({}, {}, {})", self.r, self.g, self.b)
    }

    pub fn rgba_str(self) -> String {
        let a = (f64::from(self.a) / 255.0 * 100.0).round() / 100.0;
        let a_str = if (a - 1.0).abs() < 1e-6 {
            "1".to_string()
        } else if a == 0.0 {
            "0".to_string()
        } else {
            format!("{a:.2}").trim_end_matches('0').trim_end_matches('.').to_string()
        };
        format!("rgba({}, {}, {}, {})", self.r, self.g, self.b, a_str)
    }

    /// 生成抗锯齿圆角 RGBA 色块（alpha < 255 时垫纯白底，并附 1px 淡边框）。
    pub fn swatch_rgba(self, size: u32, radius: f32) -> (u32, u32, Vec<u8>) {
        let mut rgba = vec![0u8; (size * size * 4) as usize];
        let half = size as f32 * 0.5;
        let r_clamp = radius.min(half);
        let inner = half - r_clamp;
        let af = f32::from(self.a) / 255.0;

        for y in 0..size {
            for x in 0..size {
                let px = x as f32 + 0.5 - half;
                let py = y as f32 + 0.5 - half;
                let dx = (px.abs() - inner).max(0.0);
                let dy = (py.abs() - inner).max(0.0);
                let dist = (dx * dx + dy * dy).sqrt() - r_clamp;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let bg = 255.0_f32;
                let mut cr = f32::from(self.r) * af + bg * (1.0 - af);
                let mut cg = f32::from(self.g) * af + bg * (1.0 - af);
                let mut cb = f32::from(self.b) * af + bg * (1.0 - af);
                // 边缘 1px 淡边框，确保纯白/极浅色清晰可见
                if dist > -1.0 {
                    cr = cr * 0.8 + 128.0 * 0.2;
                    cg = cg * 0.8 + 128.0 * 0.2;
                    cb = cb * 0.8 + 128.0 * 0.2;
                }
                let idx = ((y * size + x) * 4) as usize;
                rgba[idx] = cr.round().clamp(0.0, 255.0) as u8;
                rgba[idx + 1] = cg.round().clamp(0.0, 255.0) as u8;
                rgba[idx + 2] = cb.round().clamp(0.0, 255.0) as u8;
                rgba[idx + 3] = (cov * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
        (size, size, rgba)
    }
}

fn parse_color_exact(s: &str) -> Option<ColorValue> {
    if let Some(hex) = s.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let dup = |b: u8| -> Option<u8> {
            let v = (b as char).to_digit(16)? as u8;
            Some((v << 4) | v)
        };
        let pair = |p: &str| u8::from_str_radix(p, 16).ok();
        let hb = hex.as_bytes();
        return match hb.len() {
            3 => Some(ColorValue { r: dup(hb[0])?, g: dup(hb[1])?, b: dup(hb[2])?, a: 255 }),
            4 => Some(ColorValue { r: dup(hb[0])?, g: dup(hb[1])?, b: dup(hb[2])?, a: dup(hb[3])? }),
            6 => Some(ColorValue { r: pair(&hex[0..2])?, g: pair(&hex[2..4])?, b: pair(&hex[4..6])?, a: 255 }),
            8 => Some(ColorValue { r: pair(&hex[0..2])?, g: pair(&hex[2..4])?, b: pair(&hex[4..6])?, a: pair(&hex[6..8])? }),
            _ => None,
        };
    }

    let lower = s.to_ascii_lowercase();
    let (inner, has_alpha) = if let Some(rest) = lower.strip_prefix("rgba(") {
        (rest.strip_suffix(')')?, true)
    } else if let Some(rest) = lower.strip_prefix("rgb(") {
        (rest.strip_suffix(')')?, false)
    } else {
        return None;
    };
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    if has_alpha && parts.len() != 4 || !has_alpha && parts.len() != 3 {
        return None;
    }
    let r = parts[0].parse::<u8>().ok()?;
    let g = parts[1].parse::<u8>().ok()?;
    let b = parts[2].parse::<u8>().ok()?;
    let a = if has_alpha {
        let ap = parts[3];
        if let Some(pct) = ap.strip_suffix('%') {
            let v = pct.trim().parse::<f32>().ok()?;
            if !(0.0..=100.0).contains(&v) { return None; }
            (v / 100.0 * 255.0).round() as u8
        } else {
            let v = ap.parse::<f32>().ok()?;
            if !(0.0..=1.0).contains(&v) { return None; }
            (v * 255.0).round() as u8
        }
    } else {
        255
    };
    Some(ColorValue { r, g, b, a })
}

/// 解析整段或文本内包含的 `#rgb` / `#rgba` / `#rrggbb` / `#rrggbbaa`、`rgb(...)`、`rgba(...)`。
pub fn parse_color(text: &str) -> Option<ColorValue> {
    let s = text.trim();
    if let Some(c) = parse_color_exact(s) {
        return Some(c);
    }
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let prev_is_word = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if !prev_is_word && bytes[i] == b'#' {
            let mut end = i + 1;
            while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
                end += 1;
            }
            let next_is_word = end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
            if !next_is_word {
                if let Some(c) = parse_color_exact(&s[i..end]) {
                    return Some(c);
                }
            }
            i = end;
            continue;
        }
        if !prev_is_word && (bytes[i] == b'r' || bytes[i] == b'R') {
            let rest = &s[i..];
            let lower_prefix = rest.get(..5).map(str::to_ascii_lowercase);
            let is_rgb = lower_prefix.as_deref().is_some_and(|p| p.starts_with("rgb(") || p == "rgba(");
            if is_rgb {
                if let Some(close) = rest.find(')') {
                    if let Some(c) = parse_color_exact(&rest[..=close]) {
                        return Some(c);
                    }
                }
            }
        }
        // 按 UTF-8 字符边界前进，避免多字节字符 panic
        i += s[i..].chars().next().map_or(1, char::len_utf8);
    }
    None
}

/// Base64 编码（支持任意 UTF-8 字节）。
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((input.len() + 2) / 3 * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        out.push(TABLE[b0 >> 2] as char);
        out.push(TABLE[((b0 & 0x03) << 4) | (b1 >> 4)] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((b1 & 0x0f) << 2) | (b2 >> 6)] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[b2 & 0x3f] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Base64 解码为可读 UTF-8 文本（排除非法格式与控制字符误判）。
pub fn base64_decode_utf8(input: &str) -> Option<String> {
    let s = input.trim();
    if s.len() < 4 || s.len() % 4 != 0 || s.len() > 64 * 1024 {
        return None;
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks_exact(4) {
        let c0 = val(chunk[0])?;
        let c1 = val(chunk[1])?;
        out.push((c0 << 2) | (c1 >> 4));
        if chunk[2] != b'=' {
            let c2 = val(chunk[2])?;
            out.push((c1 << 4) | (c2 >> 2));
            if chunk[3] != b'=' {
                let c3 = val(chunk[3])?;
                out.push((c2 << 6) | c3);
            }
        } else if chunk[3] != b'=' {
            return None;
        }
    }
    if out.is_empty() || !out.iter().all(|&b| b >= 0x20 || b == b'\n' || b == b'\r' || b == b'\t' || b >= 0x80) {
        return None;
    }
    String::from_utf8(out).ok()
}

/// URL 百分号编码（RFC 3986 非保留字符保持原样，其余 UTF-8 字节编码为 %XX）。
pub fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// URL 百分号解码（仅当包含有效 %XX 字节且解码结果发生变化时返回 Some）。
pub fn url_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    if !bytes.contains(&b'%') {
        return None;
    }
    let hex = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut changed = false;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                changed = true;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    if !changed {
        return None;
    }
    String::from_utf8(out).ok().filter(|s| s != input)
}

/// 生成锐利像素风二维码 RGBA 位图（含 2 模块白边）。
pub fn qr_rgba(text: &str, target_size: u32) -> Option<(u32, u32, Vec<u8>)> {
    use qrcode::{Color as QrColor, QrCode};
    let code = QrCode::new(text.as_bytes()).ok()?;
    let modules = code.width();
    let quiet = 2usize;
    let total = modules + quiet * 2;
    let scale = (target_size as usize / total).max(1);
    let size = (total * scale) as u32;
    let bits: Vec<bool> = code.to_colors().into_iter().map(|c| c == QrColor::Dark).collect();
    let mut rgba = vec![255u8; (size * size * 4) as usize];
    for my in 0..modules {
        for mx in 0..modules {
            if !bits[my * modules + mx] {
                continue;
            }
            let ox = (mx + quiet) * scale;
            let oy = (my + quiet) * scale;
            for dy in 0..scale {
                for dx in 0..scale {
                    let idx = ((oy + dy) * size as usize + (ox + dx)) * 4;
                    rgba[idx] = 0;
                    rgba[idx + 1] = 0;
                    rgba[idx + 2] = 0;
                }
            }
        }
    }
    Some((size, size, rgba))
}

/// 将 RGBA 二维码保存为桌面 PNG（复用 flate2 + crc32fast，零额外依赖）。
pub fn save_qr_png(w: u32, h: u32, rgba: &[u8]) -> Result<PathBuf, String> {
    use flate2::write::ZlibEncoder;
    fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        let crc = crc32fast::hash(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    let stride = w as usize;
    let mut raw = Vec::with_capacity(h as usize * (1 + stride));
    for y in 0..h as usize {
        raw.push(0); // filter None
        let row_start = y * stride * 4;
        for x in 0..stride {
            raw.push(rgba[row_start + x * 4]);
        }
    }
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&raw).map_err(|e| e.to_string())?;
    let zdata = enc.finish().map_err(|e| e.to_string())?;

    let mut png = Vec::with_capacity(zdata.len() + 64);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 0, 0, 0, 0]); // 8-bit grayscale
    push_chunk(&mut png, b"IHDR", &ihdr);
    push_chunk(&mut png, b"IDAT", &zdata);
    push_chunk(&mut png, b"IEND", &[]);

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let dir = std::env::var_os("USERPROFILE")
        .map(|u| PathBuf::from(u).join("Desktop"))
        .filter(|p| p.exists())
        .unwrap_or_else(data_dir);
    let path = dir.join(format!("QuickFile_QR_{ts}.png"));
    fs::write(&path, &png).map_err(|e| e.to_string())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_pin_and_limit() {
        let mut h = ClipboardHistory::default();
        assert!(!h.record("   \n\t".into(), 10));
        assert!(h.record("a".into(), 3));
        assert!(h.record("b".into(), 3));
        assert!(h.toggle_pin(1)); // pin "a"
        assert_eq!(h.items[0].text, "a");
        assert!(h.items[0].pinned);
        assert!(h.record("c".into(), 3));
        assert_eq!(h.items.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(), vec!["a", "c", "b"]);
        assert!(h.record("d".into(), 3));
        assert_eq!(h.items.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(), vec!["a", "d", "c"]);
        assert!(h.record("c".into(), 3));
        assert_eq!(h.items.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(), vec!["a", "c", "d"]);
    }
}
