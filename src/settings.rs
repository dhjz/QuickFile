//! 运行时状态：data\config.json（exe 同目录 data 子目录）。文件夹列表、排序、窗口位置/显示状态都落这里。
//! config.toml 只放静态默认值；差异只在首次启动和「保存」时写入 json。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::data_dir;
use crate::fs::SortRule;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Folder {
    pub path: String,
    pub alias: String,
    pub enabled: bool,
    /// 文件夹之间的顺序（越小越靠前），上移/下移调整的是它。
    pub order: usize,
    pub sort: SortRule,
    /// 当前浏览的目录：初始为 path，双击子目录后往里走。
    pub current: String,
}

impl Default for Folder {
    fn default() -> Self {
        Self {
            path: String::new(), alias: String::new(), enabled: true, order: 0,
            sort: SortRule::default(), current: String::new(),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    pub folders: Vec<Folder>,
    pub window_pos: Option<(f32, f32)>,
    /// 主窗口内容区尺寸（逻辑像素），拖动边缘改过大小后记住。
    pub window_size: Option<(f32, f32)>,
    /// 启动时是否显示主窗口（默认 false，静默启动到托盘）。
    pub show_on_startup: bool,
    /// 上次退出/隐藏时主窗口是否可见。单例恢复时用它决定显示还是继续隐藏。
    pub window_visible: bool,
    /// 文件显示模式（list / icons），界面切换后记住，下次打开沿用。
    pub view_mode: String,
    /// 外观主题（light / dark），界面切换后记住。
    pub theme: String,
    /// 底部文件暂存区（仅存路径快链，不复制文件本身）。
    pub staging: Vec<String>,
    /// 快捷弹出菜单条目（常用文件/文件夹路径）。
    pub quick_items: Vec<String>,
    /// 是否开启桌面悬浮球。
    pub ball_enabled: bool,
    /// 悬浮球直径（逻辑像素）。
    pub ball_diameter: f32,
    /// 悬浮球颜色（#rrggbb）。
    pub ball_color: String,
    /// 悬浮球透明度（0.1..=1.0）。
    pub ball_opacity: f32,
    /// 悬浮球最后位置（物理屏幕坐标）。
    pub ball_pos: Option<(i32, i32)>,
    /// 是否固定悬浮球位置（开启后不能拖动，仅可点击）。
    pub ball_pinned: bool,
    /// 独立快捷窗口全局快捷键（默认 alt+1）。
    pub quick_window_hotkey: String,
    /// 是否接管 Win+D，仅最小化/还原鼠标所在屏幕的窗口。
    pub single_monitor_win_d: bool,
    /// 单屏返回桌面替代热键（默认 alt+d，勾选“单屏返回桌面”后生效）。
    pub single_monitor_desktop_hotkey: String,
    /// 是否开启系统资源管理器空白处双击返回上一级（默认关闭）。
    pub explorer_blank_double_click_up: bool,
    /// 历史剪贴板最大记录条数（0 表示关闭不记录，最大 500）。
    pub clipboard_max_count: usize,
    /// 历史剪贴板弹窗全局快捷键（默认 alt+v）。
    pub clipboard_hotkey: String,
    /// 读取当前选区/剪贴板并弹出工具菜单的全局快捷键（默认 alt+2，留空禁用）。
    pub selection_hotkey: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            folders: Vec::new(),
            window_pos: None,
            window_size: None,
            show_on_startup: false,
            window_visible: false,
            view_mode: String::new(),
            theme: String::new(),
            staging: Vec::new(),
            quick_items: Vec::new(),
            ball_enabled: true,
            ball_diameter: 30.0,
            ball_color: "#3b82f6".into(),
            ball_opacity: 0.4,
            ball_pos: None,
            ball_pinned: false,
            quick_window_hotkey: "alt+1".into(),
            single_monitor_win_d: false,
            single_monitor_desktop_hotkey: "alt+d".into(),
            explorer_blank_double_click_up: false,
            clipboard_max_count: 0,
            clipboard_hotkey: "alt+v".into(),
            selection_hotkey: "alt+2".into(),
        }
    }
}

impl Settings {
    pub fn path() -> PathBuf { data_dir().join("config.json") }

