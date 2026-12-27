#![allow(dead_code)]
//! 万能输入插件配置：从 QuickFile.exe 同目录的 config-plugins.toml 读取 [input] 段。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

const TEMPLATE: &str = include_str!("../../config/config-plugins.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Auto,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ThemeMode::Auto => "auto",
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "light" => ThemeMode::Light,
            "dark" => ThemeMode::Dark,
            _ => ThemeMode::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DefaultMode {
    #[default]
    Auto,
    File,
    Web,
}

impl DefaultMode {
    pub fn as_str(self) -> &'static str {
        match self {
            DefaultMode::Auto => "auto",
            DefaultMode::File => "file",
            DefaultMode::Web => "web",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "file" => DefaultMode::File,
            "web" => DefaultMode::Web,
            _ => DefaultMode::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FileSortMode {
    #[default]
    MtimeDesc,
    MtimeAsc,
    SizeDesc,
    SizeAsc,
}

impl FileSortMode {
    pub const ALL: [FileSortMode; 4] = [
        FileSortMode::MtimeDesc,
        FileSortMode::MtimeAsc,
        FileSortMode::SizeDesc,
        FileSortMode::SizeAsc,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            FileSortMode::MtimeDesc => "mtime_desc",
            FileSortMode::MtimeAsc => "mtime_asc",
            FileSortMode::SizeDesc => "size_desc",
            FileSortMode::SizeAsc => "size_asc",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "mtime_asc" => FileSortMode::MtimeAsc,
            "size_desc" => FileSortMode::SizeDesc,
            "size_asc" => FileSortMode::SizeAsc,
            _ => FileSortMode::MtimeDesc,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            FileSortMode::MtimeDesc => "修改时间 ↓",
            FileSortMode::MtimeAsc => "修改时间 ↑",
            FileSortMode::SizeDesc => "大小 ↓",
            FileSortMode::SizeAsc => "大小 ↑",
        }
    }

    pub fn menu_label(self) -> &'static str {
        match self {
            FileSortMode::MtimeDesc => "修改时间（新到旧）",
            FileSortMode::MtimeAsc => "修改时间（旧到新）",
            FileSortMode::SizeDesc => "大小（大到小）",
            FileSortMode::SizeAsc => "大小（小到大）",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct TranslateConfig {
    pub translate_max_chars: usize,
    pub volc_access_key: String,
    pub volc_secret_key: String,
    pub baidu_app_id: String,
    pub baidu_secret_key: String,
    pub aliyun_access_key_id: String,
    pub aliyun_access_key_secret: String,
}

impl TranslateConfig {
    pub fn to_keys(&self) -> super::tools::TranslateKeys {
        super::tools::TranslateKeys {
            volc_access_key: self.volc_access_key.clone(),
            volc_secret_key: self.volc_secret_key.clone(),
            baidu_app_id: self.baidu_app_id.clone(),
            baidu_secret_key: self.baidu_secret_key.clone(),
            aliyun_access_key_id: self.aliyun_access_key_id.clone(),
            aliyun_access_key_secret: self.aliyun_access_key_secret.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct InputConfig {
    pub enabled: bool,
    pub theme: ThemeMode,
    pub hotkey: String,
    pub width: f32,
    pub opacity: f32,
    pub border_color: String,
    pub arke_data_dir: String,
    pub search_roots: Vec<String>,
    pub skip_build_dirs: bool,
    pub exclude_system_dirs: bool,
    pub exclude_dirs: Vec<String>,
    pub max_file_results: usize,
    pub max_index_entries: usize,
    pub index_rebuild_interval_hours: u32,
    pub terminal: String,
    pub default_ssh_user: String,
    pub putty_path: String,
    pub file_sort: FileSortMode,
    pub last_web_engine: String,
    pub default_mode: DefaultMode,
    pub mode_shortcuts: HashMap<String, String>,
    pub translate: TranslateConfig,
}

pub fn default_mode_shortcuts() -> HashMap<String, String> {
    let mut m = HashMap::new();
    m.insert("auto".into(), "0".into());
    m.insert("file".into(), "1".into());
    m.insert("web".into(), "2".into());
    m.insert("translate".into(), "3".into());
    m.insert("base64".into(), "4".into());
    m.insert("qr".into(), "5".into());
    m
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            theme: ThemeMode::Auto,
            hotkey: "alt+space".into(),
            width: 650.0,
            opacity: 0.96,
            border_color: String::new(),
            arke_data_dir: "~\\AppData\\Local\\Arke".into(),
            search_roots: Vec::new(),
            skip_build_dirs: true,
            exclude_system_dirs: true,
            exclude_dirs: vec![
                "AppData\\Local\\Temp".into(),
                "AppData\\Roaming\\Microsoft\\Windows\\Recent".into(),
            ],
            max_file_results: 100,
            max_index_entries: 0,
            index_rebuild_interval_hours: 0,
            terminal: String::new(),
            default_ssh_user: String::new(),
            putty_path: String::new(),
            file_sort: FileSortMode::default(),
            last_web_engine: String::new(),
            default_mode: DefaultMode::default(),
            mode_shortcuts: default_mode_shortcuts(),
            translate: TranslateConfig {
                translate_max_chars: 500,
                ..Default::default()
            },
        }
    }
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn plugins_config_path() -> PathBuf {
    exe_dir().join("config-plugins.toml")
}

/// 索引与运行时状态统一存放在 QuickFile 的 data/input/ 子目录下。
pub fn data_dir() -> PathBuf {
    let dir = crate::config::data_dir().join("input");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn expand_user_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return PathBuf::new();
    }
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default();
    let mut s = if trimmed == "~" {
        home
    } else if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\")) {
        if home.is_empty() {
            trimmed.to_string()
        } else {
            format!("{home}\\{rest}")
        }
    } else {
        trimmed.to_string()
    };
    // 展开 %VAR% 环境变量
    let mut out = String::with_capacity(s.len());
    let mut rest = s.as_str();
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let name = &after[..end];
            if !name.is_empty() {
                if let Ok(val) = std::env::var(name) {
                    out.push_str(&val);
                    rest = &after[end + 1..];
                    continue;
                }
            }
            out.push('%');
            out.push_str(&after[..=end]);
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    s = out;
    PathBuf::from(s)
}

impl InputConfig {
    pub fn load() -> Self {
        let path = plugins_config_path();
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(_) => {
                let _ = fs::write(&path, TEMPLATE);
                TEMPLATE.to_string()
            }
        };
        parse(&text)
    }

    pub fn save_section(&self) -> Result<(), String> {
        crate::plugins_config::replace_section("input", &self.to_toml_section())
    }

    pub fn resolved_dark(&self) -> bool {
        match self.theme {
            ThemeMode::Light => false,
            ThemeMode::Dark => true,
            ThemeMode::Auto => system_prefers_dark(),
        }
    }

    pub fn to_toml_section(&self) -> String {
        let sc = |k: &str| {
            self.mode_shortcuts
                .get(k)
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        };
        let mut lines = vec![
            "[input]".to_string(),
            format!("enabled = {}", self.enabled),
            format!("theme = \"{}\"", self.theme.as_str()),
            format!("hotkey = \"{}\"", escape_toml(&self.hotkey)),
            format!("width = {}", self.width.round() as i32),
            format!("opacity = {:.2}", self.opacity.clamp(0.0, 1.0)),
            format!("border_color = \"{}\"", escape_toml(&self.border_color)),
            format!("arke_data_dir = \"{}\"", escape_toml(&self.arke_data_dir)),
            format!("search_roots = {}", format_str_array(&self.search_roots)),
            format!("skip_build_dirs = {}", self.skip_build_dirs),
            format!("exclude_system_dirs = {}", self.exclude_system_dirs),
            format!("exclude_dirs = {}", format_str_array(&self.exclude_dirs)),
            format!("max_file_results = {}", self.max_file_results),
            format!("max_index_entries = {}", self.max_index_entries),
            format!("index_rebuild_interval_hours = {}", self.index_rebuild_interval_hours),
            format!("terminal = \"{}\"", escape_toml(&self.terminal)),
            format!("default_ssh_user = \"{}\"", escape_toml(&self.default_ssh_user)),
            format!("putty_path = \"{}\"", escape_toml(&self.putty_path)),
            format!("file_sort = \"{}\"", self.file_sort.as_str()),
            format!("last_web_engine = \"{}\"", escape_toml(&self.last_web_engine)),
            format!("default_mode = \"{}\"", self.default_mode.as_str()),
        ];
        for k in [
            "auto", "file", "translate", "web", "calc", "base64", "qr", "ping", "ssh", "rdp", "tcp", "color", "url",
        ] {
            lines.push(format!("shortcut_{k} = \"{}\"", escape_toml(&sc(k))));
        }
        lines.push(format!("translate_max_chars = {}", self.translate.translate_max_chars));
        lines.push(format!("volc_access_key = \"{}\"", escape_toml(&self.translate.volc_access_key)));
        lines.push(format!("volc_secret_key = \"{}\"", escape_toml(&self.translate.volc_secret_key)));
        lines.push(format!("baidu_app_id = \"{}\"", escape_toml(&self.translate.baidu_app_id)));
        lines.push(format!("baidu_secret_key = \"{}\"", escape_toml(&self.translate.baidu_secret_key)));
        lines.push(format!("aliyun_access_key_id = \"{}\"", escape_toml(&self.translate.aliyun_access_key_id)));
        lines.push(format!("aliyun_access_key_secret = \"{}\"", escape_toml(&self.translate.aliyun_access_key_secret)));
        lines.join("\n")
    }
}

pub fn escape_toml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\r' | '\n' => {}
            _ => out.push(c),
        }
    }
    out
}

