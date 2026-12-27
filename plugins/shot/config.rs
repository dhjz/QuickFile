//! 截图插件配置：从 QuickFile.exe 同目录的 config-plugins.toml 读取 [shot] 段。

use std::fs;
use std::path::{Path, PathBuf};

const TEMPLATE: &str = include_str!("../../config/config-plugins.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveFormat {
    Png,
    Jpg92,
    Jpg85,
    Jpg80,
    Jpg75,
}

impl SaveFormat {
    pub const ALL: [SaveFormat; 5] = [
        SaveFormat::Png,
        SaveFormat::Jpg92,
        SaveFormat::Jpg85,
        SaveFormat::Jpg80,
        SaveFormat::Jpg75,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SaveFormat::Png => "png",
            SaveFormat::Jpg92 => "jpg_92",
            SaveFormat::Jpg85 => "jpg_85",
            SaveFormat::Jpg80 => "jpg_80",
            SaveFormat::Jpg75 => "jpg_75",
        }
    }

    pub fn label(self) -> &'static str {
        self.as_str()
    }

    pub fn ext(self) -> &'static str {
        match self {
            SaveFormat::Png => "png",
            _ => "jpg",
        }
    }

    pub fn jpeg_quality(self) -> Option<f32> {
        match self {
            SaveFormat::Png => None,
            SaveFormat::Jpg92 => Some(0.92),
            SaveFormat::Jpg85 => Some(0.85),
            SaveFormat::Jpg80 => Some(0.80),
            SaveFormat::Jpg75 => Some(0.75),
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "jpg_92" | "jpeg_92" | "jpg92" => SaveFormat::Jpg92,
            "jpg_85" | "jpeg_85" | "jpg85" => SaveFormat::Jpg85,
            "jpg_80" | "jpeg_80" | "jpg80" => SaveFormat::Jpg80,
            "jpg_75" | "jpeg_75" | "jpg75" => SaveFormat::Jpg75,
            _ => SaveFormat::Png,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ShotConfig {
    pub enabled: bool,
    pub hotkey: String,
    pub save_dir: String,
    pub save_as_dir: String,
    pub save_format: SaveFormat,
    pub auto_scroll_step: u32,
    pub max_height: u32,
    pub manual_low_match_limit: u32,
    pub ocr_api_key_bd: String,
    pub ocr_secret_key_bd: String,
}

impl Default for ShotConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            hotkey: "alt+shift+s".into(),
            save_dir: "~/Desktop".into(),
            save_as_dir: String::new(),
            save_format: SaveFormat::Png,
            auto_scroll_step: 5,
            max_height: 24000,
            manual_low_match_limit: 6,
            ocr_api_key_bd: String::new(),
            ocr_secret_key_bd: String::new(),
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

impl ShotConfig {
    pub fn load() -> Self {
        match fs::read_to_string(plugins_config_path()) {
            Ok(text) => parse(&text),
            Err(_) => {
                let _ = fs::write(plugins_config_path(), TEMPLATE);
                parse(TEMPLATE)
            }
        }
    }

    pub fn save_dir_resolved(&self) -> PathBuf {
        resolve_dir(&self.save_dir)
    }

    pub fn save_as_dir_resolved(&self) -> PathBuf {
        let raw = self.save_as_dir.trim();
        if !raw.is_empty() {
            let p = resolve_dir(raw);
            if p.is_dir() {
                return p;
            }
        }
        self.save_dir_resolved()
    }

    pub fn ocr_enabled(&self) -> bool {
        !self.ocr_api_key_bd.trim().is_empty() && !self.ocr_secret_key_bd.trim().is_empty()
    }

    pub fn to_toml_section(&self) -> String {
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        [
            "[shot]".to_string(),
            format!("enabled = {}", self.enabled),
            format!("hotkey = \"{}\"", esc(&self.hotkey)),
            format!("save_dir = \"{}\"", esc(&self.save_dir)),
            format!("save_as_dir = \"{}\"", esc(&self.save_as_dir)),
            format!("save_format = \"{}\"", self.save_format.as_str()),
            format!("auto_scroll_step = {}", self.auto_scroll_step.clamp(1, 20)),
            format!("max_height = {}", self.max_height.clamp(2000, 50000)),
            format!("manual_low_match_limit = {}", self.manual_low_match_limit.clamp(1, 20)),
            format!("ocr_api_key_bd = \"{}\"", esc(&self.ocr_api_key_bd)),
            format!("ocr_secret_key_bd = \"{}\"", esc(&self.ocr_secret_key_bd)),
        ].join("\n")
    }
}

fn resolve_dir(raw: &str) -> PathBuf {
    let raw = raw.trim();
    if raw.is_empty() {
        return desktop_dir();
    }
    if raw == "~" {
        return user_home();
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return user_home().join(rest);
    }
    let expanded = expand_env(raw);
    let p = Path::new(&expanded);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        exe_dir().join(p)
    }
}

/// 更新 `config-plugins.toml` 中 `[shot]` 段的单个字符串配置项（保留其他段与注释）。
pub fn persist_shot_string(key: &str, value: &str) {
    let path = plugins_config_path();
    let content = fs::read_to_string(&path).unwrap_or_else(|_| TEMPLATE.to_string());
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    let new_line = format!("{key} = \"{escaped}\"");

    let mut lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();
    let mut in_shot = false;
    let mut shot_header_idx: Option<usize> = None;
    let mut shot_end_idx: usize = lines.len();
    let mut replaced = false;

    for (i, raw) in lines.iter_mut().enumerate() {
        let trimmed = strip_comment(raw).trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_shot {
                shot_end_idx = i;
                break;
            }
            let sec = trimmed[1..trimmed.len() - 1].trim();
            if sec.eq_ignore_ascii_case("shot") {
                in_shot = true;
                shot_header_idx = Some(i);
            }
            continue;
        }
        if in_shot {
            if let Some((k, _)) = trimmed.split_once('=') {
                if k.trim() == key {
                    *raw = new_line.clone();
                    replaced = true;
                    break;
                }
            }
        }
    }

    if !replaced {
        if shot_header_idx.is_some() {
            lines.insert(shot_end_idx, new_line);
        } else {
            if !lines.is_empty() && !lines.last().unwrap().is_empty() {
                lines.push(String::new());
            }
            lines.push("[shot]".into());
            lines.push(new_line);
        }
    }

    let out = lines.join("\r\n");
    let _ = fs::write(&path, out);
}

