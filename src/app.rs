//! 速览文件：一个透明置顶无边框窗口，多个文件夹分组展示，资源管理器式交互。

use std::collections::BTreeSet;
use std::path::PathBuf;
use crate::config::Config;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use cpui::{
    Align, App, AppControl, Appearance, Color, IconName, Key, Options, Shortcut, Sizing, TextScale, Theme, Ui, Window, Waker,
};

use crate::fs::{Entry, SortKey, SortOrder, SortRule, dir_size, fmt_mtime, format_size, icon_of, read_dir, sort_entries};
use crate::log;
use crate::settings::{Settings, folder_available, format_hex_color, parse_hex_color};
#[cfg(windows)]
use crate::win::{self, Native, NativeEvent};
use crate::hotkey::{hint, parse_hotkey};

static MAIN: OnceLock<Window> = OnceLock::new();
fn main_window() -> Window { *MAIN.get_or_init(|| Window::MAIN) }
static QUICK: OnceLock<Window> = OnceLock::new();
fn quick_window() -> Window { *QUICK.get_or_init(|| Window::named("quick")) }
const QUICK_TITLE: &str = "QuickFileQuick";
static CLIPBOARD: OnceLock<Window> = OnceLock::new();
fn clipboard_window() -> Window { *CLIPBOARD.get_or_init(|| Window::named("clipboard")) }
const CLIPBOARD_TITLE: &str = "QuickFileClipboard";
static BALL_TOOL: OnceLock<Window> = OnceLock::new();
fn ball_tool_window() -> Window { *BALL_TOOL.get_or_init(|| Window::named("ball-tool")) }
const BALL_TOOL_TITLE: &str = "QuickFileBallTool";

/// 判断 `dest_parent` 是否就是 `src` 本身或其子目录（防止把文件夹拖进自身造成无限递归）。
fn is_same_or_subpath(src: &std::path::Path, dest_parent: &std::path::Path) -> bool {
    let Ok(s) = std::fs::canonicalize(src) else { return false };
    let Ok(d) = std::fs::canonicalize(dest_parent) else { return false };
    d.starts_with(&s)
}

/// 找出 `paths` 中在 `into` 目录下已存在同名目标的文件名列表。
fn find_conflicts(paths: &[PathBuf], into: &std::path::Path) -> Vec<String> {
    paths.iter()
        .filter_map(|src| {
            let name = src.file_name()?;
            if name.is_empty() { return None; }
            if src.is_dir() && is_same_or_subpath(src, into) { return None; }
            if into.join(name).exists() {
                Some(name.to_string_lossy().into_owned())
            } else {
                None
            }
        })
        .collect()
}

/// 目标目录里的落点：`overwrite` 为 false 且同名已存在时自动加序号。
fn resolve_dest(src: &PathBuf, into: &PathBuf, overwrite: bool) -> PathBuf {
    let name = src.file_name().unwrap_or_default();
    let mut dest = into.join(name);
    if dest.exists() && !overwrite {
        let stem = src.file_stem().unwrap_or_default().to_string_lossy();
        let ext = src.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
        let mut i = 2usize;
        loop {
            let file_name = if ext.is_empty() {
                format!("{stem} ({i})")
            } else {
                format!("{stem} ({i}).{ext}")
            };
            let candidate = into.join(file_name);
            if !candidate.exists() { dest = candidate; break; }
            i += 1;
        }
    }
    dest
}

/// 进度计量器：按 ~180ms 节流回调当前速度，避免高频刷新 UI。
struct CopyMeter<'a> {
    started: Instant,
    last_tick: Instant,
    last_bytes: u64,
    done_bytes: u64,
    total_bytes: u64,
    speed_bps: u64,
    buf: Vec<u8>,
    on_progress: &'a mut dyn FnMut(&str, u64, u64, u64),
}

impl<'a> CopyMeter<'a> {
    fn new(total_bytes: u64, on_progress: &'a mut dyn FnMut(&str, u64, u64, u64)) -> Self {
        let now = Instant::now();
        Self {
            started: now,
            last_tick: now,
            last_bytes: 0,
            done_bytes: 0,
            total_bytes,
            speed_bps: 0,
            buf: vec![0u8; 128 * 1024],
            on_progress,
        }
    }

    fn copy_file(&mut self, src: &std::path::Path, dest: &std::path::Path) -> std::io::Result<()> {
        use std::io::{Read, Write};
        if src == dest {
            return Ok(());
        }
        let name = src.file_name().unwrap_or_default().to_string_lossy().into_owned();
        (self.on_progress)(&name, self.done_bytes, self.total_bytes, self.speed_bps);
        let mut reader = std::fs::File::open(src)?;
        let mut writer = std::fs::File::create(dest)?;
        loop {
            let n = reader.read(&mut self.buf)?;
            if n == 0 {
                break;
            }
            writer.write_all(&self.buf[..n])?;
            self.done_bytes += n as u64;
            let dt = self.last_tick.elapsed().as_secs_f64();
            if dt >= 0.18 {
                self.speed_bps = ((self.done_bytes - self.last_bytes) as f64 / dt) as u64;
                self.last_tick = Instant::now();
                self.last_bytes = self.done_bytes;
                (self.on_progress)(&name, self.done_bytes, self.total_bytes, self.speed_bps);
            }
        }
        Ok(())
    }

    fn copy_dir(&mut self, src: &std::path::Path, dest: &std::path::Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dest)?;
        for item in std::fs::read_dir(src)? {
            let item = item?;
            let to = dest.join(item.file_name());
            if item.file_type()?.is_dir() {
                self.copy_dir(&item.path(), &to)?;
            } else {
                self.copy_file(&item.path(), &to)?;
            }
        }
        Ok(())
    }
}

/// 把外部拖进/粘贴进来的文件/文件夹复制到当前浏览目录；`overwrite` 为 false 时同名自动加序号。
fn import_dropped(
    paths: &[PathBuf],
    into: &PathBuf,
    overwrite: bool,
    on_progress: &mut dyn FnMut(&str, u64, u64, u64),
) -> (usize, u64, f64) {
    let total: u64 = paths.iter().map(|p| dir_size(p)).sum();
    let mut meter = CopyMeter::new(total, on_progress);
    let mut n = 0usize;
    for src in paths {
        let name = src.file_name().unwrap_or_default();
        if name.is_empty() { continue; }
        if src.is_dir() && is_same_or_subpath(src, into) {
            continue;
        }
        let dest = resolve_dest(src, into, overwrite);
        let result = if src.is_dir() {
            meter.copy_dir(src, &dest)
        } else {
            meter.copy_file(src, &dest)
        };
        if result.is_ok() { n += 1; }
    }
    (n, meter.done_bytes, meter.started.elapsed().as_secs_f64())
}

/// 把剪切/资源管理器剪切的文件/文件夹移动到当前浏览目录（跨盘时回退为复制后删除源）。
fn move_dropped(
    paths: &[PathBuf],
    into: &PathBuf,
    overwrite: bool,
    on_progress: &mut dyn FnMut(&str, u64, u64, u64),
) -> (usize, u64, f64) {
    let total: u64 = paths.iter().map(|p| dir_size(p)).sum();
    let mut meter = CopyMeter::new(total, on_progress);
    let mut n = 0usize;
    for src in paths {
        let name = src.file_name().unwrap_or_default();
        if name.is_empty() { continue; }
        if src.is_dir() && is_same_or_subpath(src, into) {
            continue;
        }
        let dest = resolve_dest(src, into, overwrite);
        if dest == *src { continue; }
        if dest.exists() {
            let _ = if dest.is_dir() { std::fs::remove_dir_all(&dest) } else { std::fs::remove_file(&dest) };
        }
        let result = match std::fs::rename(src, &dest) {
            Ok(()) => Ok(()),
            Err(_) => {
                let copied = if src.is_dir() {
                    meter.copy_dir(src, &dest)
                } else {
                    meter.copy_file(src, &dest)
                };
                match copied {
                    Ok(()) => if src.is_dir() { std::fs::remove_dir_all(src) } else { std::fs::remove_file(src) },
                    Err(e) => Err(e),
                }
            }
        };
        if result.is_ok() { n += 1; }
    }
    (n, meter.done_bytes, meter.started.elapsed().as_secs_f64())
}

fn fmt_speed_suffix(bytes: u64, elapsed: f64) -> String {
    if bytes == 0 {
        return String::new();
    }
    let bps = if elapsed > 0.001 { (bytes as f64 / elapsed) as u64 } else { bytes };
    format!(" ({} · {}/s)", format_size(bytes), format_size(bps))
}

#[cfg(windows)]
fn find_virtual_conflicts(descs: &[win::VirtualFileDesc], into: &std::path::Path) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut conflicts = Vec::new();
    for d in descs {
        let Some(first) = d.rel_path.components().next() else { continue };
        let top = first.as_os_str().to_string_lossy().into_owned();
        if seen.insert(top.clone()) && into.join(&top).exists() {
            conflicts.push(top);
        }
    }
    conflicts
}

/// 显示模式：列表 / 图标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    List,
    Icons,
}

/// 面板内容比普通窗口密，采用整数像素字号与 1.0 缩放，保证字体边缘锐利。
fn base_theme(font_size: u32, dark: bool) -> Theme {
    if !dark {
        return Theme::light().with_font_size(font_size);
    }
    let mut t = Theme::dark().with_font_size(font_size);
    t.background = Color::hex(0x131317);
    t.surface = Color::hex(0x1e1e24);
    t.muted = Color::hex(0x282832);
    t.border = Color::hex(0x3e3e4c);
    t.border_strong = Color::hex(0x525264);
    t.foreground = Color::hex(0xf2f2f7);
    t.muted_foreground = Color::hex(0x9a9aa6);
    t.secondary = Color::hex(0x2c2c36);
    t.secondary_foreground = Color::hex(0xe5e5ea);
    t.accent = Color::hex(0x3a86ff);
    t.accent_hover = Color::hex(0x5296ff);
    t.accent_active = Color::hex(0x2b6fe0);
    t.shadow = Color { r: 0.45, g: 0.62, b: 1.0, a: 0.14 };
    t
}

/// 右键菜单主题：固定 12px 字体，并调小行高与间距。
fn menu_theme(dark: bool) -> Theme {
    let mut t = base_theme(12, dark);
    t.row_height = 22.0;
    t.spacing = 4.0;
    t
}

static APP_ICON: &[u8] = include_bytes!("../icons/app-icon.png");
fn icon() -> cpui::Bitmap {
    cpui::Bitmap::from_png(APP_ICON).expect("内置应用图标解码失败")
}

/// 托盘菜单动作。
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrayClick {
    Double,
    Toggle,
    ToggleBall,
    ToggleBallPinned,
    ToggleAutoStart,
    Settings,
    Refresh,
    OpenProgramDir,
    TurnOffScreen,
    TurnOffScreenAndLock,
    CheckUpdate,
    Plugin(usize),
    PluginSettings,
    HttpServer(u16),
    StopAllHttpServers,
    Quit,
}

/// 右键菜单动作（对当前选中的文件生效）。
#[derive(Debug, Clone)]
enum MenuAction {
    Open,
    OpenLocation,
    OpenFolderInExplorer,
    OpenInTerminal,
    OpenInNotepadPP,
    BandizipAutoExtract,
    BandizipCreateZip,
    EditInPaint,
    CopyFiles,
    CutFiles,
    CopyPath,
    CopyFileName,
    CopyFileNameComma,
    Paste,
    Recycle,
    DeletePermanently,
    Rename,
    Refresh,
    ViewSha256,
    AddToStaging,
    RemoveFromStaging,
    ClearStaging,
    #[cfg_attr(not(windows), allow(dead_code))]
    Custom(usize),   // config.toml 里的 [[menu]] 索引
}

fn is_image_path(path: &str) -> bool {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" | "ico" | "tif" | "tiff")
}

fn is_archive_path(path: &str) -> bool {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "tbz2" | "xz" | "txz" | "zst"
            | "iso" | "cab" | "jar" | "apk" | "war" | "ear"
    )
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug)]
struct PendingAction {
    kind: MenuAction,
    /// 执行时用的文件（快照，避免 ui 借用冲突）
    paths: Vec<String>,
    /// 重命名用的新名字
    new_name: String,
}

enum PasteSource {
    Paths(Vec<PathBuf>),
    #[cfg(windows)]
    Virtual(Vec<win::VirtualFileDesc>),
}

enum PasteEvent {
    Progress {
        item_count: usize,
        done: u64,
        total: u64,
        bps: u64,
    },
    Done {
        folder_idx: usize,
        alias: String,
        move_mode: bool,
        overwrite: Option<bool>,
        count: usize,
        bytes: u64,
        elapsed: f64,
        error: Option<String>,
    },
}

struct PasteConflict {
    folder_idx: usize,
    source: PasteSource,
    into: PathBuf,
    conflicts: Vec<String>,
    move_mode: bool,
}

struct Sha256State {
    name: String,
    size_text: String,
    rx: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    result: Option<Result<String, String>>,
}

#[derive(Debug, Clone)]
enum UpdateStage {
    Checking,
    UpToDate { current: String },
    Available(crate::updater::UpdateInfo),
    Downloading { downloaded: u64, total: u64 },
    Extracting,
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BallMenuSource {
    Drop,
    Selection,
    Clipboard,
}

enum BallToolView {
    Menu { paths: Vec<String>, ocr_enabled: bool, source: BallMenuSource },
    TextMenu { text: String, source: BallMenuSource, show_translate: bool },
    TextResult { title: &'static str, text: String },
    Color(crate::clipboard::ColorValue, cpui::Bitmap),
    Qr { bmp: cpui::Bitmap, w: u32, h: u32, rgba: Vec<u8> },
    #[cfg(all(windows, feature = "plugin-input"))]
    Translate {
        query: String,
        items: Vec<(String, String)>,
        started_at: Instant,
    },
    Hashes {
        name: String,
        md5: Option<Result<String, String>>,
        sha256: Option<Result<String, String>>,
    },
    Lockers {
        name: String,
        path: PathBuf,
        result: Result<Vec<crate::ball_tools::LockInfo>, String>,
    },
    Ports {
        name: String,
        path: PathBuf,
        result: Result<Vec<crate::ball_tools::PortEntry>, String>,
    },
    #[cfg(all(windows, feature = "plugin-shot"))]
    QrDecode {
        name: String,
        result: Result<Vec<String>, String>,
    },
    HttpServer {
        port: u16,
        root: String,
        ips: Vec<String>,
        qr: Option<(cpui::Bitmap, u32, u32, Vec<u8>)>,
    },
}

enum ClipPreview {
    Color(crate::clipboard::ColorValue, cpui::Bitmap),
    Base64 { title: &'static str, text: String },
    Qr { bmp: cpui::Bitmap, w: u32, h: u32, rgba: Vec<u8> },
}

pub struct FilesApp {
    cfg: Config,
    settings: Settings,
    /// 每个文件夹的文件列表，索引和 settings.folders 对齐
    lists: Vec<Vec<Entry>>,
    /// 每个文件夹的多选集合
    selections: Vec<BTreeSet<usize>>,
    /// 每个文件夹当前焦点行
    focused: Vec<Option<usize>>,
    /// 排序下拉正在编辑的临时值（文件夹索引 -> 规则）
    sort_edits: Vec<SortRule>,
    status: String,
    status_at: Instant,
    /// 设置面板是否展开
    show_settings: bool,
    /// 开机自启状态（以 Windows 注册表 HKCU\...\Run 为准）
    #[cfg_attr(not(windows), allow(dead_code))]
    auto_start: bool,
    /// 添加文件夹 dialog 是否请求
    pending_add_folder: bool,
    /// 重命名 dialog：索引（文件夹）+ 新名字
    rename_folder: Option<usize>,
    rename_index: Option<usize>,
    rename_text: String,
    pending_open_rename: bool,
    /// 快速新建文件/文件夹弹窗
    new_item_folder: Option<usize>,
    new_item_kind: Option<crate::create::NewKind>,
    new_item_name: String,
    new_item_error: Option<String>,
    pending_open_new_item: bool,
    new_item_select_stem: bool,
    /// 粘贴/拖入同名冲突弹窗
    paste_conflict: Option<PasteConflict>,
    pending_open_conflict: bool,
    /// 后台粘贴/拖入任务通道（实时显示速度与进度）
    paste_rx: Option<std::sync::mpsc::Receiver<PasteEvent>>,
    /// 查看文件 SHA256 弹窗
    sha256_dialog: Option<Sha256State>,
    pending_open_sha256: bool,
    /// 软件更新状态与后台任务通道
    update_stage: Option<UpdateStage>,
    update_rx: Option<std::sync::mpsc::Receiver<crate::updater::UpdateProgress>>,
    pending_open_update: bool,
    pending_apply_update: Option<PathBuf>,
    /// 待执行的右键/键盘动作，在 ui 外做（避免 ui 借用冲突）
    pending: Vec<PendingAction>,
    /// 待写入剪贴板的路径文本（ui.copy_text 只能在 ui() 里调）
    pending_text: Option<String>,
    /// 当前正在操作的文件夹索引（快捷键 / 右键用）
    active_folder: usize,
    /// 缓存主窗口 HWND，隐藏后仍可用 IsWindowVisible 判定真实状态
    #[cfg_attr(not(windows), allow(dead_code))]
    main_hwnd: usize,
    /// 图标模式右键菜单锚点（每帧用最新 resp 更新，保证菜单能打开也能正常关闭）
    icon_menu_target: Option<cpui::Response>,
    /// 显示模式（列表 / 图标），设置面板可切换
    view_mode: ViewMode,
    /// 文件夹大小缓存（路径 -> (统计时刻, 字节数)），避免每帧递归扫描
    folder_sizes: std::collections::HashMap<String, (Instant, u64)>,
    /// 添加到压缩包弹窗
    zip_folder: Option<usize>,
    zip_paths: Vec<String>,
    zip_text: String,
    zip_fmt: String,
    pending_open_zip: bool,
    /// 系统总 CPU 与内存占用率（共享全局 2 秒采样缓存）
    sys_stats: (u8, u8),
    sys_visible: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// 系统文件图标缓存（普通文件按扩展名缓存，目录/exe/lnk 等按完整路径缓存）
    #[cfg_attr(not(windows), allow(dead_code))]
    sys_icons: std::collections::HashMap<String, Option<cpui::Bitmap>>,
    /// 底部文件暂存区条目与选择状态
    staging_entries: Vec<Entry>,
    staging_sel: BTreeSet<usize>,
    staging_focused: Option<usize>,
    staging_active: bool,
    staging_rect: Option<(f32, f32, f32, f32)>,
    staging_hover: Option<usize>,
    staging_menu_target: Option<cpui::Response>,
    /// 快捷弹出菜单悬停索引与清空确认弹窗状态
    quick_hover: Option<usize>,
    confirm_clear_quick: bool,
    /// 独立快捷窗口状态
    quick_win_open: bool,
    quick_win_opened_at: Instant,
    quick_win_was_focused: bool,
    quick_win_hover: Option<usize>,
    quick_win_styled: bool,
    quick_win_from_ball: bool,
    pending_quit: bool,
    /// 历史剪贴板及其独立弹出窗口状态
    clipboard: crate::clipboard::ClipboardHistory,
    clip_win_open: bool,
    clip_win_opened_at: Instant,
    clip_win_was_focused: bool,
    clip_win_styled: bool,
    clip_query: String,
    clip_page: usize,
    clip_hover: Option<usize>,
    clip_confirm_clear: bool,
    clip_preview: Option<ClipPreview>,
    clip_notice: Option<(String, Instant)>,
    pending_toggle_clipboard: bool,
    #[cfg(all(windows, feature = "plugin-shot"))]
    ocr_ui: crate::plugins::ocr::OcrUiState,
    #[cfg(all(windows, feature = "plugin-input"))]
    input_panel: crate::plugins::input::panel::InputPanelState,
    ball_tool_open: bool,
    ball_tool_opened_at: Instant,
    ball_tool_was_focused: bool,
    ball_tool_styled: bool,
    ball_tool_view: Option<BallToolView>,
    ball_tool_notice: Option<(String, Instant)>,
    ball_tool_hover: Option<usize>,
    ball_tool_last_pointer: Option<(f32, f32)>,
    ball_hash_rx: Option<std::sync::mpsc::Receiver<(Result<String, String>, Result<String, String>)>>,
    #[cfg(all(windows, feature = "plugin-input"))]
    ball_translate_rx: Option<std::sync::mpsc::Receiver<(String, String)>>,
    pending_open_http: Option<u16>,
    ball_synced: bool,
    #[cfg(windows)]
    native: Option<Native>,
    #[cfg(not(windows))]
    #[allow(dead_code)]
    native: Option<()>,
    waker: Option<Waker>,
    opened: bool,
    /// 目录变化监听（Windows 线程往里送）
    #[cfg(windows)]
    dir_watcher: Option<win::DirWatcher>,
    #[cfg(windows)]
    watched_paths: Vec<String>,
    #[cfg(not(windows))]
    #[allow(dead_code)]
    dir_watcher: Option<()>,
    last_refresh: Instant,
    /// 窗口刚显示时应用透明度/层级/边缘缩放（只做一次）
    #[cfg_attr(not(windows), allow(dead_code))]
    native_ready: bool,
    /// 文件区高度：只有一个文件夹时撑满窗口，多个文件夹时沿用原高度。
    list_height: f32,
    plugins: Vec<crate::plugins::PluginEntry>,
}

#[cfg(windows)]
fn run_command(cmdline: &str) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let cmd: Vec<u16> = OsStr::new("cmd").encode_wide().chain(std::iter::once(0)).collect();
    let args: Vec<u16> = OsStr::new(&format!("/c {}", cmdline)).encode_wide().chain(std::iter::once(0)).collect();
    unsafe {
        ShellExecuteW(std::ptr::null_mut(), std::ptr::null(), cmd.as_ptr(), args.as_ptr(), std::ptr::null(), 0);
    }
}

impl FilesApp {
    pub fn new(cfg: Config) -> Self {
        let mut settings = Settings::load();
        #[cfg(windows)]
        win::set_ball_pinned(settings.ball_pinned);
        // 显示模式 / 主题以 config.json 里记住的为准；config.toml 只提供首次默认值。
        if !matches!(settings.theme.as_str(), "light" | "dark") {
            settings.theme = cfg.theme.clone();
        }
        let view_mode = if settings.view_mode == "icons" { ViewMode::Icons } else { ViewMode::List };
        let init_status = format!("{} 显示/隐藏；文件夹列表右键可管理", hint(&cfg.hotkey_toggle));
        #[cfg(windows)]
        let auto_start = win::is_auto_start_enabled();
        #[cfg(not(windows))]
        let auto_start = false;
        let mut app = Self {
            cfg,
            lists: Vec::new(),
            selections: Vec::new(),
            focused: Vec::new(),
            sort_edits: Vec::new(),
            status: init_status,
            status_at: Instant::now(),
            show_settings: false,
            auto_start,
            pending_add_folder: false,
            rename_folder: None,
            rename_index: None,
            rename_text: String::new(),
            pending_open_rename: false,
            new_item_folder: None,
            new_item_kind: None,
            new_item_name: String::new(),
            new_item_error: None,
            pending_open_new_item: false,
            new_item_select_stem: false,
            paste_conflict: None,
            pending_open_conflict: false,
            paste_rx: None,
            sha256_dialog: None,
            pending_open_sha256: false,
            update_stage: None,
            update_rx: None,
            pending_open_update: false,
            pending_apply_update: None,
            zip_folder: None,
            zip_paths: Vec::new(),
            zip_text: String::new(),
            zip_fmt: "zip".into(),
            pending_open_zip: false,
            sys_stats: (0, 0),
            sys_visible: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            pending: Vec::new(),
            pending_text: None,
            active_folder: 0,
            main_hwnd: 0,
            icon_menu_target: None,
            view_mode,
            folder_sizes: std::collections::HashMap::new(),
            sys_icons: std::collections::HashMap::new(),
            staging_entries: Vec::new(),
            staging_sel: BTreeSet::new(),
            staging_focused: None,
            staging_active: false,
            staging_rect: None,
            staging_hover: None,
            staging_menu_target: None,
            quick_hover: None,
            confirm_clear_quick: false,
            quick_win_open: false,
            quick_win_opened_at: Instant::now(),
            quick_win_was_focused: false,
            quick_win_hover: None,
            quick_win_styled: false,
            quick_win_from_ball: false,
            pending_quit: false,
            clipboard: crate::clipboard::ClipboardHistory::load(settings.clipboard_max_count),
            clip_win_open: false,
            clip_win_opened_at: Instant::now(),
            clip_win_was_focused: false,
            clip_win_styled: false,
            clip_query: String::new(),
            clip_page: 0,
            clip_hover: None,
            clip_confirm_clear: false,
            clip_preview: None,
            clip_notice: None,
            pending_toggle_clipboard: false,
            #[cfg(all(windows, feature = "plugin-shot"))]
            ocr_ui: crate::plugins::ocr::OcrUiState::default(),
            #[cfg(all(windows, feature = "plugin-input"))]
            input_panel: crate::plugins::input::panel::InputPanelState::new(),
            ball_tool_open: false,
            ball_tool_opened_at: Instant::now(),
            ball_tool_was_focused: false,
            ball_tool_styled: false,
            ball_tool_view: None,
            ball_tool_notice: None,
            ball_tool_hover: None,
            ball_tool_last_pointer: None,
            ball_hash_rx: None,
            #[cfg(all(windows, feature = "plugin-input"))]
            ball_translate_rx: None,
            pending_open_http: None,
            ball_synced: false,
            #[cfg(windows)]
            native: None,
            #[cfg(not(windows))]
            native: None,
            waker: None,
            opened: false,
            #[cfg(windows)]
            dir_watcher: None,
            #[cfg(windows)]
            watched_paths: Vec::new(),
            #[cfg(not(windows))]
            dir_watcher: None,
            last_refresh: Instant::now(),
            native_ready: false,
            list_height: 180.0,
            plugins: Vec::new(),
            settings,
        };
        app.rebuild_lists();
        app.rebuild_staging();
        app
    }

    pub fn shared_options(cfg: &Config) -> Options {
        let dark = cfg.theme == "dark";
        Options::new(&cfg.title)
            .appearance(if dark { Appearance::Dark } else { Appearance::Light })
            .icon(icon())
            .app_id("QuickFile")
            .theme(base_theme(cfg.font_size_px(), dark))
            .text_scale(TextScale::Fixed(1.0))
    }

    fn is_dark(&self) -> bool {
        self.settings.theme == "dark"
    }

    fn window_options(&self) -> Options {
        let dark = self.is_dark();
        let (width, height) = self
            .settings
            .window_size
            .map(|(w, h)| (w.max(self.cfg.min_width), h.max(self.cfg.min_height)))
            .unwrap_or((self.cfg.width, self.cfg.height));
        let mut options = Options::new(&self.cfg.title)
            .size(width, height)
            .min_size(self.cfg.min_width, self.cfg.min_height)
            .decorations(false)
            .always_on_top(self.cfg.topmost())
            .appearance(if dark { Appearance::Dark } else { Appearance::Light })
            .icon(icon())
            .app_id("QuickFile");
        if let Some((x, y)) = self.settings.window_pos {
            options = options.position(x, y);
        }
        options
            .theme(base_theme(self.cfg.font_size_px(), dark))
            .text_scale(TextScale::Fixed(1.0))
    }

    fn set_status(&mut self, text: impl Into<String>) {
        self.status = text.into();
        self.status_at = Instant::now();
    }

    fn persist(&mut self) { self.settings.save(); }

    /// 按 settings.folders 重建文件列表（启动时 / 添加删除 / 手动刷新）。
    fn rebuild_lists(&mut self) {
        let show_hidden = self.cfg.show_hidden;
        let mut lists = Vec::with_capacity(self.settings.folders.len());
        let mut selections = Vec::with_capacity(self.settings.folders.len());
        let mut focused = Vec::with_capacity(self.settings.folders.len());
        let mut edits = Vec::with_capacity(self.settings.folders.len());
        for folder in &self.settings.folders {
            let mut entries = if folder_available(folder) {
                read_dir(std::path::Path::new(&folder.current), show_hidden).unwrap_or_default()
            } else {
                Vec::new()
            };
            sort_entries(&mut entries, &folder.sort);
            lists.push(entries);
            selections.push(BTreeSet::new());
            focused.push(None);
            edits.push(folder.sort);
        }
        self.lists = lists;
        self.selections = selections;
        self.focused = focused;
        self.sort_edits = edits;
        for i in 0..self.lists.len() { self.filter_hidden(i); }
        self.rebuild_staging();
    }

    /// 同步暂存区条目：原文件在磁盘上被删时自动移除，并保留有效选中状态。
    fn rebuild_staging(&mut self) {
        let prev_names: Vec<String> = self.staging_sel.iter()
            .filter_map(|&idx| self.staging_entries.get(idx).map(|e| e.path.to_string_lossy().into_owned()))
            .collect();
        if self.settings.prune_staging() {
            self.persist();
        }
        let mut entries = Vec::with_capacity(self.settings.staging.len());
        for raw in &self.settings.staging {
            let p = PathBuf::from(raw);
            let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
            let name = p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| raw.clone());
            let modified = meta.modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            entries.push(Entry {
                name,
                path: p,
                is_dir: meta.is_dir(),
                modified,
                size: if meta.is_file() { meta.len() } else { 0 },
                hidden: false,
            });
        }
        self.staging_entries = entries;
        self.staging_sel.clear();
        for (idx, e) in self.staging_entries.iter().enumerate() {
            let full = e.path.to_string_lossy();
            if prev_names.iter().any(|p| p == full.as_ref()) {
                self.staging_sel.insert(idx);
            }
        }
        if self.staging_entries.is_empty() {
            self.staging_focused = None;
        }
    }

