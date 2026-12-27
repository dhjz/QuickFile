//! 天气插件配置：从 QuickFile.exe 同目录的 config-plugins.toml 读取 [weather] 段。

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const TEMPLATE: &str = include_str!("../../config/config-plugins.toml");

#[derive(Debug, Clone)]
pub struct Place {
    pub name: String,
    pub lat: f64,
    pub lon: f64,
}

#[derive(Debug, Clone)]
pub struct WeatherConfig {
    pub enabled: bool,
    pub theme: String,
    pub title: String,
    pub places: Vec<Place>,
    pub cache_minutes: f64,
    pub show_clock: bool,
    pub margin: f32,
    pub card_width: f32,
    pub cache_file: String,
    pub api_timeout_secs: f64,
}

impl Default for WeatherConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            theme: "light".into(),
            title: "Weather".into(),
            places: vec![
                Place { name: "渝北".into(), lat: 29.72365, lon: 106.62382 },
                Place { name: "万州".into(), lat: 30.81601, lon: 108.37407 },
            ],
            cache_minutes: 120.0,
            show_clock: true,
            margin: 16.0,
            card_width: 200.0,
            cache_file: "weather-cache.json".into(),
            api_timeout_secs: 30.0,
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

impl WeatherConfig {
    pub fn load() -> Self {
        match fs::read_to_string(plugins_config_path()) {
            Ok(text) => parse(&text),
            Err(_) => {
                let _ = fs::write(plugins_config_path(), TEMPLATE);
                parse(TEMPLATE)
            }
        }
    }

    pub fn cache_path(&self) -> PathBuf {
        let raw = Path::new(&self.cache_file);
        if raw.is_absolute() { raw.to_path_buf() } else { crate::config::data_dir().join(raw) }
    }

    pub fn to_toml_section(&self) -> String {
        let names: Vec<String> = self.places.iter().map(|p| format!("\"{}\"", p.name.replace('"', "\\\""))).collect();
        let lats: Vec<String> = self.places.iter().map(|p| format!("{}", p.lat)).collect();
        let lons: Vec<String> = self.places.iter().map(|p| format!("{}", p.lon)).collect();
        [
            "[weather]".to_string(),
            format!("enabled = {}", self.enabled),
            format!("theme = \"{}\"", self.theme),
            format!("title = \"{}\"", self.title.replace('"', "\\\"")),
            format!("places = [{}]", names.join(", ")),
            format!("latitudes = [{}]", lats.join(", ")),
            format!("longitudes = [{}]", lons.join(", ")),
            format!("weather_cache_minutes = {}", self.cache_minutes),
            format!("show_clock = {}", self.show_clock),
            format!("margin = {}", self.margin),
            format!("card_width = {}", self.card_width),
            format!("cache_file = \"{}\"", self.cache_file.replace('"', "\\\"")),
            format!("api_timeout_secs = {}", self.api_timeout_secs),
        ].join("\n")
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Cache {
    pub reports: std::collections::BTreeMap<String, Report>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub temperature: Option<f64>,
    pub weather_code: Option<i32>,
    pub wind_speed: Option<f64>,
    pub daily_code: Vec<i32>,
    pub daily_max: Vec<f64>,
    pub daily_min: Vec<f64>,
    pub utc_offset: i32,
    pub fetched_at: u64,
}

impl Cache {
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let tmp = path.with_extension("json.tmp");
            if fs::write(&tmp, &text).is_ok() && fs::rename(&tmp, path).is_ok() {
                return;
            }
            let _ = fs::remove_file(&tmp);
            let _ = fs::write(path, text);
        }
    }
}

pub fn parse(text: &str) -> WeatherConfig {
    let mut cfg = WeatherConfig::default();
    let mut names: Vec<String> = Vec::new();
    let mut lats: Vec<f64> = Vec::new();
    let mut lons: Vec<f64> = Vec::new();
    let mut in_weather = false;
    for raw in text.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let sec = line[1..line.len() - 1].trim();
            in_weather = sec.eq_ignore_ascii_case("weather");
            continue;
        }
        if !in_weather {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let (key, value) = (key.trim(), value.trim());
        match key {
            "enabled" => cfg.enabled = flag(value, cfg.enabled),
            "theme" => cfg.theme = unquote(value),
            "title" => cfg.title = unquote(value),
            "places" => {
                names = value
                    .trim_matches(|c| c == '[' || c == ']')
                    .split(',')
                    .map(|s| unquote(s))
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            "latitudes" => {
                lats = value
                    .trim_matches(|c| c == '[' || c == ']')
                    .split(',')
                    .filter_map(|s| s.trim().parse().ok())
                    .collect();
            }
            "longitudes" => {
                lons = value
                    .trim_matches(|c| c == '[' || c == ']')
                    .split(',')
                    .filter_map(|s| s.trim().parse().ok())
                    .collect();
            }
            "weather_cache_minutes" => {
                if let Ok(n) = value.parse::<f64>() {
                    if n.is_finite() && n > 0.0 && n <= 10080.0 {
                        cfg.cache_minutes = n;
                    }
                }
            }
            "show_clock" => cfg.show_clock = flag(value, cfg.show_clock),
            "margin" => {
                if let Ok(n) = value.parse::<f32>() {
                    if n.is_finite() && n >= 0.0 && n <= 500.0 {
                        cfg.margin = n;
                    }
                }
            }
            "card_width" => {
                if let Ok(n) = value.parse::<f32>() {
                    if n.is_finite() && n >= 200.0 && n <= 800.0 {
                        cfg.card_width = n;
                    }
                }
            }
            "cache_file" => cfg.cache_file = unquote(value),
            "api_timeout_secs" => {
                if let Ok(n) = value.parse::<f64>() {
                    if n.is_finite() && n > 0.0 && n <= 3600.0 {
                        cfg.api_timeout_secs = n;
                    }
                }
            }
            _ => {}
        }
    }
    if !matches!(cfg.theme.as_str(), "light" | "dark") {
        cfg.theme = WeatherConfig::default().theme;
    }
    if cfg.title.trim().is_empty() {
        cfg.title = WeatherConfig::default().title;
    }
    if cfg.cache_file.trim().is_empty() {
        cfg.cache_file = WeatherConfig::default().cache_file;
    }
    if !names.is_empty() && names.len() == lats.len() && names.len() == lons.len() {
        cfg.places = names
            .into_iter()
            .zip(lats)
            .zip(lons)
            .map(|((name, lat), lon)| Place { name, lat, lon })
            .collect();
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

pub fn city_key(place: &Place) -> String {
    format!("{}@{},{}", place.name, place.lat, place.lon)
}