pub fn format_str_array(items: &[String]) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| format!("\"{}\"", escape_toml(s)))
        .collect();
    format!("[{}]", parts.join(", "))
}

pub fn parse(text: &str) -> InputConfig {
    let mut cfg = InputConfig::default();
    let mut in_input = false;
    for raw in text.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let sec = line[1..line.len() - 1].trim();
            in_input = sec.eq_ignore_ascii_case("input");
            continue;
        }
        if !in_input {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (key, val) = (k.trim(), v.trim());
        match key {
            "enabled" => cfg.enabled = parse_bool(val, cfg.enabled),
            "theme" => cfg.theme = ThemeMode::from_str_lossy(&unquote(val)),
            "hotkey" => cfg.hotkey = unquote(val),
            "width" => {
                if let Ok(n) = val.parse::<f32>() {
                    cfg.width = n.clamp(420.0, 1200.0);
                }
            }
            "opacity" => {
                if let Ok(n) = val.parse::<f32>() {
                    cfg.opacity = n.clamp(0.0, 1.0);
                }
            }
            "border_color" => cfg.border_color = unquote(val),
            "arke_data_dir" => cfg.arke_data_dir = unquote(val),
            "search_roots" => cfg.search_roots = parse_str_array(val),
            "skip_build_dirs" => cfg.skip_build_dirs = parse_bool(val, cfg.skip_build_dirs),
            "exclude_system_dirs" => cfg.exclude_system_dirs = parse_bool(val, cfg.exclude_system_dirs),
            "exclude_dirs" => cfg.exclude_dirs = parse_str_array(val),
            "max_file_results" => {
                if let Ok(n) = val.parse::<usize>() {
                    cfg.max_file_results = n.clamp(10, 1000);
                }
            }
            "max_index_entries" => {
                if let Ok(n) = val.parse::<usize>() {
                    cfg.max_index_entries = n;
                }
            }
            "index_rebuild_interval_hours" => {
                if let Ok(n) = val.parse::<u32>() {
                    cfg.index_rebuild_interval_hours = n;
                }
            }
            "terminal" => cfg.terminal = unquote(val),
            "default_ssh_user" => cfg.default_ssh_user = unquote(val),
            "putty_path" => cfg.putty_path = unquote(val),
            "file_sort" => cfg.file_sort = FileSortMode::from_str_lossy(&unquote(val)),
            "last_web_engine" => cfg.last_web_engine = unquote(val),
            "default_mode" => cfg.default_mode = DefaultMode::from_str_lossy(&unquote(val)),
            "translate_max_chars" => {
                if let Ok(n) = val.parse::<usize>() {
                    cfg.translate.translate_max_chars = n.clamp(20, 10000);
                }
            }
            "volc_access_key" => cfg.translate.volc_access_key = unquote(val),
            "volc_secret_key" => cfg.translate.volc_secret_key = unquote(val),
            "baidu_app_id" => cfg.translate.baidu_app_id = unquote(val),
            "baidu_secret_key" => cfg.translate.baidu_secret_key = unquote(val),
            "aliyun_access_key_id" => cfg.translate.aliyun_access_key_id = unquote(val),
            "aliyun_access_key_secret" => cfg.translate.aliyun_access_key_secret = unquote(val),
            k if k.starts_with("shortcut_") => {
                let mode_key = &k["shortcut_".len()..];
                let v = unquote(val);
                if v.trim().is_empty() {
                    cfg.mode_shortcuts.remove(mode_key);
                } else {
                    cfg.mode_shortcuts.insert(mode_key.to_string(), v);
                }
            }
            _ => {}
        }
    }
    cfg
}

