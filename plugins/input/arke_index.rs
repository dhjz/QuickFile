#![allow(dead_code)]
//! 直接兼容并复用 Koimsurai/Arke 的二进制索引文件（ARKEIDX8 / ARKEIDX9）。
//! 参考 docs/arke_index_analysis.md：
//! - 扫描 arke_data_dir 下所有 index*.bin（支持多盘多个索引文件）
//! - 零字符串拷贝加载：列式 Node(8B: up + name_off) + 去重 UTF-8 名字池
//! - 同款 32-bit 字符掩码 Needle 一指令拒绝 + 仅对 Top-K 赢家回溯拼完整路径

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

use super::config::FileSortMode;

pub const NO_PARENT: u32 = 0x0FFF_FFFF;
pub const PARENT_MASK: u32 = 0x0FFF_FFFF;
pub const FLAG_DIR: u8 = 1;
pub const FLAG_HIDDEN: u8 = 2;

/// 末尾元数据扩展段魔数（不破坏原有 ARKEIDX8 头部与 nodes 布局）
pub const META_MAGIC: &[u8; 8] = b"OIMETA01";
/// >= 4GiB-1 的大文件在 sizes 列中使用的哨兵值
pub const SIZE_BIG_SENTINEL: u32 = u32::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FileSizeFilter {
    #[default]
    Any,
    Range0To5MB,
    Range0To10MB,
    Gt1MB,
    Gt10MB,
    Gt100MB,
    Gt1GB,
    Empty,
}

impl FileSizeFilter {
    pub const ALL: [FileSizeFilter; 8] = [
        FileSizeFilter::Any,
        FileSizeFilter::Range0To5MB,
        FileSizeFilter::Range0To10MB,
        FileSizeFilter::Gt1MB,
        FileSizeFilter::Gt10MB,
        FileSizeFilter::Gt100MB,
        FileSizeFilter::Gt1GB,
        FileSizeFilter::Empty,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FileSizeFilter::Any => "大小",
            FileSizeFilter::Range0To5MB => "0-5M",
            FileSizeFilter::Range0To10MB => "0-10M",
            FileSizeFilter::Gt1MB => ">1 MB",
            FileSizeFilter::Gt10MB => ">10 MB",
            FileSizeFilter::Gt100MB => ">100 MB",
            FileSizeFilter::Gt1GB => ">1 GB",
            FileSizeFilter::Empty => "空文件",
        }
    }

    pub fn menu_label(self) -> &'static str {
        match self {
            FileSizeFilter::Any => "不限大小",
            FileSizeFilter::Range0To5MB => "0 - 5 MB",
            FileSizeFilter::Range0To10MB => "0 - 10 MB",
            FileSizeFilter::Gt1MB => "大于 1 MB",
            FileSizeFilter::Gt10MB => "大于 10 MB",
            FileSizeFilter::Gt100MB => "大于 100 MB",
            FileSizeFilter::Gt1GB => "大于 1 GB",
            FileSizeFilter::Empty => "空文件",
        }
    }

    #[inline]
    pub fn matches(self, size: Option<u64>, is_dir: bool) -> bool {
        if self == FileSizeFilter::Any {
            return true;
        }
        if is_dir {
            return false;
        }
        let Some(sz) = size else {
            return false;
        };
        const MB: u64 = 1024 * 1024;
        match self {
            FileSizeFilter::Any => true,
            FileSizeFilter::Range0To5MB => sz <= 5 * MB,
            FileSizeFilter::Range0To10MB => sz <= 10 * MB,
            FileSizeFilter::Gt1MB => sz > MB,
            FileSizeFilter::Gt10MB => sz > 10 * MB,
            FileSizeFilter::Gt100MB => sz > 100 * MB,
            FileSizeFilter::Gt1GB => sz > 1024 * MB,
            FileSizeFilter::Empty => sz == 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FileTimeFilter {
    #[default]
    Any,
    Today,
    ThisWeek,
    ThisMonth,
    ThisYear,
}

impl FileTimeFilter {
    pub const ALL: [FileTimeFilter; 5] = [
        FileTimeFilter::Any,
        FileTimeFilter::Today,
        FileTimeFilter::ThisWeek,
        FileTimeFilter::ThisMonth,
        FileTimeFilter::ThisYear,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FileTimeFilter::Any => "日期",
            FileTimeFilter::Today => "今天",
            FileTimeFilter::ThisWeek => "本周",
            FileTimeFilter::ThisMonth => "本月",
            FileTimeFilter::ThisYear => "今年",
        }
    }

    pub fn menu_label(self) -> &'static str {
        match self {
            FileTimeFilter::Any => "不限时间",
            FileTimeFilter::Today => "今天",
            FileTimeFilter::ThisWeek => "本周",
            FileTimeFilter::ThisMonth => "本月",
            FileTimeFilter::ThisYear => "今年",
        }
    }

    pub fn min_unix_secs(self) -> Option<i64> {
        if self == FileTimeFilter::Any {
            return None;
        }
        let now = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_secs() as i64;
        // 以本地 0 点对齐（UTC+8 偏移或按 Windows 系统本地时间推算）
        let day_secs = local_seconds_since_midnight().unwrap_or((now + 8 * 3600).rem_euclid(86400));
        let today_start = now - day_secs;
        match self {
            FileTimeFilter::Any => None,
            FileTimeFilter::Today => Some(today_start),
            FileTimeFilter::ThisWeek => Some(today_start - 6 * 86400),
            FileTimeFilter::ThisMonth => Some(today_start - 29 * 86400),
            FileTimeFilter::ThisYear => Some(today_start - 364 * 86400),
        }
    }
}

fn local_seconds_since_midnight() -> Option<i64> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        use windows_sys::Win32::System::SystemInformation::GetLocalTime;
        let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
        unsafe { GetLocalTime(&mut st) };
        Some(i64::from(st.wHour) * 3600 + i64::from(st.wMinute) * 60 + i64::from(st.wSecond))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FileCategory {
    #[default]
    All,
    Apps,
    Docs,
    Images,
    Video,
    Audio,
    Code,
}

