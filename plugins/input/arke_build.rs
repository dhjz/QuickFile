//! Arke 同款建库器：生成与 Koimsurai/Arke 完全兼容的 ARKEIDX8 二进制索引文件（<exe_dir>\data\index.bin）。
//! 严格对齐 docs/arke_index_analysis.md §2：
//! - 名字池按文件名去重（FNV-1a），每条 4 字节对齐，预计算 32-bit char_mask（5×7-bit ASCII）
//! - 8 字节列式 Node（up: 低 28 位 parent + 高 4 位 flags, name: 名字池偏移）
//! - 四层排除语义：
//!   1. SKIP_DIRS（系统/快照目录）：完全不进索引
//!   2. skip_build_dirs（默认开启）：node_modules/.git/__pycache__ 等直接剪枝；
//!      target 仅在同层存在 Cargo.toml 时剪枝；bin/obj 仅在同层存在 .csproj/.fsproj/.vbproj 时剪枝
//!   3. exclude_dirs / 系统默认排除（Windows/WinSxS/Temp/Prefetch 等）：
//!      目录节点本身保留并标记 FLAG_PRUNED（仍可搜到目录本身），只不索引其内容
//!   4. 符号链接 / Junction / Reparse Point：不进入，防止循环遍历

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use super::arke_index::{ArkeNode, FLAG_DIR, FLAG_HIDDEN, META_MAGIC, NO_PARENT, SIZE_BIG_SENTINEL};
use super::config::InputConfig;

pub const FLAG_LINK: u8 = 4;
pub const FLAG_PRUNED: u8 = 8;

const MASK_DIGIT: u32 = 1 << 26;
const MASK_NON_ASCII: u32 = 1 << 27;
const MASK_DOT: u32 = 1 << 28;
const MASK_UNDER: u32 = 1 << 29;
const MASK_DASH: u32 = 1 << 30;
const MASK_SPACE: u32 = 1 << 31;

/// 永不进入、连目录本身也不进索引的系统/快照目录（小写）
const SKIP_DIRS: &[&str] = &[
    "$recycle.bin",
    "system volume information",
    "#snapshot",
    ".snapshot",
    "@eadir",
    "recovery",
    "perflogs",
    "$winreagent",
    "msocache",
    "config.msi",
];

/// 构建/包缓存目录（skip_build_dirs=true 时剪枝，保留目录本身并标 FLAG_PRUNED）
const BUILD_DIRS_NAMED: &[&str] = &[
    "node_modules",
    ".git",
    ".hg",
    ".svn",
    "__pycache__",
    ".venv",
    "venv",
    ".next",
    ".nuxt",
    ".turbo",
    ".parcel-cache",
    ".gradle",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".cache",
    "bower_components",
    "pods",
    "deriveddata",
    "coverage",
];

/// 默认排除的系统重目录（严格对齐 Arke DefaultExclusions，不排除整个 Windows 目录）
const DEFAULT_PRUNED_NAMES: &[&str] = &["winsxs", "prefetch", "softwaredistribution", "appcompat"];
/// 默认排除的系统路径后缀（避免 *.lnk 历史记录等噪音目录污染结果）
const DEFAULT_PRUNED_SUFFIXES: &[&str] = &[
    "appdata\\roaming\\microsoft\\windows\\recent",
];

enum BuildDirRule {
    Named,
    BesideCargo,
    BesideDotNet,
}

fn build_dir_rule(name_lower: &str) -> Option<BuildDirRule> {
    if BUILD_DIRS_NAMED.contains(&name_lower) {
        return Some(BuildDirRule::Named);
    }
    match name_lower {
        "target" => Some(BuildDirRule::BesideCargo),
        "bin" | "obj" => Some(BuildDirRule::BesideDotNet),
        _ => None,
    }
}

fn is_skip_dir(name_lower: &str) -> bool {
    SKIP_DIRS.contains(&name_lower) || name_lower.starts_with("@gmt-")
}

pub struct BuildRules {
    pub skip_build_dirs: bool,
    #[allow(dead_code)]
    pub exclude_system_dirs: bool,
    excluded_names: HashSet<String>,
    excluded_paths: Vec<String>,
}

