//! config-plugins.toml 分段读写辅助（零外部依赖，保留其他段与注释）。

use std::fs;
use std::path::{Path, PathBuf};

const TEMPLATE: &str = include_str!("../config/config-plugins.toml");

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn plugins_config_path() -> PathBuf {
    exe_dir().join("config-plugins.toml")
}

pub fn read_or_create() -> String {
    let path = plugins_config_path();
    match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(_) => {
            let _ = fs::write(&path, TEMPLATE);
            TEMPLATE.to_string()
        }
    }
}

/// 替换指定的 `[section]`（若 `also_array_prefix` 非空，同时替换对应的 `[[prefix...]]` 段，
/// 例如 `replace_section_with_arrays("mail", Some("mail.accounts"), new_block)`）。
pub fn replace_section_with_arrays(
    section: &str,
    array_section: Option<&str>,
    new_block: &str,
) -> Result<(), String> {
    let path = plugins_config_path();
    let content = read_or_create();
    let mut kept_lines: Vec<&str> = Vec::new();
    let mut skip = false;
    let mut insert_at: Option<usize> = None;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("[[") && trimmed.ends_with("]]") {
            let name = trimmed[2..trimmed.len() - 2].trim();
            let is_target_arr = array_section
                .map(|a| name.eq_ignore_ascii_case(a))
                .unwrap_or(false);
            if is_target_arr {
                if insert_at.is_none() {
                    insert_at = Some(kept_lines.len());
                }
                skip = true;
                continue;
            }
            skip = false;
        } else if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let name = trimmed[1..trimmed.len() - 1].trim();
            if name.eq_ignore_ascii_case(section) {
                if insert_at.is_none() {
                    insert_at = Some(kept_lines.len());
                }
                skip = true;
                continue;
            }
            skip = false;
        }
        if !skip {
            kept_lines.push(line);
        }
    }

    let pos = insert_at.unwrap_or(kept_lines.len());
    let mut out: Vec<String> = Vec::with_capacity(kept_lines.len() + 32);
    for l in &kept_lines[..pos] {
        out.push((*l).to_string());
    }
    // 确保段前有空行分隔
    if let Some(last) = out.last() {
        if !last.trim().is_empty() {
            out.push(String::new());
        }
    }
    for l in new_block.lines() {
        out.push(l.to_string());
    }
    // 确保段后有空行分隔
    if pos < kept_lines.len() && !kept_lines[pos].trim().is_empty() {
        out.push(String::new());
    }
    for l in &kept_lines[pos..] {
        out.push((*l).to_string());
    }

    let mut final_text = out.join("\n");
    if !final_text.ends_with('\n') {
        final_text.push('\n');
    }
    fs::write(&path, final_text).map_err(|e| format!("写入 {} 失败：{e}", path.display()))
}

pub fn replace_section(section: &str, new_block: &str) -> Result<(), String> {
    replace_section_with_arrays(section, None, new_block)
}