impl FileCategory {
    pub const ALL: [FileCategory; 7] = [
        FileCategory::All,
        FileCategory::Apps,
        FileCategory::Docs,
        FileCategory::Images,
        FileCategory::Video,
        FileCategory::Audio,
        FileCategory::Code,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FileCategory::All => "全部",
            FileCategory::Apps => "应用",
            FileCategory::Docs => "文档",
            FileCategory::Images => "图片",
            FileCategory::Video => "视频",
            FileCategory::Audio => "音频",
            FileCategory::Code => "代码",
        }
    }

    #[inline]
    pub fn matches(self, name: &str, is_dir: bool) -> bool {
        if self == FileCategory::All {
            return true;
        }
        if is_dir {
            return false;
        }
        let Some(dot) = name.rfind('.') else {
            return false;
        };
        let ext = &name[dot + 1..];
        if ext.is_empty() || ext.len() > 10 {
            return false;
        }
        let ext_lower = ext.to_ascii_lowercase();
        match self {
            FileCategory::All => true,
            FileCategory::Apps => matches!(
                ext_lower.as_str(),
                "exe" | "lnk" | "msi" | "bat" | "cmd" | "ps1" | "com" | "appx" | "msix"
            ),
            FileCategory::Docs => matches!(
                ext_lower.as_str(),
                "pdf"
                    | "doc"
                    | "docx"
                    | "xls"
                    | "xlsx"
                    | "ppt"
                    | "pptx"
                    | "txt"
                    | "md"
                    | "csv"
                    | "rtf"
                    | "odt"
                    | "ods"
                    | "odp"
                    | "epub"
            ),
            FileCategory::Images => matches!(
                ext_lower.as_str(),
                "png"
                    | "jpg"
                    | "jpeg"
                    | "gif"
                    | "webp"
                    | "bmp"
                    | "ico"
                    | "svg"
                    | "tif"
                    | "tiff"
                    | "heic"
                    | "avif"
            ),
            FileCategory::Video => matches!(
                ext_lower.as_str(),
                "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" | "m4v" | "mpg" | "mpeg"
            ),
            FileCategory::Audio => matches!(
                ext_lower.as_str(),
                "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" | "wma" | "opus" | "ape" | "mid" | "midi"
            ),
            FileCategory::Code => matches!(
                ext_lower.as_str(),
                "rs" | "py"
                    | "js"
                    | "ts"
                    | "jsx"
                    | "tsx"
                    | "go"
                    | "java"
                    | "kt"
                    | "c"
                    | "cpp"
                    | "h"
                    | "hpp"
                    | "cs"
                    | "json"
                    | "toml"
                    | "yaml"
                    | "yml"
                    | "xml"
                    | "html"
                    | "css"
                    | "scss"
                    | "sql"
                    | "sh"
                    | "vue"
                    | "svelte"
            ),
        }
    }
}

const MASK_DIGIT: u32 = 1 << 26;
const MASK_NON_ASCII: u32 = 1 << 27;
const MASK_DOT: u32 = 1 << 28;
const MASK_UNDER: u32 = 1 << 29;
const MASK_DASH: u32 = 1 << 30;

#[derive(Clone, Copy)]
#[repr(C)]
pub struct ArkeNode {
    pub up: u32,
    pub name: u32,
}

impl ArkeNode {
    #[inline]
    pub fn parent(self) -> u32 {
        self.up & PARENT_MASK
    }

    #[inline]
    pub fn flags(self) -> u8 {
        (self.up >> 28) as u8
    }

    #[inline]
    pub fn is_dir(self) -> bool {
        self.flags() & FLAG_DIR != 0
    }

    #[inline]
    pub fn is_hidden(self) -> bool {
        self.flags() & FLAG_HIDDEN != 0
    }
}

pub struct ArkeHit {
    pub name: String,
    pub dir: String,
    pub is_dir: bool,
    pub score: i32,
    pub size: Option<u64>,
    pub mtime: Option<i64>,
}

pub struct FileMap {
    ptr: *const u8,
    len: usize,
    mapping: windows_sys::Win32::Foundation::HANDLE,
    file: windows_sys::Win32::Foundation::HANDLE,
}

// 只读文件映射（PAGE_READONLY / FILE_MAP_READ），可安全跨线程共享读取。
unsafe impl Send for FileMap {}
unsafe impl Sync for FileMap {}

