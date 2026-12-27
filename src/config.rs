//! config.toml（exe 同目录）+ config.json（运行时状态）。解析器只认 `键 = 值` 和 `[[menu]]`。

use std::fs;
use std::path::{Path, PathBuf};

use crate::hotkey::parse_hotkey;

const TEMPLATE: &str = include_str!("../config/config.toml");

#[derive(Debug, Clone)]
pub struct Config {
    pub title: String,
    pub width: f32,
    pub height: f32,
    pub min_width: f32,
    pub min_height: f32,
    pub opacity: f32,
    pub z_order: String,
    pub resize_edges: bool,
    pub font_size: f32,
    pub padding: f32,
    pub theme: String,
    pub view_mode: String,
    pub icon_item_width: f32,
    pub icon_single_line_title: bool,
    pub show_folder_size: bool,
    pub hotkey_toggle: String,
    pub relaunch: String,
    pub auto_refresh: bool,
    pub show_hidden: bool,
    pub system_icons: bool,
    pub bottom_volume_bar: u32,
    pub notepadpp: String,
    pub bandizip: String,
    pub update_mirror: String,
    pub menu: Vec<MenuCommand>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuCommand {
    pub label: String,
    pub command: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            title: "速览文件".into(),
            width: 400.0,
            height: 600.0,
            min_width: 200.0,
            min_height: 300.0,
            opacity: 1.0,
            z_order: "topmost".into(),
            resize_edges: true,
            font_size: 13.0,
            padding: 8.0,
            theme: "light".into(),
            view_mode: "list".into(),
            icon_item_width: 82.0,
            icon_single_line_title: false,
            show_folder_size: false,
            hotkey_toggle: "alt+q".into(),
            relaunch: "restore".into(),
            auto_refresh: true,
            show_hidden: true,
            system_icons: true,
            bottom_volume_bar: 0,
            notepadpp: r"E:\Program Files\Notepad++\notepad++.exe".into(),
            bandizip: r"E:\Program Files (x86)\BindZip\Bandizip.exe".into(),
            update_mirror: "https://x.199311.xyz/".into(),
            menu: vec![],
        }
    }
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn config_path() -> PathBuf {
    exe_dir().join("config.toml")
}

pub fn data_dir() -> PathBuf {
    let dir = exe_dir().join("data");
    let _ = fs::create_dir_all(&dir);
    dir
}

impl Config {
    pub fn load() -> Self {
        match fs::read_to_string(config_path()) {
            Ok(text) => parse(&text),
            Err(_) => {
                let _ = fs::write(config_path(), TEMPLATE);
                parse(TEMPLATE)
            }
        }
    }

    /// 窗口是否置顶：只有 topmost 置顶，bottom 会放到桌面图标层（见 win.rs）。
    pub fn topmost(&self) -> bool {
        self.z_order == "topmost"
    }

    pub fn font_size_px(&self) -> u32 {
        self.font_size.round().clamp(10.0, 24.0) as u32
    }

    pub fn to_toml(&self) -> String {
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let mut out = format!(
            "title = \"{}\"\n\
             width = {}\n\
             height = {}\n\
             min_width = {}\n\
             min_height = {}\n\
             opacity = {:.2}\n\
             z_order = \"{}\"\n\
             resize_edges = {}\n\
             font_size = {}\n\
             padding = {}\n\
             theme = \"{}\"\n\
             view_mode = \"{}\"\n\
             icon_item_width = {}\n\
             icon_single_line_title = {}\n\
             show_folder_size = {}\n\
             hotkey_toggle = \"{}\"\n\
             relaunch = \"{}\"\n\
             auto_refresh = {}\n\
             show_hidden = {}\n\
             system_icons = {}\n\
             bottom_volume_bar = {}\n\
             notepadpp = \"{}\"\n\
             bandizip = \"{}\"\n\
             update_mirror = \"{}\"\n",
            esc(&self.title),
            self.width,
            self.height,
            self.min_width,
            self.min_height,
            self.opacity,
            esc(&self.z_order),
            self.resize_edges,
            self.font_size_px(),
            self.padding,
            esc(&self.theme),
            esc(&self.view_mode),
            self.icon_item_width,
            self.icon_single_line_title,
            self.show_folder_size,
            esc(&self.hotkey_toggle),
            esc(&self.relaunch),
            self.auto_refresh,
            self.show_hidden,
            self.system_icons,
            self.bottom_volume_bar,
            esc(&self.notepadpp),
            esc(&self.bandizip),
            esc(&self.update_mirror),
        );
        for m in &self.menu {
            out.push_str(&format!(
                "\n[[menu]]\nlabel = \"{}\"\ncommand = \"{}\"\n",
                esc(&m.label),
                esc(&m.command),
            ));
        }
        out
    }

