//! 邮箱验证码插件配置与状态持久化：
//! 从 QuickFile.exe 同目录的 config-plugins.toml 读取 [mail] 与 [[mail.accounts]]。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const TEMPLATE: &str = include_str!("../../config/config-plugins.toml");

#[derive(Debug, Clone)]
pub struct MailAccount {
    pub name: String,
    pub enabled: bool,
    pub imap_host: String,
    pub imap_port: u16,
    pub username: String,
    pub password: String,
    pub mailbox: String,
    pub sender_filter: Vec<String>,
    pub subject_filter: Vec<String>,
    pub custom_patterns: Vec<String>,
}

impl Default for MailAccount {
    fn default() -> Self {
        Self {
            name: String::new(),
            enabled: true,
            imap_host: String::new(),
            imap_port: 993,
            username: String::new(),
            password: String::new(),
            mailbox: "INBOX".into(),
            sender_filter: Vec::new(),
            subject_filter: Vec::new(),
            custom_patterns: Vec::new(),
        }
    }
}

impl MailAccount {
    pub fn is_configured(&self) -> bool {
        self.enabled
            && !self.imap_host.trim().is_empty()
            && !self.username.trim().is_empty()
            && !self.password.trim().is_empty()
            && self.username != "your_qq@qq.com"
            && self.password != "your_imap_auth_code"
    }

    pub fn display_name(&self) -> &str {
        if !self.name.trim().is_empty() {
            &self.name
        } else if !self.username.trim().is_empty() {
            &self.username
        } else {
            &self.imap_host
        }
    }

    pub fn state_key(&self) -> String {
        format!("{}|{}|{}", self.imap_host, self.username, self.mailbox)
    }
}

#[derive(Debug, Clone)]
pub struct MailConfig {
    pub enabled: bool,
    pub theme: String,
    pub title: String,
    pub hotkey: String,
    pub hotkey_auto_wait: bool,
    pub poll_interval_secs: u64,
    pub wait_interval_secs: u64,
    pub wait_timeout_secs: u64,
    pub auto_copy: bool,
    pub show_on_code: bool,
    pub topmost: bool,
    pub margin: f32,
    pub card_width: f32,
    pub custom_patterns: Vec<String>,
    pub accounts: Vec<MailAccount>,
}

impl Default for MailConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            theme: "light".into(),
            title: "邮箱验证码".into(),
            hotkey: "alt+r".into(),
            hotkey_auto_wait: true,
            poll_interval_secs: 0,
            wait_interval_secs: 4,
            wait_timeout_secs: 120,
            auto_copy: true,
            show_on_code: true,
            topmost: true,
            margin: 16.0,
            card_width: 280.0,
            custom_patterns: Vec::new(),
            accounts: Vec::new(),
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

pub fn state_path() -> PathBuf {
    crate::config::data_dir().join("mail-state.json")
}

