//! 邮箱验证码插件入口。

mod app;
mod clipboard;
pub mod config;
mod imap;
mod mime;
mod otp;
mod win;

use crate::plugins::PluginEntry;

pub fn start() -> Option<PluginEntry> {
    let cfg = config::MailConfig::load();
    if !cfg.enabled {
        crate::log::info("[mail] 配置 enabled=false，跳过启动");
        return None;
    }
    let configured = cfg.accounts.iter().filter(|a| a.is_configured()).count();
    crate::log::info(format!(
        "[mail] 插件启动：配置={} 已配置账号={} 热键={} 定时轮询={}s",
        config::plugins_config_path().display(),
        configured,
        if cfg.hotkey.trim().is_empty() { "无" } else { &cfg.hotkey },
        cfg.poll_interval_secs
    ));
    let hotkey_trim = cfg.hotkey.trim();
    let label = if hotkey_trim.is_empty() {
        "显示/隐藏邮箱验证码".into()
    } else {
        format!("显示/隐藏邮箱验证码 ({})", crate::hotkey::hint(hotkey_trim))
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
