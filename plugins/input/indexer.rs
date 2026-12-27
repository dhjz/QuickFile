#![allow(dead_code)]
//! 统一文件索引入口：
//! - 若配置了 `arke_data_dir`，直接 mmap 复用 Arke 生成的 `index*.bin`（零堆拷贝）
//! - 否则若 `<exe_dir>\data\index.bin` 已存在，直接 mmap 打开（秒启动、低内存）
//! - 首次运行或手动触发「重建文件索引」时，调用 `arke_build` 按 Arke 同款规则建库落盘到
//!   `<exe_dir>\data\index.bin`（默认启用 `skip_build_dirs`），随后立即 mmap 打开。

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use super::arke_index::{FileCategory, FileSizeFilter, FileTimeFilter};
use super::config::{InputConfig, FileSortMode};

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub name: String,
    pub dir: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub mtime: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct IndexStats {
    pub indexing: bool,
    pub total_entries: usize,
    pub total_bytes: u64,
    #[allow(dead_code)]
    pub skipped_dirs: usize,
    #[allow(dead_code)]
    pub elapsed_ms: u64,
    #[allow(dead_code)]
    pub source_label: String,
    pub has_meta: bool,
}

#[derive(Default)]
struct IndexData {
    arke: Option<super::arke_index::ArkeIndexSet>,
    source_dir: Option<PathBuf>,
    stats: IndexStats,
    /// 自建索引上次完成重建的 Unix 时间戳（秒）
    last_rebuilt_at: u64,
    /// 最近一次触发自动重建的 Unix 时间戳（秒），用于失败冷却防刷
    last_auto_attempt_at: u64,
}

#[derive(Clone, Default)]
pub struct FileIndex {
    inner: Arc<RwLock<IndexData>>,
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn read_local_rebuilt_at(dir: &Path) -> u64 {
    let status_path = super::config::data_dir().join("index_status.json");
    if let Ok(text) = std::fs::read_to_string(&status_path) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            let source = v.get("source").and_then(|x| x.as_str()).unwrap_or("");
            let ts = v.get("updated_at").and_then(|x| x.as_u64()).unwrap_or(0);
            if source.starts_with("自有") && ts > 0 {
                return ts;
            }
        }
    }
    std::fs::metadata(dir.join("index.bin"))
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn write_status_file(
    status: &str,
    source: &str,
    entries: usize,
    bytes: u64,
    pruned_dirs: usize,
    elapsed_ms: u64,
    updated_at: u64,
) {
    let obj = serde_json::json!({
        "status": status,
        "source": source,
        "entries": entries,
        "bytes": bytes,
        "pruned_dirs": pruned_dirs,
        "elapsed_ms": elapsed_ms,
        "updated_at": updated_at,
    });
    let path = super::config::data_dir().join("index_status.json");
    if let Ok(text) = serde_json::to_string_pretty(&obj) {
        let _ = std::fs::write(path, text);
    }
}

