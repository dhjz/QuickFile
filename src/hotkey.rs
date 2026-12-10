//! 全局快捷键字符串解析。modifiers 用于双击 Alt 的组合键比对。

#[allow(dead_code)]
pub const MOD_ALT: u32 = 0x0001;
#[allow(dead_code)]
pub const MOD_CONTROL: u32 = 0x0002;
#[allow(dead_code)]
pub const MOD_SHIFT: u32 = 0x0004;
#[allow(dead_code)]
pub const MOD_WIN: u32 = 0x0008;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hotkey {
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub win: bool,
    pub key: String,
}

impl Hotkey {
    #[allow(dead_code)]
    pub fn modifiers(&self) -> u32 {
        let mut m = 0;
        if self.alt { m |= MOD_ALT; }
        if self.ctrl { m |= MOD_CONTROL; }
        if self.shift { m |= MOD_SHIFT; }
        if self.win { m |= MOD_WIN; }
        m
    }

    pub fn vk(&self) -> Option<u16> {
        let k = self.key.trim().to_ascii_lowercase();
        let vk = match k.as_str() {
            "`" => 0xC0,
            "{" | "[" => 0xDB,
            "}" | "]" => 0xDD,
            ";" => 0xBA,
            "'" => 0xDE,
            "," => 0xBC,
            "." => 0xBE,
            "/" => 0xBF,
            "\\" | "|" => 0xDC,
            "-" => 0xBD,
            "=" => 0xBB,
            "space" | " " => 0x20,
            "tab" => 0x09,
            "esc" | "escape" => 0x1B,
            "enter" | "return" => 0x0D,
            "backspace" => 0x08,
            "insert" => 0x2D,
            "delete" => 0x2E,
            "home" => 0x24,
            "end" => 0x23,
            "pgup" | "pageup" => 0x21,
            "pgdn" | "pagedown" => 0x22,
            "left" => 0x25,
            "up" => 0x26,
            "right" => 0x27,
            "down" => 0x28,
            _ if k.starts_with('f') && k.len() <= 3 => {
                if let Ok(n) = k[1..].parse::<u16>() {
                    if (1..=24).contains(&n) { return Some(0x70 + n - 1); }
                }
                return None;
            }
            _ => {
                let b = k.as_bytes();
                if b.len() == 1 && b[0].is_ascii_alphanumeric() {
                    if b[0].is_ascii_digit() { b[0] as u16 }
                    else { (b[0] as char).to_ascii_uppercase() as u16 }
                } else {
                    return None;
                }
            }
        };
        Some(vk)
    }
}

pub fn parse_hotkey(s: &str) -> Option<Hotkey> {
    let mut hk = Hotkey {
        alt: false, ctrl: false, shift: false, win: false, key: String::new(),
    };
    let mut key_parts: Vec<&str> = Vec::new();
    for part in s.split('+') {
        let p = part.trim();
        if p.is_empty() { continue; }
        match p.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => hk.ctrl = true,
            "alt" => hk.alt = true,
            "shift" => hk.shift = true,
            "win" | "meta" | "super" => hk.win = true,
            _ => key_parts.push(p),
        }
    }
    if key_parts.len() != 1 { return None; }
    hk.key = key_parts[0].to_string();
    hk.vk()?;
    Some(hk)
}

pub fn hint(spec: &str) -> String {
    let mut parts = Vec::new();
    for p in spec.split('+') {
        let p = p.trim();
        if p.is_empty() { continue; }
        parts.push(match p.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "Ctrl".into(),
            "alt" => "Alt".into(),
            "shift" => "Shift".into(),
            "win" | "meta" | "super" => "Win".into(),
            _ => p.to_string(),
        });
    }
    if parts.len() > 1 { parts.join(" + ") } else { parts.join("") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_and_examples() {
        let hk = parse_hotkey("alt+`").unwrap();
        assert_eq!(hk.modifiers(), MOD_ALT);
        assert_eq!(hk.vk(), Some(0xC0));
        assert_eq!(hint("alt+`"), "Alt + `");
        assert_eq!(parse_hotkey("ctrl+alt+f9").unwrap().vk(), Some(0x78));
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_hotkey("").is_none());
        assert!(parse_hotkey("alt+a+b").is_none());
        assert!(parse_hotkey("???").is_none());
    }
}