impl BuildRules {
    pub fn from_config(cfg: &InputConfig) -> Self {
        let mut excluded_names = HashSet::new();
        let mut excluded_paths = Vec::new();

        if cfg.exclude_system_dirs {
            for &n in DEFAULT_PRUNED_NAMES {
                excluded_names.insert(n.to_string());
            }
        }
        for raw in &cfg.exclude_dirs {
            let k = normalize_path_key(raw);
            if k.is_empty() {
                continue;
            }
            if k.contains('\\') || k.contains(':') {
                excluded_paths.push(k);
            } else {
                excluded_names.insert(k);
            }
        }

        Self {
            skip_build_dirs: cfg.skip_build_dirs,
            exclude_system_dirs: cfg.exclude_system_dirs,
            excluded_names,
            excluded_paths,
        }
    }

    /// 唯一裁决函数（语义对齐 Arke BuildRules::skips_folder）：
    /// 返回 true 表示「目录本身保留（标 FLAG_PRUNED），不索引其内容」。
    pub fn skips_folder(
        &self,
        name_lower: &str,
        full_path: &Path,
        has_cargo_toml: bool,
        has_dotnet_proj: bool,
    ) -> bool {
        if self.skip_build_dirs {
            match build_dir_rule(name_lower) {
                Some(BuildDirRule::Named) => return true,
                Some(BuildDirRule::BesideCargo) => {
                    if has_cargo_toml {
                        return true;
                    }
                }
                Some(BuildDirRule::BesideDotNet) => {
                    if has_dotnet_proj {
                        return true;
                    }
                }
                None => {}
            }
        }

        if self.excluded_names.contains(name_lower) {
            return true;
        }
        if self.exclude_system_dirs && name_lower == "recent" {
            let key = normalize_path_key(&full_path.to_string_lossy());
            if DEFAULT_PRUNED_SUFFIXES.iter().any(|s| key.ends_with(s)) {
                return true;
            }
        }
        if !self.excluded_paths.is_empty() {
            let key = normalize_path_key(&full_path.to_string_lossy());
            for p in &self.excluded_paths {
                if key == *p || key_within(&key, p) {
                    return true;
                }
            }
        }
        false
    }

    pub fn fingerprint(&self) -> u32 {
        let mut keys: Vec<String> = self
            .excluded_names
            .iter()
            .cloned()
            .chain(self.excluded_paths.iter().cloned())
            .collect();
        if self.skip_build_dirs {
            keys.push("__skip_build_dirs__".to_string());
        }
        keys.sort();
        keys.dedup();
        let mut h: u64 = 0xcbf29ce484222325;
        for k in keys {
            for b in k.bytes().chain(std::iter::once(0)) {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x100000001b3);
            }
        }
        ((h ^ (h >> 31) ^ (h >> 62)) as u32 & 0x7FFF_FFFF).max(1)
    }
}

pub struct BuildSummary {
    pub total_nodes: usize,
    #[allow(dead_code)]
    pub distinct_names: usize,
    pub pruned_dirs: usize,
    #[allow(dead_code)]
    pub pool_bytes: usize,
    pub file_bytes: u64,
    pub elapsed_ms: u64,
}

/// 零堆字符串拷贝的开放寻址名字去重表：仅存 pool 偏移 (u32)，直接对比 pool 中的 UTF-8 字节。
struct PoolDedup {
    slots: Vec<u32>, // u32::MAX 表示空槽
    len: usize,
}

impl PoolDedup {
    fn with_capacity(cap_entries: usize) -> Self {
        let cap = (cap_entries.saturating_mul(2)).next_power_of_two().max(1024);
        Self {
            slots: vec![u32::MAX; cap],
            len: 0,
        }
    }

