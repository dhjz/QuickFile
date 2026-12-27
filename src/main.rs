#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod ball_tools;
mod clipboard;
mod config;
mod create;
mod explorer_up;
mod fs;
mod hotkey;
mod http_server;
mod log;
mod monitor_desktop;
mod plugins;
mod plugins_config;
mod settings;
mod settings_ui;
mod updater;
#[cfg(windows)]
mod win;

use app::FilesApp;
use config::Config;

fn main() {
    if std::env::args().any(|a| a == "--settings") {
        log::info("===== 打开插件设置窗口 =====");
        settings_ui::run_settings_process();
        return;
    }
    log::info("===== 启动 =====");

    #[cfg(windows)]
    std::panic::set_hook(Box::new(|info| {
        let text = info.to_string();
        log::error(format!("崩溃：{text}"));
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let title: Vec<u16> = "QuickFile\0".encode_utf16().collect();
        let body: Vec<u16> = format!("{text}\0").encode_utf16().collect();
        unsafe {
            MessageBoxW(std::ptr::null_mut(), body.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR);
        }
    }));

    #[cfg(windows)]
    if !win::claim_single_instance() {
        log::warn("已有实例在运行，通知它唤醒后退出");
        return;
    }

    let cfg = Config::load();
    let options = FilesApp::shared_options(&cfg);
    if let Err(e) = cpui::run_in_background(options, FilesApp::new(cfg)) {
        log::error(format!("启动失败：{e}"));
        #[cfg(windows)]
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
            let title: Vec<u16> = "QuickFile\0".encode_utf16().collect();
            let body: Vec<u16> = format!("启动失败：{e}\0").encode_utf16().collect();
            unsafe {
                MessageBoxW(std::ptr::null_mut(), body.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR);
            }
        }
        #[cfg(not(windows))]
        eprintln!("启动失败：{e}");
    }
    log::info("===== 退出 =====");
}
