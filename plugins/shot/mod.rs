//! 截图与滚动长截图插件入口。

mod capture;
pub mod config;
pub mod ocr;
mod record;
mod stitch;
mod ui;
mod win;

use crate::plugins::PluginEntry;

pub fn start() -> Option<PluginEntry> {
    let cfg = config::ShotConfig::load();
    if !cfg.enabled {
        crate::log::info("[shot] 配置 enabled=false，跳过启动");
        return None;
    }
    crate::log::info(format!(
        "[shot] 插件启动：热键={} 保存目录={} 滚动步长={} 最大高度={}",
        if cfg.hotkey.trim().is_empty() { "无" } else { &cfg.hotkey },
        cfg.save_dir_resolved().display(),
        cfg.auto_scroll_step,
        cfg.max_height
    ));
    let hotkey_trim = cfg.hotkey.trim();
    let label = if hotkey_trim.is_empty() {
        "截图".into()
    } else {
        format!("截图 ({})", crate::hotkey::hint(hotkey_trim))
    };
    let ctrl = win::spawn(cfg)?;
    let ctrl = std::sync::Arc::new(std::sync::Mutex::new(Some(ctrl)));
    let toggle_ctrl = ctrl.clone();
    let stop_ctrl = ctrl;
    Some(PluginEntry {
        label,
        toggle: Box::new(move || {
            if let Ok(guard) = toggle_ctrl.lock() {
                if let Some(c) = guard.as_ref() {
                    c.toggle();
                }
            }
        }),
        stop: Box::new(move || {
            if let Ok(mut guard) = stop_ctrl.lock() {
                if let Some(mut c) = guard.take() {
                    c.shutdown();
                }
            }
        }),
    })
}