    fn staging_selected_paths(&self) -> Vec<String> {
        self.staging_sel.iter()
            .filter_map(|&idx| self.staging_entries.get(idx))
            .map(|e| e.path.to_string_lossy().into_owned())
            .collect()
    }

    fn add_to_staging(&mut self, paths: &[PathBuf]) {
        let n = self.settings.add_staging(paths);
        if n > 0 {
            self.persist();
            self.rebuild_staging();
            self.set_status(format!("已暂存 {n} 项（仅保存快链）"));
        } else {
            self.set_status("所选文件已在暂存区中");
        }
    }

    fn refresh_one(&mut self, i: usize) {
        let Some(folder) = self.settings.folders.get(i) else { return };
        // 替换列表前先记下旧选中项的名字，排序/刷新后用名字找回对应行。
        let prev_names: Vec<String> = self.selections.get(i)
            .map(|sel| {
                let old = self.lists.get(i);
                sel.iter().filter_map(|&idx| old.and_then(|l| l.get(idx)).map(|e| e.name.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let mut entries = if folder_available(folder) {
            read_dir(std::path::Path::new(&folder.current), self.cfg.show_hidden).unwrap_or_default()
        } else { Vec::new() };
        sort_entries(&mut entries, &folder.sort);
        if let Some(list) = self.lists.get_mut(i) { *list = entries; }
        // 不再无条件清空选择：按名字找回之前的选中项；文件被删/改名则自然消失。
        if let (Some(sel), Some(list)) = (self.selections.get_mut(i), self.lists.get(i)) {
            sel.clear();
            for (idx, e) in list.iter().enumerate() {
                if prev_names.contains(&e.name) { sel.insert(idx); }
            }
        }
        self.last_refresh = Instant::now();
    }

    /// 返回当前文件夹的上一层（到配置的根文件夹为止）。
    fn go_up(&mut self, i: usize) {
        let Some(folder) = self.settings.folders.get(i) else { return };
        let current = folder.current.clone();
        let root = folder.path.clone();
        let current_p = std::path::Path::new(&current);
        if current_p == std::path::Path::new(&root) { return; }
        if let Some(parent) = current_p.parent() {
            if let Some(sel) = self.selections.get_mut(i) { sel.clear(); }
            if let Some(f) = self.focused.get_mut(i) { *f = None; }
            if let Some(folder) = self.settings.folders.get_mut(i) {
                folder.current = parent.to_string_lossy().replace('\\', "/");
            }
            self.persist();
            self.refresh_one(i);
        }
    }

    /// 按 Windows 文件属性过滤隐藏/系统项。默认显示，关掉时才过滤。
    #[cfg(windows)]
    fn filter_hidden(&mut self, i: usize) {
        if self.cfg.show_hidden { return; }
        if let Some(list) = self.lists.get_mut(i) {
            list.retain(|e| {
                let (hidden, system) = win::hidden_flags(std::path::Path::new(&e.path));
                !hidden && !system && !e.hidden
            });
        }
    }
    #[cfg(not(windows))]
    fn filter_hidden(&mut self, _i: usize) {}

    /// 当前文件夹里有选中的文件（用于右键菜单判断是否启用动作）。
    fn selected_paths(&self, i: usize) -> Vec<String> {
        let Some(list) = self.lists.get(i) else { return vec![] };
        let Some(sel) = self.selections.get(i) else { return vec![] };
        sel.iter().filter_map(|&idx| list.get(idx))
            .map(|e| e.path.to_string_lossy().into_owned())
            .collect()
    }

    fn queue_action(&mut self, i: usize, kind: MenuAction, new_name: String) {
        let mut paths = if matches!(kind, MenuAction::RemoveFromStaging) {
            self.staging_selected_paths()
        } else {
            self.selected_paths(i)
        };
        if paths.is_empty() && matches!(kind, MenuAction::OpenInTerminal) {
            if let Some(f) = self.settings.folders.get(i) {
                paths.push(f.current.clone());
            }
        }
        if paths.is_empty() && !matches!(kind, MenuAction::Refresh | MenuAction::Paste | MenuAction::ClearStaging) {
            self.set_status("先选中文件或文件夹");
            return;
        }
        self.pending.push(PendingAction { kind, paths, new_name });
    }

    fn queue_staging_action(&mut self, kind: MenuAction) {
        let paths = self.staging_selected_paths();
        if paths.is_empty() && !matches!(kind, MenuAction::ClearStaging) {
            self.set_status("先选中暂存区条目");
            return;
        }
        self.pending.push(PendingAction { kind, paths, new_name: String::new() });
    }

    /// 在后台线程执行粘贴/导入，并在状态栏实时汇报进度与速度。
    fn spawn_paste(
        &mut self,
        i: usize,
        source: PasteSource,
        into: PathBuf,
        move_mode: bool,
        overwrite: Option<bool>,
    ) {
        if self.paste_rx.is_some() {
            self.set_status("正在粘贴中，请稍候");
            return;
        }
        let item_count = match &source {
            PasteSource::Paths(paths) => paths.len(),
            #[cfg(windows)]
            PasteSource::Virtual(descs) => descs
                .iter()
                .filter_map(|d| d.rel_path.components().next().map(|c| c.as_os_str().to_os_string()))
                .collect::<BTreeSet<_>>()
                .len(),
        };
        let alias = self.settings.folders.get(i).map(|f| f.alias.clone()).unwrap_or_default();
        let (tx, rx) = std::sync::mpsc::channel();
        let wake = self.wake_fn();
        let ow = overwrite.unwrap_or(false);
        self.paste_rx = Some(rx);
        self.set_status(if move_mode {
            format!("正在移动 {item_count} 项…")
        } else {
            format!("正在粘贴 {item_count} 项…")
        });
        std::thread::spawn(move || {
            let mut on_progress = |_name: &str, done: u64, total: u64, bps: u64| {
                let _ = tx.send(PasteEvent::Progress {
                    item_count,
                    done,
                    total,
                    bps,
                });
                if let Some(w) = &wake {
                    w();
                }
            };
            let res: Result<(usize, u64, f64), String> = match source {
                PasteSource::Paths(paths) => {
                    let r = if move_mode {
                        move_dropped(&paths, &into, ow, &mut on_progress)
                    } else {
                        import_dropped(&paths, &into, ow, &mut on_progress)
                    };
                    Ok(r)
                }
                #[cfg(windows)]
                PasteSource::Virtual(descs) => {
                    win::paste_virtual_files_from_clipboard(&descs, &into, ow, |name, done, total, bps| {
                        on_progress(name, done, total, bps);
                    })
                }
            };
            match res {
                Ok((count, bytes, elapsed)) => {
                    let _ = tx.send(PasteEvent::Done {
                        folder_idx: i,
                        alias,
                        move_mode,
                        overwrite,
                        count,
                        bytes,
                        elapsed,
                        error: None,
                    });
                }
                Err(err) => {
                    let _ = tx.send(PasteEvent::Done {
                        folder_idx: i,
                        alias,
                        move_mode,
                        overwrite,
                        count: 0,
                        bytes: 0,
                        elapsed: 0.0,
                        error: Some(err),
                    });
                }
            }
            if let Some(w) = &wake {
                w();
            }
        });
    }

    fn poll_paste_events(&mut self) {
        let mut finished = None;
        if let Some(rx) = &self.paste_rx {
            let mut latest_prog = None;
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    PasteEvent::Progress { item_count, done, total, bps } => {
                        latest_prog = Some((item_count, done, total, bps));
                    }
                    PasteEvent::Done { folder_idx, alias, move_mode, overwrite, count, bytes, elapsed, error } => {
                        finished = Some((folder_idx, alias, move_mode, overwrite, count, bytes, elapsed, error));
                    }
                }
            }
            if finished.is_none() {
                if let Some((item_count, done, total, bps)) = latest_prog {
                    if done == 0 {
                        self.set_status(format!("正在粘贴 {item_count} 项…"));
                    } else if total > 0 {
                        let pct = ((done as f64 / total as f64) * 100.0).min(100.0) as u32;
                        self.set_status(format!(
                            "正在粘贴 {item_count} 项 · {pct}% · {}/s",
                            format_size(bps),
                        ));
                    } else {
                        self.set_status(format!(
                            "正在粘贴 {item_count} 项 · {} · {}/s",
                            format_size(done),
                            format_size(bps),
                        ));
                    }
                }
            }
        }
        if let Some((folder_idx, alias, move_mode, overwrite, count, bytes, elapsed, error)) = finished {
            self.paste_rx = None;
            if let Some(err) = error {
                self.set_status(format!("粘贴失败: {err}"));
                return;
            }
            let speed = fmt_speed_suffix(bytes, elapsed);
            if count > 0 {
                let msg = match (move_mode, overwrite) {
                    (true, None) => format!("已移动 {count} 项到 {alias}{speed}"),
                    (false, None) => format!("已导入 {count} 项到 {alias}{speed}"),
                    (true, Some(true)) => format!("已覆盖移动 {count} 项{speed}"),
                    (true, Some(false)) => format!("已重命名移动 {count} 项{speed}"),
                    (false, Some(true)) => format!("已覆盖导入 {count} 项{speed}"),
                    (false, Some(false)) => format!("已重命名导入 {count} 项{speed}"),
                };
                self.set_status(msg);
                if move_mode {
                    #[cfg(windows)]
                    win::clear_clipboard();
                }
                self.refresh_one(folder_idx);
            } else {
                self.set_status(if move_mode {
                    "移动失败：目标目录不可写或文件被占用"
                } else {
                    "导入失败：目标目录不可写或文件被占用"
                });
            }
        }
    }

    /// 将一批外部文件导入/移动到第 `i` 个文件夹的当前目录；若有同名文件则弹出覆盖/重命名提示。
    fn start_import(&mut self, i: usize, paths: Vec<PathBuf>, move_mode: bool) {
        let Some(folder) = self.settings.folders.get(i) else { return };
        let into = PathBuf::from(&folder.current);
        let conflicts = find_conflicts(&paths, &into);
        if conflicts.is_empty() {
            self.spawn_paste(i, PasteSource::Paths(paths), into, move_mode, None);
        } else {
            self.paste_conflict = Some(PasteConflict {
                folder_idx: i,
                source: PasteSource::Paths(paths),
                into,
                conflicts,
                move_mode,
            });
            self.pending_open_conflict = true;
        }
    }

    /// 导入远程桌面/UU远程等提供的虚拟文件（FileGroupDescriptorW + FileContents）。
    #[cfg(windows)]
    fn start_virtual_import(&mut self, i: usize, descs: Vec<win::VirtualFileDesc>) {
        let Some(folder) = self.settings.folders.get(i) else { return };
        let into = PathBuf::from(&folder.current);
        let conflicts = find_virtual_conflicts(&descs, &into);
        if conflicts.is_empty() {
            self.spawn_paste(i, PasteSource::Virtual(descs), into, false, None);
        } else {
            self.paste_conflict = Some(PasteConflict {
                folder_idx: i,
                source: PasteSource::Virtual(descs),
                into,
                conflicts,
                move_mode: false,
            });
            self.pending_open_conflict = true;
        }
    }

    /// 在资源管理器中打开指定路径（非 Windows 平台只给出提示）。
    fn queue_open_in_explorer(&mut self, path: &str) {
        #[cfg(windows)]
        self.pending.push(PendingAction {
            kind: MenuAction::OpenFolderInExplorer,
            paths: vec![path.to_string()],
            new_name: String::new(),
        });
        #[cfg(not(windows))]
        self.set_status(format!("资源管理器打开：{path}"));
    }

    fn queue_open_in_terminal(&mut self, path: &str) {
        #[cfg(windows)]
        self.pending.push(PendingAction {
            kind: MenuAction::OpenInTerminal,
            paths: vec![path.to_string()],
            new_name: String::new(),
        });
        #[cfg(not(windows))]
        self.set_status(format!("在终端打开：{path}"));
    }

    /// ui 外执行 Ctrl+C / Ctrl+Shift+C / 删除 / 重命名 / 右键动作。
    fn run_actions(&mut self) {
        let actions = std::mem::take(&mut self.pending);
        #[cfg(windows)]
        for action in actions {
            match action.kind {
                MenuAction::Open => {
                    if let Some(p) = action.paths.first() { win::shell_open(p); }
                }
                MenuAction::OpenLocation => {
                    if let Some(p) = action.paths.first() { win::open_location(p); }
                }
                MenuAction::OpenFolderInExplorer => {
                    if let Some(p) = action.paths.first() {
                        if std::path::Path::new(p).is_dir() {
                            win::shell_open(p);
                        } else {
                            win::open_location(p);
                        }
                    }
                }
                MenuAction::OpenInTerminal => {
                    if let Some(p) = action.paths.first() {
                        let path = std::path::Path::new(p);
                        let dir = if path.is_dir() {
                            p.clone()
                        } else {
                            path.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_else(|| p.clone())
                        };
                        win::open_powershell(&dir);
                    }
                }
                MenuAction::OpenInNotepadPP => {
                    for p in &action.paths {
                        if !std::path::Path::new(p).is_dir() {
                            win::open_with_app(&self.cfg.notepadpp, p);
                        }
                    }
                }
                MenuAction::BandizipAutoExtract => {
                    let archives: Vec<String> = action.paths.iter()
                        .filter(|p| !std::path::Path::new(p).is_dir() && is_archive_path(p))
                        .map(|p| format!("\"{}\"", p.replace('/', "\\")))
                        .collect();
                    if !archives.is_empty() {
                        let args = format!("bx -target:auto {}", archives.join(" "));
                        win::open_with_args(&self.cfg.bandizip, &args);
                    }
                }
                MenuAction::BandizipCreateZip => {
                    let out = action.new_name.trim();
                    if !out.is_empty() && !action.paths.is_empty() {
                        let ext = std::path::Path::new(out)
                            .extension()
                            .and_then(|e| e.to_str())
                            .unwrap_or("zip")
                            .to_ascii_lowercase();
                        let fmt = if ext == "tgz" { "tgz" } else { ext.as_str() };
                        let inputs: Vec<String> = action.paths.iter()
                            .map(|p| format!("\"{}\"", p.replace('/', "\\")))
                            .collect();
                        let args = format!("c -fmt:{fmt} \"{}\" {}", out.replace('/', "\\"), inputs.join(" "));
                        win::open_with_args(&self.cfg.bandizip, &args);
                        self.set_status(format!("正在打包为 .{ext}..."));
                    }
                }
                MenuAction::EditInPaint => {
                    if let Some(p) = action.paths.first() { win::edit_in_paint(p); }
                }
                MenuAction::AddToStaging => {
                    let pbufs: Vec<PathBuf> = action.paths.into_iter().map(PathBuf::from).collect();
                    self.add_to_staging(&pbufs);
                }
                MenuAction::RemoveFromStaging => {
                    let sel = std::mem::take(&mut self.staging_sel);
                    self.settings.remove_staging_indices(&sel);
                    self.staging_focused = None;
                    self.persist();
                    self.rebuild_staging();
                    self.set_status("已从暂存区移除（原文件未改动）");
                }
                MenuAction::ClearStaging => {
                    self.settings.staging.clear();
                    self.staging_sel.clear();
                    self.staging_focused = None;
                    self.persist();
                    self.rebuild_staging();
                    self.set_status("已清空暂存区");
                }
                MenuAction::CopyFiles => {
                    if win::copy_files(&action.paths) {
                        self.set_status(format!("已复制 {} 个文件（可粘贴到资源管理器）", action.paths.len()));
                    } else {
                        self.set_status("复制文件失败");
                    }
                }
                MenuAction::CutFiles => {
                    if win::cut_files(&action.paths) {
                        self.set_status(format!("已剪切 {} 个文件（粘贴后移动）", action.paths.len()));
                    } else {
                        self.set_status("剪切文件失败");
                    }
                }
                MenuAction::CopyPath => {
                    // CPUI 的剪贴板需要 Ui，只能在 ui() 里 copy_text；转由 pending_text 处理。
                    self.pending_text = Some(action.paths.join("\n"));
                }
                MenuAction::CopyFileName | MenuAction::CopyFileNameComma => {
                    let sep = if matches!(action.kind, MenuAction::CopyFileNameComma) { "," } else { "\n" };
                    let names: Vec<String> = action.paths.iter()
                        .filter_map(|p| std::path::Path::new(p).file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .collect();
                    self.pending_text = Some(names.join(sep));
                }
                MenuAction::Paste => {
                    if self.paste_rx.is_some() {
                        self.set_status("正在粘贴中，请稍候");
                        continue;
                    }
                    let (clip, cut) = win::clipboard_files();
                    if !clip.is_empty() {
                        let paths: Vec<PathBuf> = clip.into_iter().map(PathBuf::from).collect();
                        self.start_import(self.active_folder, paths, cut);
                    } else {
                        match win::clipboard_virtual_files() {
                            Ok(Some(vfiles)) => {
                                self.start_virtual_import(self.active_folder, vfiles);
                            }
                            Err(e) => {
                                self.set_status(format!("粘贴失败: {e}"));
                            }
                            Ok(None) => {
                                if let Some(folder) = self.settings.folders.get(self.active_folder) {
                                    let into = PathBuf::from(&folder.current);
                                    let alias = folder.alias.clone();
                                    match win::clipboard_save_image(&into) {
                                        Ok(Some(name)) => {
                                            self.set_status(format!("已粘贴图片到 {alias}: {name}"));
                                            self.refresh_one(self.active_folder);
                                        }
                                        Ok(None) => {
                                            self.set_status("剪贴板里没有可粘贴的文件或图片");
                                        }
                                        Err(e) => {
                                            self.set_status(format!("粘贴图片失败: {e}"));
                                        }
                                    }
                                } else {
                                    self.set_status("剪贴板里没有可粘贴的文件或图片");
                                }
                            }
                        }
                    }
                }
                MenuAction::Recycle => {
                    if win::recycle(&action.paths) {
                        self.set_status(format!("已删除 {} 项到回收站", action.paths.len()));
                        self.rebuild_lists();
                    } else {
                        self.set_status("删除失败或已取消");
                    }
                }
                MenuAction::DeletePermanently => {
                    if win::delete_permanently(&action.paths) {
                        self.set_status(format!("已彻底删除 {} 项", action.paths.len()));
                        self.rebuild_lists();
                    } else {
                        self.set_status("已取消或删除失败");
                    }
                }
                MenuAction::Rename => {
                    let Some(old) = action.paths.first() else { continue };
                    let new = action.new_name.trim();
                    if new.is_empty() { continue; }
                    let parent = PathBuf::from(old).parent().map(|p| p.to_path_buf()).unwrap_or_default();
                    let to = parent.join(new);
                    match std::fs::rename(old, &to) {
                        Ok(_) => { self.set_status(format!("已重命名为 {new}")); self.rebuild_lists(); }
                        Err(e) => self.set_status(format!("重命名失败：{e}")),
                    }
                }
                MenuAction::Refresh => self.rebuild_lists(),
                MenuAction::Custom(idx) => {
                    if let Some(cmd) = self.cfg.menu.get(idx) {
                        let already_quoted = cmd.command.contains("\"%1\"") || cmd.command.contains("'%1'");
                        for p in &action.paths {
                            let win_p = p.replace('/', "\\");
                            let arg = if already_quoted { win_p } else { format!("\"{win_p}\"") };
                            let cmdline = cmd.command.replace("%1", &arg);
                            run_command(&cmdline);
                        }
                        self.set_status(format!("已执行「{}」×{}", cmd.label, action.paths.len()));
                    }
                }
                MenuAction::ViewSha256 => {}
            }
        }
        #[cfg(not(windows))]
        for _ in actions {
            self.set_status("文件操作仅在 Windows 可用");
        }
    }


    /// 文件夹大小缓存：每 5 秒最多重算一次，避免每帧递归扫描。
    fn folder_size(&mut self, path: &str) -> u64 {
        let now = Instant::now();
        if let Some((at, bytes)) = self.folder_sizes.get(path) {
            if now.duration_since(*at) < Duration::from_secs(5) { return *bytes; }
        }
        let bytes = dir_size(std::path::Path::new(path));
        self.folder_sizes.insert(path.to_string(), (now, bytes));
        bytes
    }

    /// 获取条目对应的 Windows 资源管理器图标位图（开启 system_icons 时惰性提取并缓存）。
    #[cfg(windows)]
    fn sys_icon(&mut self, e: &Entry) -> Option<cpui::Bitmap> {
        if !self.cfg.system_icons {
            return None;
        }
        let ext = e.path.extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let per_file = e.is_dir
            || ext.is_empty()
            || matches!(ext.as_str(), "exe" | "lnk" | "ico" | "url" | "cur" | "ani" | "scr");
        let key = if per_file {
            e.path.to_string_lossy().into_owned()
        } else {
            format!("ext:{ext}")
        };
        if let Some(cached) = self.sys_icons.get(&key) {
            return cached.clone();
        }
        let bmp = win::shell_icon_rgba(&e.path.to_string_lossy())
            .and_then(|(w, h, rgba)| cpui::Bitmap::from_rgba(w, h, rgba));
        self.sys_icons.insert(key, bmp.clone());
        bmp
    }
    #[cfg(not(windows))]
    fn sys_icon(&mut self, _e: &Entry) -> Option<cpui::Bitmap> { None }

    fn open_zip_dialog_paths(&mut self, i: usize, paths: Vec<String>) {
        if paths.is_empty() {
            self.set_status("先选中文件或文件夹");
            return;
        }
        let default_name = if paths.len() == 1 {
            let p = std::path::Path::new(&paths[0]);
            let base = if p.is_dir() {
                p.file_name()
            } else {
                p.file_stem().or_else(|| p.file_name())
            };
            base.map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "archive".into())
        } else {
            let parent = self.settings.folders.get(i)
                .map(|f| PathBuf::from(&f.current))
                .or_else(|| std::path::Path::new(&paths[0]).parent().map(|d| d.to_path_buf()));
            parent
                .and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "archive".into())
        };
        self.zip_folder = Some(i);
        self.zip_paths = paths;
        self.zip_text = default_name;
        self.pending_open_zip = true;
    }

    fn open_zip_dialog(&mut self, i: usize) {
        let paths = self.selected_paths(i);
        self.open_zip_dialog_paths(i, paths);
    }

    fn open_sha256_dialog(&mut self, i: usize) {
        let Some(idx) = self.selections.get(i).and_then(|s| s.iter().next().copied()) else {
            return;
        };
        let Some(entry) = self.lists.get(i).and_then(|l| l.get(idx)) else {
            return;
        };
        if entry.is_dir {
            return;
        }
        let path = entry.path.clone();
        let name = entry.name.clone();
        let size_text = format_size(entry.size);
        #[cfg(windows)]
        let rx = {
            let (tx, rx) = std::sync::mpsc::channel();
            let waker = self.waker.clone();
            std::thread::spawn(move || {
                let res = win::file_sha256(&path);
                let _ = tx.send(res);
                if let Some(w) = waker {
                    w.wake();
                }
            });
            Some(rx)
        };
        #[cfg(not(windows))]
        let rx = None;
        self.sha256_dialog = Some(Sha256State {
            name,
            size_text,
            rx,
            result: None,
        });
        self.pending_open_sha256 = true;
    }

    fn wake_fn(&self) -> Option<Box<dyn Fn() + Send + Sync>> {
        self.waker.as_ref().map(|w| {
            let w = w.clone();
            Box::new(move || w.wake()) as Box<dyn Fn() + Send + Sync>
        })
    }

    fn start_check_update(&mut self) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.update_rx = Some(rx);
        self.update_stage = Some(UpdateStage::Checking);
        self.pending_open_update = true;
        crate::updater::spawn_check(self.cfg.update_mirror.clone(), tx, self.wake_fn());
    }

    fn start_download_update(&mut self, info: crate::updater::UpdateInfo) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.update_rx = Some(rx);
        self.update_stage = Some(UpdateStage::Downloading {
            downloaded: 0,
            total: info.size,
        });
        crate::updater::spawn_download_and_extract(info, tx, self.wake_fn());
    }