    pub fn load() -> Self {
        // 只有 config.json 不存在（或读/解析失败）才算首次启动；文件在但 folders 为空
        // 是用户主动清空的，必须尊重，不能再把桌面塞回去。
        let raw = fs::read_to_string(Self::path()).ok();
        let first_run = raw.is_none();
        let mut s = raw
            .and_then(|t| serde_json::from_str::<Settings>(&t).ok())
            .unwrap_or_default();
        if first_run {
            if let Some(desktop) = desktop_dir() {
                if s.add_folder(desktop) {
                    s.save(); // 立刻落盘，让它变成一条普通配置，之后完全交给用户管理
                }
            }
        }
        s.folders.sort_by_key(|f| f.order);
        // 老配置没写 current 的，回落根目录。
        for f in &mut s.folders {
            if f.current.trim().is_empty() { f.current = f.path.clone(); }
        }
        if !matches!(s.view_mode.as_str(), "list" | "icons") {
            s.view_mode = "list".into();
        }
        if let Some((w, h)) = s.window_size {
            if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
                s.window_size = None;
            }
        }
        if !s.ball_diameter.is_finite() || s.ball_diameter <= 0.0 {
            s.ball_diameter = 30.0;
        } else {
            s.ball_diameter = s.ball_diameter.clamp(14.0, 120.0);
        }
        if !s.ball_opacity.is_finite() || s.ball_opacity <= 0.0 {
            s.ball_opacity = 0.4;
        } else {
            s.ball_opacity = s.ball_opacity.clamp(0.1, 1.0);
        }
        if parse_hex_color(&s.ball_color).is_none() {
            s.ball_color = "#3b82f6".into();
        }
        if crate::hotkey::parse_hotkey(&s.quick_window_hotkey).is_none() {
            s.quick_window_hotkey = "alt+1".into();
        }
        if !s.single_monitor_desktop_hotkey.trim().is_empty()
            && crate::hotkey::parse_hotkey(&s.single_monitor_desktop_hotkey).is_none()
        {
            s.single_monitor_desktop_hotkey = "alt+d".into();
        }
        s.clipboard_max_count = s.clipboard_max_count.min(crate::clipboard::MAX_CLIPBOARD_COUNT);
        if crate::hotkey::parse_hotkey(&s.clipboard_hotkey).is_none() {
            s.clipboard_hotkey = "alt+v".into();
        }
        if !s.selection_hotkey.trim().is_empty()
            && crate::hotkey::parse_hotkey(&s.selection_hotkey).is_none()
        {
            s.selection_hotkey = "alt+2".into();
        }
        let staging_pruned = s.prune_staging();
        let quick_pruned = s.prune_quick_items();
        if staging_pruned || quick_pruned {
            s.save();
        }
        s
    }

    pub fn save(&self) {
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = fs::write(Self::path(), text);
        }
    }

    /// 加一个文件夹；默认别名取路径末段，排序号接在末尾。
    pub fn add_folder(&mut self, path: PathBuf) -> bool {
        let raw = path.to_string_lossy().replace('\\', "/");
        if self.folders.iter().any(|f| eq_path(&f.path, &raw)) { return false; }
        let alias = path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| raw.clone());
        self.folders.push(Folder {
            path: raw.clone(), alias, enabled: true,
            order: self.folders.len(), sort: SortRule::default(), current: raw,
        });
        true
    }

    pub fn move_folder(&mut self, index: usize, up: bool) -> bool {
        let other = if up {
            if index == 0 { return false; }
            index - 1
        } else {
            if index + 1 >= self.folders.len() { return false; }
            index + 1
        };
        self.folders.swap(index, other);
        self.reindex();
        true
    }

    fn reindex(&mut self) {
        for (i, f) in self.folders.iter_mut().enumerate() { f.order = i; }
    }

    pub fn add_staging(&mut self, paths: &[PathBuf]) -> usize {
        add_unique_paths(&mut self.staging, paths)
    }

    pub fn remove_staging_indices(&mut self, indices: &BTreeSet<usize>) {
        for &idx in indices.iter().rev() {
            if idx < self.staging.len() {
                self.staging.remove(idx);
            }
        }
    }

    pub fn prune_staging(&mut self) -> bool {
        let before = self.staging.len();
        self.staging.retain(|p| Path::new(p).exists());
        self.staging.len() != before
    }

    pub fn add_quick_items(&mut self, paths: &[PathBuf]) -> usize {
        add_unique_paths(&mut self.quick_items, paths)
    }

    pub fn remove_quick_item(&mut self, path: &str) -> bool {
        let before = self.quick_items.len();
        self.quick_items.retain(|p| !eq_path(p, path));
        self.quick_items.len() != before
    }

    pub fn prune_quick_items(&mut self) -> bool {
        let before = self.quick_items.len();
        self.quick_items.retain(|p| Path::new(p).exists());
        self.quick_items.len() != before
    }
}

pub fn parse_hex_color(s: &str) -> Option<(u8, u8, u8)> {
    let hex = s.trim().strip_prefix('#').unwrap_or(s.trim());
    if hex.len() != 6 || !hex.is_ascii() { return None; }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some((r, g, b))
}

pub fn format_hex_color(r: u8, g: u8, b: u8) -> String {
    format!("#{:02x}{:02x}{:02x}", r, g, b)
}

pub fn eq_path(a: &str, b: &str) -> bool {
    fn norm(s: &str) -> String {
        s.trim().replace('\\', "/").trim_end_matches('/').trim().to_ascii_lowercase()
    }
    norm(a) == norm(b)
}

fn add_unique_paths(target: &mut Vec<String>, paths: &[PathBuf]) -> usize {
    let mut added = 0;
    for p in paths {
        if !p.exists() { continue; }
        let raw = p.to_string_lossy().replace('\\', "/");
        if !target.iter().any(|x| eq_path(x, &raw)) {
            target.push(raw);
            added += 1;
        }
    }
    added
}