    pub fn save(&self) {
        let _ = fs::write(config_path(), self.to_toml());
    }
}

pub fn parse(text: &str) -> Config {
    let mut cfg = Config::default();
    let mut menu: Option<MenuCommand> = None;
    for raw in text.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() { continue; }
        if line == "[[menu]]" {
            if let Some(m) = menu.take() { cfg.menu.push(m); }
            menu = Some(MenuCommand { label: String::new(), command: String::new() });
            continue;
        }
        if line.starts_with('[') { continue; }
        let Some((key, value)) = line.split_once('=') else { continue };
        let (key, value) = (key.trim(), unquote(value.trim()));
        if let Some(m) = menu.as_mut() {
            match key {
                "label" => m.label = value,
                "command" => m.command = value,
                _ => {}
            }
            continue;
        }
        match key {
            "title" => cfg.title = value,
            "width" => cfg.width = num(&value, cfg.width, 80.0, 7680.0),
            "height" => cfg.height = num(&value, cfg.height, 80.0, 4320.0),
            "min_width" => cfg.min_width = num(&value, cfg.min_width, 80.0, 7680.0),
            "min_height" => cfg.min_height = num(&value, cfg.min_height, 80.0, 4320.0),
            "opacity" => cfg.opacity = num(&value, cfg.opacity, 0.05, 1.0),
            "z_order" => cfg.z_order = value,
            "resize_edges" => cfg.resize_edges = flag(&value, cfg.resize_edges),
            "font_size" => cfg.font_size = num(&value, cfg.font_size, 10.0, 24.0).round(),
            "padding" => cfg.padding = num(&value, cfg.padding, 1.0, 24.0),
            "theme" => cfg.theme = value,
            "view_mode" => cfg.view_mode = value,
            "icon_item_width" => cfg.icon_item_width = num(&value, cfg.icon_item_width, 48.0, 200.0),
            "icon_single_line_title" => cfg.icon_single_line_title = flag(&value, cfg.icon_single_line_title),
            "show_folder_size" => cfg.show_folder_size = flag(&value, cfg.show_folder_size),
            "hotkey_toggle" => cfg.hotkey_toggle = value,
            "relaunch" => cfg.relaunch = value,
            "auto_refresh" => cfg.auto_refresh = flag(&value, cfg.auto_refresh),
            "show_hidden" => cfg.show_hidden = flag(&value, cfg.show_hidden),
            "system_icons" => cfg.system_icons = flag(&value, cfg.system_icons),
            "bottom_volume_bar" => {
                cfg.bottom_volume_bar = num(&value, cfg.bottom_volume_bar as f32, 0.0, 200.0).round() as u32;
            }
            "notepadpp" => cfg.notepadpp = value,
            "bandizip" => cfg.bandizip = value,
            "update_mirror" => cfg.update_mirror = value,
            _ => {}
        }
    }
    if let Some(m) = menu.take() { cfg.menu.push(m); }
    cfg.menu.retain(|m| !m.label.trim().is_empty() && !m.command.trim().is_empty());
    if cfg.title.trim().is_empty() { cfg.title = Config::default().title; }
    if !matches!(cfg.z_order.as_str(), "topmost" | "normal" | "bottom") {
        cfg.z_order = Config::default().z_order;
    }
    if !matches!(cfg.theme.as_str(), "light" | "dark") {
        cfg.theme = Config::default().theme;
    }
    if !matches!(cfg.view_mode.as_str(), "list" | "icons") {
        cfg.view_mode = Config::default().view_mode;
    }
    if !matches!(cfg.relaunch.as_str(), "restore" | "show") {
        cfg.relaunch = Config::default().relaunch;
    }
    if parse_hotkey(&cfg.hotkey_toggle).is_none() {
        cfg.hotkey_toggle = Config::default().hotkey_toggle;
    }
    if cfg.min_width > cfg.width { cfg.width = cfg.min_width; }
    if cfg.min_height > cfg.height { cfg.height = cfg.min_height; }
    cfg
}