impl FileMap {
    pub fn open_readonly(path: &Path) -> Result<Self, String> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, GetFileSizeEx, OPEN_EXISTING,
        };
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY,
        };

        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        unsafe {
            // 共享读写删，避免阻止 Arke 自己更新/替换 index*.bin
            let file = CreateFileW(
                wide.as_ptr(),
                0x8000_0000, // GENERIC_READ
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            );
            if file == INVALID_HANDLE_VALUE || file.is_null() {
                return Err("CreateFileW 打开失败".to_string());
            }

            let mut size: i64 = 0;
            if GetFileSizeEx(file, &mut size) == 0 || size <= 0 {
                CloseHandle(file);
                return Err("GetFileSizeEx 失败或文件为空".to_string());
            }

            let mapping = CreateFileMappingW(
                file,
                std::ptr::null(),
                PAGE_READONLY,
                0,
                0,
                std::ptr::null(),
            );
            if mapping.is_null() {
                CloseHandle(file);
                return Err("CreateFileMappingW 失败".to_string());
            }

            let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
            if view.Value.is_null() {
                CloseHandle(mapping);
                CloseHandle(file);
                return Err("MapViewOfFile 失败".to_string());
            }

            Ok(Self {
                ptr: view.Value as *const u8,
                len: size as usize,
                mapping,
                file,
            })
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for FileMap {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        unsafe {
            if !self.ptr.is_null() {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.ptr as *mut _,
                });
            }
            if !self.mapping.is_null() {
                CloseHandle(self.mapping);
            }
            if !self.file.is_null() {
                CloseHandle(self.file);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct MetaOffsets {
    sizes_start: usize,
    mtimes_start: usize,
    big_count: usize,
    big_ids_start: usize,
    big_sizes_start: usize,
}

#[derive(Debug, Clone)]
struct DeltaEntry {
    parent_id: u32,
    name: String,
    is_dir: bool,
    is_hidden: bool,
    size: Option<u64>,
    mtime: Option<i64>,
}

#[derive(Default)]
struct ArkeDelta {
    /// 被 OP7/OP9 删除或被 OP6/OP8 覆盖替换的 base node id
    gone: HashSet<u32>,
    /// 最新的新增/更新条目（仅保留有效项）
    entries: Vec<DeltaEntry>,
}

impl ArkeDelta {
    fn companion_path(index_path: &Path) -> Option<PathBuf> {
        let name = index_path.file_name()?.to_str()?;
        let lower = name.to_lowercase();
        let stem = if lower.ends_with(".alt.bin") {
            &name[..name.len() - ".alt.bin".len()]
        } else if lower.ends_with(".bin") {
            &name[..name.len() - ".bin".len()]
        } else {
            return None;
        };
        Some(index_path.with_file_name(format!("{stem}.delta")))
    }

    fn load_file(path: &Path) -> Option<Self> {
        let data = fs::read(path).ok()?;
        if data.len() < 0x18 || &data[0..8] != b"ARKEDLT3" {
            return None;
        }
        let hdr_len = read_u32(&data, 0x14).ok()? as usize;
        let mut pos = 0x18usize.checked_add(hdr_len)?;
        if pos > data.len() {
            return None;
        }

        let mut gone: HashSet<u32> = HashSet::new();
        // 按 base_id（非 MAX）或 (parent_id, name) 折叠最新状态
        let mut by_base: HashMap<u32, usize> = HashMap::new();
        let mut by_key: HashMap<(u32, String), usize> = HashMap::new();
        let mut entries: Vec<Option<DeltaEntry>> = Vec::new();

        while pos + 8 <= data.len() {
            let len = read_u32(&data, pos + 4).ok()? as usize;
            pos += 8;
            if len == 0 || pos + len > data.len() {
                break;
            }
            let p = &data[pos..pos + len];
            pos += len;

            match p[0] {
                6 if p.len() >= 28 => {
                    let parent_id = u32::from_le_bytes([p[1], p[2], p[3], p[4]]);
                    let base_id = u32::from_le_bytes([p[5], p[6], p[7], p[8]]);
                    let flags = p[9];
                    let sz = u64::from_le_bytes([
                        p[12], p[13], p[14], p[15], p[16], p[17], p[18], p[19],
                    ]);
                    let mt = u32::from_le_bytes([p[20], p[21], p[22], p[23]]);
                    let nlen = u32::from_le_bytes([p[24], p[25], p[26], p[27]]) as usize;
                    if 28 + nlen > p.len() {
                        continue;
                    }
                    let Ok(name_str) = std::str::from_utf8(&p[28..28 + nlen]) else {
                        continue;
                    };
                    let is_dir = flags & FLAG_DIR != 0;
                    let is_hidden = flags & FLAG_HIDDEN != 0;
                    let entry = DeltaEntry {
                        parent_id,
                        name: name_str.to_string(),
                        is_dir,
                        is_hidden,
                        size: if is_dir { None } else { Some(sz) },
                        mtime: if mt > 0 { Some(i64::from(mt)) } else { None },
                    };
                    if base_id != u32::MAX {
                        gone.insert(base_id);
                        if let Some(&idx) = by_base.get(&base_id) {
                            entries[idx] = Some(entry);
                        } else {
                            let idx = entries.len();
                            entries.push(Some(entry));
                            by_base.insert(base_id, idx);
                        }
                    } else {
                        let key = (parent_id, entry.name.clone());
                        if let Some(&idx) = by_key.get(&key) {
                            entries[idx] = Some(entry);
                        } else {
                            let idx = entries.len();
                            entries.push(Some(entry));
                            by_key.insert(key, idx);
                        }
                    }
                }
                7 | 9 if p.len() >= 5 => {
                    let target = u32::from_le_bytes([p[1], p[2], p[3], p[4]]);
                    if target != u32::MAX {
                        gone.insert(target);
                        if let Some(idx) = by_base.remove(&target) {
                            entries[idx] = None;
                        }
                    }
                }
                8 if p.len() >= 31 => {
                    let parent_id = u32::from_le_bytes([p[1], p[2], p[3], p[4]]);
                    let base_id = u32::from_le_bytes([p[5], p[6], p[7], p[8]]);
                    let flags = p[9];
                    let sz = u64::from_le_bytes([
                        p[11], p[12], p[13], p[14], p[15], p[16], p[17], p[18],
                    ]);
                    let mt = u64::from_le_bytes([
                        p[19], p[20], p[21], p[22], p[23], p[24], p[25], p[26],
                    ]);
                    let nlen = u32::from_le_bytes([p[27], p[28], p[29], p[30]]) as usize;
                    if 31 + nlen > p.len() {
                        continue;
                    }
                    let Ok(name_str) = std::str::from_utf8(&p[31..31 + nlen]) else {
                        continue;
                    };
                    let is_dir = flags & FLAG_DIR != 0;
                    let is_hidden = flags & FLAG_HIDDEN != 0;
                    let entry = DeltaEntry {
                        parent_id,
                        name: name_str.to_string(),
                        is_dir,
                        is_hidden,
                        size: if is_dir { None } else { Some(sz) },
                        mtime: if mt > 0 { Some(mt as i64) } else { None },
                    };
                    if base_id != u32::MAX {
                        gone.insert(base_id);
                        if let Some(&idx) = by_base.get(&base_id) {
                            entries[idx] = Some(entry);
                        } else {
                            let idx = entries.len();
                            entries.push(Some(entry));
                            by_base.insert(base_id, idx);
                        }
                    } else {
                        let key = (parent_id, entry.name.clone());
                        if let Some(&idx) = by_key.get(&key) {
                            entries[idx] = Some(entry);
                        } else {
                            let idx = entries.len();
                            entries.push(Some(entry));
                            by_key.insert(key, idx);
                        }
                    }
                }
                _ => {}
            }
        }

        Some(Self {
            gone,
            entries: entries.into_iter().flatten().collect(),
        })
    }
}

pub struct ArkeIndex {
    pub source_name: String,
    map: FileMap,
    pool_start: usize,
    pool_len: usize,
    nodes_start: usize,
    node_count: usize,
    meta: Option<MetaOffsets>,
    delta: Option<ArkeDelta>,
}

pub struct ArkeIndexSet {
    pub indexes: Vec<ArkeIndex>,
    pub load_ms: u64,
    pub total_nodes: usize,
    pub total_bytes: u64,
    pub has_meta: bool,
}

impl ArkeIndexSet {
    /// 扫描 arke_data_dir 下所有 *.bin 索引文件（优先 index*.bin），兼容 ARKEIDX8 / ARKEIDX9。
    pub fn load_dir(dir: &Path) -> Result<Self, String> {
        let start = Instant::now();
        let rd = fs::read_dir(dir).map_err(|e| format!("无法读取 arke_data_dir: {e}"))?;

        let mut files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                if !p.is_file() {
                    return false;
                }
                let name = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                name.starts_with("index") && name.ends_with(".bin")
            })
            .collect();
        files.sort();

        if files.is_empty() {
            return Err("未在 arke_data_dir 中找到 index*.bin 文件".to_string());
        }

        let mut indexes = Vec::new();
        let mut total_nodes = 0usize;
        let mut total_bytes = 0u64;
        let mut has_meta = true;

        for path in files {
            match ArkeIndex::load_file(&path) {
                Ok(idx) => {
                    total_nodes += idx.node_count;
                    total_bytes += idx.map.as_slice().len() as u64;
                    if idx.meta.is_none() {
                        has_meta = false;
                    }
                    crate::log::info(format!(
                        "已 mmap Arke 索引: {} ({} 节点, {} 字节文件映射, 元数据={}, 0 堆拷贝)",
                        idx.source_name,
                        idx.node_count,
                        idx.map.as_slice().len(),
                        if idx.meta.is_some() { "有" } else { "无/回退实时读取" }
                    ));
                    indexes.push(idx);
                }
                Err(e) => {
                    crate::log::warn(format!("跳过无效 Arke 索引 {:?}: {e}", path));
                }
            }
        }

        if indexes.is_empty() {
            return Err("所有 index*.bin 文件均无法解析".to_string());
        }

        Ok(Self {
            indexes,
            load_ms: start.elapsed().as_millis() as u64,
            total_nodes,
            total_bytes,
            has_meta,
        })
    }

    #[cfg(test)]
    pub fn search(&self, query: &str, limit: usize) -> Vec<ArkeHit> {
        self.search_filtered(
            query,
            FileCategory::All,
            FileSizeFilter::Any,
            FileTimeFilter::Any,
            FileSortMode::MtimeDesc,
            limit,
        )
    }

    pub fn search_filtered(
        &self,
        query: &str,
        category: FileCategory,
        size_filter: FileSizeFilter,
        time_filter: FileTimeFilter,
        sort: FileSortMode,
        limit: usize,
    ) -> Vec<ArkeHit> {
        if limit == 0 {
            return Vec::new();
        }
        let q_trim = query.trim();
        if q_trim.is_empty() {
            return Vec::new();
        }

        let (compiled_re, re_mask, re_lit) = match parse_query_regex(q_trim) {
            Some(x) => (Some(x.0), x.1, x.2),
            None => (None, 0, None),
        };
        if compiled_re.is_none()
            && (q_trim.starts_with("r:")
                || q_trim.starts_with("rg:")
                || q_trim.starts_with("re:")
                || q_trim.starts_with("regex:"))
        {
            // 正则尚未写完或语法无效时返回空结果，避免把 "r:xxx" 当普通字面量搜
            return Vec::new();
        }
        let q_lower = q_trim.to_lowercase();
        let tokens: Vec<&str> = q_lower.split_whitespace().collect();
        if compiled_re.is_none() && tokens.is_empty() {
            return Vec::new();
        }

        let need_mask = if compiled_re.is_some() {
            re_mask
        } else {
            query_char_mask(&q_lower)
        };
        let min_mtime = time_filter.min_unix_secs();
        let fallback_mode = !self.has_meta;
        let per_index_limit = if fallback_mode {
            limit.saturating_mul(4).max(320).min(800)
        } else {
            limit
        };

        let mut all_hits = Vec::new();
        if self.indexes.len() >= 2 {
            let per_idx_hits: Vec<Vec<ArkeHit>> = std::thread::scope(|s| {
                let handles: Vec<_> = self
                    .indexes
                    .iter()
                    .map(|idx| {
                        let tokens_ref = &tokens;
                        let re_ref = compiled_re.as_ref();
                        let lit_ref = re_lit.as_deref();
                        s.spawn(move || {
                            idx.search_one(
                                tokens_ref,
                                re_ref,
                                need_mask,
                                lit_ref,
                                category,
                                size_filter,
                                min_mtime,
                                sort,
                                per_index_limit,
                            )
                        })
                    })
                    .collect();
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });
            for mut local in per_idx_hits {
                all_hits.append(&mut local);
            }
        } else if let Some(idx) = self.indexes.first() {
            all_hits = idx.search_one(
                &tokens,
                compiled_re.as_ref(),
                need_mask,
                re_lit.as_deref(),
                category,
                size_filter,
                min_mtime,
                sort,
                per_index_limit,
            );
        }

        // 若索引缺少元数据列，回退对候选集实时读取 fs::metadata 并应用大小/时间过滤
        if fallback_mode {
            for h in &mut all_hits {
                if h.size.is_none() || h.mtime.is_none() {
                    let full = Path::new(&h.dir).join(&h.name);
                    if let Ok(m) = fs::metadata(&full) {
                        if !h.is_dir && h.size.is_none() {
                            h.size = Some(m.len());
                        }
                        if h.mtime.is_none() {
                            h.mtime = m
                                .modified()
                                .ok()
                                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                                .map(|d| d.as_secs() as i64);
                        }
                    }
                }
            }
            if size_filter != FileSizeFilter::Any || min_mtime.is_some() {
                all_hits.retain(|h| {
                    size_filter.matches(h.size, h.is_dir)
                        && match min_mtime {
                            Some(min_t) => h.mtime.map(|t| t >= min_t).unwrap_or(false),
                            None => true,
                        }
                });
            }
        }

        all_hits.sort_unstable_by(|a, b| {
            cmp_hits(
                sort,
                a.is_dir,
                a.size,
                a.mtime,
                a.score,
                a.name.len(),
                b.is_dir,
                b.size,
                b.mtime,
                b.score,
                b.name.len(),
            )
        });
        all_hits.truncate(limit);
        all_hits
    }
}