    #[inline]
    fn hash_bytes(bytes: &[u8]) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    }

    #[inline]
    fn name_bytes_at(pool: &[u8], off: u32) -> &[u8] {
        let p = off as usize;
        if p + 6 > pool.len() {
            return &[];
        }
        let len_b = pool[p + 5] as usize;
        let (start, len) = if len_b < 0x7F {
            (p + 6, len_b)
        } else if p + 8 <= pool.len() {
            let hi = (pool[p + 6] & 0x7F) as usize;
            let lo = (pool[p + 7] & 0x7F) as usize;
            (p + 8, (hi << 7) | lo)
        } else {
            return &[];
        };
        let end = (start + len).min(pool.len());
        &pool[start..end]
    }

    fn grow(&mut self, pool: &[u8]) {
        let new_cap = (self.slots.len() * 2).max(1024);
        let mask = new_cap - 1;
        let mut new_slots = vec![u32::MAX; new_cap];
        for &off in &self.slots {
            if off == u32::MAX {
                continue;
            }
            let nb = Self::name_bytes_at(pool, off);
            let mut idx = (Self::hash_bytes(nb) as usize) & mask;
            while new_slots[idx] != u32::MAX {
                idx = (idx + 1) & mask;
            }
            new_slots[idx] = off;
        }
        self.slots = new_slots;
    }

    #[inline]
    fn intern(&mut self, pool: &mut Vec<u8>, name: &str) -> u32 {
        if (self.len + 1) * 10 >= self.slots.len() * 7 {
            self.grow(pool);
        }
        let target = name.as_bytes();
        let target_clamped = &target[..target.len().min(0x3FFF)];
        let mask = self.slots.len() - 1;
        let mut idx = (Self::hash_bytes(target_clamped) as usize) & mask;
        loop {
            let slot = self.slots[idx];
            if slot == u32::MAX {
                let off = pool.len() as u32;
                append_pool_entry(pool, name);
                self.slots[idx] = off;
                self.len += 1;
                return off;
            }
            if Self::name_bytes_at(pool, slot) == target_clamped {
                return slot;
            }
            idx = (idx + 1) & mask;
        }
    }
}