impl FileIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stats(&self) -> IndexStats {
        self.inner.read().map(|g| g.stats.clone()).unwrap_or_default()
    }

    /// 卸载当前 mmap 视图但保留 stats 与 source_dir，供下次搜索时惰性重新映射。
    pub fn unload_mmap(&self) {
        let unloaded = if let Ok(mut g) = self.inner.write() {
            g.arke.take().is_some()
        } else {
            false
        };
        if unloaded {
            crate::log::info("索引映射已空闲卸载（下次检索自动重新映射）");
        }
    }

    /// 判断自建本地索引是否到达自动重建周期；若满足条件则原子记录本次尝试时间并返回 true。
    pub fn try_claim_auto_rebuild(&self, interval_hours: u32) -> bool {
        if interval_hours == 0 {
            return false;
        }
        let now = now_unix_secs();
        let interval_secs = u64::from(interval_hours).saturating_mul(3600);
        let Ok(mut g) = self.inner.write() else {
            return false;
        };
        if g.stats.indexing {
            return false;
        }
        let local_dir = super::config::data_dir();
        if g.source_dir.as_deref() != Some(local_dir.as_path()) {
            return false;
        }
        if g.last_rebuilt_at == 0 {
            return false;
        }
        if now < g.last_rebuilt_at.saturating_add(interval_secs) {
            return false;
        }
        // 失败冷却 5 分钟，避免异常情况下每分钟重复扫盘
        if g.last_auto_attempt_at > 0 && now < g.last_auto_attempt_at.saturating_add(300) {
            return false;
        }
        g.last_auto_attempt_at = now;
        true
    }

    /// 卸载当前 mmap 视图并删除本地 data\index.bin（释放文件句柄后再删）。
    pub fn clear_and_delete_local(&self) {
        if let Ok(mut g) = self.inner.write() {
            g.arke = None;
            g.source_dir = None;
            g.stats = IndexStats::default();
            g.last_rebuilt_at = 0;
            g.last_auto_attempt_at = 0;
        }
        let local_bin = super::config::data_dir().join("index.bin");
        if local_bin.exists() {
            let _ = std::fs::remove_file(&local_bin);
        }
        write_status_file("未建索引", "无", 0, 0, 0, 0, now_unix_secs());
    }

    /// 同步确保索引已加载（供检索工作线程按需惰性调用，未加载时才 mmap）。
    pub fn ensure_loaded_sync(&self, cfg: &InputConfig) {
        let loaded = self.inner.read().map(|g| g.arke.is_some()).unwrap_or(false);
        if loaded {
            return;
        }
        let arke_dir = cfg.arke_data_dir.trim();
        if !arke_dir.is_empty() {
            let expanded = super::config::expand_user_path(arke_dir);
            if self.try_load_arke_dir(&expanded) {
                return;
            }
        }
        let local_bin = super::config::data_dir().join("index.bin");
        if local_bin.exists() {
            let _ = self.try_load_arke_dir(&super::config::data_dir());
        }
    }

    /// 启动时调用：优先 mmap 复用 Arke 目录索引，其次 mmap 复用 <exe_dir>\data\index.bin；
    /// 都不存在时不自动建库，等待用户在设置中手动选盘建索引或配置 arke_data_dir。
    pub fn ensure_loaded_or_build<F>(&self, cfg: InputConfig, on_done: F)
    where
        F: Fn() + Send + 'static,
    {
        let idx = self.clone();
        std::thread::spawn(move || {
            let arke_dir = cfg.arke_data_dir.trim();
            if !arke_dir.is_empty() {
                let expanded = super::config::expand_user_path(arke_dir);
                if idx.try_load_arke_dir(&expanded) {
                    on_done();
                    return;
                }
            }
            let local_bin = super::config::data_dir().join("index.bin");
            if local_bin.exists() && idx.try_load_arke_dir(&super::config::data_dir()) {
                on_done();
                return;
            }
            crate::log::info("未检测到可用索引，已跳过首次自动建库（请在设置中手动选盘建索引或配置 arke_data_dir）");
            on_done();
        });
    }

    /// 后台触发全量重建（写入 data\index.bin 并重新 mmap），若配置了 arke_data_dir 则优先重载该目录。
    pub fn rebuild_async<F>(&self, cfg: InputConfig, on_done: F)
    where
        F: Fn() + Send + 'static,
    {
        let idx = self.clone();
        std::thread::spawn(move || {
            let arke_dir = cfg.arke_data_dir.trim();
            if !arke_dir.is_empty() {
                let expanded = super::config::expand_user_path(arke_dir);
                if idx.try_load_arke_dir(&expanded) {
                    on_done();
                    return;
                }
            }
            let local_bin = super::config::data_dir().join("index.bin");
            idx.build_local_and_mmap(&cfg, &local_bin, &on_done);
        });
    }

    fn try_load_arke_dir(&self, dir: &Path) -> bool {
        match super::arke_index::ArkeIndexSet::load_dir(dir) {
            Ok(set) => {
                let total_entries = set.total_nodes;
                let total_bytes = set.total_bytes;
                let elapsed_ms = set.load_ms;
                let file_count = set.indexes.len();
                let has_meta = set.has_meta;
                let is_local = dir == super::config::data_dir();
                let label = if is_local {
                    "自有 (data\\index.bin)".to_string()
                } else {
                    format!("Arke ({file_count} 库)")
                };
                let updated_at = if is_local {
                    read_local_rebuilt_at(dir)
                } else {
                    now_unix_secs()
                };
                crate::log::info(format!(
                    "已 mmap 索引目录 {:?}: {} 个文件, {} 项, {} 字节, 元数据={}, 耗时 {}ms",
                    dir, file_count, total_entries, total_bytes, has_meta, elapsed_ms
                ));
                if let Ok(mut g) = self.inner.write() {
                    g.arke = Some(set);
                    g.source_dir = Some(dir.to_path_buf());
                    if is_local && updated_at > 0 {
                        g.last_rebuilt_at = updated_at;
                    }
                    g.stats = IndexStats {
                        indexing: false,
                        total_entries,
                        total_bytes,
                        skipped_dirs: 0,
                        elapsed_ms,
                        source_label: label.clone(),
                        has_meta,
                    };
                }
                write_status_file(
                    "索引完成",
                    &label,
                    total_entries,
                    total_bytes,
                    0,
                    elapsed_ms,
                    updated_at,
                );
                true
            }
            Err(e) => {
                crate::log::warn(format!("加载索引目录 {:?} 失败: {e}", dir));
                false
            }
        }
    }

    fn build_local_and_mmap<F>(&self, cfg: &InputConfig, local_bin: &Path, on_done: &F)
    where
        F: Fn() + Send + 'static,
    {
        let prev_ts = self
            .inner
            .read()
            .map(|g| g.last_rebuilt_at)
            .unwrap_or(0);
        if let Ok(mut g) = self.inner.write() {
            g.stats.indexing = true;
        }
        write_status_file("索引中", "自有 (data\\index.bin)", 0, 0, 0, 0, prev_ts);
        on_done();

        match super::arke_build::build_to_file(cfg, local_bin) {
            Ok(summary) => {
                let set = super::arke_index::ArkeIndexSet::load_dir(&super::config::data_dir()).ok();
                let has_meta = set.as_ref().map(|s| s.has_meta).unwrap_or(false);
                let now = now_unix_secs();
                let label = format!(
                    "自有 (data\\index.bin {:.1}MB)",
                    summary.file_bytes as f64 / (1024.0 * 1024.0)
                );
                if let Ok(mut g) = self.inner.write() {
                    g.arke = set;
                    g.source_dir = Some(super::config::data_dir());
                    g.last_rebuilt_at = now;
                    g.last_auto_attempt_at = 0;
                    g.stats = IndexStats {
                        indexing: false,
                        total_entries: summary.total_nodes,
                        total_bytes: summary.file_bytes,
                        skipped_dirs: summary.pruned_dirs,
                        elapsed_ms: summary.elapsed_ms,
                        source_label: label.clone(),
                        has_meta,
                    };
                }
                write_status_file(
                    "索引完成",
                    &label,
                    summary.total_nodes,
                    summary.file_bytes,
                    summary.pruned_dirs,
                    summary.elapsed_ms,
                    now,
                );
            }
            Err(e) => {
                crate::log::warn(format!("ARKEIDX8 建库失败: {e}"));
                if let Ok(mut g) = self.inner.write() {
                    g.stats.indexing = false;
                }
                write_status_file("索引失败", "自有 (data\\index.bin)", 0, 0, 0, 0, prev_ts);
            }
        }
        on_done();
    }

    /// 通过 ArkeIndex mmap 视图执行毫秒级搜索（char_mask 一指令拒绝 + 只给 Top-K 拼路径）。
    #[allow(dead_code)]
    pub fn search(&self, query: &str, limit: usize) -> Vec<FileEntry> {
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
    ) -> Vec<FileEntry> {
        let need_reload = match self.inner.read() {
            Ok(g) => {
                if g.arke.is_some() {
                    None
                } else {
                    g.source_dir.clone()
                }
            }
            Err(_) => return Vec::new(),
        };
        if let Some(dir) = need_reload {
            if !self.try_load_arke_dir(&dir) {
                return Vec::new();
            }
        }
        let guard = match self.inner.read() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };
        let Some(ref arke) = guard.arke else {
            return Vec::new();
        };
        arke.search_filtered(query, category, size_filter, time_filter, sort, limit)
            .into_iter()
            .map(|h| FileEntry {
                name: h.name,
                dir: h.dir,
                is_dir: h.is_dir,
                size: h.size,
                mtime: h.mtime,
            })
            .collect()
    }
}