impl ArkeIndex {
    fn load_file(path: &Path) -> Result<Self, String> {
        let map = FileMap::open_readonly(path)?;
        let data = map.as_slice();
        if data.len() < 0x90 {
            return Err("文件过小".to_string());
        }
        let magic = &data[0..8];
        if magic != b"ARKEIDX8" && magic != b"ARKEIDX9" {
            return Err(format!("不支持的魔数: {:?}", String::from_utf8_lossy(magic)));
        }

        // 读取 header 中动态 root 列表以定位 meta_off / pool_start（兼容不同盘符数量与 ARKEIDX8 / ARKEIDX9）
        let root_count = read_u32(data, 0x14)? as usize;
        let mut cur = 0x18usize;
        let mut first_root: &[u8] = &[];
        for ri in 0..root_count {
            let rlen = read_u32(data, cur)? as usize;
            let rstart = cur + 4;
            let rend = rstart.checked_add(rlen).ok_or("root 列表越界")?;
            if rend > data.len() {
                return Err("root 字符串越界".to_string());
            }
            if ri == 0 {
                first_root = &data[rstart..rend];
            }
            cur = rend;
        }

        // 定位 meta_off（依次含 pool_len/node_count/big_count/name_count/mark_count 共 0x30 字节）与 pool_start = meta_off + 0x30。
        // 通过校验「pool 首条名字恰好等于 first_root 且各列总长度不超过文件末尾」精确匹配任何盘符数量的 ARKEIDX8/ARKEIDX9。
        let try_layout = |mo: usize| -> Option<(usize, usize, usize, usize)> {
            let ps = mo.checked_add(0x30)?;
            if ps + 6 > data.len() {
                return None;
            }
            let pl = read_u64(data, mo).ok()? as usize;
            let nc = read_u64(data, mo + 8).ok()? as usize;
            if pl == 0 || nc == 0 {
                return None;
            }
            let nodes_st = align8(ps.checked_add(pl)?);
            let nodes_ed = nodes_st.checked_add(nc.checked_mul(8)?)?;
            if nodes_ed > data.len() {
                return None;
            }
            if !first_root.is_empty() && first_root.len() < 0x7F {
                let name_len = data[ps + 5] as usize;
                if name_len != first_root.len()
                    || ps + 6 + name_len > data.len()
                    || &data[ps + 6..ps + 6 + name_len] != first_root
                {
                    return None;
                }
            }
            Some((mo, ps, pl, nc))
        };

        let mut found = None;
        let scan_start = align8(cur);
        let scan_end = scan_start.saturating_add(0x80).min(data.len().saturating_sub(0x30));
        let mut cand = scan_start;
        while cand <= scan_end {
            if let Some(hit) = try_layout(cand) {
                found = Some(hit);
                break;
            }
            cand += 8;
        }
        // 兜底：仍尝试标准 0x60 固定布局（兼容自建索引等无首根约束情况）
        let (meta_off, pool_start, pool_len, node_count) = found
            .or_else(|| {
                if cur <= 0x60 && data.len() >= 0x90 {
                    let pl = read_u64(data, 0x60).ok()? as usize;
                    let nc = read_u64(data, 0x68).ok()? as usize;
                    if pl > 0 && nc > 0 && 0x90usize.saturating_add(pl) <= data.len() {
                        return Some((0x60usize, 0x90usize, pl, nc));
                    }
                }
                None
            })
            .ok_or_else(|| "ARKEIDX 头部 pool/node 字段异常".to_string())?;

        let nodes_start = align8(pool_start + pool_len);
        let nodes_bytes = node_count
            .checked_mul(8)
            .ok_or("node_count 溢出")?;
        let nodes_end = nodes_start
            .checked_add(nodes_bytes)
            .ok_or("nodes 段越界")?;
        if nodes_end > data.len() {
            return Err(format!(
                "nodes 段超出文件末尾: {nodes_end} > {}",
                data.len()
            ));
        }

        let source_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("index.bin")
            .to_string();

        let meta = parse_meta_trailer(data, nodes_end, node_count)
            .or_else(|| parse_native_arke_meta(data, meta_off, nodes_end, node_count));
        let delta = ArkeDelta::companion_path(path)
            .filter(|dp| dp.is_file())
            .and_then(|dp| ArkeDelta::load_file(&dp));
        if let Some(ref d) = delta {
            crate::log::info(format!(
                "已加载伴随增量 {:?}: {} 项变更, {} 项覆盖/删除",
                ArkeDelta::companion_path(path),
                d.entries.len(),
                d.gone.len()
            ));
        }

        Ok(Self {
            source_name,
            map,
            pool_start,
            pool_len,
            nodes_start,
            node_count,
            meta,
            delta,
        })
    }