/// 后台建库并原子写出 `out_path`（ARKEIDX8 格式）。
pub fn build_to_file(cfg: &InputConfig, out_path: &Path) -> Result<BuildSummary, String> {
    let start = Instant::now();
    let roots = resolve_roots(cfg);
    if roots.is_empty() {
        return Err("没有可索引的根目录".to_string());
    }
    let rules = BuildRules::from_config(cfg);
    // 0 表示不限制上限；默认不限制，保证 C/D/E 全盘都能扫完
    let max_entries = if cfg.max_index_entries == 0 {
        usize::MAX
    } else {
        cfg.max_index_entries
    };

    let mut pool: Vec<u8> = Vec::with_capacity(4 * 1024 * 1024);
    let mut dedup = PoolDedup::with_capacity(64_000);
    let mut nodes: Vec<ArkeNode> = Vec::with_capacity(128_000);
    let mut sizes: Vec<u32> = Vec::with_capacity(128_000);
    let mut mtimes: Vec<u32> = Vec::with_capacity(128_000);
    let mut big_ids: Vec<u32> = Vec::new();
    let mut big_sizes: Vec<u64> = Vec::new();
    let mut pruned_dirs = 0usize;

    let mut stack: Vec<(u32, PathBuf)> = Vec::new();
    let mut root_ids = Vec::new();
    for root in &roots {
        let root_str = root.to_string_lossy();
        let name_off = dedup.intern(&mut pool, &root_str);
        let id = nodes.len() as u32;
        nodes.push(ArkeNode {
            up: NO_PARENT | (u32::from(FLAG_DIR) << 28),
            name: name_off,
        });
        sizes.push(0);
        mtimes.push(0);
        root_ids.push((id, root.clone()));
    }
    for pair in root_ids.into_iter().rev() {
        stack.push(pair);
    }

    // 复用临时缓冲区，避免每个目录反复分配 Vec
    let mut pending_dirs: Vec<(u32, PathBuf)> = Vec::with_capacity(64);
    let mut pending_dir_meta: Vec<(String, u8, u32)> = Vec::with_capacity(64);

    // 深度优先遍历：
    // - 普通文件直接入列（0 额外 PathBuf / name_lower 分配）
    // - 仅记录目录本身用于旁邻项目文件判定（仅 2 个 bool，不再克隆 siblings_lower）
    while let Some((parent_id, dir)) = stack.pop() {
        if nodes.len() >= max_entries {
            break;
        }
        let rd = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => continue,
        };

        let mut has_cargo_toml = false;
        let mut has_dotnet_proj = false;
        pending_dirs.clear();
        pending_dir_meta.clear();

        for item in rd.flatten() {
            if nodes.len() >= max_entries {
                break;
            }
            let (is_dir, is_link, is_hidden, fsize, fmtime) = entry_meta_fast(&item);
            let fname = item.file_name();
            let name = fname.to_string_lossy();

            if !is_dir {
                if rules.skip_build_dirs {
                    if !has_cargo_toml && name.eq_ignore_ascii_case("cargo.toml") {
                        has_cargo_toml = true;
                    } else if !has_dotnet_proj {
                        let nb = name.as_bytes();
                        if nb.len() >= 7 {
                            let tail = &nb[nb.len() - 7..];
                            if tail.eq_ignore_ascii_case(b".csproj")
                                || tail.eq_ignore_ascii_case(b".fsproj")
                                || tail.eq_ignore_ascii_case(b".vbproj")
                            {
                                has_dotnet_proj = true;
                            }
                        }
                    }
                }

                let flags = if is_hidden { FLAG_HIDDEN } else { 0 }
                    | if is_link { FLAG_LINK } else { 0 };
                let name_off = dedup.intern(&mut pool, &name);
                let id = nodes.len() as u32;
                nodes.push(ArkeNode {
                    up: (parent_id & NO_PARENT) | (u32::from(flags) << 28),
                    name: name_off,
                });
                if fsize < u64::from(SIZE_BIG_SENTINEL) {
                    sizes.push(fsize as u32);
                } else {
                    sizes.push(SIZE_BIG_SENTINEL);
                    big_ids.push(id);
                    big_sizes.push(fsize);
                }
                mtimes.push(fmtime);
            } else {
                let name_lower = name.to_lowercase();
                if is_skip_dir(&name_lower) {
                    continue;
                }
                let mut flags = FLAG_DIR;
                if is_hidden {
                    flags |= FLAG_HIDDEN;
                }
                if is_link {
                    flags |= FLAG_LINK;
                }
                let name_off = dedup.intern(&mut pool, &name);
                pending_dir_meta.push((name_lower, flags, fmtime));
                pending_dirs.push((name_off, item.path()));
            }
        }

        // 处理当前目录下的子目录（此时 has_cargo_toml / has_dotnet_proj 已完整判定）
        for ((name_off, path), (name_lower, mut flags, fmtime)) in
            pending_dirs.drain(..).zip(pending_dir_meta.drain(..))
        {
            if nodes.len() >= max_entries {
                break;
            }
            let is_link = flags & FLAG_LINK != 0;
            let should_prune = !is_link
                && rules.skips_folder(&name_lower, &path, has_cargo_toml, has_dotnet_proj);
            if should_prune {
                flags |= FLAG_PRUNED;
                pruned_dirs += 1;
            }
            let id = nodes.len() as u32;
            nodes.push(ArkeNode {
                up: (parent_id & NO_PARENT) | (u32::from(flags) << 28),
                name: name_off,
            });
            sizes.push(0);
            mtimes.push(fmtime);

            if !is_link && !should_prune {
                stack.push((id, path));
            }
        }
    }

    let distinct_names = dedup.len;
    drop(dedup); // 写盘前先释放去重表，降低峰值内存
    drop(pending_dirs);
    drop(pending_dir_meta);
    drop(stack);

    // 原子写出 ARKEIDX8 + OIMETA01 到临时文件再 rename
    if let Some(parent) = out_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp_path = out_path.with_extension("bin.tmp");
    write_arkeidx8(
        &tmp_path,
        &roots,
        rules.fingerprint(),
        &pool,
        &nodes,
        &sizes,
        &mtimes,
        &big_ids,
        &big_sizes,
    )?;
    let file_bytes = fs::metadata(&tmp_path).map(|m| m.len()).unwrap_or(0);
    if out_path.exists() {
        let _ = fs::remove_file(out_path);
    }
    fs::rename(&tmp_path, out_path).map_err(|e| format!("原子替换索引文件失败: {e}"))?;

    let elapsed_ms = start.elapsed().as_millis() as u64;
    crate::log::info(format!(
        "ARKEIDX8 建库完成: {} 节点, {} 去重名字, 剪枝 {} 目录, 大小 {:.1}MB, 耗时 {}ms",
        nodes.len(),
        distinct_names,
        pruned_dirs,
        file_bytes as f64 / (1024.0 * 1024.0),
        elapsed_ms
    ));

    Ok(BuildSummary {
        total_nodes: nodes.len(),
        distinct_names,
        pruned_dirs,
        pool_bytes: pool.len(),
        file_bytes,
        elapsed_ms,
    })
}