pub fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else if b < TB {
        format!("{:.2} GB", b / GB)
    } else {
        format!("{:.2} TB", b / TB)
    }
}

#[cfg(windows)]
pub fn format_mtime(unix_secs: i64) -> String {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    use windows_sys::Win32::System::Time::FileTimeToSystemTime;

    if unix_secs <= 0 {
        return String::new();
    }
    let ticks = (unix_secs as u64).saturating_mul(10_000_000).saturating_add(116_444_736_000_000_000);
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    unsafe {
        let mut local_ft: FILETIME = std::mem::zeroed();
        if FileTimeToLocalFileTime(&ft, &mut local_ft) == 0 {
            return String::new();
        }
        let mut st: SYSTEMTIME = std::mem::zeroed();
        if FileTimeToSystemTime(&local_ft, &mut st) == 0 {
            return String::new();
        }
        let mut now: SYSTEMTIME = std::mem::zeroed();
        GetLocalTime(&mut now);

        if st.wYear == now.wYear && st.wMonth == now.wMonth && st.wDay == now.wDay {
            format!("今天 {:02}:{:02}", st.wHour, st.wMinute)
        } else if st.wYear == now.wYear {
            format!("{:02}-{:02} {:02}:{:02}", st.wMonth, st.wDay, st.wHour, st.wMinute)
        } else {
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute
            )
        }
    }
}

#[cfg(not(windows))]
pub fn format_mtime(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        String::new()
    } else {
        format!("{unix_secs}")
    }
}