fn strip_comment(line: &str) -> &str {
    let mut in_quote = false;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_quote && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quote = !in_quote;
        } else if ch == '#' && !in_quote {
            return &line[..i];
        }
    }
    line
}

fn unquote(raw: &str) -> String {
    let s = raw.trim();
    if let Some(inner) = s.strip_prefix('"').and_then(|x| x.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        out
    } else if let Some(inner) = s.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')) {
        inner.to_string()
    } else {
        s.to_string()
    }
}

fn parse_bool(raw: &str, default: bool) -> bool {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => true,
        "false" | "0" | "no" => false,
        _ => default,
    }
}

fn parse_str_array(raw: &str) -> Vec<String> {
    let inner = raw.trim().trim_start_matches('[').trim_end_matches(']');
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut escaped = false;
    for c in inner.chars() {
        if escaped {
            cur.push('\\');
            cur.push(c);
            escaped = false;
            continue;
        }
        if in_quote && c == '\\' {
            escaped = true;
            continue;
        }
        if c == '"' {
            in_quote = !in_quote;
            cur.push(c);
        } else if c == ',' && !in_quote {
            let item = unquote(&cur);
            if !item.trim().is_empty() {
                out.push(item);
            }
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    let item = unquote(&cur);
    if !item.trim().is_empty() {
        out.push(item);
    }
    out
}

pub fn system_prefers_dark() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Registry::{
            HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW,
        };
        let subkey: Vec<u16> =
            "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
        let value: Vec<u16> = "AppsUseLightTheme"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut data: u32 = 1;
        let mut size = std::mem::size_of::<u32>() as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                &mut data as *mut u32 as *mut _,
                &mut size,
            )
        };
        status == 0 && data == 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}
