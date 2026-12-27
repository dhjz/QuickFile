//! QuickFile 插件注册表。后续新增插件在 plugins/<name>/ 下实现并在此注册即可。

#[cfg(all(windows, feature = "plugin-weather"))]
#[path = "../plugins/weather/mod.rs"]
pub mod weather;

#[cfg(all(windows, feature = "plugin-mail"))]
#[path = "../plugins/mail/mod.rs"]
pub mod mail;

#[cfg(all(windows, feature = "plugin-shot"))]
#[path = "../plugins/shot/mod.rs"]
pub mod shot;

#[cfg(all(windows, feature = "plugin-input"))]
#[path = "../plugins/input/mod.rs"]
pub mod input;

#[cfg(all(windows, feature = "plugin-shot"))]
pub use shot::ocr;

pub struct PluginEntry {
    pub label: String,
    pub toggle: Box<dyn Fn() + Send + Sync>,
    pub stop: Box<dyn FnOnce() + Send>,
}

pub fn start_all() -> Vec<PluginEntry> {
    #[allow(unused_mut)]
    let mut list = Vec::new();
    #[cfg(all(windows, feature = "plugin-weather"))]
    if let Some(p) = weather::start() {
        list.push(p);
    }
    #[cfg(all(windows, feature = "plugin-mail"))]
    if let Some(p) = mail::start() {
        list.push(p);
    }
    #[cfg(all(windows, feature = "plugin-shot"))]
    if let Some(p) = shot::start() {
        list.push(p);
    }
    #[cfg(all(windows, feature = "plugin-input"))]
    if let Some(p) = input::start() {
        list.push(p);
    }
    list
}