#[allow(clippy::too_many_arguments)]
fn write_arkeidx8(
    path: &Path,
    roots: &[PathBuf],
    excluded_hash: u32,
    pool: &[u8],
    nodes: &[ArkeNode],
    sizes: &[u32],
    mtimes: &[u32],
    big_ids: &[u32],
    big_sizes: &[u64],
) -> Result<(), String> {
    let f = File::create(path).map_err(|e| format!("创建索引文件失败: {e}"))?;
    let mut w = BufWriter::with_capacity(256 * 1024, f);

    let built_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    // 构造头部（若 root 列表 <= 0x60 则严格使用 0x90 标准固定头，与 ArkeIndex::load_file 完全对齐）
    let mut hdr = Vec::with_capacity(0x90);
    hdr.extend_from_slice(b"ARKEIDX8");
    hdr.extend_from_slice(&built_at.to_le_bytes());
    hdr.extend_from_slice(&excluded_hash.to_le_bytes());
    hdr.extend_from_slice(&(roots.len() as u32).to_le_bytes());
    for root in roots {
        let s = root.to_string_lossy();
        let b = s.as_bytes();
        hdr.extend_from_slice(&(b.len() as u32).to_le_bytes());
        hdr.extend_from_slice(b);
    }

    if hdr.len() <= 0x60 {
        hdr.resize(0x60, 0);
        hdr.extend_from_slice(&(pool.len() as u64).to_le_bytes());
        hdr.extend_from_slice(&(nodes.len() as u64).to_le_bytes());
        hdr.resize(0x90, 0);
    } else {
        let pad = align8(hdr.len());
        hdr.resize(pad, 0);
        hdr.extend_from_slice(&(pool.len() as u64).to_le_bytes());
        hdr.extend_from_slice(&(nodes.len() as u64).to_le_bytes());
        hdr.resize(align8(hdr.len() + 0x20), 0);
    }

    let pool_start = hdr.len();
    w.write_all(&hdr).map_err(|e| e.to_string())?;
    w.write_all(pool).map_err(|e| e.to_string())?;

    // 8 字节对齐后写入 Node 列
    let nodes_start = align8(pool_start + pool.len());
    let gap = nodes_start - (pool_start + pool.len());
    if gap > 0 {
        w.write_all(&vec![0u8; gap]).map_err(|e| e.to_string())?;
    }

    // 小端平台上按列批量写入，避免数百万次 write_all 调用开销
    #[cfg(target_endian = "little")]
    {
        let node_bytes = unsafe {
            std::slice::from_raw_parts(nodes.as_ptr() as *const u8, nodes.len() * 8)
        };
        w.write_all(node_bytes).map_err(|e| e.to_string())?;
    }
    #[cfg(not(target_endian = "little"))]
    for node in nodes {
        w.write_all(&node.up.to_le_bytes())
            .map_err(|e| e.to_string())?;
        w.write_all(&node.name.to_le_bytes())
            .map_err(|e| e.to_string())?;
    }

    // 追加 OIMETA01 元数据列（sizes / mtimes / big_ids / big_sizes），不破坏旧版读取兼容性
    let nodes_end = nodes_start + nodes.len() * 8;
    let meta_start = align8(nodes_end);
    let mgap = meta_start - nodes_end;
    if mgap > 0 {
        w.write_all(&vec![0u8; mgap]).map_err(|e| e.to_string())?;
    }

    #[cfg(target_endian = "little")]
    {
        let size_bytes = unsafe {
            std::slice::from_raw_parts(sizes.as_ptr() as *const u8, sizes.len() * 4)
        };
        let mtime_bytes = unsafe {
            std::slice::from_raw_parts(mtimes.as_ptr() as *const u8, mtimes.len() * 4)
        };
        w.write_all(size_bytes).map_err(|e| e.to_string())?;
        w.write_all(mtime_bytes).map_err(|e| e.to_string())?;
    }
    #[cfg(not(target_endian = "little"))]
    {
        for &s in sizes {
            w.write_all(&s.to_le_bytes()).map_err(|e| e.to_string())?;
        }
        for &t in mtimes {
            w.write_all(&t.to_le_bytes()).map_err(|e| e.to_string())?;
        }
    }
    w.write_all(&(big_ids.len() as u32).to_le_bytes())
        .map_err(|e| e.to_string())?;
    w.write_all(&0u32.to_le_bytes()).map_err(|e| e.to_string())?;
    #[cfg(target_endian = "little")]
    {
        let big_id_bytes = unsafe {
            std::slice::from_raw_parts(big_ids.as_ptr() as *const u8, big_ids.len() * 4)
        };
        w.write_all(big_id_bytes).map_err(|e| e.to_string())?;
    }
    #[cfg(not(target_endian = "little"))]
    for &bid in big_ids {
        w.write_all(&bid.to_le_bytes()).map_err(|e| e.to_string())?;
    }
    let big_ids_end = meta_start + sizes.len() * 4 + mtimes.len() * 4 + 8 + big_ids.len() * 4;
    let bgap = align8(big_ids_end) - big_ids_end;
    if bgap > 0 {
        w.write_all(&vec![0u8; bgap]).map_err(|e| e.to_string())?;
    }
    #[cfg(target_endian = "little")]
    {
        let big_size_bytes = unsafe {
            std::slice::from_raw_parts(big_sizes.as_ptr() as *const u8, big_sizes.len() * 8)
        };
        w.write_all(big_size_bytes).map_err(|e| e.to_string())?;
    }
    #[cfg(not(target_endian = "little"))]
    for &bs in big_sizes {
        w.write_all(&bs.to_le_bytes()).map_err(|e| e.to_string())?;
    }
    w.write_all(&(meta_start as u64).to_le_bytes())
        .map_err(|e| e.to_string())?;
    w.write_all(META_MAGIC).map_err(|e| e.to_string())?;

    w.flush().map_err(|e| e.to_string())
}