impl MailConfig {
    pub fn load() -> Self {
        let path = plugins_config_path();
        if !path.exists() {
            let _ = fs::write(&path, TEMPLATE);
        }
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(_) => return Self::default(),
        };
        Self::parse_toml(&text)
    }

    pub fn to_toml_section(&self) -> String {
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let arr = |items: &[String]| {
            let inner: Vec<String> = items
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| format!("\"{}\"", esc(s)))
                .collect();
            format!("[{}]", inner.join(", "))
        };
        let mut lines = vec![
            "[mail]".to_string(),
            format!("enabled = {}", self.enabled),
            format!("theme = \"{}\"", esc(&self.theme)),
            format!("title = \"{}\"", esc(&self.title)),
            format!("hotkey = \"{}\"", esc(&self.hotkey)),
            format!("hotkey_auto_wait = {}", self.hotkey_auto_wait),
            format!("poll_interval_secs = {}", self.poll_interval_secs),
            format!("wait_interval_secs = {}", self.wait_interval_secs),
            format!("wait_timeout_secs = {}", self.wait_timeout_secs),
            format!("auto_copy = {}", self.auto_copy),
            format!("show_on_code = {}", self.show_on_code),
            format!("topmost = {}", self.topmost),
            format!("margin = {}", self.margin),
            format!("card_width = {}", self.card_width),
            format!("custom_patterns = {}", arr(&self.custom_patterns)),
        ];
        for acc in &self.accounts {
            lines.push(String::new());
            lines.push("[[mail.accounts]]".to_string());
            lines.push(format!("name = \"{}\"", esc(&acc.name)));
            lines.push(format!("enabled = {}", acc.enabled));
            lines.push(format!("imap_host = \"{}\"", esc(&acc.imap_host)));
            lines.push(format!("imap_port = {}", acc.imap_port));
            lines.push(format!("username = \"{}\"", esc(&acc.username)));
            lines.push(format!("password = \"{}\"", esc(&acc.password)));
            lines.push(format!("mailbox = \"{}\"", esc(&acc.mailbox)));
            lines.push(format!("sender_filter = {}", arr(&acc.sender_filter)));
            lines.push(format!("subject_filter = {}", arr(&acc.subject_filter)));
            lines.push(format!("custom_patterns = {}", arr(&acc.custom_patterns)));
        }
        lines.join("\n")
    }

    pub fn parse_toml(text: &str) -> Self {
        let mut cfg = Self::default();
        let mut section = Section::None;
        let mut cur_account: Option<MailAccount> = None;

        for raw in text.lines() {
            let line = strip_comment(raw).trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with("[[") && line.ends_with("]]") {
                if let Some(acc) = cur_account.take() {
                    cfg.accounts.push(acc);
                }
                let name = line[2..line.len() - 2].trim();
                if name == "mail.accounts" {
                    section = Section::MailAccount;
                    cur_account = Some(MailAccount::default());
                } else {
                    section = Section::Other;
                }
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                if let Some(acc) = cur_account.take() {
                    cfg.accounts.push(acc);
                }
                let name = line[1..line.len() - 1].trim();
                section = if name == "mail" {
                    Section::Mail
                } else {
                    Section::Other
                };
                continue;
            }

            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();

            match section {
                Section::Mail => match key {
                    "enabled" => cfg.enabled = parse_bool(val, cfg.enabled),
                    "theme" => cfg.theme = parse_str(val),
                    "title" => cfg.title = parse_str(val),
                    "hotkey" => cfg.hotkey = parse_str(val),
                    "hotkey_auto_wait" => {
                        cfg.hotkey_auto_wait = parse_bool(val, cfg.hotkey_auto_wait);
                    }
                    "poll_interval_secs" => {
                        cfg.poll_interval_secs = parse_u64(val, cfg.poll_interval_secs);
                    }
                    "wait_interval_secs" => {
                        cfg.wait_interval_secs = parse_u64(val, cfg.wait_interval_secs).max(2);
                    }
                    "wait_timeout_secs" => {
                        cfg.wait_timeout_secs = parse_u64(val, cfg.wait_timeout_secs).max(10);
                    }
                    "auto_copy" => cfg.auto_copy = parse_bool(val, cfg.auto_copy),
                    "show_on_code" => cfg.show_on_code = parse_bool(val, cfg.show_on_code),
                    "topmost" => cfg.topmost = parse_bool(val, cfg.topmost),
                    "margin" => cfg.margin = parse_f32(val, cfg.margin).clamp(0.0, 200.0),
                    "card_width" => {
                        cfg.card_width = parse_f32(val, cfg.card_width).clamp(220.0, 520.0);
                    }
                    "custom_patterns" => cfg.custom_patterns = parse_str_array(val),
                    _ => {}
                },
                Section::MailAccount => {
                    if let Some(acc) = cur_account.as_mut() {
                        match key {
                            "name" => acc.name = parse_str(val),
                            "enabled" => acc.enabled = parse_bool(val, acc.enabled),
                            "imap_host" => acc.imap_host = parse_str(val),
                            "imap_port" => acc.imap_port = parse_u64(val, acc.imap_port as u64) as u16,
                            "username" => acc.username = parse_str(val),
                            "password" => acc.password = parse_str(val),
                            "mailbox" => {
                                let mb = parse_str(val);
                                if !mb.is_empty() {
                                    acc.mailbox = mb;
                                }
                            }
                            "sender_filter" => acc.sender_filter = parse_str_array(val),
                            "subject_filter" => acc.subject_filter = parse_str_array(val),
                            "custom_patterns" => acc.custom_patterns = parse_str_array(val),
                            _ => {}
                        }
                    }
                }
                Section::None | Section::Other => {}
            }
        }
        if let Some(acc) = cur_account.take() {
            cfg.accounts.push(acc);
        }
        cfg
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    None,
    Mail,
    MailAccount,
    Other,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AccountState {
    pub uid_validity: u32,
    pub last_uid: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MailState {
    pub accounts: BTreeMap<String, AccountState>,
    pub window_pos: Option<(i32, i32)>,
}

impl MailState {
    pub fn load() -> Self {
        fs::read_to_string(state_path())
            .ok()
            .and_then(|s| parse_state_json(&s))
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let path = state_path();
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(path, json);
        }
    }
}

/// 解析状态 JSON，兼容部分编辑器写入的 UTF-8 BOM。
fn parse_state_json(text: &str) -> Option<MailState> {
    let text = text.trim_start_matches('\u{feff}');
    serde_json::from_str(text).ok()
}

fn strip_comment(line: &str) -> &str {
    let mut in_quote = false;
    let mut quote_ch = '\0';
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_quote {
            if ch == '\\' && quote_ch == '"' {
                escaped = true;
            } else if ch == quote_ch {
                in_quote = false;
            }
        } else if ch == '"' || ch == '\'' {
            in_quote = true;
            quote_ch = ch;
        } else if ch == '#' {
            return &line[..idx];
        }
    }
    line
}