fn num(raw: &str, default: f32, lo: f32, hi: f32) -> f32 {
    match raw.parse::<f32>() {
        Ok(n) if n.is_finite() && (lo..=hi).contains(&n) => n,
        _ => default,
    }
}

fn strip_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    for (i, c) in line.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '#' => return &line[..i],
            None => {}
        }
    }
    line
}

fn unquote(value: &str) -> String {
    let v = value.trim();
    let bytes = v.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        if (first == b'"' || first == b'\'') && bytes[bytes.len() - 1] == first {
            return v[1..v.len() - 1].replace("\\\\", "\\").replace("\\\"", "\"");
        }
    }
    v.to_string()
}

fn flag(value: &str, default: bool) -> bool {
    match value.trim().trim_matches('"').to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => true,
        "false" | "no" | "off" | "0" => false,
        _ => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_defaults() {
        let cfg = parse(TEMPLATE);
        assert_eq!(cfg.title, "速览文件");
        assert_eq!((cfg.width, cfg.height), (400.0, 600.0));
        assert_eq!((cfg.min_width, cfg.min_height), (200.0, 300.0));
        assert_eq!(cfg.opacity, 1.0);
        assert_eq!(cfg.z_order, "topmost");
        assert_eq!((cfg.padding, cfg.view_mode.as_str()), (8.0, "list"));
        assert_eq!(cfg.font_size, 13.0);
        assert_eq!(cfg.icon_item_width, 82.0);
        assert!(!cfg.icon_single_line_title);
        assert!(!cfg.show_folder_size);
        assert!(cfg.resize_edges && cfg.auto_refresh && cfg.show_hidden);
        assert_eq!(cfg.bottom_volume_bar, 0);
        assert_eq!(cfg.hotkey_toggle, "alt+q");
        assert_eq!(cfg.update_mirror, "https://x.199311.xyz/");
        assert_eq!(cfg.menu.len(), 2);
        assert_eq!(cfg.menu[0].command, "code %1");
    }

    #[test]
    fn bad_values_fall_back() {
        let cfg = parse("width = -1\nheight = abc\nopacity = 9\nz_order = foo\nfont_size = 99\npadding = 99\nview_mode = foo\nhotkey_toggle = ???\n");
        assert_eq!((cfg.width, cfg.height), (400.0, 600.0));
        assert_eq!(cfg.opacity, 1.0);
        assert_eq!(cfg.z_order, "topmost");
        assert_eq!(cfg.font_size, 13.0);
        assert_eq!(cfg.padding, 8.0);
        assert_eq!(cfg.icon_item_width, 82.0);
        assert_eq!(cfg.view_mode, "list");
        assert_eq!(cfg.hotkey_toggle, "alt+q");
    }

    #[test]
    fn menu_multiline() {
        let cfg = parse("[[menu]]\nlabel = \"X\"\ncommand = \"x %1\"\n\n[[menu]]\nlabel = \"Y\"\ncommand = \"y %1\"\n");
        assert_eq!(cfg.menu.len(), 2);
        assert_eq!(cfg.menu[1].label, "Y");
    }

    #[test]
    fn unquote_escapes() {
        assert_eq!(unquote("\"a\\\\b\""), "a\\b");
        assert_eq!(unquote(strip_comment("'x' # c").trim()), "x");
    }

    #[test]
    fn save_roundtrip() {
        let mut cfg = parse(TEMPLATE);
        cfg.opacity = 0.85;
        cfg.z_order = "normal".into();
        cfg.show_folder_size = true;
        cfg.icon_single_line_title = true;
        cfg.bottom_volume_bar = 16;
        cfg.update_mirror = "".into();
        let reparsed = parse(&cfg.to_toml());
        assert!((reparsed.opacity - 0.85).abs() < 1e-3);
        assert_eq!(reparsed.z_order, "normal");
        assert!(reparsed.show_folder_size);
        assert!(reparsed.icon_single_line_title);
        assert_eq!(reparsed.bottom_volume_bar, 16);
        assert_eq!(reparsed.update_mirror, "");
        assert_eq!(reparsed.menu.len(), cfg.menu.len());
    }
}