    #[inline]
    fn size_at(&self, id: usize, is_dir: bool) -> Option<u64> {
        if is_dir {
            return None;
        }
        let m = self.meta?;
        let data = self.map.as_slice();
        let off = m.sizes_start + id * 4;
        if off + 4 > data.len() {
            return None;
        }
        let raw = u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]);
        if raw != SIZE_BIG_SENTINEL {
            return Some(u64::from(raw));
        }
        // 大文件表二分查找
        let target = id as u32;
        let mut lo = 0usize;
        let mut hi = m.big_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let ioff = m.big_ids_start + mid * 4;
            let bid =
                u32::from_le_bytes([data[ioff], data[ioff + 1], data[ioff + 2], data[ioff + 3]]);
            match bid.cmp(&target) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => {
                    let soff = m.big_sizes_start + mid * 8;
                    if soff + 8 > data.len() {
                        return None;
                    }
                    return Some(u64::from_le_bytes([
                        data[soff],
                        data[soff + 1],
                        data[soff + 2],
                        data[soff + 3],
                        data[soff + 4],
                        data[soff + 5],
                        data[soff + 6],
                        data[soff + 7],
                    ]));
                }
            }
        }
        None
    }

    #[inline]
    fn mtime_at(&self, id: usize) -> Option<i64> {
        let m = self.meta?;
        let data = self.map.as_slice();
        let off = m.mtimes_start + id * 4;
        if off + 4 > data.len() {
            return None;
        }
        let raw = u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]);
        if raw == 0 {
            None
        } else {
            Some(i64::from(raw))
        }
    }

    #[inline]
    fn node_at(&self, id: usize) -> Option<ArkeNode> {
        if id >= self.node_count {
            return None;
        }
        let data = self.map.as_slice();
        let off = self.nodes_start + id * 8;
        let up = u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]);
        let name =
            u32::from_le_bytes([data[off + 4], data[off + 5], data[off + 6], data[off + 7]]);
        Some(ArkeNode { up, name })
    }

    /// 按名字池偏移直接读取 (char_mask, name_str)。
    #[inline]
    fn entry_at(&self, off: u32) -> Option<(u32, &str)> {
        let data = self.map.as_slice();
        let pool = &data[self.pool_start..self.pool_start + self.pool_len];
        let p = off as usize;
        if p + 6 > pool.len() {
            return None;
        }
        let mut mask = 0u32;
        for k in 0..5 {
            let v = (pool[p + k] & 0x7F) as u32;
            mask |= v << (k * 7);
        }
        let len_b = pool[p + 5] as usize;
        let (name_start, name_len) = if len_b < 0x7F {
            (p + 6, len_b)
        } else {
            // 极长文件名：3 字节前缀
            if p + 8 > pool.len() {
                return None;
            }
            let hi = (pool[p + 6] & 0x7F) as usize;
            let lo = (pool[p + 7] & 0x7F) as usize;
            (p + 8, (hi << 7) | lo)
        };
        let end = name_start + name_len;
        if end > pool.len() {
            return None;
        }
        let name = std::str::from_utf8(&pool[name_start..end]).ok()?;
        // 拒绝包含控制字符（\0/\r/\n/\t 等）的异常名字池切片，防止脏数据拖死 UI 排版
        if name.is_empty() || name.bytes().any(|b| b < 0x20 || b == 0x7F) {
            return None;
        }
        Some((mask, name))
    }

    #[allow(clippy::too_many_arguments)]
    fn search_one(
        &self,
        tokens: &[&str],
        regex: Option<&regex_lite::Regex>,
        need_mask: u32,
        req_lit: Option<&str>,
        category: FileCategory,
        size_filter: FileSizeFilter,
        min_mtime: Option<i64>,
        sort: FileSortMode,
        limit: usize,
    ) -> Vec<ArkeHit> {
        struct Cand {
            id: u32,
            is_dir: bool,
            size: Option<u64>,
            mtime: Option<i64>,
            score: i32,
            name_len: u16,
        }

        let has_meta = self.meta.is_some();
        let use_meta_sort = has_meta;
        let mut top: Vec<Cand> = Vec::with_capacity(limit + 1);
        let mut worst_key: Option<(bool, Option<u64>, Option<i64>, i32, usize)> = None;
        // 4096 槽位直映射缓存（零堆分配），避免同名文件在不同目录重复执行正则/评分
        // key: name_off, val: (matched_flag | score, name_len, mf, md)
        const CACHE_SIZE: usize = 4096;
        const CACHE_MASK: usize = CACHE_SIZE - 1;
        let mut cache: Vec<(u32, Option<(i32, u16, bool, bool)>)> = vec![(u32::MAX, None); CACHE_SIZE];

        for id in 0..self.node_count {
            if let Some(ref d) = self.delta {
                if d.gone.contains(&(id as u32)) {
                    continue;
                }
            }
            let Some(node) = self.node_at(id) else {
                continue;
            };
            // 跳过隐藏文件（根目录除外）
            if node.is_hidden() && node.parent() != NO_PARENT {
                continue;
            }
            let is_dir = node.is_dir();

            let cidx = (((node.name >> 2) ^ (node.name >> 14)) as usize) & CACHE_MASK;
            let (score, name_len) = if cache[cidx].0 == node.name {
                match cache[cidx].1 {
                    Some((s, nl, mf, md)) => {
                        if (is_dir && !md) || (!is_dir && !mf) {
                            continue;
                        }
                        (s, nl)
                    }
                    None => continue,
                }
            } else {
                let Some((mask, name)) = self.entry_at(node.name) else {
                    cache[cidx] = (node.name, None);
                    continue;
                };
                // 一指令字符掩码拒绝（对无非 ASCII 文件安全；正则同时使用字面量子串预筛）
                if need_mask != 0 && mask & MASK_NON_ASCII == 0 && (mask & need_mask) != need_mask {
                    cache[cidx] = (node.name, None);
                    continue;
                }
                if let Some(lit) = req_lit {
                    if !name.contains(lit) {
                        cache[cidx] = (node.name, None);
                        continue;
                    }
                }
                let mf = category.matches(name, false);
                let md = category.matches(name, true);
                if !mf && !md {
                    cache[cidx] = (node.name, None);
                    continue;
                }
                let Some(s) = match_score(name, tokens, regex) else {
                    cache[cidx] = (node.name, None);
                    continue;
                };
                let nl = name.len().min(u16::MAX as usize) as u16;
                cache[cidx] = (node.name, Some((s, nl, mf, md)));
                if (is_dir && !md) || (!is_dir && !mf) {
                    continue;
                }
                (s, nl)
            };

            let final_score = if is_dir { score } else { score + 30 };
            let (size, mtime) = if use_meta_sort {
                (self.size_at(id, is_dir), self.mtime_at(id))
            } else {
                (None, None)
            };

            if use_meta_sort {
                if !size_filter.matches(size, is_dir) {
                    continue;
                }
                if let Some(min_t) = min_mtime {
                    if mtime.map(|t| t < min_t).unwrap_or(true) {
                        continue;
                    }
                }
            }

            if top.len() >= limit {
                if let Some((wd, ws, wm, wsc, wnl)) = worst_key {
                    let ord = if use_meta_sort {
                        cmp_hits(sort, is_dir, size, mtime, final_score, name_len as usize, wd, ws, wm, wsc, wnl)
                    } else {
                        wsc.cmp(&final_score).then_with(|| (name_len as usize).cmp(&wnl))
                    };
                    if ord != Ordering::Less {
                        continue;
                    }
                }
            }

            top.push(Cand {
                id: id as u32,
                is_dir,
                size,
                mtime,
                score: final_score,
                name_len,
            });
            if top.len() > limit * 2 {
                if use_meta_sort {
                    top.sort_unstable_by(|a, b| {
                        cmp_hits(
                            sort,
                            a.is_dir,
                            a.size,
                            a.mtime,
                            a.score,
                            a.name_len as usize,
                            b.is_dir,
                            b.size,
                            b.mtime,
                            b.score,
                            b.name_len as usize,
                        )
                    });
                } else {
                    top.sort_unstable_by(|a, b| {
                        b.score.cmp(&a.score).then_with(|| a.name_len.cmp(&b.name_len))
                    });
                }
                top.truncate(limit);
                worst_key = top
                    .last()
                    .map(|c| (c.is_dir, c.size, c.mtime, c.score, c.name_len as usize));
            }
        }

        if use_meta_sort {
            top.sort_unstable_by(|a, b| {
                cmp_hits(
                    sort,
                    a.is_dir,
                    a.size,
                    a.mtime,
                    a.score,
                    a.name_len as usize,
                    b.is_dir,
                    b.size,
                    b.mtime,
                    b.score,
                    b.name_len as usize,
                )
            });
        } else {
            top.sort_unstable_by(|a, b| {
                b.score.cmp(&a.score).then_with(|| a.name_len.cmp(&b.name_len))
            });
        }
        top.truncate(limit);

        // 只对 Top-K 赢家回溯 parent 拼完整路径
        let mut hits = Vec::with_capacity(top.len());
        for c in top {
            let Some(node) = self.node_at(c.id as usize) else {
                continue;
            };
            let Some((_, name)) = self.entry_at(node.name) else {
                continue;
            };
            let dir = self.parent_path(node.parent());
            hits.push(ArkeHit {
                name: name.to_string(),
                dir,
                is_dir: c.is_dir,
                score: c.score,
                size: c.size,
                mtime: c.mtime,
            });
        }

        // 合并伴随 .delta 中的新增/更新条目
        if let Some(ref delta) = self.delta {
            for e in &delta.entries {
                if e.is_hidden && e.parent_id != NO_PARENT {
                    continue;
                }
                if !category.matches(&e.name, e.is_dir) {
                    continue;
                }
                if !size_filter.matches(e.size, e.is_dir) {
                    continue;
                }
                if let Some(min_t) = min_mtime {
                    if e.mtime.map(|t| t < min_t).unwrap_or(true) {
                        continue;
                    }
                }
                let Some(s) = match_score(&e.name, tokens, regex) else {
                    continue;
                };
                let final_score = if e.is_dir { s } else { s + 30 };
                let dir = self.parent_path(e.parent_id);
                hits.push(ArkeHit {
                    name: e.name.clone(),
                    dir,
                    is_dir: e.is_dir,
                    score: final_score,
                    size: e.size,
                    mtime: e.mtime,
                });
            }
        }
        hits
    }

    fn parent_path(&self, mut pid: u32) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(8);
        let mut depth = 0usize;
        while pid != NO_PARENT && depth < 64 {
            let Some(n) = self.node_at(pid as usize) else {
                break;
            };
            if let Some((_, name)) = self.entry_at(n.name) {
                parts.push(name);
            }
            pid = n.parent();
            depth += 1;
        }
        if parts.is_empty() {
            return String::new();
        }
        parts.reverse();
        let mut out = String::with_capacity(64);
        for (i, part) in parts.iter().enumerate() {
            if i > 0 && !out.ends_with('\\') {
                out.push('\\');
            }
            out.push_str(part);
        }
        out
    }
}

