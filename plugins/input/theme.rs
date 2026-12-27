#![allow(dead_code)]
//! 适配 Windows 11 任务栏的浅色/深色半透明调色板。

use cpui::{Color, Theme};

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub pill_bg: Color,
    pub pill_bg_focus: Color,
    pub pill_border: Color,
    pub pill_border_focus: Color,
    pub drop_bg: Color,
    pub drop_border: Color,
    pub row_hover: Color,
    pub row_active: Color,
    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub accent: Color,
    pub ok: Color,
    pub warn: Color,
    pub err: Color,
    pub badge_bg: Color,
    pub divider: Color,
    pub shadow: Color,
}

/// 解析 `#RGB` / `RGB` / `#RRGGBB` / `RRGGBB` 为 24-bit RGB。
pub fn parse_hex_rgb(s: &str) -> Option<u32> {
    let hex = s.trim().trim_start_matches('#');
    match hex.len() {
        3 => {
            let mut out = 0u32;
            for b in hex.bytes() {
                let d = (b as char).to_digit(16)?;
                out = (out << 8) | (d << 4) | d;
            }
            Some(out)
        }
        6 => u32::from_str_radix(hex, 16).ok(),
        _ => None,
    }
}

pub fn palette(dark: bool) -> Palette {
    if dark {
        Palette {
            pill_bg: Color::hex(0x2C2C30).alpha(0.78),
            pill_bg_focus: Color::hex(0x1F1F23).alpha(0.94),
            pill_border: Color::hex(0xFFFFFF).alpha(0.16),
            pill_border_focus: Color::hex(0x0A84FF).alpha(0.90),
            drop_bg: Color::hex(0x1C1C20).alpha(0.95),
            drop_border: Color::hex(0xFFFFFF).alpha(0.16),
            row_hover: Color::hex(0xFFFFFF).alpha(0.07),
            row_active: Color::hex(0x0A84FF).alpha(0.24),
            text_primary: Color::hex(0xF5F5F7),
            text_secondary: Color::hex(0xB4B4BC),
            text_muted: Color::hex(0x7E7E88),
            accent: Color::hex(0x0A84FF),
            ok: Color::hex(0x30D158),
            warn: Color::hex(0xFFD60A),
            err: Color::hex(0xFF453A),
            badge_bg: Color::hex(0xFFFFFF).alpha(0.10),
            divider: Color::hex(0xFFFFFF).alpha(0.10),
            shadow: Color::hex(0x000000).alpha(0.38),
        }
    } else {
        Palette {
            pill_bg: Color::hex(0xF5F6FA).alpha(0.82),
            pill_bg_focus: Color::hex(0xFFFFFF).alpha(0.96),
            pill_border: Color::hex(0xC6CAD3).alpha(0.92),
            pill_border_focus: Color::hex(0x007AFF).alpha(0.88),
            drop_bg: Color::hex(0xFCFCFE).alpha(0.96),
            drop_border: Color::hex(0x000000).alpha(0.12),
            row_hover: Color::hex(0x000000).alpha(0.04),
            row_active: Color::hex(0x007AFF).alpha(0.13),
            text_primary: Color::hex(0x1D1D1F),
            text_secondary: Color::hex(0x5E5E66),
            text_muted: Color::hex(0x8E8E96),
            accent: Color::hex(0x007AFF),
            ok: Color::hex(0x28CD41),
            warn: Color::hex(0xF59E0B),
            err: Color::hex(0xFF3B30),
            badge_bg: Color::hex(0x000000).alpha(0.06),
            divider: Color::hex(0x000000).alpha(0.08),
            shadow: Color::hex(0x000000).alpha(0.16),
        }
    }
}

pub fn make_theme(dark: bool) -> Theme {
    if dark {
        Theme {
            accent: Color::hex(0x0A84FF),
            radius_sm: 6.0,
            radius: 9.0,
            radius_lg: 13.0,
            ..Theme::dark()
        }
    } else {
        Theme {
            accent: Color::hex(0x007AFF),
            radius_sm: 6.0,
            radius: 9.0,
            radius_lg: 13.0,
            ..Theme::light()
        }
    }
}