/// 系统桌面目录。中文系统叫「桌面」、OneDrive 重定向后位置也不同，必须用 Shell API 取真实路径。
#[cfg(windows)]
fn desktop_dir() -> Option<PathBuf> {
    use windows_sys::Win32::Foundation::MAX_PATH;
    use windows_sys::Win32::UI::Shell::{CSIDL_DESKTOPDIRECTORY, SHGetFolderPathW};
    use windows_sys::core::PWSTR;

    let mut buf = [0u16; MAX_PATH as usize];
    // 拿不到桌面路径时返回 None，不影响首次启动（空文件夹列表照常显示）。
    let hr = unsafe {
        SHGetFolderPathW(
            std::ptr::null_mut(),
            CSIDL_DESKTOPDIRECTORY as i32,
            std::ptr::null_mut(),
            0,
            buf.as_mut_ptr() as PWSTR,
        )
    };
    if hr < 0 { return None; }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let path: String = String::from_utf16_lossy(&buf[..end]);
    if path.trim().is_empty() { None } else { Some(PathBuf::from(path)) }
}

#[cfg(not(windows))]
fn desktop_dir() -> Option<PathBuf> { None }

/// 路径失效（盘符不存在 / 目录被删）：调用方直接跳过不显示。
pub fn folder_available(folder: &Folder) -> bool {
    folder.enabled && !folder.path.trim().is_empty() && Path::new(&folder.path).is_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_mode_defaults_and_rejects_garbage() {
        let s = Settings::default();
        assert_eq!(s.view_mode, "");
        let mut s: Settings = serde_json::from_str(r#"{"view_mode":"icons"}"#).unwrap();
        assert_eq!(s.view_mode, "icons");
        s.view_mode = "garbage".into();
        // 校验在 load 里做；这里只验证序列化往返
        let json = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.view_mode, "garbage");
    }

    #[test]
    fn eq_path_ignores_case_and_separator() {
        assert!(eq_path("D:/JAVA/", "d:\\java"));
        assert!(!eq_path("D:/JAVA", "D:/Java2"));
    }

    #[test]
    fn empty_folders_from_config_are_respected() {
        // 把 JSON 里的空列表当普通反序列化处理：load 里不会因 folders 为空而注入桌面。
        let s: Settings = serde_json::from_str(r#"{"folders":[]}"#).unwrap();
        assert!(s.folders.is_empty());
    }

    #[test]
    fn add_move_reindex() {
        let mut s = Settings::default();
        assert!(s.add_folder(PathBuf::from("C:/Users/me/Desktop")));
        assert!(s.add_folder(PathBuf::from("D:/JAVA")));
        assert!(!s.add_folder(PathBuf::from("d:/java")));
        assert_eq!(s.folders[0].alias, "Desktop");
        assert_eq!(s.folders[1].order, 1);
        assert!(s.move_folder(1, true));
        assert_eq!(s.folders[0].alias, "JAVA");
        assert_eq!(s.folders[0].order, 0);
        assert_eq!(s.folders[1].order, 1);
        assert!(!s.move_folder(0, true));
        assert!(!s.move_folder(1, false));
    }

    #[test]
    fn quick_items_dedup_and_remove() {
        let mut s = Settings::default();
        let dir = std::env::temp_dir();
        assert_eq!(s.add_quick_items(&[dir.clone(), dir.clone()]), 1);
        assert_eq!(s.quick_items.len(), 1);
        let raw = s.quick_items[0].clone();
        assert!(s.remove_quick_item(&raw.replace('/', "\\").to_ascii_uppercase()));
        assert!(s.quick_items.is_empty());
    }

    #[test]
    fn ball_settings_defaults_and_hex_color() {
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert!(s.ball_enabled);
        assert_eq!(s.ball_diameter, 30.0);
        assert_eq!(s.ball_color, "#3b82f6");
        assert_eq!(s.ball_opacity, 0.4);
        assert_eq!(s.quick_window_hotkey, "alt+1");
        assert!(!s.single_monitor_win_d);
        assert_eq!(s.single_monitor_desktop_hotkey, "alt+d");
        assert!(s.ball_pos.is_none());
        assert!(!s.ball_pinned);

        let s: Settings = serde_json::from_str(
            r#"{"ball_pos":[123,456],"ball_pinned":true}"#,
        )
        .unwrap();
        assert_eq!(s.ball_pos, Some((123, 456)));
        assert!(s.ball_pinned);
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.ball_pos, Some((123, 456)));
        assert!(back.ball_pinned);

        assert_eq!(parse_hex_color("#3b82f6"), Some((0x3b, 0x82, 0xf6)));
        assert_eq!(parse_hex_color("FF00AA"), Some((0xff, 0x00, 0xaa)));
        assert_eq!(parse_hex_color("bad"), None);
        assert_eq!(format_hex_color(0x3b, 0x82, 0xf6), "#3b82f6");
    }
}