/// 支持 `r:`、`rg:`、`re:`、`regex:` 或 `/<pattern>/` 语法（默认忽略大小写，自动去除前缀后多余空格；
/// 正则主体至少 3 个字符才触发检索，避免单字符 `.` / `*` 匹配全盘）。
/// 若直接输入通配符写法（如 `r: *.java`），正则编译失败时自动回退为通配符转正则。
fn parse_query_regex(q: &str) -> Option<(regex_lite::Regex, u32, Option<String>)> {
    let raw = if let Some(rest) = q.strip_prefix("rg:") {
        rest.trim()
    } else if let Some(rest) = q.strip_prefix("r:") {
        rest.trim()
    } else if let Some(rest) = q.strip_prefix("re:") {
        rest.trim()
    } else if let Some(rest) = q.strip_prefix("regex:") {
        rest.trim()
    } else if q.len() >= 2 && q.starts_with('/') && q.ends_with('/') {
        &q[1..q.len() - 1]
    } else {
        return None;
    };
    if raw.chars().count() < 3 {
        return None;
    }
    if let Ok(re) = regex_lite::Regex::new(&format!("(?i){raw}")) {
        let (mask, lit) = extract_regex_prefilter(raw);
        return Some((re, mask, lit));
    }
    // 兼容通配符写法：例如 `*.java`、`report_*.pdf`
    if raw.contains('*') || raw.contains('?') {
        let mut pat = String::with_capacity(raw.len() + 8);
        pat.push_str("(?i)");
        for ch in raw.chars() {
            match ch {
                '*' => pat.push_str(".*"),
                '?' => pat.push('.'),
                '.' | '+' | '(' | ')' | '[' | ']' | '{' | '}' | '^' | '$' | '|' | '\\' => {
                    pat.push('\\');
                    pat.push(ch);
                }
                _ => pat.push(ch),
            }
        }
        let re = regex_lite::Regex::new(&pat).ok()?;
        let (mask, lit) = extract_regex_prefilter(&pat[4..]);
        return Some((re, mask, lit));
    }
    None
}