    fn poll_update_events(&mut self) {
        let mut finished = false;
        if let Some(rx) = &self.update_rx {
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    crate::updater::UpdateProgress::Checking => {
                        self.update_stage = Some(UpdateStage::Checking);
                    }
                    crate::updater::UpdateProgress::CheckDone(Ok(
                        crate::updater::CheckResult::UpToDate { current },
                    )) => {
                        self.update_stage = Some(UpdateStage::UpToDate { current });
                        finished = true;
                    }
                    crate::updater::UpdateProgress::CheckDone(Ok(
                        crate::updater::CheckResult::Available(info),
                    )) => {
                        self.update_stage = Some(UpdateStage::Available(info));
                        finished = true;
                    }
                    crate::updater::UpdateProgress::CheckDone(Err(err)) => {
                        self.update_stage = Some(UpdateStage::Error(err));
                        finished = true;
                    }
                    crate::updater::UpdateProgress::Downloading { downloaded, total } => {
                        self.update_stage = Some(UpdateStage::Downloading { downloaded, total });
                    }
                    crate::updater::UpdateProgress::Extracting => {
                        self.update_stage = Some(UpdateStage::Extracting);
                    }
                    crate::updater::UpdateProgress::ReadyToApply(staging) => {
                        self.update_stage = Some(UpdateStage::Extracting);
                        self.pending_apply_update = Some(staging);
                        finished = true;
                    }
                    crate::updater::UpdateProgress::Error(err) => {
                        self.update_stage = Some(UpdateStage::Error(err));
                        finished = true;
                    }
                }
            }
        }
        if finished {
            self.update_rx = None;
        }
    }

    fn panel(&mut self, ui: &mut Ui<'_>) {
        // 外部文件拖入：落到底部暂存区则只保存快链，落到上方文件夹区则复制文件。
        // 外部 OLE 拖放时 winit 不一定先触发 CursorMoved，用 Win32 实时光标坐标兜底判断落点。
        let dropped = ui.dropped_files().to_vec();
        if !dropped.is_empty() {
            #[cfg(windows)]
            let pointer_pos = win::cursor_client_logical(self.main_hwnd)
                .or(ui.input().pointer);
            #[cfg(not(windows))]
            let pointer_pos = ui.input().pointer;
            let over_staging = match (pointer_pos, self.staging_rect) {
                (Some((px, py)), Some((rx, ry, rw, rh))) => {
                    px >= rx && px <= rx + rw && py >= ry && py <= ry + rh
                }
                _ => false,
            };
            if over_staging {
                self.add_to_staging(&dropped);
            } else {
                self.start_import(self.active_folder, dropped, false);
            }
        }
        // 拖入提示用状态文字，避免和 widget tooltip 抢同一个浮层。
        if ui.files_hovering() {
            self.set_status("松开鼠标，把文件复制到当前文件夹");
        }

        let p = self.cfg.padding;
        // 收集文件区的逻辑矩形，供窗口子类判断「从文件区开始拖动」。
        let mut drag_zones: Vec<(f32, f32, f32, f32)> = Vec::new();
        // padding 是窗口整体边距：把整个内容包一层，四边都留白，不再顶到边框。
        ui.column().w_fill().fill().p(p).gap(6).children(|ui| {
            // 顶部标题栏（拖整个窗口）+ 导航/刷新/添加/切换视图/设置/关闭放一行。
            ui.row().w_fill().gap(6).children(|ui| {
            {
                let bar = ui.row().gap(6).drag_window().children(|ui| {
                    ui.icon(IconName::Folders).text_color(Color::hex(0x2563eb));
                    ui.title(&self.cfg.title).text_size(14);
                });
                let _ = bar;
            }
            ui.spacer();
            if ui.button("").icon(IconName::ArrowLeft).icon_only().small()
                .tooltip("返回上一层").clicked()
            {
                self.go_up(self.active_folder);
            }
            if ui.button("").icon(IconName::Refresh).icon_only().small()
                .tooltip("刷新").clicked()
            {
                self.rebuild_lists();
            }
            if ui.button("").icon(IconName::FolderPlus).icon_only().small()
                .tooltip("添加文件夹").clicked()
            {
                self.pending_add_folder = true;
            }
            let mode_label = if self.view_mode == ViewMode::Icons { "列表模式" } else { "图标模式" };
            let mode_icon = if self.view_mode == ViewMode::Icons { IconName::List } else { IconName::Modules };
            if ui.button("").icon(mode_icon).icon_only().small()
                .tooltip(mode_label).clicked()
            {
                self.view_mode = match self.view_mode {
                    ViewMode::List => ViewMode::Icons,
                    ViewMode::Icons => ViewMode::List,
                };
                self.settings.view_mode = if self.view_mode == ViewMode::Icons { "icons" } else { "list" }.into();
                self.persist();
            }
            if ui.button("").icon(if self.show_settings { IconName::Close } else { IconName::Settings })
                .icon_only().small().tooltip("设置").clicked()
            {
                self.show_settings = !self.show_settings;
                #[cfg(windows)]
                if self.show_settings {
                    self.auto_start = win::is_auto_start_enabled();
                }
            }
            if ui.button("").icon(IconName::Clipboard).icon_only().small()
                .tooltip("历史剪贴板").clicked()
            {
                self.pending_toggle_clipboard = true;
            }
            if let Some(shot_idx) = self.plugins.iter().position(|p| p.label.starts_with("截图")) {
                if ui.button("").icon(IconName::Camera).icon_only().small()
                    .tooltip(&self.plugins[shot_idx].label).clicked()
                {
                    (self.plugins[shot_idx].toggle)();
                }
            }
            // 右上角关闭：隐藏到托盘，不退出程序（全局热键 / 托盘可再呼出）。
            if ui.button("").icon(IconName::Close).icon_only().small().danger()
                .tooltip("关闭窗口（隐藏到托盘）").clicked()
            {
                ui.hide_window();
                self.settings.window_visible = false;
                self.persist();
                trim_memory();
            }
            });
        let age = self.status_at.elapsed();
        let color = if age.as_secs() < 4 { Color::hex(0x2563eb) } else { Color::hex(0x9ca3af) };
        let dark = self.is_dark();
        let (cpu, mem) = self.sys_stats;
        let pill_bg = if dark { Color::hex(0x25252f) } else { Color::hex(0xf1f3f5) };
        let pill_fg = if dark { Color::hex(0xb8c0cc) } else { Color::hex(0x4b5563) };
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(&self.status).text_sm().text_color(color);
            ui.spacer();
            ui.row().gap(6).children(|ui| {
                ui.row().bg(pill_bg).rounded(999).px(8).py(2).children(|ui| {
                    ui.text(format!("CPU {cpu}%")).text_sm().text_color(pill_fg);
                });
                ui.row().bg(pill_bg).rounded(999).px(8).py(2).children(|ui| {
                    ui.text(format!("内存 {mem}%")).text_sm().text_color(pill_fg);
                });
            });
        });

        ui.scroll().fill().gap(8.0).children(|ui| {
            if self.show_settings {
                let dark = self.is_dark();
                ui.with_theme(base_theme(13, dark), |ui| {
                    self.settings_panel(ui);
                });
            }

            if self.settings.folders.is_empty() {
                ui.card().p(20.0).children(|ui| {
                    ui.heading("还没有文件夹");
                    ui.text("点上面的「添加文件夹」开始").muted();
                });
            }

            let count = self.settings.folders.len();
            for i in 0..count {
                let available = folder_available(&self.settings.folders[i]);
                let alias = self.settings.folders[i].alias.clone();
                let path = self.settings.folders[i].current.clone();
                let count = self.lists.get(i).map_or(0, |l| l.len());
                ui.card().p(8.0).gap(6.0).children(|ui| {
                    // ---- 一行显示：别名(数量) + 路径(tooltip) + 排序字段/顺序 + 操作按钮 ----
                    // 文件夹名只显示一次：别名旁的淡色路径简写直接删掉，tooltip 改挂在别名上。
                    ui.row().w_fill().gap(6.0).children(|ui| {
                        let label = format!("{alias} ({count})");
                        let root = self.settings.folders.get(i).map(|f| f.path.clone()).unwrap_or_else(|| path.clone());
                        let tip = if !available {
                            format!("{root}（路径失效，已跳过）")
                        } else if root == path {
                            root.clone()
                        } else {
                            format!("{root}\n当前：{path}")
                        };
                        // 用明确的容器 response 挂 tooltip（和按钮 tooltip 同一套机制），
                        // 悬停文件夹标题就显示完整路径。
                        let (_, title_resp) = ui.row().children_with_response(|ui| {
                            ui.text(&label);
                        });
                        ui.tooltip(&title_resp, &tip);
                        ui.spacer();
                        // 排序字段 + 正序/倒序（「排序」两字删除；字段标签本身已够清晰）。
                        let mut rule = self.sort_edits.get(i).copied().unwrap_or_default();
                        let options: Vec<(SortKey, &'static str)> = SortRule::ALL.iter()
                            .map(|(label, key)| (*key, *label)).collect();
                        if ui.select(&mut rule.key, &options).small().w(68).changed() {
                            if let Some(slot) = self.sort_edits.get_mut(i) { *slot = rule; }
                            if let Some(folder) = self.settings.folders.get_mut(i) { folder.sort.key = rule.key; }
                            self.persist();
                            self.refresh_one(i);
                        }
                        let (order_icon, order_tip) = match rule.order {
                            SortOrder::Asc => (IconName::ChevronUp, "当前：正序（点击切换为倒序）"),
                            SortOrder::Desc => (IconName::ChevronDown, "当前：倒序（点击切换为正序）"),
                        };
                        if ui.button("").icon(order_icon).icon_only().small()
                            .tooltip(order_tip).clicked()
                        {
                            rule.order = match rule.order {
                                SortOrder::Asc => SortOrder::Desc,
                                SortOrder::Desc => SortOrder::Asc,
                            };
                            if let Some(slot) = self.sort_edits.get_mut(i) { *slot = rule; }
                            if let Some(folder) = self.settings.folders.get_mut(i) { folder.sort.order = rule.order; }
                            self.persist();
                            self.refresh_one(i);
                        }
                        // 「快速新建」按钮 + 下拉类型菜单（仅目录可用时显示）。
                        if available {
                            let add_resp = ui.button("").icon(IconName::Plus).icon_only().small()
                                .tooltip("快速新建").response();
                            ui.dropdown_menu(&add_resp).align(cpui::Align::End).children(|ui| {
                                for (gi, group) in crate::create::NewKind::MENU_GROUPS.iter().enumerate() {
                                    if gi > 0 {
                                        ui.menu_separator();
                                    }
                                    for &kind in *group {
                                        if ui.menu_item(kind.label()).icon(kind.icon()).clicked() {
                                            let dir = std::path::Path::new(&path);
                                            self.new_item_folder = Some(i);
                                            self.new_item_kind = Some(kind);
                                            self.new_item_name = crate::create::default_name(dir, kind);
                                            self.new_item_error = None;
                                            self.pending_open_new_item = true;
                                            self.new_item_select_stem = true;
                                        }
                                    }
                                }
                            });
                        }
                        // 「在资源管理器中打开」优先打开当前选中的项；没选中就打开添加的根文件夹。
                        let selected = self.selected_paths(i);
                        let explorer_target = selected.first().cloned().unwrap_or_else(|| {
                            self.settings.folders.get(i).map(|f| f.path.clone()).unwrap_or(path.clone())
                        });
                        if ui.button("").icon(IconName::FolderOpen).icon_only().small()
                            .tooltip("在资源管理器中打开").clicked()
                        {
                            self.queue_open_in_explorer(&explorer_target);
                        }
                        if available {
                            if ui.button("").icon(IconName::Terminal).icon_only().small()
                                .tooltip("在 PowerShell 中打开当前文件夹").clicked()
                            {
                                self.queue_open_in_terminal(&path);
                            }
                        }
                        if self.settings.folders.len() > 1 {
                            if ui.button("").icon(IconName::ArrowUp).icon_only().small()
                                .tooltip("上移").clicked()
                            {
                                if self.settings.move_folder(i, true) { self.persist(); self.rebuild_lists(); }
                            }
                            if ui.button("").icon(IconName::ArrowDown).icon_only().small()
                                .tooltip("下移").clicked()
                            {
                                if self.settings.move_folder(i, false) { self.persist(); self.rebuild_lists(); }
                            }
                            if ui.button("").icon(IconName::Trash).icon_only().small().danger()
                                .tooltip("移除文件夹").clicked()
                            {
                                // 只移除配置，不删磁盘文件。
                                self.settings.folders.remove(i);
                                self.persist();
                                self.rebuild_lists();
                                return;
                            }
                        }
                    });

                    // ---- 文件区：列表模式用 CPUI table；图标模式用 flow 网格 ----
                    if available {
                        match self.view_mode {
                            ViewMode::List => self.list_view(ui, i, &mut drag_zones),
                            ViewMode::Icons => self.icons_view(ui, i, &mut drag_zones),
                        }
                    } else {
                        ui.text("（目录不存在，已跳过）").muted();
                    }
                });
            }
        });
        self.staging_panel(ui, &mut drag_zones);
        }); // 窗口整体 padding
        #[cfg(windows)]
        win::set_drag_zones(drag_zones);

        // 重命名 dialog（右键/F2 快捷键触发）。
        if self.pending_open_rename {
            self.pending_open_rename = false;
            ui.open_dialog("rename");
        }
        if self.rename_folder.is_some() {
            let mut commit = false;
            let mut cancel = false;
            ui.dialog("rename").title("重命名").children(|ui| {
                let inp = ui.text_input(&mut self.rename_text).autofocus();
                if inp.submitted() { commit = true; }
                ui.row().gap(8).children(|ui| {
                    if ui.button("确定").primary().clicked() { commit = true; }
                    if ui.button("取消").clicked() { cancel = true; }
                });
            });
            if commit || cancel {
                ui.close_dialog("rename");
                let fi = self.rename_folder.take().unwrap_or(0);
                if commit {
                    self.queue_action(fi, MenuAction::Rename, self.rename_text.clone());
                }
                self.rename_index = None;
                self.rename_text.clear();
            }
        }

        // 快速新建文件/文件夹弹窗。
        if self.pending_open_new_item {
            self.pending_open_new_item = false;
            ui.open_dialog("quick-new");
        }
        if let (Some(fi), Some(kind)) = (self.new_item_folder, self.new_item_kind) {
            let mut commit = false;
            let mut cancel = false;
            let mut select_stem_resp = None;
            let mut stem_end = self.new_item_name.len();
            if self.new_item_select_stem {
                if let Some(dot) = self.new_item_name.rfind('.') {
                    if dot > 0 {
                        stem_end = dot;
                    }
                }
            }
            ui.dialog("quick-new").title(kind.dialog_title()).children(|ui| {
                let resp = ui.text_input(&mut self.new_item_name).autofocus().response();
                if resp.submitted() { commit = true; }
                if self.new_item_select_stem {
                    select_stem_resp = Some(resp);
                }
                if let Some(err) = &self.new_item_error {
                    ui.text(err).text_sm().text_color(Color::hex(0xdc2626));
                }
                ui.row().gap(8).children(|ui| {
                    if ui.button("确定").primary().clicked() { commit = true; }
                    if ui.button("取消").clicked() { cancel = true; }
                });
            });
            if let Some(resp) = select_stem_resp {
                self.new_item_select_stem = false;
                ui.select_text(&resp, 0..stem_end);
            }
            if cancel {
                ui.close_dialog("quick-new");
                self.new_item_folder = None;
                self.new_item_kind = None;
                self.new_item_name.clear();
                self.new_item_error = None;
            } else if commit {
                let dir_str = self.settings.folders.get(fi).map(|f| f.current.clone()).unwrap_or_default();
                let dir = std::path::Path::new(&dir_str);
                match crate::create::resolve_name(&self.new_item_name, kind) {
                    Ok(final_name) => match crate::create::create_item(dir, &final_name, kind) {
                        Ok(()) => {
                            ui.close_dialog("quick-new");
                            self.new_item_folder = None;
                            self.new_item_kind = None;
                            self.new_item_name.clear();
                            self.new_item_error = None;
                            self.refresh_one(fi);
                            if let (Some(sel), Some(list)) = (self.selections.get_mut(fi), self.lists.get(fi)) {
                                sel.clear();
                                if let Some(idx) = list.iter().position(|e| e.name == final_name) {
                                    sel.insert(idx);
                                    if let Some(f) = self.focused.get_mut(fi) {
                                        *f = Some(idx);
                                    }
                                }
                            }
                            self.active_folder = fi;
                            self.set_status(format!("已新建：{final_name}"));
                        }
                        Err(e) => {
                            self.new_item_error = Some(e);
                        }
                    },
                    Err(e) => {
                        self.new_item_error = Some(e.to_string());
                    }
                }
            }
        }

        // 粘贴/拖入同名文件冲突确认弹窗。
        if self.pending_open_conflict {
            self.pending_open_conflict = false;
            ui.open_dialog("paste-conflict");
        }
        if let Some(c) = &self.paste_conflict {
            let preview = if c.conflicts.len() <= 3 {
                c.conflicts.join("、")
            } else {
                format!("{} 等 {} 项", c.conflicts[..3].join("、"), c.conflicts.len())
            };
            let mut choice: Option<Option<bool>> = None; // Some(true)=覆盖, Some(false)=重命名, None=取消
            ui.dialog("paste-conflict").title("发现同名文件").children(|ui| {
                ui.text(format!("目标目录已存在：{preview}"));
                ui.text("请选择处理方式：").text_sm().muted();
                ui.row().gap(8).children(|ui| {
                    if ui.button("覆盖").danger().clicked() { choice = Some(Some(true)); }
                    if ui.button("重命名").primary().clicked() { choice = Some(Some(false)); }
                    if ui.button("取消").clicked() { choice = Some(None); }
                });
            });
            if let Some(act) = choice {
                ui.close_dialog("paste-conflict");
                if let Some(c) = self.paste_conflict.take() {
                    if let Some(overwrite) = act {
                        self.spawn_paste(c.folder_idx, c.source, c.into, c.move_mode, Some(overwrite));
                    } else {
                        self.set_status(if c.move_mode { "已取消移动" } else { "已取消导入" });
                    }
                }
            }
        }

        // 添加到压缩包弹窗。
        if self.pending_open_zip {
            self.pending_open_zip = false;
            ui.open_dialog("zip-create");
        }
        if self.zip_folder.is_some() {
            let mut commit = false;
            let mut cancel = false;
            let fmts: Vec<(String, &'static str)> = vec![
                ("zip".into(), ".zip"),
                ("7z".into(), ".7z"),
                ("tar".into(), ".tar"),
                ("tgz".into(), ".tgz"),
            ];
            ui.dialog("zip-create").title("添加到压缩包").children(|ui| {
                ui.row().gap(6).items_center().children(|ui| {
                    let inp = ui.text_input(&mut self.zip_text).w(236).autofocus();
                    if inp.submitted() { commit = true; }
                    ui.select(&mut self.zip_fmt, &fmts).small().w(68);
                });
                ui.row().gap(8).children(|ui| {
                    if ui.button("确定").primary().clicked() { commit = true; }
                    if ui.button("取消").clicked() { cancel = true; }
                });
            });
            if commit || cancel {
                ui.close_dialog("zip-create");
                let fi = self.zip_folder.take().unwrap_or(0);
                let paths = std::mem::take(&mut self.zip_paths);
                if commit {
                    let raw = self.zip_text.trim();
                    if !raw.is_empty() && !paths.is_empty() {
                        let ext = if self.zip_fmt.is_empty() { "zip" } else { self.zip_fmt.as_str() };
                        let suffix = format!(".{ext}");
                        let file_name = if raw.to_ascii_lowercase().ends_with(&suffix) {
                            raw.to_string()
                        } else {
                            format!("{raw}{suffix}")
                        };
                        let parent = self.settings.folders.get(fi)
                            .map(|f| PathBuf::from(&f.current))
                            .unwrap_or_else(|| PathBuf::from(&paths[0]).parent().unwrap_or(std::path::Path::new(".")).to_path_buf());
                        let out_path = parent.join(file_name).to_string_lossy().into_owned();
                        self.pending.push(PendingAction {
                            kind: MenuAction::BandizipCreateZip,
                            paths,
                            new_name: out_path,
                        });
                    }
                }
                self.zip_text.clear();
            }
        }

        // 查看文件 SHA256 弹窗（支持普通多行文本展示 + 一键复制）。
        if self.pending_open_sha256 {
            self.pending_open_sha256 = false;
            ui.open_dialog("sha256");
        }
        if let Some(st) = &mut self.sha256_dialog {
            if st.result.is_none() {
                if let Some(rx) = &st.rx {
                    if let Ok(res) = rx.try_recv() {
                        st.result = Some(res);
                        st.rx = None;
                    }
                }
            }
            let name = st.name.clone();
            let size_text = st.size_text.clone();
            let result = st.result.clone();
            let mut close = false;
            let mut copy_hash: Option<String> = None;
            ui.dialog("sha256").title("文件 SHA256").children(|ui| {
                ui.text(format!("{name}  ({size_text})")).text_sm().muted();
                match &result {
                    None => {
                        ui.text("正在计算 SHA256，请稍候...").text_sm();
                    }
                    Some(Ok(hash)) => {
                        let display = if hash.len() == 64 {
                            format!("{}\n{}", &hash[..32], &hash[32..])
                        } else {
                            hash.clone()
                        };
                        ui.text(display).mono();
                    }
                    Some(Err(err)) => {
                        ui.text(format!("计算失败：{err}")).text_sm();
                    }
                }
                ui.row().gap(8).children(|ui| {
                    if let Some(Ok(hash)) = &result {
                        if ui.button("复制 SHA256").primary().clicked() {
                            copy_hash = Some(hash.clone());
                        }
                    }
                    if ui.button("关闭").clicked() {
                        close = true;
                    }
                });
            });
            if let Some(hash) = copy_hash {
                self.pending_text = Some(hash);
                self.set_status("已复制 SHA256");
            }
            if close {
                ui.close_dialog("sha256");
                self.sha256_dialog = None;
            }
        }

        // 软件更新弹窗。
        if self.pending_open_update {
            self.pending_open_update = false;
            ui.open_dialog("update");
        }
        if let Some(stage) = self.update_stage.clone() {
            let mut close = false;
            let mut retry_check = false;
            let mut start_info: Option<crate::updater::UpdateInfo> = None;
            let dark = self.is_dark();
            ui.dialog("update").title("软件更新").children(|ui| {
                ui.text(format!(
                    "当前版本：v{}（{}）",
                    crate::updater::current_version(),
                    crate::updater::channel_label()
                )).text_sm().muted();

                match &stage {
                    UpdateStage::Checking => {
                        ui.text("正在检查新版本，请稍候...").text_sm();
                        ui.row().gap(8).children(|ui| {
                            if ui.button("取消").clicked() {
                                close = true;
                            }
                        });
                    }
                    UpdateStage::UpToDate { current } => {
                        ui.text(format!("当前已是最新版本（v{current}）。")).text_sm();
                        ui.row().gap(8).children(|ui| {
                            if ui.button("重新检查").clicked() {
                                retry_check = true;
                            }
                            if ui.button("关闭").primary().clicked() {
                                close = true;
                            }
                        });
                    }
                    UpdateStage::Available(info) => {
                        ui.text(format!(
                            "发现新版本：v{} → v{}",
                            info.current, info.latest
                        )).text_sm();
                        let size_str = if info.size > 0 {
                            format_size(info.size)
                        } else {
                            "未知大小".into()
                        };
                        ui.text(format!("安装包：{}（{}）", info.package_name, size_str))
                            .text_sm()
                            .muted();
                        if !info.notes.trim().is_empty() {
                            ui.text(info.notes.trim()).text_sm();
                        }
                        if !info.commit.trim().is_empty() {
                            ui.text(format!("最新提交：{}", info.commit.trim()))
                                .text_sm()
                                .muted()
                                .line_clamp(3);
                        }
                        ui.text("点击「立即更新」后将下载并覆盖程序文件（保留本地 config.toml 与 config-plugins.toml），完成后自动重启。")
                            .text_sm()
                            .muted();
                        ui.row().gap(8).children(|ui| {
                            if ui.button("立即更新").primary().clicked() {
                                start_info = Some(info.clone());
                            }
                            if ui.button("稍后再说").clicked() {
                                close = true;
                            }
                        });
                    }
                    UpdateStage::Downloading { downloaded, total } => {
                        let ratio = if *total > 0 {
                            (*downloaded as f32 / *total as f32).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        let pct = (ratio * 100.0).round() as u32;
                        let total_str = if *total > 0 {
                            format_size(*total)
                        } else {
                            "未知".into()
                        };
                        ui.text(format!(
                            "正在下载更新包：{pct}%（{} / {}）",
                            format_size(*downloaded),
                            total_str
                        )).text_sm();
                        let track_bg = if dark { Color::hex(0x2d2d3a) } else { Color::hex(0xe5e7eb) };
                        let fill_w = (260.0 * ratio).max(if *downloaded > 0 { 4.0 } else { 0.0 });
                        ui.row().w(260).h(8).bg(track_bg).rounded(4).children(|ui| {
                            if fill_w > 0.0 {
                                ui.row().w(fill_w).h(8).bg(Color::hex(0x3b82f6)).rounded(4).children(|_| {});
                            }
                        });
                    }
                    UpdateStage::Extracting => {
                        ui.text("正在校验并解压更新包，即将自动覆盖重启...").text_sm();
                    }
                    UpdateStage::Error(err) => {
                        ui.text(format!("更新失败：{err}")).text_sm();
                        ui.text("可在「设置 → 更新镜像」切换其他加速镜像或直连后重试。").text_sm().muted();
                        ui.row().gap(8).children(|ui| {
                            if ui.button("重试").primary().clicked() {
                                retry_check = true;
                            }
                            if ui.button("关闭").clicked() {
                                close = true;
                            }
                        });
                    }
                }
            });
            if let Some(info) = start_info {
                self.start_download_update(info);
            } else if retry_check {
                self.start_check_update();
            } else if close {
                ui.close_dialog("update");
                self.update_stage = None;
                self.update_rx = None;
            }
        }

        if self.pending_add_folder {
            self.pending_add_folder = false;
            ui.show_file_dialog("add-folder", cpui::FileDialog::open_folder().title("选择文件夹"));
        }
        if let Some(paths) = ui.file_dialog_result("add-folder") {
            if let Some(p) = paths.first() {
                if self.settings.add_folder(p.clone()) {
                    self.persist();
                    self.rebuild_lists();
                    self.set_status(format!("已添加：{}", p.display()));
                } else {
                    self.set_status("该文件夹已存在");
                }
            }
        }
    }

    /// 列表模式：CPUI 原生多选表格（Ctrl / Shift / Ctrl+A）。
    fn list_view(&mut self, ui: &mut Ui<'_>, i: usize, drag_zones: &mut Vec<(f32, f32, f32, f32)>) {
        let (win_w, win_h) = ui.window_size();
        let name_col_w = (win_w - self.cfg.padding * 2.0 - 16.0 - 82.0 - 44.0 - 40.0).max(40.0);
        let columns = [
            cpui::TableColumn::new("名称").w_fill().sortable(),
            cpui::TableColumn::new("时间").w(82).sortable(),
            cpui::TableColumn::new("大小").w(44).sortable(),
        ];
        let cur_sort = self.settings.folders.get(i).map(|f| f.sort).unwrap_or_default();
        let mut table_sort = match cur_sort.key {
            SortKey::Name => Some(0usize),
            SortKey::Modified => Some(1usize),
            SortKey::Size => Some(2usize),
            SortKey::Kind => None,
        }.map(|col| match cur_sort.order {
            SortOrder::Asc => cpui::Sort::ascending(col),
            SortOrder::Desc => cpui::Sort::descending(col),
        });
        // 只有一个文件夹时文件区撑满剩余高度；多个文件夹时沿用固定高度。
        let height = if self.settings.folders.len() == 1 {
            (win_h - 120.0).max(160.0)
        } else {
            self.list_height
        };
        let list = self.lists.get(i).cloned().unwrap_or_default();
        // show_folder_size 时，预先算好「列表里每个文件夹条目」自己的大小（有 5 秒缓存），
        // 避免在 table 闭这里面再借 self。目录文件夹才递归统计，文件用自身长度。
        let dir_sizes: Vec<Option<String>> = if self.cfg.show_folder_size {
            list.iter().map(|e| {
                if e.is_dir {
                    Some(format_size(self.folder_size(&e.path.to_string_lossy())))
                } else {
                    None
                }
            }).collect()
        } else {
            vec![None; list.len()]
        };
        let row_icons: Vec<Option<cpui::Bitmap>> = list.iter().map(|e| self.sys_icon(e)).collect();
        let selected = self.selections.get_mut(i);
        let focused = self.focused.get_mut(i);
        let mut double = None;
        let mut secondary = false;
        let mut menu_outcome: Option<(MenuAction, Option<usize>)> = None;
        let mut empty_right_click = false;
        let mut table_active = false;
        let mut sort_update: Option<SortRule> = None;
        if let (Some(selected), Some(focused)) = (selected, focused) {
            let table = ui.table(&columns, list.len())
                .row_height(22)
                .h(height)
                .selected(focused)
                .selection(selected)
                .sort(&mut table_sort)
                .show(|row, idx| {
                    let e = &list[idx];
                    // 仅当文件名超出列宽可能被截断时才悬停显示完整路径，未超出时不弹 tooltip。
                    let est_w: f32 = e.name.chars().map(|c| if c.is_ascii() { 6.6 } else { 12.6 }).sum();
                    if est_w > name_col_w {
                        row.tooltip(&e.path.to_string_lossy());
                    }
                    let sys_bmp = row_icons.get(idx).and_then(|o| o.as_ref());
                    row.cell(|ui| {
                        if let Some(bmp) = sys_bmp {
                            ui.image(bmp).w(16).h(16);
                        } else {
                            ui.icon(icon_of(e)).text_color(if e.is_dir {
                                Color::hex(0x2563eb)
                            } else {
                                Color::hex(0x6b7280)
                            });
                        }
                        ui.container(cpui::Style::row().w(2)).children(|_| {});
                        ui.text(&e.name);
                    });
                    row.text(fmt_mtime(e.modified));
                    // 文件夹显示它自己的递归大小（不是根目录总大小），文件显示自身长度。
                    let size = if e.is_dir {
                        dir_sizes.get(idx).cloned().flatten().unwrap_or_default()
                    } else {
                        format_size(e.size)
                    };
                    row.text(size).muted();
                });
            double = table.activated();
            if table.sort_changed() {
                sort_update = Some(match table_sort {
                    Some(s) => {
                        let key = match s.column {
                            0 => SortKey::Name,
                            1 => SortKey::Modified,
                            _ => SortKey::Size,
                        };
                        let order = match s.direction {
                            cpui::SortDirection::Ascending => SortOrder::Asc,
                            cpui::SortDirection::Descending => SortOrder::Desc,
                        };
                        SortRule { key, order }
                    }
                    // 第三次点击若被 cpui 置为 None，直接翻回正序，保证始终在正序/倒序间切换。
                    None => SortRule { key: cur_sort.key, order: SortOrder::Asc },
                });
            }
            let resp = table.response();
            #[cfg(windows)]
            {
                let r = resp.rect();
                drag_zones.push((r.x, r.y, r.w, r.h));
            }
            secondary = resp.secondary_clicked();
            table_active = resp.hovered() || resp.focused() || resp.changed();
            empty_right_click = secondary && selected.is_empty();
            let selected_first = selected.iter().next().copied();
            // context_menu 必须每帧声明：菜单展开后靠内部状态记住，只在点击帧声明会立刻消失。
            let first_entry = selected_first.and_then(|idx| list.get(idx));
            let first_is_file = first_entry.is_some_and(|e| !e.is_dir);
            let first_is_img = first_entry
                .is_some_and(|e| !e.is_dir && is_image_path(&e.path.to_string_lossy()));
            let first_is_archive = first_entry
                .is_some_and(|e| !e.is_dir && is_archive_path(&e.path.to_string_lossy()));
            let show_npp = first_is_file && !self.cfg.notepadpp.trim().is_empty();
            let show_bz = first_is_archive && !self.cfg.bandizip.trim().is_empty();
            let show_sha256 = selected.len() == 1 && first_is_file;
            let mut picked: Option<MenuAction> = None;
            let dark = self.is_dark();
        ui.with_theme(menu_theme(dark), |ui| {
                ui.context_menu(&table.response()).children(|ui| {
                    if ui.menu_item("打开").icon(IconName::ExternalLink).clicked() {
                        picked = Some(MenuAction::Open);
                    }
                    if ui.menu_item("打开文件位置").icon(IconName::FolderOpen).clicked() {
                        picked = Some(MenuAction::OpenLocation);
                    }
                    if ui.menu_item("在终端打开").icon(IconName::Terminal).clicked() {
                        picked = Some(MenuAction::OpenInTerminal);
                    }
                    if ui.menu_item("加入暂存区").icon(IconName::Pin).clicked() {
                        picked = Some(MenuAction::AddToStaging);
                    }
                    if show_npp && ui.menu_item("用 Notepad++ 打开").icon(IconName::FileCode).clicked() {
                        picked = Some(MenuAction::OpenInNotepadPP);
                    }
                    if show_bz && ui.menu_item("Bandizip 自动解压").icon(IconName::FileArchive).clicked() {
                        picked = Some(MenuAction::BandizipAutoExtract);
                    }
                    if !self.cfg.bandizip.trim().is_empty() && ui.menu_item("添加到压缩包").icon(IconName::FileArchive).clicked() {
                        picked = Some(MenuAction::BandizipCreateZip);
                    }
                    if first_is_img && ui.menu_item("用画图编辑").icon(IconName::Edit).clicked() {
                        picked = Some(MenuAction::EditInPaint);
                    }
                    ui.menu_separator();
                    if ui.menu_item("复制文件 (Ctrl+C)").icon(IconName::Copy).clicked() {
                        picked = Some(MenuAction::CopyFiles);
                    }
                    if ui.menu_item("剪切文件 (Ctrl+X)").icon(IconName::Scissors).clicked() {
                        picked = Some(MenuAction::CutFiles);
                    }
                    if ui.menu_item("复制路径 (Ctrl+Shift+C)").icon(IconName::Clipboard).clicked() {
                        picked = Some(MenuAction::CopyPath);
                    }
                    if ui.menu_item("复制文件名").icon(IconName::Clipboard).clicked() {
                        picked = Some(MenuAction::CopyFileName);
                    }
                    if ui.menu_item("复制文件名(逗号)").icon(IconName::Clipboard).clicked() {
                        picked = Some(MenuAction::CopyFileNameComma);
                    }
                    if ui.menu_item("粘贴 (Ctrl+V)").icon(IconName::Clipboard).clicked() {
                        picked = Some(MenuAction::Paste);
                    }
                    if show_sha256 && ui.menu_item("查看 SHA256").icon(IconName::FileCode).clicked() {
                        picked = Some(MenuAction::ViewSha256);
                    }
                    ui.menu_separator();
                    if ui.menu_item("重命名 (F2)").icon(IconName::Edit).clicked() {
                        picked = Some(MenuAction::Rename);
                    }
                    if ui.menu_item("删除到回收站 (Delete)").icon(IconName::Trash).danger().clicked() {
                        picked = Some(MenuAction::Recycle);
                    }
                    if ui.menu_item("彻底删除 (Shift+Delete)").icon(IconName::Trash).danger().clicked() {
                        picked = Some(MenuAction::DeletePermanently);
                    }
                    ui.menu_separator();
                    if ui.menu_item("刷新 (F5)").icon(IconName::Refresh).clicked() {
                        picked = Some(MenuAction::Refresh);
                    }
                    for (idx, cmd) in self.cfg.menu.iter().enumerate() {
                        if ui.menu_item(&cmd.label).icon(IconName::Terminal).clicked() {
                            picked = Some(MenuAction::Custom(idx));
                        }
                    }
                });
            });
            if let Some(action) = picked {
                menu_outcome = Some((action, selected_first));
            }
        }
        if empty_right_click {
            self.set_status("先选中文件再右键");
        }
        if let Some((action, first)) = menu_outcome {
            if matches!(action, MenuAction::Rename) {
                self.rename_folder = Some(i);
                self.rename_index = first;
                self.rename_text = first
                    .and_then(|idx| self.lists.get(i).and_then(|l| l.get(idx)))
                    .map(|e| e.name.clone()).unwrap_or_default();
                self.pending_open_rename = true;
            } else if matches!(action, MenuAction::BandizipCreateZip) {
                self.open_zip_dialog(i);
            } else if matches!(action, MenuAction::ViewSha256) {
                self.open_sha256_dialog(i);
            } else {
                self.queue_action(i, action, String::new());
            }
        }
        if let Some(rule) = sort_update {
            if let Some(slot) = self.sort_edits.get_mut(i) { *slot = rule; }
            if let Some(folder) = self.settings.folders.get_mut(i) { folder.sort = rule; }
            self.persist();
            self.refresh_one(i);
        }
        if table_active {
            self.active_folder = i;
            self.staging_active = false;
        }

        if let Some(idx) = double {
            self.activate_entry(i, idx);
        }
        let _ = secondary;
    }

    /// 图标模式：图标 + 文件名网格；鼠标悬停用 tooltip 显示修改时间和大小。
    fn icons_view(&mut self, ui: &mut Ui<'_>, i: usize, drag_zones: &mut Vec<(f32, f32, f32, f32)>) {
        let list = self.lists.get(i).cloned().unwrap_or_default();
        let item_width = self.cfg.icon_item_width;
        let item_icons: Vec<Option<cpui::Bitmap>> = list.iter().map(|e| self.sys_icon(e)).collect();
        let mut picked: Option<usize> = None;
        let mut right_picked: Option<usize> = None;
        let mut double_click = false;
        let mut secondary = false;
        let (mut icon_area, mut active) = ((0.0f32, 0.0f32, 0.0f32, 0.0f32), false);
        let title_px = (self.cfg.font_size.round() - 1.0).clamp(9.0, 22.0);
        let flow = ui.flow().gap(6);
        flow.children(|ui| {
            for (idx, e) in list.iter().enumerate() {
                let selected = self.selections.get(i).is_some_and(|s| s.contains(&idx));
                let full = e.path.to_string_lossy();
                let tip = if e.is_dir {
                    let size = if self.cfg.show_folder_size {
                        format!("\n大小：{}", format_size(self.folder_size(&full)))
                    } else { String::new() };
                    format!("{}\n{}\n修改时间：{}{}", e.name, full, fmt_mtime(e.modified), size)
                } else {
                    format!("{}\n{}\n修改时间：{}\n大小：{}", e.name, full, fmt_mtime(e.modified), format_size(e.size))
                };
        let dark = self.is_dark();
        let sel_bg = if dark { Color::hex(0x253654) } else { Color::hex(0xdbeafe) };
        let dir_col = if dark { Color::hex(0x60a5fa) } else { Color::hex(0x2563eb) };
        let file_col = if dark { Color::hex(0x9ca3af) } else { Color::hex(0x6b7280) };
        let (_, resp) = ui.container(cpui::Style::column()
                .w(item_width).p(3).gap(3).items_center()
                .when(selected, |s| s.bg(sel_bg)))
            .children_with_response(|ui| {
                if let Some(bmp) = item_icons.get(idx).and_then(|o| o.as_ref()) {
                    ui.image(bmp).w(28).h(28).tooltip(&tip);
                } else {
                    ui.icon(icon_of(e)).size(28).text_color(if e.is_dir {
                        dir_col
                    } else {
                        file_col
                    }).tooltip(&tip);
                }
                        // 文件名居中：给定宽度 + 居中对齐 + 最多 2 行（开启单行标题时为 1 行），长文件名省略；随字体大小设置实时缩放。
                        let title_lines = if self.cfg.icon_single_line_title { 1 } else { 2 };
                        ui.text(&e.name).text_size(title_px).text_align(Align::Center)
                            .line_clamp(title_lines).w(Sizing::Fixed(item_width - 6.0)).tooltip(&tip);
                    });
                if resp.hovered() { active = true; }
                let r = resp.rect();
                if r.w > 0.0 && r.h > 0.0 {
                    let union = if icon_area.2 == 0.0 {
                        (r.x, r.y, r.w, r.h)
                    } else {
                        let x = icon_area.0.min(r.x);
                        let y = icon_area.1.min(r.y);
                        (x, y, (icon_area.0 + icon_area.2).max(r.x + r.w) - x,
                         (icon_area.1 + icon_area.3).max(r.y + r.h) - y)
                    };
                    icon_area = union;
                }
                if resp.clicked() { picked = Some(idx); }
                if resp.double_clicked() { double_click = true; }
                if resp.secondary_clicked() {
                    secondary = true;
                    right_picked = Some(idx);
                    self.icon_menu_target = Some(resp);
                } else if self.icon_menu_target.is_some_and(|t| t.id() == resp.id()) {
                    // 用当帧最新 resp 覆盖（secondary_clicked 为 false），菜单才能正常关闭。
                    self.icon_menu_target = Some(resp);
                }
            }
        });
        #[cfg(windows)]
        drag_zones.push(icon_area);
        if active {
            self.active_folder = i;
            self.staging_active = false;
        }

        if let Some(idx) = right_picked {
            if let (Some(sel), Some(focused)) = (self.selections.get_mut(i), self.focused.get_mut(i)) {
                if !sel.contains(&idx) {
                    sel.clear();
                    sel.insert(idx);
                    *focused = Some(idx);
                }
            }
        }

        // 图标模式的选中遵循资源管理器语义：Ctrl 切换，Shift 连选，普通点击单选。
        if let Some(idx) = picked {
            if let (Some(sel), Some(focused)) = (self.selections.get_mut(i), self.focused.get_mut(i)) {
                let ctrl = ui.input().command;
                let shift = ui.input().shift;
                if shift {
                    let anchor = focused.unwrap_or(idx);
                    sel.clear();
                    for x in anchor.min(idx)..=anchor.max(idx) { sel.insert(x); }
                } else if ctrl {
                    if !sel.insert(idx) { sel.remove(&idx); }
                    *focused = Some(idx);
                } else {
                    sel.clear();
                    sel.insert(idx);
                    *focused = Some(idx);
                }
            }
        }
        let selected_first = self.selections.get(i).and_then(|s| s.iter().next().copied());
        let first_entry = selected_first.and_then(|idx| list.get(idx));
        let first_is_file = first_entry.is_some_and(|e| !e.is_dir);
        let first_is_img = first_entry
            .is_some_and(|e| !e.is_dir && is_image_path(&e.path.to_string_lossy()));
        let first_is_archive = first_entry
            .is_some_and(|e| !e.is_dir && is_archive_path(&e.path.to_string_lossy()));
        let show_npp = first_is_file && !self.cfg.notepadpp.trim().is_empty();
        let show_bz = first_is_archive && !self.cfg.bandizip.trim().is_empty();
        let mut action: Option<MenuAction> = None;
        let custom: Vec<(usize, String)> = self.cfg.menu.iter().enumerate()
            .map(|(idx, cmd)| (idx, cmd.label.clone())).collect();
        let show_sha256 = self.selections.get(i).is_some_and(|s| s.len() == 1) && first_is_file;
        if let Some(target) = self.icon_menu_target {
        let dark = self.is_dark();
        ui.with_theme(menu_theme(dark), |ui| {
            ui.context_menu(&target).children(|ui| {
                if ui.menu_item("打开").icon(IconName::ExternalLink).clicked() { action = Some(MenuAction::Open); }
                if ui.menu_item("打开文件位置").icon(IconName::FolderOpen).clicked() { action = Some(MenuAction::OpenLocation); }
                if ui.menu_item("在终端打开").icon(IconName::Terminal).clicked() { action = Some(MenuAction::OpenInTerminal); }
                if ui.menu_item("加入暂存区").icon(IconName::Pin).clicked() { action = Some(MenuAction::AddToStaging); }
                if show_npp && ui.menu_item("用 Notepad++ 打开").icon(IconName::FileCode).clicked() { action = Some(MenuAction::OpenInNotepadPP); }
                if show_bz && ui.menu_item("Bandizip 自动解压").icon(IconName::FileArchive).clicked() { action = Some(MenuAction::BandizipAutoExtract); }
                if !self.cfg.bandizip.trim().is_empty() && ui.menu_item("添加到压缩包").icon(IconName::FileArchive).clicked() { action = Some(MenuAction::BandizipCreateZip); }
                if first_is_img && ui.menu_item("用画图编辑").icon(IconName::Edit).clicked() { action = Some(MenuAction::EditInPaint); }
                ui.menu_separator();
                if ui.menu_item("复制文件 (Ctrl+C)").icon(IconName::Copy).clicked() { action = Some(MenuAction::CopyFiles); }
                if ui.menu_item("剪切文件 (Ctrl+X)").icon(IconName::Scissors).clicked() { action = Some(MenuAction::CutFiles); }
                if ui.menu_item("复制路径 (Ctrl+Shift+C)").icon(IconName::Clipboard).clicked() { action = Some(MenuAction::CopyPath); }
                if ui.menu_item("复制文件名").icon(IconName::Clipboard).clicked() { action = Some(MenuAction::CopyFileName); }
                if ui.menu_item("复制文件名(逗号)").icon(IconName::Clipboard).clicked() { action = Some(MenuAction::CopyFileNameComma); }
                if ui.menu_item("粘贴 (Ctrl+V)").icon(IconName::Clipboard).clicked() { action = Some(MenuAction::Paste); }
                if show_sha256 && ui.menu_item("查看 SHA256").icon(IconName::FileCode).clicked() { action = Some(MenuAction::ViewSha256); }
                ui.menu_separator();
                if ui.menu_item("重命名 (F2)").icon(IconName::Edit).clicked() { action = Some(MenuAction::Rename); }
                if ui.menu_item("删除到回收站 (Delete)").icon(IconName::Trash).danger().clicked() { action = Some(MenuAction::Recycle); }
                if ui.menu_item("彻底删除 (Shift+Delete)").icon(IconName::Trash).danger().clicked() { action = Some(MenuAction::DeletePermanently); }
                ui.menu_separator();
                if ui.menu_item("刷新 (F5)").icon(IconName::Refresh).clicked() { action = Some(MenuAction::Refresh); }
                ui.menu_separator();
                for (idx, label) in &custom {
                    if ui.menu_item(label).icon(IconName::Terminal).clicked() { action = Some(MenuAction::Custom(*idx)); }
                }
            });
        });
        }
        if secondary && selected_first.is_none() {
            self.set_status("先选中文件再右键");
        }
        if let Some(kind) = action {
            if matches!(kind, MenuAction::Rename) {
                self.rename_folder = Some(i);
                self.rename_index = selected_first;
                self.rename_text = selected_first
                    .and_then(|idx| self.lists.get(i).and_then(|l| l.get(idx)))
                    .map(|e| e.name.clone()).unwrap_or_default();
                self.pending_open_rename = true;
            } else if matches!(kind, MenuAction::BandizipCreateZip) {
                self.open_zip_dialog(i);
            } else if matches!(kind, MenuAction::ViewSha256) {
                self.open_sha256_dialog(i);
            } else {
                self.queue_action(i, kind, String::new());
            }
        }
        if double_click {
            if let Some(idx) = self.selections.get(i).and_then(|s| s.iter().next().copied()) {
                self.activate_entry(i, idx);
            }
        }
    }

    /// 双击进入子目录，或用系统默认程序打开文件。
    fn activate_entry(&mut self, i: usize, idx: usize) {
        if let Some(e) = self.lists.get(i).and_then(|l| l.get(idx)) {
            if e.is_dir {
                if let Some(sel) = self.selections.get_mut(i) { sel.clear(); }
                if let Some(f) = self.focused.get_mut(i) { *f = None; }
                if let Some(folder) = self.settings.folders.get_mut(i) {
                    folder.current = e.path.to_string_lossy().replace('\\', "/");
                }
                self.persist();
                self.refresh_one(i);
            } else {
                self.queue_action(i, MenuAction::Open, String::new());
            }
        }
    }

    /// 暂存区旁的「快捷」与「+」按钮：快速打开常用文件/文件夹，或添加新条目（右键菜单项可移除）。
    fn quick_access_controls(&mut self, ui: &mut Ui<'_>) {
        let quick_resp = ui.button("快捷").ghost().small()
            .tooltip("快速打开常用文件或文件夹（右键条目可移除）").response();

        let (folders, files): (Vec<String>, Vec<String>) = self.settings.quick_items
            .iter()
            .cloned()
            .partition(|p| std::path::Path::new(p).is_dir());

        let mut open_path: Option<String> = None;
        let mut remove_path: Option<String> = None;
        let mut ask_clear_quick = false;
        let mut next_hover: Option<usize> = None;
        let dark = self.is_dark();
        let hover_bg = if dark { Color::hex(0x2a2f3a) } else { Color::hex(0xf1f5f9) };
        let dir_col = if dark { Color::hex(0xfbbf24) } else { Color::hex(0xeab308) };
        let file_col = if dark { Color::hex(0x9ca3af) } else { Color::hex(0x6b7280) };

        let mut compact_theme = ui.theme();
        compact_theme.spacing = 2.0;
        ui.with_theme(compact_theme, |ui| {
            ui.popover(&quick_resp).align(cpui::Align::Start).children(|ui| {
                ui.column().gap(1).children(|ui| {
                    if folders.is_empty() && files.is_empty() {
                        ui.container(cpui::Style::row().px(4).py(2)).children(|ui| {
                            ui.text("暂无快捷项，点击 + 添加").text_size(12.0).muted();
                        });
                        return;
                    }
                    let mut row_idx = 0usize;
                    let mut render_items = |ui: &mut Ui<'_>, items: &[String], icon: IconName, icon_col: Color| {
                        for p in items {
                            let idx = row_idx;
                            row_idx += 1;
                            let label = std::path::Path::new(p)
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| p.clone());
                            let hovered = self.quick_hover == Some(idx);
                            let (_, resp) = ui.container(
                                    cpui::Style::row()
                                        .w_fill()
                                        .px(4)
                                        .py(2)
                                        .gap(5)
                                        .items_center()
                                        .rounded(4)
                                        .when(hovered, |s| s.bg(hover_bg)),
                                )
                                .children_with_response(|ui| {
                                    ui.icon(icon).size(13).text_color(icon_col).tooltip(p);
                                    ui.text(&label).text_size(12.0).tooltip(p);
                                });
                            if resp.hovered() {
                                next_hover = Some(idx);
                            }
                            if resp.clicked() {
                                open_path = Some(p.clone());
                                ui.close_popover();
                            } else if resp.secondary_clicked() {
                                remove_path = Some(p.clone());
                            }
                        }
                    };
                    render_items(ui, &folders, IconName::FolderOpen, dir_col);
                    if !folders.is_empty() && !files.is_empty() {
                        ui.container(cpui::Style::column().w_fill().py(1)).children(|ui| {
                            ui.separator();
                        });
                    }
                    render_items(ui, &files, IconName::FileText, file_col);
                    ui.container(cpui::Style::column().w_fill().py(1)).children(|ui| {
                        ui.separator();
                    });
                    let clear_idx = row_idx;
                    let clear_hovered = self.quick_hover == Some(clear_idx);
                    let (_, clear_resp) = ui.container(
                            cpui::Style::row()
                                .w_fill()
                                .px(4)
                                .py(2)
                                .gap(5)
                                .items_center()
                                .rounded(4)
                                .when(clear_hovered, |s| s.bg(hover_bg)),
                        )
                        .children_with_response(|ui| {
                            ui.icon(IconName::Trash).size(13).text_color(Color::hex(0xef4444));
                            ui.text("清空快捷").text_size(12.0).text_color(Color::hex(0xef4444));
                        });
                    if clear_resp.hovered() {
                        next_hover = Some(clear_idx);
                    }
                    if clear_resp.clicked() {
                        ask_clear_quick = true;
                        ui.close_popover();
                    }
                });
            });
        });
        self.quick_hover = next_hover;

        if let Some(p) = open_path {
            if std::path::Path::new(&p).exists() {
                win::shell_open(&p);
            } else if self.settings.remove_quick_item(&p) {
                self.persist();
                self.set_status("目标不存在，已从快捷列表移除");
            }
        }
        if let Some(p) = remove_path {
            if self.settings.remove_quick_item(&p) {
                self.persist();
                self.set_status("已从快捷列表移除");
            }
        }
        if ask_clear_quick && !self.settings.quick_items.is_empty() {
            self.confirm_clear_quick = true;
            ui.open_dialog("clear-quick");
        }
        if self.confirm_clear_quick {
            let mut commit = false;
            let mut cancel = false;
            ui.dialog("clear-quick").title("确认清空快捷").children(|ui| {
                ui.text(format!("确定要清空全部 {} 个快捷项吗？", self.settings.quick_items.len())).muted();
                ui.row().gap(8).children(|ui| {
                    if ui.button("清空").danger().clicked() { commit = true; }
                    if ui.button("取消").clicked() { cancel = true; }
                });
            });
            if commit || cancel {
                ui.close_dialog("clear-quick");
                self.confirm_clear_quick = false;
                if commit {
                    self.settings.quick_items.clear();
                    self.persist();
                    self.set_status("已清空快捷列表");
                }
            }
        }

        let (_, add_resp) = ui.container(
                cpui::Style::row()
                    .w(18)
                    .h(18)
                    .items_center()
                    .justify_center()
                    .rounded(4),
            )
            .children_with_response(|ui| {
                ui.icon(IconName::Plus).size(12).text_color(file_col).tooltip("添加到快捷");
            });
        ui.dropdown_menu(&add_resp).align(cpui::Align::Start).children(|ui| {
            if ui.menu_item("添加文件").icon(IconName::FileText).clicked() {
                ui.show_file_dialog("add-quick-files", cpui::FileDialog::open_files().title("选择快捷文件"));
            }
            if ui.menu_item("添加文件夹").icon(IconName::FolderOpen).clicked() {
                ui.show_file_dialog("add-quick-folder", cpui::FileDialog::open_folder().title("选择快捷文件夹"));
            }
        });

        for id in ["add-quick-files", "add-quick-folder"] {
            if let Some(paths) = ui.file_dialog_result(id) {
                if !paths.is_empty() {
                    let added = self.settings.add_quick_items(paths);
                    if added > 0 {
                        self.persist();
                        self.set_status(format!("已添加 {} 项到快捷", added));
                    } else {
                        self.set_status("所选项已在快捷列表中");
                    }
                }
            }
        }
    }

    /// 底部文件暂存区：独立于上方文件夹，只存路径快链，横向滚动，支持拖入/拖出、多选与右键菜单。
    fn staging_panel(&mut self, ui: &mut Ui<'_>, drag_zones: &mut Vec<(f32, f32, f32, f32)>) {
        let title_px = (self.cfg.font_size.round() - 1.0).clamp(9.0, 22.0);
        let item_width = self.cfg.icon_item_width;
        // 高度紧凑贴合图标+两行标题，减少上下留白。
        let item_h = (34.0 + title_px * 2.0 * 1.15).round();
        let list = self.staging_entries.clone();
        let item_icons: Vec<Option<cpui::Bitmap>> = list.iter().map(|e| self.sys_icon(e)).collect();

        let mut picked: Option<usize> = None;
        let mut press_pick: Option<usize> = None;
        let mut right_picked: Option<usize> = None;
        let mut remove_idx: Option<usize> = None;
        let mut double_idx: Option<usize> = None;
        let mut hovered_panel = false;
        let mut next_hover: Option<usize> = None;

        let (_, card_resp) = ui.card().p(4).gap(2).children_with_response(|ui| {
            ui.row().w_fill().gap(4).items_center().children(|ui| {
                ui.text(format!("暂存区 ({})", list.len())).text_sm().muted();
                self.quick_access_controls(ui);
                ui.spacer();
                if !list.is_empty() {
                    if ui.button("全选").ghost().small().clicked() {
                        self.staging_active = true;
                        self.staging_sel.clear();
                        for idx in 0..list.len() {
                            self.staging_sel.insert(idx);
                        }
                    }
                    if ui.button("取消").ghost().small().clicked() {
                        self.staging_active = true;
                        self.staging_sel.clear();
                        self.staging_focused = None;
                    }
                    if ui.button("删除").ghost().small().clicked() {
                        self.staging_active = true;
                        self.queue_staging_action(MenuAction::RemoveFromStaging);
                    }
                    if ui.button("清空").ghost().small().clicked() {
                        self.pending.push(PendingAction {
                            kind: MenuAction::ClearStaging,
                            paths: Vec::new(),
                            new_name: String::new(),
                        });
                    }
                }
            });

            if list.is_empty() {
                ui.container(cpui::Style::row().w_fill().h(item_h).items_center().justify_center())
                    .children(|ui| {
                        ui.text("拖入文件/文件夹到此暂存（仅保存快链）").text_sm().muted();
                    });
            } else {
                // 纯横向滚动：不显示竖向滚动条，鼠标滚轮直接控制横向滚动；预留滚动条槽避免遮挡文字与拖拽区域。
                ui.scroll().flex_row().gap(4).scrollbar_gutter().w_fill().h(item_h + 10.0).children(|ui| {
                    for (idx, e) in list.iter().enumerate() {
                        let selected = self.staging_sel.contains(&idx);
                        let full = e.path.to_string_lossy();
                        let tip = format!("{}\n{}", e.name, full);
                        let show_close = self.staging_hover == Some(idx);
                        let dark = self.is_dark();
                        let sel_bg = if dark { Color::hex(0x253654) } else { Color::hex(0xdbeafe) };
                        let dir_col = if dark { Color::hex(0x60a5fa) } else { Color::hex(0x2563eb) };
                        let file_col = if dark { Color::hex(0x9ca3af) } else { Color::hex(0x6b7280) };
                        let (_, stack_resp) = ui.stack().w(item_width).children_with_response(|ui| {
                            let (_, resp) = ui.container(
                                    cpui::Style::column()
                                        .w(item_width).p(2).gap(1).items_center()
                                        .when(selected, |s| s.bg(sel_bg)),
                                )
                                .children_with_response(|ui| {
                                    ui.row().w_fill().items_start().children(|ui| {
                                        ui.spacer();
                                        if let Some(bmp) = item_icons.get(idx).and_then(|o| o.as_ref()) {
                                            ui.image(bmp).w(26).h(26).tooltip(&tip);
                                        } else {
                                            ui.icon(icon_of(e)).size(26).text_color(if e.is_dir {
                                                dir_col
                                            } else {
                                                file_col
                                            }).tooltip(&tip);
                                        }
                                        ui.spacer();
                                    });
                                    ui.text(&e.name).text_size(title_px).text_align(Align::Center)
                                        .line_clamp(2).w(Sizing::Fixed(item_width - 4.0)).tooltip(&tip);
                                });
                            // 悬停时在项右上角叠加移除按钮（不占布局宽度，不顶开右侧项）。
                            if show_close {
                                ui.row().w_fill().justify_end().children(|ui| {
                                    let close_bg = if dark { Color::hex(0x374151) } else { Color::hex(0xe5e7eb) };
                                    let (_, close_resp) = ui.container(
                                            cpui::Style::row()
                                                .w(15)
                                                .h(15)
                                                .items_center()
                                                .justify_center()
                                                .rounded(999)
                                                .bg(close_bg),
                                        )
                                        .children_with_response(|ui| {
                                            ui.icon(IconName::Close).size(10).text_color(file_col).tooltip("移出暂存区");
                                        });
                                    if close_resp.clicked() {
                                        remove_idx = Some(idx);
                                    }
                                });
                            }
                            if resp.hovered() {
                                hovered_panel = true;
                            }
                            // 按下瞬间即选中未选项，确保直接拖拽时 OLE 拖出立即拿到路径。
                            if resp.pressed() && !ui.input().command && !ui.input().shift && !selected {
                                press_pick = Some(idx);
                            }
                            if resp.clicked() { picked = Some(idx); }
                            if resp.double_clicked() { double_idx = Some(idx); }
                            if resp.secondary_clicked() {
                                right_picked = Some(idx);
                                self.staging_menu_target = Some(resp);
                            } else if self.staging_menu_target.is_some_and(|t| t.id() == resp.id()) {
                                self.staging_menu_target = Some(resp);
                            }
                        });
                        if stack_resp.hovered() {
                            next_hover = Some(idx);
                            hovered_panel = true;
                        }
                        let ir = stack_resp.rect();
                        if ir.w > 0.0 && ir.h > 0.0 {
                            #[cfg(windows)]
                            drag_zones.push((ir.x, ir.y, ir.w, ir.h));
                        }
                    }
                });
            }
        });
        self.staging_hover = next_hover;

        let cr = card_resp.rect();
        if cr.w > 0.0 && cr.h > 0.0 {
            self.staging_rect = Some((cr.x, cr.y, cr.w, cr.h));
        }
        if card_resp.hovered() || hovered_panel {
            self.staging_active = true;
        }

        if let Some(idx) = press_pick {
            self.staging_active = true;
            self.staging_sel.clear();
            self.staging_sel.insert(idx);
            self.staging_focused = Some(idx);
        }

        if let Some(idx) = remove_idx {
            let mut set = BTreeSet::new();
            set.insert(idx);
            self.settings.remove_staging_indices(&set);
            self.staging_sel.remove(&idx);
            self.staging_focused = None;
            self.persist();
            self.rebuild_staging();
        }

        if let Some(idx) = right_picked {
            self.staging_active = true;
            if !self.staging_sel.contains(&idx) {
                self.staging_sel.clear();
                self.staging_sel.insert(idx);
                self.staging_focused = Some(idx);
            }
        }

        if let Some(idx) = picked {
            self.staging_active = true;
            let ctrl = ui.input().command;
            let shift = ui.input().shift;
            if shift {
                let anchor = self.staging_focused.unwrap_or(idx);
                self.staging_sel.clear();
                for x in anchor.min(idx)..=anchor.max(idx) { self.staging_sel.insert(x); }
            } else if ctrl {
                if !self.staging_sel.insert(idx) { self.staging_sel.remove(&idx); }
                self.staging_focused = Some(idx);
            } else {
                self.staging_sel.clear();
                self.staging_sel.insert(idx);
                self.staging_focused = Some(idx);
            }
        }

        if let Some(idx) = double_idx {
            if let Some(e) = self.staging_entries.get(idx) {
                #[cfg(windows)]
                win::shell_open(&e.path.to_string_lossy());
                #[cfg(not(windows))]
                let _ = e;
            }
        }

        let selected_first = self.staging_sel.iter().next().copied();
        let first_entry = selected_first.and_then(|idx| list.get(idx));
        let first_is_file = first_entry.is_some_and(|e| !e.is_dir);
        let first_is_img = first_entry.is_some_and(|e| !e.is_dir && is_image_path(&e.path.to_string_lossy()));
        let first_is_archive = first_entry.is_some_and(|e| !e.is_dir && is_archive_path(&e.path.to_string_lossy()));
        let show_npp = first_is_file && !self.cfg.notepadpp.trim().is_empty();
        let show_bz = first_is_archive && !self.cfg.bandizip.trim().is_empty();
        let mut action: Option<MenuAction> = None;
        let custom: Vec<(usize, String)> = self.cfg.menu.iter().enumerate()
            .map(|(idx, cmd)| (idx, cmd.label.clone())).collect();
        if let Some(target) = self.staging_menu_target {
            let dark = self.is_dark();
        ui.with_theme(menu_theme(dark), |ui| {
                ui.context_menu(&target).children(|ui| {
                    if ui.menu_item("打开").icon(IconName::ExternalLink).clicked() { action = Some(MenuAction::Open); }
                    if ui.menu_item("打开文件位置").icon(IconName::FolderOpen).clicked() { action = Some(MenuAction::OpenLocation); }
                    if ui.menu_item("在终端打开").icon(IconName::Terminal).clicked() { action = Some(MenuAction::OpenInTerminal); }
                    if show_npp && ui.menu_item("用 Notepad++ 打开").icon(IconName::FileCode).clicked() { action = Some(MenuAction::OpenInNotepadPP); }
                    if show_bz && ui.menu_item("Bandizip 自动解压").icon(IconName::FileArchive).clicked() { action = Some(MenuAction::BandizipAutoExtract); }
                    if !self.cfg.bandizip.trim().is_empty() && ui.menu_item("添加到压缩包").icon(IconName::FileArchive).clicked() { action = Some(MenuAction::BandizipCreateZip); }
                    if first_is_img && ui.menu_item("用画图编辑").icon(IconName::Edit).clicked() { action = Some(MenuAction::EditInPaint); }
                    ui.menu_separator();
                    if ui.menu_item("复制文件 (Ctrl+C)").icon(IconName::Copy).clicked() { action = Some(MenuAction::CopyFiles); }
                    if ui.menu_item("剪切文件 (Ctrl+X)").icon(IconName::Scissors).clicked() { action = Some(MenuAction::CutFiles); }
                    if ui.menu_item("复制路径 (Ctrl+Shift+C)").icon(IconName::Clipboard).clicked() { action = Some(MenuAction::CopyPath); }
                    if ui.menu_item("复制文件名").icon(IconName::Clipboard).clicked() { action = Some(MenuAction::CopyFileName); }
                    if ui.menu_item("复制文件名(逗号)").icon(IconName::Clipboard).clicked() { action = Some(MenuAction::CopyFileNameComma); }
                    ui.menu_separator();
                    if ui.menu_item("移出暂存区 (Delete)").icon(IconName::Close).clicked() { action = Some(MenuAction::RemoveFromStaging); }
                    if ui.menu_item("清空暂存区").icon(IconName::Trash).danger().clicked() { action = Some(MenuAction::ClearStaging); }
                    if !custom.is_empty() {
                        ui.menu_separator();
                        for (idx, label) in &custom {
                            if ui.menu_item(label).icon(IconName::Terminal).clicked() { action = Some(MenuAction::Custom(*idx)); }
                        }
                    }
                });
            });
        }
        if let Some(kind) = action {
            if matches!(kind, MenuAction::BandizipCreateZip) {
                let paths = self.staging_selected_paths();
                self.open_zip_dialog_paths(self.active_folder, paths);
            } else {
                self.queue_staging_action(kind);
            }
        }
    }

    fn settings_panel(&mut self, ui: &mut Ui<'_>) {
        let mut cfg_changed = false;
        let mut opacity_changed = false;
        ui.card().p(10).gap(6).children(|ui| {
            ui.form().children(|ui| {
                ui.field("窗口宽高").children(|ui| {
                    cfg_changed |= ui.number_input(&mut self.cfg.width, 80.0f32..=7680.0).w(76).changed();
                    cfg_changed |= ui.number_input(&mut self.cfg.height, 80.0f32..=7680.0).w(76).changed();
                });
                ui.field("透明度").children(|ui| {
                    ui.row().gap(8).items_center().children(|ui| {
                        if ui.slider(&mut self.cfg.opacity, 0.05..=1.0).step(0.01).w(120).changed() {
                            cfg_changed = true;
                            opacity_changed = true;
                        }
                        ui.text(format!("{:.0}%", self.cfg.opacity * 100.0)).muted();
                    });
                });
                ui.field("窗口层级").children(|ui| {
                    let levels: Vec<(String, &'static str)> = vec![
                        ("topmost".into(), "置顶"), ("normal".into(), "普通"), ("bottom".into(), "桌面底层")
                    ];
                    cfg_changed |= ui.select(&mut self.cfg.z_order, &levels).small().changed();
                });
                ui.field("字体大小").children(|ui| {
                    ui.row().gap(8).items_center().children(|ui| {
                        cfg_changed |= ui.slider(&mut self.cfg.font_size, 10.0..=24.0).step(1.0).w(120).changed();
                        ui.text(format!("{}px", self.cfg.font_size_px())).muted();
                    });
                });
                ui.field("窗口边距").children(|ui| {
                    ui.row().gap(8).items_center().children(|ui| {
                        cfg_changed |= ui.slider(&mut self.cfg.padding, 1.0..=24.0).step(1.0).w(120).changed();
                        ui.text(format!("{}px", self.cfg.padding.round() as u32)).muted();
                    });
                });
                ui.field("外观主题").children(|ui| {
                    let themes: Vec<(String, &'static str)> = vec![
                        ("light".into(), "浅色"), ("dark".into(), "深色")
                    ];
                    if ui.select(&mut self.settings.theme, &themes).small().changed() {
                        self.cfg.theme = self.settings.theme.clone();
                        self.persist();
                        cfg_changed = true;
                    }
                });
                ui.field("显示模式").children(|ui| {
                    let modes: Vec<(String, &'static str)> = vec![
                        ("list".into(), "列表"), ("icons".into(), "图标")
                    ];
                    if ui.select(&mut self.settings.view_mode, &modes).small().changed() {
                        self.view_mode = if self.settings.view_mode == "icons" { ViewMode::Icons } else { ViewMode::List };
                        self.persist();
                    }
                });
                ui.field("图标宽度").children(|ui| {
                    cfg_changed |= ui.number_input(&mut self.cfg.icon_item_width, 48.0f32..=200.0).w(90).changed();
                });
                ui.field("图标模式").children(|ui| {
                    cfg_changed |= ui.checkbox(&mut self.cfg.icon_single_line_title, "单行标题").changed();
                });
                ui.field("文件夹大小").children(|ui| {
                    cfg_changed |= ui.checkbox(&mut self.cfg.show_folder_size, "显示").changed();
                });
                ui.field("系统图标").children(|ui| {
                    cfg_changed |= ui.checkbox(&mut self.cfg.system_icons, "使用资源管理器图标").changed();
                });
                ui.field("快捷键").children(|ui| {
                    cfg_changed |= ui.text_input(&mut self.cfg.hotkey_toggle).w(120).changed();
                });
                #[cfg(windows)]
                ui.field("开机自启").children(|ui| {
                    if ui.checkbox(&mut self.auto_start, "随 Windows 登录自动启动").changed() {
                        let target = self.auto_start;
                        let ok = win::set_auto_start(target);
                        self.auto_start = win::is_auto_start_enabled();
                        self.set_status(if !ok {
                            "开机自启设置失败"
                        } else if self.auto_start {
                            "已开启开机自启"
                        } else {
                            "已关闭开机自启"
                        });
                    }
                });
                ui.field("启动显示").children(|ui| {
                    if ui.checkbox(&mut self.settings.show_on_startup, "启动时显示主窗口").changed() {
                        self.persist();
                    }
                });
                ui.field("悬浮球").children(|ui| {
                    if ui.checkbox(&mut self.settings.ball_enabled, "开启悬浮圆形按钮").changed() {
                        self.persist();
                        self.sync_ball();
                    }
                });
                ui.field("球体直径").children(|ui| {
                    ui.row().gap(8).items_center().children(|ui| {
                        if ui.slider(&mut self.settings.ball_diameter, 14.0..=120.0).step(1.0).w(120).changed() {
                            self.persist();
                            self.sync_ball();
                        }
                        ui.text(format!("{}px", self.settings.ball_diameter.round() as u32)).muted();
                    });
                });
                ui.field("球体颜色").children(|ui| {
                    let (r, g, b) = parse_hex_color(&self.settings.ball_color).unwrap_or((0x3b, 0x82, 0xf6));
                    let mut col = Color::hex(((r as u32) << 16) | ((g as u32) << 8) | (b as u32));
                    let presets = [
                        Color::hex(0x3b82f6),
                        Color::hex(0x10b981),
                        Color::hex(0xf59e0b),
                        Color::hex(0xef4444),
                        Color::hex(0x8b5cf6),
                        Color::hex(0xec4899),
                        Color::hex(0x64748b),
                        Color::hex(0x111827),
                    ];
                    if ui.color_picker(&mut col).presets(&presets).changed() {
                        let nr = (col.r.clamp(0.0, 1.0) * 255.0).round() as u8;
                        let ng = (col.g.clamp(0.0, 1.0) * 255.0).round() as u8;
                        let nb = (col.b.clamp(0.0, 1.0) * 255.0).round() as u8;
                        self.settings.ball_color = format_hex_color(nr, ng, nb);
                        self.persist();
                        self.sync_ball();
                    }
                });
                ui.field("球体透明度").children(|ui| {
                    ui.row().gap(8).items_center().children(|ui| {
                        if ui.slider(&mut self.settings.ball_opacity, 0.1..=1.0).step(0.01).w(120).changed() {
                            self.persist();
                            self.sync_ball();
                        }
                        ui.text(format!("{:.0}%", self.settings.ball_opacity * 100.0)).muted();
                    });
                });
                ui.field("快捷窗热键").children(|ui| {
                    if ui.text_input(&mut self.settings.quick_window_hotkey).w(120).changed() {
                        if parse_hotkey(&self.settings.quick_window_hotkey).is_some() {
                            self.persist();
                            #[cfg(windows)]
                            if let Some(native) = &self.native {
                                native.update_quick_hotkey(&self.settings.quick_window_hotkey);
                            }
                        }
                    }
                });
                ui.field("剪贴板历史").children(|ui| {
                    ui.row().gap(8).items_center().children(|ui| {
                        let mut count = self.settings.clipboard_max_count as f32;
                        if ui.number_input(&mut count, 0.0f32..=(crate::clipboard::MAX_CLIPBOARD_COUNT as f32)).w(76).changed() {
                            let next = count.round().clamp(0.0, crate::clipboard::MAX_CLIPBOARD_COUNT as f32) as usize;
                            if next != self.settings.clipboard_max_count {
                                self.settings.clipboard_max_count = next;
                                self.clipboard.set_max_count(next);
                                self.persist();
                                #[cfg(windows)]
                                if let Some(native) = &self.native {
                                    let enabled = next > 0;
                                    native.set_clipboard_listener(enabled);
                                    native.update_clipboard_hotkey(&self.settings.clipboard_hotkey, enabled);
                                }
                            }
                        }
                        ui.text("条（0 为关闭不记录，最大 500）").muted();
                    });
                });
                ui.field("剪贴板热键").children(|ui| {
                    if ui.text_input(&mut self.settings.clipboard_hotkey).w(120).changed() {
                        if parse_hotkey(&self.settings.clipboard_hotkey).is_some() {
                            self.persist();
                            #[cfg(windows)]
                            if let Some(native) = &self.native {
                                native.update_clipboard_hotkey(
                                    &self.settings.clipboard_hotkey,
                                    self.settings.clipboard_max_count > 0,
                                );
                            }
                        }
                    }
                });
                ui.field("选区菜单热键").children(|ui| {
                    if ui.text_input(&mut self.settings.selection_hotkey).w(120).changed() {
                        let trimmed = self.settings.selection_hotkey.trim().to_string();
                        if trimmed.is_empty() || parse_hotkey(&trimmed).is_some() {
                            self.persist();
                            #[cfg(windows)]
                            if let Some(native) = &self.native {
                                native.update_selection_hotkey(&trimmed);
                            }
                        }
                    }
                });
                #[cfg(windows)]
                ui.field("单屏返回桌面").children(|ui| {
                    ui.column().gap(4).children(|ui| {
                        if ui.checkbox(&mut self.settings.single_monitor_win_d, "仅最小化/还原鼠标所在屏幕的窗口").changed() {
                            self.persist();
                            if let Some(native) = &self.native {
                                let active_spec = if self.settings.single_monitor_win_d {
                                    self.settings.single_monitor_desktop_hotkey.as_str()
                                } else {
                                    ""
                                };
                                native.update_monitor_desktop_hotkey(active_spec);
                            }
                        }
                        ui.text("使用下方快捷键触发；管理员权限窗口受系统 UIPI 限制会跳过").muted();
                    });
                });
                #[cfg(windows)]
                ui.field("单屏桌面热键").children(|ui| {
                    ui.row().gap(8).items_center().children(|ui| {
                        if ui.text_input(&mut self.settings.single_monitor_desktop_hotkey).w(120).changed() {
                            let spec = self.settings.single_monitor_desktop_hotkey.trim().to_string();
                            if spec.is_empty() || parse_hotkey(&spec).is_some() {
                                self.persist();
                                if let Some(native) = &self.native {
                                    let active_spec = if self.settings.single_monitor_win_d {
                                        spec.as_str()
                                    } else {
                                        ""
                                    };
                                    native.update_monitor_desktop_hotkey(active_spec);
                                }
                            }
                        }
                        ui.text("勾选上方开关后生效（默认 alt+d，留空禁用）").muted();
                    });
                });
                #[cfg(windows)]
                ui.field("资源管理器").children(|ui| {
                    ui.column().gap(4).children(|ui| {
                        if ui.checkbox(&mut self.settings.explorer_blank_double_click_up, "系统资源管理器空白处双击返回上一级").changed() {
                            self.persist();
                            crate::explorer_up::set_enabled(self.settings.explorer_blank_double_click_up);
                        }
                        ui.text("仅作用于资源管理器窗口（不含桌面及打开/保存文件对话框）").muted();
                    });
                });
                ui.field("更新镜像").children(|ui| {
                    let cur = self.cfg.update_mirror.trim().to_string();
                    let in_presets = crate::updater::MIRROR_PRESETS
                        .iter()
                        .any(|(u, _)| *u == cur);
                    let mut selected = if in_presets {
                        cur.clone()
                    } else {
                        "__custom__".into()
                    };
                    let mut opts: Vec<(String, &'static str)> = crate::updater::MIRROR_PRESETS
                        .iter()
                        .map(|(u, label)| ((*u).to_string(), *label))
                        .collect();
                    if !in_presets {
                        opts.push(("__custom__".into(), "自定义"));
                    }
                    ui.row().gap(6).items_center().children(|ui| {
                        if ui.select(&mut selected, &opts).small().changed() && selected != "__custom__" {
                            self.cfg.update_mirror = selected;
                            cfg_changed = true;
                        }
                        cfg_changed |= ui.text_input(&mut self.cfg.update_mirror).w(140).changed();
                    });
                });
                ui.field("软件更新").children(|ui| {
                    ui.row().gap(8).items_center().children(|ui| {
                        ui.text(format!(
                            "v{}（{}）",
                            crate::updater::current_version(),
                            crate::updater::channel_label()
                        )).muted();
                        if ui.button("检查更新").small().clicked() {
                            self.start_check_update();
                        }
                    });
                });
            });
            ui.text(format!(
                "当前快捷键：{}（主窗口） / {}（快捷窗口） / {}（剪贴板） / {}（选区菜单）",
                hint(&self.cfg.hotkey_toggle),
                hint(&self.settings.quick_window_hotkey),
                hint(&self.settings.clipboard_hotkey),
                if self.settings.selection_hotkey.trim().is_empty() {
                    "已禁用".to_string()
                } else {
                    hint(&self.settings.selection_hotkey)
                }
            )).muted();
            ui.text("配置：config.toml；运行数据：data\\config.json").muted();
        });
        if cfg_changed {
            self.cfg.save();
            #[cfg(windows)]
            if opacity_changed {
                let hwnd = win::find_window_by_title(&self.cfg.title);
                win::apply_layer(hwnd, self.cfg.opacity, self.cfg.z_order == "bottom");
            }
        }
    }

    fn sync_ball(&mut self) {
        #[cfg(windows)]
        {
            let col = parse_hex_color(&self.settings.ball_color).unwrap_or((0x3b, 0x82, 0xf6));
            let pos = win::sync_floating_ball(
                self.settings.ball_enabled,
                self.settings.ball_diameter,
                col,
                self.settings.ball_opacity,
                self.settings.ball_pos,
            );
            if self.settings.ball_enabled {
                if let Some(p) = pos {
                    if self.settings.ball_pos != Some(p) {
                        self.settings.ball_pos = Some(p);
                        self.persist();
                    }
                }
            }
            self.ball_synced = true;
        }
    }

    fn toggle_quick_window(&mut self, app: &mut AppControl, at_cursor: Option<(i32, i32)>) {
        if self.quick_win_open {
            app.hide_window(quick_window());
            self.quick_win_open = false;
            return;
        }
        #[cfg(windows)]
        let (cx, cy, wl, wt, wr, wb) = win::cursor_and_work_area(at_cursor);
        #[cfg(not(windows))]
        let (cx, cy, wl, wt, wr, wb) = (200.0_f32, 200.0_f32, 0.0_f32, 0.0_f32, 1920.0_f32, 1080.0_f32);

        let from_ball = at_cursor.is_some();
        self.quick_win_from_ball = from_ball;
        let width = if from_ball { 276.0_f32 } else { 240.0_f32 };
        let max_h = ((wb - wt) * 0.8).max(80.0);
        let count = self.settings.quick_items.len();
        let list_h = if count == 0 {
            40.0
        } else {
            (count as f32 * 28.0).max(32.0)
        };
        let raw_h = if from_ball {
            let http_count = crate::http_server::list().len();
            let http_h = if http_count > 0 { 9.0 + (http_count + 1) as f32 * 28.0 } else { 0.0 };
            let extra_rows = 4 + self.plugins.len(); // 固定悬浮球 + 已启用插件 + 一键息屏 + 息屏并锁屏 + 退出
            list_h + 13.0 + (extra_rows as f32 * 28.0) + http_h + 12.0
        } else {
            list_h + 12.0
        };
        let height = raw_h.min(max_h);

        let mut x = cx + 8.0;
        let mut y = cy + 8.0;
        if x + width > wr - 4.0 {
            x = (cx - width - 8.0).max(wl + 4.0);
        }
        if y + height > wb - 4.0 {
            y = (cy - height - 8.0).max(wt + 4.0);
        }
        x = x.clamp(wl + 4.0, (wr - width - 4.0).max(wl + 4.0));
        y = y.clamp(wt + 4.0, (wb - height - 4.0).max(wt + 4.0));

        if app.windows().contains(&quick_window()) {
            #[cfg(windows)]
            let _ = win::show_quick_window(QUICK_TITLE, x, y, width, height);
            app.show_window(quick_window());
            app.focus_window(quick_window());
        } else {
            let dark = self.is_dark();
            let options = Options::new(QUICK_TITLE)
                .size(width, height)
                .position(x, y)
                .decorations(false)
                .resizable(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .appearance(if dark { Appearance::Dark } else { Appearance::Light })
                .icon(icon())
                .app_id("QuickFile")
                .theme(base_theme(self.cfg.font_size_px(), dark))
                .text_scale(TextScale::Fixed(1.0));
            app.open_window(quick_window(), options);
            app.focus_window(quick_window());
            self.quick_win_styled = false;
        }
        self.quick_win_open = true;
        self.quick_win_opened_at = Instant::now();
        self.quick_win_was_focused = false;
        self.quick_win_hover = None;
    }

    fn quick_window_ui(&mut self, ui: &mut Ui<'_>) {
        if !self.quick_win_open {
            return;
        }
        if ui.window_focused() {
            self.quick_win_was_focused = true;
        } else if self.quick_win_was_focused
            || self.quick_win_opened_at.elapsed() > Duration::from_millis(250)
        {
            ui.hide_window();
            self.quick_win_open = false;
            return;
        }

        if ui.shortcut_pressed(Shortcut::new(Key::Escape)) {
            ui.hide_window();
            self.quick_win_open = false;
            return;
        }

        let dark = self.is_dark();
        let bg = if dark { Color::hex(0x1e222a) } else { Color::hex(0xffffff) };
        let border = if dark { Color::hex(0x333945) } else { Color::hex(0xe2e8f0) };
        let hover_bg = if dark { Color::hex(0x2a2f3a) } else { Color::hex(0xf1f5f9) };
        let dir_col = if dark { Color::hex(0xfbbf24) } else { Color::hex(0xeab308) };
        let file_col = if dark { Color::hex(0x9ca3af) } else { Color::hex(0x6b7280) };

        let (folders, files): (Vec<String>, Vec<String>) = self.settings.quick_items
            .iter()
            .cloned()
            .partition(|p| std::path::Path::new(p).is_dir());

        let mut open_path: Option<String> = None;
        let mut next_hover: Option<usize> = None;
        let mut toggle_pin = false;
        let mut toggle_plugin: Option<usize> = None;
        let mut open_http_port: Option<u16> = None;
        let mut stop_all_http = false;
        let mut turn_off_screen: Option<bool> = None;
        let mut quit_clicked = false;
        let divider_col = if dark { Color::hex(0x2f3542) } else { Color::hex(0xe5e7eb) };
        let plugin_labels: Vec<String> = self.plugins.iter().map(|p| p.label.clone()).collect();
        let ball_pinned = self.settings.ball_pinned;
        let show_ball_menu = self.quick_win_from_ball;

        ui.container(
            cpui::Style::column()
                .w_fill()
                .h_fill()
                .bg(bg)
                .border(1.0, border)
                .p(6),
        )
        .children(|ui| {
            ui.scroll().fill().gap(1.0).children(|ui| {
                if folders.is_empty() && files.is_empty() {
                    ui.container(cpui::Style::row().w_fill().px(6).py(8).items_center()).children(|ui| {
                        ui.text("暂无快捷项，请在主窗口添加").text_size(12.0).muted();
                    });
                    return;
                }
                let mut row_idx = 0usize;
                let mut render_items = |ui: &mut Ui<'_>, items: &[String], icon_name: IconName, icon_col: Color| {
                    for p in items {
                        let idx = row_idx;
                        row_idx += 1;
                        let label = std::path::Path::new(p)
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| p.clone());
                        let hovered = self.quick_win_hover == Some(idx);
                        let (_, resp) = ui.container(
                            cpui::Style::row()
                                .w_fill()
                                .px(6)
                                .py(5)
                                .gap(6)
                                .items_center()
                                .rounded(4)
                                .when(hovered, |s| s.bg(hover_bg)),
                        )
                        .children_with_response(|ui| {
                            ui.icon(icon_name).size(14).text_color(icon_col);
                            ui.text(&label).text_size(12.5);
                        });
                        ui.tooltip(&resp, p);
                        if resp.hovered() {
                            next_hover = Some(idx);
                        }
                        if resp.clicked() {
                            open_path = Some(p.clone());
                        }
                    }
                };
                render_items(ui, &folders, IconName::FolderOpen, dir_col);
                render_items(ui, &files, IconName::FileText, file_col);
            });

            // 仅悬浮球右键召唤时在底部显示：固定悬浮球 + 已启用插件 + 退出
            if show_ball_menu {
                ui.container(cpui::Style::row().w_fill().py(4).px(4)).children(|ui| {
                    ui.container(cpui::Style::row().w_fill().h(1.0).bg(divider_col));
                });

                let base_idx = 10_000usize;
                let pin_hovered = self.quick_win_hover == Some(base_idx);
                let (_, pin_resp) = ui.container(
                    cpui::Style::row()
                        .w_fill()
                        .px(6)
                        .py(5)
                        .gap(6)
                        .items_center()
                        .rounded(4)
                        .when(pin_hovered, |s| s.bg(hover_bg)),
                )
                .children_with_response(|ui| {
                    let pin_col = if ball_pinned { Color::hex(0x2563eb) } else { file_col };
                    ui.icon(IconName::Pin).size(14).text_color(pin_col);
                    ui.text(if ball_pinned { "✓ 固定悬浮球" } else { "固定悬浮球" }).text_size(12.5);
                });
                if pin_resp.hovered() {
                    next_hover = Some(base_idx);
                }
                if pin_resp.clicked() {
                    toggle_pin = true;
                }

                for (idx, label) in plugin_labels.iter().enumerate() {
                    let hover_id = base_idx + 1 + idx;
                    let hovered = self.quick_win_hover == Some(hover_id);
                    let icon_name = if label.starts_with("截图") {
                        IconName::Camera
                    } else if label.starts_with("显示/隐藏天气") {
                        IconName::Sun
                    } else {
                        IconName::Info
                    };
                    let (_, resp) = ui.container(
                        cpui::Style::row()
                            .w_fill()
                            .px(6)
                            .py(5)
                            .gap(6)
                            .items_center()
                            .rounded(4)
                            .when(hovered, |s| s.bg(hover_bg)),
                    )
                    .children_with_response(|ui| {
                        ui.icon(icon_name).size(14).text_color(file_col);
                        ui.text(label.as_str()).text_size(12.5);
                    });
                    if resp.hovered() {
                        next_hover = Some(hover_id);
                    }
                    if resp.clicked() {
                        toggle_plugin = Some(idx);
                    }
                }

                let http_servers = crate::http_server::list();
                if !http_servers.is_empty() {
                    ui.container(cpui::Style::row().w_fill().py(4).px(4)).children(|ui| {
                        ui.container(cpui::Style::row().w_fill().h(1.0).bg(divider_col));
                    });
                    for (idx, srv) in http_servers.iter().enumerate() {
                        let hover_id = base_idx + 500 + idx;
                        let hovered = self.quick_win_hover == Some(hover_id);
                        let (_, resp) = ui.container(
                            cpui::Style::row()
                                .w_fill()
                                .px(6)
                                .py(5)
                                .gap(6)
                                .items_center()
                                .rounded(4)
                                .when(hovered, |s| s.bg(hover_bg)),
                        )
                        .children_with_response(|ui| {
                            ui.icon(IconName::ExternalLink).size(14).text_color(Color::hex(0x2563eb));
                            ui.text(format!("HTTP 服务: {}", srv.port)).text_size(12.5);
                        });
                        if resp.hovered() {
                            next_hover = Some(hover_id);
                        }
                        if resp.clicked() {
                            open_http_port = Some(srv.port);
                        }
                    }
                    let stop_id = base_idx + 900;
                    let stop_hovered = self.quick_win_hover == Some(stop_id);
                    let (_, stop_resp) = ui.container(
                        cpui::Style::row()
                            .w_fill()
                            .px(6)
                            .py(5)
                            .gap(6)
                            .items_center()
                            .rounded(4)
                            .when(stop_hovered, |s| s.bg(hover_bg)),
                    )
                    .children_with_response(|ui| {
                        ui.icon(IconName::Close).size(14).text_color(Color::hex(0xef4444));
                        ui.text("停止所有 HTTP 服务").text_size(12.5);
                    });
                    if stop_resp.hovered() {
                        next_hover = Some(stop_id);
                    }
                    if stop_resp.clicked() {
                        stop_all_http = true;
                    }
                }

                let off_id = base_idx + 950;
                let off_hovered = self.quick_win_hover == Some(off_id);
                let (_, off_resp) = ui.container(
                    cpui::Style::row()
                        .w_fill()
                        .px(6)
                        .py(5)
                        .gap(6)
                        .items_center()
                        .rounded(4)
                        .when(off_hovered, |s| s.bg(hover_bg)),
                )
                .children_with_response(|ui| {
                    ui.icon(IconName::Moon).size(14).text_color(file_col);
                    ui.text("一键息屏").text_size(12.5);
                });
                if off_resp.hovered() {
                    next_hover = Some(off_id);
                }
                if off_resp.clicked() {
                    turn_off_screen = Some(false);
                }

                let off_lock_id = base_idx + 951;
                let off_lock_hovered = self.quick_win_hover == Some(off_lock_id);
                let (_, off_lock_resp) = ui.container(
                    cpui::Style::row()
                        .w_fill()
                        .px(6)
                        .py(5)
                        .gap(6)
                        .items_center()
                        .rounded(4)
                        .when(off_lock_hovered, |s| s.bg(hover_bg)),
                )
                .children_with_response(|ui| {
                    ui.icon(IconName::Lock).size(14).text_color(file_col);
                    ui.text("息屏并锁屏").text_size(12.5);
                });
                if off_lock_resp.hovered() {
                    next_hover = Some(off_lock_id);
                }
                if off_lock_resp.clicked() {
                    turn_off_screen = Some(true);
                }

                let quit_id = base_idx + 1 + plugin_labels.len();
                let quit_hovered = self.quick_win_hover == Some(quit_id);
                let (_, quit_resp) = ui.container(
                    cpui::Style::row()
                        .w_fill()
                        .px(6)
                        .py(5)
                        .gap(6)
                        .items_center()
                        .rounded(4)
                        .when(quit_hovered, |s| s.bg(hover_bg)),
                )
                .children_with_response(|ui| {
                    ui.icon(IconName::Power).size(14).text_color(Color::hex(0xef4444));
                    ui.text("退出").text_size(12.5);
                });
                if quit_resp.hovered() {
                    next_hover = Some(quit_id);
                }
                if quit_resp.clicked() {
                    quit_clicked = true;
                }
            }
        });
        self.quick_win_hover = next_hover;

        if let Some(lock) = turn_off_screen {
            #[cfg(windows)]
            win::turn_off_screen(lock);
            ui.hide_window();
            self.quick_win_open = false;
            return;
        }

        if quit_clicked {
            self.pending_quit = true;
            ui.hide_window();
            self.quick_win_open = false;
            if let Some(w) = &self.waker {
                w.wake();
            }
            return;
        }

        if toggle_pin {
            self.settings.ball_pinned = !self.settings.ball_pinned;
            #[cfg(windows)]
            if let Some(p) = win::floating_ball_pos() {
                self.settings.ball_pos = Some(p);
            }
            self.persist();
            #[cfg(windows)]
            win::set_ball_pinned(self.settings.ball_pinned);
            self.set_status(if self.settings.ball_pinned {
                "已固定悬浮球位置，仅可点击"
            } else {
                "已取消固定悬浮球，可拖动"
            });
            ui.hide_window();
            self.quick_win_open = false;
            return;
        }
        if stop_all_http {
            let n = crate::http_server::stop_all();
            self.set_status(format!("已停止 {n} 个 HTTP 服务"));
            ui.hide_window();
            self.quick_win_open = false;
            return;
        }
        if let Some(port) = open_http_port {
            ui.hide_window();
            self.quick_win_open = false;
            self.pending_open_http = Some(port);
            if let Some(w) = &self.waker {
                w.wake();
            }
            return;
        }
        if let Some(idx) = toggle_plugin {
            if let Some(p) = self.plugins.get(idx) {
                (p.toggle)();
            }
            ui.hide_window();
            self.quick_win_open = false;
            return;
        }

        if let Some(p) = open_path {
            if std::path::Path::new(&p).exists() {
                #[cfg(windows)]
                win::shell_open(&p);
            } else if self.settings.remove_quick_item(&p) {
                self.persist();
                self.set_status("目标不存在，已从快捷列表移除");
            }
            ui.hide_window();
            self.quick_win_open = false;
        }
    }

    fn toggle_clipboard_window(&mut self, app: &mut AppControl) {
        if self.clip_win_open {
            app.hide_window(clipboard_window());
            self.clip_win_open = false;
            return;
        }
        #[cfg(windows)]
        let (cx, cy, wl, wt, wr, wb) = win::cursor_and_work_area(None);
        #[cfg(not(windows))]
        let (cx, cy, wl, wt, wr, wb) = (200.0_f32, 200.0_f32, 0.0_f32, 0.0_f32, 1920.0_f32, 1080.0_f32);

        let width = 360.0_f32;
        let height = 510.0_f32.min(((wb - wt) * 0.85).max(200.0));
        let mut x = cx + 8.0;
        let mut y = cy + 8.0;
        if x + width > wr - 4.0 {
            x = (cx - width - 8.0).max(wl + 4.0);
        }
        if y + height > wb - 4.0 {
            y = (cy - height - 8.0).max(wt + 4.0);
        }
        x = x.clamp(wl + 4.0, (wr - width - 4.0).max(wl + 4.0));
        y = y.clamp(wt + 4.0, (wb - height - 4.0).max(wt + 4.0));

        if app.windows().contains(&clipboard_window()) {
            #[cfg(windows)]
            let _ = win::show_quick_window(CLIPBOARD_TITLE, x, y, width, height);
            app.show_window(clipboard_window());
            app.focus_window(clipboard_window());
        } else {
            let dark = self.is_dark();
            let options = Options::new(CLIPBOARD_TITLE)
                .size(width, height)
                .position(x, y)
                .decorations(false)
                .resizable(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .appearance(if dark { Appearance::Dark } else { Appearance::Light })
                .icon(icon())
                .app_id("QuickFile")
                .theme(base_theme(self.cfg.font_size_px(), dark))
                .text_scale(TextScale::Fixed(1.0));
            app.open_window(clipboard_window(), options);
            app.focus_window(clipboard_window());
            self.clip_win_styled = false;
        }
        self.clip_win_open = true;
        self.clip_win_opened_at = Instant::now();
        self.clip_win_was_focused = false;
        self.clip_hover = None;
        self.clip_page = 0;
        self.clip_preview = None;
        self.clip_notice = None;
    }

    fn clipboard_window_ui(&mut self, ui: &mut Ui<'_>) {
        if !self.clip_win_open {
            return;
        }
        if ui.window_focused() {
            self.clip_win_was_focused = true;
        } else if self.clip_win_was_focused
            || self.clip_win_opened_at.elapsed() > Duration::from_millis(250)
        {
            ui.hide_window();
            self.clip_win_open = false;
            self.clip_confirm_clear = false;
            self.clip_preview = None;
            self.clip_notice = None;
            return;
        }
        if ui.shortcut_pressed(Shortcut::new(Key::Escape)) {
            if self.clip_preview.is_some() {
                self.clip_preview = None;
            } else if self.clip_confirm_clear {
                self.clip_confirm_clear = false;
            } else {
                ui.hide_window();
                self.clip_win_open = false;
            }
            return;
        }

        let dark = self.is_dark();
        let bg = if dark { Color::hex(0x1e222a) } else { Color::hex(0xffffff) };
        let card_bg = if dark { Color::hex(0x252a34) } else { Color::hex(0xf8fafc) };
        let border = if dark { Color::hex(0x333945) } else { Color::hex(0xe2e8f0) };
        let hover_bg = if dark { Color::hex(0x2a2f3a) } else { Color::hex(0xf1f5f9) };
        let pin_col = if dark { Color::hex(0xfbbf24) } else { Color::hex(0xd97706) };
        let accent_col = if dark { Color::hex(0x60a5fa) } else { Color::hex(0x2563eb) };

        if let Some((_, at)) = &self.clip_notice {
            if at.elapsed() > Duration::from_secs(3) {
                self.clip_notice = None;
            }
        }

        let mut pick_idx: Option<usize> = None;
        let mut toggle_pin_idx: Option<usize> = None;
        let mut remove_idx: Option<usize> = None;
        let mut clear_all = false;
        let mut next_hover: Option<usize> = None;
        let mut open_preview: Option<ClipPreview> = None;
        let mut close_preview = false;
        let mut set_notice: Option<String> = None;

        ui.container(
            cpui::Style::column()
                .w_fill()
                .h_fill()
                .bg(bg)
                .border(1.0, border)
                .p(8)
                .gap(6),
        )
        .children(|ui| {
            // 顶部：搜索框 + 清空搜索 × + 清空全部（二次确认）
            ui.row().gap(4).items_center().w_fill().children(|ui| {
                let changed = ui.text_input(&mut self.clip_query)
                    .placeholder("搜索剪贴板历史...")
                    .w_fill()
                    .changed();
                if changed {
                    self.clip_page = 0;
                    self.clip_preview = None;
                }
                if !self.clip_query.is_empty()
                    && ui.button("").icon(IconName::Close).icon_only().small()
                        .tooltip("清空搜索").clicked()
                {
                    self.clip_query.clear();
                    self.clip_page = 0;
                }
                if self.clip_confirm_clear {
                    if ui.button("确认").small().danger().clicked() {
                        clear_all = true;
                        self.clip_confirm_clear = false;
                    }
                    if ui.button("取消").small().clicked() {
                        self.clip_confirm_clear = false;
                    }
                } else if ui.button("清空").small().clicked() && !self.clipboard.items.is_empty() {
                    self.clip_confirm_clear = true;
                }
            });

            if let Some(preview) = self.clip_preview.as_ref() {
                ui.container(
                    cpui::Style::column()
                        .w_fill()
                        .h_fill()
                        .bg(card_bg)
                        .border(1.0, border)
                        .rounded(6)
                        .p(10)
                        .gap(10),
                )
                .children(|ui| {
                    let title = match preview {
                        ClipPreview::Color(..) => "颜色预览",
                        ClipPreview::Base64 { title, .. } => *title,
                        ClipPreview::Qr { .. } => "二维码预览",
                    };
                    ui.row().w_fill().items_center().children(|ui| {
                        ui.text(title).text_size(13.0);
                        ui.spacer();
                        if ui.button("").icon(IconName::Close).icon_only().small()
                            .tooltip("关闭预览 (Esc)").clicked()
                        {
                            close_preview = true;
                        }
                    });
                    match preview {
                        ClipPreview::Color(color, bmp) => {
                            let hex = color.hex();
                            let rgb = color.rgb_str();
                            let rgba = color.rgba_str();
                            ui.row().w_fill().justify_center().py(10).children(|ui| {
                                ui.image(bmp).w(100).h(100);
                            });
                            ui.column().w_fill().gap(6).children(|ui| {
                                for (label, val) in [("HEX", hex), ("RGB", rgb), ("RGBA", rgba)] {
                                    ui.row().w_fill().items_center().gap(6).children(|ui| {
                                        ui.text(format!("{label}:")).text_size(12.0).muted().w(Sizing::Fixed(38.0));
                                        ui.text(&val).text_size(12.0).w_fill().selectable();
                                        if ui.button("复制").small().clicked() {
                                            #[cfg(windows)]
                                            win::set_clipboard_text(&val);
                                            set_notice = Some(format!("已复制 {val}"));
                                        }
                                    });
                                }
                            });
                        }
                        ClipPreview::Base64 { text, .. } => {
                            ui.scroll().fill().children(|ui| {
                                ui.container(
                                    cpui::Style::column()
                                        .w_fill()
                                        .bg(bg)
                                        .border(1.0, border)
                                        .rounded(4)
                                        .p(8),
                                )
                                .children(|ui| {
                                    let wrap_w = (ui.window_size().0 - 52.0).max(160.0);
                                    let display = crate::clipboard::wrap_for_width(text, wrap_w, 12.0);
                                    ui.text(&display).text_size(12.0).w_fill().selectable();
                                });
                            });
                            ui.row().w_fill().justify_end().children(|ui| {
                                if ui.button("复制结果").small().primary().clicked() {
                                    #[cfg(windows)]
                                    win::set_clipboard_text(text);
                                    set_notice = Some("已复制结果".to_string());
                                }
                            });
                        }
                        ClipPreview::Qr { bmp, w, h, rgba } => {
                            let show_sz = (*w).min(240) as f32;
                            ui.row().w_fill().justify_center().py(8).children(|ui| {
                                ui.image(bmp).w(show_sz).h(show_sz);
                            });
                            ui.row().w_fill().justify_center().gap(8).children(|ui| {
                                if ui.button("复制图片").small().primary().clicked() {
                                    #[cfg(windows)]
                                    let ok = win::set_clipboard_rgba(*w, *h, rgba);
                                    #[cfg(not(windows))]
                                    let ok = false;
                                    set_notice = Some(if ok {
                                        "已复制二维码到剪贴板".to_string()
                                    } else {
                                        "复制失败".to_string()
                                    });
                                }
                                if ui.button("保存 PNG").small().clicked() {
                                    match crate::clipboard::save_qr_png(*w, *h, rgba) {
                                        Ok(path) => {
                                            let name = path.file_name()
                                                .map(|n| n.to_string_lossy().into_owned())
                                                .unwrap_or_else(|| path.to_string_lossy().into_owned());
                                            set_notice = Some(format!("已保存桌面: {name}"));
                                        }
                                        Err(e) => set_notice = Some(format!("保存失败: {e}")),
                                    }
                                }
                            });
                        }
                    }
                    if let Some((msg, _)) = &self.clip_notice {
                        ui.text(msg).text_size(11.0).text_color(accent_col);
                    }
                });
                return;
            }

            let q = self.clip_query.trim().to_ascii_lowercase();
            let filtered: Vec<usize> = self.clipboard.items
                .iter()
                .enumerate()
                .filter(|(_, e)| q.is_empty() || e.text.to_ascii_lowercase().contains(&q))
                .map(|(i, _)| i)
                .collect();
            let total = filtered.len();
            let page_size = crate::clipboard::PAGE_SIZE;
            let total_pages = total.div_ceil(page_size).max(1);
            if self.clip_page >= total_pages {
                self.clip_page = total_pages - 1;
            }
            let start = self.clip_page * page_size;
            let end = (start + page_size).min(total);

            // 中部：可滚动 + 分页列表（单页仅渲染最多 30 条摘要）
            ui.scroll().fill().gap(2.0).children(|ui| {
                if self.settings.clipboard_max_count == 0 {
                    ui.container(cpui::Style::row().w_fill().px(6).py(12).items_center()).children(|ui| {
                        ui.text("剪贴板历史已关闭（可在设置中调整最大数量）").text_size(12.0).muted();
                    });
                    return;
                }
                if total == 0 {
                    ui.container(cpui::Style::row().w_fill().px(6).py(12).items_center()).children(|ui| {
                        ui.text("暂无匹配的历史记录").text_size(12.0).muted();
                    });
                    return;
                }
                let base_body_w = (ui.window_size().0 - 134.0).max(110.0);
                for &idx in &filtered[start..end] {
                    let entry = &self.clipboard.items[idx];
                    let raw_summary = crate::clipboard::preview_text(&entry.text);
                    let hovered = self.clip_hover == Some(idx);
                    let ts_line = crate::clipboard::parse_timestamp_local(&entry.text);
                    let color_val = crate::clipboard::parse_color(&entry.text);
                    let b64_decoded = if ts_line.is_none() && color_val.is_none() && entry.text.len() <= 16_384 {
                        crate::clipboard::base64_decode_utf8(&entry.text)
                    } else {
                        None
                    };
                    let show_hover_decode = hovered && b64_decoded.is_some();
                    let body_w = if show_hover_decode {
                        (base_body_w - 40.0).max(80.0)
                    } else {
                        base_body_w
                    };
                    let prefix_w = (if entry.pinned { 18.0 } else { 0.0 })
                        + (if color_val.is_some() { 20.0 } else { 0.0 });
                    let text_w = (body_w - prefix_w).max(64.0);
                    let summary = if ts_line.is_some() {
                        raw_summary
                    } else {
                        crate::clipboard::hard_wrap_two_lines(&raw_summary, text_w, 13.0)
                    };
                    let (_, resp) = ui.container(
                        cpui::Style::row()
                            .w_fill()
                            .px(6)
                            .py(5)
                            .gap(4)
                            .items_center()
                            .rounded(4)
                            .when(hovered, |s| s.bg(hover_bg)),
                    )
                    .children_with_response(|ui| {
                        let (_, body_resp) = ui.container(
                            cpui::Style::row().w(Sizing::Fixed(body_w)).items_center().gap(4),
                        )
                        .children_with_response(|ui| {
                            if entry.pinned {
                                ui.text("★").text_size(12.0).text_color(pin_col);
                            }
                            if let Some(cv) = color_val {
                                let (br, bgc, bb) = if dark { (30.0_f32, 34.0_f32, 42.0_f32) } else { (255.0_f32, 255.0_f32, 255.0_f32) };
                                let af = f32::from(cv.a) / 255.0;
                                let r = (f32::from(cv.r) * af + br * (1.0 - af)).round() as u32;
                                let g = (f32::from(cv.g) * af + bgc * (1.0 - af)).round() as u32;
                                let b = (f32::from(cv.b) * af + bb * (1.0 - af)).round() as u32;
                                let swatch_col = Color::hex((r << 16) | (g << 8) | b);
                                let (_, sw_resp) = ui.container(
                                    cpui::Style::row()
                                        .w(14)
                                        .h(14)
                                        .rounded(3)
                                        .bg(swatch_col)
                                        .border(1.0, border),
                                )
                                .children_with_response(|_| {});
                                if sw_resp.clicked() {
                                    let (w, h, rgba) = cv.swatch_rgba(100, 12.0);
                                    if let Some(bmp) = cpui::Bitmap::from_rgba(w, h, rgba) {
                                        open_preview = Some(ClipPreview::Color(cv, bmp));
                                    }
                                }
                            }
                            if let Some(ts_str) = &ts_line {
                                ui.column().w(Sizing::Fixed(text_w)).gap(1).children(|ui| {
                                    ui.text(&summary).text_size(13.0);
                                    ui.text(ts_str).text_size(11.0).text_color(accent_col);
                                });
                            } else {
                                ui.text(&summary)
                                    .text_size(13.0)
                                    .line_clamp(2)
                                    .w(Sizing::Fixed(text_w));
                            }
                        });
                        if body_resp.clicked() && open_preview.is_none() {
                            pick_idx = Some(idx);
                        }
                        if show_hover_decode {
                            if let Some(dec) = &b64_decoded {
                                if ui.button("解码").small().clicked() {
                                    open_preview = Some(ClipPreview::Base64 {
                                        title: "Base64 解码结果",
                                        text: dec.clone(),
                                    });
                                }
                            }
                        }
                        let pin_btn = ui.button("")
                            .icon(IconName::Pin)
                            .icon_only()
                            .small()
                            .tooltip(if entry.pinned { "取消置顶" } else { "置顶" });
                        let pin_btn = if entry.pinned { pin_btn.primary() } else { pin_btn };
                        if pin_btn.clicked() {
                            toggle_pin_idx = Some(idx);
                        }
                        if ui.button("").icon(IconName::Close).icon_only().small()
                            .tooltip("删除").clicked()
                        {
                            remove_idx = Some(idx);
                        }
                        let more_resp = ui.button("⋯").small().tooltip("更多操作").response();
                        ui.dropdown_menu(&more_resp).align(cpui::Align::End).children(|ui| {
                            if let Some(cv) = color_val {
                                if ui.menu_item("颜色预览").clicked() {
                                    let (w, h, rgba) = cv.swatch_rgba(100, 12.0);
                                    if let Some(bmp) = cpui::Bitmap::from_rgba(w, h, rgba) {
                                        open_preview = Some(ClipPreview::Color(cv, bmp));
                                    }
                                }
                            }
                            if let Some(dec) = &b64_decoded {
                                if ui.menu_item("Base64 解码").clicked() {
                                    open_preview = Some(ClipPreview::Base64 {
                                        title: "Base64 解码结果",
                                        text: dec.clone(),
                                    });
                                }
                            }
                            if ui.menu_item("Base64 编码").clicked() {
                                open_preview = Some(ClipPreview::Base64 {
                                    title: "Base64 编码结果",
                                    text: crate::clipboard::base64_encode(entry.text.as_bytes()),
                                });
                            }
                            if ui.menu_item("生成二维码").clicked() {
                                if let Some((w, h, rgba)) = crate::clipboard::qr_rgba(&entry.text, 240) {
                                    if let Some(bmp) = cpui::Bitmap::from_rgba(w, h, rgba.clone()) {
                                        open_preview = Some(ClipPreview::Qr { bmp, w, h, rgba });
                                    }
                                } else {
                                    set_notice = Some("内容过长，无法生成二维码".to_string());
                                }
                            }
                            if ui.menu_item("字符统计").clicked() {
                                let total_chars = entry.text.chars().count();
                                let non_ws = entry.text.chars().filter(|c| !c.is_whitespace()).count();
                                set_notice = Some(format!("共 {total_chars} 字符（非空白 {non_ws}）"));
                            }
                        });
                    });
                    if resp.hovered() {
                        next_hover = Some(idx);
                    }
                }
            });

            // 底部：总数、磁盘占用与分页控制
            ui.row().gap(6).items_center().w_fill().children(|ui| {
                if let Some((msg, _)) = &self.clip_notice {
                    ui.text(msg).text_size(11.0).text_color(accent_col);
                } else {
                    ui.text(format!(
                        "共 {} 条 · {}",
                        total,
                        crate::clipboard::format_bytes(self.clipboard.disk_bytes)
                    )).text_size(11.0).muted();
                }
                ui.spacer();
                if total_pages > 1 {
                    if ui.button("上一页").small().clicked() && self.clip_page > 0 {
                        self.clip_page -= 1;
                    }
                    ui.text(format!("{}/{}", self.clip_page + 1, total_pages)).text_size(11.0).muted();
                    if ui.button("下一页").small().clicked() && self.clip_page + 1 < total_pages {
                        self.clip_page += 1;
                    }
                }
            });
        });
        self.clip_hover = next_hover;
        if close_preview {
            self.clip_preview = None;
        } else if let Some(p) = open_preview {
            self.clip_preview = Some(p);
            self.clip_notice = None;
        }
        if let Some(msg) = set_notice {
            self.clip_notice = Some((msg, Instant::now()));
        }

        if clear_all {
            self.clipboard.clear();
            self.clip_page = 0;
            self.clip_preview = None;
        } else if let Some(idx) = toggle_pin_idx {
            self.clipboard.toggle_pin(idx);
        } else if let Some(idx) = remove_idx {
            self.clipboard.remove(idx);
        } else if let Some(idx) = pick_idx {
            if let Some(entry) = self.clipboard.items.get(idx) {
                #[cfg(windows)]
                win::set_clipboard_text(&entry.text);
                ui.hide_window();
                self.clip_win_open = false;
            }
        }
    }

    fn clamp_tool_pos(width: f32, height: f32, bottom_right: bool) -> (f32, f32, f32) {
        #[cfg(windows)]
        let (cx, cy, wl, wt, wr, wb) = win::cursor_and_work_area(None);
        #[cfg(not(windows))]
        let (cx, cy, wl, wt, wr, wb) = (200.0_f32, 200.0_f32, 0.0_f32, 0.0_f32, 1920.0_f32, 1080.0_f32);

        let height = height.min(((wb - wt) * 0.85).max(120.0));
        let (mut x, mut y) = if bottom_right {
            (wr - width - 16.0, wb - height - 12.0)
        } else {
            let mut x = cx + 10.0;
            let mut y = cy + 10.0;
            if x + width > wr - 4.0 {
                x = (cx - width - 10.0).max(wl + 4.0);
            }
            if y + height > wb - 4.0 {
                y = (cy - height - 10.0).max(wt + 4.0);
            }
            (x, y)
        };
        x = x.clamp(wl + 4.0, (wr - width - 4.0).max(wl + 4.0));
        y = y.clamp(wt + 4.0, (wb - height - 4.0).max(wt + 4.0));
        (x, y, height)
    }

    fn show_ball_tool_window(&mut self, app: &mut AppControl, width: f32, height: f32, bottom_right: bool) {
        let (x, y, height) = Self::clamp_tool_pos(width, height, bottom_right);

        if app.windows().contains(&ball_tool_window()) {
            #[cfg(windows)]
            let _ = win::show_quick_window(BALL_TOOL_TITLE, x, y, width, height);
            app.show_window(ball_tool_window());
            app.focus_window(ball_tool_window());
        } else {
            let dark = self.is_dark();
            let options = Options::new(BALL_TOOL_TITLE)
                .size(width, height)
                .position(x, y)
                .decorations(false)
                .resizable(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .appearance(if dark { Appearance::Dark } else { Appearance::Light })
                .icon(icon())
                .app_id("QuickFile")
                .theme(base_theme(self.cfg.font_size_px(), dark))
                .text_scale(TextScale::Fixed(1.0));
            app.open_window(ball_tool_window(), options);
            app.focus_window(ball_tool_window());
            self.ball_tool_styled = false;
        }
        self.ball_tool_open = true;
        self.ball_tool_opened_at = Instant::now();
        self.ball_tool_was_focused = false;
        self.ball_tool_hover = Some(0);
        self.ball_tool_last_pointer = None;
        self.ball_tool_notice = None;
    }

    fn open_ball_drop_menu(&mut self, app: &mut AppControl, paths: Vec<String>, source: BallMenuSource) {
        let single_file = paths.len() == 1 && std::path::Path::new(&paths[0]).is_file();
        let single_exe = single_file && crate::ball_tools::is_exe_path(std::path::Path::new(&paths[0]));
        #[cfg(all(windows, feature = "plugin-shot"))]
        let single_img = single_file && crate::ball_tools::is_image_path(std::path::Path::new(&paths[0]));
        #[cfg(not(all(windows, feature = "plugin-shot")))]
        let single_img = false;
        #[cfg(all(windows, feature = "plugin-shot"))]
        let ocr_enabled = single_img && crate::plugins::shot::config::ShotConfig::load().ocr_enabled();
        #[cfg(not(all(windows, feature = "plugin-shot")))]
        let ocr_enabled = false;

        let rows = 2 // 开启 HTTP 静态服务、复制完整路径
            + usize::from(paths.len() == 1) // 查询占用进程
            + usize::from(single_file) // MD5 / SHA-256
            + usize::from(single_exe) // 查询程序端口
            + usize::from(single_img) // 识别二维码
            + usize::from(ocr_enabled); // OCR 识别文字
        let h = 52.0 + rows.max(1) as f32 * 34.0;
        self.ball_tool_view = Some(BallToolView::Menu { paths, ocr_enabled, source });
        self.show_ball_tool_window(app, 215.0, h, false);
    }

    fn open_ball_text_menu(&mut self, app: &mut AppControl, text: String, source: BallMenuSource) {
        let total_chars = text.chars().count();
        let has_search = total_chars <= 200;
        let has_url_enc = total_chars <= 1000;
        let has_qr = total_chars <= 1000;
        let has_color = crate::clipboard::parse_color(&text).is_some();
        let has_ts = crate::clipboard::parse_timestamp_local(&text).is_some();
        let has_b64_dec = !has_color && !has_ts && text.len() <= 16_384
            && crate::clipboard::base64_decode_utf8(&text).is_some();
        let has_url_dec = crate::clipboard::url_decode(&text).is_some();
        #[cfg(all(windows, feature = "plugin-input"))]
        let show_translate = {
            let max_chars = crate::plugins::input::config::InputConfig::load()
                .translate
                .translate_max_chars
                .max(20);
            total_chars <= max_chars
        };
        #[cfg(not(all(windows, feature = "plugin-input")))]
        let show_translate = false;

        let rows = usize::from(has_search) * 2
            + usize::from(show_translate)
            + usize::from(has_color)
            + usize::from(has_ts)
            + usize::from(has_b64_dec)
            + usize::from(has_url_dec)
            + usize::from(has_url_enc)
            + usize::from(has_qr)
            + 2; // Base64 编码、字符统计
        let h = 52.0 + rows.max(1) as f32 * 34.0;
        self.ball_tool_view = Some(BallToolView::TextMenu { text, source, show_translate });
        self.show_ball_tool_window(app, 235.0, h, false);
    }

    fn open_http_server_window(&mut self, app: &mut AppControl, port: u16) {
        let Some(info) = crate::http_server::get(port) else {
            return;
        };
        let ips = crate::http_server::detect_all_ips();
        let primary_host = ips.first().map(String::as_str).unwrap_or("localhost");
        let qr_url = format!("http://{primary_host}:{port}/");
        let qr = crate::clipboard::qr_rgba(&qr_url, 200).and_then(|(w, h, rgba)| {
            let bmp = cpui::Bitmap::from_rgba(w, h, rgba.clone())?;
            Some((bmp, w, h, rgba))
        });
        let h = 340.0 + (ips.len() as f32 * 34.0).min(170.0);
        self.ball_tool_view = Some(BallToolView::HttpServer {
            port,
            root: info.display_root(),
            ips,
            qr,
        });
        self.show_ball_tool_window(app, 330.0, h, true);
    }

    fn ball_tool_window_ui(&mut self, ui: &mut Ui<'_>) {
        if !self.ball_tool_open {
            return;
        }
        // 仅下拉动作菜单在失焦时自动隐藏；HTTP 详情与结果窗口保持打开直到手动关闭或停止
        let auto_hide_on_blur = matches!(
            self.ball_tool_view,
            Some(BallToolView::Menu { .. } | BallToolView::TextMenu { .. })
        );
        if ui.window_focused() {
            self.ball_tool_was_focused = true;
        } else if auto_hide_on_blur
            && (self.ball_tool_was_focused
                || self.ball_tool_opened_at.elapsed() > Duration::from_millis(300))
        {
            ui.hide_window();
            self.ball_tool_open = false;
            return;
        }
        if ui.shortcut_pressed(Shortcut::new(Key::Escape)) {
            ui.hide_window();
            self.ball_tool_open = false;
            return;
        }

        if let Some((_, at)) = &self.ball_tool_notice {
            if at.elapsed() > Duration::from_secs(3) {
                self.ball_tool_notice = None;
            }
        }

        let dark = self.is_dark();
        let bg = if dark { Color::hex(0x1e222a) } else { Color::hex(0xffffff) };
        let card_bg = if dark { Color::hex(0x252a34) } else { Color::hex(0xf8fafc) };
        let border = if dark { Color::hex(0x333945) } else { Color::hex(0xe2e8f0) };
        let hover_bg = if dark { Color::hex(0x2a2f3a) } else { Color::hex(0xf1f5f9) };
        let accent = if dark { Color::hex(0x60a5fa) } else { Color::hex(0x2563eb) };
        let danger = Color::hex(0xef4444);

        enum Action {
            Close,
            RunHashes(PathBuf),
            RunLockers(PathBuf),
            RunPorts(PathBuf),
            #[cfg(all(windows, feature = "plugin-shot"))]
            RunQrDecode(PathBuf),
            #[cfg(all(windows, feature = "plugin-shot"))]
            RunOcr(PathBuf),
            StartHttp(PathBuf),
            StopHttp(u16),
            KillPid(u32, PathBuf),
            #[cfg(all(windows, feature = "plugin-input"))]
            RunTranslate(String),
            ShowColor(crate::clipboard::ColorValue),
            ShowTextResult { title: &'static str, text: String },
            ShowQr(String),
            Notice(String),
        }

        // 仅在鼠标真实移动时才切换悬停选中项，避免静止鼠标覆盖键盘上下键导航。
        let cur_pointer = ui.input().pointer;
        let pointer_moved = matches!(
            (self.ball_tool_last_pointer, cur_pointer),
            (Some(prev), Some(cur)) if (prev.0 - cur.0).abs() > 3.0 || (prev.1 - cur.1).abs() > 3.0
        );
        if cur_pointer.is_some() && (self.ball_tool_last_pointer.is_none() || pointer_moved) {
            self.ball_tool_last_pointer = cur_pointer;
        }
        let move_down = auto_hide_on_blur && ui.take_key(Key::Down);
        let move_up = auto_hide_on_blur && ui.take_key(Key::Up);
        let enter_pressed = auto_hide_on_blur && ui.take_key(Key::Enter);

        let mut action: Option<Action> = None;
        let cur_hover = self.ball_tool_hover;
        let mut next_hover: Option<usize> = cur_hover;
        let cur_notice = self.ball_tool_notice.as_ref().map(|(m, _)| m.clone());
        let Some(view) = self.ball_tool_view.as_ref() else {
            ui.hide_window();
            self.ball_tool_open = false;
            return;
        };

        ui.container(
            cpui::Style::column()
                .w_fill()
                .h_fill()
                .bg(bg)
                .border(1.0, border)
                .p(8)
                .gap(6),
        )
        .children(|ui| {
            match view {
                BallToolView::Menu { paths, ocr_enabled, source } => {
                    let first = paths.first().map(String::as_str).unwrap_or("");
                    let first_path = PathBuf::from(first);
                    let display_name = first_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| first.to_string());
                    let header = match source {
                        BallMenuSource::Drop => {
                            if paths.len() > 1 {
                                format!("已拖入 {} 项 · {}", paths.len(), display_name)
                            } else {
                                display_name
                            }
                        }
                        BallMenuSource::Selection => {
                            if paths.len() > 1 {
                                format!("已选 {} 项 · {}", paths.len(), display_name)
                            } else {
                                format!("选区 · {display_name}")
                            }
                        }
                        BallMenuSource::Clipboard => {
                            if paths.len() > 1 {
                                format!("剪贴板 {} 项 · {}", paths.len(), display_name)
                            } else {
                                format!("剪贴板 · {display_name}")
                            }
                        }
                    };
                    ui.row().w_fill().items_center().px(4).children(|ui| {
                        ui.text(&header).text_size(12.0).muted().line_clamp(1).w_fill();
                        if ui.button("").icon(IconName::Close).icon_only().small()
                            .tooltip("关闭 (Esc)").clicked()
                        {
                            action = Some(Action::Close);
                        }
                    });
                    ui.container(cpui::Style::row().w_fill().h(1.0).bg(border));

                    let is_single = paths.len() == 1;
                    let is_file = is_single && first_path.is_file();
                    let is_exe = is_file && crate::ball_tools::is_exe_path(&first_path);
                    #[cfg(all(windows, feature = "plugin-shot"))]
                    let is_img = is_file && crate::ball_tools::is_image_path(&first_path);
                    #[cfg(not(all(windows, feature = "plugin-shot")))]
                    let is_img = false;

                    #[cfg(all(windows, feature = "plugin-shot"))]
                    let shot_rows = usize::from(is_img) + usize::from(is_img && *ocr_enabled);
                    #[cfg(not(all(windows, feature = "plugin-shot")))]
                    let shot_rows = 0;
                    let total_rows = (usize::from(is_single) + usize::from(is_exe) + usize::from(is_file) + shot_rows + 2).max(1);
                    let mut active_idx = cur_hover.unwrap_or(0).min(total_rows - 1);
                    if move_down {
                        active_idx = (active_idx + 1) % total_rows;
                    }
                    if move_up {
                        active_idx = if active_idx == 0 { total_rows - 1 } else { active_idx - 1 };
                    }
                    next_hover = Some(active_idx);

                    let mut idx = 0usize;
                    let mut menu_row = |ui: &mut Ui<'_>, key_ch: char, ico: IconName, label: &str| -> bool {
                        let id = idx;
                        idx += 1;
                        let highlighted = active_idx == id;
                        let key_text = key_ch.to_string();
                        let (_, resp) = ui.container(
                            cpui::Style::row()
                                .w_fill()
                                .px(6)
                                .py(6)
                                .gap(7)
                                .items_center()
                                .rounded(4)
                                .when(highlighted, |s| s.bg(hover_bg)),
                        )
                        .children_with_response(|ui| {
                            ui.container(cpui::Style::row().w(Sizing::Fixed(12.0)).justify_center().items_center()).children(|ui| {
                                if !key_text.is_empty() {
                                    ui.text(&key_text).text_size(11.5).muted();
                                }
                            });
                            ui.icon(ico).size(14).text_color(accent);
                            ui.text(label).text_size(12.5).line_clamp(1);
                        });
                        if pointer_moved && resp.hovered() {
                            next_hover = Some(id);
                        }
                        resp.clicked()
                            || (enter_pressed && active_idx == id)
                            || ui.shortcut_pressed(Shortcut::new(key_ch))
                    };

                    if is_single && menu_row(ui, 'b', IconName::Info, "查询占用进程") {
                        action = Some(Action::RunLockers(first_path.clone()));
                    }
                    if is_exe && menu_row(ui, 'c', IconName::Terminal, "查询程序端口") {
                        action = Some(Action::RunPorts(first_path.clone()));
                    }
                    if is_file && menu_row(ui, 'd', IconName::FileCode, "计算 MD5 / SHA-256") {
                        action = Some(Action::RunHashes(first_path.clone()));
                    }
                    #[cfg(all(windows, feature = "plugin-shot"))]
                    if is_img && menu_row(ui, 'e', IconName::Camera, "识别二维码内容") {
                        action = Some(Action::RunQrDecode(first_path.clone()));
                    }
                    #[cfg(all(windows, feature = "plugin-shot"))]
                    if is_img && *ocr_enabled && menu_row(ui, 'f', IconName::FileText, "OCR 识别文字") {
                        action = Some(Action::RunOcr(first_path.clone()));
                    }
                    let _ = (is_img, ocr_enabled);
                    if menu_row(ui, 'g', IconName::ExternalLink, "开启 HTTP 静态服务") {
                        action = Some(Action::StartHttp(first_path.clone()));
                    }
                    if menu_row(ui, 'h', IconName::Copy, "复制完整路径") {
                        #[cfg(windows)]
                        win::set_clipboard_text(&paths.join("\n"));
                        action = Some(Action::Close);
                    }
                }
                BallToolView::TextMenu { text, source, show_translate } => {
                    let preview = crate::clipboard::preview_text(text);
                    let header = match source {
                        BallMenuSource::Drop => preview,
                        BallMenuSource::Selection => format!("选区 · {preview}"),
                        BallMenuSource::Clipboard => format!("剪贴板 · {preview}"),
                    };
                    ui.row().w_fill().items_center().px(4).children(|ui| {
                        ui.text(&header).text_size(12.0).muted().line_clamp(1).w_fill();
                        if ui.button("").icon(IconName::Close).icon_only().small()
                            .tooltip("关闭 (Esc)").clicked()
                        {
                            action = Some(Action::Close);
                        }
                    });
                    ui.container(cpui::Style::row().w_fill().h(1.0).bg(border));

                    let ts_val = crate::clipboard::parse_timestamp_local(text);
                    let color_val = crate::clipboard::parse_color(text);
                    let b64_dec = if ts_val.is_none() && color_val.is_none() && text.len() <= 16_384 {
                        crate::clipboard::base64_decode_utf8(text)
                    } else {
                        None
                    };
                    let url_dec = crate::clipboard::url_decode(text);
                    let total_chars = text.chars().count();
                    let non_ws = text.chars().filter(|c| !c.is_whitespace()).count();
                    let has_search = total_chars <= 200;
                    let has_url_enc = total_chars <= 1000;
                    let has_qr = total_chars <= 1000;

                    let total_rows = (usize::from(has_search) * 2
                        + usize::from(*show_translate)
                        + usize::from(color_val.is_some())
                        + usize::from(ts_val.is_some())
                        + usize::from(b64_dec.is_some())
                        + usize::from(url_dec.is_some())
                        + usize::from(has_url_enc)
                        + usize::from(has_qr)
                        + 2)
                        .max(1);
                    let mut active_idx = cur_hover.unwrap_or(0).min(total_rows - 1);
                    if move_down {
                        active_idx = (active_idx + 1) % total_rows;
                    }
                    if move_up {
                        active_idx = if active_idx == 0 { total_rows - 1 } else { active_idx - 1 };
                    }
                    next_hover = Some(active_idx);

                    let mut idx = 0usize;
                    let mut menu_row = |ui: &mut Ui<'_>, key_ch: Option<char>, ico: IconName, label: &str| -> bool {
                        let id = idx;
                        idx += 1;
                        let highlighted = active_idx == id;
                        let key_text = key_ch.map(|c| c.to_string()).unwrap_or_default();
                        let (_, resp) = ui.container(
                            cpui::Style::row()
                                .w_fill()
                                .px(6)
                                .py(6)
                                .gap(7)
                                .items_center()
                                .rounded(4)
                                .when(highlighted, |s| s.bg(hover_bg)),
                        )
                        .children_with_response(|ui| {
                            ui.container(cpui::Style::row().w(Sizing::Fixed(12.0)).justify_center().items_center()).children(|ui| {
                                if !key_text.is_empty() {
                                    ui.text(&key_text).text_size(11.5).muted();
                                }
                            });
                            ui.icon(ico).size(14).text_color(accent);
                            ui.text(label).text_size(12.5).line_clamp(1);
                        });
                        if pointer_moved && resp.hovered() {
                            next_hover = Some(id);
                        }
                        resp.clicked()
                            || (enter_pressed && active_idx == id)
                            || key_ch.is_some_and(|c| ui.shortcut_pressed(Shortcut::new(c)))
                    };

                    if has_search && menu_row(ui, Some('1'), IconName::Search, "百度搜索") {
                        #[cfg(windows)]
                        win::shell_open(&format!(
                            "https://www.baidu.com/s?wd={}",
                            crate::clipboard::url_encode(text.trim())
                        ));
                        action = Some(Action::Close);
                    }
                    if has_search && menu_row(ui, Some('2'), IconName::Search, "GitHub 搜索") {
                        #[cfg(windows)]
                        win::shell_open(&format!(
                            "https://github.com/search?q={}",
                            crate::clipboard::url_encode(text.trim())
                        ));
                        action = Some(Action::Close);
                    }
                    #[cfg(all(windows, feature = "plugin-input"))]
                    if *show_translate && menu_row(ui, Some('3'), IconName::ExternalLink, "翻译文本") {
                        action = Some(Action::RunTranslate(text.clone()));
                    }
                    let _ = show_translate;
                    if let Some(cv) = color_val {
                        if menu_row(ui, Some('4'), IconName::Info, &format!("颜色预览 · {}", cv.hex())) {
                            action = Some(Action::ShowColor(cv));
                        }
                    }
                    if let Some(ts) = ts_val {
                        if menu_row(ui, Some('5'), IconName::Info, &format!("时间戳 · {ts}")) {
                            #[cfg(windows)]
                            win::set_clipboard_text(&ts);
                            action = Some(Action::Notice(format!("已复制时间戳 {ts}")));
                        }
                    }
                    if let Some(dec) = b64_dec {
                        if menu_row(ui, Some('6'), IconName::FileCode, "Base64 解码") {
                            action = Some(Action::ShowTextResult { title: "Base64 解码", text: dec });
                        }
                    }
                    if menu_row(ui, Some('7'), IconName::FileCode, "Base64 编码") {
                        let enc = crate::clipboard::base64_encode(text.as_bytes());
                        action = Some(Action::ShowTextResult { title: "Base64 编码", text: enc });
                    }
                    if let Some(dec) = url_dec {
                        if menu_row(ui, Some('8'), IconName::FileCode, "URL 解码") {
                            action = Some(Action::ShowTextResult { title: "URL 解码", text: dec });
                        }
                    }
                    if has_url_enc && menu_row(ui, Some('9'), IconName::FileCode, "URL 编码") {
                        let enc = crate::clipboard::url_encode(text);
                        action = Some(Action::ShowTextResult { title: "URL 编码", text: enc });
                    }
                    if has_qr && menu_row(ui, Some('a'), IconName::Camera, "生成二维码") {
                        action = Some(Action::ShowQr(text.clone()));
                    }
                    let _ = menu_row(ui, None, IconName::FileText, &format!("字符 · {non_ws} / {total_chars}"));
                }
                BallToolView::TextResult { title, text } => {
                    ui.row().w_fill().items_center().children(|ui| {
                        ui.text(*title).text_size(12.5).w_fill();
                        if ui.button("").icon(IconName::Close).icon_only().small().clicked() {
                            action = Some(Action::Close);
                        }
                    });
                    ui.scroll().fill().children(|ui| {
                        ui.container(
                            cpui::Style::column().w_fill().bg(card_bg).border(1.0, border).rounded(4).p(8),
                        )
                        .children(|ui| {
                            let wrap_w = (ui.window_size().0 - 40.0).max(160.0);
                            let display = crate::clipboard::wrap_for_width(text, wrap_w, 12.0);
                            ui.text(&display).text_size(12.0).w_fill().selectable();
                        });
                    });
                    ui.row().w_fill().justify_end().children(|ui| {
                        if ui.button("复制结果").small().primary().clicked() {
                            #[cfg(windows)]
                            win::set_clipboard_text(text);
                            action = Some(Action::Notice("已复制结果".to_string()));
                        }
                    });
                }
                BallToolView::Color(color, bmp) => {
                    ui.row().w_fill().items_center().children(|ui| {
                        ui.text("颜色预览").text_size(12.5).w_fill();
                        if ui.button("").icon(IconName::Close).icon_only().small().clicked() {
                            action = Some(Action::Close);
                        }
                    });
                    ui.row().w_fill().justify_center().py(10).children(|ui| {
                        ui.image(bmp).w(100).h(100);
                    });
                    for (label, val) in [("HEX", color.hex()), ("RGB", color.rgb_str()), ("RGBA", color.rgba_str())] {
                        ui.row().w_fill().items_center().gap(6).children(|ui| {
                            ui.text(format!("{label}:")).text_size(12.0).muted().w(Sizing::Fixed(38.0));
                            ui.text(&val).text_size(12.0).w_fill().selectable();
                            if ui.button("复制").small().clicked() {
                                #[cfg(windows)]
                                win::set_clipboard_text(&val);
                                action = Some(Action::Notice(format!("已复制 {val}")));
                            }
                        });
                    }
                }
                BallToolView::Qr { bmp, w, h, rgba } => {
                    ui.row().w_fill().items_center().children(|ui| {
                        ui.text("二维码预览").text_size(12.5).w_fill();
                        if ui.button("").icon(IconName::Close).icon_only().small().clicked() {
                            action = Some(Action::Close);
                        }
                    });
                    let show_sz = (*w).min(240) as f32;
                    ui.row().w_fill().justify_center().py(6).children(|ui| {
                        ui.image(bmp).w(show_sz).h(show_sz);
                    });
                    ui.row().w_fill().justify_center().gap(8).children(|ui| {
                        if ui.button("复制图片").small().primary().clicked() {
                            #[cfg(windows)]
                            let ok = win::set_clipboard_rgba(*w, *h, rgba);
                            #[cfg(not(windows))]
                            let ok = false;
                            action = Some(Action::Notice(if ok {
                                "已复制二维码到剪贴板".to_string()
                            } else {
                                "复制失败".to_string()
                            }));
                        }
                        if ui.button("保存 PNG").small().clicked() {
                            match crate::clipboard::save_qr_png(*w, *h, rgba) {
                                Ok(path) => {
                                    let name = path.file_name()
                                        .map(|n| n.to_string_lossy().into_owned())
                                        .unwrap_or_else(|| path.to_string_lossy().into_owned());
                                    action = Some(Action::Notice(format!("已保存桌面: {name}")));
                                }
                                Err(e) => {
                                    action = Some(Action::Notice(format!("保存失败: {e}")));
                                }
                            }
                        }
                    });
                }
                #[cfg(all(windows, feature = "plugin-input"))]
                BallToolView::Translate { query, items, started_at } => {
                    ui.row().w_fill().items_center().children(|ui| {
                        ui.text("文本翻译").text_size(12.5).w_fill();
                        if ui.button("").icon(IconName::Close).icon_only().small().clicked() {
                            action = Some(Action::Close);
                        }
                    });
                    ui.container(
                        cpui::Style::column().w_fill().bg(card_bg).border(1.0, border).rounded(4).p(6),
                    )
                    .children(|ui| {
                        ui.text(query).text_size(11.5).muted().line_clamp(2).w_fill().selectable();
                    });
                    ui.scroll().fill().gap(4.0).children(|ui| {
                        if items.is_empty() {
                            let msg = if started_at.elapsed() > Duration::from_secs(6) {
                                "未收到翻译结果（请检查网络）"
                            } else {
                                "翻译中..."
                            };
                            ui.text(msg).text_size(12.0).muted();
                        } else {
                            for (provider, text) in items {
                                ui.container(
                                    cpui::Style::column().w_fill().bg(card_bg).border(1.0, border).rounded(5).p(7).gap(4),
                                )
                                .children(|ui| {
                                    ui.row().w_fill().items_center().children(|ui| {
                                        ui.text(provider).text_size(11.0).text_color(accent);
                                        ui.spacer();
                                        if ui.button("复制").small().clicked() {
                                            win::set_clipboard_text(text);
                                            action = Some(Action::Notice(format!("已复制 {provider} 译文")));
                                        }
                                    });
                                    ui.text(text).text_size(12.0).w_fill().selectable();
                                });
                            }
                        }
                    });
                }
                BallToolView::Hashes { name, md5, sha256 } => {
                    ui.row().w_fill().items_center().children(|ui| {
                        ui.text(format!("哈希校验 · {name}")).text_size(12.5).line_clamp(1).w_fill();
                        if ui.button("").icon(IconName::Close).icon_only().small().clicked() {
                            action = Some(Action::Close);
                        }
                    });
                    for (label, state) in [("MD5", md5), ("SHA-256", sha256)] {
                        ui.container(
                            cpui::Style::column().w_fill().bg(card_bg).border(1.0, border).rounded(5).p(8).gap(4),
                        )
                        .children(|ui| {
                            ui.row().w_fill().items_center().children(|ui| {
                                ui.text(label).text_size(11.5).muted();
                                ui.spacer();
                                if let Some(Ok(val)) = state {
                                    if ui.button("复制").small().clicked() {
                                        #[cfg(windows)]
                                        win::set_clipboard_text(val);
                                        action = Some(Action::Notice(format!("已复制 {label}")));
                                    }
                                }
                            });
                            match state {
                                None => { ui.text("计算中...").text_size(12.0).muted(); }
                                Some(Ok(val)) => {
                                    let wrap_w = (ui.window_size().0 - 38.0).max(160.0);
                                    let display = crate::clipboard::wrap_for_width(val, wrap_w, 12.0);
                                    ui.text(&display).text_size(12.0).w_fill().selectable();
                                }
                                Some(Err(e)) => { ui.text(e).text_size(11.5).text_color(danger); }
                            }
                        });
                    }
                }
                BallToolView::Lockers { name, path, result } => {
                    ui.row().w_fill().items_center().gap(4).children(|ui| {
                        ui.text(format!("占用进程 · {name}")).text_size(12.5).line_clamp(1).w_fill();
                        if ui.button("").icon(IconName::Refresh).icon_only().small()
                            .tooltip("重新查询").clicked()
                        {
                            action = Some(Action::RunLockers(path.clone()));
                        }
                        if ui.button("").icon(IconName::Close).icon_only().small().clicked() {
                            action = Some(Action::Close);
                        }
                    });
                    ui.scroll().fill().gap(4.0).children(|ui| match result {
                        Ok(list) if list.is_empty() => {
                            ui.text("当前未检测到占用该文件/目录的进程").text_size(12.0).muted();
                        }
                        Ok(list) => {
                            for item in list {
                                ui.container(
                                    cpui::Style::column().w_fill().bg(card_bg).border(1.0, border).rounded(4).px(8).py(6).gap(3),
                                )
                                .children(|ui| {
                                    ui.row().w_fill().items_center().gap(6).children(|ui| {
                                        ui.text(&item.name).text_size(12.5).line_clamp(1).w_fill();
                                        ui.text(format!("PID {}", item.pid)).text_size(11.0).muted();
                                        if let Some(exe) = &item.exe_path {
                                            if ui.button("").icon(IconName::FolderOpen).icon_only().small()
                                                .tooltip("打开所在位置").clicked()
                                            {
                                                #[cfg(windows)]
                                                win::open_location(exe);
                                            }
                                        }
                                        if ui.button("结束").small().danger().clicked() {
                                            action = Some(Action::KillPid(item.pid, path.clone()));
                                        }
                                    });
                                    if let Some(exe) = &item.exe_path {
                                        let dir = std::path::Path::new(exe)
                                            .parent()
                                            .map(|p| p.to_string_lossy().into_owned())
                                            .unwrap_or_else(|| exe.clone());
                                        ui.text(&dir).text_size(11.0).muted().line_clamp(1);
                                    }
                                });
                            }
                        }
                        Err(e) => { ui.text(e).text_size(12.0).text_color(danger); }
                    });
                }
                BallToolView::Ports { name, path, result } => {
                    ui.row().w_fill().items_center().gap(4).children(|ui| {
                        ui.text(format!("程序端口 · {name}")).text_size(12.5).line_clamp(1).w_fill();
                        if ui.button("").icon(IconName::Refresh).icon_only().small()
                            .tooltip("重新查询").clicked()
                        {
                            action = Some(Action::RunPorts(path.clone()));
                        }
                        if ui.button("").icon(IconName::Close).icon_only().small().clicked() {
                            action = Some(Action::Close);
                        }
                    });
                    ui.scroll().fill().gap(3.0).children(|ui| match result {
                        Ok(list) if list.is_empty() => {
                            ui.text("未检测到该程序正在运行或占用端口").text_size(12.0).muted();
                        }
                        Ok(list) => {
                            for item in list {
                                let line = format!("{}  {}  [{}]  PID {}", item.proto, item.local, item.state, item.pid);
                                ui.container(
                                    cpui::Style::row().w_fill().bg(card_bg).border(1.0, border).rounded(4).px(8).py(5).items_center().gap(6),
                                )
                                .children(|ui| {
                                    ui.text(&line).text_size(12.0).w_fill();
                                    if ui.button("").icon(IconName::Copy).icon_only().small()
                                        .tooltip("复制").clicked()
                                    {
                                        #[cfg(windows)]
                                        win::set_clipboard_text(&item.local);
                                        action = Some(Action::Notice(format!("已复制 {}", item.local)));
                                    }
                                });
                            }
                        }
                        Err(e) => { ui.text(e).text_size(12.0).text_color(danger); }
                    });
                }
                #[cfg(all(windows, feature = "plugin-shot"))]
                BallToolView::QrDecode { name, result } => {
                    ui.row().w_fill().items_center().children(|ui| {
                        ui.text(format!("二维码识别 · {name}")).text_size(12.5).line_clamp(1).w_fill();
                        if ui.button("").icon(IconName::Close).icon_only().small().clicked() {
                            action = Some(Action::Close);
                        }
                    });
                    ui.scroll().fill().gap(4.0).children(|ui| match result {
                        Ok(list) if list.is_empty() => {
                            ui.text("未在图片中识别到二维码").text_size(12.0).muted();
                        }
                        Ok(list) => {
                            for text in list {
                                ui.container(
                                    cpui::Style::column().w_fill().bg(card_bg).border(1.0, border).rounded(4).p(8).gap(4),
                                )
                                .children(|ui| {
                                    let wrap_w = (ui.window_size().0 - 48.0).max(160.0);
                                    let display = crate::clipboard::wrap_for_width(text, wrap_w, 12.0);
                                    ui.text(&display).text_size(12.0).w_fill().selectable();
                                    ui.row().w_fill().justify_end().gap(6).children(|ui| {
                                        let trimmed = text.trim();
                                        let lower = trimmed.to_ascii_lowercase();
                                        if lower.starts_with("http://") || lower.starts_with("https://") {
                                            if ui.button("打开").small().clicked() {
                                                win::shell_open(trimmed);
                                            }
                                        }
                                        if ui.button("复制").small().primary().clicked() {
                                            win::set_clipboard_text(text);
                                            action = Some(Action::Notice("已复制二维码内容".to_string()));
                                        }
                                    });
                                });
                            }
                        }
                        Err(e) => { ui.text(e).text_size(12.0).text_color(danger); }
                    });
                }
                BallToolView::HttpServer { port, root, ips, qr } => {
                    ui.row().w_fill().items_center().children(|ui| {
                        ui.text(format!("HTTP 静态服务 · 端口 {port}")).text_size(12.5).w_fill();
                        if ui.button("").icon(IconName::Close).icon_only().small().clicked() {
                            action = Some(Action::Close);
                        }
                    });
                    ui.row().w_fill().items_center().gap(4).children(|ui| {
                        ui.text(root).text_size(11.0).muted().line_clamp(1).w_fill();
                        if ui.button("").icon(IconName::FolderOpen).icon_only().small()
                            .tooltip("在资源管理器中打开目录").clicked()
                        {
                            #[cfg(windows)]
                            win::shell_open(root);
                        }
                    });
                    if let Some((bmp, w, h, rgba)) = qr {
                        let show_sz = (*w).min(190) as f32;
                        ui.row().w_fill().justify_center().py(2).children(|ui| {
                            ui.image(bmp).w(show_sz).h(show_sz);
                        });
                        ui.row().w_fill().justify_center().children(|ui| {
                            if ui.button("复制二维码").small().clicked() {
                                #[cfg(windows)]
                                let ok = win::set_clipboard_rgba(*w, *h, rgba);
                                #[cfg(not(windows))]
                                let ok = false;
                                action = Some(Action::Notice(if ok {
                                    "已复制二维码到剪贴板".to_string()
                                } else {
                                    "复制失败".to_string()
                                }));
                            }
                        });
                    }
                    ui.scroll().fill().gap(3.0).children(|ui| {
                        for ip in ips {
                            let url = format!("http://{ip}:{port}/");
                            ui.container(
                                cpui::Style::row().w_fill().bg(card_bg).border(1.0, border).rounded(4).px(6).py(4).items_center().gap(4),
                            )
                            .children(|ui| {
                                ui.text(&url).text_size(12.0).w_fill().line_clamp(1);
                                if ui.button("").icon(IconName::Copy).icon_only().small()
                                    .tooltip("复制链接").clicked()
                                {
                                    #[cfg(windows)]
                                    win::set_clipboard_text(&url);
                                    action = Some(Action::Notice(format!("已复制 {url}")));
                                }
                                if ui.button("").icon(IconName::ExternalLink).icon_only().small()
                                    .tooltip("在浏览器中打开").clicked()
                                {
                                    #[cfg(windows)]
                                    win::shell_open(&url);
                                }
                            });
                        }
                    });
                    ui.row().w_fill().children(|ui| {
                        if ui.button("停止服务").small().danger().w_fill().clicked() {
                            action = Some(Action::StopHttp(*port));
                        }
                    });
                }
            }

            if let Some(msg) = &cur_notice {
                ui.text(msg).text_size(11.0).text_color(accent);
            }
        });
        self.ball_tool_hover = next_hover;

        if let Some(act) = action {
            match act {
                Action::Close => {
                    ui.hide_window();
                    self.ball_tool_open = false;
                }
                Action::Notice(msg) => {
                    let was_none = self.ball_tool_notice.is_none();
                    self.ball_tool_notice = Some((msg, Instant::now()));
                    #[cfg(windows)]
                    if was_none && matches!(self.ball_tool_view, Some(BallToolView::TextMenu { .. })) {
                        let (w, h) = ui.window_size();
                        let (x, y, nh) = Self::clamp_tool_pos(w, h + 22.0, false);
                        let _ = win::show_quick_window(BALL_TOOL_TITLE, x, y, w, nh);
                    }
                }
                #[cfg(all(windows, feature = "plugin-input"))]
                Action::RunTranslate(text) => {
                    let cfg = crate::plugins::input::config::InputConfig::load();
                    let max_chars = cfg.translate.translate_max_chars.max(20);
                    let clipped: String = text.trim().chars().take(max_chars).collect();
                    let keys = cfg.translate.to_keys();
                    let (tx, rx) = std::sync::mpsc::channel();
                    self.ball_translate_rx = Some(rx);
                    self.ball_tool_view = Some(BallToolView::Translate {
                        query: clipped.clone(),
                        items: Vec::new(),
                        started_at: Instant::now(),
                    });
                    self.ball_tool_notice = None;
                    let (x, y, h) = Self::clamp_tool_pos(460.0, 520.0, true);
                    win::show_quick_window(BALL_TOOL_TITLE, x, y, 460.0, h);
                    crate::plugins::input::tools::translate_concurrent(clipped, keys, move |hit| {
                        let _ = tx.send((hit.provider, hit.text));
                        win::wake_app();
                    });
                }
                Action::ShowColor(cv) => {
                    let (w, h, rgba) = cv.swatch_rgba(100, 12.0);
                    if let Some(bmp) = cpui::Bitmap::from_rgba(w, h, rgba) {
                        self.ball_tool_view = Some(BallToolView::Color(cv, bmp));
                        self.ball_tool_notice = None;
                        let (x, y, h) = Self::clamp_tool_pos(300.0, 276.0, true);
                        #[cfg(windows)]
                        win::show_quick_window(BALL_TOOL_TITLE, x, y, 300.0, h);
                    }
                }
                Action::ShowTextResult { title, text } => {
                    self.ball_tool_view = Some(BallToolView::TextResult { title, text });
                    self.ball_tool_notice = None;
                    let (x, y, h) = Self::clamp_tool_pos(380.0, 260.0, true);
                    #[cfg(windows)]
                    win::show_quick_window(BALL_TOOL_TITLE, x, y, 380.0, h);
                }
                Action::ShowQr(text) => {
                    if let Some((w, h, rgba)) = crate::clipboard::qr_rgba(&text, 240) {
                        if let Some(bmp) = cpui::Bitmap::from_rgba(w, h, rgba.clone()) {
                            self.ball_tool_view = Some(BallToolView::Qr { bmp, w, h, rgba });
                            self.ball_tool_notice = None;
                            let (x, y, h) = Self::clamp_tool_pos(300.0, 340.0, true);
                            #[cfg(windows)]
                            win::show_quick_window(BALL_TOOL_TITLE, x, y, 300.0, h);
                        }
                    } else {
                        self.ball_tool_notice = Some(("内容过长，无法生成二维码".to_string(), Instant::now()));
                    }
                }
                Action::RunHashes(path) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let (tx, rx) = std::sync::mpsc::channel();
                    self.ball_hash_rx = Some(rx);
                    self.ball_tool_view = Some(BallToolView::Hashes { name, md5: None, sha256: None });
                    let waker = self.waker.clone();
                    let (x, y, h) = Self::clamp_tool_pos(380.0, 232.0, true);
                    #[cfg(windows)]
                    win::show_quick_window(BALL_TOOL_TITLE, x, y, 380.0, h);
                    std::thread::spawn(move || {
                        let md5 = crate::ball_tools::md5_file(&path);
                        #[cfg(windows)]
                        let sha256 = win::file_sha256(&path);
                        #[cfg(not(windows))]
                        let sha256 = Err("不支持的平台".to_string());
                        let _ = tx.send((md5, sha256));
                        if let Some(w) = waker {
                            w.wake();
                        }
                    });
                }
                Action::RunLockers(path) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let result = crate::ball_tools::file_lockers(&path);
                    self.ball_tool_view = Some(BallToolView::Lockers { name, path, result });
                    let (x, y, h) = Self::clamp_tool_pos(400.0, 280.0, true);
                    #[cfg(windows)]
                    win::show_quick_window(BALL_TOOL_TITLE, x, y, 400.0, h);
                }
                Action::KillPid(pid, path) => {
                    let ok = crate::ball_tools::kill_pid(pid);
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let result = crate::ball_tools::file_lockers(&path);
                    self.ball_tool_view = Some(BallToolView::Lockers { name, path, result });
                    self.ball_tool_notice = Some((
                        if ok { format!("已结束 PID {pid}") } else { format!("结束 PID {pid} 失败（可能需要管理员权限）") },
                        Instant::now(),
                    ));
                }
                Action::RunPorts(path) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let result = crate::ball_tools::exe_ports(&path);
                    self.ball_tool_view = Some(BallToolView::Ports { name, path, result });
                    let (x, y, h) = Self::clamp_tool_pos(380.0, 260.0, true);
                    #[cfg(windows)]
                    win::show_quick_window(BALL_TOOL_TITLE, x, y, 380.0, h);
                }
                #[cfg(all(windows, feature = "plugin-shot"))]
                Action::RunQrDecode(path) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let result = crate::ball_tools::decode_qr_file(&path);
                    self.ball_tool_view = Some(BallToolView::QrDecode { name, result });
                    let (x, y, h) = Self::clamp_tool_pos(360.0, 320.0, true);
                    win::show_quick_window(BALL_TOOL_TITLE, x, y, 360.0, h);
                }
                #[cfg(all(windows, feature = "plugin-shot"))]
                Action::RunOcr(path) => {
                    let cfg = crate::plugins::shot::config::ShotConfig::load();
                    if !cfg.ocr_enabled() {
                        self.ball_tool_notice = Some(("请先在设置 → 截图中配置百度 OCR 凭据".to_string(), Instant::now()));
                    } else {
                        match crate::ball_tools::load_image_bgra(&path) {
                            Ok((pixels, w, h)) => {
                                let ak = cfg.ocr_api_key_bd.trim().to_string();
                                let sk = cfg.ocr_secret_key_bd.trim().to_string();
                                ui.hide_window();
                                self.ball_tool_open = false;
                                crate::plugins::ocr::start(ak, sk, pixels, w, h);
                            }
                            Err(e) => {
                                self.ball_tool_notice = Some((e, Instant::now()));
                            }
                        }
                    }
                }
                Action::StartHttp(path) => match crate::http_server::start(&path) {
                    Ok(outcome) => {
                        let (info, already) = match outcome {
                            crate::http_server::StartOutcome::Started(i) => (i, false),
                            crate::http_server::StartOutcome::AlreadyRunning(i) => (i, true),
                        };
                        let ips = crate::http_server::detect_all_ips();
                        let primary_host = ips.first().map(String::as_str).unwrap_or("localhost");
                        let qr_url = format!("http://{primary_host}:{}/", info.port);
                        let qr = crate::clipboard::qr_rgba(&qr_url, 200).and_then(|(w, h, rgba)| {
                            let bmp = cpui::Bitmap::from_rgba(w, h, rgba.clone())?;
                            Some((bmp, w, h, rgba))
                        });
                        let raw_h = 340.0 + (ips.len() as f32 * 34.0).min(170.0) + if already { 20.0 } else { 0.0 };
                        let (x, y, h) = Self::clamp_tool_pos(330.0, raw_h, true);
                        self.ball_tool_view = Some(BallToolView::HttpServer {
                            port: info.port,
                            root: info.display_root(),
                            ips,
                            qr,
                        });
                        self.ball_tool_notice = if already {
                            Some((format!("该目录已在端口 {} 启动", info.port), Instant::now()))
                        } else {
                            None
                        };
                        #[cfg(windows)]
                        win::show_quick_window(BALL_TOOL_TITLE, x, y, 330.0, h);
                    }
                    Err(e) => {
                        self.ball_tool_notice = Some((e, Instant::now()));
                    }
                },
                Action::StopHttp(port) => {
                    crate::http_server::stop(port);
                    ui.hide_window();
                    self.ball_tool_open = false;
                }
            }
        }
    }



}

