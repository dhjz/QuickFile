//! 天气插件入口。

mod app;
pub mod config;
mod weather;
mod win;

use crate::plugins::PluginEntry;

pub fn start() -> Option<PluginEntry> {
    let cfg = config::WeatherConfig::load();
    if !cfg.enabled {
        crate::log::info("[weather] 配置 enabled=false，跳过启动");
        return None;
    }
    let ctrl = win::spawn(cfg)?;
    let ctrl = std::sync::Arc::new(std::sync::Mutex::new(Some(ctrl)));
    let toggle_ctrl = ctrl.clone();
    let stop_ctrl = ctrl;
    Some(PluginEntry {
        label: "显示/隐藏天气".into(),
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