/// 从正则提取绝对必现的 ASCII 字符掩码与最长纯非 ASCII（如中文）子串，
/// 用于在进入 regex_lite 之前快速剪枝 99%+ 无关文件名（保证零漏判）。
fn extract_regex_prefilter(raw: &str) -> (u32, Option<String>) {
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0;
    let mut paren = 0usize;
    let mut in_bracket = false;
    let mut req_ascii = String::new();
    let mut best_non_ascii = String::new();
    let mut cur_non_ascii = String::new();

    while i < chars.len() {
        let c = chars[i];
        if in_bracket {
            if c == '\\' {
                i += 2;
                continue;
            }
            if c == ']' {
                in_bracket = false;
            }
            i += 1;
            continue;
        }
        if paren > 0 {
            if c == '\\' {
                i += 2;
                continue;
            }
            if c == '(' {
                paren += 1;
            } else if c == ')' {
                paren -= 1;
            }
            i += 1;
            continue;
        }
        // 顶层分支 `a|b` 安全回退不做预筛
        if c == '|' {
            return (0, None);
        }
        if c == '[' {
            in_bracket = true;
            cur_non_ascii.clear();
            i += 1;
            continue;
        }
        if c == '(' {
            paren += 1;
            cur_non_ascii.clear();
            i += 1;
            continue;
        }
        let (lit_ch, next_i) = if c == '\\' && i + 1 < chars.len() {
            let esc = chars[i + 1];
            // 仅把转义后的标点符号当作确定字面量，跳过 \d \w \s 等类别
            if esc.is_ascii_punctuation() {
                (Some(esc), i + 2)
            } else {
                (None, i + 2)
            }
        } else if matches!(c, '.' | '^' | '$' | '*' | '+' | '?' | '{' | '}' | '|') {
            (None, i + 1)
        } else {
            (Some(c), i + 1)
        };
        // 若紧跟可选量词 `*` / `?` / `{0`，则该字符非必现
        let optional = if next_i < chars.len() {
            matches!(chars[next_i], '*' | '?')
                || (chars[next_i] == '{' && chars.get(next_i + 1) == Some(&'0'))
        } else {
            false
        };
        if let (Some(ch), false) = (lit_ch, optional) {
            if ch.is_ascii() {
                req_ascii.push(ch.to_ascii_lowercase());
                if cur_non_ascii.chars().count() > best_non_ascii.chars().count() {
                    best_non_ascii = cur_non_ascii.clone();
                }
                cur_non_ascii.clear();
            } else {
                cur_non_ascii.push(ch);
            }
        } else {
            if cur_non_ascii.chars().count() > best_non_ascii.chars().count() {
                best_non_ascii = cur_non_ascii.clone();
            }
            cur_non_ascii.clear();
        }
        i = next_i;
    }
    if cur_non_ascii.chars().count() > best_non_ascii.chars().count() {
        best_non_ascii = cur_non_ascii;
    }
    let mask = if req_ascii.is_empty() {
        0
    } else {
        query_char_mask(&req_ascii)
    };
    let lit = if best_non_ascii.is_empty() {
        None
    } else {
        Some(best_non_ascii)
    };
    (mask, lit)
}

#[inline]
fn match_score(name: &str, tokens: &[&str], regex: Option<&regex_lite::Regex>) -> Option<i32> {
    if let Some(re) = regex {
        let m = re.find(name)?;
        let bonus = if m.start() == 0 { 400 } else { 200 };
        Some(bonus - (name.len().min(80) as i32) * 2)
    } else {
        score_name(name, tokens)
    }
}

fn score_name(name: &str, tokens: &[&str]) -> Option<i32> {
    let lower = name.to_lowercase();
    let mut score = 0i32;
    for tok in tokens {
        let pos = lower.find(tok)?;
        if lower == *tok {
            score += 1200;
        } else if pos == 0 {
            score += 700;
        } else {
            let prev = lower.as_bytes().get(pos.wrapping_sub(1)).copied().unwrap_or(b' ');
            if matches!(prev, b'_' | b'-' | b'.' | b' ') {
                score += 400;
            } else {
                score += 200;
            }
        }
        score -= (lower.len().min(80) as i32) * 2;
    }
    Some(score)
}

fn query_char_mask(q_lower: &str) -> u32 {
    let mut mask = 0u32;
    for ch in q_lower.chars() {
        if ch.is_ascii_lowercase() {
            mask |= 1 << (ch as u8 - b'a');
        } else if ch.is_ascii_digit() {
            mask |= MASK_DIGIT;
        } else if ch == '.' {
            mask |= MASK_DOT;
        } else if ch == '_' {
            mask |= MASK_UNDER;
        } else if ch == '-' {
            mask |= MASK_DASH;
        } else if ch == ' ' {
            // 多词分隔符不计入单文件名掩码
        } else if !ch.is_ascii() {
            return 0; // 含中文/非 ASCII 时不做 ASCII 掩码拒绝
        }
    }
    mask
}

/// 解析原生 Arke ARKEIDX8/ARKEIDX9 列式元数据（已对齐真实 index.alt.bin 验证）：
/// nodes -> align8(sizes: u32*N) -> align8(mtimes: u32*N)
///       -> align8(big_ids: u32*B) -> align8(big_sizes: u64*B)
fn parse_native_arke_meta(
    data: &[u8],
    meta_off: usize,
    nodes_end: usize,
    node_count: usize,
) -> Option<MetaOffsets> {
    let big_count = read_u64(data, meta_off + 0x10).ok()? as usize;
    let sizes_start = align8(nodes_end);
    let sizes_bytes = node_count.checked_mul(4)?;
    let mtimes_start = align8(sizes_start.checked_add(sizes_bytes)?);
    let big_ids_start = align8(mtimes_start.checked_add(sizes_bytes)?);
    let big_ids_bytes = big_count.checked_mul(4)?;
    let big_sizes_start = align8(big_ids_start.checked_add(big_ids_bytes)?);
    let big_sizes_end = big_sizes_start.checked_add(big_count.checked_mul(8)?)?;
    if big_sizes_end > data.len() {
        return None;
    }
    Some(MetaOffsets {
        sizes_start,
        mtimes_start,
        big_count,
        big_ids_start,
        big_sizes_start,
    })
}