impl App for FilesApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if ui.window() == quick_window() {
            self.quick_window_ui(ui);
            return;
        }
        if ui.window() == clipboard_window() {
            self.clipboard_window_ui(ui);
            return;
        }
        if ui.window() == ball_tool_window() {
            self.ball_tool_window_ui(ui);
            return;
        }
        #[cfg(all(windows, feature = "plugin-shot"))]
        if ui.window() == crate::plugins::ocr::ocr_window() {
            self.ocr_ui.render(ui);
            return;
        }
        #[cfg(all(windows, feature = "plugin-input"))]
        if ui.window() == crate::plugins::input::panel::panel_window() {
            self.input_panel.ui(ui);
            return;
        }
        // 位置与尺寸记忆：每帧记，关闭时 persist() 落盘。最小化时尺寸可能为 0，忽略。
        if let Some(pos) = ui.window_position() {
            self.settings.window_pos = Some(pos);
        }
        let (win_w, win_h) = ui.window_size();
        if win_w.is_finite() && win_h.is_finite() && win_w > 0.0 && win_h > 0.0 {
            self.settings.window_size = Some((win_w, win_h));
        }

        // Ctrl+C / Ctrl+Shift+C：和资源管理器一致（Ctrl+C 复制文件本身，Ctrl+Shift+C 复制路径）。
        // 用 Shortcut 检测；多选由 table.selection() 维护。
        if ui.shortcut_pressed(Shortcut::command('c')) {
            if self.staging_active {
                self.queue_staging_action(MenuAction::CopyFiles);
            } else {
                let i = self.active_folder;
                self.queue_action(i, MenuAction::CopyFiles, String::new());
            }
        }
        if ui.shortcut_pressed(Shortcut::command('c').shift()) {
            if self.staging_active {
                self.queue_staging_action(MenuAction::CopyPath);
            } else {
                let i = self.active_folder;
                self.queue_action(i, MenuAction::CopyPath, String::new());
            }
        }
        if ui.shortcut_pressed(Shortcut::command('x')) {
            if self.staging_active {
                self.queue_staging_action(MenuAction::CutFiles);
            } else {
                let i = self.active_folder;
                self.queue_action(i, MenuAction::CutFiles, String::new());
            }
        }
        if ui.shortcut_pressed(Shortcut::command('a')) {
            if self.staging_active {
                self.staging_sel.clear();
                for idx in 0..self.staging_entries.len() {
                    self.staging_sel.insert(idx);
                }
            } else {
                let i = self.active_folder;
                let len = self.lists.get(i).map(|l| l.len()).unwrap_or(0);
                if let Some(sel) = self.selections.get_mut(i) {
                    sel.clear();
                    for idx in 0..len {
                        sel.insert(idx);
                    }
                }
            }
        }
        if ui.shortcut_pressed(Shortcut::command('v')) {
            let i = self.active_folder;
            self.queue_action(i, MenuAction::Paste, String::new());
        }
        if ui.shortcut_pressed(Shortcut::new(cpui::Key::F5)) {
            self.rebuild_lists();
        }
        if ui.shortcut_pressed(Shortcut::new(cpui::Key::F2)) {
            let i = self.active_folder;
            let first = self.selections.get(i).and_then(|s| s.iter().next().copied());
            if let Some(idx) = first {
                self.rename_folder = Some(i);
                self.rename_index = Some(idx);
                self.rename_text = self.lists.get(i).and_then(|l| l.get(idx))
                    .map(|e| e.name.clone()).unwrap_or_default();
                self.pending_open_rename = true;
            }
        }
        if ui.shortcut_pressed(Shortcut::new(cpui::Key::Delete).shift()) {
            if self.staging_active {
                self.queue_staging_action(MenuAction::RemoveFromStaging);
            } else {
                let i = self.active_folder;
                self.queue_action(i, MenuAction::DeletePermanently, String::new());
            }
        } else if ui.shortcut_pressed(Shortcut::new(cpui::Key::Delete)) {
            if self.staging_active {
                self.queue_staging_action(MenuAction::RemoveFromStaging);
            } else {
                let i = self.active_folder;
                self.queue_action(i, MenuAction::Recycle, String::new());
            }
        }

        let dark = self.is_dark();
        let sz = self.cfg.font_size_px();
        let theme = base_theme(sz, dark);
        ui.set_themes(base_theme(sz, false), base_theme(sz, true));
        ui.set_appearance(if dark { Appearance::Dark } else { Appearance::Light });
        ui.set_theme(theme.clone());
        ui.with_theme(theme, |ui| {
            self.panel(ui);
        });

        // UI 外执行动作（复制文件/删除/重命名/自定义菜单）。
        self.run_actions();
        if let Some(text) = self.pending_text.take() {
            ui.copy_text(text);
            self.set_status("已复制路径到剪贴板");
        }

        // 同步当前选中文件，供窗口子类的 OLE 拖出使用。
        #[cfg(windows)]
        {
            let drag_paths = if self.staging_active {
                self.staging_selected_paths()
            } else {
                self.selected_paths(self.active_folder)
            };
            win::set_drag_files(drag_paths);
        }

        // 定时兜底刷新（3s），与 FS 监听一起工作。
        if self.cfg.auto_refresh && self.last_refresh.elapsed() >= Duration::from_secs(3) {
            for i in 0..self.lists.len() { self.refresh_one(i); }
            self.rebuild_staging();
        }
    }

    fn update(&mut self, app: &mut AppControl<'_>) {
        if !self.opened {
            self.opened = true;
            log::info(if self.settings.show_on_startup { "打开主窗口" } else { "静默启动，主窗口隐藏" });
            let visible = self.settings.show_on_startup;
            app.open_window(main_window(), self.window_options().visible(visible));
            self.settings.window_visible = visible;
            self.plugins = crate::plugins::start_all();
            #[cfg(windows)]
            {
                let labels: Vec<String> = self.plugins.iter().map(|p| p.label.clone()).collect();
                win::set_plugin_menu_items(labels);
            }
        }
        if self.waker.is_none() {
            let waker = app.waker();
            #[cfg(windows)]
            {
                let wake: std::sync::Arc<dyn Fn() + Send + Sync> =
                    std::sync::Arc::new({ let w = waker.clone(); move || w.wake() });
                win::set_waker(wake);
                if let Some(native) = &self.native {
                    // 目录线程后面也会 wake，走同一个 waker。
                    let _ = native;
                }
            }
            let waker_bg = waker.clone();
            let vis_bg = self.sys_visible.clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(2));
                if vis_bg.load(std::sync::atomic::Ordering::Relaxed) {
                    waker_bg.wake();
                }
            });
            self.waker = Some(waker);
        }
        #[allow(unused_mut)]
        let mut just_shown = false;
        #[cfg(windows)]
        {
            let mut events = Vec::new();
            if let Some(native) = &self.native {
                while let Ok(ev) = native.events.try_recv() { events.push(ev); }
                while let Ok(text) = native.clipboard_rx.try_recv() {
                    self.clipboard.record(text, self.settings.clipboard_max_count);
                }
            }
            if let Some(watcher) = &self.dir_watcher {
                while let Ok(ev) = watcher.rx.try_recv() { events.push(ev); }
            }
            for ev in events {
                match ev {
                    NativeEvent::Toggle | NativeEvent::BallLeftClick => {
                        let vis = self.settings.window_visible;
                        log::info(format!("触发切换窗口：当前可见={vis}"));
                        if vis {
                            app.hide_window(main_window());
                            self.settings.window_visible = false;
                            self.persist();
                            trim_memory();
                        } else {
                            win::suppress_next_activate();
                            app.show_window(main_window());
                            app.focus_window(main_window());
                            self.settings.window_visible = true;
                            just_shown = true;
                            self.persist();
                        }
                    }
                    NativeEvent::ToggleQuickWindow => {
                        self.toggle_quick_window(app, None);
                    }
                    NativeEvent::ToggleClipboardWindow => {
                        self.toggle_clipboard_window(app);
                    }
                    NativeEvent::BallRightClick(cx, cy) => {
                        self.toggle_quick_window(app, Some((cx, cy)));
                    }
                    NativeEvent::BallMoved(x, y) => {
                        self.settings.ball_pos = Some((x, y));
                        self.persist();
                    }
                    NativeEvent::BallDrop(paths) => {
                        self.open_ball_drop_menu(app, paths, BallMenuSource::Drop);
                    }
                    NativeEvent::BallDropText(text) => {
                        self.open_ball_text_menu(app, text, BallMenuSource::Drop);
                    }
                    NativeEvent::Selection(payload) => match payload {
                        win::SelectionPayload::SelfWindow => {
                            let paths = if self.staging_active {
                                self.staging_selected_paths()
                            } else {
                                self.selected_paths(self.active_folder)
                            };
                            if !paths.is_empty() {
                                self.open_ball_drop_menu(app, paths, BallMenuSource::Selection);
                            } else if let Some(fallback) = win::read_clipboard_payload() {
                                match fallback {
                                    win::SelectionPayload::Files { paths, from_clipboard } => {
                                        self.open_ball_drop_menu(
                                            app,
                                            paths,
                                            if from_clipboard { BallMenuSource::Clipboard } else { BallMenuSource::Selection },
                                        );
                                    }
                                    win::SelectionPayload::Text { text, from_clipboard } => {
                                        self.open_ball_text_menu(
                                            app,
                                            text,
                                            if from_clipboard { BallMenuSource::Clipboard } else { BallMenuSource::Selection },
                                        );
                                    }
                                    win::SelectionPayload::SelfWindow => {}
                                }
                            }
                        }
                        win::SelectionPayload::Files { paths, from_clipboard } => {
                            self.open_ball_drop_menu(
                                app,
                                paths,
                                if from_clipboard { BallMenuSource::Clipboard } else { BallMenuSource::Selection },
                            );
                        }
                        win::SelectionPayload::Text { text, from_clipboard } => {
                            self.open_ball_text_menu(
                                app,
                                text,
                                if from_clipboard { BallMenuSource::Clipboard } else { BallMenuSource::Selection },
                            );
                        }
                    },
                    NativeEvent::Relaunch => {
                        // 恢复到上次显示状态：隐藏则显示，已显示则前移；relaunch=show 时强制显示。
                        if !app.is_window_visible(main_window()) {
                            app.show_window(main_window());
                            app.focus_window(main_window());
                            self.settings.window_visible = true;
                            just_shown = true;
                        } else {
                            app.focus_window(main_window());
                        }
                        if self.cfg.relaunch == "show" {
                            self.settings.window_visible = true;
                        }
                        self.persist();
                    }
                    NativeEvent::DirChanged => {
                        for i in 0..self.lists.len() { self.refresh_one(i); }
                        app.waker().wake();
                    }
                    NativeEvent::Tray(click) => match click {
                        TrayClick::Double | TrayClick::Toggle => {
                            if self.settings.window_visible {
                                app.hide_window(main_window());
                                self.settings.window_visible = false;
                                self.persist();
                                trim_memory();
                            } else {
                                app.show_window(main_window());
                                app.focus_window(main_window());
                                self.settings.window_visible = true;
                                just_shown = true;
                                self.persist();
                            }
                        }
                        TrayClick::ToggleBall => {
                            self.settings.ball_enabled = !self.settings.ball_enabled;
                            self.persist();
                            self.sync_ball();
                        }
                        TrayClick::ToggleBallPinned => {
                            self.settings.ball_pinned = !self.settings.ball_pinned;
                            #[cfg(windows)]
                            if let Some(p) = win::floating_ball_pos() {
                                self.settings.ball_pos = Some(p);
                            }
                            self.persist();
                            #[cfg(windows)]
                            win::set_ball_pinned(self.settings.ball_pinned);
                            self.set_status(if self.settings.ball_pinned {
                                "已固定悬浮球位置，仅可点击"
                            } else {
                                "已取消固定悬浮球，可拖动"
                            });
                        }
                        TrayClick::ToggleAutoStart => {
                            #[cfg(windows)]
                            {
                                let target = !win::is_auto_start_enabled();
                                let ok = win::set_auto_start(target);
                                self.auto_start = win::is_auto_start_enabled();
                                self.set_status(if !ok {
                                    "开机自启设置失败"
                                } else if self.auto_start {
                                    "已开启开机自启"
                                } else {
                                    "已关闭开机自启"
                                });
                            }
                        }
                        TrayClick::Settings => {
                            self.show_settings = true;
                            #[cfg(windows)]
                            {
                                self.auto_start = win::is_auto_start_enabled();
                            }
                            if !app.is_window_visible(main_window()) {
                                app.show_window(main_window());
                                self.settings.window_visible = true;
                                just_shown = true;
                            }
                            app.focus_window(main_window());
                        }
                        TrayClick::Refresh => self.rebuild_lists(),
                        TrayClick::OpenProgramDir => {
                            #[cfg(windows)]
                            {
                                let ok = win::open_program_dir();
                                self.set_status(if ok { "已打开程序所在目录" } else { "打开程序所在目录失败" });
                            }
                        }
                        TrayClick::TurnOffScreen => {
                            #[cfg(windows)]
                            win::turn_off_screen(false);
                        }
                        TrayClick::TurnOffScreenAndLock => {
                            #[cfg(windows)]
                            win::turn_off_screen(true);
                        }
                        TrayClick::CheckUpdate => {
                            if !app.is_window_visible(main_window()) {
                                app.show_window(main_window());
                                self.settings.window_visible = true;
                                just_shown = true;
                                self.persist();
                            }
                            app.focus_window(main_window());
                            self.start_check_update();
                        }
                        TrayClick::Plugin(idx) => {
                            if let Some(p) = self.plugins.get(idx) {
                                (p.toggle)();
                            }
                        }
                        TrayClick::PluginSettings => {
                            crate::settings_ui::open_settings_window();
                        }
                        TrayClick::HttpServer(port) => {
                            self.open_http_server_window(app, port);
                        }
                        TrayClick::StopAllHttpServers => {
                            let n = crate::http_server::stop_all();
                            self.set_status(format!("已停止 {n} 个 HTTP 服务"));
                        }
                        TrayClick::Quit => {
                            crate::settings_ui::close_settings_window();
                            crate::http_server::stop_all();
                            for p in self.plugins.drain(..) {
                                (p.stop)();
                            }
                            #[cfg(windows)]
                            if let Some(p) = win::floating_ball_pos() {
                                self.settings.ball_pos = Some(p);
                            }
                            self.persist();
                            self.clipboard.flush_now();
                            app.quit();
                            return;
                        }
                    },
                }
            }
        }

        if self.pending_quit {
            self.pending_quit = false;
            crate::http_server::stop_all();
            for p in self.plugins.drain(..) {
                (p.stop)();
            }
            #[cfg(windows)]
            if let Some(p) = win::floating_ball_pos() {
                self.settings.ball_pos = Some(p);
            }
            self.persist();
            self.clipboard.flush_now();
            app.quit();
            return;
        }
        self.poll_update_events();
        self.poll_paste_events();
        if let Some(staging) = self.pending_apply_update.take() {
            match crate::updater::launch_apply_and_restart(&staging) {
                Ok(()) => {
                    crate::http_server::stop_all();
                    for p in self.plugins.drain(..) {
                        (p.stop)();
                    }
                    self.persist();
                    self.clipboard.flush_now();
                    app.quit();
                    return;
                }
                Err(err) => {
                    self.update_stage = Some(UpdateStage::Error(err));
                }
            }
        }

        // 在处理完显示/隐藏事件之后再同步可见状态与系统采样，避免 show_window 当帧
        // `is_window_visible` 仍为 false 导致 `sys_visible` 保持 false、2 秒定时唤醒停摆。
        let is_vis = app.is_window_visible(main_window()) || just_shown;
        self.sys_visible.store(is_vis, std::sync::atomic::Ordering::Relaxed);
        if is_vis {
            #[cfg(windows)]
            {
                self.sys_stats = win::shared_sys_stats();
            }
        }

        self.clipboard.flush_if_due();

        if self.pending_toggle_clipboard {
            self.pending_toggle_clipboard = false;
            self.toggle_clipboard_window(app);
        }

        // 原生层：托盘 + 全局热键在第一次 update 里装好（waker 就绪后）。
        #[cfg(windows)]
        if self.native.is_none() {
            crate::monitor_desktop::set_logger(|msg| log::info(msg));
            crate::explorer_up::set_logger(|msg| log::info(msg));
            crate::explorer_up::set_enabled(self.settings.explorer_blank_double_click_up);
            self.native = Native::setup(
                &self.cfg,
                &self.settings.quick_window_hotkey,
                &self.settings.clipboard_hotkey,
                self.settings.clipboard_max_count > 0,
            );
            if let Some(native) = &self.native {
                let active_spec = if self.settings.single_monitor_win_d {
                    self.settings.single_monitor_desktop_hotkey.as_str()
                } else {
                    ""
                };
                native.update_monitor_desktop_hotkey(active_spec);
                native.update_selection_hotkey(&self.settings.selection_hotkey);
            }
        }
        #[cfg(windows)]
        if !self.ball_synced && self.native.is_some() {
            self.sync_ball();
        }
        #[cfg(windows)]
        if self.clip_win_open {
            if !app.windows().contains(&clipboard_window()) {
                if self.clip_win_styled {
                    self.clip_win_open = false;
                } else {
                    // open_window 当帧窗口尚未进入 app.windows()，不能清掉 open 标志，否则首帧会空白。
                    app.waker().wake();
                }
            } else if !self.clip_win_styled {
                if win::apply_quick_window_style(CLIPBOARD_TITLE) {
                    self.clip_win_styled = true;
                } else {
                    app.waker().wake();
                }
            }
        }
        #[cfg(windows)]
        if self.quick_win_open {
            if !app.windows().contains(&quick_window()) {
                if self.quick_win_styled {
                    self.quick_win_open = false;
                } else {
                    // open_window 当帧窗口尚未进入 app.windows()，不能清掉 open 标志，否则首帧会空白。
                    app.waker().wake();
                }
            } else if !self.quick_win_styled {
                if win::apply_quick_window_style(QUICK_TITLE) {
                    self.quick_win_styled = true;
                } else {
                    app.waker().wake();
                }
            }
        }
        if let Some(port) = self.pending_open_http.take() {
            self.open_http_server_window(app, port);
        }
        if let Some(rx) = &self.ball_hash_rx {
            if let Ok((md5, sha256)) = rx.try_recv() {
                if let Some(BallToolView::Hashes { md5: m, sha256: s, .. }) = self.ball_tool_view.as_mut() {
                    *m = Some(md5);
                    *s = Some(sha256);
                }
                self.ball_hash_rx = None;
            }
        }
        #[cfg(all(windows, feature = "plugin-input"))]
        if let Some(rx) = &self.ball_translate_rx {
            while let Ok(hit) = rx.try_recv() {
                if let Some(BallToolView::Translate { items, .. }) = self.ball_tool_view.as_mut() {
                    items.push(hit);
                }
            }
        }
        #[cfg(all(windows, feature = "plugin-shot"))]
        for ev in crate::plugins::ocr::take_events() {
            match ev {
                crate::plugins::ocr::OcrEvent::Started { req_id } => {
                    self.ocr_ui.begin(req_id);
                    let target = crate::plugins::ocr::ocr_window();
                    if app.windows().contains(&target) {
                        app.show_window(target);
                        app.focus_window(target);
                    } else {
                        let dark = self.is_dark();
                        let options = Options::new(crate::plugins::ocr::OCR_WINDOW_TITLE)
                            .size(760, 560)
                            .min_size(520, 360)
                            .resizable(true)
                            .appearance(if dark { Appearance::Dark } else { Appearance::Light })
                            .icon(icon())
                            .app_id("QuickFile")
                            .theme(base_theme(self.cfg.font_size_px(), dark))
                            .text_scale(TextScale::Fixed(1.0));
                        app.open_window(target, options);
                        app.focus_window(target);
                    }
                }
                crate::plugins::ocr::OcrEvent::Done { req_id, result } => {
                    self.ocr_ui.finish(req_id, result);
                }
            }
        }
        #[cfg(all(windows, feature = "plugin-input"))]
        {
            for ev in crate::plugins::input::take_events() {
                match ev {
                    crate::plugins::input::InputEvent::Toggle => self.input_panel.toggle(app),
                    crate::plugins::input::InputEvent::ReloadConfig => {
                        self.input_panel.reload_config();
                    }
                    crate::plugins::input::InputEvent::RebuildIndex => {
                        self.input_panel.rebuild_index();
                    }
                    crate::plugins::input::InputEvent::ClearIndex => {
                        self.input_panel.clear_index();
                    }
                }
            }
            self.input_panel.tick(app);
        }
        #[cfg(windows)]
        if self.ball_tool_open {
            if !app.windows().contains(&ball_tool_window()) {
                if self.ball_tool_styled {
                    self.ball_tool_open = false;
                } else {
                    app.waker().wake();
                }
            } else if !self.ball_tool_styled {
                if win::apply_quick_window_style(BALL_TOOL_TITLE) {
                    self.ball_tool_styled = true;
                } else {
                    app.waker().wake();
                }
            }
        }

        // 窗口打开后应用层级/透明度/边缘缩放 + 文件拖出子类。CPUI 的窗口句柄要等
        // 第一帧之后才拿得到，且首次常常拿不到，所以要重试直到成功，不能只试一次。
        #[cfg(windows)]
        if !self.native_ready {
            if app.windows().contains(&main_window()) {
                let title = self.cfg.title.clone();
                let hwnd = win::find_window_by_title(&title);
                if !hwnd.is_null() {
                    self.native_ready = true;
                    self.main_hwnd = hwnd as usize;
                    win::apply_layer(hwnd, self.cfg.opacity, false);
                    if self.cfg.z_order == "bottom" {
                        win::attach_to_desktop(&title);
                    }
                    // 子类同时负责边缘缩放（按配置）和文件拖出（始终需要）。
                    win::install_resize_subclass(hwnd, self.cfg.resize_edges);
                } else {
                    // 下一帧再试（用 waker 驱动），避免永久漏装子类导致拖不出。
                    app.waker().wake();
                }
            } else {
                // open_window 当帧窗口尚未进入 app.windows()，主动 wake 等下一轮 update()。
                app.waker().wake();
            }
        }

        // 目录监听：文件夹列表或当前子目录变化时自动重建监听线程。
        #[cfg(windows)]
        if self.cfg.auto_refresh && self.native_ready {
            let paths: Vec<String> = self.settings.folders.iter()
                .filter(|f| folder_available(f))
                .map(|f| f.current.clone())
                .collect();
            if paths != self.watched_paths {
                self.dir_watcher = if paths.is_empty() {
                    None
                } else {
                    Some(win::watch_dirs(paths.clone()))
                };
                self.watched_paths = paths;
            }
        }
    }

    fn close_requested(&mut self, window: Window) -> bool {
        if window == quick_window() {
            self.quick_win_open = false;
            return true;
        }
        if window == clipboard_window() {
            self.clip_win_open = false;
            return true;
        }
        if window == ball_tool_window() {
            self.ball_tool_open = false;
            return true;
        }
        #[cfg(all(windows, feature = "plugin-shot"))]
        if window == crate::plugins::ocr::ocr_window() {
            self.ocr_ui.open = false;
            return true;
        }
        #[cfg(all(windows, feature = "plugin-input"))]
        if window == crate::plugins::input::panel::panel_window() {
            self.input_panel.on_hidden();
            return true;
        }
        self.settings.window_visible = false;
        self.persist();
        trim_memory();
        true
    }
}

#[cfg(windows)]
fn trim_memory() {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

#[cfg(not(windows))]
fn trim_memory() {}