fn append_pool_entry(pool: &mut Vec<u8>, name: &str) {
    let mask = char_mask(name);
    for k in 0..5 {
        pool.push(((mask >> (k * 7)) & 0x7F) as u8);
    }
    let bytes = name.as_bytes();
    if bytes.len() < 0x7F {
        pool.push(bytes.len() as u8);
    } else {
        let clamped = bytes.len().min(0x3FFF);
        pool.push(0x7F);
        pool.push(((clamped >> 7) & 0x7F) as u8);
        pool.push((clamped & 0x7F) as u8);
    }
    let write_len = bytes.len().min(0x3FFF);
    pool.extend_from_slice(&bytes[..write_len]);
    while pool.len() % 4 != 0 {
        pool.push(0);
    }
}

fn char_mask(name: &str) -> u32 {
    let mut mask = 0u32;
    for ch in name.chars() {
        if ch.is_ascii_alphabetic() {
            mask |= 1 << (ch.to_ascii_lowercase() as u8 - b'a');
        } else if ch.is_ascii_digit() {
            mask |= MASK_DIGIT;
        } else if ch == '.' {
            mask |= MASK_DOT;
        } else if ch == '_' {
            mask |= MASK_UNDER;
        } else if ch == '-' {
            mask |= MASK_DASH;
        } else if ch == ' ' {
            mask |= MASK_SPACE;
        } else if !ch.is_ascii() {
            mask |= MASK_NON_ASCII;
        }
    }
    mask
}

