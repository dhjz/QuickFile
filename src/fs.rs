//! 文件列表：只读当前目录第一层，排序规则按文件夹配置。

use std::path::{Path, PathBuf};
use cpui::IconName;
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SortKey {
    Modified,
    Name,
    Kind,
    Size,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SortOrder {
    Asc,
    Desc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SortRule {
    pub key: SortKey,
    pub order: SortOrder,
}

impl Default for SortRule {
    fn default() -> Self {
        Self { key: SortKey::Modified, order: SortOrder::Desc }
    }
}

impl SortRule {
    pub const ALL: [(&'static str, SortKey); 4] = [
        ("时间", SortKey::Modified),
        ("名称", SortKey::Name),
        ("类型", SortKey::Kind),
        ("大小", SortKey::Size),
    ];

    #[allow(dead_code)]
    pub fn label(&self) -> &'static str {
        match self.key {
            SortKey::Modified => "时间",
            SortKey::Name => "名称",
            SortKey::Kind => "类型",
            SortKey::Size => "大小",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub modified: u64,
    pub size: u64,
    #[allow(dead_code)]
    pub hidden: bool,
}

/// 扩展名小写（无点）；目录统一当 "文件夹"。
pub fn kind_of(entry: &Entry) -> String {
    if entry.is_dir { return "文件夹".into(); }
    let ext = entry.path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if ext.is_empty() { "文件".into() } else { ext.to_ascii_lowercase() }
}

pub fn icon_of(entry: &Entry) -> IconName {
    use cpui::IconName as I;
    if entry.is_dir { return I::Folder; }
    match kind_of(entry).as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "ico" | "svg" => I::FileImage,
        "txt" | "md" | "docx" | "doc" | "pdf" | "rtf" => I::FileText,
        "rs" | "c" | "cpp" | "h" | "py" | "js" | "ts" | "java" | "go" | "json" | "toml" | "sh" => I::FileCode,
        "mp3" | "wav" | "flac" | "aac" | "ogg" => I::FileAudio,
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" => I::FileVideo,
        "zip" | "rar" | "7z" | "tar" | "gz" => I::FileArchive,
        "exe" | "msi" | "dll" => I::FileBinary,
        _ => I::File,
    }
}

/// Unix 秒 -> 本地日期时间，按本机时区。
/// 返回 (年, 月 1-12, 日 1-31, 时, 分)；失败时给出 UTC 兜底。
#[cfg(windows)]
pub fn local_datetime(secs: u64) -> (i32, u32, u32, u32, u32) {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    use windows_sys::Win32::System::Time::FileTimeToSystemTime;
    if secs == 0 { return (0, 0, 0, 0, 0); }
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    // FILETIME 是自 1601-01-01 起的 100ns，Unix 纪元偏移 11644473600 秒。
    let ft = (secs + 11_644_473_600) * 10_000_000;
    unsafe {
        let mut utc: FILETIME = std::mem::zeroed();
        utc.dwLowDateTime = ft as u32;
        utc.dwHighDateTime = (ft >> 32) as u32;
        let mut local: FILETIME = std::mem::zeroed();
        if FileTimeToLocalFileTime(&utc, &mut local) == 0 { return utc_datetime(secs); }
        if FileTimeToSystemTime(&local, &mut st) == 0 { return utc_datetime(secs); }
    }
    (st.wYear as i32, st.wMonth as u32, st.wDay as u32,
     st.wHour as u32, st.wMinute as u32)
}

#[cfg(windows)]
fn utc_datetime(secs: u64) -> (i32, u32, u32, u32, u32) {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::FileTimeToSystemTime;
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let ft = (secs + 11_644_473_600) * 10_000_000;
    unsafe {
        let mut f: FILETIME = std::mem::zeroed();
        f.dwLowDateTime = ft as u32;
        f.dwHighDateTime = (ft >> 32) as u32;
        if FileTimeToSystemTime(&f, &mut st) == 0 { return (0, 0, 0, 0, 0); }
    }
    (st.wYear as i32, st.wMonth as u32, st.wDay as u32,
     st.wHour as u32, st.wMinute as u32)
}

#[cfg(not(windows))]
pub fn local_datetime(secs: u64) -> (i32, u32, u32, u32, u32) {
    if secs == 0 { return (0, 0, 0, 0, 0); }
    let days = (secs / 86_400) as i64;
    let tod = secs % 86_400;
    // 1970-01-01 是周四；用 civil_from_days（Howard Hinnant 算法）算 UTC 日期。
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    y += if m <= 2 { 1 } else { 0 };
    (y as i32, m as u32, d as u32, (tod / 3600) as u32, ((tod % 3600) / 60) as u32)
}

/// 文件列表时间列：同年内只显示 月-日 时:分，跨年显示 年-月-日。
/// 日期和时间都取自本地时区，不再对着 day-of-year 硬凑月份。
pub fn fmt_mtime(secs: u64) -> String {
    if secs == 0 { return String::new(); }
    let (year, month, day, hour, min) = local_datetime(secs);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (this_year, _, _, _, _) = local_datetime(now);
    if this_year > 0 && year != this_year {
        format!("{year:04}-{month:02}-{day:02}")
    } else {
        format!("{month:02}-{day:02} {hour:02}:{min:02}")
    }
}

/// 统计目录大小：递归求和，遇到权限/符号链接跳过；展示用，读属性不读文件内容。
pub fn dir_size(path: &std::path::Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return 0 };
    if !meta.is_dir() { return meta.len(); }
    let mut total = 0u64;
    let Ok(entries) = std::fs::read_dir(path) else { return 0 };
    for item in entries.flatten() {
        let Ok(meta) = std::fs::symlink_metadata(item.path()) else { continue };
        if meta.is_dir() {
            total += dir_size(&item.path());
        } else {
            total += meta.len();
        }
    }
    total
}

pub fn format_size(bytes: u64) -> String {
    const K: f64 = 1024.0;
    let b = bytes as f64;
    if b < K { return format!("{bytes}B"); }
    if b < K * K { return format!("{:.1}K", b / K); }
    if b < K * K * K { return format!("{:.1}M", b / (K * K)); }
    format!("{:.1}G", b / (K * K * K))
}

fn is_hidden(name: &str, path: &Path) -> bool {
    if name.starts_with('.') { return true; }
    // Windows FILE_ATTRIBUTE_HIDDEN / SYSTEM：std 的 metadata 不暴露属性，
    // 点号开头先兜住大部分；Win32 侧在 native 层补一次属性过滤（见 win::hidden_flags）。
    let _ = path;
    false
}

pub fn read_dir(path: &Path, show_hidden: bool) -> std::io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for item in std::fs::read_dir(path)? {
        let item = match item { Ok(x) => x, Err(_) => continue };
        let name = item.file_name().to_string_lossy().into_owned();
        let hidden = is_hidden(&name, &item.path());
        if hidden && !show_hidden { continue; }
        let meta = match item.metadata() { Ok(m) => m, Err(_) => continue };
        let modified = meta.modified()
            .ok()
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        entries.push(Entry {
            name,
            path: item.path(),
            is_dir: item.file_type().map(|t| t.is_dir()).unwrap_or(false),
            modified,
            size: if meta.is_file() { meta.len() } else { 0 },
            hidden,
        });
    }
    Ok(entries)
}

pub fn sort_entries(entries: &mut [Entry], rule: &SortRule) {
    entries.sort_by(|a, b| {
        // 目录永远在前面：和资源管理器一致；正序/倒序只作用于排序键。
        match (a.is_dir, b.is_dir) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => {
                let ord = match rule.key {
                    SortKey::Modified => a.modified.cmp(&b.modified),
                    SortKey::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                    SortKey::Kind => kind_of(a).cmp(&kind_of(b)).then(a.name.cmp(&b.name)),
                    SortKey::Size => a.size.cmp(&b.size).then(a.name.cmp(&b.name)),
                };
                if rule.order == SortOrder::Desc { ord.reverse() } else { ord }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(name: &str, is_dir: bool, modified: u64, size: u64) -> Entry {
        Entry { name: name.into(), path: PathBuf::from(format!("C:/x/{name}")), is_dir, modified, size, hidden: false }
    }

    #[test]
    fn modified_desc_default() {
        let mut v = vec![e("old.txt", false, 10, 5), e("new.txt", false, 20, 1), e("dir", true, 1, 0)];
        sort_entries(&mut v, &SortRule::default());
        assert_eq!(v.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["dir", "new.txt", "old.txt"]);
    }

    #[test]
    fn asc_order_and_name_key() {
        let mut v = vec![e("b.txt", false, 0, 0), e("a.txt", false, 0, 0)];
        sort_entries(&mut v, &SortRule { key: SortKey::Name, order: SortOrder::Asc });
        assert_eq!(v[0].name, "a.txt");
        sort_entries(&mut v, &SortRule { key: SortKey::Name, order: SortOrder::Desc });
        assert_eq!(v[0].name, "b.txt");
    }

    #[test]
    fn kind_and_size() {
        let mut v = vec![e("a.rs", false, 0, 100), e("b.png", false, 0, 1)];
        sort_entries(&mut v, &SortRule { key: SortKey::Kind, order: SortOrder::Asc });
        assert_eq!(v[0].name, "b.png");
        sort_entries(&mut v, &SortRule { key: SortKey::Size, order: SortOrder::Desc });
        assert_eq!(v[0].name, "a.rs");
    }

    #[test]
    fn date_and_format() {
        // 2026-12-09 00:00 UTC 附近，月日应为 12-09，不再是 01-xx。
        let t = 1_796_774_400u64; // 2026-12-09 00:00:00 UTC
        let (y, m, d, _, _) = local_datetime(t);
        assert_eq!((y, m, d), (2026, 12, 9));
        assert!(fmt_mtime(t).starts_with("12-09"));
    }

    #[test]
    fn formatting_and_icons() {
        assert_eq!(format_size(512), "512B");
        assert_eq!(format_size(2048), "2.0K");
        assert_eq!(format_size(1536 * 1024), "1.5M");
        assert_eq!(format_size(2 * 1024 * 1024 * 1024), "2.0G");
        assert_eq!(icon_of(&e("x.png", false, 0, 0)), cpui::IconName::FileImage);
        assert_eq!(icon_of(&e("d", true, 0, 0)), cpui::IconName::Folder);
        assert_eq!(icon_of(&e("unknown.xyz", false, 0, 0)), cpui::IconName::File);
    }
}
