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