fn parse_meta_trailer(data: &[u8], nodes_end: usize, node_count: usize) -> Option<MetaOffsets> {
    if data.len() < nodes_end.saturating_add(16) {
        return None;
    }
    let tail = data.len() - 16;
    if &data[tail + 8..tail + 16] != META_MAGIC {
        return None;
    }
    let meta_start = read_u64(data, tail).ok()? as usize;
    if meta_start < nodes_end || meta_start & 7 != 0 || meta_start >= tail {
        return None;
    }
    let sizes_bytes = node_count.checked_mul(4)?;
    let sizes_start = meta_start;
    let mtimes_start = sizes_start.checked_add(sizes_bytes)?;
    let big_hdr = mtimes_start.checked_add(sizes_bytes)?;
    if big_hdr.checked_add(8)? > tail {
        return None;
    }
    let big_count = read_u32(data, big_hdr).ok()? as usize;
    let big_ids_start = big_hdr + 8;
    let big_ids_bytes = big_count.checked_mul(4)?;
    let big_sizes_start = align8(big_ids_start.checked_add(big_ids_bytes)?);
    let big_sizes_end = big_sizes_start.checked_add(big_count.checked_mul(8)?)?;
    if big_sizes_end > tail {
        return None;
    }
    Some(MetaOffsets {
        sizes_start,
        mtimes_start,
        big_count,
        big_ids_start,
        big_sizes_start,
    })
}

#[allow(clippy::too_many_arguments)]
fn cmp_hits(
    sort: FileSortMode,
    a_dir: bool,
    a_size: Option<u64>,
    a_mtime: Option<i64>,
    a_score: i32,
    a_len: usize,
    b_dir: bool,
    b_size: Option<u64>,
    b_mtime: Option<i64>,
    b_score: i32,
    b_len: usize,
) -> Ordering {
    let primary = match sort {
        FileSortMode::MtimeDesc => {
            // 修改时间新到旧，未知时间排最后；文件夹与文件混排
            match (a_mtime, b_mtime) {
                (Some(x), Some(y)) => y.cmp(&x),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            }
        }
        FileSortMode::MtimeAsc => match (a_mtime, b_mtime) {
            (Some(x), Some(y)) => x.cmp(&y),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        },
        FileSortMode::SizeDesc => {
            // 按大小排序时文件夹统一置后
            match (a_dir, b_dir) {
                (false, true) => Ordering::Less,
                (true, false) => Ordering::Greater,
                (true, true) => Ordering::Equal,
                (false, false) => match (a_size, b_size) {
                    (Some(x), Some(y)) => y.cmp(&x),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => Ordering::Equal,
                },
            }
        }
        FileSortMode::SizeAsc => match (a_dir, b_dir) {
            (false, true) => Ordering::Less,
            (true, false) => Ordering::Greater,
            (true, true) => Ordering::Equal,
            (false, false) => match (a_size, b_size) {
                (Some(x), Some(y)) => x.cmp(&y),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            },
        },
    };
    primary
        .then_with(|| b_score.cmp(&a_score))
        .then_with(|| a_len.cmp(&b_len))
}

#[inline]
fn align8(x: usize) -> usize {
    (x + 7) & !7
}

fn read_u32(data: &[u8], off: usize) -> Result<u32, String> {
    if off + 4 > data.len() {
        return Err("read_u32 越界".to_string());
    }
    Ok(u32::from_le_bytes([
        data[off],
        data[off + 1],
        data[off + 2],
        data[off + 3],
    ]))
}

fn read_u64(data: &[u8], off: usize) -> Result<u64, String> {
    if off + 8 > data.len() {
        return Err("read_u64 越界".to_string());
    }
    Ok(u64::from_le_bytes([
        data[off],
        data[off + 1],
        data[off + 2],
        data[off + 3],
        data[off + 4],
        data[off + 5],
        data[off + 6],
        data[off + 7],
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_load_real_arke_index() {
        let dir = Path::new(r"E:\Programs\Arke\AppData");
        if !dir.exists() {
            return;
        }
        let set = ArkeIndexSet::load_dir(dir).expect("load arke index");
        println!(
            "Loaded {} index file(s), {} total nodes, has_meta={} in {}ms",
            set.indexes.len(),
            set.total_nodes,
            set.has_meta,
            set.load_ms
        );
        assert!(set.total_nodes > 100_000);
        assert!(set.has_meta, "native ARKEIDX8 sizes/mtimes columns should be detected");

        let t = Instant::now();
        let hits = set.search("Cargo.toml", 5);
        println!("Search 'Cargo.toml' -> {} hits in {:?}", hits.len(), t.elapsed());
        for h in &hits {
            println!("  {}  ({}) size={:?} mtime={:?}", h.name, h.dir, h.size, h.mtime);
        }
        assert!(!hits.is_empty());
        assert!(hits.iter().any(|h| h.size.unwrap_or(0) > 0 && h.mtime.unwrap_or(0) > 1_000_000_000));
    }

    #[test]
    fn test_parse_real_arke_delta() {
        let path = Path::new(r"D:\rust\workspace\OneInput\dist\index-drive-c.delta");
        if !path.exists() {
            return;
        }
        let d = ArkeDelta::load_file(path).expect("parse ARKEDLT3 delta");
        println!("Parsed real delta: {} active entries, {} gone base ids", d.entries.len(), d.gone.len());
        assert!(!d.entries.is_empty());
        assert!(!d.gone.is_empty());
        assert!(d.entries.iter().any(|e| e.name.contains("settings.dat") || e.name.contains("backList")));
    }

    #[test]
    fn test_load_real_arke_v9_single_drive() {
        let path = Path::new(r"D:\rust\workspace\OneInput\dist\index-drive-s.alt.bin");
        if !path.exists() {
            return;
        }
        let idx = ArkeIndex::load_file(path).expect("load ARKEIDX9 single-drive");
        println!(
            "Loaded ARKEIDX9: {} nodes, meta={}",
            idx.node_count,
            idx.meta.is_some()
        );
        assert_eq!(idx.node_count, 9504);
        assert!(idx.meta.is_some(), "ARKEIDX9 native sizes/mtimes should be detected");
        assert!(idx.size_at(4, false).unwrap_or(0) > 0);
        assert!(idx.mtime_at(4).unwrap_or(0) > 1_000_000_000);
    }
}