fn parse_str(val: &str) -> String {
    let s = val.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        unescape_basic(&s[1..s.len() - 1])
    } else if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

fn unescape_basic(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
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
}

fn parse_bool(val: &str, default: bool) -> bool {
    match val.trim() {
        "true" => true,
        "false" => false,
        _ => default,
    }
}

fn parse_u64(val: &str, default: u64) -> u64 {
    val.trim().parse::<u64>().unwrap_or(default)
}

fn parse_f32(val: &str, default: f32) -> f32 {
    val.trim().parse::<f32>().unwrap_or(default)
}

fn parse_str_array(val: &str) -> Vec<String> {
    let s = val.trim();
    if !s.starts_with('[') || !s.ends_with(']') {
        return Vec::new();
    }
    let inner = &s[1..s.len() - 1];
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut quote_ch = '\0';
    let mut escaped = false;

    for ch in inner.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if in_quote {
            if ch == '\\' && quote_ch == '"' {
                cur.push(ch);
                escaped = true;
            } else if ch == quote_ch {
                cur.push(ch);
                in_quote = false;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            in_quote = true;
            quote_ch = ch;
            cur.push(ch);
        } else if ch == ',' {
            let item = parse_str(&cur);
            if !item.is_empty() {
                out.push(item);
            }
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    let item = parse_str(&cur);
    if !item.is_empty() {
        out.push(item);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_state_with_bom() {
        let text = "\u{feff}{\"accounts\":{},\"window_pos\":[100,200]}";
        let st = parse_state_json(text).expect("should parse state with BOM");
        assert_eq!(st.window_pos, Some((100, 200)));
    }

    #[test]
    fn parse_mail_and_accounts() {
        let toml = r#"
[weather]
enabled = true

[mail]
enabled = true
theme = "dark"
hotkey = "ctrl+alt+m"
hotkey_auto_wait = false
poll_interval_secs = 15
wait_interval_secs = 3
wait_timeout_secs = 90
auto_copy = true
custom_patterns = ["验证码[:：]\\s*(\\d{6})"]

[[mail.accounts]]
name = "个人QQ"
enabled = true
imap_host = "imap.qq.com"
imap_port = 993
username = "12345@qq.com"
password = "secret#password"
sender_filter = ["github.com", "google.com"]

[[mail.accounts]]
name = "公司邮箱"
enabled = false
imap_host = "imap.exmail.qq.com"
username = "work@company.com"
password = "pw2"
"#;
        let cfg = MailConfig::parse_toml(toml);
        assert!(cfg.enabled);
        assert_eq!(cfg.theme, "dark");
        assert_eq!(cfg.hotkey, "ctrl+alt+m");
        assert!(!cfg.hotkey_auto_wait);
        assert_eq!(cfg.poll_interval_secs, 15);
        assert_eq!(cfg.wait_interval_secs, 3);
        assert_eq!(cfg.wait_timeout_secs, 90);
        assert_eq!(cfg.custom_patterns, vec![r"验证码[:：]\s*(\d{6})"]);
        assert_eq!(cfg.accounts.len(), 2);
        assert_eq!(cfg.accounts[0].name, "个人QQ");
        assert_eq!(cfg.accounts[0].password, "secret#password");
        assert_eq!(cfg.accounts[0].sender_filter, vec!["github.com", "google.com"]);
        assert!(cfg.accounts[0].is_configured());
        assert!(!cfg.accounts[1].enabled);
        assert!(!cfg.accounts[1].is_configured());
    }
}