fn user_home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn desktop_dir() -> PathBuf {
    user_home().join("Desktop")
}

fn expand_env(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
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
            out.push_str(name);
            out.push('%');
            rest = &after[end + 1..];
        } else {
            out.push('%');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

pub fn parse(text: &str) -> ShotConfig {
    let mut cfg = ShotConfig::default();
    let mut in_shot = false;
    for raw in text.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let sec = line[1..line.len() - 1].trim();
            in_shot = sec.eq_ignore_ascii_case("shot");
            continue;
        }
        if !in_shot {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let (key, value) = (key.trim(), value.trim());
        match key {
            "enabled" => cfg.enabled = flag(value, cfg.enabled),
            "hotkey" => cfg.hotkey = unquote(value),
            "save_dir" => cfg.save_dir = unquote(value),
            "save_as_dir" => cfg.save_as_dir = unquote(value),
            "save_format" => cfg.save_format = SaveFormat::from_str_lossy(&unquote(value)),
            "auto_scroll_step" => {
                if let Ok(n) = value.parse::<u32>() {
                    cfg.auto_scroll_step = n.clamp(1, 20);
                }
            }
            "max_height" => {
                if let Ok(n) = value.parse::<u32>() {
                    cfg.max_height = n.clamp(2000, 50000);
                }
            }
            "manual_low_match_limit" => {
                if let Ok(n) = value.parse::<u32>() {
                    cfg.manual_low_match_limit = n.clamp(1, 20);
                }
            }
            "ocr_api_key_bd" => cfg.ocr_api_key_bd = unquote(value),
            "ocr_secret_key_bd" => cfg.ocr_secret_key_bd = unquote(value),
            _ => {}
        }
    }
    if cfg.save_dir.trim().is_empty() {
        cfg.save_dir = ShotConfig::default().save_dir;
    }
    cfg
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
    if bytes.len() >= 2 && (bytes[0] == b'"' || bytes[0] == b'\'') && bytes[bytes.len() - 1] == bytes[0] {
        return v[1..v.len() - 1].to_string();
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