fn normalize_path_key(raw: &str) -> String {
    raw.trim()
        .trim_start_matches(r"\\?\")
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

fn key_within(child: &str, parent: &str) -> bool {
    child.starts_with(parent) && child.as_bytes().get(parent.len()) == Some(&b'\\')
}

fn resolve_roots(cfg: &InputConfig) -> Vec<PathBuf> {
    if !cfg.search_roots.is_empty() {
        return cfg
            .search_roots
            .iter()
            .map(PathBuf::from)
            .filter(|p| p.exists())
            .collect();
    }
    let mut roots = Vec::new();
    for drive in b'C'..=b'Z' {
        let p = PathBuf::from(format!("{}:\\", drive as char));
        if p.exists() {
            roots.push(p);
        }
    }
    roots
}

#[cfg(windows)]
#[inline]
fn entry_meta_fast(item: &fs::DirEntry) -> (bool, bool, bool, u64, u32) {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0002;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

    if let Ok(meta) = item.metadata() {
        let attrs = meta.file_attributes();
        let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
        let is_link = attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0;
        let is_hidden = attrs & FILE_ATTRIBUTE_HIDDEN != 0;
        let size = if is_dir { 0 } else { meta.file_size() };
        // Windows FILETIME (100ns ticks since 1601-01-01) -> Unix seconds
        let ft = meta.last_write_time();
        let mtime = if ft >= 116_444_736_000_000_000 {
            let secs = (ft - 116_444_736_000_000_000) / 10_000_000;
            secs.min(u32::MAX as u64) as u32
        } else {
            0
        };
        (is_dir, is_link, is_hidden, size, mtime)
    } else if let Ok(ft) = item.file_type() {
        (ft.is_dir(), ft.is_symlink(), false, 0, 0)
    } else {
        (false, false, false, 0, 0)
    }
}

#[cfg(not(windows))]
#[inline]
fn entry_meta_fast(item: &fs::DirEntry) -> (bool, bool, bool, u64, u32) {
    if let Ok(meta) = item.metadata() {
        let is_dir = meta.is_dir();
        let size = if is_dir { 0 } else { meta.len() };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs().min(u32::MAX as u64) as u32)
            .unwrap_or(0);
        (is_dir, meta.file_type().is_symlink(), false, size, mtime)
    } else if let Ok(ft) = item.file_type() {
        (ft.is_dir(), ft.is_symlink(), false, 0, 0)
    } else {
        (false, false, false, 0, 0)
    }
}

#[inline]
fn align8(x: usize) -> usize {
    (x + 7) & !7
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::arke_index::ArkeIndexSet;

    #[test]
    fn test_build_and_mmap_roundtrip_with_skip_build_dirs() {
        let mut cfg = InputConfig::default();
        cfg.search_roots = vec![env!("CARGO_MANIFEST_DIR").to_string()];
        cfg.skip_build_dirs = true;

        let tmp_dir = std::env::temp_dir().join("oneinput_arke_build_test");
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();
        let out_file = tmp_dir.join("index.bin");

        let summary = build_to_file(&cfg, &out_file).expect("build ARKEIDX8");
        assert!(out_file.exists());
        assert!(summary.total_nodes > 5);
        assert!(summary.pruned_dirs >= 1, "target/ next to Cargo.toml should be pruned");

        let set = ArkeIndexSet::load_dir(&tmp_dir).expect("mmap built index.bin");
        assert!(set.has_meta, "OIMETA01 metadata trailer should be loaded");
        let cargo_hits = set.search("Cargo.toml", 5);
        assert!(!cargo_hits.is_empty());
        assert!(cargo_hits[0].size.unwrap_or(0) > 0, "Cargo.toml size should be recorded");
        assert!(cargo_hits[0].mtime.unwrap_or(0) > 1_000_000_000, "Cargo.toml mtime should be recorded");

        // 分类筛选：Code 应命中 .rs/.toml，排除目录
        let code_hits = set.search_filtered(
            "ui",
            super::super::arke_index::FileCategory::Code,
            super::super::arke_index::FileSizeFilter::Any,
            super::super::arke_index::FileTimeFilter::Any,
            super::super::config::FileSortMode::MtimeDesc,
            20,
        );
        assert!(code_hits.iter().any(|h| h.name == "ui.rs"));
        assert!(code_hits.iter().all(|h| !h.is_dir));

        // 排序：SizeDesc 时文件按大小降序，且文件夹统一置后
        let size_desc = set.search_filtered(
            "s",
            super::super::arke_index::FileCategory::All,
            super::super::arke_index::FileSizeFilter::Any,
            super::super::arke_index::FileTimeFilter::Any,
            super::super::config::FileSortMode::SizeDesc,
            30,
        );
        let mut seen_dir = false;
        let mut prev_sz = u64::MAX;
        for h in &size_desc {
            if h.is_dir {
                seen_dir = true;
            } else {
                assert!(!seen_dir, "files must precede dirs when sorting by size");
                let sz = h.size.unwrap_or(0);
                assert!(sz <= prev_sz, "files must be sorted descending by size");
                prev_sz = sz;
            }
        }

        // 目录 target 本身应保留可搜，但其内部产物 (如 .d / .rlib / oneinput.exe) 不应被索引
        let target_dir_hits = set.search("target", 5);
        assert!(target_dir_hits.iter().any(|h| h.is_dir && h.name == "target"));
        let inner_hits = set.search("oneinput.exe", 10);
        assert!(
            inner_hits.iter().all(|h| !h.dir.to_lowercase().contains(r"\target\")),
            "contents inside target/ must not be indexed: {:?}",
            inner_hits.iter().map(|h| format!("{}\\{}", h.dir, h.name)).collect::<Vec<_>>()
        );

        drop(set);
        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
